//! Linkup Search API.
// engine-id: linkup

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use std::sync::Arc;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "lnk",
    paging: false,
    time_range_support: true,
    safesearch: false,
    language_support: false,
    weight: 2.0,
    timeout: 10.0,
};

pub struct Linkup {
    meta: EngineMeta,
    authorization: HeaderValue,
    depth: String,
    max_results: Option<i64>,
    include_domains: Vec<String>,
    exclude_domains: Vec<String>,
}

impl Linkup {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let authorization = super::search_bearer(config, "LINKUP_API_KEY")?;
        let depth = config.opt_str("depth").unwrap_or("standard");
        if !matches!(depth, "flash" | "fast" | "standard" | "deep") {
            return Err("invalid linkup depth".into());
        }

        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            authorization,
            depth: depth.to_owned(),
            max_results: super::count_option(config, "max_results", 20)?,
            include_domains: super::domain_option(config, "include_domains", 100)?,
            exclude_domains: super::domain_option(config, "exclude_domains", 100)?,
        }))
    }
}

impl Engine for Linkup {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let text = query.query_text();
        if text.trim().is_empty() {
            return Err(EngineError::Message(
                "linkup requires a non-empty query".into(),
            ));
        }
        let base = self
            .meta
            .base_url
            .as_deref()
            .unwrap_or("https://api.linkup.so")
            .trim()
            .trim_end_matches('/');
        let endpoint = if base.ends_with("/search") {
            base.to_owned()
        } else if base.ends_with("/v1") {
            format!("{base}/search")
        } else {
            format!("{base}/v1/search")
        };
        let mut body =
            serde_json::json!({"q": text, "depth": self.depth, "outputType": "searchResults"});
        if let Some(since) = crate::query::TimeRange::since(query.time_range) {
            body["fromDate"] = since.format("%Y-%m-%d").to_string().into();
        }
        if let Some(max_results) = self.max_results {
            body["maxResults"] = max_results.into();
        }
        if !self.include_domains.is_empty() {
            body["includeDomains"] = self.include_domains.clone().into();
        }
        if !self.exclude_domains.is_empty() {
            body["excludeDomains"] = self.exclude_domains.clone().into();
        }
        let mut request = EngineRequest::post(endpoint)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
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
        super::check_status(response, "Linkup")?;
        let json = response.json()?;
        let items = json["results"]
            .as_array()
            .ok_or_else(|| EngineError::Parse("missing Linkup results".into()))?;
        let mut results = Vec::new();
        for item in items {
            let url = json_str(item, "url");
            if !is_http_url(&url) {
                continue;
            }
            let title = strip_tags(&json_str(item, "name"));
            let title = if title.is_empty() { url.clone() } else { title };
            let mut builder =
                ResultBuilder::new(url, title).content(strip_tags(&json_str(item, "content")));
            let date = json_str(item, "publishedAt");
            if !date.trim().is_empty() {
                builder = builder.published_date(date);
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
        let mut config = EngineConfig::new("linkup", "linkup", "lnk", &["general", "web"]);
        config.api_key = Some(" KEY ".into());
        config
    }

    fn query() -> Query {
        Query::parse("rust", &crate::engine::EngineRegistry::default(), &[])
    }

    #[test]
    fn builds_search_request() {
        let engine = Linkup::from_config(&config()).unwrap();
        let request = engine.build_request(&query(), 1).unwrap();
        assert_eq!(request.url, "https://api.linkup.so/v1/search");
        assert_eq!(request.headers[AUTHORIZATION], "Bearer KEY");
        assert!(request.headers[AUTHORIZATION].is_sensitive());
        assert_eq!(request.headers["accept"], "application/json");
        assert_eq!(request.headers["content-type"], "application/json");
        assert_eq!(
            request.json.unwrap(),
            json!({"q": "rust", "depth": "standard", "outputType": "searchResults"})
        );
    }

    #[test]
    fn supports_overrides_and_time_range() {
        let mut config = config();
        config.base_url = Some("https://example.org/v1/".into());
        config.extra.insert("depth".into(), "deep".into());

        let engine = Linkup::from_config(&config).unwrap();
        let mut query = query();
        query.time_range = Some(TimeRange::Week);
        let before = chrono::Utc::now().date_naive();
        let request = engine.build_request(&query, 1).unwrap();
        assert_eq!(request.url, "https://example.org/v1/search");
        let body = request.json.unwrap();
        assert_eq!(body["depth"], "deep");
        assert_eq!(body["outputType"], "searchResults");
        let date =
            chrono::NaiveDate::parse_from_str(body["fromDate"].as_str().unwrap(), "%Y-%m-%d")
                .unwrap();
        assert!(
            (before..=chrono::Utc::now().date_naive())
                .contains(&(date + chrono::Duration::weeks(1)))
        );
    }

    #[test]
    fn forwards_filters_and_checks_the_status() {
        let mut config = config();
        config.extra.insert("max_results".into(), 4.into());
        config
            .extra
            .insert("include_domains".into(), vec!["docs.rs"].into());
        config
            .extra
            .insert("exclude_domains".into(), vec!["example.com"].into());
        let engine = Linkup::from_config(&config).unwrap();
        let body = engine.build_request(&query(), 1).unwrap().json.unwrap();
        assert_eq!(body["maxResults"], 4);
        assert_eq!(body["includeDomains"], json!(["docs.rs"]));
        assert_eq!(body["excludeDomains"], json!(["example.com"]));
        let limited = EngineResponse::new(429, "https://api.linkup.so/v1/search", Vec::new());
        assert!(matches!(
            engine.parse(&limited, &query()),
            Err(EngineError::TooManyRequests)
        ));
    }

    #[test]
    fn rejects_invalid_options() {
        let mut config = config();
        config.extra.insert("depth".into(), "invalid".into());
        assert!(Linkup::from_config(&config).is_err());
    }

    #[test]
    fn parses_results() {
        let engine = Linkup::from_config(&config()).unwrap();
        let body = json!({"results":[
            {"name": "Rust", "url": "https://example.org", "content": "<b>language</b>", "publishedAt": "2026-01-02"},
            {"url": "ftp://example.org"},
            {"name": "More", "url": "http://example.org/b"}
        ]});
        let response = EngineResponse::new(
            200,
            "https://api.linkup.so/v1/search",
            body.to_string().into_bytes(),
        );
        let results = engine.parse(&response, &query()).unwrap();
        let [EngineItem::Result(first), EngineItem::Result(second)] = results.as_slice() else {
            panic!("unexpected results")
        };
        assert_eq!(first.title, "Rust");
        assert_eq!(first.content, "language");
        assert_eq!(first.published_date.as_deref(), Some("2026-01-02"));
        assert_eq!(second.url, "http://example.org/b");
        assert!(second.content.is_empty());
        assert!(second.published_date.is_none());

        let invalid = EngineResponse::new(200, "https://api.linkup.so/v1/search", b"{".to_vec());
        assert!(matches!(
            engine.parse(&invalid, &query()),
            Err(EngineError::Parse(_))
        ));
    }
}
