//! Perplexity Search API.
// engine-id: perplexity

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
    shortcut: "pplx",
    paging: false,
    time_range_support: true,
    safesearch: false,
    language_support: false,
    weight: 2.0,
    timeout: 8.0,
};

pub struct Perplexity {
    meta: EngineMeta,
    authorization: HeaderValue,
    search_type: String,
    count: i64,
    /// Allowed hosts, or `-host` entries that are blocked.
    domain_filter: Vec<String>,
}

impl Perplexity {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let authorization = super::search_bearer(config, "PERPLEXITY_API_KEY")?;
        let search_type = config.opt_str("search_type").unwrap_or("fast");
        if !matches!(search_type, "fast" | "web") {
            return Err("invalid perplexity search_type".into());
        }
        let count = config.opt_i64("count").unwrap_or(10);
        if !(1..=20).contains(&count) {
            return Err("perplexity count must be between 1 and 20".into());
        }
        let count = super::count_option(config, "max_results", 20)?.unwrap_or(count);
        let include = super::domain_option(config, "include_domains", 200)?;
        let exclude = super::domain_option(config, "exclude_domains", 200)?;
        if !include.is_empty() && !exclude.is_empty() {
            return Err("perplexity accepts include_domains or exclude_domains, not both".into());
        }
        let domain_filter = include
            .into_iter()
            .chain(exclude.into_iter().map(|host| format!("-{host}")))
            .collect();
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            authorization,
            search_type: search_type.to_owned(),
            count,
            domain_filter,
        }))
    }
}

impl Engine for Perplexity {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let text = query.query_text();
        if text.trim().is_empty() {
            return Err(EngineError::Message(
                "perplexity requires a non-empty query".into(),
            ));
        }
        let base = self
            .meta
            .base_url
            .as_deref()
            .unwrap_or("https://api.perplexity.ai")
            .trim()
            .trim_end_matches('/');
        let endpoint = if base.ends_with("/search") {
            base.to_owned()
        } else {
            format!("{base}/search")
        };
        let mut body = serde_json::json!({"query": text, "max_results": self.count, "search_type": self.search_type});
        if let Some(range) = query.time_range {
            body["search_recency_filter"] = range.as_str().into();
        }
        if !self.domain_filter.is_empty() {
            body["search_domain_filter"] = self.domain_filter.clone().into();
        }
        let mut request = EngineRequest::post(endpoint)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .json_body(body);
        if reqwest::Url::parse(&request.url)
            .ok()
            .and_then(|url| {
                url.host_str()
                    .map(|host| host.eq_ignore_ascii_case("api.perplexity.ai"))
            })
            .unwrap_or(false)
        {
            request = request.header("X-Pplx-Integration", "rustxng");
        }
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
        super::check_status(response, "Perplexity")?;
        let json = response.json()?;
        let items = json["results"]
            .as_array()
            .ok_or_else(|| EngineError::Parse("missing Perplexity results".into()))?;
        let mut results = Vec::new();
        for item in items {
            let url = json_str(item, "url");
            if !is_http_url(&url) {
                continue;
            }
            let title = strip_tags(&json_str(item, "title"));
            let title = if title.is_empty() { url.clone() } else { title };
            let mut builder =
                ResultBuilder::new(url, title).content(strip_tags(&json_str(item, "snippet")));
            let mut date = json_str(item, "date");
            if date.trim().is_empty() {
                date = json_str(item, "last_updated");
            }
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
        let mut config = EngineConfig::new("perplexity", "perplexity", "pplx", &["general", "web"]);
        config.api_key = Some(" KEY ".into());
        config
    }

    fn query() -> Query {
        Query::parse("rust", &crate::engine::EngineRegistry::default(), &[])
    }

    #[test]
    fn builds_search_request() {
        let engine = Perplexity::from_config(&config()).unwrap();
        let request = engine.build_request(&query(), 1).unwrap();
        assert_eq!(request.url, "https://api.perplexity.ai/search");
        assert_eq!(request.headers[AUTHORIZATION], "Bearer KEY");
        assert!(request.headers[AUTHORIZATION].is_sensitive());
        assert_eq!(request.headers["accept"], "application/json");
        assert_eq!(request.headers["content-type"], "application/json");
        assert_eq!(
            request.json.unwrap(),
            json!({"query": "rust", "max_results": 10, "search_type": "fast"})
        );
    }

    #[test]
    fn supports_overrides_and_time_range() {
        let mut config = config();
        config.base_url = Some("https://example.org/".into());
        config.extra.insert("search_type".into(), "web".into());
        config.extra.insert("count".into(), 20.into());
        let engine = Perplexity::from_config(&config).unwrap();
        let mut query = query();
        query.time_range = Some(TimeRange::Week);

        let request = engine.build_request(&query, 1).unwrap();
        assert_eq!(request.url, "https://example.org/search");
        let body = request.json.unwrap();
        assert_eq!(
            body,
            json!({"query": "rust", "max_results": 20, "search_type": "web", "search_recency_filter": "week"})
        );
    }

    #[test]
    fn forwards_one_kind_of_domain_filter() {
        let mut config = config();
        config.extra.insert("max_results".into(), 4.into());
        config
            .extra
            .insert("exclude_domains".into(), vec!["example.com"].into());
        let engine = Perplexity::from_config(&config).unwrap();
        let body = engine.build_request(&query(), 1).unwrap().json.unwrap();
        assert_eq!(body["max_results"], 4);
        assert_eq!(body["search_domain_filter"], json!(["-example.com"]));
        config
            .extra
            .insert("include_domains".into(), vec!["docs.rs"].into());
        assert!(Perplexity::from_config(&config).is_err());
        let engine = Perplexity::from_config(&self::config()).unwrap();
        let limited = EngineResponse::new(429, "https://api.perplexity.ai/search", Vec::new());
        assert!(matches!(
            engine.parse(&limited, &query()),
            Err(EngineError::TooManyRequests)
        ));
    }

    #[test]
    fn rejects_invalid_options() {
        let mut config = config();
        for count in [0, 21] {
            config.extra.insert("count".into(), count.into());
            assert!(Perplexity::from_config(&config).is_err());
        }
        config.extra.remove("count");
        config.extra.insert("search_type".into(), "invalid".into());
        assert!(Perplexity::from_config(&config).is_err());
    }

    #[test]
    fn parses_results() {
        let engine = Perplexity::from_config(&config()).unwrap();
        let body = json!({"results":[
            {"title": "Rust", "url": "https://example.org", "snippet": "<b>language</b>", "date": "2026-01-02"},
            {"url": "ftp://example.org"},
            {"title": "More", "url": "http://example.org/b"},
            {"url": "https://example.org/c", "last_updated": "2026-01-03"}
        ]});
        let response = EngineResponse::new(
            200,
            "https://api.perplexity.ai/search",
            body.to_string().into_bytes(),
        );
        let results = engine.parse(&response, &query()).unwrap();
        let [
            EngineItem::Result(first),
            EngineItem::Result(second),
            EngineItem::Result(third),
        ] = results.as_slice()
        else {
            panic!("unexpected results")
        };
        assert_eq!(first.title, "Rust");
        assert_eq!(first.content, "language");
        assert_eq!(first.published_date.as_deref(), Some("2026-01-02"));
        assert_eq!(second.url, "http://example.org/b");
        assert!(second.content.is_empty());
        assert!(second.published_date.is_none());
        assert_eq!(third.published_date.as_deref(), Some("2026-01-03"));
        let invalid = EngineResponse::new(200, "https://api.perplexity.ai/search", b"{".to_vec());
        assert!(matches!(
            engine.parse(&invalid, &query()),
            Err(EngineError::Parse(_))
        ));
    }
}
