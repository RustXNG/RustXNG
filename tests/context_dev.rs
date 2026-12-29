use rustxng::engine::{EngineHandle, EngineRegistry, EngineResponse, Method};
use rustxng::query::Query;
use rustxng::settings::{EngineConfig, Settings};

fn config() -> EngineConfig {
    let mut config = EngineConfig::new("context_dev", "context_dev", "ctxt", &["general", "web"]);
    config.api_key = Some("synthetic-context-key".into());
    config
}
fn engine() -> EngineHandle {
    rustxng::engines::build(&config()).unwrap()
}
fn query(value: &str) -> Query {
    Query::parse(value, &EngineRegistry::default(), &[])
}

#[test]
fn exact_request_uses_highlights_and_sensitive_bearer() {
    let engine = engine();
    let request = engine.build_request(&query("東京 rust async"), 1).unwrap();
    assert_eq!(request.url, "https://api.context.dev/v1/search");
    assert_eq!(request.method, Method::Post);
    assert_eq!(
        request.headers["authorization"],
        "Bearer synthetic-context-key"
    );
    assert!(request.headers["authorization"].is_sensitive());
    let body = request.json.unwrap();
    assert_eq!(
        body,
        serde_json::json!({"query":"東京 rust async", "index":{"id":"web","highlights":{}},"limit":10})
    );
    assert!(!engine.meta().paging);
    assert!(!engine.meta().time_range_support);
    assert!(!engine.meta().safesearch);
    assert!(!engine.meta().language_support);
    assert!(engine.build_request(&query("   "), 1).is_err());
}
#[test]
fn rejects_invalid_configuration_without_echoing_values() {
    let mut c = config();
    c.api_key = Some("secret\nmalformed".into());
    let error = rustxng::engines::build(&c).err().unwrap();
    assert!(!error.contains("secret"));
    for count in [0, 101, -1] {
        let mut c = config();
        c.extra
            .insert("results_per_page".into(), toml::Value::Integer(count));
        assert!(rustxng::engines::build(&c).is_err());
    }
}
#[test]
fn parses_highlights_partial_empty_and_failure_responses() {
    let response = EngineResponse::new(200, "https://api.context.dev/v1/search", br#"{"results":[{"url":"https://example.org/","title":"<b>Rust</b>","description":"fallback","highlights":[{"text":"<i>Relevant</i> passage"},{"text":"Second passage"}]},{"url":"https://example.com/","description":"fallback"},{"url":"javascript:bad","title":"bad"},{"title":"missing URL"}]}"#.to_vec());
    let items = engine().parse(&response, &query("rust")).unwrap();
    assert_eq!(items.len(), 2);
    let rustxng::engine::EngineItem::Result(first) = &items[0] else {
        panic!("result expected")
    };
    assert_eq!(first.title, "Rust");
    assert_eq!(first.content, "Relevant passage Second passage");
    let rustxng::engine::EngineItem::Result(second) = &items[1] else {
        panic!("result expected")
    };
    assert_eq!(second.content, "fallback");
    assert_eq!(second.title, "https://example.com/");
    for body in [b"{}".as_slice(), br#"{"results":[]}"#] {
        assert!(
            engine()
                .parse(&EngineResponse::new(200, "", body.to_vec()), &query("rust"))
                .unwrap()
                .is_empty()
        );
    }
    for status in [401, 429, 500] {
        assert!(
            engine()
                .parse(
                    &EngineResponse::new(status, "", b"secret diagnostic".to_vec()),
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
    assert_eq!(
        settings.engine("context_dev").unwrap().disabled,
        Some(false)
    );
}
#[test]
fn keeps_publish_dates_only_when_provided_as_strings() {
    let response = EngineResponse::new(
        200,
        "https://api.context.dev/v1/search",
        br#"{"results":[
            {"url":"https://example.org/dated","published_at":"2017-06-12T00:00:00.000Z"},
            {"url":"https://example.org/null","published_at":null},
            {"url":"https://example.org/missing"},
            {"url":"https://example.org/number","published_at":1497225600}
        ]}"#
        .to_vec(),
    );
    let items = engine().parse(&response, &query("rust")).unwrap();
    let dates: Vec<Option<&str>> = items
        .iter()
        .map(|item| {
            let rustxng::engine::EngineItem::Result(result) = item else {
                panic!("result expected")
            };
            result.published_date.as_deref()
        })
        .collect();
    assert_eq!(dates, [Some("2017-06-12T00:00:00.000Z"), None, None, None]);
}
