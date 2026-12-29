// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hatena Bookmark RSS search.
// engine-id: hatena_bookmark

use std::sync::Arc;

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::{Query, TimeRange};
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["it"],
    shortcut: "hb",
    paging: false,
    time_range_support: true,
    safesearch: true,
    language_support: false,
    weight: 1.0,
    timeout: 4.0,
};

const SEARCH_URL: &str = "https://b.hatena.ne.jp/search/text";

pub struct HatenaBookmark {
    meta: EngineMeta,
}

impl HatenaBookmark {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

#[derive(Default)]
struct FeedItem {
    title: String,
    link: String,
    description: String,
    date: Option<String>,
    bookmark_count: Option<u64>,
}

fn parse_feed(xml: &str) -> Result<Vec<FeedItem>, EngineError> {
    let mut reader = Reader::from_str(xml);
    // Preserve whitespace around entity references until the field finishes.
    reader.config_mut().trim_text(false);
    let mut buffer = Vec::new();
    let mut items = Vec::new();
    let mut item: Option<FeedItem> = None;
    let mut field: Option<&'static str> = None;
    let mut captured = String::new();
    loop {
        let event = reader
            .read_event_into(&mut buffer)
            .map_err(|error| EngineError::Parse(format!("invalid Hatena RSS response: {error}")))?;
        match event {
            Event::Start(start) => {
                let name = start.local_name().as_ref().to_ascii_lowercase();
                if name == "item" {
                    item = Some(FeedItem::default());
                    field = None;
                    captured.clear();
                } else if item.is_some() {
                    field = match name.as_str() {
                        "title" => Some("title"),
                        "link" => Some("link"),
                        "description" => Some("description"),
                        "date" => Some("date"),
                        "bookmarkcount" => Some("bookmarkcount"),
                        _ => None,
                    };
                    if field.is_some() {
                        captured.clear();
                    }
                }
            }
            Event::CData(text) if field.is_some() => {
                let raw = text.into_inner().to_string();
                captured.push_str(&decode_entities(&raw));
            }
            Event::Text(text) if field.is_some() => {
                let raw = text.into_inner().to_string();
                captured.push_str(&decode_entities(&raw));
            }
            Event::GeneralRef(reference) if field.is_some() => {
                captured.push_str(&resolve_reference(&reference));
            }
            Event::End(end) => {
                let name = end.local_name().as_ref().to_ascii_lowercase();
                if name == "item" {
                    if let Some(entry) = item.take() {
                        items.push(entry);
                        if items.len() >= 64 {
                            break;
                        }
                    }
                    field = None;
                    captured.clear();
                } else if let (Some(entry), Some(open)) = (item.as_mut(), field)
                    && name == open
                {
                    let value = clean(&std::mem::take(&mut captured));
                    match open {
                        "title" => entry.title = value,
                        "link" if entry.link.is_empty() => entry.link = value,
                        "description" => entry.description = value,
                        "date" if !value.is_empty() => entry.date = Some(value),
                        "bookmarkcount" => {
                            entry.bookmark_count = value.parse::<u64>().ok().filter(|&n| n > 0);
                        }
                        _ => {}
                    }
                    field = None;
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    Ok(items)
}

fn is_valid_target(link: &str) -> bool {
    if !is_http_url(link) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(link) else {
        return false;
    };
    !parsed
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case("b.hatena.ne.jp"))
}

impl Engine for HatenaBookmark {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let mut pairs = vec![
            ("q", query.query_text()),
            ("mode", "rss".into()),
            // Require >= 3 bookmarks to filter spam and 0-bookmark noise.
            ("users", "3".into()),
            (
                "safe",
                if query.safesearch > 0 { "on" } else { "off" }.into(),
            ),
        ];
        if let Some(range) = query.time_range {
            let date_range = match range {
                TimeRange::Day => "1d",
                TimeRange::Week => "1w",
                TimeRange::Month => "1m",
                TimeRange::Year => "1y",
            };
            pairs.push(("date_range", date_range.into()));
        }
        Ok(
            EngineRequest::get(format!("{SEARCH_URL}?{}", query_string(&pairs)))
                .header("Accept", "application/rss+xml, application/xml;q=0.9"),
        )
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        super::check_status(response, "hatena_bookmark")?;
        let mut results = Vec::new();
        for item in parse_feed(&response.text())?.into_iter().take(20) {
            if item.title.is_empty() || !is_valid_target(&item.link) {
                continue;
            }
            let desc: String = strip_tags(&item.description).chars().take(240).collect();
            let content = match (desc.is_empty(), item.bookmark_count) {
                (false, Some(count)) => format!("{desc} ({count} users)"),
                (true, Some(count)) => format!("{count} Hatena users"),
                (false, None) => desc,
                (true, None) => String::new(),
            };
            results.push(
                ResultBuilder::new(item.link, item.title)
                    .content(content)
                    .published_date(item.date.unwrap_or_default())
                    .build(),
            );
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineRegistry;

    fn engine() -> Arc<HatenaBookmark> {
        HatenaBookmark::from_config(&EngineConfig::new(
            "hatena bookmark",
            "hatena_bookmark",
            "hb",
            &["general", "it"],
        ))
        .unwrap()
    }

    fn query() -> Query {
        Query::parse("rust", &EngineRegistry::default(), &[])
    }

    #[test]
    fn builds_request_with_time_range_and_safesearch() {
        let mut q = query();
        q.safesearch = 0;
        let request = engine().build_request(&q, 1).unwrap();
        assert_eq!(
            request.url,
            format!("{SEARCH_URL}?q=rust&mode=rss&users=3&safe=off")
        );
        assert_eq!(
            request.headers["accept"],
            "application/rss+xml, application/xml;q=0.9"
        );

        q.safesearch = 1;
        for (range, window) in [
            (TimeRange::Day, "1d"),
            (TimeRange::Week, "1w"),
            (TimeRange::Month, "1m"),
            (TimeRange::Year, "1y"),
        ] {
            q.time_range = Some(range);
            let request = engine().build_request(&q, 1).unwrap();
            assert_eq!(
                request.url,
                format!("{SEARCH_URL}?q=rust&mode=rss&users=3&safe=on&date_range={window}")
            );
        }
    }

    fn parse(xml: &str) -> Result<Vec<EngineItem>, EngineError> {
        engine().parse(
            &EngineResponse::new(200, SEARCH_URL, xml.as_bytes().to_vec()),
            &query(),
        )
    }

    #[test]
    fn parses_rdf_feed_with_bookmark_count_date_and_entities() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <rdf:RDF xmlns="http://purl.org/rss/1.0/"
                 xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
                 xmlns:dc="http://purl.org/dc/elements/1.1/"
                 xmlns:hatena="http://www.hatena.ne.jp/info/xmlns#">
          <channel rdf:about="https://b.hatena.ne.jp/search/text?q=rust">
            <title>Hatena Bookmark</title>
            <link>https://b.hatena.ne.jp/</link>
          </channel>
          <item rdf:about="https://example.jp/rust?a=1&amp;b=2">
            <title>Rust &amp; Web 入門</title>
            <link>https://example.jp/rust?a=1&amp;b=2</link>
            <description>&lt;p&gt;メモリ安全&amp;amp;高速&lt;/p&gt;</description>
            <dc:date>2026-10-17T03:00:00+09:00</dc:date>
            <hatena:bookmarkcount>42</hatena:bookmarkcount>
          </item>
          <item rdf:about="https://example.org/notes">
            <title>Notes</title>
            <link>https://example.org/notes</link>
            <description></description>
            <hatena:bookmarkcount>15</hatena:bookmarkcount>
          </item>
        </rdf:RDF>"#;
        let items = parse(xml).unwrap();
        let [EngineItem::Result(a), EngineItem::Result(b)] = items.as_slice() else {
            panic!("expected two items");
        };
        assert_eq!(a.title, "Rust & Web 入門");
        assert_eq!(a.url, "https://example.jp/rust?a=1&b=2");
        assert_eq!(a.content, "メモリ安全&高速 (42 users)");
        assert_eq!(
            a.published_date.as_deref(),
            Some("2026-10-17T03:00:00+09:00")
        );
        assert_eq!(b.title, "Notes");
        assert_eq!(b.content, "15 Hatena users");
        assert!(b.published_date.is_none());
    }

    #[test]
    fn rejects_non_http_and_self_links_and_bounds_items() {
        for link in [
            "javascript:alert(1)",
            "ftp://example.org/",
            "https://b.hatena.ne.jp/entry/s/example.org/",
            "http://B.HATENA.NE.JP/hotentry",
            "https://",
        ] {
            let xml =
                format!("<rdf:RDF><item><title>Story</title><link>{link}</link></item></rdf:RDF>");
            assert!(parse(&xml).unwrap().is_empty(), "accepted {link}");
        }
        let items = "<item><title>Story</title><link>https://example.org/</link></item>".repeat(21);
        assert_eq!(
            parse(&format!("<rdf:RDF>{items}</rdf:RDF>")).unwrap().len(),
            20
        );
    }

    #[test]
    fn maps_http_429_and_403_statuses() {
        let err_429 = engine()
            .parse(&EngineResponse::new(429, SEARCH_URL, Vec::new()), &query())
            .unwrap_err();
        assert!(matches!(err_429, EngineError::TooManyRequests));

        let err_403 = engine()
            .parse(&EngineResponse::new(403, SEARCH_URL, Vec::new()), &query())
            .unwrap_err();
        assert!(matches!(err_403, EngineError::AccessDenied));
    }
}
