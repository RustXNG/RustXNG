//! RustCrawl backend (`POST /fetch`) for zero-DOM Markdown extraction.
//!
//! Calls a self-hosted RustCrawl HTTP server to fetch a public URL and return
//! Markdown. Follows the same timeout, body-size cap, and retry policy as the
//! DeepSeek backend while keeping token auth optional for loopback instances.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;

use crate::fetch::{FetchedPage, PageSource};
use crate::network::{CappedReadError, read_capped_body};
use crate::settings::{Outgoing, RustCrawlFetchSettings};

/// Decoded response body bytes accepted from one RustCrawl `/fetch` call.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Longest URL sent to RustCrawl, in characters.
const MAX_URL_CHARS: usize = 8_192;
/// Attempts for transient upstream statuses (408, 429, and 5xx).
const ATTEMPTS: usize = 2;

/// HTTP client implementing [`PageSource`] against a RustCrawl server.
pub struct RustCrawlSource {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    only_main: bool,
    timeout: Duration,
}

impl RustCrawlSource {
    /// Builds a backend from `[fetch.rustcrawl]`, falling back to `RUSTCRAWL_TOKEN`.
    pub fn from_settings(
        settings: &RustCrawlFetchSettings,
        timeout: f64,
        outgoing: &Outgoing,
    ) -> Result<Self, String> {
        let base_url = settings.base_url.trim();
        let base_url = if base_url.is_empty() {
            "http://127.0.0.1:8080".to_string()
        } else {
            base_url.trim_end_matches('/').to_string()
        };
        let parsed = reqwest::Url::parse(&base_url)
            .map_err(|error| format!("fetch.rustcrawl.base_url is not a valid URL: {error}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("fetch.rustcrawl.base_url must use http or https".into());
        }
        let configured = settings.api_key.trim();
        let api_key = if configured.is_empty() {
            std::env::var("RUSTCRAWL_TOKEN").unwrap_or_default()
        } else {
            configured.to_string()
        };
        let timeout = Self::validated_timeout(timeout)?;
        let client = crate::network::api_client(outgoing).map_err(|error| error.to_string())?;
        Ok(Self {
            client,
            base_url,
            api_key: api_key.trim().to_string(),
            only_main: settings.only_main,
            timeout,
        })
    }

    fn validated_timeout(timeout: f64) -> Result<Duration, String> {
        if !timeout.is_finite() || timeout <= 0.0 {
            return Err("fetch.timeout must be a finite positive duration".into());
        }
        Duration::try_from_secs_f64(timeout.max(1.0))
            .map_err(|_| "fetch.timeout is outside the representable duration range".into())
    }

    fn endpoint(&self) -> String {
        format!("{}/fetch", self.base_url.trim_end_matches('/'))
    }

    fn is_supported_url(url: &reqwest::Url) -> bool {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.as_str().chars().count() <= MAX_URL_CHARS
    }

    async fn fetch_inner(
        &self,
        url: &reqwest::Url,
        max_chars: usize,
    ) -> Result<FetchedPage, String> {
        if !Self::is_supported_url(url) {
            return Err(
                "only public http(s) URLs without credentials can be sent to RustCrawl".into(),
            );
        }
        let mut last_error = String::new();
        for attempt in 0..ATTEMPTS {
            match self.try_fetch(url, max_chars).await {
                Ok(page) => return Ok(page),
                Err((retryable, message)) => {
                    last_error = message;
                    if !retryable || attempt + 1 == ATTEMPTS {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }
        }
        Err(last_error)
    }

    async fn try_fetch(
        &self,
        url: &reqwest::Url,
        max_chars: usize,
    ) -> Result<FetchedPage, (bool, String)> {
        let body = serde_json::json!({
            "url": url.as_str(),
            "mode": "markdown",
            "only_main": self.only_main,
            "max_bytes": MAX_BODY_BYTES,
        });
        let mut request = self.client.post(self.endpoint()).json(&body);
        if !self.api_key.is_empty() {
            request = request.bearer_auth(&self.api_key);
        }
        let mut response = tokio::time::timeout(self.timeout, request.send())
            .await
            .map_err(|_| (true, "RustCrawl fetch request timed out".to_string()))?
            .map_err(|error| (true, format!("RustCrawl fetch request failed: {error}")))?;
        let status = response.status();
        let status_code = status.as_u16();
        let bytes = tokio::time::timeout(
            self.timeout,
            read_capped_body(&mut response, MAX_BODY_BYTES),
        )
        .await
        .map_err(|_| (true, "RustCrawl fetch response timed out".to_string()))?
        .map_err(|error| match error {
            CappedReadError::Transport(error) => {
                (true, format!("RustCrawl fetch response failed: {error}"))
            }
            CappedReadError::TooLarge => (
                false,
                "RustCrawl fetch response exceeds the 4 MiB limit".to_string(),
            ),
        })?;
        if !status.is_success() {
            let retryable = matches!(status_code, 408 | 429 | 500..=599);
            let message = Self::error_message(&bytes);
            return Err((
                retryable,
                format!("RustCrawl fetch HTTP {status_code}: {message}"),
            ));
        }
        let payload: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
            (
                false,
                format!("RustCrawl fetch returned invalid JSON: {error}"),
            )
        })?;
        let doc = payload.get("doc").unwrap_or(&payload);
        let content = doc
            .get("content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if content.trim().is_empty() {
            return Err((
                false,
                "RustCrawl fetch returned no readable text".to_string(),
            ));
        }
        let remote_truncated = doc
            .get("truncated")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let source_truncated = remote_truncated || content.chars().count() > max_chars;
        Ok(FetchedPage {
            text: Arc::from(crate::content::truncate(content, max_chars)),
            source_truncated,
            ..Default::default()
        })
    }

    fn error_message(bytes: &[u8]) -> String {
        if let Ok(payload) = serde_json::from_slice::<serde_json::Value>(bytes) {
            if let Some(message) = payload.get("message").and_then(serde_json::Value::as_str) {
                return Self::sanitize_message(message);
            }
            if let Some(message) = payload
                .pointer("/error/message")
                .and_then(serde_json::Value::as_str)
            {
                return Self::sanitize_message(message);
            }
        }
        let text = String::from_utf8_lossy(bytes);
        let message = Self::sanitize_message(&text);
        if message.is_empty() {
            "no error body".to_string()
        } else {
            message
        }
    }

    fn sanitize_message(text: &str) -> String {
        text.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(200)
            .collect()
    }
}

impl PageSource for RustCrawlSource {
    fn fetch<'a>(
        &'a self,
        url: &'a reqwest::Url,
        max_chars: usize,
    ) -> BoxFuture<'a, Result<FetchedPage, String>> {
        Box::pin(self.fetch_inner(url, max_chars))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::routing::post;

    async fn spawn_mock(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn fetches_markdown_and_forwards_optional_bearer_token() {
        let app = Router::new().route(
            "/fetch",
            post(
                |headers: HeaderMap, axum::Json(body): axum::Json<serde_json::Value>| async move {
                    assert_eq!(
                        headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok()),
                        Some("Bearer tok-123")
                    );
                    assert_eq!(body["url"], "https://example.com/article");
                    assert_eq!(body["mode"], "markdown");
                    assert_eq!(body["only_main"], true);
                    axum::Json(serde_json::json!({
                        "elapsed_ms": 2,
                        "doc": {
                            "content": "# Hello RustCrawl\n\nFast zero-DOM markdown.",
                            "truncated": false
                        }
                    }))
                },
            ),
        );
        let (base_url, handle) = spawn_mock(app).await;
        let source = RustCrawlSource::from_settings(
            &RustCrawlFetchSettings {
                base_url,
                api_key: "tok-123".into(),
                only_main: true,
            },
            5.0,
            &Outgoing::default(),
        )
        .unwrap();
        let target = reqwest::Url::parse("https://example.com/article").unwrap();
        let page = source.fetch(&target, 200).await.unwrap();
        assert!(page.text.contains("# Hello RustCrawl"));
        assert!(!page.source_truncated);
        handle.abort();
    }

    #[tokio::test]
    async fn retries_once_on_503_and_maps_error_message() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_c = calls.clone();
        let app = Router::new().route(
            "/fetch",
            post(move || {
                let c = calls_c.clone();
                async move {
                    let n = c.fetch_add(1, Ordering::Relaxed);
                    if n == 0 {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            axum::Json(serde_json::json!({
                                "code": "upstream_status",
                                "message": "temporary overload"
                            })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            axum::Json(serde_json::json!({
                                "doc": { "content": "Recovered", "truncated": true }
                            })),
                        )
                    }
                }
            }),
        );
        let (base_url, handle) = spawn_mock(app).await;
        let source = RustCrawlSource::from_settings(
            &RustCrawlFetchSettings {
                base_url,
                api_key: String::new(),
                only_main: true,
            },
            5.0,
            &Outgoing::default(),
        )
        .unwrap();
        let target = reqwest::Url::parse("https://example.com/retry").unwrap();
        let page = source.fetch(&target, 100).await.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(page.text.as_ref(), "Recovered");
        assert!(page.source_truncated);
        handle.abort();
    }

    #[test]
    fn rejects_non_http_base_url() {
        let err = RustCrawlSource::from_settings(
            &RustCrawlFetchSettings {
                base_url: "ftp://127.0.0.1:8080".into(),
                ..Default::default()
            },
            5.0,
            &Outgoing::default(),
        )
        .err()
        .unwrap();
        assert!(err.contains("http or https"));
    }
}
