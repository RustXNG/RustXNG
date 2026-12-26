//! Model Context Protocol over Streamable HTTP (`/mcp`).
//!
//! The stdio server (`rustxng mcp`) serves one client per process. This module
//! mounts the same tools at `/mcp` on the HTTP listener so a remote agent can
//! reach them, with the session handling the protocol requires.
//!
//! Exposure is opt-in: `mcp.http = true` in the settings, because an MCP
//! endpoint hands an agent the same fetch capability as `read_page` and a
//! public instance should decide that deliberately. The endpoint still
//! validates destinations and honours robots.txt, and it is mounted on the
//! same listener as the rest of the API.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rmcp::model::{ClientJsonRpcMessage, ServerJsonRpcMessage};
use rmcp::transport::StreamableHttpService;
use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::session::{
    ServerSseMessage, SessionId, SessionManager,
};
use sha2::{Digest, Sha256};

use super::AppState;
use super::limiter::ClientAddr;
use crate::mcp::McpServer;
use crate::research::stream::shutdown_requested;

/// Path the MCP endpoint is mounted at.
pub const PATH: &str = "/mcp";

/// Build the router that serves MCP over Streamable HTTP.
///
/// `allowed_hosts` is the deployment's own authority list: the transport
/// refuses a `Host` header it was not told about, which is what keeps a
/// locally bound instance safe from DNS rebinding. An empty list keeps the
/// transport default (loopback only). `auth_token`, when set, additionally
/// requires `Authorization: Bearer <token>` on every request — the
/// endpoint hands a remote agent the same fetch capability as `read_page`,
/// so a public deployment must not answer anonymously.
pub fn router(state: AppState) -> Router {
    let settings = &state.searcher.settings;
    let mut config = StreamableHttpServerConfig::default().enforce_origin_validation();
    if !settings.mcp.allowed_hosts.is_empty() {
        config = config.with_allowed_hosts(settings.mcp.allowed_hosts.clone());
    }
    // Cancelling the transport closes its open streams. Without a live sender
    // there is nothing to wait for.
    if state.shutdown.has_changed().is_ok() {
        let token = config.cancellation_token.clone();
        let shutdown = state.shutdown.clone();
        tokio::spawn(async move {
            shutdown_requested(shutdown).await;
            token.cancel();
        });
    }
    let searcher = state.searcher.clone();
    let pages = Arc::new(searcher.page_reader.clone());
    // MCP 2026-07-28 removes sessions, so each HTTP request builds a fresh
    // server. Share one bounded URL ring across stateless requests only;
    // sessionful clients stay isolated. For multi-user deployments, configure
    // `mcp.auth_token` because stateless callers share this ring.
    let stateless_seen = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    let service = StreamableHttpService::new(
        move || {
            Ok(McpServer::with_page_reader(searcher.clone(), pages.clone())
                .with_stateless_seen(stateless_seen.clone()))
        },
        Arc::new(BoundedSessions::default()),
        config,
    );
    Router::new()
        .nest_service(PATH, service)
        .layer(axum::middleware::from_fn_with_state(state, protect))
}

const MAX_SESSIONS: usize = 64;

#[derive(Default)]
struct BoundedSessions {
    local: LocalSessionManager,
    admission: tokio::sync::Mutex<()>,
}

impl SessionManager for BoundedSessions {
    type Error = std::io::Error;
    type Transport = <LocalSessionManager as SessionManager>::Transport;

    async fn create_session(&self) -> Result<(SessionId, Self::Transport), Self::Error> {
        let _admission = self.admission.lock().await;
        if self.local.sessions.read().await.len() >= MAX_SESSIONS {
            return Err(std::io::Error::other("MCP session limit reached"));
        }
        self.local
            .create_session()
            .await
            .map_err(std::io::Error::other)
    }

    async fn initialize_session(
        &self,
        id: &SessionId,
        message: ClientJsonRpcMessage,
    ) -> Result<ServerJsonRpcMessage, Self::Error> {
        self.local
            .initialize_session(id, message)
            .await
            .map_err(std::io::Error::other)
    }

    async fn has_session(&self, id: &SessionId) -> Result<bool, Self::Error> {
        self.local
            .has_session(id)
            .await
            .map_err(std::io::Error::other)
    }

    async fn close_session(&self, id: &SessionId) -> Result<(), Self::Error> {
        self.local
            .close_session(id)
            .await
            .map_err(std::io::Error::other)
    }

    async fn create_stream(
        &self,
        id: &SessionId,
        message: ClientJsonRpcMessage,
    ) -> Result<impl futures::Stream<Item = ServerSseMessage> + Send + Sync + 'static, Self::Error>
    {
        self.local
            .create_stream(id, message)
            .await
            .map_err(std::io::Error::other)
    }

    async fn accept_message(
        &self,
        id: &SessionId,
        message: ClientJsonRpcMessage,
    ) -> Result<(), Self::Error> {
        self.local
            .accept_message(id, message)
            .await
            .map_err(std::io::Error::other)
    }

    async fn create_standalone_stream(
        &self,
        id: &SessionId,
    ) -> Result<impl futures::Stream<Item = ServerSseMessage> + Send + Sync + 'static, Self::Error>
    {
        self.local
            .create_standalone_stream(id)
            .await
            .map_err(std::io::Error::other)
    }

    async fn resume(
        &self,
        id: &SessionId,
        last_event_id: String,
    ) -> Result<impl futures::Stream<Item = ServerSseMessage> + Send + Sync + 'static, Self::Error>
    {
        self.local
            .resume(id, last_event_id)
            .await
            .map_err(std::io::Error::other)
    }
}

/// Constant-time check matching RFC 7235 case-insensitive `Bearer` scheme.
fn token_matches(header: &str, expected: &str) -> bool {
    let Some((scheme, token)) = header.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    // Hash both sides so length or prefix differences do not leak via timing.
    let given = Sha256::digest(token.as_bytes());
    let want = Sha256::digest(expected.as_bytes());
    given
        .iter()
        .zip(want.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

async fn protect(
    State(state): State<AppState>,
    peer: ClientAddr,
    request: Request,
    next: Next,
) -> Response {
    let response = if let Some(response) = super::handlers::limiter_response(
        &state,
        "json",
        state.limiter.check(peer.0, request.headers(), "json"),
    ) {
        response
    } else {
        let token = &state.settings().mcp.auth_token;
        let authorised = token.is_empty()
            || request
                .headers()
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| token_matches(value, token));
        if authorised {
            next.run(request).await
        } else {
            (
                axum::http::StatusCode::UNAUTHORIZED,
                [(axum::http::header::WWW_AUTHENTICATE, "Bearer")],
                axum::Json(serde_json::json!({
                    "error": "Authorization: Bearer <token> is required"
                })),
            )
                .into_response()
        }
    };
    state
        .searcher
        .metrics
        .record_status(response.status().as_u16());
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt as _;

    use crate::aggregator::Searcher;
    use crate::settings::{LimiterSettings, Settings};

    #[test]
    fn the_endpoint_path_is_stable() {
        assert_eq!(PATH, "/mcp");
    }

    #[test]
    fn the_bearer_check_accepts_only_the_exact_token() {
        assert!(token_matches("Bearer s3cret", "s3cret"));
        assert!(token_matches("bearer s3cret", "s3cret"));
        assert!(token_matches("BEARER s3cret", "s3cret"));
        assert!(token_matches("BeArEr s3cret", "s3cret"));
        assert!(!token_matches("Bearer s3cre", "s3cret"));
        assert!(!token_matches("Bearer s3cret ", "s3cret"));
        assert!(!token_matches("Bearer  s3cret", "s3cret"));
        assert!(!token_matches("Basic s3cret", "s3cret"));
        assert!(!token_matches("s3cret", "s3cret"));
        assert!(!token_matches("", "s3cret"));
        assert!(!token_matches(&"x".repeat(4096), "s3cret"));
    }

    fn test_settings() -> Settings {
        let mut settings = Settings::defaults();
        settings.search.wikipedia_index_path.clear();
        settings.search.local_index_path.clear();
        settings.engines.clear();
        settings.server.secret_key = "mcp-test".into();
        settings.mcp.http = true;
        settings
    }

    fn test_app(settings: Settings) -> (Router, AppState) {
        let searcher = Searcher::new(settings).unwrap();
        let state = AppState::new(searcher);
        (crate::web::router(state.clone()), state)
    }

    async fn initialize(app: &Router) -> Response {
        initialize_with_origin(app, None).await
    }

    async fn initialize_with_origin(app: &Router, origin: Option<&str>) -> Response {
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
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri(PATH)
            .header("host", "127.0.0.1:29483")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        app.clone()
            .oneshot(
                request
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn mcp_requires_originless_requests() {
        let (app, _) = test_app(test_settings());
        let response = initialize_with_origin(&app, Some("https://untrusted.example")).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(initialize(&app).await.status().is_success());
    }

    #[tokio::test]
    async fn sessions_are_capped_and_closing_one_reopens_capacity() {
        let sessions = BoundedSessions::default();
        let results =
            futures::future::join_all((0..MAX_SESSIONS + 2).map(|_| sessions.create_session()))
                .await;
        let mut admitted: Vec<_> = results.into_iter().filter_map(Result::ok).collect();
        assert_eq!(admitted.len(), MAX_SESSIONS);
        let (id, _transport) = admitted.pop().unwrap();
        sessions.close_session(&id).await.unwrap();
        assert!(sessions.create_session().await.is_ok());
    }

    #[tokio::test]
    async fn mcp_requests_are_rate_limited_and_counted() {
        let mut settings = test_settings();
        settings.server.limiter = LimiterSettings::Enabled(true);
        settings.server.limiter_max = 1;
        settings.server.limiter_window = 60;
        let (app, state) = test_app(settings);
        let before = state.searcher.metrics.snapshot();

        let first = initialize(&app).await;
        assert!(first.status().is_success(), "{}", first.status());
        let after_first = state.searcher.metrics.snapshot();
        assert_eq!(after_first.response_2xx, before.response_2xx + 1);

        let second = initialize(&app).await;
        assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
        let after_second = state.searcher.metrics.snapshot();
        assert_eq!(after_second.response_4xx, before.response_4xx + 1);
        assert_eq!(state.limiter.stats().blocked, 1);
    }

    #[tokio::test]
    async fn mcp_auth_rejection_is_counted() {
        let mut settings = test_settings();
        settings.mcp.auth_token = "s3cret".into();
        let (app, state) = test_app(settings);
        let before = state.searcher.metrics.snapshot();
        let response = initialize(&app).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some("Bearer")
        );
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/json")
        );
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(json["error"].is_string(), "{json}");
        assert_eq!(
            state.searcher.metrics.snapshot().response_4xx,
            before.response_4xx + 1
        );
    }

    async fn parse_sse_json(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        if let Some(line) = text.lines().find_map(|line| {
            line.strip_prefix("data: ")
                .filter(|data| !data.trim().is_empty())
        }) {
            return serde_json::from_str(line)
                .unwrap_or_else(|err| panic!("invalid SSE JSON ({err}): {text}"));
        }
        serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            panic!("invalid MCP response body ({err}): {text}");
        })
    }

    async fn call_stateless_2026(
        app: &Router,
        method: &str,
        tool_name: Option<&str>,
        mut params: serde_json::Value,
    ) -> serde_json::Value {
        params.as_object_mut().unwrap().insert(
            "_meta".into(),
            serde_json::json!({
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "0" }
            }),
        );
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        });
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri(PATH)
            .header("host", "127.0.0.1:29483")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", method);
        if let Some(name) = tool_name {
            request = request.header("mcp-name", name);
        }
        let response = app
            .clone()
            .oneshot(
                request
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        parse_sse_json(response).await
    }

    async fn call_session_tool(
        app: &Router,
        session_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> serde_json::Value {
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": method,
            "params": params
        });
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(PATH)
                    .header("host", "127.0.0.1:29483")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-06-18")
                    .header("mcp-session-id", session_id)
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        parse_sse_json(response).await
    }

    #[tokio::test]
    async fn stateless_2026_requests_remember_search_urls_without_leaking_to_sessions() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let engine_router = axum::Router::new().route(
            "/api/v1/search/",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    r#"[{"url":"https://example.test/tokio","title":[{"value":"Tokio docs"}],"extract":[{"value":"Async runtime."}]}]"#,
                )
            }),
        );
        let server_task = tokio::spawn(async move {
            axum::serve(listener, engine_router).await.unwrap();
        });

        let mut settings = test_settings();
        settings.profile = crate::settings::Profile::Standard;
        settings.search.official_sites = false;
        settings.search.site_scoped_retry = false;
        let mut engine = crate::settings::EngineConfig::new("mwmbl", "mwmbl", "mwm", &["general"]);
        engine.base_url = Some(format!("http://{address}/api/v1"));
        engine.disabled = Some(false);
        settings.engines = vec![engine];
        let (app, _) = test_app(settings);

        let search_reply = call_stateless_2026(
            &app,
            "tools/call",
            Some("search"),
            serde_json::json!({
                "name": "search",
                "arguments": { "query": "tokio", "limit": 1 }
            }),
        )
        .await;
        let url = search_reply["result"]["structuredContent"]["results"][0]["url"]
            .as_str()
            .unwrap_or_else(|| panic!("missing search url in {search_reply}"))
            .to_string();
        assert_eq!(url, "https://example.test/tokio");

        // A second stateless 2026-07-28 call accepts the URL returned above
        // (it passes the URL check and fails only on the unroutable fetch).
        let read_reply = call_stateless_2026(
            &app,
            "tools/call",
            Some("read_page"),
            serde_json::json!({
                "name": "read_page",
                "arguments": { "url": url }
            }),
        )
        .await;
        let read_text = read_reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            !read_text.contains("only reads URLs"),
            "stateless 2026-07-28 call should remember search URL: {read_text}"
        );

        let scrape_reply = call_stateless_2026(
            &app,
            "tools/call",
            Some("scrape_page"),
            serde_json::json!({
                "name": "scrape_page",
                "arguments": { "url": url }
            }),
        )
        .await;
        let scrape_text = scrape_reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            !scrape_text.contains("only reads URLs"),
            "stateless 2026-07-28 scrape_page should remember search URL: {scrape_text}"
        );

        // An unreturned URL is still refused on 2026-07-28.
        let unreturned = call_stateless_2026(
            &app,
            "tools/call",
            Some("read_page"),
            serde_json::json!({
                "name": "read_page",
                "arguments": { "url": "https://example.test/never-returned" }
            }),
        )
        .await;
        let unreturned_text = unreturned["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            unreturned_text.contains("only reads URLs"),
            "{unreturned_text}"
        );

        // Legacy sessionful clients stay isolated from stateless URL memory.
        let init = initialize(&app).await;
        let session_id = init
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let legacy_read = call_session_tool(
            &app,
            &session_id,
            "tools/call",
            serde_json::json!({
                "name": "read_page",
                "arguments": { "url": url }
            }),
        )
        .await;
        let legacy_text = legacy_read["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            legacy_text.contains("only reads URLs"),
            "sessionful client must not inherit stateless URL memory: {legacy_text}"
        );

        server_task.abort();
    }
}
