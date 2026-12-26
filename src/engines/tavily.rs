//! Tavily Search API. Requires an operator key; billed in credits.
// engine-id: tavily

use std::sync::Arc;

use reqwest::header::{AUTHORIZATION, HeaderValue};

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "tvly",
    paging: false,
    time_range_support: true,
    safesearch: true,
    language_support: false,
    weight: 2.0,
    timeout: 8.0,
};

const SEARCH_URL: &str = "https://api.tavily.com/search";

/// Tavily web search.
pub struct Tavily {
    meta: EngineMeta,
    authorization: HeaderValue,
    depth: String,
    topic: String,
    max_results: i64,
    include_domains: Vec<String>,
    exclude_domains: Vec<String>,
}

impl Tavily {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let authorization = super::search_bearer(config, "TAVILY_API_KEY")?;
        let depth = config.opt_str("search_depth").unwrap_or("basic");
        if !matches!(depth, "basic" | "advanced" | "fast" | "ultra-fast") {
            return Err("invalid tavily search_depth".into());
        }
        let topic = config.opt_str("topic").unwrap_or("general");
        if !matches!(topic, "general" | "news" | "finance") {
            return Err("invalid tavily topic".into());
        }
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            authorization,
            depth: depth.to_owned(),
            topic: topic.to_owned(),
            max_results: super::count_option(config, "max_results", 20)?.unwrap_or(10),
            include_domains: super::domain_option(config, "include_domains", 300)?,
            exclude_domains: super::domain_option(config, "exclude_domains", 150)?,
        }))
    }
}

impl Engine for Tavily {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let text = query.query_text();
        if text.trim().is_empty() {
            return Err(EngineError::Message(
                "tavily requires a non-empty query".into(),
            ));
        }
        let mut body = serde_json::json!({
            "query": text,
            "search_depth": self.depth,
            "topic": self.topic,
            "max_results": self.max_results,
            "include_published_date": true,
        });
        if let Some(range) = query.time_range {
            body["time_range"] = range.as_str().into();
        }
        if !self.include_domains.is_empty() {
            body["include_domains"] = self.include_domains.clone().into();
        }
        if !self.exclude_domains.is_empty() {
            body["exclude_domains"] = self.exclude_domains.clone().into();
        }
        // The fast depths reject safe_search.
        if query.safesearch > 0 && matches!(self.depth.as_str(), "basic" | "advanced") {
            body["safe_search"] = true.into();
        }
        let mut request = EngineRequest::post(SEARCH_URL)
            .header("Accept", "application/json")
            .json_body(body);
        request
            .headers
            .insert(AUTHORIZATION, self.authorization.clone());
        Ok(request)
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        // 432 and 433 are plan and pay-as-you-go limits.
        if matches!(response.status, 432 | 433) {
            return Err(EngineError::TooManyRequests);
        }
        super::check_status(response, "Tavily")?;
        let json = response.json()?;
        let items = json["results"]
            .as_array()
            .ok_or_else(|| EngineError::Parse("missing Tavily results".into()))?;
        let mut results = Vec::new();
        for item in items {
            let url = json_str(item, "url");
            if !is_http_url(&url) {
                continue;
            }
            let title = strip_tags(&json_str(item, "title"));
            let title = if title.is_empty() { url.clone() } else { title };
            let mut builder =
                ResultBuilder::new(url, title).content(strip_tags(&json_str(item, "content")));
            if let Some(date) = super::normalize_date(&json_str(item, "published_date")) {
                builder = builder.published_date(date);
            }
            if let Some(score) = item.get("score").and_then(serde_json::Value::as_f64) {
                builder = builder.metadata("relevance", format!("{score:.2}"));
            }
            results.push(builder.build());
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::TimeRange;
    use serde_json::json;

    fn config() -> EngineConfig {
        let mut config = EngineConfig::new("tavily", "tavily", "tvly", &["general"]);
        config.api_key = Some(" KEY ".into());
        config
    }

    fn query() -> Query {
        Query::parse("rust", &crate::engine::EngineRegistry::default(), &[])
    }

    #[test]
    fn builds_the_search_request() {
        let engine = Tavily::from_config(&config()).unwrap();
        let request = engine.build_request(&query(), 1).unwrap();
        assert_eq!(request.url, SEARCH_URL);
        assert_eq!(request.headers[AUTHORIZATION], "Bearer KEY");
        assert!(request.headers[AUTHORIZATION].is_sensitive());
        assert_eq!(
            request.json.unwrap(),
            json!({"query": "rust", "search_depth": "basic", "topic": "general",
                   "max_results": 10, "include_published_date": true})
        );
    }

    #[test]
    fn forwards_filters_and_options() {
        let mut config = config();
        config
            .extra
            .insert("search_depth".into(), "advanced".into());
        config.extra.insert("topic".into(), "news".into());
        config.extra.insert("max_results".into(), 5.into());
        config
            .extra
            .insert("include_domains".into(), vec!["docs.rs"].into());
        config
            .extra
            .insert("exclude_domains".into(), vec!["example.com"].into());
        let engine = Tavily::from_config(&config).unwrap();
        let mut query = query();
        query.time_range = Some(TimeRange::Month);
        query.safesearch = 2;
        let body = engine.build_request(&query, 1).unwrap().json.unwrap();
        assert_eq!(body["search_depth"], "advanced");
        assert_eq!(body["topic"], "news");
        assert_eq!(body["max_results"], 5);
        assert_eq!(body["time_range"], "month");
        assert_eq!(body["include_domains"], json!(["docs.rs"]));
        assert_eq!(body["exclude_domains"], json!(["example.com"]));
        assert_eq!(body["safe_search"], true);
    }

    #[test]
    fn rejects_invalid_options() {
        for (key, value) in [
            ("search_depth", toml::Value::from("deep")),
            ("topic", "sports".into()),
            ("max_results", 21.into()),
            ("include_domains", vec!["not a host"].into()),
        ] {
            let mut config = config();
            config.extra.insert(key.into(), value);
            assert!(Tavily::from_config(&config).is_err(), "{key}");
        }
    }

    #[test]
    fn parses_results_and_dates() {
        let body = json!({"results": [
            {"title": "Rust", "url": "https://example.org", "content": "<b>language</b>",
             "score": 0.912, "published_date": "Tue, 1 Dec 2026 10:00:00 GMT"},
            {"url": "ftp://example.org"},
            {"url": "http://example.org/b", "published_date": null}
        ]});
        let engine = Tavily::from_config(&config()).unwrap();
        let response = EngineResponse::new(200, SEARCH_URL, body.to_string().into_bytes());
        let items = engine.parse(&response, &query()).unwrap();
        let [EngineItem::Result(first), EngineItem::Result(second)] = items.as_slice() else {
            panic!("expected two results");
        };
        assert_eq!(first.content, "language");
        assert_eq!(
            first.published_date.as_deref(),
            Some("2026-12-01T10:00:00+00:00")
        );
        assert_eq!(first.metadata["relevance"], "0.91");
        assert_eq!(second.title, "http://example.org/b");
        assert!(second.published_date.is_none());
    }

    #[test]
    fn statuses_are_checked_before_parsing() {
        let engine = Tavily::from_config(&config()).unwrap();
        for status in [429, 432, 433] {
            let response = EngineResponse::new(status, SEARCH_URL, b"limit".to_vec());
            assert!(matches!(
                engine.parse(&response, &query()),
                Err(EngineError::TooManyRequests)
            ));
        }
        let response = EngineResponse::new(401, SEARCH_URL, Vec::new());
        assert!(matches!(
            engine.parse(&response, &query()),
            Err(EngineError::AccessDenied)
        ));
    }
}
