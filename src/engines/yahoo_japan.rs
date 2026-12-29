//! Yahoo! JAPAN web search.
//!
//! Japan's largest portal search. Japanese queries are under-served by the
//! English-centric engines, and this one indexes Japanese official pages well.
// engine-id: yahoo_japan

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "yjp",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: true,
    weight: 1.0,
    timeout: 4.0,
};

const BASE: &str = "https://search.yahoo.co.jp/search";

/// Yahoo! JAPAN web search.
pub struct YahooJapan {
    meta: EngineMeta,
}

impl YahooJapan {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

/// True for a result we want, false for Yahoo's own navigation links.
fn is_organic(url: &str) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    // Skip Yahoo Japan's own cross-vertical search-box cards (e.g. chiebukuro /search/).
    if (host == "yahoo.co.jp" || host.ends_with(".yahoo.co.jp"))
        && url.path().starts_with("/search")
    {
        return false;
    }
    matches!(url.scheme(), "http" | "https")
        && ![
            "search.yahoo.co.jp",
            "rd.yahoo.co.jp",
            "rds.yahoo.co.jp",
            "ads.yahoo.co.jp",
            "ad.yahoo.co.jp",
            "login.yahoo.co.jp",
        ]
        .iter()
        .any(|domain| {
            host == *domain
                || host
                    .strip_suffix(*domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
}

impl Engine for YahooJapan {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let offset = u64::from(pageno.saturating_sub(1)) * 10 + 1;
        let pairs: Vec<(&str, String)> = vec![
            ("p", query.query_text()),
            ("b", offset.to_string()),
            ("ei", "UTF-8".to_string()),
        ];
        let language = locale_language(&query.locale);
        let accept_language = match language.as_str() {
            "ja" | "all" => "ja,ja-JP;q=0.9,en;q=0.3".to_string(),
            _ => query.locale.trim().replace('_', "-"),
        };
        Ok(
            EngineRequest::get(format!("{BASE}?{}", query_string(&pairs)))
                .header("Accept", "text/html,application/xhtml+xml")
                .header("Accept-Language", &accept_language),
        )
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        let mut body = response.text();
        let html = crate::content::parse_html(&body).map_err(EngineError::Parse)?;
        let mut results = Vec::new();
        for (container, anchor) in [
            (
                "div.sw-Card",
                "a.sw-Card__titleInner[href], div.sw-Card__title a[href]",
            ),
            ("div#web ol li", "h3 a[href]"),
        ] {
            for card in select_elements(&html, container)? {
                let Some(link) = child(card, anchor) else {
                    continue;
                };
                let Some(url) = attr(link, "href").filter(|url| is_organic(url)) else {
                    continue;
                };
                let title = text_of(card, "h3.sw-Card__titleMain")
                    .or_else(|| text_of(card, "h3"))
                    .unwrap_or_else(|| text(link));
                if title.is_empty() {
                    continue;
                }
                let content = text_of(card, "p.sw-Card__summary, div.sw-Card__summary")
                    .or_else(|| text_of(card, "p"))
                    .unwrap_or_default();
                results.push(ResultBuilder::new(url, title).content(content).build());
            }
            if !results.is_empty() {
                return Ok(results);
            }
        }
        body.make_ascii_lowercase();
        if body.contains("captcha")
            || body.contains("access denied")
            || (body.contains("認証") && select_one(&html, "form")?.is_some())
        {
            return Err(EngineError::Captcha);
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r##"<html><body>
      <div class="sw-Card Algo">
        <a class="sw-Card__titleInner" href="https://note.nkmk.me/python-dict-get/">
          <h3 class="sw-Card__titleMain">Pythonの辞書のgetメソッド</h3>
        </a>
        <p>Breadcrumb</p>
        <p class="sw-Card__summary">辞書からキーの値を取得します。</p>
      </div>
      <div class="sw-Card Algo">
        <a class="sw-Card__titleInner" href="https://search.yahoo.co.jp/search/preferences">
          <h3>設定</h3>
        </a>
      </div>
      <div class="sw-Card Algo">
        <a class="sw-Card__titleInner" href="https://qiita.com/shinsaka/items/80d">
          <h3>Python:辞書型のget()メソッド</h3>
        </a>
        <p>Fallback summary</p>
      </div>
    </body></html>"##;

    #[test]
    fn parses_results_and_skips_yahoo_links() {
        let response = EngineResponse::new(200, BASE, FIXTURE.as_bytes().to_vec());
        let registry = crate::engine::EngineRegistry::default();
        let query = Query::parse("python dict get", &registry, &[]);
        let config = EngineConfig::new("yahoo_japan", "yahoo_japan", "yjp", &["general"]);
        let engine = YahooJapan::from_config(&config).expect("engine");
        let items = engine.parse(&response, &query).expect("parse");
        assert_eq!(items.len(), 2, "the Yahoo preferences link is skipped");
        match &items[0] {
            EngineItem::Result(result) => {
                assert_eq!(result.url, "https://note.nkmk.me/python-dict-get/");
                assert!(result.title.contains("get"));
                assert!(result.content.contains("辞書"));
            }
            _ => panic!("expected a result"),
        }
        match &items[1] {
            EngineItem::Result(result) => assert_eq!(result.content, "Fallback summary"),
            _ => panic!("expected a result"),
        }
    }

    #[test]
    fn paging_moves_the_offset() {
        let config = EngineConfig::new("yahoo_japan", "yahoo_japan", "yjp", &["general"]);
        let engine = YahooJapan::from_config(&config).expect("engine");
        let registry = crate::engine::EngineRegistry::default();
        let mut query = Query::parse("test", &registry, &[]);
        let first = engine.build_request(&query, 1).expect("request");
        let second = engine.build_request(&query, 2).expect("request");
        assert!(engine.meta().language_support);
        assert_eq!(first.headers["accept-language"], "ja,ja-JP;q=0.9,en;q=0.3");
        for (locale, expected) in [
            ("ja", "ja,ja-JP;q=0.9,en;q=0.3"),
            ("all", "ja,ja-JP;q=0.9,en;q=0.3"),
            ("fr-CA", "fr-CA"),
            ("en_US", "en-US"),
        ] {
            query.locale = locale.into();
            assert_eq!(
                engine.build_request(&query, 1).unwrap().headers["accept-language"],
                expected
            );
        }
        assert!(first.url.contains("b=1"), "{}", first.url);
        assert!(second.url.contains("b=11"), "{}", second.url);
    }

    #[test]
    fn falls_back_to_alternate_cards_then_organic_list_items() {
        let engine = YahooJapan::from_config(&EngineConfig::new(
            "yahoo_japan",
            "yahoo_japan",
            "yjp",
            &["general"],
        ))
        .unwrap();
        let query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        let list = r#"<div id="web"><ol>
            <li><h3><a href="https://rd.yahoo.co.jp/ad">Ad</a></h3></li>
            <li><h3><a href="https://example.org/">List</a></h3><p>Summary</p></li>
        </ol></div>"#;
        let card = r#"<div class="sw-Card"><div class="sw-Card__title"><a href="https://example.org/">Card</a></div>
            <p>Breadcrumb</p><div class="sw-Card__summary">Summary</div></div>"#;
        for (prefix, title) in [(card, "Card"), (r#"<div class="sw-Card"></div>"#, "List")] {
            let response =
                EngineResponse::new(200, BASE, format!("{prefix}{list} CAPTCHA").into_bytes());
            let items = engine.parse(&response, &query).unwrap();
            let [EngineItem::Result(result)] = items.as_slice() else {
                panic!("expected one result")
            };
            assert_eq!(result.title, title);
            assert_eq!(result.content, "Summary");
        }
    }

    #[test]
    fn detects_empty_challenge_pages() {
        let engine = YahooJapan::from_config(&EngineConfig::new(
            "yahoo_japan",
            "yahoo_japan",
            "yjp",
            &["general"],
        ))
        .unwrap();
        let query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        for body in ["CAPTCHA", "Access Denied", "<form>認証</form>"] {
            let response = EngineResponse::new(200, BASE, body.as_bytes().to_vec());
            assert!(matches!(
                engine.parse(&response, &query),
                Err(EngineError::Captcha)
            ));
        }
        let empty = EngineResponse::new(200, BASE, "認証".as_bytes().to_vec());
        assert!(engine.parse(&empty, &query).unwrap().is_empty());
    }

    #[test]
    fn keeps_organic_yahoo_sites_and_checks_domain_boundaries() {
        for host in [
            "news.yahoo.co.jp",
            "weather.yahoo.co.jp",
            "detail.chiebukuro.yahoo.co.jp",
            "transit.yahoo.co.jp",
            "finance.yahoo.co.jp",
            "notyahoo.co.jp",
            "notsearch.yahoo.co.jp",
        ] {
            assert!(is_organic(&format!("https://{host}/item")), "{host}");
        }
        for host in [
            "search.yahoo.co.jp",
            "r.search.yahoo.co.jp",
            "rd.yahoo.co.jp",
            "ads.yahoo.co.jp",
            "login.yahoo.co.jp",
        ] {
            assert!(!is_organic(&format!("https://{host}:443/item")), "{host}");
        }
        assert!(!is_organic("https://chiebukuro.yahoo.co.jp/search/?p=test"));
        assert!(is_organic(
            "https://detail.chiebukuro.yahoo.co.jp/qa/question_detail/q123"
        ));
    }
}
