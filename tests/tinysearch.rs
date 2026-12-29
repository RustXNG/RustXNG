use rustxng::engine::{EngineHandle, EngineRegistry, EngineResponse, Method};
use rustxng::query::{Query, TimeRange};
use rustxng::settings::{EngineConfig, Settings};

fn config() -> EngineConfig {
    let mut config = EngineConfig::new("tinysearch", "tinysearch", "tiny", &["general", "web"]);
    config.api_key = Some("synthetic-tinyfish-key".into());
    config
}
fn engine() -> EngineHandle {
    rustxng::engines::build(&config()).unwrap()
}
fn query(value: &str) -> Query {
    Query::parse(value, &EngineRegistry::default(), &[])
}

#[test]
fn exact_request_uses_get_paging_and_sensitive_key() {
    let engine = engine();
    let request = engine
        .build_request(&query("東京 rust & async"), 1)
        .unwrap();
    assert_eq!(request.method, Method::Get);
    let url = reqwest::Url::parse(&request.url).unwrap();
    assert_eq!(url.host_str(), Some("api.search.tinyfish.ai"));
    let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    assert_eq!(
        pairs,
        vec![
            ("query".to_string(), "東京 rust & async".to_string()),
            ("page".to_string(), "0".to_string())
        ]
    );
    assert_eq!(request.headers["x-api-key"], "synthetic-tinyfish-key");
    assert!(request.headers["x-api-key"].is_sensitive());
    assert_eq!(request.headers["x-tf-client-name"], "rustxng");
    assert!(!request.headers.contains_key("authorization"));
    assert!(request.json.is_none());
    assert!(engine.meta().paging);
    assert!(engine.meta().time_range_support);
    assert!(!engine.meta().safesearch);
    assert!(!engine.meta().language_support);
    assert!(engine.build_request(&query("   "), 1).is_err());
}
#[test]
fn pages_time_ranges_and_query_limit() {
    let engine = engine();
    let page = |n| {
        let request = engine.build_request(&query("rust"), n).unwrap();
        reqwest::Url::parse(&request.url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "page")
            .unwrap()
            .1
            .into_owned()
    };
    assert_eq!(page(2), "1");
    assert_eq!(page(11), "10");
    assert!(engine.build_request(&query("rust"), 0).is_err());
    assert!(engine.build_request(&query("rust"), 12).is_err());
    for (range, minutes) in [
        (TimeRange::Day, "1440"),
        (TimeRange::Week, "10080"),
        (TimeRange::Month, "43200"),
        (TimeRange::Year, "525600"),
    ] {
        let mut q = query("rust");
        q.time_range = Some(range);
        let request = engine.build_request(&q, 1).unwrap();
        let url = reqwest::Url::parse(&request.url).unwrap();
        let value = url
            .query_pairs()
            .find(|(k, _)| k == "recency_minutes")
            .unwrap()
            .1
            .into_owned();
        assert_eq!(value, minutes);
    }
    let long = "é".repeat(2100);
    let request = engine.build_request(&query(&long), 1).unwrap();
    let url = reqwest::Url::parse(&request.url).unwrap();
    let sent = url
        .query_pairs()
        .find(|(k, _)| k == "query")
        .unwrap()
        .1
        .into_owned();
    assert_eq!(sent.chars().count(), 2000);
}
#[test]
fn rejects_invalid_configuration_without_echoing_values() {
    for key in ["secret\nmalformed", "secret-é"] {
        let mut c = config();
        c.api_key = Some(key.into());
        let error = rustxng::engines::build(&c).err().unwrap();
        assert!(!error.contains("secret"));
    }
    let mut c = config();
    c.api_key = Some("  synthetic-tinyfish-key\n".into());
    let request = rustxng::engines::build(&c)
        .unwrap()
        .build_request(&query("rust"), 1)
        .unwrap();
    assert_eq!(request.headers["x-api-key"], "synthetic-tinyfish-key");
}
#[test]
fn parses_results_dates_empty_and_failure_responses() {
    let response = EngineResponse::new(200, "https://api.search.tinyfish.ai", br#"{"query":"rust","results":[{"position":1,"site_name":"Rust","url":"https://www.rust-lang.org/","title":"<b>Rust</b> Programming Language","snippet":"A <i>language</i> empowering everyone","date":"2026-12-01"},{"position":2,"url":"https://example.com/","snippet":"no title"},{"url":"javascript:bad","title":"bad"},{"title":"missing URL"}],"total_results":4,"page":0}"#.to_vec());
    let items = engine().parse(&response, &query("rust")).unwrap();
    assert_eq!(items.len(), 2);
    let rustxng::engine::EngineItem::Result(first) = &items[0] else {
        panic!("result expected")
    };
    assert_eq!(first.title, "Rust Programming Language");
    assert_eq!(first.content, "A language empowering everyone");
    assert_eq!(first.published_date.as_deref(), Some("2026-12-01"));
    let rustxng::engine::EngineItem::Result(second) = &items[1] else {
        panic!("result expected")
    };
    assert_eq!(second.title, "https://example.com/");
    assert_eq!(second.published_date, None);
    for body in [
        b"{}".as_slice(),
        br#"{"results":[]}"#,
        br#"{"results":null}"#,
    ] {
        assert!(
            engine()
                .parse(&EngineResponse::new(200, "", body.to_vec()), &query("rust"))
                .unwrap()
                .is_empty()
        );
    }
    let valid = br#"{"results":[{"url":"https://example.org/","title":"Valid"}]}"#;
    for status in [301, 401, 402, 403, 429, 500] {
        assert!(
            engine()
                .parse(
                    &EngineResponse::new(status, "", valid.to_vec()),
                    &query("rust")
                )
                .is_err()
        );
    }
    let err = engine()
        .parse(
            &EngineResponse::new(200, "", b"secret diagnostic".to_vec()),
            &query("rust"),
        )
        .err()
        .unwrap()
        .to_string();
    assert!(!err.contains("secret"));
}
#[test]
fn shipped_engine_is_key_gated_in_unified_defaults() {
    let settings = Settings::defaults();
    assert_eq!(settings.engine("tinysearch").unwrap().disabled, Some(false));
}
