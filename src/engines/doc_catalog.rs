//! Official documentation pages by title, from a catalog built into the binary.
//!
//! Free search APIs find a project's home page but rarely the page the query
//! asks for. The catalog lists URLs and titles that projects publish in Sphinx
//! inventories, sitemaps and contents pages (`tools/build_doc_catalog.py`).
//! Only queries that name a cataloged project are answered.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::{Arc, OnceLock};

use crate::engine::util::ResultBuilder;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

// engine-id: doc_catalog

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "it"],
    shortcut: "docs",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 2.0,
};

const CATALOG: &[u8] = include_bytes!("../../data/doc-catalog.tsv.gz");
const MAX_RESULTS: usize = 5;
/// Smallest share of the query's information a page must cover.
const MIN_COVERAGE: f64 = 0.5;
/// Weight of a match in the documented names against one in the title.
const KEYWORD_WEIGHT: f64 = 0.6;

/// Words that ask for documentation in general, not for a particular page.
const GENERIC: &[&str] = &[
    "a",
    "an",
    "and",
    "api",
    "doc",
    "documentation",
    "example",
    "for",
    "guide",
    "how",
    "in",
    "is",
    "manual",
    "of",
    "official",
    "on",
    "or",
    "page",
    "reference",
    "site",
    "the",
    "to",
    "tutorial",
    "use",
    "using",
    "website",
    "what",
    "with",
];
/// ASCII words that ask for a project's documentation as a whole (matched as tokens).
const DOCUMENTATION_ASCII: &[&str] = &["doc", "documentation", "manual", "tutorial"];
/// CJK words that ask for a project's documentation as a whole (matched as substrings).
const DOCUMENTATION_CJK: &[&str] = &[
    "ドキュメント",
    "リファレンス",
    "マニュアル",
    "入門",
    "日本語",
    "チュートリアル",
    "문서",
];
const GENERIC_CJK: &[&str] = &[
    "公式",
    "ドキュメント",
    "リファレンス",
    "マニュアル",
    "使い方",
    "入門",
    "日本語",
    "とは",
    "サイト",
    "チュートリアル",
    "ガイド",
    "方法",
    "공식",
    "문서",
];

struct Row {
    japanese: bool,
    url: &'static str,
    title: &'static str,
    tokens: usize,
}

struct Catalog {
    rows: Vec<Row>,
    /// Project ids by each lowercase name.
    names: HashMap<&'static str, Vec<usize>>,
    /// First and past-the-end row of each project.
    ranges: Vec<(u32, u32)>,
    /// Rows holding each token, ascending, and whether the title holds it.
    postings: HashMap<String, Vec<(u32, bool)>>,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff | 0xac00..=0xd7ff)
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0xac00..=0xd7ff)
}

/// True for queries written in Japanese script (Kana or Kanji without Hangul).
fn is_japanese_script(query: &str) -> bool {
    !query.chars().any(is_hangul)
        && query
            .chars()
            .any(|c| matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff))
}

fn is_valid_catalog_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty()
        && !url.bytes().any(|b| {
            b.is_ascii_whitespace()
                || b.is_ascii_control()
                || matches!(b, b'<' | b'>' | b'{' | b'}')
        })
}

/// Folds plurals so "hooks" finds "hook"; short words stay as they are.
fn fold(word: &str) -> String {
    match word.strip_suffix('s') {
        Some(stem) if stem.len() >= 3 && !stem.ends_with(['s', 'u', 'i']) => stem.to_string(),
        _ => word.to_string(),
    }
}

/// Lowercase words and CJK bigrams, in order.
fn tokens(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out = Vec::new();
    let mut word = String::new();
    let mut previous: Option<char> = None;
    for c in lower.chars().chain([' ']) {
        if is_cjk(c) {
            if let Some(before) = previous {
                out.push([before, c].iter().collect());
            }
            previous = Some(c);
        } else {
            previous = None;
        }
        if c.is_alphanumeric() && !is_cjk(c) {
            word.push(c);
        } else if !word.is_empty() {
            out.push(fold(&word));
            word.clear();
        }
    }
    out
}

fn catalog() -> Option<&'static Catalog> {
    static LOADED: OnceLock<Option<Catalog>> = OnceLock::new();
    LOADED.get_or_init(|| load(CATALOG)).as_ref()
}

fn load(compressed: &[u8]) -> Option<Catalog> {
    let mut text = String::new();
    flate2::read::GzDecoder::new(compressed)
        .read_to_string(&mut text)
        .inspect_err(|error| tracing::warn!(%error, "documentation catalog is unreadable"))
        .ok()?;
    // The catalog lives as long as the process, so rows can borrow from it.
    Some(index(Box::leak(text.into_boxed_str())))
}

/// Rows are sorted by project, so each project is one contiguous range.
fn index(text: &'static str) -> Catalog {
    let mut catalog = Catalog {
        rows: Vec::new(),
        names: HashMap::new(),
        ranges: Vec::new(),
        postings: HashMap::new(),
    };
    let mut current = "";
    for line in text.lines() {
        let mut fields = line.splitn(5, '\t');
        let (Some(names), Some(language), Some(url), Some(title)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !is_valid_catalog_url(url) {
            continue;
        }
        let row = catalog.rows.len() as u32;
        if names != current {
            current = names;
            let project = catalog.ranges.len();
            catalog.ranges.push((row, row));
            for name in names.split(',') {
                catalog.names.entry(name).or_default().push(project);
            }
        }
        if let Some(range) = catalog.ranges.last_mut() {
            range.1 = row + 1;
        }
        let found = tokens(title);
        let count = found.len();
        let titled: HashSet<String> = found.into_iter().collect();
        let named: HashSet<String> = tokens(fields.next().unwrap_or_default())
            .into_iter()
            .filter(|token| !titled.contains(token))
            .collect();
        for (found, in_title) in [(titled, true), (named, false)] {
            for token in found {
                catalog
                    .postings
                    .entry(token)
                    .or_default()
                    .push((row, in_title));
            }
        }
        catalog.rows.push(Row {
            japanese: language == "ja",
            url,
            title,
            tokens: count,
        });
    }
    catalog
}

impl Catalog {
    /// The projects a query names, and the words left once names are removed.
    fn projects(&self, query: &str) -> (HashSet<usize>, Vec<String>) {
        let mut rest = query.to_lowercase();
        for word in GENERIC_CJK {
            rest = rest.replace(word, " ");
        }
        let words: Vec<&str> = rest
            .split(|c: char| c.is_whitespace() || ",?!()\"'、。？".contains(c))
            .filter(|word| !word.is_empty())
            .collect();
        let mut projects = HashSet::new();
        let mut used = vec![false; words.len()];
        // Longer names first: "react native" is not "react".
        for size in (1..=3).rev() {
            for start in 0..(words.len() + 1).saturating_sub(size) {
                let span = start..start + size;
                if used[span.clone()].contains(&true) {
                    continue;
                }
                if let Some(found) = self.names.get(words[span.clone()].join(" ").as_str()) {
                    projects.extend(found);
                    used[span].fill(true);
                }
            }
        }
        let mut seen = HashSet::new();
        let left = words
            .iter()
            .zip(&used)
            .filter(|(_, taken)| !**taken)
            .flat_map(|(word, _)| tokens(word))
            .filter(|token| !GENERIC.contains(&token.as_str()) && seen.insert(token.clone()))
            .collect();
        (projects, left)
    }

    /// Rows holding `term` inside the ranges, and whether the title holds it.
    fn hits(&self, term: &str, ranges: &[(u32, u32)]) -> Vec<(u32, bool)> {
        let rows = self.postings.get(term).map_or(&[][..], Vec::as_slice);
        ranges
            .iter()
            .flat_map(|(start, end)| {
                let from = rows.partition_point(|(row, _)| row < start);
                let to = rows.partition_point(|(row, _)| row < end);
                rows[from..to].iter().copied()
            })
            .collect()
    }

    /// The shallowest page: where a project's documentation starts.
    fn entry_point(&self, ranges: &[(u32, u32)], japanese: bool) -> Option<&Row> {
        ranges
            .iter()
            .flat_map(|(start, end)| &self.rows[*start as usize..*end as usize])
            .filter(|row| japanese || !row.japanese)
            .min_by_key(|row| {
                let path = row.url.trim_end_matches("index.html").trim_end_matches('/');
                (
                    row.japanese != japanese,
                    path.matches('/').count(),
                    path.len(),
                )
            })
    }

    fn search(&self, query: &str) -> Vec<&Row> {
        let (projects, terms) = self.projects(query);
        if projects.is_empty() {
            return Vec::new();
        }
        let japanese = is_japanese_script(query);
        let ranges: Vec<(u32, u32)> = projects.iter().map(|id| self.ranges[*id]).collect();
        if terms.is_empty() {
            // Only "<project> documentation" asks for the entry point.
            let lower = query.to_lowercase();
            let wanted = tokens(&lower)
                .iter()
                .any(|word| DOCUMENTATION_ASCII.contains(&word.as_str()))
                || DOCUMENTATION_CJK.iter().any(|word| lower.contains(word));
            return self
                .entry_point(&ranges, japanese)
                .filter(|_| wanted)
                .into_iter()
                .collect();
        }
        let size: u32 = ranges.iter().map(|(start, end)| end - start).sum();
        let mut scores: HashMap<u32, f64> = HashMap::new();
        let mut total = 0.0;
        // Page names often join words: "create index" is sql-createindex.
        let joined: Vec<Vec<(u32, bool)>> = terms
            .windows(2)
            .map(|pair| self.hits(&pair.concat(), &ranges))
            .collect();
        for (position, term) in terms.iter().enumerate() {
            let mut hits: HashMap<u32, bool> = self.hits(term, &ranges).into_iter().collect();
            for pair in joined
                .iter()
                .take(position + 1)
                .skip(position.saturating_sub(1))
            {
                for &(row, in_title) in pair {
                    hits.entry(row)
                        .and_modify(|existing| *existing |= in_title)
                        .or_insert(in_title);
                }
            }
            // A word the project never uses says little about which page is meant.
            let weight = if hits.is_empty() {
                1.0
            } else {
                (1.0 + f64::from(size) / hits.len() as f64).ln()
            };
            total += weight;
            for (row, in_title) in hits {
                let share = if in_title { 1.0 } else { KEYWORD_WEIGHT };
                *scores.entry(row).or_default() += share * weight;
            }
        }
        let mut ranked: Vec<(f64, &Row)> = scores
            .into_iter()
            .map(|(row, score)| (score / total, &self.rows[row as usize]))
            .filter(|(coverage, row)| *coverage >= MIN_COVERAGE && (japanese || !row.japanese))
            .map(|(coverage, row)| {
                let precision = terms.len() as f64 / row.tokens.max(1) as f64;
                let local = if row.japanese { 0.15 } else { 0.0 };
                // "git merge" is the page titled git-merge, not api-merge.
                let heading = tokens(row.title);
                let named = tokens(query)
                    .iter()
                    .filter(|word| !GENERIC.contains(&word.as_str()))
                    .all(|word| heading.contains(word));
                let exact = if named { 0.1 } else { 0.0 };
                (coverage + 0.3 * precision.min(1.0) + local + exact, row)
            })
            .collect();
        ranked.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then(a.1.url.len().cmp(&b.1.url.len()))
                .then(a.1.url.cmp(b.1.url))
        });
        ranked.truncate(MAX_RESULTS);
        ranked.into_iter().map(|(_, row)| row).collect()
    }
}

/// The built-in documentation catalog.
pub struct DocCatalog {
    meta: EngineMeta,
}

impl DocCatalog {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

impl Engine for DocCatalog {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, _query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Err(EngineError::Message(
            "doc_catalog is an offline engine".into(),
        ))
    }

    fn parse(
        &self,
        _response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        Ok(Vec::new())
    }

    fn is_applicable(&self, query: &Query) -> bool {
        catalog().is_none_or(|catalog| !catalog.projects(&query.query_text()).0.is_empty())
    }

    fn is_offline(&self) -> bool {
        true
    }

    fn search_offline(&self, query: &Query, _pageno: u32) -> Result<Vec<EngineItem>, EngineError> {
        let catalog = catalog()
            .ok_or_else(|| EngineError::Message("documentation catalog is unreadable".into()))?;
        Ok(catalog
            .search(&query.query_text())
            .into_iter()
            .map(|row| ResultBuilder::new(row.url, row.title).build())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
acme,acme db\ten\thttps://docs.acme.test/window-functions.html\tWindow Functions
acme,acme db\ten\thttps://docs.acme.test/json.html\tJSON Functions and Operators
acme,acme db\tja\thttps://docs.acme.test/ja/window.html\tウィンドウ関数
acme,acme db\ten\thttps://docs.acme.test/sql-createindex.html\tsql createindex
other\ten\thttps://other.test/docs/json\tjson
";

    fn urls(query: &str) -> Vec<&'static str> {
        let catalog = Box::leak(Box::new(index(SAMPLE)));
        catalog.search(query).iter().map(|row| row.url).collect()
    }

    #[test]
    fn finds_the_page_inside_the_named_project() {
        assert_eq!(
            urls("acme db json function documentation"),
            ["https://docs.acme.test/json.html"]
        );
        assert_eq!(
            urls("acme window functions")[0],
            "https://docs.acme.test/window-functions.html"
        );
    }

    #[test]
    fn stays_silent_without_a_project_or_a_topic() {
        assert!(urls("json functions").is_empty());
        assert!(urls("acme").is_empty());
        assert!(urls("acme quarterly revenue").is_empty());
    }

    #[test]
    fn joined_words_and_entry_points_are_found() {
        assert_eq!(
            urls("acme create index")[0],
            "https://docs.acme.test/sql-createindex.html"
        );
        assert_eq!(
            urls("acme documentation"),
            ["https://docs.acme.test/json.html"]
        );
    }

    #[test]
    fn japanese_pages_answer_japanese_queries_only() {
        assert_eq!(
            urls("acme ウィンドウ関数 使い方"),
            ["https://docs.acme.test/ja/window.html"]
        );
        assert!(
            !urls("acme window functions")
                .iter()
                .any(|url| url.contains("/ja/"))
        );
    }

    #[test]
    fn built_in_catalog_loads() {
        let catalog = catalog().expect("catalog");
        assert!(catalog.rows.len() > 10_000);
        assert!(catalog.rows.iter().all(|row| {
            is_valid_catalog_url(row.url)
                && url::Url::parse(row.url).is_ok()
                && !row.title.is_empty()
        }));
    }

    #[test]
    fn joined_keyword_hits_do_not_downgrade_title_matches() {
        let data = "\
acme\ten\thttps://docs.acme.test/ref/forms/models/\tModel forms\tmodelform
acme\ten\thttps://docs.acme.test/ref/other/\tOther page\tother
";
        let catalog = Box::leak(Box::new(index(data)));
        let found: Vec<&str> = catalog
            .search("acme model forms validation")
            .iter()
            .map(|row| row.url)
            .collect();
        assert_eq!(found, ["https://docs.acme.test/ref/forms/models/"]);
    }

    #[test]
    fn korean_queries_do_not_select_japanese_pages() {
        let found = urls("acme 문서");
        assert_eq!(found, ["https://docs.acme.test/json.html"]);
        assert!(!found.iter().any(|url| url.contains("/ja/")));

        let catalog = catalog().expect("catalog");
        for query in ["python 문서", "kubernetes 공식 문서"] {
            let results = catalog.search(query);
            assert!(!results.is_empty(), "expected English entry for {query:?}");
            assert!(
                results.iter().all(|row| !row.japanese),
                "Korean query {query:?} returned Japanese pages: {:?}",
                results.iter().map(|row| row.url).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn bare_project_names_containing_doc_stay_silent() {
        let data = "\
docker\ten\thttps://docs.docker.test/\tDocker Documentation
docker\ten\thttps://docs.docker.test/compose/\tDocker Compose
";
        let catalog = Box::leak(Box::new(index(data)));
        assert!(catalog.search("docker").is_empty());
        assert_eq!(
            catalog
                .search("docker docs")
                .iter()
                .map(|row| row.url)
                .collect::<Vec<_>>(),
            ["https://docs.docker.test/"]
        );
        assert_eq!(
            catalog
                .search("docker documentation")
                .iter()
                .map(|row| row.url)
                .collect::<Vec<_>>(),
            ["https://docs.docker.test/"]
        );
    }

    #[test]
    fn malformed_urls_are_skipped_during_indexing() {
        let data = "\
acme\ten\thttps://acme.test/docs/{{ full_url }}\tTemplate Page
acme\ten\thttps://acme.test/<\tBroken Angle
acme\ten\tjavascript:alert(1)\tScript Link
acme\ten\thttps://acme.test/valid.html\tValid Page
";
        let catalog = Box::leak(Box::new(index(data)));
        assert_eq!(catalog.rows.len(), 1);
        assert_eq!(catalog.rows[0].url, "https://acme.test/valid.html");
    }
}
