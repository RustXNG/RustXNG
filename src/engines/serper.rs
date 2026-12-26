//! Serper.dev Google Search API. Requires an operator key; billed in credits.
// engine-id: serper

use std::sync::Arc;

use reqwest::header::{HeaderName, HeaderValue};

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::{Query, TimeRange};
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "srp",
    paging: true,
    time_range_support: true,
    safesearch: false,
    language_support: true,
    weight: 2.0,
    timeout: 6.0,
};

const SEARCH_URL: &str = "https://google.serper.dev/search";

/// Serper web search.
pub struct Serper {
    meta: EngineMeta,
    key: HeaderValue,
    num: i64,
}

impl Serper {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let key = super::search_key(config, "SERPER_API_KEY")?;
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            key,
            num: super::count_option(config, "max_results", 100)?.unwrap_or(10),
        }))
    }
}

impl Engine for Serper {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let text = query.query_text();
        if text.trim().is_empty() {
            return Err(EngineError::Message(
                "serper requires a non-empty query".into(),
            ));
        }
        let mut body = serde_json::json!({"q": text, "num": self.num, "page": pageno.max(1)});
        let region = locale_region(&query.locale);
        if region != "all" {
            body["gl"] = region.into();
        }
        let language = locale_language(&query.locale);
        if language != "all" {
            body["hl"] = language.into();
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
        let mut request = EngineRequest::post(SEARCH_URL)
            .header("Accept", "application/json")
            .json_body(body);
        request
            .headers
            .insert(HeaderName::from_static("x-api-key"), self.key.clone());
        Ok(request)
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        super::check_status(response, "Serper")?;
        let json = response.json()?;
        let mut results = Vec::new();
        let answer = json_path(&json, "answerBox").map(|answer_box| {
            let answer = json_str(answer_box, "answer");
            if answer.is_empty() {
                json_str(answer_box, "snippet")
            } else {
                answer
            }
        });
        if let Some(answer) = answer.map(|text| strip_tags(&text))
            && !answer.is_empty()
        {
            results.push(EngineItem::Answer(answer));
        }
        let items = json.get("organic").and_then(serde_json::Value::as_array);
        for item in items.into_iter().flatten() {
            let url = json_str(item, "link");
            let title = strip_tags(&json_str(item, "title"));
            if !is_http_url(&url) || title.is_empty() {
                continue;
            }
            let mut builder =
                ResultBuilder::new(url, title).content(strip_tags(&json_str(item, "snippet")));
            // Relative dates such as "3 days ago" are dropped.
            if let Some(date) = super::normalize_date(&json_str(item, "date")) {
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
    use serde_json::json;

    fn config() -> EngineConfig {
        let mut config = EngineConfig::new("serper", "serper", "srp", &["general"]);
        config.api_key = Some("KEY".into());
        config
    }

    fn query() -> Query {
        Query::parse("rust", &crate::engine::EngineRegistry::default(), &[])
    }

    #[test]
    fn builds_the_search_request() {
        let engine = Serper::from_config(&config()).unwrap();
        let request = engine.build_request(&query(), 1).unwrap();
        assert_eq!(request.url, SEARCH_URL);
        assert_eq!(request.headers["x-api-key"], "KEY");
        assert!(request.headers["x-api-key"].is_sensitive());
        assert_eq!(
            request.json.unwrap(),
            json!({"q": "rust", "num": 10, "page": 1})
        );
        let mut query = query();
        query.locale = "ja-JP".into();
        query.time_range = Some(TimeRange::Week);
        assert_eq!(
            engine.build_request(&query, 3).unwrap().json.unwrap(),
            json!({"q": "rust", "num": 10, "page": 3, "gl": "jp", "hl": "ja", "tbs": "qdr:w"})
        );
        let mut config = config();
        config.extra.insert("max_results".into(), 101.into());
        assert!(Serper::from_config(&config).is_err());
    }

    #[test]
    fn parses_organic_results_and_the_answer_box() {
        let body = json!({
            "answerBox": {"snippet": "Rust is a language."},
            "organic": [
                {"title": "Rust", "link": "https://rust-lang.org", "snippet": "s",
                 "date": "3 days ago"},
                {"title": "", "link": "https://example.org"},
                {"title": "Bad", "link": "javascript:alert(1)"}
            ]
        });
        let engine = Serper::from_config(&config()).unwrap();
        let response = EngineResponse::new(200, SEARCH_URL, body.to_string().into_bytes());
        let items = engine.parse(&response, &query()).unwrap();
        let [EngineItem::Answer(answer), EngineItem::Result(result)] = items.as_slice() else {
            panic!("expected an answer and a result");
        };
        assert_eq!(answer, "Rust is a language.");
        assert_eq!(result.url, "https://rust-lang.org");
        assert!(result.published_date.is_none());
        let limited = EngineResponse::new(429, SEARCH_URL, Vec::new());
        assert!(matches!(
            engine.parse(&limited, &query()),
            Err(EngineError::TooManyRequests)
        ));
    }
}
