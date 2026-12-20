//! `/map` and `/extract`: page discovery and structured extraction.
//!
//! Both endpoints take a caller-supplied URL, so they use the same checked
//! page reader as `read_page` and `include_raw_content`: destinations are
//! validated (no private addresses, no unvalidated redirects) and robots.txt
//! is honoured. The limiter applies like every other fetch route.

use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Deserializer};
use tokio::sync::{Semaphore, SemaphorePermit};

use super::AppState;
use super::limiter::ClientAddr;
use crate::extract::{MAX_MAP_URLS, MAX_RECORDS};

/// `/map` and `/extract` requests in flight: heavier than a search — a
/// map can issue dozens of sitemap fetches — so they carry their own
/// budget on top of the shared per-fetch permits, like `/crawl`'s.
static EXTRACT_REQUESTS: Semaphore = Semaphore::const_new(4);

/// Longest a request queues for a permit before it is refused.
const PERMIT_WAIT: Duration = Duration::from_secs(5);

/// A permit, or `None` when none frees up within `wait`.
async fn admit(permits: &Semaphore, wait: Duration) -> Option<SemaphorePermit<'_>> {
    tokio::time::timeout(wait, permits.acquire())
        .await
        .ok()?
        .ok()
}

/// Query parameters of `/map`.
#[derive(Debug, Deserialize)]
pub struct MapParams {
    pub url: Option<String>,
    /// Most URLs to return; clamped to [`MAX_MAP_URLS`].
    pub limit: Option<usize>,
    /// Fall back to the seed page's links when no sitemap lists any; default on.
    #[serde(default, deserialize_with = "optional_flag")]
    pub include_seed_links: Option<bool>,
}

/// Accepts the `1`/`0` spellings of the other flags, not only `true`/`false`.
fn optional_flag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    let value = Option::<String>::deserialize(deserializer)?;
    value
        .filter(|value| !value.trim().is_empty())
        .map(|value| strict_flag("include_seed_links", Some(&value)))
        .transpose()
        .map_err(serde::de::Error::custom)
}

/// Query parameters of `/extract`.
#[derive(Debug, Deserialize)]
pub struct ExtractParams {
    pub url: Option<String>,
    /// Most records to return; clamped to [`MAX_RECORDS`].
    pub limit: Option<usize>,
    /// Maximum prose characters kept in the document fallback record.
    pub text_limit: Option<usize>,
    /// Explicit Accept-Language preference for the page fetch.
    pub accept_language: Option<String>,
}

/// Hard ceiling for caller-supplied `/extract` prose fallback limits.
const MAX_EXTRACT_TEXT_LIMIT: usize = 200_000;

/// A JSON error, matching the shape the rest of the API uses. Client
/// errors are input problems (`validation`); upstream fetch failures are
/// classified like the page endpoints do, so an agent can always branch
/// on `error_kind` without parsing the message.
pub(crate) fn error(status: StatusCode, message: &str) -> Response {
    let kind = if status.is_client_error() {
        "validation"
    } else {
        crate::crawl::error_kind(message)
    };
    (
        status,
        Json(serde_json::json!({ "error": message, "error_kind": kind })),
    )
        .into_response()
}

/// The URL argument, or `None` when it is missing or blank.
///
/// Returning the value rather than a response keeps the error path at the
/// handler, where the 400 is produced once.
pub(crate) fn url_argument(url: &Option<String>) -> Option<String> {
    url.as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Whether a flag query parameter is on: only an explicit `0`, `false`,
/// `no` or `off` counts as off, so a bare `&include_links` enables the
/// feature — the same rule every `include_*` flag on these routes uses.
pub(crate) fn flag_enabled(flag: &Option<String>) -> bool {
    let Some(value) = flag.as_deref() else {
        return false;
    };
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Parses a boolean parameter that must not silently ignore a typo.
pub(crate) fn strict_flag(name: &str, value: Option<&str>) -> Result<bool, String> {
    match value
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1" | "true" | "yes" | "on") => Ok(true),
        None | Some("" | "0" | "false" | "no" | "off") => Ok(false),
        Some(_) => Err(format!(
            "{name} must be 1, true, yes, on, 0, false, no or off"
        )),
    }
}

/// `GET /map`: the URLs a site declares, without crawling it.
pub async fn map(
    State(state): State<AppState>,
    Query(params): Query<MapParams>,
    peer: ClientAddr,
    headers: HeaderMap,
) -> Response {
    let url = match super::scrape_api::scrape_url(&params.url) {
        Ok(url) => url,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    if let Some(response) = super::handlers::limiter_response(
        &state,
        "json",
        state.limiter.check(peer.0, &headers, "json"),
    ) {
        return response;
    }
    let limit = params.limit.unwrap_or(MAX_MAP_URLS).clamp(1, MAX_MAP_URLS);
    let Some(_permit) = admit(&EXTRACT_REQUESTS, PERMIT_WAIT).await else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "the server is too busy");
    };
    let seed_links = params.include_seed_links.unwrap_or(true);
    match crate::extract::map_site(&state.searcher.page_reader, &url, limit, seed_links).await {
        Ok(report) => Json(report).into_response(),
        Err(message) => error(StatusCode::BAD_GATEWAY, &message),
    }
}

/// `GET /extract`: structured records from one page.
pub async fn extract(
    State(state): State<AppState>,
    Query(params): Query<ExtractParams>,
    peer: ClientAddr,
    headers: HeaderMap,
) -> Response {
    let url = match super::scrape_api::scrape_url(&params.url) {
        Ok(url) => url,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    if let Some(response) = super::handlers::limiter_response(
        &state,
        "json",
        state.limiter.check(peer.0, &headers, "json"),
    ) {
        return response;
    }
    let limit = params.limit.unwrap_or(MAX_RECORDS).clamp(1, MAX_RECORDS);
    let language = match crate::fetch::AcceptLanguage::parse(
        params.accept_language.as_deref().unwrap_or_default(),
    ) {
        Ok(language) => language,
        Err(message) => return error(StatusCode::BAD_REQUEST, &message),
    };
    let Some(_permit) = admit(&EXTRACT_REQUESTS, PERMIT_WAIT).await else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "the server is too busy");
    };
    let result = match params.text_limit {
        Some(text_limit) => {
            let clamped = text_limit.clamp(1, MAX_EXTRACT_TEXT_LIMIT);
            crate::extract::extract_with_text_limit(
                &state.searcher.page_reader,
                &url,
                limit,
                clamped,
                &language,
            )
            .await
        }
        None => crate::extract::extract(&state.searcher.page_reader, &url, limit, &language).await,
    };
    match result {
        Ok(report) => Json(report).into_response(),
        Err(message) => error(StatusCode::BAD_GATEWAY, &message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{ExtractReport, MapReport};

    #[tokio::test]
    async fn an_exhausted_permit_pool_refuses_instead_of_queueing() {
        let permits = Semaphore::new(1);
        let held = admit(&permits, Duration::ZERO).await;
        assert!(held.is_some());
        assert!(admit(&permits, Duration::from_millis(20)).await.is_none());
        drop(held);
        assert!(admit(&permits, Duration::ZERO).await.is_some());
    }

    #[test]
    fn include_seed_links_takes_the_usual_flag_spellings() {
        let parse = |query: &str| {
            let uri = format!("/map?{query}").parse().unwrap();
            Query::<MapParams>::try_from_uri(&uri).map(|Query(params)| params.include_seed_links)
        };
        assert_eq!(parse("url=x").unwrap(), None);
        assert_eq!(parse("include_seed_links=0").unwrap(), Some(false));
        assert_eq!(parse("include_seed_links=false").unwrap(), Some(false));
        assert_eq!(parse("include_seed_links=1").unwrap(), Some(true));
        assert!(parse("include_seed_links=nope").is_err());
    }

    #[test]
    fn a_missing_url_is_a_bad_request() {
        for missing in [None, Some(String::new()), Some("   ".to_string())] {
            assert!(url_argument(&missing).is_none(), "{missing:?}");
            assert!(crate::web::scrape_api::scrape_url(&missing).is_err());
        }
        for wrong_scheme in ["ftp://example.com/x", "garbage", "file:///etc/hosts"] {
            assert!(
                crate::web::scrape_api::scrape_url(&Some(wrong_scheme.to_string())).is_err(),
                "{wrong_scheme}"
            );
        }
    }

    #[test]
    fn a_present_url_is_returned_trimmed() {
        assert_eq!(
            url_argument(&Some("  https://example.com/  ".to_string())).unwrap(),
            "https://example.com/"
        );
    }

    #[test]
    fn the_reports_serialise_with_their_sources() {
        let report = MapReport {
            seed: "https://example.com/".into(),
            origin: "https://example.com".into(),
            used_sitemap: true,
            truncated: false,
            urls: vec![crate::extract::MappedUrl {
                url: "https://example.com/a".into(),
                depth: 1,
                source: crate::extract::UrlSource::RobotsSitemap,
                lastmod: None,
            }],
            errors: Vec::new(),
            elapsed_ms: 42,
        };
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["urls"][0]["source"], "robots_sitemap");
        let extract = ExtractReport {
            url: "https://example.com/".into(),
            records: Vec::new(),
            elapsed_ms: 7,
            truncated: false,
        };
        assert!(serde_json::to_value(&extract).unwrap()["records"].is_array());
    }

    #[test]
    fn extract_params_accepts_optional_text_limit() {
        let parse = |query: &str| {
            let uri = format!("/extract?{query}").parse().unwrap();
            Query::<ExtractParams>::try_from_uri(&uri).map(|Query(params)| params.text_limit)
        };
        assert_eq!(parse("url=https://example.com/").unwrap(), None);
        assert_eq!(
            parse("url=https://example.com/&text_limit=12000").unwrap(),
            Some(12_000)
        );
        assert!(parse("url=https://example.com/&text_limit=abc").is_err());
    }
}
