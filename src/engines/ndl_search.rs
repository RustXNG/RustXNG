//! National Diet Library of Japan, through the NDL Search OpenSearch API.
//!
//! Only records from NDL's own CC BY datasets are kept: other providers set
//! their own terms, some requiring an application for commercial use.
// engine-id: ndl_search

use std::sync::Arc;

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "science"],
    shortcut: "ndl",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    // The API often takes several seconds to answer.
    timeout: 6.0,
};

const SEARCH_URL: &str = "https://ndlsearch.ndl.go.jp/api/opensearch";
/// Record addresses of the NDL catalog and the NDL periodical article index.
const OPEN_DATASETS: &[&str] = &[
    "https://ndlsearch.ndl.go.jp/books/R100000002-",
    "https://ndlsearch.ndl.go.jp/books/R000000004-",
];
/// Fetched per search; records from other datasets are dropped afterwards.
const FETCH_COUNT: u32 = 20;
const MAX_RESULTS: usize = 10;

/// English words that show a query wants books or literature.
const BOOK_WORDS: &[&str] = &["book", "books", "isbn", "ndl", "thesis"];

/// NDL Search.
pub struct NdlSearch {
    meta: EngineMeta,
}

impl NdlSearch {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

/// Kana or Han without Hangul: the library holds little Korean material.
fn is_japanese_or_han(text: &str) -> bool {
    let han_or_kana = |c: char| matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff);
    let hangul = |c: char| matches!(c as u32, 0xac00..=0xd7ff);
    text.chars().any(han_or_kana) && !text.chars().any(hangul)
}

/// The keywords to send; every word must match, so request phrasing is dropped.
fn keywords(text: &str) -> String {
    let words: Vec<&str> = text
        .split_whitespace()
        .map(|word| {
            let word = word.trim_end_matches(['?', '？', '。', '!', '！']);
            // Truncate at "について" since Japanese request phrasing follows the topic noun.
            let word = match word.find("について") {
                Some(at) => &word[..at],
                None => word,
            };
            let mut trimmed = word;
            for suffix in ["とは何ですか", "とはなんですか", "とは何か", "とは"]
            {
                if let Some(stem) = trimmed.strip_suffix(suffix) {
                    trimmed = stem;
                }
            }
            trimmed
        })
        .filter(|word| {
            !matches!(
                *word,
                "" | "おすすめ"
                    | "本"
                    | "書籍"
                    | "調べる"
                    | "調べて"
                    | "調べたい"
                    | "とは"
                    | "について"
            )
        })
        .collect();
    if words.is_empty() {
        text.trim().to_string()
    } else {
        words.join(" ")
    }
}

#[derive(Default)]
struct Record {
    title: String,
    link: String,
    creators: Vec<String>,
    publisher: String,
    date: String,
    category: String,
    journal: String,
    isbn: String,
}

fn parse_records(xml: &str) -> Result<Vec<Record>, EngineError> {
    let mut reader = Reader::from_str(xml);
    // Entity references split a field, so whitespace is normalized at the end.
    reader.config_mut().trim_text(false);
    let mut records = Vec::new();
    let mut record: Option<Record> = None;
    let mut field: Option<String> = None;
    let mut field_depth: usize = 0;
    let mut isbn = false;
    let mut captured = String::new();
    let mut saw_channel = false;
    loop {
        let event = reader
            .read_event()
            .map_err(|error| EngineError::Parse(format!("invalid NDL response: {error}")))?;
        match event {
            Event::Start(start) => {
                let name = start.name();
                let name: &str = name.as_ref();
                if name == "channel" {
                    saw_channel = true;
                } else if name == "item" {
                    record = Some(Record::default());
                    field = None;
                    field_depth = 0;
                    isbn = false;
                    captured.clear();
                } else if record.is_some() {
                    if field.is_none() {
                        isbn = start
                            .attributes()
                            .flatten()
                            .any(|attribute| attribute.value.as_ref() == "dcndl:ISBN");
                        field = Some(name.to_string());
                        field_depth = 1;
                        captured.clear();
                    } else {
                        field_depth += 1;
                    }
                }
            }
            Event::Text(text) if field.is_some() => {
                captured.push_str(&text.xml_content(quick_xml::XmlVersion::Explicit1_0));
            }
            Event::CData(data) if field.is_some() => captured.push_str(&data.into_inner()),
            Event::GeneralRef(reference) if field.is_some() => {
                captured.push_str(&resolve_reference(&reference));
            }
            Event::End(end) => {
                let name = end.name();
                let name: &str = name.as_ref();
                if name == "item" {
                    records.extend(record.take());
                    field = None;
                    field_depth = 0;
                    isbn = false;
                    captured.clear();
                } else if field_depth > 1 {
                    field_depth -= 1;
                } else if let (Some(record), Some(open)) = (record.as_mut(), field.as_deref())
                    && name == open
                {
                    let value = clean(&captured);
                    match open {
                        "title" => record.title = value,
                        "link" => record.link = value,
                        "dc:creator" if !value.is_empty() => record.creators.push(value),
                        "dc:publisher" if record.publisher.is_empty() => record.publisher = value,
                        "dc:date" | "dcterms:issued" if record.date.is_empty() => {
                            record.date = value;
                        }
                        "category" if record.category.is_empty() => record.category = value,
                        "dc:identifier" if isbn => record.isbn = value,
                        "dc:description" => {
                            if let Some(journal) = value.strip_prefix("掲載誌：") {
                                record.journal = journal.to_string();
                            }
                        }
                        _ => {}
                    }
                    field = None;
                    field_depth = 0;
                    isbn = false;
                    captured.clear();
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !saw_channel {
        return Err(EngineError::Parse("NDL response has no RSS channel".into()));
    }
    Ok(records)
}

impl Engine for NdlSearch {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn is_applicable(&self, query: &Query) -> bool {
        let text = query.query_text();
        if text.trim().is_empty() {
            return false;
        }
        // Its own bang or "!science" asks for it in any language.
        let asked = query
            .engine_refs
            .iter()
            .any(|selected| match selected.category.as_deref() {
                None => selected.name == self.meta.name,
                Some(category) => category == "science",
            });
        asked
            || is_japanese_or_han(&text)
            || text
                .split_whitespace()
                .any(|word| BOOK_WORDS.contains(&word.to_ascii_lowercase().as_str()))
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let pairs: Vec<(&str, String)> = vec![
            ("any", keywords(&query.query_text())),
            ("cnt", FETCH_COUNT.to_string()),
        ];
        Ok(
            EngineRequest::get(format!("{SEARCH_URL}?{}", query_string(&pairs)))
                .header("Accept", "application/rss+xml"),
        )
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        super::check_status(response, "NDL Search")?;
        let mut results = Vec::new();
        for record in parse_records(&response.text())? {
            if record.title.is_empty()
                || !OPEN_DATASETS
                    .iter()
                    .any(|prefix| record.link.starts_with(prefix))
            {
                continue;
            }
            let creators = record.creators.join("; ");
            let content = [
                &record.category,
                &creators,
                &record.publisher,
                &record.date,
                &record.journal,
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" | ");
            results.push(
                ResultBuilder::new(record.link, record.title)
                    .content(content)
                    .author(creators)
                    .published_date(record.date)
                    .metadata("publisher", record.publisher)
                    .metadata("journal", record.journal)
                    .metadata("isbn", record.isbn)
                    // CC BY and the API terms require naming the source.
                    .metadata("source", "国立国会図書館サーチ (CC BY)")
                    .build(),
            );
            if results.len() == MAX_RESULTS {
                break;
            }
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineRegistry;
    use crate::query::EngineRef;

    const FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcndl="http://ndl.go.jp/dcndl/terms/" version="2.0">
  <channel>
    <title>夏目漱石 - 国立国会図書館サーチ OpenSearch</title>
    <link>https://ndlsearch.ndl.go.jp/api/opensearch</link>
    <item>
      <title>吾輩は猫である &amp; 他</title>
      <link>https://ndlsearch.ndl.go.jp/books/R100000002-I000001</link>
      <description><![CDATA[<p>ignored</p>]]></description>
      <category>図書</category>
      <category>紙</category>
      <dc:title>吾輩は猫である</dc:title>
      <dc:creator>夏目, 漱石</dc:creator>
      <dc:publisher>新潮社</dc:publisher>
      <dc:date xsi:type="dcterms:W3CDTF">2003</dc:date>
      <dcterms:issued>2003.6</dcterms:issued>
      <dc:identifier xsi:type="dcndl:ISBN">978-4-10-101001-4</dc:identifier>
      <dc:identifier xsi:type="dcndl:NDLBibID">000001</dc:identifier>
    </item>
    <item>
      <title>漱石論</title>
      <link>https://ndlsearch.ndl.go.jp/books/R000000004-I000002</link>
      <category>記事</category>
      <dc:description>掲載誌：文学研究 1 p.1-10</dc:description>
    </item>
    <item>
      <title>他機関の資料</title>
      <link>https://ndlsearch.ndl.go.jp/books/R100000136-I000003</link>
    </item>
  </channel>
</rss>"#;

    fn engine() -> Arc<NdlSearch> {
        NdlSearch::from_config(&EngineConfig::new(
            "ndl search",
            "ndl_search",
            "ndl",
            &["general"],
        ))
        .unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &EngineRegistry::default(), &[])
    }

    #[test]
    fn parses_open_dataset_records_only() {
        let response = EngineResponse::new(200, SEARCH_URL, FIXTURE.as_bytes().to_vec());
        let items = engine().parse(&response, &query("夏目漱石")).unwrap();
        let [EngineItem::Result(book), EngineItem::Result(article)] = items.as_slice() else {
            panic!("expected two records");
        };
        assert_eq!(book.title, "吾輩は猫である & 他");
        assert_eq!(
            book.url,
            "https://ndlsearch.ndl.go.jp/books/R100000002-I000001"
        );
        assert_eq!(book.content, "図書 | 夏目, 漱石 | 新潮社 | 2003");
        assert_eq!(book.published_date.as_deref(), Some("2003"));
        assert_eq!(book.metadata["isbn"], "978-4-10-101001-4");
        assert_eq!(article.content, "記事 | 文学研究 1 p.1-10");
        assert!(article.metadata["source"].contains("CC BY"));
    }

    #[test]
    fn answers_japanese_and_book_queries_but_not_plain_english() {
        for text in [
            "夏目漱石",
            "量子コンピュータ 入門",
            "漢字",
            "rust book",
            "isbn 9784101010014",
        ] {
            assert!(engine().is_applicable(&query(text)), "{text}");
        }
        for text in ["rust async runtime", "파이썬 입문", ""] {
            assert!(!engine().is_applicable(&query(text)), "{text}");
        }
        let mut selected = query("quantum computing");
        for (name, category, applies) in [
            ("ndl search", None, true),
            ("arxiv", Some("science"), true),
            ("ndl search", Some("general"), false),
        ] {
            selected.engine_refs = vec![EngineRef {
                name: name.into(),
                category: category.map(str::to_owned),
            }];
            assert_eq!(engine().is_applicable(&selected), applies, "{category:?}");
        }
    }

    #[test]
    fn sends_keywords_without_request_phrasing() {
        let request = engine()
            .build_request(&query("機械学習とは おすすめ 本"), 1)
            .unwrap();
        assert_eq!(
            request.url,
            format!("{SEARCH_URL}?any=%E6%A9%9F%E6%A2%B0%E5%AD%A6%E7%BF%92&cnt=20")
        );
        assert_eq!(keywords("夏目漱石について調べる"), "夏目漱石");
        assert_eq!(keywords("夏目漱石 について調べる"), "夏目漱石");
        assert_eq!(keywords("夏目漱石について調べる 作品"), "夏目漱石 作品");
        assert_eq!(keywords("夏目漱石について"), "夏目漱石");
        assert_eq!(keywords("夏目漱石とは何か？"), "夏目漱石");
    }

    #[test]
    fn failures_and_non_feeds_are_errors() {
        let limited = EngineResponse::new(429, SEARCH_URL, Vec::new());
        assert!(matches!(
            engine().parse(&limited, &query("x")),
            Err(EngineError::TooManyRequests)
        ));
        let page = EngineResponse::new(200, SEARCH_URL, b"<html></html>".to_vec());
        assert!(matches!(
            engine().parse(&page, &query("x")),
            Err(EngineError::Parse(_))
        ));
        let empty = EngineResponse::new(
            200,
            SEARCH_URL,
            b"<rss><channel/><channel></channel></rss>".to_vec(),
        );
        assert!(engine().parse(&empty, &query("x")).unwrap().is_empty());
    }
}
