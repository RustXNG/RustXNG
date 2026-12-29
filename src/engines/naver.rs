//! Naver engine, ported from `searx/engines/naver.py` (web search).
//!
//! Upstream supports the categories `general`, `images`, `news` and `videos`
//! through the `naver_category` setting; this port implements the main
//! `general` variant and reads the category from the `search_type` config key.
// engine-id: naver

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::{Query, TimeRange};
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general"],
    shortcut: "nv",
    paging: true,
    time_range_support: true,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 4.0,
};

const BASE_URL: &str = "https://search.naver.com";
const TITLE: &str = "span[class~='sds-comps-text-type-headline1']";

/// Naver, the Korean search engine.
pub struct Naver {
    meta: EngineMeta,
    categ: String,
}

impl Naver {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let categ = config
            .opt_str("search_type")
            .unwrap_or("general")
            .to_string();
        if !matches!(categ.as_str(), "general" | "images" | "news" | "videos") {
            return Err(format!("naver: invalid search_type {categ:?}"));
        }
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            categ,
        }))
    }

    /// Naver cannot set the number of results per page; the step per category is
    /// the upstream `naver_category_dict` value.
    fn page_step(&self) -> i64 {
        match self.categ.as_str() {
            "images" => 50,
            "news" => 10,
            "videos" => 48,
            _ => 15,
        }
    }

    fn where_value(&self) -> &'static str {
        match self.categ.as_str() {
            "images" => "image",
            "news" => "news",
            "videos" => "video",
            _ => "web",
        }
    }
}

impl Engine for Naver {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let start = ((pageno.max(1) - 1) as i64) * self.page_step() + 1;
        let mut pairs: Vec<(&str, String)> = vec![
            ("query", query.query_text()),
            ("start", start.to_string()),
            ("where", self.where_value().to_string()),
        ];
        if let Some(range) = query.time_range {
            let value = match range {
                TimeRange::Day => "1d",
                TimeRange::Week => "1w",
                TimeRange::Month => "1m",
                TimeRange::Year => "1y",
            };
            pairs.push(("nso", format!("p:{value}")));
        }
        Ok(
            EngineRequest::get(format!("{BASE_URL}/search.naver?{}", query_string(&pairs)))
                .header("Accept-Language", "ko-KR,ko;q=0.9,en;q=0.4"),
        )
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        let body = response.text();
        let blocked = || {
            body.contains("비정상적인 접근")
                || body.contains("보안문자")
                || body.to_ascii_lowercase().contains("captcha")
        };
        let mut results = Vec::new();
        if self.categ != "general" {
            return if blocked() {
                Err(EngineError::Captcha)
            } else {
                Ok(results)
            };
        }
        let html = parse_html(&body);
        for item in select_elements(&html, "div[class~='fds-web-normal-doc-root']")? {
            let title = text_of(item, TITLE).unwrap_or_default();
            // A block can start with the site profile link (for example
            // `https://github.com/`); the document link is the anchor around the title.
            let link = children(item, "a[href]")
                .into_iter()
                .find(|link| child(*link, TITLE).is_some())
                .or_else(|| child(item, "a[href]"));
            let Some(href) = link.and_then(|link| attr(link, "href")) else {
                continue;
            };
            if !is_http_url(&href) || href.contains("keep.naver.com") {
                continue;
            }
            if title.is_empty() {
                continue;
            }
            let content =
                text_of(item, "span[class~='sds-comps-text-type-body1']").unwrap_or_default();
            let thumbnail = attr_of(
                item,
                "div[class~='sds-comps-image']:not(.sds-comps-image-circle) img",
                "src",
            );
            let mut builder = ResultBuilder::new(href, title).content(content);
            if let Some(thumbnail) = thumbnail {
                builder = builder.thumbnail(thumbnail);
            }
            results.push(builder.build());
        }
        if results.is_empty() {
            for link in select_elements(&html, "a.link_tit, a.total_tit, div.total_wrap h3 a")? {
                let Some(href) = attr(link, "href") else {
                    continue;
                };
                let title = text(link);
                if title.is_empty() || !is_http_url(&href) || href.contains("keep.naver.com") {
                    continue;
                }
                let content = link
                    .ancestors()
                    .filter_map(scraper::ElementRef::wrap)
                    .find(|node| {
                        node.value().name() == "li"
                            || node.value().classes().any(|c| c == "total_wrap")
                    })
                    .and_then(|card| text_of(card, ".total_dsc, .dsc_txt, .desc, p"))
                    .unwrap_or_default();
                results.push(result(href, title, content));
            }
        }
        if results.is_empty() && blocked() {
            return Err(EngineError::Captcha);
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"<html><body>
      <div class="fds-web-normal-doc-root">
        <div class="sds-comps-image"><img src="https://img.naver.net/a.png"></div>
        <span class="sds-comps-text sds-comps-text-type-headline1">Rust 언어</span>
        <a href="https://www.rust-lang.org/">https://www.rust-lang.org/</a>
        <span class="sds-comps-text-type-body1">시스템 프로그래밍 언어</span>
      </div>
    </body></html>"#;

    fn engine() -> Arc<Naver> {
        Naver::from_config(&EngineConfig::new("naver", "naver", "nv", &["general"])).unwrap()
    }

    #[test]
    fn parses_general_results() {
        let response = EngineResponse::new(
            200,
            "https://search.naver.com/search.naver",
            FIXTURE.as_bytes().to_vec(),
        );
        let query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        let items = engine().parse(&response, &query).unwrap();
        assert_eq!(items.len(), 1);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.title, "Rust 언어");
                assert_eq!(result.url, "https://www.rust-lang.org/");
                assert_eq!(result.content, "시스템 프로그래밍 언어");
            }
            _ => panic!("expected a result"),
        }
    }

    // Shape of a live block where the site profile link comes before the document link.
    const PROFILE_FIRST: &str = r#"<html><body>
      <div class="fds-web-normal-doc-root">
        <a class="fds-anchor" href="https://github.com/"><span>GitHub</span></a>
        <a class="fds-anchor" href="https://github.com/"><span>github.com</span></a>
        <a class="fds-anchor" href="https://github.com/CapSoftware/Cap/issues/345">
          <span class="sds-comps-text sds-comps-text-type-headline1">error[E0502] · Issue #345</span>
        </a>
        <a href="https://keep.naver.com/">keep</a>
        <span class="sds-comps-text-type-body1">The source code is not building</span>
      </div>
    </body></html>"#;

    #[test]
    fn uses_the_title_link_instead_of_the_site_profile_link() {
        let response = EngineResponse::new(
            200,
            "https://search.naver.com/search.naver",
            PROFILE_FIRST.as_bytes().to_vec(),
        );
        let query = Query::parse("E0502", &crate::engine::EngineRegistry::default(), &[]);
        let items = engine().parse(&response, &query).unwrap();
        assert_eq!(items.len(), 1);
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://github.com/CapSoftware/Cap/issues/345");
                assert_eq!(result.title, "error[E0502] · Issue #345");
            }
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn falls_back_to_legacy_titles_and_reports_empty_challenges() {
        let query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        let parse = |body: &str| {
            engine().parse(
                &EngineResponse::new(200, BASE_URL, body.as_bytes().to_vec()),
                &query,
            )
        };
        let items = parse(
            r#"<div class="fds-web-normal-doc-root"></div>
            <a class="link_tit" href="https://example.org/">First</a>
            <div class="total_wrap"><a class="total_tit" href="https://example.org/2">Second</a>
              <div class="total_dsc">Description</div></div>
            <a class="total_tit" href="https://keep.naver.com/">Keep</a> CAPTCHA"#,
        )
        .unwrap();
        let [EngineItem::Result(first), EngineItem::Result(second)] = items.as_slice() else {
            panic!("expected two results")
        };
        assert_eq!(first.title, "First");
        assert_eq!(second.content, "Description");
        for marker in ["비정상적인 접근", "보안문자", "CAPTCHA"] {
            assert!(matches!(parse(marker), Err(EngineError::Captcha)));
        }
    }

    #[test]
    fn builds_a_paged_request_with_the_category_step() {
        let query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        let request = engine().build_request(&query, 3).unwrap();
        assert!(
            request
                .url
                .starts_with("https://search.naver.com/search.naver?")
        );
        assert!(request.url.contains("start=31"));
        assert!(request.url.contains("where=web"));
        assert_eq!(
            request.headers["accept-language"],
            "ko-KR,ko;q=0.9,en;q=0.4"
        );
    }
}
