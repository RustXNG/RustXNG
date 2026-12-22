//! Optional TinySearch (TinyFish) web search API engine.
// engine-id: tinysearch

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::{Query, TimeRange};
use crate::settings::EngineConfig;
use reqwest::header::{HeaderName, HeaderValue};
use std::sync::Arc;

const BASE_URL: &str = "https://api.search.tinyfish.ai";
// The API accepts page 0 through 10.
const MAX_PAGENO: u32 = 11;
const MAX_QUERY_CHARS: usize = 2000;
const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "tiny",
    paging: true,
    time_range_support: true,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 15.0,
};

pub struct TinySearch {
    meta: EngineMeta,
    api_key: HeaderValue,
}

impl TinySearch {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let key = config
            .api_key
            .as_deref()
            .or_else(|| config.opt_str("api_key"))
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                std::env::var("TINYFISH_API_KEY")
                    .ok()
                    .map(|key| key.trim().to_owned())
                    .filter(|key| !key.is_empty())
            })
            .ok_or_else(|| "tinysearch requires api_key or TINYFISH_API_KEY".to_string())?;
        if !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("invalid tinysearch API key header".to_string());
        }
        let mut api_key = HeaderValue::from_str(&key)
            .map_err(|_| "invalid tinysearch API key header".to_string())?;
        api_key.set_sensitive(true);
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            api_key,
        }))
    }
}

impl Engine for TinySearch {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }
    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let text = query.query_text();
        if text.trim().is_empty() {
            return Err(EngineError::Message(
                "tinysearch requires a non-empty query".into(),
            ));
        }
        if !(1..=MAX_PAGENO).contains(&pageno) {
            return Err(EngineError::Message(format!(
                "tinysearch supports pages 1 to {MAX_PAGENO}"
            )));
        }
        let mut pairs: Vec<(&str, String)> = vec![
            ("query", text.chars().take(MAX_QUERY_CHARS).collect()),
            ("page", (pageno - 1).to_string()),
        ];
        if let Some(range) = query.time_range {
            let minutes = match range {
                TimeRange::Day => 1_440,
                TimeRange::Week => 10_080,
                TimeRange::Month => 43_200,
                TimeRange::Year => 525_600,
            };
            pairs.push(("recency_minutes", minutes.to_string()));
        }
        let mut request = EngineRequest::get(format!("{BASE_URL}?{}", query_string(&pairs)))
            .header("Accept", "application/json")
            .header("X-TF-Client-Name", "rustxng");
        request
            .headers
            .insert(HeaderName::from_static("x-api-key"), self.api_key.clone());
        Ok(request)
    }
    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        if response.status != 200 {
            return Err(EngineError::Message(format!(
                "TinySearch returned HTTP {}",
                response.status
            )));
        }
        let json: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|_| EngineError::Parse("invalid TinySearch JSON response".into()))?;
        let Some(items) = json.get("results").and_then(|value| value.as_array()) else {
            return Ok(Vec::new());
        };
        let mut results = Vec::new();
        for item in items {
            let url = json_str(item, "url");
            if !url.starts_with("https://") && !url.starts_with("http://") {
                continue;
            }
            let title = strip_tags(&json_str(item, "title"));
            let title = if title.is_empty() { url.clone() } else { title };
            results.push(
                ResultBuilder::new(url, title)
                    .content(strip_tags(&json_str(item, "snippet")))
                    .published_date(json_str(item, "date"))
                    .build(),
            );
        }
        Ok(results)
    }
}
