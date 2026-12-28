//! Request handlers, ported from the view functions of `searx/webapp.py`.

use axum::Form;
use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use super::limiter::{ClientAddr, LimiterVerdict};
use super::personalization::{self, History, LICENSES, Profile, TOPICS};
use super::preferences::{
    ENGINES_SHOWN, IMAGE_PROXY_SHOWN, PLUGINS_SHOWN, Preferences, join_list, split_list,
};
use super::{
    AboutTemplate, AppState, ErrorTemplate, IndexTemplate, PreferencesTemplate, ResultView,
    ResultsTemplate, StatsTemplate, category_views, engine_views,
};
use crate::aggregator::{SearchRequest, SearchResponse};
use crate::engine::util::encode;
use crate::plugins::UserInfo;
use crate::query::{MAX_QUERY_CHARS, Query as SearchQuery, TimeRange};
use crate::version::VERSION;

/// Every query string parameter of `/search`, like upstream's `request.form`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SearchParams {
    pub q: Option<String>,
    pub category: Option<String>,
    pub categories: Option<String>,
    pub engine: Option<String>,
    pub engines: Option<String>,
    pub language: Option<String>,
    pub locale: Option<String>,
    pub pageno: Option<u32>,
    pub safesearch: Option<u8>,
    pub time_range: Option<String>,
    pub format: Option<String>,
    pub timeout_limit: Option<f64>,
    pub theme: Option<String>,
    pub autocomplete: Option<String>,
    pub enabled_engines: Option<String>,
    /// Fail the request when `engines=` names an engine that does not exist.
    pub strict_engines: Option<String>,
    pub disabled_engines: Option<String>,
    pub enabled_plugins: Option<String>,
    pub disabled_plugins: Option<String>,
    pub image_proxy: Option<String>,
    /// `full=1` returns the rich JSON with timings and counters.
    pub full: Option<String>,
    /// Agent-facing extension: explain the ranking in JSON responses.
    pub explain: Option<String>,
    /// Agent-facing extension: keep at most this many results.
    pub max_results: Option<usize>,
    /// Agent-facing extension: keep only these domains (comma separated).
    pub include_domains: Option<String>,
    /// Agent-facing extension: drop these domains (comma separated).
    pub exclude_domains: Option<String>,
    /// Agent-facing extension: fetch and return the page text of the top results.
    pub include_raw_content: Option<String>,
    /// Explicit Accept-Language preference for raw page content.
    pub accept_language: Option<String>,
    /// Engine start strategy: "parallel" (default) or "staged".
    pub strategy: Option<String>,
    /// Sources to use: `hybrid`, `local_first`, `local_only` or `external_only`.
    pub mode: Option<String>,
    /// Agent-facing extension: ground the JSON results in verified quotes.
    pub include_evidence: Option<String>,
    /// Encoding behind `max_tokens`: `cl100k_base` (default) or `o200k_base`.
    pub tokenizer: Option<String>,
    /// Bound of the serialised JSON answer, 256-64000.
    pub max_tokens: Option<usize>,
}

/// Parameters of `/autocompleter`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AutocompleteParams {
    pub q: Option<String>,
    pub backend: Option<String>,
    pub locale: Option<String>,
}

fn render(template: impl askama::Template) -> Response {
    (
        [
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::X_FRAME_OPTIONS, "SAMEORIGIN"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        super::render(template),
    )
        .into_response()
}

/// `GET /` — the search form, or a search when `q` is set.
pub async fn index(
    State(state): State<AppState>,
    Query(params): Query<SearchParams>,
    peer: ClientAddr,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if params
        .q
        .as_deref()
        .map(|query| !query.trim().is_empty())
        .unwrap_or(false)
    {
        return run_search(state, params, headers, peer, method).await;
    }
    let mode = params
        .mode
        .as_deref()
        .and_then(|mode| mode.parse::<crate::settings::SearchMode>().ok());
    search_form(&state, &headers, mode, &params)
}

/// `GET /search`.
pub async fn search_get(
    State(state): State<AppState>,
    Query(params): Query<SearchParams>,
    peer: ClientAddr,
    method: Method,
    headers: HeaderMap,
) -> Response {
    run_search(state, params, headers, peer, method).await
}

/// `POST /search`.
pub async fn search_post(
    State(state): State<AppState>,
    peer: ClientAddr,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let body = match Bytes::from_request(request, &state).await {
        Ok(body) => body,
        Err(rejection) => return rejection.into_response(),
    };
    // Rebuilt so a rejected form can still be answered in the requested format.
    let mut form = Request::new(Body::from(body.clone()));
    *form.method_mut() = Method::POST;
    if let Some(content_type) = headers.get(header::CONTENT_TYPE) {
        form.headers_mut()
            .insert(header::CONTENT_TYPE, content_type.clone());
    }
    match Form::<SearchParams>::from_request(form, &state).await {
        Ok(Form(params)) => run_search(state, params, headers, peer, Method::POST).await,
        Err(rejection)
            if parse_form(&String::from_utf8_lossy(&body))
                .iter()
                .any(|(name, value)| name == "format" && value == "json") =>
        {
            super::extract_api::error(rejection.status(), &rejection.body_text())
        }
        Err(rejection) => rejection.into_response(),
    }
}

fn search_form(
    state: &AppState,
    headers: &HeaderMap,
    mode: Option<crate::settings::SearchMode>,
    params: &SearchParams,
) -> Response {
    let mut preferences = preferences_of(headers, state);
    let pinned_theme = match apply_overrides(&mut preferences, params) {
        Ok(theme) => theme,
        Err(message) => return format_error(state, "html", StatusCode::BAD_REQUEST, &message),
    };
    let categories = category_views(&state.searcher, &preferences.categories);
    render(IndexTemplate {
        mode: mode.map(|mode| mode.to_string()).unwrap_or_default(),
        instance_name: state.settings().general.instance_name.clone(),
        version: VERSION.to_string(),
        query: String::new(),
        categories,
        engines: engine_views(&state.searcher),
        method: preferences.method,
        theme: pinned_theme.unwrap_or_default().to_string(),
        autocomplete: autocomplete_for(state, mode, &preferences.autocomplete, params),
        autocomplete_min: state.settings().search.autocomplete_min,
        has_error: false,
        error: String::new(),
        engine_count: state.searcher.registry.len(),
        time_range: String::new(),
        time_ranges: super::time_range_options(),
    })
}

use crate::settings::MAX_PAGENO;

/// Suggestions come from external providers, which `local_only` rules out.
fn autocomplete_for(
    state: &AppState,
    mode: Option<crate::settings::SearchMode>,
    preferred: &str,
    params: &SearchParams,
) -> String {
    if state.searcher.is_local_only()
        || mode == Some(crate::settings::SearchMode::LocalOnly)
        || !preferred
            .split(',')
            .any(|name| crate::autocomplete::BACKENDS.contains(&name.trim()))
    {
        return "none".to_string();
    }
    // Leave the backend blank so an open tab follows cookie changes on each request.
    params.autocomplete.clone().unwrap_or_default()
}

const THEMES: [&str; 4] = ["simple", "auto", "dark", "black"];

/// Layers the query overrides of one request onto its cookie preferences.
fn apply_overrides(
    preferences: &mut Preferences,
    params: &SearchParams,
) -> Result<Option<&'static str>, String> {
    // An empty value counts as omitted.
    fn given(value: &Option<String>) -> Option<&str> {
        value.as_deref().filter(|value| !value.is_empty())
    }
    let mut pinned_theme = None;
    if let Some(theme) = given(&params.theme) {
        let theme = THEMES
            .into_iter()
            .find(|known| *known == theme)
            .ok_or_else(|| format!("theme must be one of {}", THEMES.join(", ")))?;
        preferences.theme = theme.to_string();
        pinned_theme = Some(theme);
    }
    if let Some(backend) = given(&params.autocomplete) {
        let backend = std::iter::once("none")
            .chain(crate::autocomplete::BACKENDS.iter().copied())
            .find(|known| *known == backend)
            .ok_or_else(|| {
                format!(
                    "autocomplete must be none or one of {}",
                    crate::autocomplete::BACKENDS.join(", ")
                )
            })?;
        preferences.autocomplete = backend.to_string();
    }
    if let Some(flag) = given(&params.image_proxy) {
        preferences.image_proxy = super::extract_api::strict_flag("image_proxy", Some(flag))?;
    }
    // Unknown engine names match nothing, so they need no rejection.
    for name in split_param(params.disabled_engines.as_deref()).unwrap_or_default() {
        if !preferences.disabled_engines.contains(&name) {
            preferences.disabled_engines.push(name);
        }
    }
    if let Some(enabled) = split_param(params.enabled_engines.as_deref()) {
        preferences
            .disabled_engines
            .retain(|name| !enabled.contains(name));
    }
    Ok(pinned_theme)
}

/// Run a search and render it in the requested format.
async fn run_search(
    state: AppState,
    params: SearchParams,
    headers: HeaderMap,
    peer: ClientAddr,
    method: Method,
) -> Response {
    let searcher = state.searcher.clone();
    let settings = searcher.settings.clone();
    let mut preferences = preferences_of(&headers, &state);

    let requested = params.format.clone().filter(|format| !format.is_empty());
    // Errors follow `Accept` when the request names no format.
    let error_format = match &requested {
        Some(format) => format.clone(),
        None if super::accepts_json(&headers) => "json".to_string(),
        None => "html".to_string(),
    };
    let format = requested.unwrap_or_else(|| "html".to_string());
    let reject =
        |status: StatusCode, message: &str| format_error(&state, &error_format, status, message);
    // Check the limiter before validating the rest of the query: a rejected
    // request still costs a response, so an invalid one must not be free.
    if let Some(response) = limiter_response(
        &state,
        &error_format,
        state.limiter.check(peer.0, &headers, &format),
    ) {
        return response;
    }
    if !settings.search.formats.contains(&format) {
        return reject(
            StatusCode::BAD_REQUEST,
            &format!("format {format:?} is not enabled on this instance"),
        );
    }

    let raw_query = params.q.clone().unwrap_or_default();
    if raw_query.trim().is_empty() {
        return reject(StatusCode::BAD_REQUEST, "missing query");
    }
    if raw_query.chars().count() > MAX_QUERY_CHARS {
        return reject(
            StatusCode::BAD_REQUEST,
            &format!("query is too long: the limit is {MAX_QUERY_CHARS} characters"),
        );
    }
    let accept_language = match crate::fetch::AcceptLanguage::parse(
        params.accept_language.as_deref().unwrap_or_default(),
    ) {
        Ok(language) => language,
        Err(message) => {
            return reject(StatusCode::BAD_REQUEST, &message);
        }
    };

    let budget =
        match super::scrape_api::token_budget(params.tokenizer.as_deref(), params.max_tokens) {
            Ok((_, budget)) => budget,
            Err(message) => {
                return reject(StatusCode::BAD_REQUEST, &message);
            }
        };

    let include_evidence = match super::extract_api::strict_flag(
        "include_evidence",
        params.include_evidence.as_deref(),
    ) {
        Ok(include) => include,
        Err(message) => {
            return reject(StatusCode::BAD_REQUEST, &message);
        }
    };

    let mode = match params
        .mode
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(str::parse::<crate::settings::SearchMode>)
        .transpose()
    {
        Ok(mode) => mode,
        Err(message) => {
            return reject(StatusCode::BAD_REQUEST, &message);
        }
    };

    let pinned_theme = match apply_overrides(&mut preferences, &params) {
        Ok(theme) => theme,
        Err(message) => return reject(StatusCode::BAD_REQUEST, &message),
    };

    let mut query = SearchQuery::parse(
        &raw_query,
        &searcher.registry,
        &preferences.disabled_engines,
    );
    let locale = match requested_locale(params.locale.as_deref()) {
        Ok(locale) => locale,
        Err(message) => return reject(StatusCode::BAD_REQUEST, message),
    };
    let explicit_locale = locale.is_some();
    query.locale = locale.unwrap_or_else(|| preferences.locale.clone());
    // Upstream `parse_lang`: `:lang` bang > `language` parameter > language
    // preference. Until now the parameter was only echoed back into the
    // paging links and never reached the engines.
    if let Some(language) = params.language.as_deref() {
        if let Err(message) = query.apply_language_param(language) {
            return reject(StatusCode::BAD_REQUEST, &message);
        }
    }
    let language_requested = !query.languages.is_empty();
    query.apply_language_preference(&preferences.language);
    // Most engines take their language/region from `query.locale`, so an
    // explicitly requested language doubles as the locale — unless the
    // caller picked a locale as well.
    if language_requested && !explicit_locale {
        if let Some(language) = query.languages.first() {
            query.locale = if language == "auto" {
                query.engine_language()
            } else {
                language.clone()
            };
        }
    }
    query.follow_query_script(language_requested || explicit_locale);
    query.pageno = params.pageno.unwrap_or(1).max(1);
    query.time_range = params.time_range.as_deref().and_then(TimeRange::parse);
    query.safesearch = params.safesearch.unwrap_or(preferences.safesearch).min(2);
    if let Some(timeout_limit) = params.timeout_limit {
        if !crate::aggregator::is_valid_timeout_limit(timeout_limit) {
            let message = format!(
                "timeout_limit must be a finite number of seconds greater than 0 and at most {}",
                crate::aggregator::MAX_TIMEOUT_LIMIT
            );
            return reject(StatusCode::BAD_REQUEST, &message);
        }
        query.timeout_limit = Some(timeout_limit);
    }

    let categories = split_param(params.categories.as_deref())
        .or_else(|| split_param(params.category.as_deref()))
        .unwrap_or_else(|| preferences.categories.clone());
    let engines = split_param(params.engines.as_deref())
        .or_else(|| split_param(params.engine.as_deref()))
        .unwrap_or_default();

    let max_page = if settings.search.max_page > 0 {
        settings.search.max_page
    } else {
        preferences.max_page
    };
    // `search.max_page = 0` means "no configured limit", but the page number
    // still feeds offset arithmetic inside every engine, so an unbounded value
    // overflows those offsets (A16 in docs/AUDIT-2026-11-02.md).
    let page_limit = if max_page > 0 {
        max_page.min(MAX_PAGENO)
    } else {
        MAX_PAGENO
    };
    if query.pageno > page_limit {
        return reject(
            StatusCode::BAD_REQUEST,
            &format!("page number is out of range: {page_limit} is the maximum number of pages"),
        );
    }

    let enabled_plugins = split_param(params.enabled_plugins.as_deref())
        .unwrap_or_else(|| preferences.enabled_plugins.clone());
    let disabled_plugins = split_param(params.disabled_plugins.as_deref())
        .unwrap_or_else(|| preferences.disabled_plugins.clone());
    let language = query.engine_language();

    let user = user_info(&state, &peer, &headers);

    let request = SearchRequest {
        query: query.clone(),
        pageno: query.pageno,
        categories: categories.clone(),
        engines: engines.clone(),
        disabled_engines: preferences.disabled_engines.clone(),
        time_range: query.time_range,
        safesearch: query.safesearch,
        language,
        timeout_limit: query.timeout_limit,
        enabled_plugins,
        disabled_plugins,
        locale: query.locale.clone(),
        user,
        max_results: params.max_results.map(|limit| limit.clamp(1, 200)),
        include_domains: split_param(params.include_domains.as_deref()).unwrap_or_default(),
        exclude_domains: split_param(params.exclude_domains.as_deref()).unwrap_or_default(),
        include_raw_content: truthy_flag(params.include_raw_content.as_deref()),
        accept_language,
        strict_engines: truthy_flag(params.strict_engines.as_deref()),
        explain: truthy_flag(params.explain.as_deref()),
        site_retry_done: false,
        strategy: match params.strategy.as_deref() {
            Some("staged") => crate::settings::SearchStrategy::Staged,
            Some("parallel") => crate::settings::SearchStrategy::Parallel,
            _ => settings.search.strategy,
        },
        mode,
    };

    if format == "html" && preferences.profile != Profile::default() && request.is_single_source() {
        preferences.profile = Profile::default();
    }
    let response = searcher.search(request).await;
    if let Some(error) = &response.error {
        return reject(StatusCode::BAD_REQUEST, error);
    }
    if let Some(url) = response.redirect_url.clone() {
        // `redirect_url` is engine-controlled: `Redirect::to` panics on a
        // value that is not a valid header, so check first and fall back to
        // the results page when the engine sent something unusable.
        if let Ok(location) = axum::http::HeaderValue::from_str(&url) {
            return (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
        }
    }

    match format.as_str() {
        "json" => {
            // Suspensions live in the engine runtime state, not in the
            // response, so the views are derived from the searcher.
            let suspended = super::suspended_engine_views(state.searcher.as_ref());
            let full = truthy_flag(params.full.as_deref());
            if include_evidence || budget.info().is_some() {
                let options = super::feeds::JsonOptions {
                    full,
                    include_evidence,
                    budget,
                };
                // Grounding and token counting are CPU work.
                let built = tokio::task::spawn_blocking(move || {
                    super::feeds::agent_json(&response, &suspended, options)
                })
                .await;
                match built {
                    Ok(Ok(value)) => axum::Json(value).into_response(),
                    Ok(Err(message)) => reject(StatusCode::BAD_REQUEST, &message),
                    Err(_) => reject(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "the response could not be prepared",
                    ),
                }
            } else if full {
                axum::Json(super::feeds::json_response_full(&response, &suspended)).into_response()
            } else {
                axum::Json(super::feeds::upstream_json(&response, &suspended)).into_response()
            }
        }
        "csv" => super::feeds::csv_response(&response),
        "rss" => super::feeds::rss_response(&state, &response, &raw_query),
        _ => {
            let mut response = response;
            let next = personalization::rerank(
                preferences.profile,
                preferences.history,
                &mut response.results,
            );
            let mut page = results_page(
                &state,
                &preferences,
                pinned_theme,
                &response,
                &params,
                &categories,
                &engines,
            );
            let secure = is_https_request(&state, &headers, peer.0);
            if preferences.profile.automatic
                && response.pageno <= 1
                && method != Method::HEAD
                && next != preferences.history
                && accepts_history_origin(&state, &headers, secure)
                && !headers.contains_key("sec-purpose")
                && !headers.contains_key("purpose")
                && !headers.contains_key("x-moz")
                && !headers.contains_key("x-purpose")
            {
                set_history(&mut page, next, secure);
            }
            private_page(page)
        }
    }
}

fn results_page(
    state: &AppState,
    preferences: &Preferences,
    pinned_theme: Option<&'static str>,
    response: &SearchResponse,
    params: &SearchParams,
    categories: &[String],
    engines: &[String],
) -> Response {
    let base = state.base_url();
    let mode = params
        .mode
        .as_deref()
        .and_then(|mode| mode.parse::<crate::settings::SearchMode>().ok());
    let query = response.query.clone();
    let category = categories.join(",");
    let engine = engines.join(",");
    let language = params.language.clone().unwrap_or_default();
    let time_range = params.time_range.clone().unwrap_or_default();
    let pageno = response.pageno.max(1);

    let mut base_params: Vec<(&str, String)> = vec![("q", query.clone())];
    if !category.is_empty() {
        base_params.push(("category", category));
    }
    if !engine.is_empty() {
        base_params.push(("engine", engine));
    }
    if !language.is_empty() {
        base_params.push(("language", language));
    }
    if !time_range.is_empty() {
        base_params.push(("time_range", time_range));
    }
    if let Some(mode) = mode {
        base_params.push(("mode", mode.to_string()));
    }
    let count = response.results.len().max(1) as u32;
    let page_of = |page: u32| {
        let mut pairs: Vec<(&str, String)> = base_params.clone();
        pairs.push(("pageno", page.to_string()));
        let query = pairs
            .iter()
            .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        format!("{base}/search?{query}")
    };
    let prev_url = (pageno > 1).then(|| page_of(pageno - 1));
    let next_url = (response.paging && !response.results.is_empty())
        .then(|| page_of(pageno + 1))
        .filter(|_| count > 0 && response.paging);

    let timings: Vec<(String, String)> = response
        .timings
        .iter()
        .map(|timing| {
            (
                timing.engine.clone(),
                format!("{:.0} ms", timing.total * 1000.0),
            )
        })
        .collect();
    let unresponsive: Vec<String> = response
        .unresponsive_engines
        .iter()
        .map(|engine| {
            if engine.suspended {
                format!("{}: {} (suspended)", engine.engine, engine.error_type)
            } else {
                format!("{}: {}", engine.engine, engine.error_type)
            }
        })
        .collect();

    let mut results: Vec<ResultView> = response
        .results
        .iter()
        .map(ResultView::from_result)
        .collect();
    let mut infoboxes: Vec<super::InfoboxView> = response
        .infoboxes
        .iter()
        .map(super::InfoboxView::from_infobox)
        .collect();
    if preferences.image_proxy {
        let secret = &state.settings().server.secret_key;
        for infobox in &mut infoboxes {
            if infobox.has_image {
                infobox.img_src = super::image_proxy::proxied_url(&base, secret, &infobox.img_src);
            }
        }
        for result in &mut results {
            if !result.img_src.is_empty() {
                result.img_src_proxy =
                    super::image_proxy::proxied_url(&base, secret, &result.img_src);
            }
            if !result.thumbnail.is_empty() {
                result.thumbnail_proxy =
                    super::image_proxy::proxied_url(&base, secret, &result.thumbnail);
            }
        }
    }
    let engine_data: Vec<(String, Vec<(String, String)>)> = response
        .engine_data
        .iter()
        .map(|(engine, data)| {
            (
                engine.clone(),
                data.iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            )
        })
        .collect();
    let suspended_engines = super::suspended_engine_views(state.searcher.as_ref());

    let autocomplete = autocomplete_for(state, mode, &preferences.autocomplete, params);
    let template = ResultsTemplate {
        personalized: preferences.profile != Profile::default(),
        instance_name: state.settings().general.instance_name.clone(),
        version: VERSION.to_string(),
        query: response.search_query.clone(),
        mode: mode.map(|mode| mode.to_string()).unwrap_or_default(),
        has_results: !results.is_empty(),
        results,
        has_answers: !response.answers.is_empty(),
        answers: response.answers.clone(),
        has_corrections: !response.corrections.is_empty(),
        corrections: response.corrections.clone(),
        has_suggestions: !response.suggestions.is_empty(),
        suggestions: response.suggestions.clone(),
        has_infoboxes: !infoboxes.is_empty(),
        infoboxes,
        has_unresponsive: !unresponsive.is_empty(),
        unresponsive_engines: unresponsive,
        has_suspended: !suspended_engines.is_empty(),
        suspended_engines,
        number_of_results: response.number_of_results,
        pageno,
        has_prev: prev_url.is_some(),
        has_next: next_url.is_some(),
        prev_url: prev_url.unwrap_or_default(),
        next_url: next_url.unwrap_or_default(),
        engine_count: state.searcher.registry.len(),
        categories: category_views(&state.searcher, categories),
        engines: engine_views(&state.searcher),
        method: preferences.method.clone(),
        theme: pinned_theme.unwrap_or_default().to_string(),
        autocomplete,
        autocomplete_min: state.settings().search.autocomplete_min,
        time_range: params.time_range.clone().unwrap_or_default(),
        time_ranges: super::time_range_options(),
        has_timings: !timings.is_empty(),
        timings,
        has_engine_data: !engine_data.is_empty(),
        engine_data,
    };
    render(template)
}

/// Whole-request budget of `/autocompleter`.
///
/// Each backend is one outbound request, so the handler as a whole needs a
/// bound that does not grow with the number of names in `backend=`.
const AUTOCOMPLETE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// `q` length cap for `/autocompleter`: suggestions are short prefixes, and
/// the value is interpolated into upstream request URLs.
const MAX_AUTOCOMPLETE_QUERY_CHARS: usize = 256;

fn requested_locale(locale: Option<&str>) -> Result<Option<String>, &'static str> {
    locale
        .filter(|value| !value.is_empty())
        .map(|value| crate::query::language_code_value(value).ok_or("invalid locale"))
        .transpose()
}

/// `GET /autocompleter`.
pub async fn autocompleter(
    State(state): State<AppState>,
    Query(params): Query<AutocompleteParams>,
    peer: ClientAddr,
    headers: HeaderMap,
) -> Response {
    // Use the interactive HTML window so typing suggestions do not hit the 4/hr API_WINDOW.
    if let Some(response) = limiter_response(
        &state,
        "json",
        state.limiter.check(peer.0, &headers, "html"),
    ) {
        return response;
    }
    let query: String = params
        .q
        .clone()
        .unwrap_or_default()
        .chars()
        .take(MAX_AUTOCOMPLETE_QUERY_CHARS)
        .collect();
    if query.trim().is_empty() {
        return axum::Json(Vec::<String>::new()).into_response();
    }
    let preferences = preferences_of(&headers, &state);
    let locale = match requested_locale(params.locale.as_deref()) {
        Ok(locale) => locale.unwrap_or_else(|| preferences.locale.clone()),
        Err(message) => return format_error(&state, "json", StatusCode::BAD_REQUEST, message),
    };
    let parsed = SearchQuery::parse(
        &query,
        &state.searcher.registry,
        &preferences.disabled_engines,
    );
    if !parsed.autocomplete_list.is_empty() {
        return axum::Json(parsed.autocomplete_list).into_response();
    }
    // A local-only instance, by setting or for lack of engines, stays off the network.
    if state.searcher.is_local_only() {
        return axum::Json(Vec::<String>::new()).into_response();
    }
    let backend = params
        .backend
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| preferences.autocomplete.clone());
    if backend == "none" || backend.is_empty() {
        return axum::Json(Vec::<String>::new()).into_response();
    }

    // `backend=` is caller input: keep only names this build actually knows,
    // once each, so a long list cannot turn one request into many outbound
    // calls. Unknown names used to fall through to DuckDuckGo.
    let mut candidates: Vec<&str> = Vec::new();
    for candidate in backend.split(',') {
        let candidate = candidate.trim();
        if candidate.is_empty() || !crate::autocomplete::BACKENDS.contains(&candidate) {
            continue;
        }
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    let lookup = async {
        for candidate in candidates {
            let suggestions = crate::autocomplete::suggest(
                &state.searcher.network,
                state.settings(),
                candidate,
                &query,
                &locale,
            )
            .await;
            if !suggestions.is_empty() {
                return suggestions;
            }
        }
        Vec::new()
    };
    let suggestions = tokio::time::timeout(AUTOCOMPLETE_DEADLINE, lookup)
        .await
        .unwrap_or_default();
    axum::Json(suggestions).into_response()
}

/// `GET /config`.
pub async fn config(State(state): State<AppState>) -> Response {
    let settings = state.settings();
    let engines: Vec<serde_json::Value> = state
        .searcher
        .registry
        .iter()
        .map(|engine| {
            serde_json::json!({
                "name": engine.name(),
                "categories": engine.categories(),
                "shortcut": engine.shortcut(),
                "enabled": true,
                "paging": engine.paging(),
                "language_support": engine.language_support(),
                // the engine trait does not track per engine languages/regions
                "languages": [],
                "regions": [],
                "safesearch": engine.safesearch_support(),
                "time_range_support": engine.time_range_support(),
                "timeout": engine.timeout().as_secs_f64(),
            })
        })
        .collect();
    let plugins: Vec<serde_json::Value> = state
        .searcher
        .plugins
        .infos()
        .into_iter()
        .map(|plugin| {
            let enabled = state.searcher.plugins.is_enabled(
                &plugin.id,
                &settings.plugins.enabled,
                &settings.plugins.disabled,
            );
            serde_json::json!({ "name": plugin.id, "enabled": enabled })
        })
        .collect();
    let locales: serde_json::Map<String, serde_json::Value> = crate::locales::LOCALES
        .iter()
        .map(|locale| {
            let label = if locale.country.is_empty() {
                format!("{} ({})", locale.native, locale.english)
            } else {
                format!("{} ({}, {})", locale.native, locale.english, locale.country)
            };
            (locale.id.to_string(), serde_json::Value::String(label))
        })
        .collect();
    let brand = serde_json::json!({
        "CONTACT_URL": settings.general.contact_url.clone(),
        "DOCS_URL": "https://github.com/RustXNG/RustXNG/tree/main/docs",
        "GIT_URL": "https://github.com/RustXNG/RustXNG",
        "GIT_BRANCH": "main",
        "ISSUE_URL": "https://github.com/RustXNG/RustXNG/issues",
        "NEW_ISSUE_URL": "https://github.com/RustXNG/RustXNG/issues/new/choose",
        "PRIVACYPOLICY_URL": settings.general.privacypolicy_url.clone(),
        "DONATION_URL": settings.general.donation_url.clone(),
    });
    // upstream's /config is the contract used by clients; keep the field set
    let body = serde_json::json!({
        "version": crate::version::version_string(),
        "instance_name": settings.general.instance_name,
        "categories": state.searcher.registry.categories(),
        "engines": engines,
        "plugins": plugins,
        "locales": locales,
        "default_locale": settings.ui.default_locale,
        "autocomplete": settings.search.autocomplete,
        "safe_search": settings.search.safe_search,
        "default_theme": settings.ui.default_theme,
        "brand": brand,
        "limiter": { "enabled": state.limiter.is_enabled() },
        "doi_resolvers": [],
        "default_doi_resolver": "",
        "public_instance": settings.is_public_instance(),
    });
    axum::Json(body).into_response()
}

pub async fn preferences_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let settings = state.settings();
    let preferences = preferences_of(&headers, &state);
    let categories = category_views(&state.searcher, &preferences.categories);
    let locales: Vec<(String, String)> = crate::locales::LOCALES
        .iter()
        .map(|locale| {
            if locale.country.is_empty() {
                (locale.id.to_string(), locale.english.to_string())
            } else {
                (
                    locale.id.to_string(),
                    format!("{} ({})", locale.english, locale.country),
                )
            }
        })
        .collect();
    let disabled_engines = super::engine_list(&state.searcher, &preferences.disabled_engines);
    let enabled_plugins = join_list(&preferences.enabled_plugins);
    let disabled_plugins = join_list(&preferences.disabled_plugins);
    let engines = super::engine_views_for(&state.searcher, &preferences.disabled_engines);
    let plugins = super::plugin_views(
        &state.searcher.plugins,
        &preferences.enabled_plugins,
        &preferences.disabled_plugins,
    );
    let languages = super::select_options(
        std::iter::once((String::new(), String::new()))
            .chain(
                settings
                    .search
                    .languages
                    .iter()
                    .map(|language| (language.clone(), language.clone())),
            )
            .collect(),
        &preferences.language,
    );
    let locales = super::select_options(
        std::iter::once((String::new(), String::new()))
            .chain(locales)
            .collect(),
        &preferences.locale,
    );
    let themes = super::select_options(
        THEMES
            .iter()
            .map(|theme| (theme.to_string(), theme.to_string()))
            .collect(),
        &preferences.theme,
    );
    let safesearch_options = super::select_options(
        vec![
            ("0".to_string(), "Off".to_string()),
            ("1".to_string(), "Moderate".to_string()),
            ("2".to_string(), "Strict".to_string()),
        ],
        &preferences.safesearch.to_string(),
    );
    let autocomplete_options = super::select_options(
        vec![
            ("none".to_string(), "Off".to_string()),
            ("duckduckgo".to_string(), "DuckDuckGo".to_string()),
            ("wikipedia".to_string(), "Wikipedia".to_string()),
            ("mwmbl".to_string(), "Mwmbl".to_string()),
        ],
        &preferences.autocomplete,
    );
    let method_options = super::select_options(
        vec![
            ("POST".to_string(), "POST".to_string()),
            ("GET".to_string(), "GET".to_string()),
        ],
        &preferences.method,
    );
    let topics = TOPICS
        .into_iter()
        .zip(preferences.profile.priorities)
        .map(|((key, label), priority)| (key, label, priority))
        .collect();
    let licenses = super::select_options(
        LICENSES
            .iter()
            .map(|&id| {
                (
                    id.to_owned(),
                    if id.is_empty() { "No preference" } else { id }.to_owned(),
                )
            })
            .collect(),
        preferences.profile.license,
    );
    private_page(render(PreferencesTemplate {
        topics,
        licenses,
        instance_name: settings.general.instance_name.clone(),
        version: VERSION.to_string(),
        preferences,
        categories,
        engines,
        plugins,
        languages,
        locales,
        themes,
        safesearch_options,
        autocomplete_options,
        method_options,
        formats: settings.search.formats.clone(),
        disabled_engines,
        enabled_plugins,
        disabled_plugins,
    }))
}

fn expected_origin_matches(
    state: &AppState,
    headers: &HeaderMap,
    origin_value: &[u8],
    is_https: bool,
) -> bool {
    let has_configured_base =
        state.base_url.is_some() || state.settings().server.base_url.is_some();
    if !has_configured_base && let Some(host) = headers.get(header::HOST) {
        let Ok(host) = host.to_str() else {
            return false;
        };
        let scheme = if is_https { "https" } else { "http" };
        return url::Url::parse(&format!("{scheme}://{host}")).is_ok_and(|url| {
            origin_value.eq_ignore_ascii_case(url.origin().ascii_serialization().as_bytes())
        });
    }
    url::Url::parse(&state.base_url()).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && origin_value.eq_ignore_ascii_case(url.origin().ascii_serialization().as_bytes())
    })
}

fn accepts_preference_origin(state: &AppState, headers: &HeaderMap, is_https: bool) -> bool {
    if headers
        .get_all("sec-fetch-site")
        .iter()
        .any(|site| site.as_bytes().eq_ignore_ascii_case(b"cross-site"))
    {
        return false;
    }
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    if origins.next().is_some() {
        return false;
    }
    expected_origin_matches(state, headers, origin.as_bytes(), is_https)
}

/// Requires positive same-origin evidence before mutating `rank_history` on GET.
fn accepts_history_origin(state: &AppState, headers: &HeaderMap, is_https: bool) -> bool {
    let sites: Vec<_> = headers.get_all("sec-fetch-site").iter().collect();
    let has_same_origin_site = if sites.is_empty() {
        false
    } else if sites
        .iter()
        .all(|site| site.as_bytes().eq_ignore_ascii_case(b"same-origin"))
    {
        true
    } else if sites.iter().all(|site| {
        site.as_bytes().eq_ignore_ascii_case(b"same-origin")
            || site.as_bytes().eq_ignore_ascii_case(b"none")
    }) {
        // `none` alone is not same-origin evidence; require Origin or Referer below.
        false
    } else {
        // Reject cross-site, same-site, and unknown fetch metadata.
        return false;
    };

    let mut origins = headers.get_all(header::ORIGIN).iter();
    let mut has_matching_origin = false;
    if let Some(origin) = origins.next() {
        if origins.next().is_some()
            || !expected_origin_matches(state, headers, origin.as_bytes(), is_https)
        {
            return false;
        }
        has_matching_origin = true;
    }

    let has_matching_referer = match headers.get(header::REFERER).and_then(|v| v.to_str().ok()) {
        Some(referer) => url::Url::parse(referer).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && expected_origin_matches(
                    state,
                    headers,
                    url.origin().ascii_serialization().as_bytes(),
                    is_https,
                )
        }),
        None => false,
    };
    if headers.contains_key(header::REFERER) && !has_matching_referer {
        return false;
    }

    has_same_origin_site || has_matching_origin || has_matching_referer
}

fn is_https_request(state: &AppState, headers: &HeaderMap, peer: Option<std::net::IpAddr>) -> bool {
    if state.base_url().starts_with("https://") {
        return true;
    }
    if !peer.is_some_and(|ip| state.limiter.is_trusted_proxy(ip)) {
        return false;
    }
    // Use the rightmost header line and rightmost hop (appended by the trusted proxy).
    if let Some(last_proto) = headers
        .get_all("x-forwarded-proto")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|line| line.split(','))
        .map(str::trim)
        .rfind(|hop| !hop.is_empty())
    {
        return last_proto.eq_ignore_ascii_case("https");
    }
    headers
        .get_all("forwarded")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|line| line.split(','))
        .map(str::trim)
        .rfind(|entry| !entry.is_empty())
        .is_some_and(|entry| {
            entry.split(';').any(|param| {
                param.trim().split_once('=').is_some_and(|(k, v)| {
                    k.trim().eq_ignore_ascii_case("proto")
                        && v.trim().trim_matches('"').eq_ignore_ascii_case("https")
                })
            })
        })
}

fn private_page(mut page: Response) -> Response {
    page.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    page
}

fn set_history(response: &mut Response, history: History, secure: bool) {
    let (value, age) = if history == History::default() {
        (String::new(), 0)
    } else {
        (history.encode(), 30 * 86400)
    };
    let secure_attr = if secure { "; Secure" } else { "" };
    let cookie = format!(
        "{}={value}; Path=/; Max-Age={age}; SameSite=Lax; HttpOnly{secure_attr}",
        super::preferences::HISTORY
    );
    response
        .headers_mut()
        .append(header::SET_COOKIE, cookie.parse().expect("hex history"));
}

fn preference_redirect(preferences: &Preferences, clear_history: bool, secure: bool) -> Response {
    let mut response = Redirect::to("/preferences").into_response();
    if clear_history {
        set_history(&mut response, History::default(), secure);
    }
    let secure_attr = if secure { "; Secure" } else { "" };
    for (name, value) in preferences.to_cookies() {
        let http_only = if name == super::preferences::PROFILE {
            "; HttpOnly"
        } else {
            ""
        };
        let cookie = format!(
            "{name}={value}; Path=/; Max-Age=31536000; SameSite=Lax{http_only}{secure_attr}"
        );
        if let Ok(value) = cookie.parse() {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

/// `POST /preferences`.
pub async fn preferences_post(
    State(state): State<AppState>,
    peer: ClientAddr,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let secure = is_https_request(&state, &headers, peer.0);
    if !accepts_preference_origin(&state, &headers, secure) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let settings = state.settings();
    let form = parse_form(&String::from_utf8_lossy(&body));
    let value = |key: &str| {
        form.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    let values = |key: &str| -> Vec<String> {
        form.iter()
            .filter(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .collect()
    };
    if value("action").as_deref() == Some("reset") {
        let defaults = Preferences::from_settings(settings);
        return preference_redirect(&defaults, true, secure);
    }

    let mut preferences = Preferences::from_settings(settings);
    preferences.profile.automatic = value("learn_topics").as_deref() == Some("on");
    for ((key, _), level) in TOPICS.iter().zip(&mut preferences.profile.priorities) {
        *level = match value(&format!("rank_{key}")).as_deref() {
            Some("up") => 1,
            Some("down") => -1,
            None | Some("normal") => 0,
            _ => return StatusCode::BAD_REQUEST.into_response(),
        };
    }
    if let Some(label) = value("prefer_license") {
        let Some(license) = LICENSES.iter().copied().find(|&name| name == label) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        preferences.profile.license = license;
    }
    if let Some(language) = value("language") {
        preferences.language = language;
    }
    match requested_locale(value("locale").as_deref()) {
        Ok(Some(locale)) => preferences.locale = locale,
        Ok(None) => {}
        Err(message) => return format_error(&state, "html", StatusCode::BAD_REQUEST, message),
    }
    if let Some(safesearch) = value("safesearch").and_then(|value| value.parse::<u8>().ok()) {
        preferences.safesearch = safesearch.min(2);
    }
    if let Some(theme) = value("theme") {
        preferences.theme = theme;
    }
    if let Some(method) = value("method") {
        preferences.method = method;
    }
    if let Some(autocomplete) = value("autocomplete") {
        preferences.autocomplete = autocomplete;
    }
    // Browsers omit unchecked boxes, so a marker says the group was shown.
    let shown = |marker: &str| form.iter().any(|(name, _)| name == marker);
    if value("image_proxy").is_some() {
        preferences.image_proxy = true;
    } else if shown(IMAGE_PROXY_SHOWN) {
        preferences.image_proxy = false;
    }
    if let Some(max_page) = value("max_page").and_then(|value| value.parse::<u32>().ok()) {
        preferences.max_page = max_page;
    }
    let categories = values("category");
    if !categories.is_empty() {
        preferences.categories = categories
            .into_iter()
            .flat_map(|value| split_list(&value))
            .collect();
    }

    // Engines: the checked boxes are the enabled ones, the difference is stored.
    let enabled_engines: Vec<String> = values("enabled_engine")
        .into_iter()
        .flat_map(|value| split_list(&value))
        .collect();
    if !enabled_engines.is_empty() || shown(ENGINES_SHOWN) {
        preferences.disabled_engines = state
            .searcher
            .registry
            .names()
            .into_iter()
            .filter(|name| !enabled_engines.contains(name))
            .collect();
    }

    // Plugins: checked = enabled, everything else is disabled.
    let selected_plugins: Vec<String> = values("enabled_plugin")
        .into_iter()
        .flat_map(|value| split_list(&value))
        .collect();
    if !selected_plugins.is_empty() || shown(PLUGINS_SHOWN) {
        preferences.disabled_plugins = state
            .searcher
            .plugins
            .infos()
            .into_iter()
            .map(|info| info.id)
            .filter(|id| !selected_plugins.contains(id))
            .collect();
        preferences.enabled_plugins = selected_plugins;
    }

    let clear = !preferences.profile.automatic
        || value("clear_history").is_some_and(|v| !matches!(v.as_str(), "" | "0" | "false"))
        || !preferences_of(&headers, &state).profile.automatic;
    preference_redirect(&preferences, clear, secure)
}

/// `GET /stats`.
pub async fn stats(State(state): State<AppState>) -> Response {
    let settings = state.settings();
    let engines = state.searcher.engine_snapshots();
    let limiter = state.limiter.stats();
    tracing::debug!(
        enabled = limiter.enabled,
        allowed = limiter.allowed,
        challenged = limiter.challenged,
        blocked = limiter.blocked,
        tracked = limiter.tracked,
        "rate limiter state"
    );
    render(StatsTemplate {
        instance_name: settings.general.instance_name.clone(),
        version: VERSION.to_string(),
        metrics: state.searcher.metrics.snapshot(),
        cache: state.searcher.cache.stats(),
        has_engines: !engines.is_empty(),
        engines,
    })
}

/// `GET /opensearch.xml`.
pub async fn opensearch(State(state): State<AppState>) -> Response {
    super::feeds::opensearch_response(&state)
}

/// `GET /stats/errors`.
pub async fn stats_errors(State(state): State<AppState>) -> Response {
    axum::Json(state.searcher.engine_snapshots()).into_response()
}

/// `GET /metrics`: OpenMetrics / Prometheus text, ported from
/// `searx/openmetrics.py`. Disabled with `general.enable_metrics = false`.
pub async fn metrics(State(state): State<AppState>) -> Response {
    if !state.settings().general.enable_metrics {
        return error_page(&state, StatusCode::NOT_FOUND, "metrics are disabled");
    }
    let body = prometheus_metrics(&state);
    (
        [(
            header::CONTENT_TYPE,
            "application/openmetrics-text; version=1.0.0; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

/// Render the metrics in the Prometheus exposition format. The engine metric
/// names are the upstream ones (`searxng_engines_*`).
fn prometheus_metrics(state: &AppState) -> String {
    let readiness = crate::diagnostics::Readiness::evaluate(
        state.settings(),
        state.searcher.registry.len(),
        Some(state.searcher.has_open_index()),
    );
    render_prometheus(
        &state.searcher.metrics.snapshot(),
        &state.searcher.cache.stats(),
        &readiness,
        &state.limiter.stats(),
        &state.searcher.engine_snapshots(),
    )
}

/// Render the exposition from already-collected snapshots.
///
/// Keeping the formatting pure makes the byte-level compatibility of the
/// existing series testable without a running server.
fn render_prometheus(
    metrics: &crate::metrics::MetricsSnapshot,
    cache: &crate::cache::CacheStats,
    readiness: &crate::diagnostics::Readiness,
    limiter: &super::limiter::LimiterStats,
    engines: &[crate::engine::state::EngineSnapshot],
) -> String {
    let mut out = String::new();
    let counter = |name: &str, help: &str, out: &mut String| {
        out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} counter\n"));
    };
    let gauge = |name: &str, help: &str, out: &mut String| {
        out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} gauge\n"));
    };
    counter(
        "searxng_search_requests_total",
        "Number of searches served",
        &mut out,
    );
    out.push_str(&format!(
        "searxng_search_requests_total {}\n",
        metrics.searches
    ));
    counter(
        "searxng_search_results_total",
        "Number of results returned to clients",
        &mut out,
    );
    out.push_str(&format!(
        "searxng_search_results_total {}\n",
        metrics.results
    ));
    out.push_str(
        "# HELP searxng_uptime_seconds Process uptime\n# TYPE searxng_uptime_seconds gauge\n",
    );
    out.push_str(&format!("searxng_uptime_seconds {:.3}\n", metrics.uptime));
    out.push_str("# HELP searxng_search_duration_seconds_sum Total time spent inside searches\n# TYPE searxng_search_duration_seconds_sum counter\n");
    out.push_str(&format!(
        "searxng_search_duration_seconds_sum {:.6}\n",
        metrics.search_duration_micros as f64 / 1_000_000.0
    ));
    out.push_str("# HELP searxng_search_duration_seconds_count Searches that contributed to the sum\n# TYPE searxng_search_duration_seconds_count counter\n");
    out.push_str(&format!(
        "searxng_search_duration_seconds_count {}\n",
        metrics.search_duration_count
    ));
    out.push_str("# HELP searxng_search_duration_seconds_bucket Search duration histogram (le = seconds)\n# TYPE searxng_search_duration_seconds_bucket histogram\n");
    for (&le, &count) in crate::metrics::DURATION_BUCKETS
        .iter()
        .zip(&metrics.search_duration_buckets)
    {
        out.push_str(&format!(
            "searxng_search_duration_seconds_bucket{{le=\"{}\"}} {}\n",
            le as f64 / 1_000_000.0,
            count
        ));
    }
    out.push_str(&format!(
        "searxng_search_duration_seconds_bucket{{le=\"+Inf\"}} {}\n",
        metrics.search_duration_count
    ));
    counter("searxng_cache_hit_total", "Number of cache hits", &mut out);
    out.push_str(&format!("searxng_cache_hit_total {}\n", cache.hit));
    counter(
        "searxng_cache_miss_total",
        "Number of cache misses",
        &mut out,
    );
    out.push_str(&format!("searxng_cache_miss_total {}\n", cache.miss));
    out.push_str(
        "# HELP searxng_cache_entries Cached responses\n# TYPE searxng_cache_entries gauge\n",
    );
    out.push_str(&format!("searxng_cache_entries {}\n", cache.entries));
    counter(
        "searxng_cache_error_total",
        "Cache backend errors (decode or transport)",
        &mut out,
    );
    out.push_str(&format!("searxng_cache_error_total {}\n", cache.error));
    gauge(
        "searxng_cache_bytes",
        "Bytes held by the in-memory cache",
        &mut out,
    );
    out.push_str(&format!("searxng_cache_bytes {}\n", cache.bytes));

    // Readiness is the same evaluation `/readyz` and `--check-config` use, so
    // an alert and a health probe cannot disagree about what "ready" means.
    gauge(
        "searxng_ready",
        "1 when a search source (engine or local index) is configured",
        &mut out,
    );
    out.push_str(&format!("searxng_ready {}\n", u8::from(readiness.ready)));
    gauge(
        "searxng_engines_configured",
        "Engines built from the configuration",
        &mut out,
    );
    out.push_str(&format!(
        "searxng_engines_configured {}\n",
        readiness.engines
    ));
    gauge(
        "searxng_local_index",
        "1 when a configured local index is open",
        &mut out,
    );
    out.push_str(&format!(
        "searxng_local_index {}\n",
        u8::from(readiness.local_index)
    ));

    out.push_str("# HELP searxng_limiter_requests_total Requests seen by the limiter, by verdict\n# TYPE searxng_limiter_requests_total counter\n");
    out.push_str(&format!(
        "searxng_limiter_requests_total{{verdict=\"allowed\"}} {}\n",
        limiter.allowed
    ));
    out.push_str(&format!(
        "searxng_limiter_requests_total{{verdict=\"challenged\"}} {}\n",
        limiter.challenged
    ));
    out.push_str(&format!(
        "searxng_limiter_requests_total{{verdict=\"blocked\"}} {}\n",
        limiter.blocked
    ));
    gauge(
        "searxng_limiter_tracked",
        "Clients currently tracked by the limiter",
        &mut out,
    );
    out.push_str(&format!("searxng_limiter_tracked {}\n", limiter.tracked));

    out.push_str("# HELP searxng_http_responses_total HTTP responses by status class\n# TYPE searxng_http_responses_total counter\n");
    for (class, value) in [
        ("2xx", metrics.response_2xx),
        ("3xx", metrics.response_3xx),
        ("4xx", metrics.response_4xx),
        ("5xx", metrics.response_5xx),
    ] {
        out.push_str(&format!(
            "searxng_http_responses_total{{status=\"{class}\"}} {value}\n"
        ));
    }

    out.push_str("# HELP searxng_engines_request_count_total Requests sent to an engine\n# TYPE searxng_engines_request_count_total counter\n");
    out.push_str("# HELP searxng_engines_result_count_total Results returned by an engine\n# TYPE searxng_engines_result_count_total counter\n");
    out.push_str("# HELP searxng_engines_error_count_total Errors reported by an engine\n# TYPE searxng_engines_error_count_total counter\n");
    out.push_str("# HELP searxng_engines_response_time_total_seconds Time spent waiting for an engine\n# TYPE searxng_engines_response_time_total_seconds counter\n");
    out.push_str("# HELP searxng_engines_reliability_total Share of successful requests\n# TYPE searxng_engines_reliability_total gauge\n");
    out.push_str("# HELP searxng_engines_suspended Whether the engine is currently suspended\n# TYPE searxng_engines_suspended gauge\n");
    out.push_str("# HELP searxng_engines_resting Whether the engine is resting due to repeated empty results\n# TYPE searxng_engines_resting gauge\n");
    out.push_str("# HELP searxng_engines_resting_seconds Remaining rest time in seconds\n# TYPE searxng_engines_resting_seconds gauge\n");
    for engine in engines {
        let label = engine.engine.replace('"', "");
        let reliability = if engine.stats.requests == 0 {
            0.0
        } else {
            1.0 - (engine.stats.errors as f64 / engine.stats.requests as f64)
        };
        out.push_str(&format!(
            "searxng_engines_request_count_total{{engine=\"{label}\"}} {}\n",
            engine.stats.requests
        ));
        out.push_str(&format!(
            "searxng_engines_result_count_total{{engine=\"{label}\"}} {}\n",
            engine.stats.results
        ));
        out.push_str(&format!(
            "searxng_engines_error_count_total{{engine=\"{label}\"}} {}\n",
            engine.stats.errors
        ));
        out.push_str(&format!(
            "searxng_engines_response_time_total_seconds{{engine=\"{label}\"}} {:.6}\n",
            engine.stats.total_time
        ));
        out.push_str(&format!(
            "searxng_engines_reliability_total{{engine=\"{label}\"}} {reliability:.6}\n"
        ));
        out.push_str(&format!(
            "searxng_engines_suspended{{engine=\"{label}\"}} {}\n",
            if engine.suspended { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "searxng_engines_resting{{engine=\"{label}\"}} {}\n",
            if engine.resting { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "searxng_engines_resting_seconds{{engine=\"{label}\"}} {:.3}\n",
            engine.resting_for
        ));
    }

    // Engine health: the circuit breaker and the suspension ladder. These
    // are appended after the established series so the existing exposition
    // keeps its exact bytes and order. The labels stay bounded by the
    // configured engines, with at most three state series per engine.
    out.push_str("# HELP searxng_engines_circuit_state Circuit breaker phase; 1 for the phase named by the state label\n# TYPE searxng_engines_circuit_state gauge\n");
    out.push_str("# HELP searxng_engines_circuit_failure_ratio Failure share of the circuit rolling window\n# TYPE searxng_engines_circuit_failure_ratio gauge\n");
    out.push_str("# HELP searxng_engines_circuit_samples Outcomes currently in the circuit rolling window\n# TYPE searxng_engines_circuit_samples gauge\n");
    out.push_str("# HELP searxng_engines_circuit_open_seconds Seconds until the open circuit allows a trial\n# TYPE searxng_engines_circuit_open_seconds gauge\n");
    out.push_str("# HELP searxng_engines_suspended_seconds Remaining suspension time in seconds\n# TYPE searxng_engines_suspended_seconds gauge\n");
    out.push_str("# HELP searxng_engines_consecutive_failures Consecutive failures since the last success\n# TYPE searxng_engines_consecutive_failures gauge\n");
    for engine in engines {
        let label = engine.engine.replace('"', "");
        for state in [
            crate::engine::state::CircuitState::Closed,
            crate::engine::state::CircuitState::HalfOpen,
            crate::engine::state::CircuitState::Open,
        ] {
            out.push_str(&format!(
                "searxng_engines_circuit_state{{engine=\"{label}\",state=\"{}\"}} {}\n",
                state.as_str(),
                u8::from(engine.circuit == state)
            ));
        }
        out.push_str(&format!(
            "searxng_engines_circuit_failure_ratio{{engine=\"{label}\"}} {:.6}\n",
            engine.circuit_failure_ratio
        ));
        out.push_str(&format!(
            "searxng_engines_circuit_samples{{engine=\"{label}\"}} {}\n",
            engine.circuit_samples
        ));
        out.push_str(&format!(
            "searxng_engines_circuit_open_seconds{{engine=\"{label}\"}} {:.3}\n",
            engine.circuit_open_for
        ));
        out.push_str(&format!(
            "searxng_engines_suspended_seconds{{engine=\"{label}\"}} {:.3}\n",
            engine.suspended_for
        ));
        out.push_str(&format!(
            "searxng_engines_consecutive_failures{{engine=\"{label}\"}} {}\n",
            engine.consecutive_failures
        ));
    }
    out.push_str("# EOF\n");
    out
}

/// Query parameters of `/research`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResearchParams {
    pub q: Option<String>,
    pub max_queries: Option<usize>,
    pub max_sources: Option<usize>,
    /// Stages to run: 1 (default) to 3.
    pub depth: Option<u8>,
    /// Clamped to `research.deadline`.
    pub timeout_secs: Option<u64>,
    pub max_requests: Option<usize>,
    pub max_tokens: Option<usize>,
    pub tokenizer: Option<String>,
    /// On by default from depth 2; `0`, `false`, `no` or `off` disables it.
    pub include_evidence: Option<String>,
    /// Stream progress events instead of one JSON answer.
    pub stream: Option<String>,
    /// `sse` or `ndjson`; also turns streaming on.
    pub stream_format: Option<String>,
    /// Explicit Accept-Language preference for page reads.
    pub accept_language: Option<String>,
}

/// `GET /research`: plan sub-queries, search, read pages and (when an LLM is
/// configured) synthesise a cited markdown report.
pub async fn research(
    State(state): State<AppState>,
    Query(params): Query<ResearchParams>,
    peer: ClientAddr,
    headers: HeaderMap,
) -> Response {
    use super::extract_api::{error, flag_enabled};
    use crate::research::{ResearchRequest, StreamFormat};

    let settings = state.settings();
    let max_queries = params
        .max_queries
        .unwrap_or(settings.research.max_queries)
        .clamp(1, 10);
    let max_sources = params
        .max_sources
        .unwrap_or(settings.research.max_sources)
        .clamp(1, 50);
    let stream_format = match params.stream_format.as_deref().map(StreamFormat::parse) {
        None => None,
        Some(Ok(format)) => Some(format),
        Some(Err(message)) => return error(StatusCode::BAD_REQUEST, &message),
    };
    let request = ResearchRequest {
        question: params.q.unwrap_or_default(),
        queries: None,
        max_queries: Some(max_queries),
        max_sources: Some(max_sources),
        depth: params.depth,
        timeout_secs: params.timeout_secs,
        max_requests: params.max_requests,
        max_tokens: params.max_tokens,
        tokenizer: params.tokenizer,
        include_evidence: params
            .include_evidence
            .is_some()
            .then(|| flag_enabled(&params.include_evidence)),
        stream: flag_enabled(&params.stream),
        stream_format,
        accept_language: params.accept_language,
    };
    super::research_api::respond(&state, request, &peer, &headers).await
}

/// Parses a non-strict truthy query flag (`1`, `true`, `on`, `yes`).
fn truthy_flag(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    })
}

/// `GET /healthz`.
pub async fn healthz() -> Response {
    (StatusCode::OK, "OK").into_response()
}

/// `GET /readyz` — can this instance return search results at all?
///
/// `/healthz` only proves that the process answers. This endpoint reports the
/// configured sources: a profile without a usable engine and without a local
/// index can serve pages but cannot search. It never contacts a provider, so a
/// 200 means "nothing local is missing", not "every provider is reachable".
/// `engine_status` is the in-memory state of each configured engine; a
/// suspended or open-circuit engine does not by itself make the instance
/// unready.
pub async fn readyz(State(state): State<AppState>) -> Response {
    // The CLI (`--check-config`) evaluates the same structure, so the endpoint
    // and the startup check cannot disagree about what "ready" means.
    let readiness = crate::diagnostics::Readiness::evaluate(
        state.settings(),
        state.searcher.registry.len(),
        Some(state.searcher.has_open_index()),
    )
    .with_index_state(
        state.settings(),
        state.searcher.local_index.is_some(),
        state.searcher.wiki_index.is_some(),
    )
    .with_engine_snapshots(&state.searcher.engine_snapshots());
    let status = if readiness.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, axum::Json(readiness)).into_response()
}

/// `GET /about`.
pub async fn about(State(state): State<AppState>) -> Response {
    let settings = state.settings();
    render(AboutTemplate {
        instance_name: settings.general.instance_name.clone(),
        version: VERSION.to_string(),
        base_url: state.base_url(),
        engine_count: state.searcher.registry.len(),
        engines: engine_views(&state.searcher),
        plugins: super::plugin_views(
            &state.searcher.plugins,
            &state.settings().plugins.enabled,
            &state.settings().plugins.disabled,
        ),
        settings_path: String::new(),
    })
}

/// `GET /robots.txt`.
pub async fn robots() -> Response {
    let body = "User-agent: *\nDisallow: /stats\nDisallow: /preferences\nDisallow: /config\nDisallow: /metrics\n";
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

/// Serve a file that is compiled into the binary.
fn static_file(bytes: &'static [u8], content_type: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        bytes,
    )
        .into_response()
}

/// `GET /favicon.ico`.
pub async fn favicon() -> Response {
    static_file(include_bytes!("../../static/favicon.ico"), "image/x-icon")
}

/// `GET /static/logo.png` — the square mark.
pub async fn logo() -> Response {
    static_file(include_bytes!("../../static/logo.png"), "image/png")
}

/// `GET /static/logo-wordmark.png` — the wordmark for light backgrounds.
pub async fn wordmark() -> Response {
    static_file(
        include_bytes!("../../static/logo-wordmark.png"),
        "image/png",
    )
}

/// `GET /static/logo-wordmark-light.png` — the wordmark for dark backgrounds.
pub async fn wordmark_light() -> Response {
    static_file(
        include_bytes!("../../static/logo-wordmark-light.png"),
        "image/png",
    )
}

/// `GET /static/style.css`.
pub async fn style() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../../static/style.css"),
    )
        .into_response()
}

/// The fallback route.
pub async fn not_found(State(state): State<AppState>) -> Response {
    error_page(&state, StatusCode::NOT_FOUND, "page not found")
}

/// Render a rejected request's limiter response.
pub(super) fn limiter_response(
    state: &AppState,
    format: &str,
    verdict: LimiterVerdict,
) -> Option<Response> {
    let (retry_after, message, set_cookie) = match verdict {
        LimiterVerdict::Allow => return None,
        LimiterVerdict::Blocked {
            retry_after,
            message,
        } => (retry_after, message, None),
        LimiterVerdict::Challenge {
            retry_after,
            message,
            set_cookie,
        } => (retry_after, message, Some(set_cookie)),
        LimiterVerdict::Redirect => return Some(Redirect::to("/").into_response()),
    };
    let mut response = format_error(state, format, StatusCode::TOO_MANY_REQUESTS, &message);
    if retry_after > 0
        && let Ok(value) = axum::http::HeaderValue::from_str(&retry_after.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    if let Some(cookie) = set_cookie
        && let Ok(value) = axum::http::HeaderValue::from_str(&cookie)
    {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    Some(response)
}

/// Render a rejected request in the format the caller asked for.
///
/// A JSON client cannot read an HTML error page, so the reason has to travel
/// in the body contract the request selected. HTML stays the default.
fn format_error(state: &AppState, format: &str, status: StatusCode, message: &str) -> Response {
    match format {
        "json" => super::extract_api::error(status, message),
        "csv" | "rss" | "plain" => (
            status,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            message.to_string(),
        )
            .into_response(),
        _ => error_page(state, status, message),
    }
}

fn error_page(state: &AppState, status: StatusCode, message: &str) -> Response {
    let body = ErrorTemplate {
        instance_name: state.settings().general.instance_name.clone(),
        version: VERSION.to_string(),
        status: status.as_u16(),
        message: message.to_string(),
    };
    (status, render(body)).into_response()
}

fn preferences_of(headers: &HeaderMap, state: &AppState) -> Preferences {
    Preferences::from_cookies(
        headers
            .get(header::COOKIE)
            .and_then(|value| value.to_str().ok()),
        state.settings(),
    )
}

fn user_info(state: &AppState, peer: &ClientAddr, headers: &HeaderMap) -> UserInfo {
    // Forwarded headers are only honoured from configured proxies, exactly
    // as the rate limiter decides; a plugin must not show a spoofed address.
    let ip = state.limiter.real_ip(peer.0, headers).to_string();
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    UserInfo {
        ip,
        user_agent,
        headers: Default::default(),
    }
}

fn split_param(value: Option<&str>) -> Option<Vec<String>> {
    value
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect::<Vec<String>>()
        })
        .filter(|values: &Vec<String>| !values.is_empty())
}

/// Parse an `application/x-www-form-urlencoded` body, keeping repeated keys.
pub fn parse_form(body: &str) -> Vec<(String, String)> {
    body.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let mut parts = pair.splitn(2, '=');
            let name = decode_form(parts.next().unwrap_or_default());
            let value = decode_form(parts.next().unwrap_or_default());
            (name, value)
        })
        .collect()
}

fn decode_form(value: &str) -> String {
    percent_encoding::percent_decode_str(&value.replace('+', " "))
        .decode_utf8_lossy()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregator::Searcher;
    use crate::settings::Settings;

    #[test]
    fn a_blocked_limiter_verdict_is_a_429_with_retry_after() {
        let state = AppState::new(Searcher::new(Settings::defaults()).expect("searcher"));
        let response = limiter_response(
            &state,
            "json",
            LimiterVerdict::Blocked {
                retry_after: 42,
                message: "too many requests in API_WINDOW (4)".into(),
            },
        )
        .expect("a blocked verdict renders a response");
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            Some("42")
        );
    }

    #[tokio::test]
    async fn autocompleter_rate_limits_with_json_without_burning_api_window() {
        let mut state = AppState::new(Searcher::new(Settings::defaults()).expect("searcher"));
        state.limiter = std::sync::Arc::new(super::super::limiter::Limiter::new(
            true,
            std::time::Duration::from_secs(60),
            1,
        ));
        let call = || {
            autocompleter(
                State(state.clone()),
                Query(AutocompleteParams::default()),
                ClientAddr(Some("203.0.113.7".parse().unwrap())),
                HeaderMap::new(),
            )
        };
        assert_eq!(call().await.status(), StatusCode::OK);
        let refused = call().await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        let body = axum::body::to_bytes(refused.into_body(), 4096)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("\"error\""), "{body}");
        assert!(!body.contains("API_WINDOW"), "{body}");
    }

    #[test]
    fn form_bodies_keep_repeated_keys() {
        let form = parse_form("action=save&category=general&category=images&q=a+b%26c");
        assert_eq!(
            form,
            vec![
                ("action".to_string(), "save".to_string()),
                ("category".to_string(), "general".to_string()),
                ("category".to_string(), "images".to_string()),
                ("q".to_string(), "a b&c".to_string()),
            ]
        );
    }

    #[test]
    fn comma_separated_parameters_are_split() {
        assert_eq!(
            split_param(Some("general, images")),
            Some(vec!["general".to_string(), "images".to_string()])
        );
        assert_eq!(split_param(Some("")), None);
        assert_eq!(split_param(None), None);
    }

    #[test]
    fn the_image_proxy_override_beats_the_preference() {
        let state = AppState::new(Searcher::new(Settings::defaults()).expect("searcher"));
        let mut response =
            SearchResponse::new(&SearchQuery::parse("rust", &state.searcher.registry, &[]));
        let mut result = crate::results::SearchResult::new("https://example.com/", "Example");
        result.img_src = Some("https://images.example/a.png".into());
        response.results.push(result);
        response.infoboxes.push(crate::results::Infobox {
            img_src: Some("https://images.example/b.png".into()),
            ..Default::default()
        });

        for (flag, proxied) in [("1", true), ("0", false)] {
            let params = SearchParams {
                image_proxy: Some(flag.into()),
                ..Default::default()
            };
            let mut preferences = Preferences::from_settings(state.settings());
            preferences.image_proxy = !proxied;
            let page = apply_overrides(&mut preferences, &params).unwrap();
            let html = results_page(&state, &preferences, page, &response, &params, &[], &[]);
            let body = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(axum::body::to_bytes(html.into_body(), usize::MAX))
                .unwrap();
            let body = String::from_utf8_lossy(&body);
            let document = scraper::Html::parse_document(&body);
            for (selector, source) in [
                (".results img", "https://images.example/a.png"),
                (".infobox img", "https://images.example/b.png"),
            ] {
                let selector = scraper::Selector::parse(selector).unwrap();
                let image = document.select(&selector).next().unwrap();
                let expected = if proxied {
                    super::super::image_proxy::proxied_url(
                        &state.base_url(),
                        &state.settings().server.secret_key,
                        source,
                    )
                } else {
                    source.to_string()
                };
                assert_eq!(image.value().attr("src"), Some(expected.as_str()));
            }
        }
    }

    /// Fixed inputs for the exposition tests: no wall clock and one engine
    /// whose circuit is open, so every series has a value.
    fn exposition_fixture() -> (
        crate::metrics::MetricsSnapshot,
        crate::cache::CacheStats,
        crate::diagnostics::Readiness,
        crate::web::limiter::LimiterStats,
        Vec<crate::engine::state::EngineSnapshot>,
    ) {
        let metrics = crate::metrics::MetricsSnapshot {
            uptime: 12.5,
            searches: 7,
            engine_requests: 21,
            engine_errors: 2,
            engine_timeouts: 1,
            results: 40,
            cache_hits: 3,
            response_2xx: 5,
            response_3xx: 0,
            response_4xx: 1,
            response_5xx: 0,
            search_duration_micros: 2_500_000,
            search_duration_count: 7,
            search_duration_buckets: [0, 1, 2, 4, 6, 7, 7, 7, 7],
        };
        let cache = crate::cache::CacheStats {
            hit: 3,
            miss: 4,
            entries: 2,
            bytes: 1024,
            error: 1,
        };
        let readiness = crate::diagnostics::Readiness {
            settings_schema_version: 1,
            ready: true,
            engines: 1,
            local_index: false,
            reasons: Vec::new(),
            degraded: Vec::new(),
            engine_status: Vec::new(),
        };
        let limiter = crate::web::limiter::LimiterStats {
            enabled: true,
            allowed: 9,
            challenged: 1,
            blocked: 0,
            tracked: 2,
        };
        let engines = vec![crate::engine::state::EngineSnapshot {
            engine: "example".to_string(),
            stats: crate::engine::state::EngineStats {
                requests: 10,
                results: 20,
                errors: 2,
                timeouts: 1,
                http_errors: 1,
                total_time: 1.5,
                latency_ewma: 0.15,
            },
            consecutive_failures: 2,
            suspended: true,
            suspended_for: 60.0,
            suspension_reason: Some("timeout".to_string()),
            resting: false,
            resting_for: 0.0,
            circuit: crate::engine::state::CircuitState::Open,
            circuit_open_for: 17.25,
            circuit_failure_ratio: 0.75,
            circuit_samples: 8,
        }];
        (metrics, cache, readiness, limiter, engines)
    }

    /// Series added with the engine-health block. Stripping them leaves
    /// exactly the exposition the endpoint produced before that block.
    const ADDED_SERIES: [&str; 6] = [
        "searxng_engines_circuit_state",
        "searxng_engines_circuit_failure_ratio",
        "searxng_engines_circuit_samples",
        "searxng_engines_circuit_open_seconds",
        "searxng_engines_suspended_seconds",
        "searxng_engines_consecutive_failures",
    ];

    fn existing_series(exposition: &str) -> String {
        let mut kept = String::new();
        for line in exposition.lines() {
            let name = line
                .strip_prefix("# HELP ")
                .or_else(|| line.strip_prefix("# TYPE "))
                .and_then(|rest| rest.split(' ').next())
                .or_else(|| line.split(['{', ' ']).next());
            if !name.is_some_and(|name| ADDED_SERIES.contains(&name)) {
                kept.push_str(line);
                kept.push('\n');
            }
        }
        kept
    }

    /// The exposition the endpoint produced before the engine-health block,
    /// byte for byte. The test below strips the added series first, so a new
    /// line is allowed but any change to an existing line is not.
    const EXISTING_EXPOSITION: &str = r#"# HELP searxng_search_requests_total Number of searches served
# TYPE searxng_search_requests_total counter
searxng_search_requests_total 7
# HELP searxng_search_results_total Number of results returned to clients
# TYPE searxng_search_results_total counter
searxng_search_results_total 40
# HELP searxng_uptime_seconds Process uptime
# TYPE searxng_uptime_seconds gauge
searxng_uptime_seconds 12.500
# HELP searxng_search_duration_seconds_sum Total time spent inside searches
# TYPE searxng_search_duration_seconds_sum counter
searxng_search_duration_seconds_sum 2.500000
# HELP searxng_search_duration_seconds_count Searches that contributed to the sum
# TYPE searxng_search_duration_seconds_count counter
searxng_search_duration_seconds_count 7
# HELP searxng_search_duration_seconds_bucket Search duration histogram (le = seconds)
# TYPE searxng_search_duration_seconds_bucket histogram
searxng_search_duration_seconds_bucket{le="0.05"} 0
searxng_search_duration_seconds_bucket{le="0.1"} 1
searxng_search_duration_seconds_bucket{le="0.25"} 2
searxng_search_duration_seconds_bucket{le="0.5"} 4
searxng_search_duration_seconds_bucket{le="1"} 6
searxng_search_duration_seconds_bucket{le="2.5"} 7
searxng_search_duration_seconds_bucket{le="5"} 7
searxng_search_duration_seconds_bucket{le="10"} 7
searxng_search_duration_seconds_bucket{le="30"} 7
searxng_search_duration_seconds_bucket{le="+Inf"} 7
# HELP searxng_cache_hit_total Number of cache hits
# TYPE searxng_cache_hit_total counter
searxng_cache_hit_total 3
# HELP searxng_cache_miss_total Number of cache misses
# TYPE searxng_cache_miss_total counter
searxng_cache_miss_total 4
# HELP searxng_cache_entries Cached responses
# TYPE searxng_cache_entries gauge
searxng_cache_entries 2
# HELP searxng_cache_error_total Cache backend errors (decode or transport)
# TYPE searxng_cache_error_total counter
searxng_cache_error_total 1
# HELP searxng_cache_bytes Bytes held by the in-memory cache
# TYPE searxng_cache_bytes gauge
searxng_cache_bytes 1024
# HELP searxng_ready 1 when a search source (engine or local index) is configured
# TYPE searxng_ready gauge
searxng_ready 1
# HELP searxng_engines_configured Engines built from the configuration
# TYPE searxng_engines_configured gauge
searxng_engines_configured 1
# HELP searxng_local_index 1 when a configured local index is open
# TYPE searxng_local_index gauge
searxng_local_index 0
# HELP searxng_limiter_requests_total Requests seen by the limiter, by verdict
# TYPE searxng_limiter_requests_total counter
searxng_limiter_requests_total{verdict="allowed"} 9
searxng_limiter_requests_total{verdict="challenged"} 1
searxng_limiter_requests_total{verdict="blocked"} 0
# HELP searxng_limiter_tracked Clients currently tracked by the limiter
# TYPE searxng_limiter_tracked gauge
searxng_limiter_tracked 2
# HELP searxng_http_responses_total HTTP responses by status class
# TYPE searxng_http_responses_total counter
searxng_http_responses_total{status="2xx"} 5
searxng_http_responses_total{status="3xx"} 0
searxng_http_responses_total{status="4xx"} 1
searxng_http_responses_total{status="5xx"} 0
# HELP searxng_engines_request_count_total Requests sent to an engine
# TYPE searxng_engines_request_count_total counter
# HELP searxng_engines_result_count_total Results returned by an engine
# TYPE searxng_engines_result_count_total counter
# HELP searxng_engines_error_count_total Errors reported by an engine
# TYPE searxng_engines_error_count_total counter
# HELP searxng_engines_response_time_total_seconds Time spent waiting for an engine
# TYPE searxng_engines_response_time_total_seconds counter
# HELP searxng_engines_reliability_total Share of successful requests
# TYPE searxng_engines_reliability_total gauge
# HELP searxng_engines_suspended Whether the engine is currently suspended
# TYPE searxng_engines_suspended gauge
# HELP searxng_engines_resting Whether the engine is resting due to repeated empty results
# TYPE searxng_engines_resting gauge
# HELP searxng_engines_resting_seconds Remaining rest time in seconds
# TYPE searxng_engines_resting_seconds gauge
searxng_engines_request_count_total{engine="example"} 10
searxng_engines_result_count_total{engine="example"} 20
searxng_engines_error_count_total{engine="example"} 2
searxng_engines_response_time_total_seconds{engine="example"} 1.500000
searxng_engines_reliability_total{engine="example"} 0.800000
searxng_engines_suspended{engine="example"} 1
searxng_engines_resting{engine="example"} 0
searxng_engines_resting_seconds{engine="example"} 0.000
# EOF
"#;

    #[test]
    fn the_existing_exposition_is_byte_for_byte_unchanged() {
        let (metrics, cache, readiness, limiter, engines) = exposition_fixture();
        let rendered = render_prometheus(&metrics, &cache, &readiness, &limiter, &engines);
        assert_eq!(existing_series(&rendered), EXISTING_EXPOSITION);
    }

    #[test]
    fn engine_health_gauges_report_the_circuit_and_suspension() {
        let (metrics, cache, readiness, limiter, engines) = exposition_fixture();
        let rendered = render_prometheus(&metrics, &cache, &readiness, &limiter, &engines);
        for (state, value) in [("closed", 0), ("half-open", 0), ("open", 1)] {
            assert!(
                rendered.contains(&format!(
                    "searxng_engines_circuit_state{{engine=\"example\",state=\"{state}\"}} {value}\n"
                )),
                "the {state} phase is exported:\n{rendered}"
            );
        }
        assert!(
            rendered
                .contains("searxng_engines_circuit_failure_ratio{engine=\"example\"} 0.750000\n")
        );
        assert!(rendered.contains("searxng_engines_circuit_samples{engine=\"example\"} 8\n"));
        assert!(
            rendered.contains("searxng_engines_circuit_open_seconds{engine=\"example\"} 17.250\n")
        );
        assert!(
            rendered.contains("searxng_engines_suspended_seconds{engine=\"example\"} 60.000\n")
        );
        assert!(rendered.contains("searxng_engines_consecutive_failures{engine=\"example\"} 2\n"));
    }
}
