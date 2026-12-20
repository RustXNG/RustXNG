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
            limit,
        }))
    }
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
        let mut request = EngineRequest::post(BASE_URL)
            .header("Accept", "application/json")
            .json_body(serde_json::json!({"query":query, "index":{"id":"web","highlights":{}}, "limit":self.limit}));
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
        if response.status != 200 {
            return Err(EngineError::Message(format!(
                "Context.dev returned HTTP {}",
                response.status
            )));
        }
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
            results.push(
                ResultBuilder::new(url, title)
                    .content(strip_tags(&content))
                    .build(),
            );
        }
        Ok(results)
    }
}
