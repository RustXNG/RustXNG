//! Optional Context.dev web search with query-relevant Highlights.
// engine-id: context_dev

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use std::sync::Arc;

const BASE_URL: &str = "https://api.context.dev/v1/search";
const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "ctxt",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 15.0,
};

pub struct ContextDev {
    meta: EngineMeta,
    authorization: HeaderValue,
    limit: i64,
    include_domains: Vec<String>,
    exclude_domains: Vec<String>,
}

impl ContextDev {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let key = config
            .api_key
            .as_deref()
            .or_else(|| config.opt_str("api_key"))
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                std::env::var("CONTEXT_DEV_API_KEY")
                    .ok()
                    .map(|key| key.trim().to_owned())
                    .filter(|key| !key.is_empty())
            })
            .ok_or_else(|| "context_dev requires api_key or CONTEXT_DEV_API_KEY".to_string())?;
        let mut authorization = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| "invalid context_dev API key header".to_string())?;
        authorization.set_sensitive(true);
        let limit = config.opt_i64("results_per_page").unwrap_or(10);
        if !(1..=100).contains(&limit) {
            return Err("context_dev results_per_page must be between 1 and 100".to_string());
        }
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            authorization,
            limit: super::count_option(config, "max_results", 100)?.unwrap_or(limit),
            include_domains: super::domain_option(config, "include_domains", 100)?,
            exclude_domains: super::domain_option(config, "exclude_domains", 100)?,
        }))
    }
}

/// Keeps RFC 3339 values as sent, converts other date spellings, drops the rest.
fn rfc3339_date(value: &str) -> Option<String> {
    if chrono::DateTime::parse_from_rfc3339(value).is_ok() {
        return Some(value.to_owned());
    }
    super::normalize_date(value)
}

impl Engine for ContextDev {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }
    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let query = query.query_text();
        if query.trim().is_empty() {
            return Err(EngineError::Message(
                "context_dev requires a non-empty query".into(),
            ));
        }
        let mut body = serde_json::json!({"query":query, "index":{"id":"web","highlights":{}}, "limit":self.limit});
        if !self.include_domains.is_empty() {
            body["includeDomains"] = self.include_domains.clone().into();
        }
        if !self.exclude_domains.is_empty() {
            body["excludeDomains"] = self.exclude_domains.clone().into();
        }
        let mut request = EngineRequest::post(BASE_URL)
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
        super::check_status(response, "Context.dev")?;
        let json: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|_| EngineError::Parse("invalid Context.dev JSON response".into()))?;
        let Some(items) = json.get("results").and_then(|value| value.as_array()) else {
            return Ok(Vec::new());
        };
        let mut results = Vec::new();
        for item in items {
            let url = json_str(item, "url");
            if !url.starts_with("https://") && !url.starts_with("http://") {
                continue;
            }
            let highlights = item
                .get("highlights")
                .and_then(|value| value.as_array())
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|value| value.get("text").and_then(|text| text.as_str()))
                        .filter(|text| !text.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let content = if highlights.is_empty() {
                json_str(item, "description")
            } else {
                highlights
            };
            let title = strip_tags(&json_str(item, "title"));
            let title = if title.is_empty() { url.clone() } else { title };
            // Avoid coercing numbers or booleans into date strings.
            let published = item
                .get("published_at")
                .and_then(serde_json::Value::as_str)
                .and_then(rfc3339_date)
                .unwrap_or_default();
            results.push(
                ResultBuilder::new(url, title)
                    .content(strip_tags(&content))
                    .published_date(published)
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

    fn config() -> EngineConfig {
        let mut config = EngineConfig::new("context_dev", "context_dev", "ctxt", &["general"]);
        config.api_key = Some("KEY".into());
        config
    }

    fn query() -> Query {
        Query::parse("rust", &EngineRegistry::default(), &[])
    }

    #[test]
    fn forwards_filters() {
        let mut config = config();
        config.extra.insert("max_results".into(), 3.into());
        config
            .extra
            .insert("include_domains".into(), vec!["docs.rs"].into());
        config
            .extra
            .insert("exclude_domains".into(), vec!["example.com"].into());
        let engine = ContextDev::from_config(&config).unwrap();
        let body = engine.build_request(&query(), 1).unwrap().json.unwrap();
        assert_eq!(body["limit"], 3);
        assert_eq!(body["includeDomains"], serde_json::json!(["docs.rs"]));
        assert_eq!(body["excludeDomains"], serde_json::json!(["example.com"]));
    }

    #[test]
    fn normalizes_dates_and_reports_statuses() {
        let engine = ContextDev::from_config(&config()).unwrap();
        let body = br#"{"results":[
          {"url":"https://a.test","title":"A","published_at":"2017-06-12T00:00:00.000Z"},
          {"url":"https://b.test","title":"B","published_at":"recently"},
          {"url":"https://c.test","title":"C","published_at":2017}
        ]}"#;
        let response = EngineResponse::new(200, BASE_URL, body.to_vec());
        let dates: Vec<_> = engine
            .parse(&response, &query())
            .unwrap()
            .into_iter()
            .map(|item| match item {
                EngineItem::Result(result) => result.published_date,
                _ => panic!("expected results"),
            })
            .collect();
        assert_eq!(
            dates,
            [Some("2017-06-12T00:00:00.000Z".to_string()), None, None]
        );
        let limited = EngineResponse::new(429, BASE_URL, Vec::new());
        assert!(matches!(
            engine.parse(&limited, &query()),
            Err(EngineError::TooManyRequests)
        ));
    }
}
