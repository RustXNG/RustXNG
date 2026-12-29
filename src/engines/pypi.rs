//! PyPI engine, ported from `searx/engines/pypi.py`.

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
    shortcut: "pypi",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 4.0,
};

const BASE_URL: &str = "https://pypi.org";

fn package_token(name: &str) -> bool {
    (2..=64).contains(&name.len())
        && name.bytes().any(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn parse_package(response: &EngineResponse) -> Result<Vec<EngineItem>, EngineError> {
    let json = response.json()?;
    let info = &json["info"];
    let name = info["name"]
        .as_str()
        .filter(|name| package_token(name))
        .ok_or_else(|| EngineError::Parse("invalid PyPI package name".into()))?;
    let url = info["project_url"]
        .as_str()
        .filter(|url| is_http_url(url))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{BASE_URL}/project/{name}/"));
    let links = &info["project_urls"];
    let homepage = [
        &info["home_page"],
        &links["Homepage"],
        &links["Home"],
        &links["Source"],
        &links["Source Code"],
        &links["Repository"],
        &links["Documentation"],
    ]
    .into_iter()
    .filter_map(|value| value.as_str())
    .find(|url| is_http_url(url))
    .unwrap_or_default();
    Ok(vec![
        ResultBuilder::new(url, name)
            .content(json_str(info, "summary"))
            .template(Template::Packages)
            .metadata("package_name", name)
            .metadata("version", json_str(info, "version"))
            .metadata("homepage", homepage)
            .build(),
    ])
}

/// PyPI package lookup and HTML search.
pub struct PyPi {
    meta: EngineMeta,
}

impl PyPi {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

impl Engine for PyPi {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let text = query.query_text();
        let package = text.trim();
        if pageno == 1 && package_token(package) {
            return Ok(
                EngineRequest::get(format!("{BASE_URL}/pypi/{package}/json"))
                    .header("Accept", "application/json"),
            );
        }
        let pairs = [("q", text), ("page", pageno.to_string())];
        Ok(EngineRequest::get(format!(
            "{BASE_URL}/search/?{}",
            query_string(&pairs)
        )))
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        if response.body.trim_ascii_start().starts_with(b"{") {
            return parse_package(response);
        }
        let html = response.html()?;
        let mut results = Vec::new();
        for element in select_elements(&html, "a.package-snippet")? {
            let Some(href) = attr(element, "href") else {
                continue;
            };
            let name = text_of(element, "span.package-snippet__name")
                .or_else(|| text_of(element, "h3 span"))
                .unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let url = absolute_url(&href, BASE_URL)
                .unwrap_or_else(|| format!("{BASE_URL}/project/{name}/"));
            let content = text_of(element, "p.package-snippet__description").unwrap_or_default();
            results.push(
                ResultBuilder::new(url, name.clone())
                    .content(content)
                    .template(Template::Packages)
                    .metadata("package_name", name)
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

    fn engine() -> Arc<PyPi> {
        PyPi::from_config(&EngineConfig::new("pypi", "pypi", "pypi", &["packages"])).unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &EngineRegistry::default(), &[])
    }

    #[test]
    fn only_first_page_package_tokens_use_json() {
        let request = |text: &str, page| engine().build_request(&query(text), page).unwrap();
        for name in ["ab", "Demo_Pkg-v2.0", &"a".repeat(64)] {
            let req = request(name, 1);
            assert_eq!(req.url, format!("{BASE_URL}/pypi/{name}/json"));
            assert_eq!(req.headers["accept"], "application/json");
        }
        for name in [
            "x",
            "..",
            "../abc",
            "café",
            "foo/bar",
            "pkg?x",
            &"a".repeat(65),
        ] {
            assert!(
                request(name, 1)
                    .url
                    .starts_with("https://pypi.org/search/?"),
                "{name}"
            );
        }
        assert_eq!(
            request("http client", 1).url,
            "https://pypi.org/search/?q=http%20client&page=1"
        );
        assert_eq!(
            request("requests", 2).url,
            "https://pypi.org/search/?q=requests&page=2"
        );
    }

    #[test]
    fn parses_json_metadata_and_safe_fallbacks() {
        let parse = |body: &str| {
            engine().parse(
                &EngineResponse::new(200, BASE_URL, body.as_bytes().to_vec()),
                &query("demo"),
            )
        };
        let items = parse(
            r#"  {"info":{"name":"Demo","version":"1.2","summary":"Example",
            "project_url":"https://pypi.org/project/demo/","home_page":"https://demo.example/",
            "project_urls":{"Homepage":"https://other.example/"}}}"#,
        )
        .unwrap();
        let [EngineItem::Result(item)] = items.as_slice() else {
            panic!("expected one package")
        };
        assert_eq!(item.title, "Demo");
        assert_eq!(item.url, "https://pypi.org/project/demo/");
        assert_eq!(item.content, "Example");
        assert_eq!(item.template, Template::Packages);
        assert_eq!(item.metadata["package_name"], "Demo");
        assert_eq!(item.metadata["version"], "1.2");
        assert_eq!(item.metadata["homepage"], "https://demo.example/");

        let items = parse(
            r#"{"info":{"name":"Demo","project_url":"javascript:bad","home_page":null,
            "project_urls":{"Homepage":"https://other.example/"}}}"#,
        )
        .unwrap();
        let [EngineItem::Result(item)] = items.as_slice() else {
            panic!("expected one package")
        };
        assert_eq!(item.url, "https://pypi.org/project/Demo/");
        assert_eq!(item.metadata["homepage"], "https://other.example/");
        for invalid in ["{", "{}", r#"{"info":{"name":"../bad"}}"#] {
            assert!(matches!(parse(invalid), Err(EngineError::Parse(_))));
        }
    }

    #[test]
    fn parses_html_search_results() {
        let body = br#"<a class="package-snippet" href="/project/requests/">
            <span class="package-snippet__name">requests</span>
            <p class="package-snippet__description">HTTP client</p></a>"#;
        let response = EngineResponse::new(200, BASE_URL, body.to_vec());
        let items = engine().parse(&response, &query("http client")).unwrap();
        let [EngineItem::Result(item)] = items.as_slice() else {
            panic!("expected one package")
        };
        assert_eq!(item.url, "https://pypi.org/project/requests/");
        assert_eq!(item.metadata["package_name"], "requests");
        assert_eq!(item.content, "HTTP client");
        assert_eq!(item.template, Template::Packages);
    }
}
