// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zenn article search.
// engine-id: zenn

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::{Query, TimeRange};
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["it"],
    shortcut: "zn",
    paging: true,
    time_range_support: true,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 4.0,
};

const SEARCH_URL: &str = "https://zenn.dev/api/search";

pub struct Zenn {
    meta: EngineMeta,
}

impl Zenn {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

impl Engine for Zenn {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let order = match query.time_range {
            Some(TimeRange::Day | TimeRange::Week) => "daily",
            _ => "alltime",
        };
        let pairs = [
            ("q", query.query_text()),
            ("order", order.into()),
            ("source", "articles".into()),
            ("page", pageno.max(1).to_string()),
        ];
        Ok(
            EngineRequest::get(format!("{SEARCH_URL}?{}", query_string(&pairs)))
                .header("Accept", "application/json"),
        )
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        super::check_status(response, "zenn")?;
        let json = response.json()?;
        let articles = json["articles"]
            .as_array()
            .ok_or_else(|| EngineError::Parse("missing Zenn articles array".into()))?;
        let mut results = Vec::new();
        for article in articles.iter().take(20) {
            let Some(title) = article["title"].as_str().filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let Some(path) = article["path"].as_str() else {
                continue;
            };
            if path.contains('\\') || path.contains(char::is_control) {
                continue;
            }
            let url = if path.starts_with('/') && !path.starts_with("//") {
                format!("https://zenn.dev{path}")
            } else if path.starts_with("https://zenn.dev/") {
                path.to_owned()
            } else {
                continue;
            };
            let author = ["name", "username"]
                .into_iter()
                .filter_map(|key| article["user"][key].as_str())
                .map(str::trim)
                .find(|s| !s.is_empty())
                .unwrap_or("Zenn");
            let article_type = article["article_type"].as_str().unwrap_or("tech");
            let likes = article["liked_count"].as_u64().unwrap_or_default();
            let chars = article["body_letters_count"].as_u64().unwrap_or_default();
            let mut result = ResultBuilder::new(url, title)
                .author(author)
                .content(format!(
                    "Zenn {article_type} by {author} ({likes} likes, ~{chars} chars)"
                ));
            if let Some(date) = article["published_at"].as_str() {
                result = result.published_date(date.split_once('T').map_or(date, |(day, _)| day));
            }
            results.push(result.build());
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineRegistry;

    fn engine() -> Arc<Zenn> {
        Zenn::from_config(&EngineConfig::new("zenn", "zenn", "zn", &["it"])).unwrap()
    }

    fn query() -> Query {
        Query::parse("rust & wasm", &EngineRegistry::default(), &[])
    }

    #[test]
    fn pages_and_orders_articles() {
        let mut query = query();
        for (range, page, order) in [
            (None, 0, "alltime"),
            (Some(TimeRange::Day), 1, "daily"),
            (Some(TimeRange::Week), 2, "daily"),
            (Some(TimeRange::Month), 3, "alltime"),
            (Some(TimeRange::Year), 4, "alltime"),
        ] {
            query.time_range = range;
            let request = engine().build_request(&query, page).unwrap();
            assert_eq!(request.headers["accept"], "application/json");
            assert_eq!(
                request.url,
                format!(
                    "{SEARCH_URL}?q=rust%20%26%20wasm&order={order}&source=articles&page={}",
                    page.max(1)
                )
            );
        }
    }

    #[test]
    fn parses_articles_and_author_fallbacks() {
        let body = r#"{"articles":[
            {"path":"/dev/articles/abc","title":"Rust 入門","article_type":"idea",
             "user":{"name":"Ada","username":"dev"},"liked_count":12,"body_letters_count":345,
             "published_at":"2026-11-01T12:00:00+09:00"},
            {"path":"https://zenn.dev/b/articles/def","title":"B","user":{"name":" ","username":"b"}},
            {"path":"/c/articles/ghi","title":"C"},
            {"path":"/empty","title":" "}
        ]}"#;
        let response = EngineResponse::new(200, SEARCH_URL, body.as_bytes().to_vec());
        let items = engine().parse(&response, &query()).unwrap();
        let [
            EngineItem::Result(a),
            EngineItem::Result(b),
            EngineItem::Result(c),
        ] = items.as_slice()
        else {
            panic!("expected three articles");
        };
        assert_eq!(a.title, "Rust 入門");
        assert_eq!(a.url, "https://zenn.dev/dev/articles/abc");
        assert_eq!(a.content, "Zenn idea by Ada (12 likes, ~345 chars)");
        assert_eq!(a.published_date.as_deref(), Some("2026-11-01"));
        assert_eq!(b.url, "https://zenn.dev/b/articles/def");
        assert_eq!(b.author.as_deref(), Some("b"));
        assert_eq!(c.author.as_deref(), Some("Zenn"));
        assert!(c.published_date.is_none());
    }

    #[test]
    fn rejects_external_and_invalid_paths() {
        let body = r#"{"articles":[
            {"path":"//example.org/a","title":"A"},
            {"path":"https://zenn.dev.example.org/a","title":"B"},
            {"path":"http://zenn.dev/a","title":"C"},
            {"path":"javascript:alert(1)","title":"D"},
            {"path":"relative","title":"E"},
            {"path":"/\\example.org/a","title":"F"}
        ]}"#;
        let response = EngineResponse::new(200, SEARCH_URL, body.as_bytes().to_vec());
        assert!(engine().parse(&response, &query()).unwrap().is_empty());
    }

    #[test]
    fn checks_status_before_decoding_json() {
        let parse =
            |status| engine().parse(&EngineResponse::new(status, SEARCH_URL, vec![]), &query());
        assert!(matches!(parse(429), Err(EngineError::TooManyRequests)));
        assert!(matches!(parse(403), Err(EngineError::AccessDenied)));
        assert!(matches!(parse(200), Err(EngineError::Parse(_))));
    }
}
