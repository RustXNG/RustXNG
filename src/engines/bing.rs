//! Bing engine, ported from `searx/engines/bing.py`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::localindex::tokenizer::fold_width;
use crate::query::{Query, TimeRange, is_cjk, is_stopword};
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "bi",
    paging: true,
    time_range_support: true,
    safesearch: true,
    language_support: true,
    weight: 1.0,
    timeout: 4.0,
};

const BASE_URL: &str = "https://www.bing.com/search";

fn inferred_market(locale: &str) -> Option<&'static str> {
    match locale.trim().to_ascii_lowercase().as_str() {
        "en" => Some("en-US"),
        "ja" => Some("ja-JP"),
        "ko" => Some("ko-KR"),
        "de" => Some("de-DE"),
        "fr" => Some("fr-FR"),
        "es" => Some("es-ES"),
        "zh" => Some("zh-CN"),
        "pt" => Some("pt-BR"),
        "it" => Some("it-IT"),
        _ => None,
    }
}

fn entity_token(token: &str) -> bool {
    ((token.is_ascii() && token.len() >= 4)
        || token.chars().filter(|&ch| is_cjk(ch)).nth(1).is_some())
        && !is_stopword(token)
        && !matches!(
            token,
            "official"
                | "home"
                | "wiki"
                | "wikipedia"
                | "news"
                | "site"
                | "website"
                | "公式"
                | "公式サイト"
                | "ニュース"
        )
}

fn cjk_pairs(text: &str) -> impl Iterator<Item = (char, char)> + '_ {
    text.chars()
        .zip(text.chars().skip(1))
        .filter(|&(a, b)| is_cjk(a) && is_cjk(b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecoyKind {
    Spam,
    RepeatedUnrelated,
}

fn repeated_entity(titles: &[(&str, String)]) -> bool {
    let mut urls = HashSet::new();
    let mut counts = HashMap::new();
    for (url, title) in titles {
        if !urls.insert(url) {
            continue;
        }
        // Only count CJK entity tokens on CJK-heavy titles so mixed-script translations stay intact.
        let cjk_chars = title.chars().filter(|&ch| is_cjk(ch)).count();
        let ascii_alpha = title.chars().filter(char::is_ascii_alphabetic).count();
        if cjk_chars < 2 || cjk_chars < ascii_alpha {
            continue;
        }
        let tokens: HashSet<_> = title
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|token| entity_token(token) && token.chars().any(is_cjk))
            .collect();
        for token in tokens {
            let count = counts.entry(token).or_insert(0);
            *count += 1;
            if *count >= 3 {
                return true;
            }
        }
    }
    false
}

fn classify_decoy(results: &[EngineItem], query: &Query) -> Option<DecoyKind> {
    if results.len() < 3 {
        return None;
    }
    let text = query.query_text();
    let terms = crate::results::query_terms(&text);
    if terms.is_empty() || terms.len() > 32 {
        return None;
    }
    // Ranking drops filler such as 公式サイト. Retain its pairs for the weaker signal.
    let pairs: HashSet<_> = cjk_pairs(&fold_width(&text)).collect();
    // Gate repeated-entity filtering to CJK queries where Bing returns unrelated local shops.
    let mut check_repetition = results.len() >= 5 && !pairs.is_empty();
    let mut suspicious = 0;
    let mut titles = Vec::new();
    for item in results {
        let EngineItem::Result(result) = item else {
            continue;
        };
        let fields =
            [&result.title, &result.url, &result.content].map(|s| fold_width(s).to_lowercase());
        if fields
            .iter()
            .any(|s| terms.iter().any(|term| s.contains(term)))
        {
            return None;
        }
        if fields.iter().any(|s| {
            [
                "free porn",
                "porn videos",
                "xxx videos",
                "adult videos",
                "adult dating",
                "online casino",
                "casino bonus",
                "click here to continue",
                "redirecting...",
                "/redirect?url=",
                "/redirect?target=",
            ]
            .iter()
            .any(|signal| s.contains(signal))
        }) {
            suspicious += 1;
        }
        if check_repetition
            && fields
                .iter()
                .any(|s| cjk_pairs(s).any(|pair| pairs.contains(&pair)))
        {
            check_repetition = false;
        }
        if check_repetition {
            let [title, _, _] = fields;
            titles.push((result.url.as_str(), title));
        }
    }
    if suspicious >= 2 {
        Some(DecoyKind::Spam)
    } else if check_repetition && titles.len() >= 5 && repeated_entity(&titles) {
        Some(DecoyKind::RepeatedUnrelated)
    } else {
        None
    }
}

/// Bing web search.
pub struct Bing {
    meta: EngineMeta,
    market: Option<String>,
}

impl Bing {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let market = config
            .opt_str("mkt")
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if let Some(market) = market {
            let parts: Vec<_> = market.split('-').collect();
            if parts.len() != 2
                || parts
                    .iter()
                    .any(|part| part.len() != 2 || !part.bytes().all(|c| c.is_ascii_alphabetic()))
            {
                return Err("bing mkt must be a language-region pair such as en-GB".into());
            }
        }
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            market: market.map(str::to_string),
        }))
    }
}

impl Engine for Bing {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let market = self
            .market
            .as_deref()
            .or_else(|| inferred_market(&query.locale));
        let locale = market.unwrap_or(&query.locale);
        let language = locale_language(locale);
        let region = locale_region(locale);
        let mut pairs: Vec<(&str, String)> = vec![
            ("q", query.query_text()),
            (
                "adlt",
                match query.safesearch {
                    0 => "off",
                    1 => "moderate",
                    _ => "strict",
                }
                .to_string(),
            ),
            (
                "first",
                ((u64::from(pageno.max(1)) - 1) * 10 + 1).to_string(),
            ),
            ("count", "10".to_string()),
        ];
        if let Some(market) = market {
            pairs.push(("mkt", market.to_string()));
        }
        if language != "all" {
            pairs.push(("setlang", language.clone()));
        }
        if region != "all" && !matches!(region.as_str(), "us" | "cn" | "ru") {
            pairs.push(("cc", region));
        }
        if let Some(range) = query.time_range {
            let value = match range {
                TimeRange::Day => "ez1",
                TimeRange::Week => "ez2",
                TimeRange::Month => "ez3",
                TimeRange::Year => "ez5",
            };
            pairs.push(("filters", format!(r#"ex1:"{value}""#)));
        }
        let mut request = EngineRequest::get(format!("{BASE_URL}?{}", query_string(&pairs)))
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            );
        if language != "all" {
            request.set_header("Accept-Language", &format!("{language};q=0.9"));
        }
        Ok(request)
    }

    fn parse(
        &self,
        response: &EngineResponse,
        query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        let body = response.text();
        let html = parse_html(&body);
        let mut results = Vec::new();
        for element in select_elements(&html, "li.b_algo")? {
            let Some(link) = child(element, "h2 a") else {
                continue;
            };
            let Some(href) = attr(link, "href") else {
                continue;
            };
            let Some(url) = absolute_url(&href, "https://www.bing.com/") else {
                continue;
            };
            let title = text(link);
            if title.is_empty() {
                continue;
            }
            let content = text_of(element, "div.b_caption p")
                .or_else(|| text_of(element, "p"))
                .or_else(|| text_of(element, "div.b_snippet"))
                .unwrap_or_default();
            let mut builder = ResultBuilder::new(url, title).content(content);
            if let Some(date) = text_of(element, "span.news_dt") {
                builder = builder.published_date(date);
            }
            results.push(builder.build());
        }
        if results.is_empty() {
            let body = body.to_ascii_lowercase();
            if select_one(&html, "#b_captcha, .b_captcha")?.is_some()
                || [
                    "b_challenge",
                    "solve this puzzle",
                    "turnstile",
                    "checking your browser",
                    "please enable javascript",
                ]
                .iter()
                .any(|marker| body.contains(marker))
            {
                return Err(EngineError::Captcha);
            }
        } else {
            match classify_decoy(&results, query) {
                Some(DecoyKind::Spam) => return Err(EngineError::Captcha),
                // Discard same-script unrelated entity decoys without hard-suspending Bing.
                Some(DecoyKind::RepeatedUnrelated) => return Ok(Vec::new()),
                None => {}
            }
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{engine::EngineRegistry, settings::Settings};

    fn config(name: &str, shortcut: &str, market: &str) -> EngineConfig {
        let mut config = EngineConfig::new(name, "bing", shortcut, &["general"]);
        config
            .extra
            .insert("mkt".into(), toml::Value::String(market.into()));
        config
    }

    #[test]
    fn challenge_text_and_translations_are_valid_results() {
        let engine = Bing::from_config(&config("bing", "bi", "en-GB")).unwrap();
        let query = Query::parse("CAFÉ", &EngineRegistry::default(), &[]);
        for title in ["café", "coffee shop", "Solve this puzzle with b_captcha"] {
            let html = format!(
                r#"<li class="b_algo"><h2><a href="https://example.com/">{title}</a></h2></li>"#
            );
            let response = EngineResponse::new(200, BASE_URL, html.into_bytes());
            assert_eq!(engine.parse(&response, &query).unwrap().len(), 1);
        }
        let challenge =
            EngineResponse::new(200, BASE_URL, br#"<div id="b_captcha"></div>"#.to_vec());
        assert!(matches!(
            engine.parse(&challenge, &query),
            Err(EngineError::Captcha)
        ));
    }

    #[test]
    fn configured_market_overrides_request_locale() {
        let engine = Bing::from_config(&config("bing UK", "buk", "en-GB")).unwrap();
        let mut query = Query::parse("rust", &EngineRegistry::default(), &[]);
        query.locale = "ja-JP".into();
        let request = engine.build_request(&query, 1).unwrap();
        let url = url::Url::parse(&request.url).unwrap();
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs.get("mkt").map(String::as_str), Some("en-GB"));
        assert_eq!(pairs.get("setlang").map(String::as_str), Some("en"));
        assert_eq!(pairs.get("cc").map(String::as_str), Some("gb"));
        assert!(engine.build_request(&query, u32::MAX).is_ok());
        assert!(Bing::from_config(&config("bad", "bad", "en-GB&x=y")).is_err());
    }

    #[test]
    fn registry_keeps_independent_entries_with_the_same_engine_type() {
        let settings = Settings {
            engines: vec![
                config("bing UK", "buk", "en-GB"),
                config("bing Germany", "bde", "de-DE"),
                config("bing Japan", "bjp", "ja-JP"),
            ],
            ..Default::default()
        };
        let registry = EngineRegistry::from_settings(&settings).unwrap();
        assert_eq!(registry.len(), 3);
        for (shortcut, name) in [
            ("buk", "bing UK"),
            ("bde", "bing Germany"),
            ("bjp", "bing Japan"),
        ] {
            let query = Query::parse(&format!("!{shortcut} rust"), &registry, &[]);
            assert_eq!(query.engine_ref_names(), vec![name.to_string()]);
        }
    }

    #[test]
    fn configured_markets_are_opt_in_in_the_default_registry() {
        let registry = EngineRegistry::from_settings(&Settings::defaults()).unwrap();
        assert!(registry.get("bing").is_some());
        assert!(registry.by_shortcut("buk").is_none());
        assert!(registry.by_shortcut("bde").is_none());
        assert!(registry.by_shortcut("bjp").is_none());
    }

    #[test]
    fn bare_languages_infer_the_market_and_country() {
        let engine =
            Bing::from_config(&EngineConfig::new("bing", "bing", "bi", &["general"])).unwrap();
        let mut query = Query::parse("rust", &EngineRegistry::default(), &[]);
        for (locale, market, region) in [
            ("ja", "ja-JP", Some("jp")),
            ("ko", "ko-KR", Some("kr")),
            ("en", "en-US", None),
            ("de", "de-DE", Some("de")),
            ("fr", "fr-FR", Some("fr")),
            ("es", "es-ES", Some("es")),
            ("zh", "zh-CN", None),
            ("pt", "pt-BR", Some("br")),
            ("it", "it-IT", Some("it")),
        ] {
            query.locale = locale.into();
            let request = engine.build_request(&query, 1).unwrap();
            let url = url::Url::parse(&request.url).unwrap();
            let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(pairs.get("mkt").map(String::as_str), Some(market));
            assert_eq!(pairs.get("cc").map(String::as_str), region);
            assert_eq!(pairs.get("setlang").map(String::as_str), Some(locale));
            assert_eq!(
                request.headers["accept"],
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"
            );
        }
    }

    #[test]
    fn empty_challenges_and_unrelated_decoy_cards_are_blocked() {
        let engine = Bing::from_config(&config("bing", "bi", "en-GB")).unwrap();
        let query = Query::parse("ferris", &EngineRegistry::default(), &[]);
        let parse = |body: &str| {
            engine.parse(
                &EngineResponse::new(200, BASE_URL, body.as_bytes().to_vec()),
                &query,
            )
        };
        for marker in [
            r#"<div class="b_captcha"></div>"#,
            "b_challenge",
            "Solve this puzzle",
            "Turnstile",
            "Checking your browser",
            "Please enable JavaScript",
        ] {
            assert!(
                matches!(parse(marker), Err(EngineError::Captcha)),
                "{marker}"
            );
        }
        assert!(parse("No results").unwrap().is_empty());
        let card = |title: &str, path: &str, snippet: &str| {
            format!(
                r#"<li class="b_algo"><h2><a href="https://example.org/{path}">{title}</a></h2><p>{snippet}</p></li>"#
            )
        };
        let pair = card("Online casino", "a", "") + &card("Adult videos", "b", "");
        assert_eq!(parse(&pair).unwrap().len(), 2);
        assert!(matches!(
            parse(&(pair.clone() + &card("Other", "c", ""))),
            Err(EngineError::Captcha)
        ));
        for third in [
            card("Ferris", "c", ""),
            card("Other", "ferris", ""),
            card("Other", "c", "FERRIS"),
        ] {
            assert_eq!(parse(&(pair.clone() + &third)).unwrap().len(), 3);
        }
        let benign =
            card("Online casino", "a", "") + &card("Coffee", "b", "") + &card("Tea", "c", "");
        assert_eq!(parse(&benign).unwrap().len(), 3);
    }

    #[test]
    fn unrelated_ramen_listings_are_decoys() {
        let listings = [
            "えびそば 金行 湘南台店 | 食べログ",
            "金行 湘南台店 メニュー",
            "えびそば 金行 湘南台店 - 口コミ",
            "ラーメン 金行 (湘南台店)",
            "えびそば 金行 湘南台店 - 地図",
            "湘南台店 ｜ えびそば 金行",
        ];
        assert!(parse_titles(&listings).unwrap().is_empty());
        assert_eq!(parse_titles(&listings[..4]).unwrap().len(), 4);
    }

    fn parse_titles(titles: &[&str]) -> Result<Vec<EngineItem>, EngineError> {
        parse_titles_for("東京大学 公式サイト", "ja-JP", titles)
    }

    fn parse_titles_for(
        query_text: &str,
        market: &str,
        titles: &[&str],
    ) -> Result<Vec<EngineItem>, EngineError> {
        let engine = Bing::from_config(&config("bing", "bi", market)).unwrap();
        let query = Query::parse(query_text, &EngineRegistry::default(), &[]);
        let html: String = titles.iter().enumerate().map(|(index, title)| {
            format!(r#"<li class="b_algo"><h2><a href="https://example.org/{index}">{title}</a></h2></li>"#)
        }).collect();
        engine.parse(
            &EngineResponse::new(200, BASE_URL, html.into_bytes()),
            &query,
        )
    }

    #[test]
    fn cross_script_translated_titles_are_not_decoys() {
        let en_titles = [
            "Tokyo University - Official Home",
            "Tokyo Admissions - Official News",
            "Tokyo Research - Official News",
            "Campus Life - News",
            "Academic Calendar - Home",
        ];
        assert_eq!(parse_titles(&en_titles).unwrap().len(), 5);

        let ja_titles = [
            "東京 ラーメン おすすめ 10選",
            "東京 ラーメン ランキング",
            "東京 ラーメン 名店まとめ",
            "渋谷 つけ麺 ガイド",
            "新宿 麺類 レビュー",
        ];
        assert_eq!(
            parse_titles_for("ramen tokyo", "ja-JP", &ja_titles)
                .unwrap()
                .len(),
            5
        );

        let mixed_ja = [
            "OpenAI の対話AIツール比較",
            "OpenAI 新モデル発表まとめ",
            "OpenAI API の使い方入門",
            "生成AIサービス一覧",
            "大規模言語モデル解説",
        ];
        assert_eq!(
            parse_titles_for("chatbot", "ja-JP", &mixed_ja)
                .unwrap()
                .len(),
            5
        );

        let mixed_en = [
            "Official Admissions Portal (東京キャンパス)",
            "Research Institutes Guide (東京キャンパス)",
            "Graduate School Overview (東京キャンパス)",
            "International Exchange Programs",
            "Academic Calendar and Courses",
        ];
        assert_eq!(parse_titles(&mixed_en).unwrap().len(), 5);
    }

    #[test]
    fn partial_cjk_overlap_on_the_last_card_rules_out_a_decoy() {
        let mut titles = [
            "金行 湘南台店",
            "金行 メニュー",
            "金行 口コミ",
            "ラーメン情報",
            "店舗案内",
        ];
        assert!(parse_titles(&titles).unwrap().is_empty());
        for partial in ["大学案内", "学部サイト"] {
            titles[4] = partial;
            assert_eq!(parse_titles(&titles).unwrap().len(), 5);
        }
    }

    #[test]
    fn repeated_tokens_count_once_per_distinct_result() {
        let titles = [
            ("one", "金行 金行 金行".into()),
            ("one", "金行".into()),
            ("two", "金行".into()),
            ("three", "メニュー".into()),
            ("four", "口コミ".into()),
        ];
        assert!(!repeated_entity(&titles));
    }

    #[test]
    fn time_filter_is_encoded_once_and_unset_language_is_omitted() {
        let engine =
            Bing::from_config(&EngineConfig::new("bing", "bing", "bi", &["general"])).unwrap();
        let mut query = Query::parse("rust", &EngineRegistry::default(), &[]);
        query.locale = "all".into();
        query.time_range = Some(TimeRange::Week);
        let request = engine.build_request(&query, 1).unwrap();
        let url = url::Url::parse(&request.url).unwrap();
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs.get("filters").map(String::as_str),
            Some(r#"ex1:"ez2""#)
        );
        assert!(!request.headers.contains_key("accept-language"));
    }
}
