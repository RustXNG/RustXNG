//! DBLP publication search engine, keyless; the data is CC0 1.0.
//!
//! Targets the dedicated API host `api.dblp.org` only — the main `dblp.org`
//! site is Anubis-gated and must not be scraped.
// engine-id: dblp

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["science", "scientific publications"],
    shortcut: "dblp",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 5.0,
};

const BASE_URL: &str = "https://api.dblp.org/v1/search/publ/api";
const PAGE_SIZE: u32 = 10;
/// The API serves only the first 10_000 hits (`f` must stay below this).
const MAX_FIRST_HIT: u32 = 10_000;
/// Self-identification raises the anonymous quota to 2 req/s with no daily cap.
const APP: &str = concat!("rustxng_", env!("CARGO_PKG_VERSION"));

/// DBLP Publication Search API.
pub struct Dblp {
    meta: EngineMeta,
}

impl Dblp {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

impl Engine for Dblp {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let first = (pageno.max(1) - 1) * PAGE_SIZE;
        // Past the 10_000-hit window ask for zero hits, so the page parses
        // as empty instead of tripping the API's first-hit limit.
        let hits = if first >= MAX_FIRST_HIT { 0 } else { PAGE_SIZE };
        let pairs = vec![
            ("q", query.query_text()),
            ("format", "json".to_string()),
            ("h", hits.to_string()),
            ("f", first.to_string()),
            ("app", APP.to_string()),
        ];
        Ok(
            EngineRequest::get(format!("{BASE_URL}?{}", query_string(&pairs)))
                .header("Accept", "application/json"),
        )
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        let json = response.json()?;
        let hits = match json_path(&json, "result.hits.hit") {
            Some(serde_json::Value::Array(items)) => items.as_slice(),
            // A single hit comes back as a bare object, not a one-element array.
            Some(single) => std::slice::from_ref(single),
            None => return Ok(Vec::new()),
        };
        let mut results = Vec::new();
        for hit in hits {
            let info = json_path(hit, "info").unwrap_or(hit);
            // DBLP titles end with a full stop that is not part of the title.
            let title = json_str(info, "title");
            let title = title.trim_end_matches('.');
            if title.is_empty() {
                continue;
            }
            let url = hit_url(info);
            if !is_http_url(&url) {
                continue;
            }
            let year = json_str(info, "year");
            let published = if year.len() == 4 && year.bytes().all(|byte| byte.is_ascii_digit()) {
                year
            } else {
                String::new()
            };
            results.push(
                ResultBuilder::new(url, title)
                    .author(authors(info))
                    .published_date(published)
                    .metadata("journal", json_text(info, "venue"))
                    .metadata("doi", json_str(info, "doi"))
                    .metadata("source_license", "CC0-1.0")
                    .build(),
            );
        }
        Ok(results)
    }
}

/// The publisher link (`ee`) when usable, else the DBLP record page (`url`).
fn hit_url(info: &serde_json::Value) -> String {
    let ee = json_text(info, "ee");
    if is_http_url(&ee) {
        return ee;
    }
    json_str(info, "url")
}

/// The string at `path`, or the first string when the value is an array.
fn json_text(value: &serde_json::Value, path: &str) -> String {
    match json_path(value, path) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .find_map(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => json_str(value, path),
    }
}

/// Author names joined with ", "; `authors.author` may be one object, an
/// array of objects, or plain strings.
fn authors(info: &serde_json::Value) -> String {
    let Some(author) = json_path(info, "authors.author") else {
        return String::new();
    };
    let entries: Vec<&serde_json::Value> = match author {
        serde_json::Value::Array(items) => items.iter().collect(),
        single => vec![single],
    };
    entries
        .iter()
        .map(|entry| match entry {
            serde_json::Value::String(name) => (*name).clone(),
            other => json_str(other, "text"),
        })
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> Arc<Dblp> {
        Dblp::from_config(&EngineConfig::new("dblp", "dblp", "dblp", &["science"])).unwrap()
    }

    fn query() -> Query {
        Query::parse(
            "machine learning",
            &crate::engine::EngineRegistry::default(),
            &[],
        )
    }

    #[test]
    fn request_url_and_params() {
        let request = engine().build_request(&query(), 1).unwrap();
        assert!(
            request
                .url
                .starts_with("https://api.dblp.org/v1/search/publ/api?")
        );
        for part in [
            "q=machine%20learning",
            "format=json",
            "h=10",
            "f=0&",
            "app=rustxng_",
        ] {
            assert!(
                request.url.contains(part),
                "missing {part} in {}",
                request.url
            );
        }
        let accept = request.headers.get("accept").unwrap();
        assert_eq!(accept.to_str().unwrap(), "application/json");

        let request = engine().build_request(&query(), 2).unwrap();
        assert!(request.url.contains("f=10&"), "{}", request.url);
        assert!(request.url.contains("h=10"));
    }

    #[test]
    fn paging_caps_at_ten_thousand_hits() {
        let request = engine().build_request(&query(), 1000).unwrap();
        assert!(request.url.contains("f=9990&"), "{}", request.url);
        assert!(request.url.contains("h=10"));
        // f >= 10_000: ask for zero hits so the page parses as empty.
        let request = engine().build_request(&query(), 1001).unwrap();
        assert!(request.url.contains("f=10000&"), "{}", request.url);
        assert!(request.url.contains("h=0&"), "{}", request.url);
    }

    const FIXTURE: &str = r#"{
      "result": {
        "hits": {
          "total": "5",
          "hit": [
            {
              "score": "2.0",
              "info": {
                "title": "Deep Learning.",
                "authors": {"author": [{"text": "Yann LeCun"}, {"text": "Yoshua Bengio"}]},
                "venue": "Nature",
                "year": "2015",
                "doi": "10.1038/nature14539",
                "ee": "https://doi.org/10.1038/nature14539",
                "url": "https://dblp.org/rec/journals/nature/LeCunB15"
              }
            },
            {
              "info": {
                "title": "Attention Is All You Need.",
                "authors": {"author": {"text": "Ashish Vaswani"}},
                "venue": ["NeurIPS", "Proceedings"],
                "year": 2017,
                "ee": ["https://arxiv.org/abs/1706.03762", "https://doi.org/10.48550/arXiv.1706.03762"],
                "url": "https://dblp.org/rec/conf/nips/VaswaniSPUJGKP17"
              }
            },
            {
              "info": {
                "title": "Fallback to record URL.",
                "authors": {"author": ["Plain String", {"text": "Object Author"}]},
                "venue": "CoRR",
                "year": "n/a",
                "ee": "doi:10.1000/xyz",
                "url": "https://dblp.org/rec/journals/corr/xyz"
              }
            },
            {
              "info": {"title": "Bad scheme.", "url": "ftp://example.com/x"}
            },
            {
              "info": {"title": "", "url": "https://example.com/empty-title"}
            }
          ]
        }
      }
    }"#;

    #[test]
    fn parses_multiple_hits() {
        let response = EngineResponse::new(200, BASE_URL, FIXTURE.as_bytes().to_vec());
        let items = engine().parse(&response, &query()).unwrap();
        assert_eq!(items.len(), 3);

        let EngineItem::Result(first) = &items[0] else {
            panic!("expected a result")
        };
        assert_eq!(first.title, "Deep Learning");
        assert_eq!(first.url, "https://doi.org/10.1038/nature14539");
        assert_eq!(first.author.as_deref(), Some("Yann LeCun, Yoshua Bengio"));
        assert_eq!(first.published_date.as_deref(), Some("2015"));
        assert_eq!(
            first.metadata.get("journal").map(String::as_str),
            Some("Nature")
        );
        assert_eq!(
            first.metadata.get("doi").map(String::as_str),
            Some("10.1038/nature14539")
        );
        assert_eq!(
            first.metadata.get("source_license").map(String::as_str),
            Some("CC0-1.0")
        );

        let EngineItem::Result(second) = &items[1] else {
            panic!("expected a result")
        };
        assert_eq!(second.title, "Attention Is All You Need");
        assert_eq!(second.url, "https://arxiv.org/abs/1706.03762");
        assert_eq!(second.author.as_deref(), Some("Ashish Vaswani"));
        assert_eq!(second.published_date.as_deref(), Some("2017"));
        assert_eq!(
            second.metadata.get("journal").map(String::as_str),
            Some("NeurIPS")
        );

        // ee that is not an http(s) URL falls back to the record page.
        let EngineItem::Result(third) = &items[2] else {
            panic!("expected a result")
        };
        assert_eq!(third.url, "https://dblp.org/rec/journals/corr/xyz");
        assert_eq!(third.author.as_deref(), Some("Plain String, Object Author"));
        assert_eq!(third.published_date, None);
    }

    #[test]
    fn missing_hits_parse_as_empty() {
        let body = r#"{"result":{"hits":{"total":"0","hit":""}}}"#;
        let response = EngineResponse::new(200, BASE_URL, body.as_bytes().to_vec());
        let items = engine().parse(&response, &query()).unwrap();
        assert!(items.is_empty());

        let body = r#"{"result":{"hits":{"total":"0"}}}"#;
        let response = EngineResponse::new(200, BASE_URL, body.as_bytes().to_vec());
        assert!(engine().parse(&response, &query()).unwrap().is_empty());
    }

    #[test]
    fn invalid_json_is_a_parse_error() {
        let response = EngineResponse::new(200, BASE_URL, b"not json".to_vec());
        let error = engine().parse(&response, &query()).unwrap_err();
        assert!(matches!(error, EngineError::Parse(_)), "{error:?}");
    }
}
