//! GitHub engine, ported from `searx/engines/github.py`.

use std::sync::Arc;

use reqwest::header::{AUTHORIZATION, HeaderValue};

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["it", "repositories"],
    shortcut: "gh",
    paging: true,
    time_range_support: true,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 4.0,
};

const SEARCH_URL: &str = "https://api.github.com/search/repositories";
const PAGE_SIZE: u32 = 30;
/// Search serves only the first 1,000 matches.
const MAX_PAGE: u32 = 1000 / PAGE_SIZE + 1;

/// GitHub repository search.
pub struct GitHub {
    meta: EngineMeta,
    authorization: Option<HeaderValue>,
}

impl GitHub {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let authorization = super::optional_key(config, "GITHUB_TOKEN")
            .map(|token| super::secret_header(&config.engine, &format!("Bearer {token}")))
            .transpose()?;
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            authorization,
        }))
    }
}

pub(crate) fn valid_repository(owner: &str, repo: &str) -> bool {
    (1..=39).contains(&owner.len())
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && !owner.contains("--")
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && (1..=100).contains(&repo.len())
        && !matches!(repo, "." | "..")
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub(crate) fn clone_root(owner: &str, repo: &str) -> bool {
    repo.strip_suffix(".git").is_some_and(|name| {
        !name.to_ascii_lowercase().ends_with(".git")
            && !matches!(
                owner.to_ascii_lowercase().as_str(),
                "topics"
                    | "orgs"
                    | "users"
                    | "collections"
                    | "marketplace"
                    | "features"
                    | "settings"
                    | "sponsors"
            )
            && valid_repository(owner, name)
    })
}

fn repository_query(text: &str) -> Option<String> {
    const TOPICS: &[&str] = &[
        "rust",
        "python",
        "go",
        "js",
        "ts",
        "node",
        "java",
        "c",
        "cpp",
        "web",
        "http",
        "json",
        "sql",
        "api",
        "cli",
        "async",
        "test",
        "learn",
        "awesome",
        "docker",
        "linux",
        "react",
        "tutorial",
        "guide",
        "docs",
        "best",
        "open",
        "free",
        "new",
        "javascript",
        "typescript",
        "golang",
        "ruby",
        "php",
        "swift",
        "kotlin",
        "android",
        "ai",
        "machine",
        "deep",
        "data",
        "code",
        "git",
        "github",
        "windows",
        "macos",
        "vue",
        "html",
        "css",
    ];
    let mut words = text.split_whitespace();
    let first = words.next()?;
    let (owner, repo) = match words.next() {
        None => first.split_once('/')?,
        Some(second)
            if words.next().is_none()
                && !second.starts_with('-')
                && !TOPICS.contains(&first.to_ascii_lowercase().as_str()) =>
        {
            (first, second)
        }
        _ => return None,
    };
    valid_repository(owner, repo).then(|| format!("{owner}/{repo} in:name"))
}

impl Engine for GitHub {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        // With a time range, recently pushed repositories are searched for
        // instead of the most starred ones.
        let text = query.query_text();
        let mut text = repository_query(&text).unwrap_or(text);
        let mut sort = "stars";
        if let Some(since) = crate::query::TimeRange::since(query.time_range) {
            text = format!("{text} pushed:>{}", since.format("%Y-%m-%d"));
            sort = "updated";
        }
        if self.authorization.is_some() && !text.split_whitespace().any(|t| t == "is:public") {
            // Prevent ambient tokens from surfacing private repositories on shared instances.
            text = format!("{text} is:public");
        }
        let pairs: Vec<(&str, String)> = vec![
            ("q", text),
            ("sort", sort.to_string()),
            ("order", "desc".to_string()),
            // No explicit page size upstream, so the API default applies.
            ("per_page", PAGE_SIZE.to_string()),
            ("page", pageno.clamp(1, MAX_PAGE).to_string()),
        ];
        let mut request = EngineRequest::get(format!("{SEARCH_URL}?{}", query_string(&pairs)))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(authorization) = &self.authorization {
            request.headers.insert(AUTHORIZATION, authorization.clone());
        }
        Ok(request)
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        let json = response.json()?;
        if let Some(message) = json.get("message").and_then(|value| value.as_str()) {
            if json.get("items").is_none() {
                return Err(EngineError::Message(format!("github api: {message}")));
            }
        }
        let items = match json_path(&json, "items").and_then(|value| value.as_array()) {
            Some(items) => items,
            None => return Ok(Vec::new()),
        };
        let mut results = Vec::new();
        for item in items {
            if item
                .get("private")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let full_name = json_str(item, "full_name");
            let url = json_str(item, "html_url");
            if full_name.is_empty() || url.is_empty() {
                continue;
            }
            let stars = json_str(item, "stargazers_count");
            let language = json_str(item, "language");
            let license = json_str(item, "license.spdx_id");
            let description = json_str(item, "description");
            let forks = json_str(item, "forks_count");
            let topics = item
                .get("topics")
                .and_then(serde_json::Value::as_array)
                .map(|topics| {
                    topics
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let mut content = Vec::new();
            if !description.is_empty() {
                content.push(description);
            }
            if !language.is_empty() {
                content.push(format!("Language: {language}"));
            }
            if !stars.is_empty() {
                content.push(format!("{stars} stars"));
            }
            let license = if license.eq_ignore_ascii_case("NOASSERTION")
                || license.eq_ignore_ascii_case("NONE")
            {
                String::new()
            } else {
                license
            };
            if !license.is_empty() {
                content.push(format!("License: {license}"));
            }
            results.push(
                ResultBuilder::new(url, full_name)
                    .content(content.join(" | "))
                    .published_date(json_str(item, "updated_at"))
                    .metadata("license", license)
                    .metadata("stars", stars)
                    .metadata("forks", forks)
                    .metadata("topics", topics)
                    .metadata("language", language)
                    .build(),
            );
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineRegistry;

    fn request_query(text: &str) -> String {
        let config = EngineConfig::new("github", "github", "gh", &["it"]);
        let engine = GitHub::from_config(&config).unwrap();
        let query = Query::parse(text, &EngineRegistry::default(), &[]);
        let request = engine.build_request(&query, 1).unwrap();
        url::Url::parse(&request.url)
            .unwrap()
            .query_pairs()
            .find(|(key, _)| key == "q")
            .unwrap()
            .1
            .into_owned()
    }

    #[test]
    fn pages_and_sends_a_sensitive_token() {
        let mut config = EngineConfig::new("github", "github", "gh", &["it"]);
        config.api_key = Some("token".into());
        let engine = GitHub::from_config(&config).unwrap();
        assert!(engine.meta().paging);
        let query = Query::parse("tokio", &EngineRegistry::default(), &[]);
        let request = engine.build_request(&query, 2).unwrap();
        assert!(
            request.url.ends_with("&per_page=30&page=2"),
            "{}",
            request.url
        );
        assert_eq!(request.headers[AUTHORIZATION], "Bearer token");
        assert!(request.headers[AUTHORIZATION].is_sensitive());
        let request = engine.build_request(&query, u32::MAX).unwrap();
        assert!(request.url.ends_with("&page=34"));
    }

    #[test]
    fn keeps_forks_and_topics() {
        let body = serde_json::json!({"items": [{"full_name": "a/b",
            "html_url": "https://github.com/a/b", "forks_count": 3, "license": {"spdx_id": "MIT"}, "topics": ["cli", "rust"]}]});
        let response = EngineResponse::new(200, SEARCH_URL, body.to_string().into_bytes());
        let config = EngineConfig::new("github", "github", "gh", &["it"]);
        let engine = GitHub::from_config(&config).unwrap();
        let query = Query::parse("b", &EngineRegistry::default(), &[]);
        let items = engine.parse(&response, &query).unwrap();
        let [EngineItem::Result(result)] = items.as_slice() else {
            panic!("expected one repository");
        };
        assert_eq!(result.metadata["license"], "MIT");
        assert_eq!(result.metadata["forks"], "3");
        assert_eq!(result.metadata["topics"], "cli, rust");
    }

    #[test]
    fn authenticated_search_restricts_to_public_and_skips_private_items() {
        let mut config = EngineConfig::new("github", "github", "gh", &["it"]);
        config.api_key = Some("token".into());
        let engine = GitHub::from_config(&config).unwrap();
        let query = Query::parse("tokio", &EngineRegistry::default(), &[]);
        let request = engine.build_request(&query, 1).unwrap();
        let parsed = url::Url::parse(&request.url).unwrap();
        let q = parsed
            .query_pairs()
            .find(|(k, _)| k == "q")
            .map(|(_, v)| v.into_owned())
            .unwrap();
        assert!(q.contains("is:public"), "{q}");

        let body = serde_json::json!({"items": [
            {"full_name": "org/secret", "html_url": "https://github.com/org/secret", "private": true},
            {"full_name": "org/public", "html_url": "https://github.com/org/public", "private": false}
        ]});
        let response = EngineResponse::new(200, SEARCH_URL, body.to_string().into_bytes());
        let items = engine.parse(&response, &query).unwrap();
        assert_eq!(items.len(), 1);
        let EngineItem::Result(result) = &items[0] else {
            panic!("expected repository result");
        };
        assert_eq!(result.title, "org/public");
    }

    #[test]
    fn routed_repository_names_use_name_search() {
        for (query, expected) in [
            ("burntsushi ripgrep github", "burntsushi/ripgrep in:name"),
            ("rust-lang rust github", "rust-lang/rust in:name"),
            ("tokio-rs tokio github", "tokio-rs/tokio in:name"),
            ("tokio-rs/tokio github", "tokio-rs/tokio in:name"),
            ("Rust/foo_bar.js github", "Rust/foo_bar.js in:name"),
        ] {
            // Site routing removes the engine name before building the request.
            assert_eq!(
                request_query(query.strip_suffix(" github").unwrap()),
                expected
            );
        }
    }

    #[test]
    fn topics_qualifiers_and_invalid_names_stay_literal() {
        for text in [
            "rust async",
            "Python cli",
            "machine learning",
            "user:org project",
            "org/repo in:name",
            "language:rust cli",
            "a/b/c",
            "bad_owner name",
            "some three words",
            "foo --help",
            "foo 日本語",
        ] {
            assert_eq!(request_query(text), text);
        }
    }
}
