//! Failure injection: hostile documents, dead dependencies, slow clients,
//! broken indexes and process signals.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use rustxng::aggregator::Searcher;
use rustxng::engine::EngineResponse;
use rustxng::fetch::PageReader;
use rustxng::localindex::{LocalIndex, Page};
use rustxng::settings::{EngineConfig, Settings};
use rustxng::web::{AppState, router};

const ENGINE_ANSWER: &str = r#"[{"url":"https://example.com/rust",
"title":[{"value":"Rust"}],"extract":[{"value":"A language."}]}]"#;

/// A fake Mwmbl engine and the number of searches it received.
async fn fake_engine() -> (String, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let app = Router::new().route(
        "/api/v1/search/",
        axum::routing::get(move || {
            seen.fetch_add(1, Ordering::SeqCst);
            async { ([(header::CONTENT_TYPE, "application/json")], ENGINE_ANSWER) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}/api/v1"), requests)
}

/// An address that accepts connections and never answers.
async fn blackhole() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    address
}

fn settings_for(engine_url: &str) -> Settings {
    let mut settings = Settings::defaults();
    settings.search.local_index_path = String::new();
    settings.search.wikipedia_index_path = String::new();
    settings.search.autocomplete = "none".into();
    settings.search.official_sites = false;
    settings.search.site_scoped_retry = false;
    settings.server.secret_key = "chaos".into();
    let mut engine = EngineConfig::new("mwmbl", "mwmbl", "mwm", &["general"]);
    engine.base_url = Some(engine_url.into());
    settings.engines = vec![engine];
    settings
}

fn app(settings: Settings) -> (Router, AppState) {
    let state = AppState::new(Searcher::new(settings).unwrap());
    (router(state.clone()), state)
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

#[test]
fn deeply_nested_documents_are_rejected_quickly() {
    let started = Instant::now();
    let xml = "<a>".repeat(200_000);
    assert!(rustxng::engine::xml::parse(&xml).is_err());
    // Sitemaps are read as a stream; reaching the assertion proves no overflow.
    let _ = rustxng::crawl::sitemap_locations(xml.as_bytes(), 10);

    let html = "<div>".repeat(300_000);
    assert!(html.len() >= 1_500_000);
    let response = EngineResponse::new(200, "https://example.com/", html.into_bytes());
    assert!(response.html().is_err());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn local_only_searches_never_redirect_an_external_bang() {
    let (engine_url, requests) = fake_engine().await;
    let (hybrid, _) = app(settings_for(&engine_url));
    let (status, _) = send(&hybrid, get("/search?q=!!w+demo")).await;
    assert_eq!(status, StatusCode::FOUND);

    let mut clean = Settings::load_profile(None, rustxng::settings::Profile::Clean).unwrap();
    clean.search.local_index_path.clear();
    clean.search.wikipedia_index_path.clear();
    let (clean, _) = app(clean);
    for (router, path) in [
        (&hybrid, "/search?q=!!w+demo&mode=local_only"),
        (&clean, "/search?q=!!w+demo"),
        (&clean, "/search?q=!!w+demo&mode=hybrid"),
    ] {
        let response = router.clone().oneshot(get(path)).await.unwrap();
        assert!(!response.status().is_redirection(), "{path}");
        assert!(!response.headers().contains_key(header::LOCATION), "{path}");
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_hung_cache_fails_open_without_blaming_the_engine() {
    let (engine_url, requests) = fake_engine().await;
    let mut settings = settings_for(&engine_url);
    settings.cache.backend = "valkey".into();
    settings.cache.url = format!("redis://{}", blackhole().await);
    // Shorter than the time the cache loses before its breaker opens.
    settings.engines[0].timeout = Some(0.3);
    let (app, state) = app(settings);

    let started = Instant::now();
    let (status, body) = send(&app, get("/search?q=rust&format=json")).await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["results"][0]["url"], "https://example.com/rust");

    // Identical concurrent searches queue behind one another on the cache.
    let burst = (0..6).map(|_| send(&app, get("/search?q=burst&format=json")));
    for (status, body) in futures::future::join_all(burst).await {
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert!(requests.load(Ordering::SeqCst) >= 2);
    for engine in state.searcher.engine_snapshots() {
        assert!(!engine.suspended, "{engine:?}");
        assert_eq!(engine.stats.errors, 0, "{engine:?}");
        assert_eq!(engine.stats.timeouts, 0, "{engine:?}");
    }
    assert!(state.searcher.cache.stats().error > 0);
}

#[tokio::test]
async fn a_corrupt_local_index_reads_as_degraded() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("meta.json"), "not an index").unwrap();
    let mut settings = settings_for("http://127.0.0.1:1");
    settings.search.local_index_path = directory.path().display().to_string();

    let (with_engine, _) = app(settings.clone());
    let (status, body) = send(&with_engine, get("/readyz")).await;
    assert_eq!(status, StatusCode::OK, "an engine still answers");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        body["degraded"],
        json!(["the local index could not be opened"])
    );

    settings.engines.clear();
    let (without_engine, _) = app(settings);
    let (status, body) = send(&without_engine, get("/readyz")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
}

#[tokio::test]
async fn map_can_leave_out_seed_page_links() {
    let site = Router::new().route(
        "/",
        axum::routing::get(|| async {
            (
                [(header::CONTENT_TYPE, "text/html")],
                "<a href='/linked'>linked</a>",
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });

    let settings = settings_for("http://127.0.0.1:1");
    let mut searcher = Searcher::new(settings).unwrap();
    let overrides = [("seed.example".to_string(), address)];
    searcher.page_reader = PageReader::new(&searcher.settings.outgoing, &overrides).unwrap();
    let app = router(AppState::new(searcher));

    for (flag, listed) in [("", true), ("&include_seed_links=0", false)] {
        let uri = format!("/map?url=http://seed.example/{flag}");
        let (status, body) = send(&app, get(&uri)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body.contains("http://seed.example/linked"),
            listed,
            "{flag}: {body}"
        );
    }
}

#[tokio::test]
async fn local_only_navigation_stays_local_and_encoded() {
    let (engine_url, requests) = fake_engine().await;
    // A local_only search is refused unless some index is open.
    let directory = tempfile::tempdir().unwrap();
    let index = LocalIndex::open_for_write(directory.path()).unwrap();
    index
        .add(&Page {
            url: "https://docs.example/cpp",
            title: "C++ and C#",
            body: "Notes on C++ and C#.",
            lang: "en",
            snippet: "",
        })
        .unwrap();
    index.commit().unwrap();
    drop(index);
    let mut settings = settings_for(&engine_url);
    settings.search.local_index_path = directory.path().display().to_string();
    settings.search.autocomplete = "duckduckgo".into();
    let (app, _) = app(settings);
    let (status, body) = send(&app, get("/search?q=C%2B%2B+%26+C%23&mode=local_only")).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let html = scraper::Html::parse_document(&body);
    let tabs = scraper::Selector::parse(".tabs a").unwrap();
    let links: Vec<_> = html
        .select(&tabs)
        .filter_map(|link| link.value().attr("href"))
        .collect();
    assert!(!links.is_empty(), "{body}");
    for link in links {
        assert!(link.contains("q=C%2B%2B%20%26%20C%23&"), "{link}");
        assert!(link.ends_with("&mode=local_only"), "{link}");
    }
    let hidden =
        scraper::Selector::parse("#search-form input[type=hidden][name=mode][value=local_only]")
            .unwrap();
    assert_eq!(html.select(&hidden).count(), 1);
    assert!(body.contains("var remoteEnabled = false"));
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn emptied_preference_groups_persist() {
    let (app, state) = app(settings_for("http://127.0.0.1:1"));
    let (_, page) = send(&app, get("/preferences")).await;
    for marker in ["engines_shown", "plugins_shown", "image_proxy_off"] {
        assert!(page.contains(&format!("name=\"{marker}\"")), "{marker}");
    }
    // What a browser posts with every box unchecked.
    let request = Request::post("/preferences")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(
            "engines_shown=1&plugins_shown=1&image_proxy_off=1",
        ))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let cookies: Vec<_> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap().split(';').next().unwrap())
        .collect();
    assert!(cookies.contains(&"disabled_engines=mwmbl"), "{cookies:?}");
    assert!(cookies.contains(&"enabled_plugins="), "{cookies:?}");
    assert!(cookies.contains(&"image_proxy=false"), "{cookies:?}");
    let plugins = state.searcher.plugins.infos().len();
    let disabled = cookies
        .iter()
        .find_map(|cookie| cookie.strip_prefix("disabled_plugins="))
        .unwrap();
    assert_eq!(disabled.split("%7C").count(), plugins, "{disabled}");
}

#[tokio::test]
async fn machine_routes_share_one_error_envelope() {
    let mut settings = settings_for("http://127.0.0.1:1");
    settings.server.limiter = rustxng::settings::LimiterSettings::Enabled(true);
    settings.server.limiter_max = 6;
    let (app, _) = app(settings);
    let form = |accept: &str, body: &'static str| {
        Request::post("/search")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ACCEPT, accept)
            .body(Body::from(body))
            .unwrap()
    };
    let autocompleter = Request::get("/autocompleter?q=a&locale=%21")
        .body(Body::empty())
        .unwrap();
    for request in [
        form("text/html", "q=&format=json"),
        form("application/json", "q="),
        form("text/html", "q=a&format=json&pageno=x"),
        form("application/json", "q=a&pageno=x"),
        autocompleter,
        get("/search?q=a&format=json&pageno=x"),
    ] {
        let (status, body) = send(&app, request).await;
        assert!(status.is_client_error(), "{status}: {body}");
        let body: Value = serde_json::from_str(&body).unwrap_or_else(|_| panic!("{body}"));
        assert!(body["error"].is_string(), "{body}");
        assert_eq!(body["error_kind"], "validation", "{body}");
    }
    let mut limited = None;
    for _ in 0..10 {
        let (status, body) = send(&app, form("application/json", "q=")).await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            limited = Some(serde_json::from_str::<Value>(&body).unwrap());
            break;
        }
    }
    assert_eq!(limited.expect("limiter")["error_kind"], "validation");
}

#[cfg(unix)]
mod process {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::mpsc;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpStream;

    use super::*;

    const BIN: &str = env!("CARGO_BIN_EXE_rustxng");

    fn command() -> Command {
        let mut command = Command::new(BIN);
        for (name, _) in std::env::vars() {
            if name.starts_with("SEARXNG_") || name.starts_with("RUSTXNG_") {
                command.env_remove(name);
            }
        }
        // Keeps a regression from reaching the release server.
        command
            .env("RUST_LOG", "info")
            .env("HTTPS_PROXY", "http://127.0.0.1:1");
        command
    }

    struct Server {
        child: Child,
        address: String,
        log: mpsc::Receiver<String>,
        _directory: tempfile::TempDir,
    }

    impl Server {
        fn start(extra: &str, engine_url: &str) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let config = directory.path().join("settings.toml");
            std::fs::write(
                &config,
                format!(
                    "use_default_settings = false\n\
                     {extra}\n\
                     [[engines]]\nname = \"mwmbl\"\nengine = \"mwmbl\"\n\
                     shortcut = \"mwm\"\ncategories = [\"general\"]\n\
                     base_url = \"{engine_url}\"\ntimeout = 30.0\n"
                ),
            )
            .unwrap();
            let mut child = command()
                .args(["--port", "0", "--config"])
                .arg(&config)
                .current_dir(directory.path())
                .stderr(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let stderr = BufReader::new(child.stderr.take().unwrap());
            let (sender, log) = mpsc::channel();
            std::thread::spawn(move || {
                for line in stderr.lines().map_while(Result::ok) {
                    let _ = sender.send(line);
                }
            });
            let mut server = Self {
                child,
                address: String::new(),
                log,
                _directory: directory,
            };
            let line = server.wait_for_log("listening on http://");
            server.address = line.rsplit("http://").next().unwrap().trim().to_string();
            assert!(!server.address.ends_with(":0"), "{line}");
            server
        }

        fn wait_for_log(&self, wanted: &str) -> String {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let line = self
                    .log
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or_else(|_| panic!("no log line containing {wanted:?}"));
                if line.contains(wanted) {
                    return line;
                }
            }
        }

        fn signal(&self, name: &str) {
            let status = Command::new("kill")
                .args([name, &self.child.id().to_string()])
                .status()
                .unwrap();
            assert!(status.success());
        }

        async fn wait(&mut self, limit: Duration) -> ExitStatus {
            let started = Instant::now();
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    return status;
                }
                assert!(started.elapsed() < limit, "the server did not exit");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        async fn request(&self, head: &str) -> TcpStream {
            let mut stream = TcpStream::connect(&self.address).await.unwrap();
            stream.write_all(head.as_bytes()).await.unwrap();
            stream
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Reads until `wanted` has arrived, returning everything read.
    async fn read_until(stream: &mut TcpStream, wanted: &str) -> String {
        let mut received = Vec::new();
        let mut chunk = [0; 4096];
        tokio::time::timeout(Duration::from_secs(10), async {
            while !String::from_utf8_lossy(&received).contains(wanted) {
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "closed before {wanted:?}");
                received.extend_from_slice(&chunk[..read]);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {wanted:?}"));
        String::from_utf8_lossy(&received).into_owned()
    }

    async fn read_to_close(stream: &mut TcpStream, limit: Duration) -> String {
        let mut received = Vec::new();
        // A reset is as good as a clean close here.
        let _ = tokio::time::timeout(limit, stream.read_to_end(&mut received))
            .await
            .expect("the server kept the connection open");
        String::from_utf8_lossy(&received).into_owned()
    }

    #[tokio::test]
    async fn half_sent_headers_are_dropped() {
        let server = Server::start("", "http://127.0.0.1:1");
        let mut silent = server.request("").await;
        let mut partial = server
            .request("GET /healthz HTTP/1.1\r\nHost: x\r\nX-Slow: ")
            .await;
        let started = Instant::now();
        let limit = Duration::from_secs(25);
        tokio::join!(
            read_to_close(&mut silent, limit),
            read_to_close(&mut partial, limit)
        );
        assert!(
            started.elapsed() > Duration::from_secs(10),
            "closed too early"
        );
    }

    #[tokio::test]
    async fn sigterm_finishes_research_streams_promptly() {
        let engine = format!("http://{}/api/v1", blackhole().await);
        let mut server = Server::start("[server]\nshutdown_grace = 20\n", &engine);
        let mut stream = server
            .request("GET /research?q=rust&stream=1 HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await;
        let mut received = read_until(&mut stream, "event: query").await;

        let started = Instant::now();
        server.signal("-TERM");
        received.push_str(&read_to_close(&mut stream, Duration::from_secs(5)).await);
        assert!(received.contains("event: done"), "{received}");
        assert!(received.contains(r#""status":"cancelled""#), "{received}");
        assert!(server.wait(Duration::from_secs(5)).await.success());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn sigterm_closes_mcp_streams_promptly() {
        let mut server = Server::start(
            "[server]\nshutdown_grace = 20\n[mcp]\nhttp = true\n",
            "http://127.0.0.1:1",
        );
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "chaos", "version": "1"}}})
        .to_string();
        let mut initialize = server
            .request(&format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                 Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ))
            .await;
        let answer = read_until(&mut initialize, "serverInfo").await;
        let session = answer
            .lines()
            .find_map(|line| line.strip_prefix("mcp-session-id: "))
            .expect("session id")
            .trim();
        let mut stream = server
            .request(&format!(
                "GET /mcp HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\n\
                 Mcp-Session-Id: {session}\r\n\r\n"
            ))
            .await;
        read_until(&mut stream, "200 OK").await;

        server.signal("-TERM");
        read_to_close(&mut stream, Duration::from_secs(5)).await;
        assert!(server.wait(Duration::from_secs(5)).await.success());
    }

    #[tokio::test]
    async fn sighup_reloads_indexes_and_keeps_serving() {
        let server = Server::start("", "http://127.0.0.1:1");
        server.signal("-HUP");
        server.wait_for_log("local indexes reloaded");
        let mut stream = server
            .request("GET /healthz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await;
        let answer = read_to_close(&mut stream, Duration::from_secs(5)).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }

    #[test]
    fn bad_flag_combinations_and_timeouts_exit_2() {
        for arguments in [
            &["--check-config", "--update"][..],
            &["--check-config", "--check-update"],
            &["mcp", "--update"],
            &["mcp", "--check-update"],
            &["--check-engines", "--timeout", "1e40"],
            &["--check-engines", "--timeout", "1e19"],
            &["--check-engines", "--timeout=inf"],
            &["--check-engines", "--timeout=nan"],
        ] {
            let output = command().args(arguments).output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(2), "{arguments:?}: {stderr}");
            assert!(output.stdout.is_empty(), "{arguments:?}");
            assert!(!stderr.contains("panicked"), "{arguments:?}: {stderr}");
        }
    }

    #[test]
    fn unusable_timeouts_in_settings_are_reported() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("settings.toml");
        for text in [
            "[outgoing]\nrequest_timeout = inf\n",
            "[outgoing]\nrequest_timeout = nan\n",
            "[outgoing]\nmax_request_timeout = 1e40\n",
            "[search]\nearly_stop_grace = 1e40\n",
            "[server]\nshutdown_grace = 9223372036854775807\n",
            "[[engines]]\nname = \"a\"\nengine = \"mwmbl\"\ntimeout = inf\n",
            "[[engines]]\nname = \"a\"\nengine = \"mwmbl\"\ntimeout = 1e40\n",
        ] {
            std::fs::write(&config, text).unwrap();
            let output = command()
                .args(["--check-config", "--config"])
                .arg(&config)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{text}: {stderr}");
            assert!(stderr.starts_with("error: "), "{text}: {stderr}");
            assert!(!stderr.contains("panicked"), "{text}: {stderr}");
        }
    }

    #[test]
    fn stdio_mcp_ignores_an_unusable_bind_address() {
        let output = command()
            .args(["mcp", "--profile", "clean"])
            .env("SEARXNG_BIND_ADDRESS", "not an address")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("invalid listen address"), "{stderr}");
    }
}
