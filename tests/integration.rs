//! End-to-end tests: a fake engine served over HTTP, the whole search pipeline
//! and the public HTTP API.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, Uri, header};
use axum::routing::get;
use http_body_util::BodyExt;
use tower::ServiceExt;

use rustxng::aggregator::Searcher;
use rustxng::engine::FailureKind;
use rustxng::fetch::PageReader;
use rustxng::settings::{CircuitSettings, EngineConfig, LimiterSettings, Settings};
use rustxng::web::{AppState, router};

/// The JSON payload the fake Mwmbl engine answers with.
const MWMBL_RESPONSE: &str = r#"[
  {
    "url": "https://example.com/rust",
    "title": [{"value": "The Rust "}, {"value": "Programming Language"}],
    "extract": [{"value": "A language empowering everyone."}]
  },
  {
    "url": "https://example.com/rust-book",
    "title": [{"value": "The Rust Book"}],
    "extract": [{"value": "Learn Rust."}]
  }
]"#;

/// Start the fake engine and return its base URL.
async fn start_fake_engine() -> String {
    start_fake_engine_with_response(MWMBL_RESPONSE.to_string()).await
}

async fn start_fake_engine_with_response(response: String) -> String {
    let app = Router::new().route(
        "/api/v1/search/",
        get(move || async { ([(header::CONTENT_TYPE, "application/json")], response) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}/api/v1")
}

/// Start a fake OpenAI-compatible endpoint that answers after `delay`.
async fn start_slow_llm(delay: std::time::Duration) -> String {
    let app = Router::new().route(
        "/chat/completions",
        axum::routing::post(move || async move {
            tokio::time::sleep(delay).await;
            axum::Json(serde_json::json!({
                "choices": [{"message": {"content": "[\"rust\"]"}}]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// Settings with a single engine pointing at the fake server.
fn settings_for(base_url: &str) -> Settings {
    let mut settings = Settings::defaults();
    settings.search.wikipedia_index_path = String::new();
    settings.search.local_index_path = String::new();
    let mut engine = EngineConfig::new("mwmbl", "mwmbl", "mwm", &["general"]);
    engine.base_url = Some(base_url.to_string());
    engine.timeout = Some(1.0);
    settings.engines = vec![engine];
    settings.search.autocomplete = "none".to_string();
    settings.search.timeout_limit = 1.0;
    settings.server.secret_key = "test".to_string();
    settings
}

fn app(settings: Settings) -> Router {
    let searcher = Searcher::new(settings).expect("searcher");
    router(AppState::new(searcher))
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).to_string()
}

async fn get_uri(app: &Router, uri: &str) -> (StatusCode, String, axum::http::HeaderMap) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = body_text(response).await;
    (status, body, headers)
}

#[tokio::test]
async fn homepage_categories_select_form_values_without_empty_search_links() {
    let mut settings = settings_for("http://127.0.0.1:1");
    settings.categories_as_tabs = vec!["general".into(), "it".into()];
    let app = app(settings);
    let (status, body, _) = get_uri(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    let html = scraper::Html::parse_document(&body);
    let tabs = scraper::Selector::parse(".tabs input[type=radio][name=category]").unwrap();
    let values: Vec<_> = html
        .select(&tabs)
        .map(|input| {
            assert_eq!(input.value().attr("form"), Some("search-form"));
            input.value().attr("value").unwrap()
        })
        .collect();
    assert_eq!(values, ["general", "it"]);
    assert_eq!(
        html.select(&scraper::Selector::parse(".tabs a").unwrap())
            .count(),
        0
    );
    let (status, _, _) = get_uri(&app, "/search?q=&format=json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn html_templates_escape_text_and_quoted_form_values() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    let instance = r#"<img data-template-probe="instance"> & 日本語"#;
    settings.general.instance_name = instance.into();
    let app = app(settings);
    let query = r#"" data-template-probe="query"><img data-template-probe="query">"#;
    let mut parameters = url::form_urlencoded::Serializer::new(String::new());
    parameters.append_pair("q", query);
    parameters.append_pair("engines", "mwmbl");
    let search = format!("/search?{}", parameters.finish());

    for uri in ["/", search.as_str()] {
        let (status, body, _) = get_uri(&app, uri).await;
        assert_eq!(status, StatusCode::OK);
        let html = scraper::Html::parse_document(&body);
        let injected = scraper::Selector::parse("[data-template-probe]").unwrap();
        assert_eq!(html.select(&injected).count(), 0, "{uri}");
        let title = scraper::Selector::parse("title").unwrap();
        assert!(
            html.select(&title)
                .next()
                .unwrap()
                .text()
                .collect::<String>()
                .contains(instance)
        );
        if uri != "/" {
            let input = scraper::Selector::parse("input[name=q]").unwrap();
            assert_eq!(
                html.select(&input).next().unwrap().value().attr("value"),
                Some(query)
            );
        }
    }
}

#[tokio::test]
async fn json_search_returns_merged_results() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    let (status, body, headers) = get_uri(&app, "/search?q=rust&format=json&full=1").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );

    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["search_query"], "rust");
    assert_eq!(json["results"].as_array().unwrap().len(), 2);
    assert_eq!(json["results"][0]["url"], "https://example.com/rust");
    assert_eq!(json["results"][0]["title"], "The Rust Programming Language");
    assert_eq!(json["results"][0]["engines"][0], "mwmbl");
    assert!(json["number_of_results"].as_u64().unwrap() >= 2);
}

#[tokio::test]
async fn json_search_explains_the_ranking_only_on_request() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));
    let base = "/search?q=latest%20rust&format=json";

    let (status, plain, _) = get_uri(&app, base).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!plain.contains("score_breakdown"));
    assert!(!plain.contains("query_understanding"));
    for field in ["search_mode", "fallback_used", "source_family"] {
        assert!(!plain.contains(field), "{field} changes the default body");
    }
    let (_, declined, _) = get_uri(&app, &format!("{base}&explain=0")).await;
    assert_eq!(declined, plain, "the default body does not change");

    for flag in ["1", "true", "yes", "on"] {
        let (status, body, _) = get_uri(&app, &format!("{base}&explain={flag}")).await;
        assert_eq!(status, StatusCode::OK);
        let mut json: serde_json::Value = serde_json::from_str(&body).unwrap();
        let understanding = json
            .as_object_mut()
            .unwrap()
            .remove("query_understanding")
            .expect("query analysis");
        assert_eq!(understanding["normalized"], "latest rust");
        assert_eq!(understanding["intent"], "news");
        assert_eq!(understanding["intent_confidence"], 1);
        assert_eq!(understanding["freshness"], "recent");
        let body = json.as_object_mut().unwrap();
        assert_eq!(body.remove("search_mode").unwrap(), "hybrid");
        assert_eq!(body.remove("fallback_used").unwrap(), false);
        for result in json["results"].as_array_mut().unwrap() {
            let score = result["score"].as_f64().unwrap();
            let breakdown: rustxng::results::ScoreBreakdown = serde_json::from_value(
                result
                    .as_object_mut()
                    .unwrap()
                    .remove("score_breakdown")
                    .expect("score components"),
            )
            .unwrap();
            assert!((breakdown.total() - score).abs() < 1e-9);
            let family = result.as_object_mut().unwrap().remove("source_family");
            assert_eq!(family.unwrap(), "external");
        }
        let plain: serde_json::Value = serde_json::from_str(&plain).unwrap();
        assert_eq!(json, plain, "an explanation only adds fields");
    }

    let (_, full, _) = get_uri(&app, &format!("{base}&full=1&explain=1")).await;
    let full: serde_json::Value = serde_json::from_str(&full).unwrap();
    assert!(full["results"][0]["score_breakdown"].is_object());
    assert!(full["query_understanding"].is_object());
}

#[tokio::test]
async fn json_search_only_caps_result_count_when_requested() {
    let results: Vec<_> = (0..201)
        .map(|index| {
            serde_json::json!({
                "url": format!("https://example.com/page/{index}"),
                "title": [{"value": format!("Rust page {index}")}],
                "extract": [{"value": "Documentation."}]
            })
        })
        .collect();
    let base_url = start_fake_engine_with_response(serde_json::to_string(&results).unwrap()).await;
    let app = app(settings_for(&base_url));
    let search = "/search?q=rust&format=json&explain=1";
    for (suffix, expected) in [("", 201), ("&max_results=200", 200)] {
        let (status, body, _) = get_uri(&app, &format!("{search}{suffix}")).await;
        assert_eq!(status, StatusCode::OK);
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["results"].as_array().unwrap().len(), expected);
        assert!(body["results"][0]["score_breakdown"].is_object());
    }
}

#[tokio::test]
async fn raw_content_honors_a_configured_limit_above_eight_thousand_characters() {
    let text = "日本語の本文。".repeat(3000);
    let page = format!("<article>{text}</article>");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("http://example.com:{}/article", address.port());
    let upstream = Router::new()
        .route(
            "/api/v1/search/",
            get(move || async move {
                axum::Json(serde_json::json!([{
                    "url": url,
                    "title": [{"value": "Japanese article"}],
                    "extract": [{"value": "Article text."}]
                }]))
            }),
        )
        .route(
            "/article",
            get(move || async move { ([(header::CONTENT_TYPE, "text/html")], page) }),
        );
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    std::fs::write(
        &path,
        format!(
            r#"use_default_settings = false
[search]
raw_content_chars = 20000
[[engines]]
name = "mwmbl"
engine = "mwmbl"
base_url = "http://{address}/api/v1"
"#
        ),
    )
    .unwrap();
    let settings = Settings::load(Some(&path)).unwrap();
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader = PageReader::new(
        &searcher.settings.outgoing,
        &[("example.com".into(), address)],
    )
    .unwrap();
    let app = router(AppState::new(searcher));

    let (status, body, _) = get_uri(
        &app,
        "/search?q=article&format=json&full=1&include_raw_content=1",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let expected: String = text.chars().take(20000).chain(['…']).collect();
    assert_eq!(json["results"][0]["raw_content"], expected);
    assert_eq!(json["results"][0]["raw_content_truncated"], true);
}

#[tokio::test]
async fn raw_content_uses_only_the_explicit_language_and_separates_cached_variants() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("http://example.com:{}/start", address.port());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed = requests.clone();
    let redirects = Arc::new(Mutex::new(Vec::new()));
    let redirected = redirects.clone();
    let engine_calls = Arc::new(AtomicUsize::new(0));
    let engine_counter = engine_calls.clone();
    let upstream = Router::new()
        .route(
            "/api/v1/search/",
            get(move || {
                engine_counter.fetch_add(1, Ordering::SeqCst);
                let url = url.clone();
                async move {
                    axum::Json(serde_json::json!([{
                        "url": url,
                        "title": [{"value": "Language article"}],
                        "extract": [{"value": "Article text."}],
                    }]))
                }
            }),
        )
        .route(
            "/article",
            get(move |headers: HeaderMap| {
                let language = headers
                    .get(header::ACCEPT_LANGUAGE)
                    .map(|value| value.to_str().unwrap().to_string());
                let text = match language.as_deref() {
                    Some("ko-kr,ko;q=0.9,en;q=0.8") => "한국어 페이지",
                    Some("en-us") => "English page",
                    None => "Default page",
                    value => panic!("unexpected page language: {value:?}"),
                };
                observed.lock().unwrap().push(language);
                async move {
                    (
                        [(header::CONTENT_TYPE, "text/html")],
                        format!("<article>{text}</article>"),
                    )
                }
            }),
        )
        .route(
            "/start",
            get(move |headers: HeaderMap| {
                redirected.lock().unwrap().push(
                    headers
                        .get(header::ACCEPT_LANGUAGE)
                        .map(|value| value.to_str().unwrap().to_string()),
                );
                async { axum::response::Redirect::temporary("/article") }
            }),
        )
        .route(
            "/robots.txt",
            get(|headers: HeaderMap| async move {
                assert!(!headers.contains_key(header::ACCEPT_LANGUAGE));
                "User-agent: *\nAllow: /\n"
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let mut settings = settings_for(&format!("http://{address}/api/v1"));
    settings.search.site_scoped_retry = false;
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader = PageReader::new(
        &searcher.settings.outgoing,
        &[("example.com".into(), address)],
    )
    .unwrap();
    let app = router(AppState::new(searcher));
    let base = "/search?q=article&format=json&full=1&include_raw_content=1&language=ko";
    for (preference, expected) in [
        ("", "Default page"),
        ("KO-KR, ko;q=0.900, en;q=0.8", "한국어 페이지"),
        ("en-US", "English page"),
        ("ko-kr,ko;q=0.9,en;q=0.8", "한국어 페이지"),
        ("", "Default page"),
    ] {
        let parameter = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("accept_language", preference)
            .finish();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("{base}&{parameter}"))
                    .header(header::ACCEPT_LANGUAGE, "fr")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["results"][0]["raw_content"], expected);
    }
    assert_eq!(
        *requests.lock().unwrap(),
        [
            None,
            Some("ko-kr,ko;q=0.9,en;q=0.8".into()),
            Some("en-us".into())
        ]
    );
    assert_eq!(*redirects.lock().unwrap(), *requests.lock().unwrap());
    assert_eq!(engine_calls.load(Ordering::SeqCst), 1);

    let (status, body, _) = get_uri(&app,
        "/search?q=invalid&format=json&include_raw_content=1&accept_language=en%0D%0AX-Test%3Ainjected",
    ).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("accept_language")
    );
    assert_eq!(engine_calls.load(Ordering::SeqCst), 1);
    assert_eq!(requests.lock().unwrap().len(), 3);
    server.abort();
}

#[tokio::test]
async fn agent_facing_filters_limit_and_scope_the_results() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    // max_results caps the JSON payload.
    let (_, body, _) = get_uri(&app, "/search?q=rust&format=json&max_results=1").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 1);

    // include_domains keeps only matching hosts (subdomains included).
    let (_, body, _) = get_uri(
        &app,
        "/search?q=rust&format=json&include_domains=example.com",
    )
    .await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 2);

    let (_, body, _) = get_uri(
        &app,
        "/search?q=rust&format=json&include_domains=other.test",
    )
    .await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 0);

    // exclude_domains drops the known host again.
    let (_, body, _) = get_uri(
        &app,
        "/search?q=rust&format=json&exclude_domains=example.com",
    )
    .await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn research_returns_evidence_without_an_llm() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    let (status, body, headers) = get_uri(&app, "/research?q=rust").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );

    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    // No LLM configured: sub-queries still run and an evidence bundle returns.
    assert!(json["llm_used"] == false);
    assert!(json["report"].is_null());
    assert!(!json["queries"].as_array().unwrap().is_empty());
    let sources = json["sources"].as_array().unwrap();
    assert!(!sources.is_empty());
    assert!(sources[0]["url"].is_string());
    assert!(sources[0]["content"].is_string());

    // A missing question is a client error.
    let (status, _, _) = get_uri(&app, "/research").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn staged_strategy_returns_the_same_results() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.search.strategy = rustxng::settings::SearchStrategy::Staged;
    settings.search.staged_tier = 1;
    settings.search.staged_min_results = 1;
    let app = app(settings);

    let (status, body, _) = get_uri(&app, "/search?q=rust&format=json").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn html_search_renders_the_result_page() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    let (status, body, headers) = get_uri(&app, "/search?q=rust").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(body.contains("The Rust Programming Language"));
    assert!(body.contains("example.com/rust"));
    assert!(body.contains("name=\"q\""));
    assert!(body.contains("mwmbl"));
}

#[tokio::test]
async fn html_search_rejects_executable_result_and_infobox_urls() {
    let upstream = Router::new()
        .route(
            "/api/v1/search/",
            get(|| async {
                axum::Json(serde_json::json!([
                    {"url": "javascript:void(0)", "title": "unsafe"},
                    {"url": "JaVaScRiPt:void(0)", "title": "unsafe case"},
                    {"url": "java\nscript:void(0)", "title": "unsafe whitespace"},
                    {"url": "https://example.com/safe", "title": "safe"},
                    {"url": "/docs/a.pdf", "title": "local document"}
                ]))
            }),
        )
        .route(
            "/",
            get(|| async {
                axum::Json(serde_json::json!({
                    "Heading": "reference",
                    "Abstract": "reference content",
                    "AbstractURL": "https://example.com/reference",
                    "AbstractSource": "safe reference",
                    "DefinitionURL": "JaVaScRiPt:void(0)",
                    "DefinitionSource": "unsafe reference"
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let mut settings = settings_for(&format!("http://{address}/api/v1"));
    let mut definitions =
        EngineConfig::new("definitions", "duckduckgo_definitions", "dd", &["general"]);
    definitions.base_url = Some(format!("http://{address}"));
    settings.engines.push(definitions);
    let app = app(settings);
    let (status, body, _) = get_uri(&app, "/search?q=example").await;
    assert_eq!(status, StatusCode::OK);
    let html = scraper::Html::parse_document(&body);
    let selector = scraper::Selector::parse("a.result-title, .infobox a").unwrap();
    let mut links: Vec<_> = html
        .select(&selector)
        .map(|anchor| anchor.value().attr("href").unwrap())
        .collect();
    links.sort_unstable();
    assert_eq!(
        links,
        vec![
            "/docs/a.pdf",
            "https://example.com/reference",
            "https://example.com/reference",
            "https://example.com/safe",
        ]
    );
}

#[tokio::test]
async fn csv_and_rss_formats_are_served() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    let (status, body, headers) = get_uri(&app, "/search?q=rust&format=csv").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/csv")
    );
    assert!(body.starts_with("title,url,content,host,engine,score,type"));
    assert!(body.contains("The Rust Programming Language"));

    let (status, body, headers) = get_uri(&app, "/search?q=rust&format=rss").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/xml")
    );
    assert!(body.contains("<rss version=\"2.0\""));
    assert!(body.contains("<link>https://example.com/rust</link>"));
}

#[tokio::test]
async fn static_pages_and_metadata_are_served() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    let (status, body, _) = get_uri(&app, "/healthz").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "OK");

    let (status, body, _) = get_uri(&app, "/config").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["engines"][0]["name"], "mwmbl");
    assert_eq!(json["engines"][0]["shortcut"], "mwm");

    let (status, body, _) = get_uri(&app, "/opensearch.xml").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<OpenSearchDescription"));
    assert!(body.contains("/search?q={searchTerms}"));

    let (status, _, _) = get_uri(&app, "/static/style.css").await;
    assert_eq!(status, StatusCode::OK);

    // Branding assets are compiled into the binary and served with a cache hint.
    for (path, content_type) in [
        ("/favicon.ico", "image/x-icon"),
        ("/static/logo.png", "image/png"),
        ("/static/logo-wordmark.png", "image/png"),
        ("/static/logo-wordmark-light.png", "image/png"),
    ] {
        let (status, body, headers) = get_uri(&app, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(
            headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some(content_type),
            "{path}"
        );
        assert!(
            headers
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .contains("max-age="),
            "{path} carries a cache hint"
        );
        assert!(
            body.len() > 1000,
            "{path} is a real asset, not an empty body"
        );
    }

    // Every HTML page links the icon.
    let (status, body, _) = get_uri(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains(r#"<link rel="icon" href="/favicon.ico""#),
        "{body}"
    );

    let (status, body, _) = get_uri(&app, "/about").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("AGPL-3.0-or-later"));

    let (status, body, _) = get_uri(&app, "/stats").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Statistics"));
}

#[tokio::test]
async fn missing_query_and_unknown_routes_are_reported() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    let (status, _, _) = get_uri(&app, "/search?format=json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body, _) = get_uri(&app, "/definitely/not/a/route").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("page not found"));

    let (status, _, _) = get_uri(&app, "/search?q=rust&format=xml").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn client_errors_keep_the_requested_output_format() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    // A JSON client cannot read an HTML error page.
    let (status, body, headers) = get_uri(&app, "/search?format=json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["error"], "missing query");

    // The entry point bounds the page number, so engine offsets cannot
    // overflow on an unbounded u32 (A16).
    let (status, body, headers) =
        get_uri(&app, "/search?q=rust&format=json&pageno=4294967295").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(
        json["error"]
            .as_str()
            .unwrap()
            .contains("page number is out of range"),
        "unexpected body: {body}"
    );

    // CSV and RSS get a readable plain-text body instead of the template.
    let (status, body, headers) = get_uri(&app, "/search?format=csv").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .starts_with("text/plain")
    );
    assert_eq!(body, "missing query");

    // HTML stays the default rendering.
    let (status, body, headers) = get_uri(&app, "/search").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .starts_with("text/html")
    );
    assert!(body.contains("missing query"));
}

#[tokio::test]
async fn overlong_queries_are_rejected_before_the_engines_run() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    let long = "a".repeat(2049);
    let (status, body, _) = get_uri(&app, &format!("/search?q={long}&format=json")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(
        json["error"].as_str().unwrap().contains("too long"),
        "unexpected body: {body}"
    );

    let accepted = "a".repeat(2048);
    let (status, _, _) = get_uri(&app, &format!("/search?q={accepted}&format=json")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn readyz_reports_whether_the_instance_can_search() {
    let base_url = start_fake_engine().await;
    let configured = app(settings_for(&base_url));
    let (status, body, _) = get_uri(&configured, "/readyz").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["ready"], true, "{body}");
    assert_eq!(json["engines"], 1);
    let engine_status = json["engine_status"].as_array().expect("engine_status");
    assert_eq!(engine_status.len(), 1, "{body}");
    assert_eq!(engine_status[0]["engine"], "mwmbl", "{body}");
    assert_eq!(engine_status[0]["available"], true, "{body}");
    assert_eq!(engine_status[0]["circuit"], "closed", "{body}");

    // The process answers, but no source can return a result.
    let mut settings = settings_for("http://127.0.0.1:1");
    settings.engines = Vec::new();
    let empty = app(settings);
    let (status, body, _) = get_uri(&empty, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["ready"], false, "{body}");
    assert_eq!(json["engines"], 0);
    assert_eq!(json["local_index"], false);
    assert_eq!(json["reasons"].as_array().unwrap().len(), 2, "{body}");
    assert_eq!(json["engine_status"], serde_json::json!([]), "{body}");

    // /healthz keeps reporting only the process.
    let (status, body, _) = get_uri(&empty, "/healthz").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "OK");
}

#[tokio::test]
async fn media_proxies_share_the_rate_limiter() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.server.image_proxy = true;
    settings.server.limiter = LimiterSettings::Enabled(true);
    settings.server.limiter_max = 1;
    settings.server.limiter_window = 60;
    let app = app(settings);

    let unsigned = "/image_proxy?url=https%3A%2F%2Fexample.com%2Fa.png";
    let (status, _, _) = get_uri(&app, unsigned).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the signature is still required"
    );

    // The second call is refused before any upstream work starts.
    let (status, body, headers) = get_uri(&app, unsigned).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key(header::RETRY_AFTER));
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .starts_with("text/plain"),
        "media rejections stay plain text"
    );
    assert!(
        body.contains("too many requests"),
        "unexpected body: {body}"
    );
}

#[tokio::test]
async fn html_pages_apply_security_headers_and_home_overrides() {
    let mut settings = settings_for(&start_fake_engine().await);
    settings.search.autocomplete = "mwmbl".into();
    let app = app(settings);
    for uri in ["/", "/search?q=rust", "/preferences", "/about", "/stats"] {
        let (status, body, headers) = get_uri(&app, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::X_FRAME_OPTIONS], "SAMEORIGIN");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert!(!body.contains("Settings file:"));
    }
    let (status, body, _) = get_uri(&app, "/?theme=dark&autocomplete=none").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("data-theme=\"dark\""));
    assert!(body.contains("var remoteEnabled = false"));
    for uri in ["/?theme=invalid", "/?autocomplete=invalid"] {
        let (status, _, headers) = get_uri(&app, uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
    }
}

#[tokio::test]
async fn open_tabs_follow_autocomplete_cookie_changes_unless_overridden() {
    let mut settings = settings_for(&start_fake_engine().await);
    settings.search.autocomplete = "mwmbl".into();
    let app = app(settings);
    for uri in ["/", "/search?q=rust"] {
        for cookie in ["", "autocomplete=wikipedia"] {
            let (status, body) = get_with_cookie(&app, uri, cookie).await;
            assert_eq!(status, StatusCode::OK);
            assert!(body.contains("var remoteEnabled = true"));
            assert!(!body.contains("&backend=mwmbl"));
            assert!(!body.contains("&backend=wikipedia"));
            assert!(body.contains("&backend=none"));
        }
    }
    let (_, body) = get_with_cookie(&app, "/?autocomplete=wikipedia", "autocomplete=none").await;
    assert!(body.contains("&backend=wikipedia"));
    let (status, body) = get_with_cookie(&app, "/autocompleter?q=rust", "autocomplete=none").await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "[]"));
}

#[tokio::test]
async fn preferences_enforce_origin_and_fetch_metadata() {
    let mut settings = settings_for("http://127.0.0.1:1");
    settings.server.base_url = Some("https://search.example/".into());
    let app = app(settings);
    for (origin, site, allowed) in [
        ("https://search.example", "same-origin", true),
        ("https://search.example", "cross-site", false),
        ("https://search.example.other", "same-site", false),
        ("http://search.example", "same-site", false),
        ("https://search.example:8443", "same-site", false),
        ("null", "same-site", false),
        ("", "cross-site", false),
    ] {
        let mut request = Request::post("/preferences")
            .header(header::HOST, "search.example")
            .header("sec-fetch-site", site);
        if !origin.is_empty() {
            request = request.header(header::ORIGIN, origin);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::from("action=reset")).unwrap())
            .await
            .unwrap();
        if allowed {
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            assert!(
                response.headers()[header::SET_COOKIE]
                    .to_str()
                    .unwrap()
                    .contains("SameSite=Lax")
            );
        } else {
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin} {site}");
            assert!(!response.headers().contains_key(header::SET_COOKIE));
        }
    }
}

#[tokio::test]
async fn preferences_are_stored_in_cookies() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    let body = "action=save&language=ja&safesearch=2&category=general&enabled_engine=mwmbl&enabled_plugin=hostnames";
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/preferences")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookies: Vec<String> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap().to_string())
        .collect();
    assert!(
        cookies
            .iter()
            .all(|cookie| cookie.contains("; SameSite=Lax"))
    );
    assert!(
        cookies
            .iter()
            .any(|cookie| cookie.starts_with("language=ja"))
    );
    assert!(
        cookies
            .iter()
            .any(|cookie| cookie.starts_with("safesearch=2"))
    );
}

#[tokio::test]
async fn an_unreachable_engine_is_reported_as_unresponsive() {
    // Port 9 is the discard service: nothing is listening there.
    let app = app(settings_for("http://127.0.0.1:9/api/v1"));
    let (status, body, _) = get_uri(&app, "/search?q=rust&format=json&full=1").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(json["results"].as_array().unwrap().is_empty());
    // Upstream shape: [[engine, "Translated error"], ...]
    let unresponsive = json["unresponsive_engines"].as_array().unwrap();
    assert_eq!(unresponsive[0][0], "mwmbl");
    assert!(
        unresponsive[0][1].as_str().unwrap().contains("rror")
            || unresponsive[0][1].as_str().unwrap().contains("imeout")
    );
}

#[tokio::test]
async fn bangs_select_engines_and_languages() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    let (status, body, _) = get_uri(&app, "/search?q=%21mwmbl+rust&format=json&full=1").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 2);

    // An unknown bang is not a bang: it stays part of the search terms.
    let (status, body, _) = get_uri(&app, "/search?q=%21nosuch+rust&format=json&full=1").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["search_query"], "!nosuch rust");
}

#[test]
fn the_default_settings_build_every_engine() {
    let searcher = Searcher::new(Settings::defaults()).expect("searcher");
    assert!(searcher.registry.len() >= 20);
    assert!(Arc::strong_count(&searcher.registry) >= 1);
}

#[tokio::test]
async fn metrics_endpoint_exposes_engine_counters() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));
    get_uri(&app, "/search?q=rust&format=json&full=1").await;

    let (status, body, headers) = get_uri(&app, "/metrics").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/openmetrics-text")
    );
    assert!(body.contains("# HELP searxng_engines_request_count_total"));
    // The exact engine count depends on how many passes ran (the site-scoped
    // retry may query the same engine twice), so assert the shape, not a value.
    let result_line = body
        .lines()
        .find(|line| line.starts_with("searxng_engines_result_count_total{engine=\"mwmbl\"}"))
        .expect("the mwmbl result counter is exported");
    let count: u64 = result_line
        .rsplit(' ')
        .next()
        .and_then(|value| value.parse().ok())
        .expect("the counter value is a number");
    assert!(count >= 2, "expected at least two results, got {count}");
    let searches: u64 = body
        .lines()
        .find(|line| line.starts_with("searxng_search_requests_total"))
        .and_then(|line| line.rsplit(' ').next())
        .and_then(|value| value.parse().ok())
        .expect("the search counter is exported");
    assert!(
        searches >= 1,
        "expected at least one search, got {searches}"
    );
    assert!(body.trim_end().ends_with("# EOF"));
}

#[tokio::test]
async fn image_proxy_refuses_unsigned_and_private_urls() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.server.image_proxy = true;
    settings.server.secret_key = "test-secret".to_string();
    let app = app(settings);

    let (status, _, _) = get_uri(&app, "/image_proxy?url=https%3A%2F%2Fexample.com%2Fa.png").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "missing signature must be refused"
    );

    let (status, _, _) = get_uri(
        &app,
        "/image_proxy?url=https%3A%2F%2Fexample.com%2Fa.png&h=deadbeef",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "wrong signature must be refused"
    );

    // A correctly signed private address is still refused (SSRF guard), which
    // is stricter than upstream.
    let url = "http://127.0.0.1:9/secret";
    let signature = rustxng::web::image_proxy::signature("test-secret", url);
    let uri = format!(
        "/image_proxy?url={}&h={signature}",
        url.replace(':', "%3A").replace('/', "%2F")
    );
    let (status, _, _) = get_uri(&app, &uri).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "private addresses must be refused"
    );
}

#[tokio::test]
async fn image_proxy_is_disabled_by_default() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));
    let (status, _, _) = get_uri(
        &app,
        "/image_proxy?url=https%3A%2F%2Fexample.com%2Fa.png&h=x",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_rate_limiter_answers_429_after_the_limit() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.server.limiter = LimiterSettings::Enabled(true);
    settings.server.limiter_max = 2;
    settings.server.limiter_window = 60;
    let app = app(settings);

    let mut statuses = Vec::new();
    for _ in 0..3 {
        let (status, _, _) = get_uri(&app, "/search?q=rust&format=json&full=1").await;
        statuses.push(status);
    }
    assert_eq!(
        statuses,
        vec![
            StatusCode::OK,
            StatusCode::OK,
            StatusCode::TOO_MANY_REQUESTS
        ]
    );

    // /healthz is not limited
    let (status, _, _) = get_uri(&app, "/healthz").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn the_rate_limiter_sets_retry_after_on_a_limited_json_request() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.server.limiter = LimiterSettings::Enabled(true);
    // The smallest window (1 s) keeps the test free of sleeps: one request
    // over the limit is refused straight away with the remaining delay.
    settings.server.limiter_window = 1;
    settings.server.limiter_max = 1;
    let app = app(settings);

    let (status, _, _) = get_uri(&app, "/search?q=rust&format=json&full=1").await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, headers) = get_uri(&app, "/search?q=rust&format=json&full=1").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let retry_after = headers
        .get(header::RETRY_AFTER)
        .expect("a 429 answers with Retry-After")
        .to_str()
        .expect("Retry-After is ASCII")
        .parse::<u64>()
        .expect("Retry-After is an integer number of seconds");
    assert!(retry_after >= 1, "unexpected Retry-After: {retry_after}");
}

#[tokio::test]
async fn autocomplete_ignores_unknown_backends_and_shares_the_limiter() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.server.limiter = LimiterSettings::Enabled(true);
    settings.server.limiter_max = 1;
    settings.server.limiter_window = 60;
    let app = app(settings);

    // Only names this build knows are contacted, so a long list cannot turn
    // one request into many outbound calls.
    let (status, body, _) =
        get_uri(&app, "/autocompleter?q=rust&backend=unknown,also-unknown").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "[]");

    // The handler counts against the shared limiter.
    let (status, body, _) = get_uri(&app, "/autocompleter?q=rust&backend=duckduckgo").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(json["error"].is_string(), "unexpected body: {body}");
}

#[tokio::test]
async fn concurrent_research_requests_are_bounded() {
    let base_url = start_fake_engine().await;
    let llm = start_slow_llm(std::time::Duration::from_secs(2)).await;
    let mut settings = settings_for(&base_url);
    settings.search.site_scoped_retry = false;
    settings.research.enabled = true;
    settings.research.base_url = llm;
    settings.research.api_key = "test-key".into();
    settings.research.max_concurrency = 1;
    let app = app(settings);

    let first = app.clone();
    let running =
        tokio::spawn(async move { get_uri(&first, "/research?q=rust&max_queries=1").await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let (status, body, _) = get_uri(&app, "/research?q=rust&max_queries=1").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(
        body.contains("too many concurrent research"),
        "unexpected body: {body}"
    );

    let (status, _, _) = running.await.unwrap();
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn research_stops_at_its_own_deadline() {
    let base_url = start_fake_engine().await;
    let llm = start_slow_llm(std::time::Duration::from_secs(5)).await;
    let mut settings = settings_for(&base_url);
    settings.search.site_scoped_retry = false;
    settings.research.enabled = true;
    settings.research.base_url = llm;
    settings.research.api_key = "test-key".into();
    settings.research.deadline = 1;
    let app = app(settings);

    let (status, body, _) = get_uri(&app, "/research?q=rust&max_queries=1").await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    assert!(body.contains("did not finish"), "unexpected body: {body}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(json["error"].is_string());
}

#[tokio::test]
async fn research_and_search_share_limits_before_outbound_requests() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let engine_calls = Arc::new(AtomicUsize::new(0));
    let llm_calls = Arc::new(AtomicUsize::new(0));
    let engine_counter = engine_calls.clone();
    let llm_counter = llm_calls.clone();
    let upstream = Router::new()
        .route(
            "/api/v1/search/",
            get(move || {
                engine_counter.fetch_add(1, Ordering::SeqCst);
                async { axum::Json(serde_json::json!([])) }
            }),
        )
        .route(
            "/chat/completions",
            axum::routing::post(move || {
                llm_counter.fetch_add(1, Ordering::SeqCst);
                async {
                    axum::Json(serde_json::json!({
                        "choices": [{"message": {"content": "[\"rust\"]"}}]
                    }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let search = "/search?q=rust&format=json";
    let research = "/research?q=rust&max_queries=1";

    for first in [search, research] {
        engine_calls.store(0, Ordering::SeqCst);
        llm_calls.store(0, Ordering::SeqCst);
        let mut settings = settings_for(&format!("{origin}/api/v1"));
        settings.server.limiter = LimiterSettings::Enabled(true);
        settings.server.limiter_max = 1;
        settings.search.site_scoped_retry = false;
        settings.research.enabled = true;
        settings.research.base_url = origin.clone();
        settings.research.api_key = "test-key".into();
        let app = app(settings);

        let (status, _, _) = get_uri(&app, first).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        let expected_llm_calls = if first == research { 2 } else { 0 };
        assert_eq!(engine_calls.load(Ordering::SeqCst), 1);
        assert_eq!(llm_calls.load(Ordering::SeqCst), expected_llm_calls);

        for blocked in [research, search] {
            let (status, _, headers) = get_uri(&app, blocked).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{blocked}");
            assert!(headers.contains_key(header::RETRY_AFTER));
            assert_eq!(engine_calls.load(Ordering::SeqCst), 1);
            assert_eq!(llm_calls.load(Ordering::SeqCst), expected_llm_calls);
        }
    }
    server.abort();
}

/// The JSON payload the fake YaCy engine answers with.
const YACY_RESPONSE: &str = r#"{
  "channels": [{
    "items": [
      {"link": "https://example.com/yacy", "title": "YaCy Result", "description": "A result."}
    ]
  }]
}"#;

/// The JSON payload the fake declarative JSON engine answers with.
const JSON_ENGINE_RESPONSE: &str = r#"{
  "results": [
    {"url": "https://example.com/json", "title": "JSON Result", "content": "A result."}
  ]
}"#;

/// Start fake engines that record every request URI, and return the base
/// URL plus the recording.
async fn start_recording_engines() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_yacy = seen.clone();
    let seen_json = seen.clone();
    let app = Router::new()
        .route(
            "/yacysearch.json",
            get(move |uri: Uri| {
                let seen = seen_yacy.clone();
                async move {
                    seen.lock().unwrap().push(uri.to_string());
                    ([(header::CONTENT_TYPE, "application/json")], YACY_RESPONSE)
                }
            }),
        )
        .route(
            "/jsonsearch",
            get(move |uri: Uri| {
                let seen = seen_json.clone();
                async move {
                    seen.lock().unwrap().push(uri.to_string());
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        JSON_ENGINE_RESPONSE,
                    )
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}"), seen)
}

/// Settings with two language-aware fake engines: YaCy reads
/// `Query::engine_language`, the declarative JSON engine reads
/// `Query::locale` through its `{lang}` URL placeholder.
fn language_settings(base_url: &str) -> Settings {
    let mut settings = Settings::defaults();
    settings.search.wikipedia_index_path = String::new();
    settings.search.local_index_path = String::new();
    let mut yacy = EngineConfig::new("yacy", "yacy", "ya", &["general"]);
    yacy.base_url = Some(base_url.to_string());
    yacy.timeout = Some(1.0);
    let mut json = EngineConfig::new("fakejson", "json_engine", "fj", &["general"]);
    json.search_url = Some(format!("{base_url}/jsonsearch?q={{query}}&lang={{lang}}"));
    json.timeout = Some(1.0);
    for (key, value) in [
        ("results_query", "results"),
        ("url_query", "url"),
        ("title_query", "title"),
        ("content_query", "content"),
    ] {
        json.extra
            .insert(key.to_string(), toml::Value::String(value.to_string()));
    }
    settings.engines = vec![yacy, json];
    settings.search.autocomplete = "none".to_string();
    settings.search.timeout_limit = 1.0;
    settings.server.secret_key = "test".to_string();
    settings
}

#[tokio::test]
async fn language_parameter_reaches_the_engines() {
    let (base_url, seen) = start_recording_engines().await;
    let app = app(language_settings(&base_url));

    // The shape search-API clients send: q + language + format=json.
    let (status, body, _) = get_uri(&app, "/search?q=rust&format=json&language=fr").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 2);
    {
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .any(|uri| uri.starts_with("/yacysearch.json") && uri.contains("lr=lang_fr")),
            "yacy saw: {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|uri| uri.starts_with("/jsonsearch") && uri.contains("lang=fr")),
            "json engine saw: {seen:?}"
        );
    }

    // A `:lang` bang wins over the parameter, like upstream.
    seen.lock().unwrap().clear();
    let (status, _, _) = get_uri(&app, "/search?q=%3Aja+rust&format=json&language=fr").await;
    assert_eq!(status, StatusCode::OK);
    {
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .any(|uri| uri.starts_with("/yacysearch.json") && uri.contains("lr=lang_ja")),
            "yacy saw: {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|uri| uri.starts_with("/jsonsearch") && uri.contains("lang=ja")),
            "json engine saw: {seen:?}"
        );
    }

    // `auto` detects the query language and also reaches engines that use
    // the request locale directly, such as the JSON engine's `{lang}`.
    seen.lock().unwrap().clear();
    let (status, _, _) = get_uri(
        &app,
        "/search?q=%E6%97%A5%E6%9C%AC%E8%AA%9E&format=json&language=auto",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    {
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .any(|uri| uri.starts_with("/yacysearch.json") && uri.contains("lr=lang_ja")),
            "yacy saw: {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|uri| uri.starts_with("/jsonsearch") && uri.contains("lang=ja")),
            "json engine saw: {seen:?}"
        );
    }

    // An invalid language is a client error, like upstream.
    let (status, _, _) = get_uri(&app, "/search?q=rust&format=json&language=not-a-language").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body, _) = get_uri(&app, "/search?q=rust&format=json&language=xyz").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["error"], "invalid language code: xyz");
}

#[tokio::test]
async fn the_search_form_offers_a_time_range() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));
    let (status, body, _) = get_uri(&app, "/search?q=rust&time_range=week").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("name=\"time_range\""));
    assert!(body.contains("value=\"week\" selected"));
    assert!(body.contains("Past week"));
}

/// Helper: create settings with no engines and resting enabled after 1 empty result.
fn resting_test_settings() -> Settings {
    let mut settings = Settings::defaults();
    settings.search.wikipedia_index_path = String::new();
    settings.search.local_index_path = String::new();
    settings.engines.clear();
    settings.search.empty_result_limit = 1;
    settings.search.empty_result_cooldown = 300;
    settings.server.secret_key = "test".to_string();
    settings
}

#[tokio::test]
async fn stats_endpoint_shows_resting_engines() {
    let settings = resting_test_settings();
    let searcher = Searcher::new(settings).expect("searcher");

    // Manually trigger resting by recording an empty success
    searcher.states.record_success(
        "testeng",
        0,
        std::time::Duration::from_millis(50),
        &searcher.settings.search,
    );

    let app = router(AppState::new(searcher));

    // /stats HTML should show the Resting column
    let (status, body, _) = get_uri(&app, "/stats").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("<th>Resting</th>"),
        "stats should have Resting column"
    );
    assert!(
        body.contains("empty results"),
        "resting engine should show 'empty results'"
    );

    // /stats/errors JSON should include resting fields
    let (status, body, _) = get_uri(&app, "/stats/errors").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let engines = json.as_array().unwrap();
    let eng = engines.iter().find(|e| e["engine"] == "testeng").unwrap();
    assert!(
        eng["resting"].as_bool().unwrap(),
        "engine should be resting"
    );
    assert!(
        eng["resting_for"].as_f64().unwrap() > 0.0,
        "resting_for should be positive"
    );
    // suspended should be false (resting is distinct from failure suspension)
    assert!(
        !eng["suspended"].as_bool().unwrap(),
        "engine should not be suspended"
    );
}

#[tokio::test]
async fn metrics_endpoint_reports_readiness_cache_and_limiter() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.server.limiter = LimiterSettings::Enabled(true);
    settings.server.limiter_max = 5;
    let configured = app(settings);
    get_uri(&configured, "/search?q=rust&format=json&full=1").await;
    // A rejected request must be visible as a 4xx in the same exposition.
    let (status, _, _) = get_uri(&configured, "/search?format=json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body, _) = get_uri(&configured, "/metrics").await;
    assert_eq!(status, StatusCode::OK);
    // Readiness uses the same evaluation as /readyz and --check-config.
    assert!(body.contains("searxng_ready 1"), "{body}");
    assert!(body.contains("searxng_engines_configured 1"), "{body}");
    assert!(body.contains("searxng_local_index 0"), "{body}");
    assert!(body.contains("searxng_cache_error_total 0"), "{body}");
    let cache_bytes = body
        .lines()
        .find(|line| line.starts_with("searxng_cache_bytes "))
        .expect("cache bytes are exported");
    assert!(
        cache_bytes
            .rsplit(' ')
            .next()
            .unwrap()
            .parse::<u64>()
            .is_ok(),
        "{cache_bytes}"
    );
    let allowed = body
        .lines()
        .find(|line| line.starts_with("searxng_limiter_requests_total{verdict=\"allowed\"}"))
        .expect("allowed requests are exported");
    let allowed: u64 = allowed
        .rsplit(' ')
        .next()
        .unwrap()
        .parse()
        .expect("counter");
    assert!(allowed >= 1, "every allowed request is counted: {allowed}");
    assert!(
        body.contains("searxng_limiter_requests_total{verdict=\"blocked\"} 0"),
        "{body}"
    );
    let tracked = body
        .lines()
        .find(|line| line.starts_with("searxng_limiter_tracked "))
        .expect("tracked clients are exported");
    let tracked: u64 = tracked.rsplit(' ').next().unwrap().parse().expect("gauge");
    assert!(tracked >= 1, "{tracked}");

    // Search latency is exported as a sum/count pair.
    let duration_line = body
        .lines()
        .find(|line| line.starts_with("searxng_search_duration_seconds_count "))
        .expect("the search count is exported");
    let searches: u64 = duration_line
        .rsplit(' ')
        .next()
        .unwrap()
        .parse()
        .expect("counter");
    assert!(searches >= 1, "one search ran: {searches}");
    let sum_line = body
        .lines()
        .find(|line| line.starts_with("searxng_search_duration_seconds_sum "))
        .expect("the search sum is exported");
    let total: f64 = sum_line.rsplit(' ').next().unwrap().parse().expect("float");
    assert!(total > 0.0, "the search took measurable time: {total}");

    // Responses are counted by status class for error-rate alerts. The
    // exposition itself is counted after it is rendered, so 2xx >= 1.
    for (class, minimum) in [("2xx", 1u64), ("4xx", 1u64)] {
        let line = body
            .lines()
            .find(|line| {
                line.starts_with(&format!(
                    "searxng_http_responses_total{{status=\"{class}\"}}"
                ))
            })
            .unwrap_or_else(|| panic!("status class {class} is exported:\n{body}"));
        let value: u64 = line.rsplit(' ').next().unwrap().parse().expect("counter");
        assert!(
            value >= minimum,
            "{class} is {value}, expected at least {minimum}"
        );
    }

    // A profile without any source reports that it cannot search.
    let mut empty = settings_for("http://127.0.0.1:1");
    empty.engines = Vec::new();
    let empty_app = app(empty);
    let (status, body, _) = get_uri(&empty_app, "/metrics").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("searxng_ready 0"), "{body}");
    assert!(body.contains("searxng_engines_configured 0"), "{body}");
}

/// Every shipped engine must build a request for the whole accepted page
/// range without panicking and without producing an unusable URL.
///
/// The HTTP entry point caps pageno at 1000 (MAX_PAGENO), so engines only
/// have to survive that range; configuration-dependent errors (missing API
/// keys and the like) are allowed, panics are not.
#[test]
fn every_configured_engine_builds_requests_within_the_page_limit() {
    use rustxng::query::Query;

    let searcher = Searcher::new(Settings::defaults()).expect("searcher");
    let query = Query::parse("rust ownership", &searcher.registry, &[]);
    let mut built = 0usize;
    let mut failures = Vec::new();
    for handle in searcher.registry.iter() {
        for pageno in [1u32, 2, 1000] {
            match handle.build_request(&query, pageno) {
                Ok(request) => {
                    let parsed = url::Url::parse(&request.url)
                        .unwrap_or_else(|error| panic!("{} page {pageno}: {error}", handle.name()));
                    assert!(
                        matches!(parsed.scheme(), "http" | "https"),
                        "{} page {pageno} produced {}",
                        handle.name(),
                        request.url
                    );
                    built += 1;
                }
                Err(error) => failures.push((handle.name().to_string(), pageno, error.to_string())),
            }
        }
    }
    for (engine, pageno, error) in &failures {
        println!("deferred {engine} page {pageno}: {error}");
    }
    // A page-specific failure is a real defect: an engine that builds page 1
    // must also build the higher pages the HTTP entry point accepts.
    let config_errors: std::collections::HashSet<&str> = failures
        .iter()
        .filter(|(_, pageno, _)| *pageno == 1)
        .map(|(engine, _, _)| engine.as_str())
        .collect();
    for (engine, pageno, error) in &failures {
        assert!(
            *pageno == 1 || config_errors.contains(engine.as_str()),
            "{engine} builds page 1 but fails at page {pageno}: {error}"
        );
    }
    println!(
        "built {built} engine requests; {} engine/page combinations returned an error",
        failures.len()
    );
    assert!(
        built >= 30,
        "only {built} engine requests could be built; failures: {failures:?}"
    );
}

#[tokio::test]
async fn metrics_endpoint_exposes_resting_gauges() {
    let settings = resting_test_settings();
    let searcher = Searcher::new(settings).expect("searcher");
    // One empty success reaches the limit, so the engine starts resting.
    searcher.states.record_success(
        "testeng",
        0,
        std::time::Duration::from_millis(50),
        &searcher.settings.search,
    );

    let app = router(AppState::new(searcher));
    let (status, body, _) = get_uri(&app, "/metrics").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("searxng_engines_resting{engine=\"testeng\"} 1"),
        "the resting gauge is exported: {body}"
    );
    let seconds = body
        .lines()
        .find(|line| line.starts_with("searxng_engines_resting_seconds{engine=\"testeng\"}"))
        .expect("the remaining rest time is exported");
    let value: f64 = seconds.rsplit(' ').next().unwrap().parse().expect("gauge");
    assert!(value > 0.0, "resting seconds: {value}");
}

#[tokio::test]
async fn stats_shows_recovery_from_resting() {
    let settings = resting_test_settings();
    let searcher = Searcher::new(settings).expect("searcher");
    searcher.states.record_success(
        "testeng",
        0,
        std::time::Duration::from_millis(50),
        &searcher.settings.search,
    );
    let resting = searcher
        .engine_snapshots()
        .into_iter()
        .find(|engine| engine.engine == "testeng")
        .expect("the engine is tracked");
    assert!(resting.resting, "empty results put the engine to rest");

    // A page with results ends the rest immediately.
    searcher.states.record_success(
        "testeng",
        3,
        std::time::Duration::from_millis(50),
        &searcher.settings.search,
    );
    let recovered = searcher
        .engine_snapshots()
        .into_iter()
        .find(|engine| engine.engine == "testeng")
        .expect("the engine is tracked");
    assert!(!recovered.resting, "a result ends the rest");

    let app = router(AppState::new(searcher));
    let (status, _, _) = get_uri(&app, "/stats").await;
    assert_eq!(status, StatusCode::OK);
}

/// Settings with no fixed engine whose circuit opens on two failures.
fn circuit_test_settings() -> Settings {
    let mut settings = Settings::defaults();
    settings.search.wikipedia_index_path = String::new();
    settings.search.local_index_path = String::new();
    settings.engines.clear();
    // Keep the suspension ladder out of the way: this test is about the
    // statistical layer, not about a hard block.
    settings.search.ban_time_on_fail = 0;
    settings.search.max_ban_time_on_fail = 0;
    settings.search.circuit = CircuitSettings {
        window: 2,
        minimum_samples: 2,
        failure_ratio: 1.0,
        // A long period keeps the rendered remaining time away from the
        // one-second boundary that a stalled test runner could cross.
        open_seconds: 600,
        max_open_seconds: 600,
        ..CircuitSettings::default()
    };
    settings.server.secret_key = "test".to_string();
    settings
}

#[tokio::test]
async fn stats_endpoint_shows_the_circuit_breaker() {
    let searcher = Searcher::new(circuit_test_settings()).expect("searcher");
    for _ in 0..2 {
        searcher
            .states
            .record_failure("testeng", FailureKind::Timeout, &searcher.settings.search);
    }
    let app = router(AppState::new(searcher));

    let (status, body, _) = get_uri(&app, "/stats").await;
    assert_eq!(status, StatusCode::OK);
    for header in ["Circuit", "Failure rate", "Samples", "Open for"] {
        assert!(
            body.contains(&format!("<th>{header}</th>")),
            "the {header} column is rendered: {body}"
        );
    }
    // The columns are rendered in the header order above; parse the engine
    // row so a shifted cell cannot pass unnoticed.
    let html = scraper::Html::parse_document(&body);
    let row_selector = scraper::Selector::parse("tr").unwrap();
    let cell_selector = scraper::Selector::parse("td").unwrap();
    let row = html
        .select(&row_selector)
        .find(|row| row.text().any(|text| text.trim() == "testeng"))
        .expect("the engine row is rendered");
    let cells: Vec<String> = row
        .select(&cell_selector)
        .map(|cell| cell.text().collect::<String>().trim().to_string())
        .collect();
    assert_eq!(cells.len(), 11, "{cells:?}");
    assert_eq!(cells[7], "open", "{cells:?}");
    assert_eq!(cells[8], "100%", "{cells:?}");
    assert_eq!(cells[9], "2", "{cells:?}");
    assert!(
        cells[10]
            .strip_suffix('s')
            .is_some_and(|seconds| seconds.parse::<u64>().is_ok_and(|seconds| seconds > 0)),
        "the remaining open time is rendered in seconds: {cells:?}"
    );

    // The JSON view carries the same state, so scripts and the page agree.
    let (status, body, _) = get_uri(&app, "/stats/errors").await;
    assert_eq!(status, StatusCode::OK);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    let engine = json
        .as_array()
        .unwrap()
        .iter()
        .find(|engine| engine["engine"] == "testeng")
        .expect("the engine is tracked");
    assert_eq!(engine["circuit"], "open");
    assert_eq!(engine["circuit_samples"], 2);
    assert_eq!(engine["circuit_failure_ratio"], 1.0);
}

#[tokio::test]
async fn readyz_reports_per_engine_status_without_changing_http_readiness() {
    let searcher = Searcher::new(circuit_test_settings()).expect("searcher");
    for _ in 0..2 {
        searcher
            .states
            .record_failure("testeng", FailureKind::Timeout, &searcher.settings.search);
    }
    let app = router(AppState::new(searcher));

    // The circuit is open, but /readyz still describes configuration: no
    // engine was built and no index is open, so the instance is not ready.
    let (status, body, _) = get_uri(&app, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["ready"], false, "{body}");
    let engine = json["engine_status"]
        .as_array()
        .unwrap()
        .iter()
        .find(|engine| engine["engine"] == "testeng")
        .expect("runtime state is listed even when the engine never entered the registry");
    assert_eq!(engine["available"], false, "{body}");
    assert_eq!(engine["circuit"], "open", "{body}");

    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.search.circuit = CircuitSettings {
        window: 2,
        minimum_samples: 2,
        failure_ratio: 1.0,
        open_seconds: 600,
        max_open_seconds: 600,
        ..CircuitSettings::default()
    };
    settings.search.ban_time_on_fail = 0;
    settings.search.max_ban_time_on_fail = 0;
    let searcher = Searcher::new(settings).expect("searcher");
    for _ in 0..2 {
        searcher
            .states
            .record_failure("mwmbl", FailureKind::Timeout, &searcher.settings.search);
    }
    let app = router(AppState::new(searcher));
    let (status, body, _) = get_uri(&app, "/readyz").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an open circuit does not take a configured instance out of readiness: {body}"
    );
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["ready"], true, "{body}");
    let engine = json["engine_status"]
        .as_array()
        .unwrap()
        .iter()
        .find(|engine| engine["engine"] == "mwmbl")
        .expect("the configured engine is listed");
    assert_eq!(engine["available"], false, "{body}");
    assert_eq!(engine["suspended"], false, "{body}");
    assert_eq!(engine["circuit"], "open", "{body}");
}

#[tokio::test]
async fn metrics_endpoint_exposes_the_circuit_breaker() {
    let searcher = Searcher::new(circuit_test_settings()).expect("searcher");
    for _ in 0..2 {
        searcher
            .states
            .record_failure("testeng", FailureKind::Timeout, &searcher.settings.search);
    }
    let app = router(AppState::new(searcher));

    let (status, body, _) = get_uri(&app, "/metrics").await;
    assert_eq!(status, StatusCode::OK);
    let label = "engine=\"testeng\"";
    for phase in ["closed", "half-open", "open"] {
        let expected = if phase == "open" { 1 } else { 0 };
        assert!(
            body.contains(&format!(
                "searxng_engines_circuit_state{{{label},state=\"{phase}\"}} {expected}\n"
            )),
            "the {phase} phase is exported:\n{body}"
        );
    }
    assert!(
        body.contains(&format!(
            "searxng_engines_circuit_failure_ratio{{{label}}} 1.000000\n"
        )),
        "the window failure rate is exported:\n{body}"
    );
    assert!(
        body.contains(&format!("searxng_engines_circuit_samples{{{label}}} 2\n")),
        "the sample count is exported:\n{body}"
    );
    let open_seconds = body
        .lines()
        .find(|line| line.starts_with("searxng_engines_circuit_open_seconds{"))
        .expect("the remaining open time is exported");
    let value: f64 = open_seconds.rsplit(' ').next().unwrap().parse().unwrap();
    assert!(value > 0.0 && value <= 600.0, "{open_seconds}");
    assert!(
        body.contains(&format!(
            "searxng_engines_consecutive_failures{{{label}}} 2\n"
        )),
        "consecutive failures are exported:\n{body}"
    );
}

#[tokio::test]
async fn oversized_request_bodies_are_rejected() {
    let base_url = start_fake_engine().await;
    let app = app(settings_for(&base_url));

    // A normal preference update still goes through.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/preferences")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("action=save&language=ja"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);

    // 100 KiB is over the 64 KiB limit, although axum would allow 2 MiB.
    let big = format!("q={}", "a".repeat(100_000));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/search")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(big))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // A JSON caller still receives JSON when axum rejects the request first.
    let big = format!("q={}", "a".repeat(100_000));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/search?format=json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(big))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json")
    );
    let body = body_text(response).await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(json["error"].is_string(), "{body}");

    // A query-string rejection is rendered the same way.
    let (status, body, _) = get_uri(&app, "/search?q=rust&format=json&pageno=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(json["error"].is_string(), "{body}");
}

#[tokio::test]
async fn invalid_requests_still_count_against_the_limiter() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.server.limiter = LimiterSettings::Enabled(true);
    settings.server.limiter_max = 1;
    settings.server.limiter_window = 60;
    let app = app(settings);

    // The first request is rejected for its format but still spends the slot.
    let (status, _, _) = get_uri(&app, "/search?q=rust&format=bogus").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // The next one is refused before validation runs, so a rejection is not a
    // way to send unlimited invalid requests.
    let (status, _, _) = get_uri(&app, "/search?q=rust&format=bogus").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn media_proxies_do_not_spend_the_api_window() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    settings.server.image_proxy = true;
    settings.server.limiter = LimiterSettings::Enabled(true);
    settings.server.limiter_max = 1;
    settings.server.limiter_window = 60;
    let app = app(settings);

    // One request is allowed. A media request must be charged to the page
    // windows, not to the JSON API window: the second media request is
    // blocked by BURST_WINDOW, and the API window is still free for a search.
    let unsigned = "/image_proxy?url=https%3A%2F%2Fexample.com%2Fa.png";
    let (status, _, _) = get_uri(&app, unsigned).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body, _) = get_uri(&app, unsigned).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        !body.contains("API_WINDOW"),
        "media requests are not API traffic: {body}"
    );
}

#[tokio::test]
async fn readyz_is_not_ready_when_the_local_index_cannot_open() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("meta.json"), "not json").expect("write a corrupt index");
    let mut settings = settings_for("http://127.0.0.1:1");
    settings.engines = Vec::new();
    settings.search.local_index_path = dir.path().to_string_lossy().into_owned();
    let app = app(settings);

    let (status, body, _) = get_uri(&app, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["ready"], false, "{body}");
    assert_eq!(
        json["local_index"], false,
        "a directory that cannot be opened is not an index: {body}"
    );
}

#[test]
fn check_config_requires_an_open_index_in_local_only_mode() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("settings.toml");
    std::fs::write(
        &config,
        r#"
use_default_settings = false

[search]
mode = "local_only"
local_index_path = ""
wikipedia_index_path = ""

[[engines]]
name = "mwmbl"
engine = "mwmbl"
shortcut = "mwm"
categories = ["general"]
"#,
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rustxng"))
        .args(["--check-config", "--config"])
        .arg(config)
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["engines"], 1);
    assert_eq!(report["local_index"], false);
    assert_eq!(report["ready"], false);
}

/// MCP over Streamable HTTP is opt-in, and once enabled it answers the
/// protocol's initialize request on the shared listener.
#[tokio::test]
async fn mcp_over_http_is_off_by_default_and_answers_when_enabled() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);

    // Default: no endpoint at all.
    assert!(!settings.mcp.http);
    let disabled = app(settings.clone());
    let (status, _, _) = get_uri(&disabled, "/mcp").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "MCP is opt-in");

    // Enabled: the transport answers an initialize request.
    settings.mcp.http = true;
    let app = app(settings);
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" }
        }
    });
    let request = Request::builder()
        .method("POST")
        .uri("/mcp")
        // The transport validates Host against its allowed list (loopback by
        // default); oneshot does not add one.
        .header("host", "127.0.0.1:29483")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert!(
        response.status().is_success(),
        "initialize failed with {}",
        response.status()
    );
    let text = body_text(response).await;
    assert!(text.contains("rustxng"), "server info is missing: {text}");
}

/// A forward proxy that counts and drops every outbound connection.
async fn connection_trap() -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let seen = connections.clone();
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    (format!("http://{address}"), connections)
}

async fn get_with_cookie(app: &Router, uri: &str, cookie: &str) -> (StatusCode, String) {
    let request = Request::builder()
        .uri(uri)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    (response.status(), body_text(response).await)
}

/// A local index holding one page that matches "rust".
fn rust_index() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let index = rustxng::localindex::LocalIndex::open_for_write(directory.path()).unwrap();
    index
        .add(&rustxng::localindex::Page {
            url: "https://docs.example/rust",
            title: "Rust",
            body: "Notes on rust.",
            lang: "en",
            snippet: "",
        })
        .unwrap();
    index.commit().unwrap();
    directory
}

#[tokio::test]
async fn local_only_instances_never_request_remote_suggestions() {
    let (trap, connections) = connection_trap().await;
    let index = rust_index();
    let mut base = settings_for("http://127.0.0.1:1");
    base.search.autocomplete = "duckduckgo".into();
    base.search.local_index_path = index.path().display().to_string();
    base.outgoing.proxies.insert("all".into(), trap);

    // Hybrid by default, but local-only for lack of an external engine.
    let mut engineless = base.clone();
    engineless.engines.clear();
    let mut by_setting = base.clone();
    by_setting.search.mode = Some(rustxng::settings::SearchMode::LocalOnly);

    for settings in [engineless, by_setting] {
        let app = app(settings);
        for uri in [
            "/",
            "/search?q=rust",
            "/search?q=rust&autocomplete=wikipedia",
        ] {
            let (status, body) = get_with_cookie(&app, uri, "autocomplete=duckduckgo").await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            assert!(body.contains("var remoteEnabled = false"), "{uri}");
            assert!(!body.contains("&backend=wikipedia"), "{uri}");
        }
        for uri in [
            "/autocompleter?q=rust",
            "/autocompleter?q=rust&backend=wikipedia",
        ] {
            let (status, body) = get_with_cookie(&app, uri, "autocomplete=duckduckgo").await;
            assert_eq!((status, body.as_str()), (StatusCode::OK, "[]"), "{uri}");
        }
    }
    assert_eq!(connections.load(Ordering::SeqCst), 0);

    // The trap does see the suggestions of an instance that may go online.
    let (status, _) = get_with_cookie(&app(base), "/autocompleter?q=rust", "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(connections.load(Ordering::SeqCst) > 0);
}

fn engines_of(body: &str) -> Vec<String> {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_else(|_| panic!("{body}"));
    let mut names: Vec<String> = json["results"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|result| result["engines"].as_array().unwrap())
        .map(|name| name.as_str().unwrap().to_string())
        .collect();
    names.sort();
    names.dedup();
    names
}

#[tokio::test]
async fn search_query_overrides_replace_cookie_preferences() {
    let base_url = start_fake_engine().await;
    let mut settings = settings_for(&base_url);
    let mut second = settings.engines[0].clone();
    second.name = "second".into();
    second.shortcut = Some("sec".into());
    settings.engines.push(second);
    let app = app(settings);
    let cookie = "disabled_engines=second; theme=black";

    for (query, expected) in [
        ("", vec!["mwmbl"]),
        ("&enabled_engines=second", vec!["mwmbl", "second"]),
        (
            "&enabled_engines=second&disabled_engines=mwmbl",
            vec!["second"],
        ),
    ] {
        let uri = format!("/search?q=rust&format=json{query}");
        let (status, body) = get_with_cookie(&app, &uri, cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(engines_of(&body), expected, "{query}");
    }

    let (status, body) =
        get_with_cookie(&app, "/search?q=rust&theme=dark&autocomplete=mwmbl", cookie).await;
    assert_eq!(status, StatusCode::OK);
    let html = scraper::Html::parse_document(&body);
    let dark = scraper::Selector::parse("html[data-theme=dark]").unwrap();
    assert_eq!(html.select(&dark).count(), 1);
    // The pinning script must follow the one that reads the theme cookie.
    let pinned = body.find("dataset.theme = \"dark\"").expect("pinned theme");
    assert!(body.find("dataset.theme = preference").unwrap() < pinned);
    assert!(body.contains("var remoteEnabled = true"));
    assert!(body.contains("'&backend=none' : '&backend=mwmbl'"));

    let (_, body) = get_with_cookie(
        &app,
        "/search?q=rust&autocomplete=none",
        "autocomplete=duckduckgo",
    )
    .await;
    assert!(body.contains("var remoteEnabled = false"));

    for query in ["theme=neon", "autocomplete=google", "image_proxy=maybe"] {
        let uri = format!("/search?q=rust&format=json&{query}");
        let (status, body) = get_with_cookie(&app, &uri, "").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert!(
            body.contains("\"error_kind\":\"validation\""),
            "{query}: {body}"
        );
    }
}

#[tokio::test]
async fn enabled_engines_cannot_widen_a_local_only_instance() {
    let (trap, connections) = connection_trap().await;
    let index = rust_index();
    let mut settings = settings_for("http://127.0.0.1:1");
    settings.search.local_index_path = index.path().display().to_string();
    settings.search.mode = Some(rustxng::settings::SearchMode::LocalOnly);
    settings.outgoing.proxies.insert("all".into(), trap);

    let uri = "/search?q=rust&format=json&enabled_engines=mwmbl&mode=hybrid";
    let (status, body) = get_with_cookie(&app(settings), uri, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(engines_of(&body), ["local_index"]);
    assert_eq!(connections.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn wrong_methods_answer_json_callers_with_the_error_envelope() {
    let app = app(settings_for("http://127.0.0.1:1"));
    let send = |method: &str, uri: &str, accept: &str| {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::ACCEPT, accept)
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request)
    };
    for (uri, accept) in [
        ("/map", "application/json"),
        ("/search?format=json", "*/*"),
        ("/healthz", "application/json"),
    ] {
        let response = send("PUT", uri, accept).await.unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED, "{uri}");
        let allow = response.headers()[header::ALLOW].to_str().unwrap();
        assert!(allow.contains("GET"), "{uri}: {allow}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        let body: serde_json::Value = serde_json::from_str(&body_text(response).await).unwrap();
        assert_eq!(body["error_kind"], "validation", "{uri}");
        assert!(body["error"].is_string(), "{uri}");
    }
    let response = send("PUT", "/healthz", "text/html").await.unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(body_text(response).await.is_empty());
}

#[tokio::test]
async fn mcp_http_methods_match_the_documented_statuses() {
    let mut settings = settings_for("http://127.0.0.1:1");
    settings.mcp.http = true;
    let app = app(settings);
    let send = |method: &str, session: Option<&str>, body: &str| {
        let mut request = Request::builder()
            .method(method)
            .uri("/mcp")
            .header(header::HOST, "127.0.0.1:29483")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream");
        if let Some(session) = session {
            request = request.header("mcp-session-id", session);
        }
        app.clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
    };
    let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
    let listing = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
    let ready = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;

    let response = send("POST", None, initialize).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let session = response.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_string();
    let response = send("POST", Some(&session), ready).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let response = send("GET", Some(&session), "").await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    drop(response);
    let response = send("DELETE", Some(&session), "").await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    for (method, session, body, status) in [
        ("GET", None, "", StatusCode::BAD_REQUEST),
        ("DELETE", None, "", StatusCode::BAD_REQUEST),
        ("GET", Some(session.as_str()), "", StatusCode::NOT_FOUND),
        (
            "POST",
            Some(session.as_str()),
            listing,
            StatusCode::NOT_FOUND,
        ),
        ("POST", None, listing, StatusCode::BAD_REQUEST),
    ] {
        let response = send(method, session, body).await.unwrap();
        assert_eq!(response.status(), status, "{method} {session:?}");
    }
    // Session cleanup runs asynchronously; a duplicate DELETE may return 202 or 404.
    let repeat_delete = send("DELETE", Some(session.as_str()), "").await.unwrap();
    assert!(
        matches!(
            repeat_delete.status(),
            StatusCode::ACCEPTED | StatusCode::NOT_FOUND
        ),
        "duplicate DELETE returned {}",
        repeat_delete.status()
    );
    let response = send("PUT", None, "").await.unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()[header::ALLOW], "GET, POST, DELETE");
}

#[tokio::test]
async fn mcp_http_enforces_accept_content_type_and_case_insensitive_bearer() {
    let mut settings = settings_for("http://127.0.0.1:1");
    settings.mcp.http = true;
    settings.mcp.auth_token = "s3cret".into();
    let app = app(settings);
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;

    let send = |auth: Option<&str>, content_type: &str, accept: &str| {
        let mut request = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header(header::HOST, "127.0.0.1:29483")
            .header(header::CONTENT_TYPE, content_type)
            .header(header::ACCEPT, accept);
        if let Some(auth) = auth {
            request = request.header(header::AUTHORIZATION, auth);
        }
        app.clone().oneshot(request.body(Body::from(init)).unwrap())
    };

    // RFC 7235 auth scheme is case-insensitive while token remains exact.
    for valid_auth in ["Bearer s3cret", "bearer s3cret", "BEARER s3cret"] {
        let response = send(
            Some(valid_auth),
            "application/json",
            "application/json, text/event-stream",
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{valid_auth}");
    }
    for invalid_auth in [None, Some("Basic s3cret"), Some("bearer wrong")] {
        let response = send(
            invalid_auth,
            "application/json",
            "application/json, text/event-stream",
        )
        .await
        .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{invalid_auth:?}"
        );
    }

    // Frozen MCP Streamable HTTP media-type negotiation codes.
    let not_acceptable = send(Some("bearer s3cret"), "application/json", "text/plain")
        .await
        .unwrap();
    assert_eq!(not_acceptable.status(), StatusCode::NOT_ACCEPTABLE);

    let unsupported = send(
        Some("Bearer s3cret"),
        "text/plain",
        "application/json, text/event-stream",
    )
    .await
    .unwrap();
    assert_eq!(unsupported.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn search_profiles_are_private_and_can_be_cleared() {
    let payload = r#"[
        {"url":"https://example.com/rust","title":[{"value":"Rust examples"}],"extract":[{"value":"Rust guide"}]},
        {"url":"https://github.com/rust-book","title":[{"value":"Rust projects"}],"extract":[{"value":"Rust guide"}]}
    ]"#.to_owned();
    let base = start_fake_engine_with_response(payload).await;
    let mut settings = settings_for(&base);
    settings.search.text_match_weight = 5.0;
    settings.search.authority_weight = 0.0;
    settings.search.relevance_weight = 0.0;
    let app = app(settings);
    let post = |form: &'static str, cookie: &str| {
        app.clone().oneshot(
            Request::post("/preferences")
                .header(header::COOKIE, cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form))
                .unwrap(),
        )
    };
    let saved = post(
        "rank_tech=up&rank_news=down&learn_topics=on&prefer_license=MIT",
        "",
    )
    .await
    .unwrap();
    assert_eq!(saved.status(), StatusCode::SEE_OTHER);
    let profile_cookie_header = saved
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("rank_profile="))
        .unwrap();
    assert!(profile_cookie_header.contains("HttpOnly"));
    let cookie = profile_cookie_header.split(';').next().unwrap();
    let (_, prefs) = get_with_cookie(&app, "/preferences", cookie).await;
    assert!(prefs.contains(r#"name="learn_topics" checked"#));
    assert!(prefs.contains(r#"value="MIT" selected"#));
    assert!(prefs.contains(r#"value="down" selected"#));
    let uri = "/search?q=rust";
    let (status, neutral, headers) = get_uri(&app, uri).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!headers.contains_key(header::SET_COOKIE));
    let response = app
        .clone()
        .oneshot(
            Request::get(uri)
                .header(header::COOKIE, cookie)
                .header("sec-fetch-site", "same-origin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let learned = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(learned.starts_with("rank_history=") && learned.contains("HttpOnly"));
    assert!(!learned.contains("rust") && !learned.contains("github"));
    let personalized = body_text(response).await;
    assert!(personalized.contains("Search profile active"));
    let first = |html: &str| {
        html.find("example.com/rust").unwrap() < html.find("github.com/rust-book").unwrap()
    };
    assert!(first(&neutral));
    assert!(!first(&personalized));
    assert!(first(&get_uri(&app, uri).await.1));

    let auto = post("learn_topics=on", "").await.unwrap();
    let auto = auto
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("rank_profile="))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let mut browser = auto.to_owned();
    for visit in 0..6 {
        let response = app
            .clone()
            .oneshot(
                Request::get(uri)
                    .header(header::COOKIE, &browser)
                    .header("sec-fetch-site", "same-origin")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let learned = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        browser = format!("{auto}; {learned}");
        let html = body_text(response).await;
        if visit == 0 {
            assert!(first(&html));
        }
        if visit == 5 {
            assert!(!first(&html));
        }
    }
    assert!(first(&get_with_cookie(&app, uri, auto).await.1));

    for (uri, method, site, extra_hdr) in [
        (
            "/search?q=rust&format=json",
            "GET",
            Some("same-origin"),
            None,
        ),
        (
            "/search?q=rust&engines=mwmbl",
            "GET",
            Some("same-origin"),
            None,
        ),
        ("/search?q=rust&pageno=2", "GET", Some("same-origin"), None),
        ("/search?q=rust", "HEAD", Some("same-origin"), None),
        ("/search?q=rust", "GET", Some("cross-site"), None),
        ("/search?q=rust", "GET", Some("same-site"), None),
        ("/search?q=rust", "GET", Some("none"), None),
        ("/search?q=rust", "GET", None, None),
        (
            "/search?q=rust",
            "GET",
            Some("same-origin"),
            Some(("x-moz", "prefetch")),
        ),
        (
            "/search?q=rust",
            "GET",
            Some("same-origin"),
            Some(("sec-purpose", "prefetch")),
        ),
    ] {
        let mut builder = Request::builder()
            .uri(uri)
            .method(method)
            .header(header::COOKIE, cookie);
        if let Some(site) = site {
            builder = builder.header("sec-fetch-site", site);
        }
        if let Some((name, value)) = extra_hdr {
            builder = builder.header(name, value);
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        if uri.ends_with("json") || uri.ends_with("mwmbl") {
            assert!(first(&body_text(response).await));
        }
    }
    for form in [
        "action=reset",
        "learn_topics=on&clear_history=on",
        "action=save",
    ] {
        let cleared = post(form, cookie).await.unwrap();
        assert!(
            cleared
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|h| {
                    let value = h.to_str().unwrap();
                    value.starts_with("rank_history=") && value.contains("Max-Age=0")
                })
        );
    }
    for form in ["rank_tech=invalid", "prefer_license=unknown"] {
        assert_eq!(
            post(form, cookie).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }

    // HTTPS base_url marks rank cookies Secure and accepts matching https Origin.
    let mut https_settings = settings_for(&base);
    https_settings.server.base_url = Some("https://search.example.test".to_owned());
    let https_app = self::app(https_settings);
    let saved_https = https_app
        .clone()
        .oneshot(
            Request::post("/preferences")
                .header(header::ORIGIN, "https://search.example.test")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("rank_tech=up&learn_topics=on"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(saved_https.status(), StatusCode::SEE_OTHER);
    let https_profile = saved_https
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("rank_profile="))
        .unwrap();
    assert!(https_profile.contains("HttpOnly") && https_profile.contains("Secure"));
    let https_search = https_app
        .oneshot(
            Request::get(uri)
                .header(header::COOKIE, https_profile.split(';').next().unwrap())
                .header("sec-fetch-site", "same-origin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let https_history = https_search.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(
        https_history.starts_with("rank_history=")
            && https_history.contains("HttpOnly")
            && https_history.contains("Secure")
    );

    // Trusted reverse proxy terminating TLS without explicit server.base_url sets Secure.
    let mut proxy_settings = settings_for(&base);
    proxy_settings.server.base_url = None;
    proxy_settings.server.limiter =
        rustxng::settings::LimiterSettings::Config(Box::new(rustxng::settings::LimiterConfig {
            enabled: false,
            trusted_proxies: vec!["127.0.0.1/32".to_owned()],
            ..Default::default()
        }));
    let proxy_app = self::app(proxy_settings);
    let mut proxy_post = Request::post("/preferences")
        .header(header::HOST, "search.proxy.test")
        .header(header::ORIGIN, "https://search.proxy.test")
        .header("x-forwarded-proto", "https")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("rank_tech=up&learn_topics=on"))
        .unwrap();
    proxy_post
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            44321,
        ))));
    let proxy_saved = proxy_app.clone().oneshot(proxy_post).await.unwrap();
    assert_eq!(proxy_saved.status(), StatusCode::SEE_OTHER);
    let proxy_profile = proxy_saved
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("rank_profile="))
        .unwrap();
    assert!(proxy_profile.contains("HttpOnly") && proxy_profile.contains("Secure"));
    let mut proxy_get = Request::get(uri)
        .header(header::HOST, "search.proxy.test")
        .header("x-forwarded-proto", "http, https")
        .header("sec-fetch-site", "same-origin")
        .header(header::COOKIE, proxy_profile.split(';').next().unwrap())
        .body(Body::empty())
        .unwrap();
    proxy_get
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            44321,
        ))));
    let proxy_search = proxy_app.clone().oneshot(proxy_get).await.unwrap();
    let proxy_history = proxy_search.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(
        proxy_history.starts_with("rank_history=")
            && proxy_history.contains("HttpOnly")
            && proxy_history.contains("Secure")
    );

    // Trusted proxy using RFC 7239 Forwarded header (rightmost hop wins).
    let mut fwd_get = Request::get(uri)
        .header(header::HOST, "search.proxy.test")
        .header(
            "forwarded",
            "for=1.2.3.4;proto=http, for=10.0.0.1;proto=https",
        )
        .header("sec-fetch-site", "same-origin")
        .header(header::COOKIE, proxy_profile.split(';').next().unwrap())
        .body(Body::empty())
        .unwrap();
    fwd_get
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            44322,
        ))));
    let fwd_search = proxy_app.clone().oneshot(fwd_get).await.unwrap();
    let fwd_history = fwd_search.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(fwd_history.contains("Secure"));

    // Untrusted peer sending X-Forwarded-Proto: https must NOT mark cookies Secure.
    let mut untrusted_get = Request::get(uri)
        .header(header::HOST, "search.proxy.test")
        .header("x-forwarded-proto", "https")
        .header("sec-fetch-site", "same-origin")
        .header(header::COOKIE, proxy_profile.split(';').next().unwrap())
        .body(Body::empty())
        .unwrap();
    untrusted_get
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [203, 0, 113, 9],
            44323,
        ))));
    let untrusted_search = proxy_app.oneshot(untrusted_get).await.unwrap();
    let untrusted_history = untrusted_search.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap();
    assert!(
        untrusted_history.starts_with("rank_history=") && !untrusted_history.contains("Secure")
    );
}
