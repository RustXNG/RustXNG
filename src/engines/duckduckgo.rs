//! DuckDuckGo engine, ported from `searx/engines/duckduckgo.py` (web search).

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::{Query, TimeRange};
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "ddg",
    paging: true,
    time_range_support: true,
    safesearch: true,
    language_support: true,
    weight: 1.0,
    timeout: 4.0,
};

const BASE_URL: &str = "https://html.duckduckgo.com/html/";

/// DuckDuckGo's HTML endpoint.
pub struct DuckDuckGo {
    meta: EngineMeta,
}

impl DuckDuckGo {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

impl Engine for DuckDuckGo {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let text = query.query_text();
        if text.chars().count() >= 500 {
            return Err(EngineError::Message(
                "duckduckgo does not accept queries with 500 or more characters".into(),
            ));
        }
        let language = locale_language(&query.locale);
        let region = locale_region(&query.locale);
        let (market, region) = match (language.as_str(), region.as_str()) {
            ("ja", "all" | "jp") => ("jp-jp", "jp"),
            ("ko", "all" | "kr") => ("kr-kr", "kr"),
            (_, "all") => ("wt-wt", "all"),
            (_, region) => (region, region),
        };
        let mut form = vec![
            ("q".to_string(), text),
            ("kl".to_string(), market.to_string()),
        ];
        if let Some(range) = query.time_range {
            let value = match range {
                TimeRange::Day => "d",
                TimeRange::Week => "w",
                TimeRange::Month => "m",
                TimeRange::Year => "y",
            };
            form.push(("df".to_string(), value.to_string()));
        }
        form.push((
            "kp".to_string(),
            match query.safesearch {
                0 => "-2",
                1 => "-1",
                _ => "1",
            }
            .to_string(),
        ));
        if pageno > 1 {
            form.push(("s".to_string(), ((pageno - 1) * 10).to_string()));
        }
        let mut request = EngineRequest::post(BASE_URL)
            .form(form)
            .header("Referer", "https://html.duckduckgo.com/")
            .header("Origin", "https://html.duckduckgo.com")
            .header("Sec-Fetch-Dest", "document")
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-User", "?1");
        if language != "all" {
            let accept_language = if region == "all" {
                language
            } else {
                format!("{language},{language}-{};q=0.7", region.to_uppercase())
            };
            request.set_header("Accept-Language", &accept_language);
        }
        Ok(request)
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        let body = response.text();
        if body.contains("anomaly") || body.contains("are you a robot") {
            return Err(EngineError::Captcha);
        }
        let html = parse_html(&body);
        let mut results = Vec::new();
        for element in select_elements(&html, "div.result, div.web-result")? {
            let Some(link) = child(element, "a.result__a").or_else(|| child(element, "a[href]"))
            else {
                continue;
            };
            let Some(href) = attr(link, "href") else {
                continue;
            };
            let Some(url) = absolute_url(&href, "https://duckduckgo.com/") else {
                continue;
            };
            let title = text(link);
            if title.is_empty() {
                continue;
            }
            let content = text_of(element, "a.result__snippet")
                .or_else(|| text_of(element, "div.result__snippet"))
                .or_else(|| text_of(element, "div.result__snippet.js-result-snippet"))
                .unwrap_or_default();
            results.push(ResultBuilder::new(url, title).content(content).build());
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_html_results_page() {
        let html = r#"
        <div id="links">
          <div class="result results_links">
            <h2><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F">Rust</a></h2>
            <a class="result__snippet">A language empowering everyone.</a>
          </div>
          <div class="result results_links">
            <h2><a class="result__a" href="https://doc.rust-lang.org/">Docs</a></h2>
            <a class="result__snippet">Documentation.</a>
          </div>
        </div>"#;
        let response = EngineResponse::new(200, BASE_URL, html.as_bytes().to_vec());
        let engine = DuckDuckGo::from_config(&EngineConfig::new(
            "duckduckgo",
            "duckduckgo",
            "ddg",
            &["general"],
        ))
        .unwrap();
        let items = engine
            .parse(
                &response,
                &Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]),
            )
            .unwrap();
        assert_eq!(items.len(), 2);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://www.rust-lang.org/");
                assert_eq!(result.title, "Rust");
                assert_eq!(result.content, "A language empowering everyone.");
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn highlighted_query_terms_keep_the_snippet_spacing() {
        // Snippet markup as served for "tokio runtime"; the second snippet is shortened.
        let html = r#"
        <div id="links">
          <div class="result results_links results_links_deep web-result ">
            <h2 class="result__title"><a rel="nofollow" class="result__a" href="https://docs.rs/tokio/latest/tokio/runtime/">tokio::runtime - Rust - Docs.rs</a></h2>
            <a class="result__snippet" href="https://docs.rs/tokio/latest/tokio/runtime/">The <b>Tokio</b> <b>runtime</b>. Unlike other Rust programs, asynchronous applications require <b>runtime</b> support.</a>
          </div>
          <div class="result results_links results_links_deep web-result ">
            <h2 class="result__title"><a rel="nofollow" class="result__a" href="https://github.com/tokio-rs/tokio/releases">Releases · tokio-rs/tokio · GitHub</a></h2>
            <a class="result__snippet" href="https://github.com/tokio-rs/tokio/releases">A <b>runtime</b> for writing reliable asynchronous applications with Rust. - Releases · <b>tokio</b>-rs/<b>tokio</b></a>
          </div>
        </div>"#;
        let response = EngineResponse::new(200, BASE_URL, html.as_bytes().to_vec());
        let engine = DuckDuckGo::from_config(&EngineConfig::new(
            "duckduckgo",
            "duckduckgo",
            "ddg",
            &["general"],
        ))
        .unwrap();
        let query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        let items = engine.parse(&response, &query).unwrap();
        let contents: Vec<&str> = items
            .iter()
            .filter_map(|item| match item {
                EngineItem::Result(result) => Some(result.content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            contents,
            [
                "The Tokio runtime. Unlike other Rust programs, asynchronous applications \
                 require runtime support.",
                "A runtime for writing reliable asynchronous applications with Rust. \
                 - Releases · tokio-rs/tokio",
            ]
        );
    }

    #[test]
    fn captcha_pages_are_detected() {
        let body = "<html><body>Unfortunately, bots use DuckDuckGo too. anomaly</body></html>";
        let response = EngineResponse::new(200, BASE_URL, body.as_bytes().to_vec());
        let engine = DuckDuckGo::from_config(&EngineConfig::new(
            "duckduckgo",
            "duckduckgo",
            "ddg",
            &["general"],
        ))
        .unwrap();
        let query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        assert!(matches!(
            engine.parse(&response, &query),
            Err(EngineError::Captcha)
        ));
    }

    #[test]
    fn time_range_and_safesearch_are_forwarded() {
        let engine = DuckDuckGo::from_config(&EngineConfig::new(
            "duckduckgo",
            "duckduckgo",
            "ddg",
            &["general"],
        ))
        .unwrap();
        let mut query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        query.time_range = Some(TimeRange::Week);
        query.safesearch = 2;
        let request = engine.build_request(&query, 2).unwrap();
        let form: Vec<&str> = request
            .form
            .iter()
            .map(|(k, v)| if k == "q" { "q" } else { v.as_str() })
            .collect();
        assert!(request.form.contains(&("df".to_string(), "w".to_string())));
        assert!(request.form.contains(&("kp".to_string(), "1".to_string())));
        assert!(request.form.contains(&("s".to_string(), "10".to_string())));
        assert_eq!(form[0], "q");
    }

    #[test]
    fn east_asian_markets_use_duckduckgo_region_codes() {
        let config = EngineConfig::new("duckduckgo", "duckduckgo", "ddg", &["general"]);
        let engine = DuckDuckGo::from_config(&config).unwrap();
        let mut query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        for (locale, market, language) in [
            ("ja", "jp-jp", Some("ja,ja-JP;q=0.7")),
            ("ja-JP", "jp-jp", Some("ja,ja-JP;q=0.7")),
            ("ko", "kr-kr", Some("ko,ko-KR;q=0.7")),
            ("ko-KR", "kr-kr", Some("ko,ko-KR;q=0.7")),
            ("fr", "wt-wt", Some("fr")),
            ("all", "wt-wt", None),
        ] {
            query.locale = locale.into();
            let request = engine.build_request(&query, 1).unwrap();
            assert!(request.form.contains(&("kl".into(), market.into())));
            assert_eq!(
                request
                    .headers
                    .get("accept-language")
                    .map(|v| v.to_str().unwrap()),
                language,
            );
        }
    }
}
