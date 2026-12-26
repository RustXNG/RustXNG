//! Firecrawl Search API (v2). Requires an operator key; billed in credits.
//!
//! The v1 endpoints were shut down and answer HTTP 410.
// engine-id: firecrawl

use std::sync::Arc;

use reqwest::header::{AUTHORIZATION, HeaderValue};

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::{Query, TimeRange};
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "fc",
    paging: false,
    time_range_support: true,
    safesearch: false,
    language_support: false,
    weight: 2.0,
    timeout: 10.0,
};

const SEARCH_URL: &str = "https://api.firecrawl.dev/v2/search";
/// The API rejects longer queries.
const MAX_QUERY_CHARS: usize = 500;
const SNIPPET_CHARS: usize = 500;

/// Firecrawl web search.
pub struct Firecrawl {
    meta: EngineMeta,
    authorization: HeaderValue,
    limit: i64,
    include_domains: Vec<String>,
    exclude_domains: Vec<String>,
}

impl Firecrawl {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let authorization = super::search_bearer(config, "FIRECRAWL_API_KEY")?;
        let include_domains = super::domain_option(config, "include_domains", 100)?;
        let exclude_domains = super::domain_option(config, "exclude_domains", 100)?;
        if !include_domains.is_empty() && !exclude_domains.is_empty() {
            return Err("firecrawl accepts include_domains or exclude_domains, not both".into());
        }
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            authorization,
            limit: super::count_option(config, "max_results", 100)?.unwrap_or(10),
            include_domains,
            exclude_domains,
        }))
    }
}

impl Engine for Firecrawl {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let text: String = query.query_text().chars().take(MAX_QUERY_CHARS).collect();
        if text.trim().is_empty() {
            return Err(EngineError::Message(
                "firecrawl requires a non-empty query".into(),
            ));
        }
        let mut body = serde_json::json!({
            "query": text,
            "limit": self.limit,
            "sources": ["web"],
        });
        let region = locale_region(&query.locale);
        if region != "all" {
            body["country"] = region.to_uppercase().into();
        }
        if let Some(range) = query.time_range {
            body["tbs"] = match range {
                TimeRange::Day => "qdr:d",
                TimeRange::Week => "qdr:w",
                TimeRange::Month => "qdr:m",
                TimeRange::Year => "qdr:y",
            }
            .into();
        }
        if !self.include_domains.is_empty() {
            body["includeDomains"] = self.include_domains.clone().into();
        }
        if !self.exclude_domains.is_empty() {
            body["excludeDomains"] = self.exclude_domains.clone().into();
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
        super::check_status(response, "Firecrawl")?;
        let json = response.json()?;
        if json["success"] == false {
            return Err(EngineError::Message(format!(
                "Firecrawl error: {}",
                json_str(&json, "error")
            )));
        }
        // v2 groups results by source; a flat list is also accepted.
        let items = json["data"]["web"]
            .as_array()
            .or_else(|| json["data"].as_array())
            .ok_or_else(|| EngineError::Parse("missing Firecrawl results".into()))?;
        let mut results = Vec::new();
        for item in items {
            let url = json_str(item, "url");
            if !is_http_url(&url) {
                continue;
            }
            let title = strip_tags(&json_str(item, "title"));
            let title = if title.is_empty() { url.clone() } else { title };
            let mut content = strip_tags(&json_str(item, "description"));
            if content.is_empty() {
                content = json_str(item, "markdown")
                    .chars()
                    .take(SNIPPET_CHARS)
                    .collect();
            }
            results.push(ResultBuilder::new(url, title).content(content).build());
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> EngineConfig {
        let mut config = EngineConfig::new("firecrawl", "firecrawl", "fc", &["general"]);
        config.api_key = Some("KEY".into());
        config
    }

    fn query() -> Query {
        Query::parse("rust", &crate::engine::EngineRegistry::default(), &[])
    }

    #[test]
    fn builds_the_v2_request() {
        let engine = Firecrawl::from_config(&config()).unwrap();
        let request = engine.build_request(&query(), 1).unwrap();
        assert_eq!(request.url, "https://api.firecrawl.dev/v2/search");
        assert_eq!(request.headers[AUTHORIZATION], "Bearer KEY");
        assert!(request.headers[AUTHORIZATION].is_sensitive());
        assert_eq!(
            request.json.unwrap(),
            json!({"query": "rust", "limit": 10, "sources": ["web"]})
        );
        let mut config = config();
        config.extra.insert("max_results".into(), 5.into());
        config
            .extra
            .insert("include_domains".into(), vec!["docs.rs"].into());
        let engine = Firecrawl::from_config(&config).unwrap();
        let mut query = query();
        query.locale = "ja-JP".into();
        query.time_range = Some(TimeRange::Day);
        assert_eq!(
            engine.build_request(&query, 1).unwrap().json.unwrap(),
            json!({"query": "rust", "limit": 5, "sources": ["web"], "country": "JP",
                   "tbs": "qdr:d", "includeDomains": ["docs.rs"]})
        );
        config
            .extra
            .insert("exclude_domains".into(), vec!["a.test"].into());
        assert!(Firecrawl::from_config(&config).is_err());
    }

    #[test]
    fn parses_grouped_results_with_markdown_fallback() {
        let body = json!({"success": true, "data": {"web": [
            {"title": "A", "url": "https://a.test", "description": "d"},
            {"url": "https://b.test", "markdown": "# Heading"},
            {"title": "C", "url": "ftp://c.test"}
        ]}});
        let engine = Firecrawl::from_config(&config()).unwrap();
        let response = EngineResponse::new(200, SEARCH_URL, body.to_string().into_bytes());
        let items = engine.parse(&response, &query()).unwrap();
        let [EngineItem::Result(first), EngineItem::Result(second)] = items.as_slice() else {
            panic!("expected two results");
        };
        assert_eq!(first.content, "d");
        assert_eq!(second.title, "https://b.test");
        assert_eq!(second.content, "# Heading");
    }

    #[test]
    fn reports_failures() {
        let engine = Firecrawl::from_config(&config()).unwrap();
        let unpaid = EngineResponse::new(402, SEARCH_URL, b"{}".to_vec());
        assert!(matches!(
            engine.parse(&unpaid, &query()),
            Err(EngineError::AccessDenied)
        ));
        let refused = EngineResponse::new(
            200,
            SEARCH_URL,
            br#"{"success":false,"error":"x"}"#.to_vec(),
        );
        assert!(matches!(
            engine.parse(&refused, &query()),
            Err(EngineError::Message(_))
        ));
        let odd = EngineResponse::new(200, SEARCH_URL, b"{}".to_vec());
        assert!(matches!(
            engine.parse(&odd, &query()),
            Err(EngineError::Parse(_))
        ));
    }
}
