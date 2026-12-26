//! NuGet package search, through the v3 search query service.
// engine-id: nuget

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::results::Template;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["it", "packages"],
    shortcut: "nu",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 4.0,
};

/// The primary `SearchQueryService` address listed by nuget.org's service index.
const SEARCH_URL: &str = "https://azuresearch-usnc.nuget.org/query";
const PAGE_URL: &str = "https://www.nuget.org/packages/";
const PAGE_SIZE: u32 = 10;
/// nuget.org rejects a larger `skip`.
const MAX_SKIP: u32 = 3000;

/// NuGet package search.
pub struct NuGet {
    meta: EngineMeta,
}

impl NuGet {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

/// Fields such as `authors` are a string or a list of strings.
fn joined(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(values)) => values
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

/// Summarizes NuGet's `deprecation` object when present.
fn deprecation_summary(deprecation: &serde_json::Value) -> String {
    let mut parts = Vec::new();
    let reasons = joined(deprecation.get("reasons"));
    if !reasons.is_empty() {
        parts.push(reasons);
    }
    let message = json_str(deprecation, "message");
    if !message.is_empty() {
        parts.push(message);
    }
    let alt = json_str(deprecation, "alternatePackage.id");
    if !alt.is_empty() {
        parts.push(format!("use {alt}"));
    }
    if parts.is_empty() {
        "deprecated".to_string()
    } else {
        parts.join(": ")
    }
}

impl Engine for NuGet {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let skip = (pageno.max(1) - 1).saturating_mul(PAGE_SIZE).min(MAX_SKIP);
        let pairs: Vec<(&str, String)> = vec![
            ("q", query.query_text()),
            ("take", PAGE_SIZE.to_string()),
            ("skip", skip.to_string()),
            // Without this, packages with SemVer 2.0.0 versions are omitted.
            ("semVerLevel", "2.0.0".to_string()),
        ];
        Ok(
            EngineRequest::get(format!("{SEARCH_URL}?{}", query_string(&pairs)))
                .header("Accept", "application/json"),
        )
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        super::check_status(response, "NuGet")?;
        let json = response.json()?;
        let Some(items) = json.get("data").and_then(serde_json::Value::as_array) else {
            return Ok(Vec::new());
        };
        let mut active = Vec::new();
        let mut deprecated = Vec::new();
        for item in items {
            let id = json_str(item, "id");
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            {
                continue;
            }
            let version = json_str(item, "version");
            let downloads = json_str(item, "totalDownloads");
            let deprecation = item.get("deprecation").filter(|v| !v.is_null());
            let mut content = Vec::new();
            let description = json_str(item, "description");
            if !description.is_empty() {
                content.push(description);
            }
            if deprecation.is_some() {
                content.push("deprecated".to_string());
            }
            if !version.is_empty() {
                content.push(format!("version {version}"));
            }
            if !downloads.is_empty() {
                content.push(format!("{downloads} downloads"));
            }
            let project = json_str(item, "projectUrl");
            let license = json_str(item, "licenseUrl");
            let built = ResultBuilder::new(format!("{PAGE_URL}{id}"), id.clone())
                .content(content.join(" | "))
                .template(Template::Packages)
                .author(joined(item.get("authors")))
                .metadata("package_name", id)
                .metadata("version", version)
                .metadata("downloads", downloads)
                .metadata(
                    "deprecated",
                    if deprecation.is_some() { "true" } else { "" },
                )
                .metadata(
                    "deprecation",
                    deprecation.map(deprecation_summary).unwrap_or_default(),
                )
                .metadata(
                    "homepage",
                    if is_http_url(&project) {
                        project
                    } else {
                        String::new()
                    },
                )
                .metadata(
                    "license_url",
                    if is_http_url(&license) {
                        license
                    } else {
                        String::new()
                    },
                )
                .metadata("tags", joined(item.get("tags")))
                .build();
            if deprecation.is_some() {
                deprecated.push(built);
            } else {
                active.push(built);
            }
        }
        // Keep non-deprecated packages above deprecated ones while preserving relative order.
        active.extend(deprecated);
        Ok(active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineRegistry;

    fn engine() -> Arc<NuGet> {
        NuGet::from_config(&EngineConfig::new("nuget", "nuget", "nu", &["it"])).unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &EngineRegistry::default(), &[])
    }

    #[test]
    fn pages_the_search_service() {
        let request = engine().build_request(&query("json net"), 3).unwrap();
        assert_eq!(
            request.url,
            "https://azuresearch-usnc.nuget.org/query?q=json%20net&take=10&skip=20&semVerLevel=2.0.0"
        );
        let request = engine().build_request(&query("x"), u32::MAX).unwrap();
        assert!(request.url.contains("skip=3000"));
    }

    #[test]
    fn parses_packages_with_either_author_shape() {
        let body = r#"{"totalHits":3,"data":[
          {"id":"Newtonsoft.Json","version":"13.0.3","description":"JSON framework",
           "authors":["James Newton-King"],"totalDownloads":100,
           "projectUrl":"https://www.newtonsoft.com/json","tags":["json"]},
          {"id":"Old.Pkg","version":"1.0.0","authors":"someone",
           "deprecation":{"reasons":["Legacy"]},"projectUrl":"javascript:alert(1)"},
          {"id":"bad id"}
        ]}"#;
        let response = EngineResponse::new(200, SEARCH_URL, body.as_bytes().to_vec());
        let items = engine().parse(&response, &query("json")).unwrap();
        let [EngineItem::Result(first), EngineItem::Result(second)] = items.as_slice() else {
            panic!("expected two packages");
        };
        assert_eq!(first.url, "https://www.nuget.org/packages/Newtonsoft.Json");
        assert_eq!(
            first.content,
            "JSON framework | version 13.0.3 | 100 downloads"
        );
        assert_eq!(first.author.as_deref(), Some("James Newton-King"));
        assert_eq!(
            first.metadata["homepage"],
            "https://www.newtonsoft.com/json"
        );
        assert_eq!(second.author.as_deref(), Some("someone"));
        assert_eq!(second.content, "deprecated | version 1.0.0");
        assert_eq!(second.metadata["deprecated"], "true");
        assert_eq!(second.metadata["deprecation"], "Legacy");
        assert!(!second.metadata.contains_key("homepage"));
    }

    #[test]
    fn deprecated_packages_are_demoted_preserving_relative_order_and_metadata() {
        let body = r#"{"totalHits":4,"data":[
          {"id":"Old.First","version":"1.0.0","deprecation":{
            "reasons":["Legacy","CriticalBugs"],
            "message":"Unmaintained",
            "alternatePackage":{"id":"New.First","range":"[2.0.0, )"}
          }},
          {"id":"Active.First","version":"2.0.0"},
          {"id":"Old.Second","version":"1.1.0","deprecation":{}},
          {"id":"Active.Second","version":"3.0.0"}
        ]}"#;
        let response = EngineResponse::new(200, SEARCH_URL, body.as_bytes().to_vec());
        let items = engine().parse(&response, &query("first")).unwrap();
        let names: Vec<_> = items
            .iter()
            .map(|item| match item {
                EngineItem::Result(r) => r.title.as_str(),
                _ => panic!("expected result"),
            })
            .collect();
        assert_eq!(
            names,
            ["Active.First", "Active.Second", "Old.First", "Old.Second"]
        );
        let EngineItem::Result(active) = &items[0] else {
            panic!();
        };
        assert!(!active.metadata.contains_key("deprecated"));
        let EngineItem::Result(old_first) = &items[2] else {
            panic!();
        };
        assert_eq!(old_first.metadata["deprecated"], "true");
        assert_eq!(
            old_first.metadata["deprecation"],
            "Legacy, CriticalBugs: Unmaintained: use New.First"
        );
        let EngineItem::Result(old_second) = &items[3] else {
            panic!();
        };
        assert_eq!(old_second.metadata["deprecated"], "true");
        assert_eq!(old_second.metadata["deprecation"], "deprecated");
    }

    #[test]
    fn rate_limits_are_reported_before_parsing() {
        let limited = EngineResponse::new(429, SEARCH_URL, b"slow down".to_vec());
        assert!(matches!(
            engine().parse(&limited, &query("x")),
            Err(EngineError::TooManyRequests)
        ));
    }
}
