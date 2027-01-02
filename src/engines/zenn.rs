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

fn within_time_range(
    published_at: Option<&str>,
    range: TimeRange,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let Some(raw) = published_at else {
        return false;
    };
    let parsed = chrono::DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .ok()
        .or_else(|| {
            // Only accept strict YYYY-MM-DD ASCII digits; chrono accepts space-padded fields.
            let bytes = raw.as_bytes();
            let strict_date = bytes.len() == 10
                && bytes[4] == b'-'
                && bytes[7] == b'-'
                && bytes
                    .iter()
                    .enumerate()
                    .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
            strict_date
                .then(|| chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok())
                .flatten()
                .and_then(|date| date.and_hms_opt(0, 0, 0))
                .map(|dt| dt.and_utc())
        });
    let Some(published) = parsed else {
        return false;
    };
    let max_age = match range {
        TimeRange::Day => chrono::Duration::days(1),
        TimeRange::Week => chrono::Duration::days(7),
        TimeRange::Month => chrono::Duration::days(30),
        TimeRange::Year => chrono::Duration::days(365),
    };
    let age = now.signed_duration_since(published);
    age >= chrono::Duration::zero() && age <= max_age
}

impl Zenn {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }

    fn parse_with_now(
        &self,
        response: &EngineResponse,
        query: &Query,
        now: chrono::DateTime<chrono::Utc>,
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
            let published_at = article["published_at"].as_str();
            if let Some(range) = query.time_range
                && !within_time_range(published_at, range, now)
            {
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
            if let Some(date) = published_at {
                result = result.published_date(date.split_once('T').map_or(date, |(day, _)| day));
            }
            results.push(result.build());
        }
        Ok(results)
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
        query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        self.parse_with_now(response, query, chrono::Utc::now())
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
    fn filters_articles_by_time_range() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-31T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let body = r#"{"articles":[
            {"path":"/a/articles/day","title":"Day","published_at":"2026-12-30T12:00:00Z"},
            {"path":"/a/articles/week","title":"Week","published_at":"2026-12-26T00:00:00Z"},
            {"path":"/a/articles/month","title":"Month","published_at":"2026-12-10T00:00:00Z"},
            {"path":"/a/articles/year","title":"Year","published_at":"2026-06-01T00:00:00Z"},
            {"path":"/a/articles/old","title":"Old","published_at":"2024-01-01T00:00:00Z"},
            {"path":"/a/articles/padded","title":"Padded","published_at":"2026-12- 9"},
            {"path":"/a/articles/undated","title":"Undated"}
        ]}"#;
        let response = EngineResponse::new(200, SEARCH_URL, body.as_bytes().to_vec());
        let titles = |range: Option<TimeRange>| -> Vec<String> {
            let mut q = query();
            q.time_range = range;
            engine()
                .parse_with_now(&response, &q, now)
                .unwrap()
                .into_iter()
                .filter_map(|item| match item {
                    EngineItem::Result(r) => Some(r.title),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(titles(Some(TimeRange::Day)), vec!["Day"]);
        assert_eq!(titles(Some(TimeRange::Week)), vec!["Day", "Week"]);
        assert_eq!(titles(Some(TimeRange::Month)), vec!["Day", "Week", "Month"]);
        assert_eq!(
            titles(Some(TimeRange::Year)),
            vec!["Day", "Week", "Month", "Year"]
        );
        assert_eq!(titles(None).len(), 7);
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
