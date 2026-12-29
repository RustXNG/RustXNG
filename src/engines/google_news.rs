// SPDX-License-Identifier: AGPL-3.0-or-later
//! Google News RSS search.
// engine-id: google_news

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::{Query, TimeRange};
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["news"],
    shortcut: "gn",
    paging: false,
    time_range_support: true,
    safesearch: false,
    language_support: true,
    weight: 1.0,
    timeout: 4.0,
};

const SEARCH_URL: &str = "https://news.google.com/rss/search";

pub struct GoogleNews {
    meta: EngineMeta,
}

impl GoogleNews {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

impl Engine for GoogleNews {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let mut text = query.query_text();
        if let Some(range) = query.time_range {
            text.push_str(match range {
                TimeRange::Day => " when:1d",
                TimeRange::Week => " when:7d",
                TimeRange::Month => " when:30d",
                TimeRange::Year => " when:1y",
            });
        }
        let (hl, gl, ceid) = match locale_language(&query.locale).as_str() {
            "ja" => ("ja", "JP", "JP:ja"),
            "ko" => ("ko", "KR", "KR:ko"),
            "zh" => ("zh-CN", "CN", "CN:zh-Hans"),
            "de" => ("de", "DE", "DE:de"),
            "fr" => ("fr", "FR", "FR:fr"),
            "es" => ("es", "ES", "ES:es"),
            _ => ("en-US", "US", "US:en"),
        };
        let pairs = [
            ("q", text),
            ("hl", hl.into()),
            ("gl", gl.into()),
            ("ceid", ceid.into()),
        ];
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
        super::check_status(response, "google_news")?;
        let mut results = Vec::new();
        for item in parse_rss(&response.text())?.into_iter().take(20) {
            if !is_http_url(&item.link) || url::Url::parse(&item.link).is_err() {
                continue;
            }
            let source = item.source.unwrap_or_default();
            let mut title = item.title.as_str();
            if !source.is_empty() {
                title = title
                    .strip_suffix(&format!(" - {source}"))
                    .unwrap_or(title)
                    .trim_end();
            }
            if title.is_empty() {
                continue;
            }
            let content = if source.is_empty() {
                strip_tags(&item.description).chars().take(240).collect()
            } else {
                source
            };
            results.push(
                ResultBuilder::new(item.link, title)
                    .content(content)
                    .published_date(item.pub_date.unwrap_or_default())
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

    fn engine() -> Arc<GoogleNews> {
        GoogleNews::from_config(&EngineConfig::new(
            "google news",
            "google_news",
            "gn",
            &["news"],
        ))
        .unwrap()
    }

    fn query() -> Query {
        Query::parse("rust", &EngineRegistry::default(), &[])
    }

    #[test]
    fn maps_locales_to_news_editions() {
        let mut query = query();
        for (locale, edition) in [
            ("ja-JP", "hl=ja&gl=JP&ceid=JP%3Aja"),
            ("ko", "hl=ko&gl=KR&ceid=KR%3Ako"),
            ("zh-TW", "hl=zh-CN&gl=CN&ceid=CN%3Azh-Hans"),
            ("de", "hl=de&gl=DE&ceid=DE%3Ade"),
            ("fr", "hl=fr&gl=FR&ceid=FR%3Afr"),
            ("es", "hl=es&gl=ES&ceid=ES%3Aes"),
            ("all", "hl=en-US&gl=US&ceid=US%3Aen"),
        ] {
            query.locale = locale.into();
            let request = engine().build_request(&query, 2).unwrap();
            assert_eq!(request.url, format!("{SEARCH_URL}?q=rust&{edition}"));
            assert_eq!(
                request.headers["accept"],
                "application/rss+xml, application/xml;q=0.9"
            );
        }
    }

    #[test]
    fn encodes_time_range_in_search_text() {
        let mut query = query();
        for (range, window) in [
            (TimeRange::Day, "1d"),
            (TimeRange::Week, "7d"),
            (TimeRange::Month, "30d"),
            (TimeRange::Year, "1y"),
        ] {
            query.time_range = Some(range);
            let request = engine().build_request(&query, 1).unwrap();
            assert!(request.url.contains(&format!("?q=rust%20when%3A{window}&")));
        }
    }

    fn parse(xml: &str) -> Result<Vec<EngineItem>, EngineError> {
        engine().parse(
            &EngineResponse::new(200, SEARCH_URL, xml.as_bytes().to_vec()),
            &query(),
        )
    }

    #[test]
    fn decodes_entities_and_removes_only_the_matching_source_suffix() {
        let xml = r#"<rss><channel><item>
            <title>Rust &amp; Web - A &amp; B</title>
            <link>https://example.org/article?a=1&amp;b=2</link>
            <pubDate>Sat, 17 Oct 2026 03:00:00 GMT</pubDate>
            <source url="https://example.org/">A &amp; B</source>
            <description>&lt;a href="https://example.org/"&gt;Related&lt;/a&gt;</description>
        </item><item>
            <title>Other - News</title><link>http://example.net/</link>
            <description><![CDATA[<b>Short</b> summary]]></description>
        </item></channel></rss>"#;
        let items = parse(xml).unwrap();
        let [EngineItem::Result(a), EngineItem::Result(b)] = items.as_slice() else {
            panic!("expected two stories");
        };
        assert_eq!(a.title, "Rust & Web");
        assert_eq!(a.url, "https://example.org/article?a=1&b=2");
        assert_eq!(a.content, "A & B");
        assert_eq!(
            a.published_date.as_deref(),
            Some("Sat, 17 Oct 2026 03:00:00 GMT")
        );
        assert_eq!(b.title, "Other - News");
        assert_eq!(b.content, "Short summary");
        assert!(b.published_date.is_none());
    }

    #[test]
    fn rejects_invalid_links_and_limits_feed_items() {
        for link in [
            "javascript:alert(1)",
            "ftp://example.org/",
            "//example.org/",
            "https://",
        ] {
            let xml = format!("<rss><item><title>Story</title><link>{link}</link></item></rss>");
            assert!(parse(&xml).unwrap().is_empty());
        }
        let items = "<item><title>Story</title><link>https://example.org/</link></item>".repeat(21);
        assert_eq!(parse(&format!("<rss>{items}</rss>")).unwrap().len(), 20);
        assert!(matches!(
            parse("<rss><item></rss>"),
            Err(EngineError::Parse(_))
        ));
    }
}
