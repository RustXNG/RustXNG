//! OSV.dev vulnerability database, through its public JSON API.
//!
//! Only security questions reach the API: an advisory id fetches that record,
//! and a package named for its vulnerabilities queries the package.
// engine-id: osv

use std::sync::{Arc, LazyLock};

use regex::Regex;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["it", "packages", "general"],
    shortcut: "osv",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 4.0,
};

const API_URL: &str = "https://api.osv.dev/v1";
const PAGE_URL: &str = "https://osv.dev/vulnerability/";
const MAX_RESULTS: usize = 10;
const SNIPPET_CHARS: usize = 300;

static ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i-u)(?:^|(?u:[^A-Za-z0-9/._-]))(CVE-\d{4}-\d{4,7}|GHSA(?:-[23456789cfghjmpqrvwx]{4}){3}|",
        r"(?:RUSTSEC|OSV|MAL)-\d{4}-\d{1,7}|PYSEC-\d{4}-\d{1,6}|GO-\d{4}-\d{4,})",
        r"(?:$|(?u:[^A-Za-z0-9_-]))"
    ))
    .unwrap()
});

/// Query words for a package registry and the OSV ecosystem they name.
const ECOSYSTEMS: &[(&str, &str)] = &[
    ("cargo", "crates.io"),
    ("composer", "Packagist"),
    ("crate", "crates.io"),
    ("crates", "crates.io"),
    ("gem", "RubyGems"),
    ("go", "Go"),
    ("golang", "Go"),
    ("hex", "Hex"),
    ("maven", "Maven"),
    ("npm", "npm"),
    ("nuget", "NuGet"),
    ("packagist", "Packagist"),
    ("pip", "PyPI"),
    ("pub", "Pub"),
    ("pypi", "PyPI"),
    ("rubygems", "RubyGems"),
];

const SECURITY_WORDS: &[&str] = &[
    "advisories",
    "advisory",
    "cve",
    "cves",
    "vuln",
    "vulnerabilities",
    "vulnerability",
    "脆弱性",
    "보안",
    "취약점",
];

/// Words that may sit around a package name without naming another one.
const FILLER_WORDS: &[&str] = &[
    "a", "any", "for", "in", "known", "of", "package", "security", "the", "情報", "の", "의",
];

#[derive(Debug, PartialEq)]
enum Lookup {
    Id(String),
    Package {
        ecosystem: &'static str,
        name: String,
        version: Option<String>,
    },
}

/// The advisory or package a query asks about, when it asks about security.
fn lookup(text: &str) -> Option<Lookup> {
    if let Some(found) = ID.captures(text) {
        let id = &found[1];
        // GHSA ids are lowercase after the prefix; every other id is uppercase.
        return Some(Lookup::Id(
            if id.len() > 4 && id[..4].eq_ignore_ascii_case("GHSA") {
                format!("GHSA{}", id[4..].to_ascii_lowercase())
            } else {
                id.to_ascii_uppercase()
            },
        ));
    }
    package_lookup(text)
}

fn ecosystem(word: &str) -> Option<&'static str> {
    ECOSYSTEMS
        .iter()
        .find(|(alias, _)| word.eq_ignore_ascii_case(alias))
        .map(|&(_, name)| name)
}

fn is_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@_.-/:".contains(&b))
}

/// Splits "name@1.2.3", keeping the leading "@" of an npm scope.
fn split_version(token: &str) -> (&str, Option<&str>) {
    match token.rfind('@') {
        Some(at) if at > 0 => {
            let version = &token[at + 1..];
            let pinned = version.starts_with(|c: char| c.is_ascii_digit() || c == 'v');
            (&token[..at], pinned.then_some(version))
        }
        _ => (token, None),
    }
}

/// "npm:lodash@4.17.20", "pypi:jinja2 vulnerabilities" or "lodash npm cve".
fn package_lookup(text: &str) -> Option<Lookup> {
    let mut security = false;
    let mut prefixed = None;
    let mut named = None;
    let mut rest = Vec::new();
    for word in text.split_whitespace() {
        let word = word.trim_matches(|c: char| ",.?!()\"'、。？".contains(c));
        // Japanese and Korean often attach possessive/security suffixes directly to the package.
        let word = ["の脆弱性", "脆弱性", "의취약점", "취약점", "의보안", "보안"]
            .into_iter()
            .find_map(|suffix| word.find(suffix))
            .map(|at| {
                security = true;
                &word[..at]
            })
            .unwrap_or(word);
        let word = word
            .strip_suffix('의')
            .or_else(|| word.strip_suffix('の'))
            .unwrap_or(word);
        let lower = word.to_lowercase();
        if word.is_empty() || FILLER_WORDS.contains(&lower.as_str()) {
            security |= lower == "security";
        } else if SECURITY_WORDS.contains(&lower.as_str()) {
            security = true;
        } else if let Some((prefix, name)) = word.split_once(':')
            && let Some(found) = ecosystem(prefix)
            && !name.is_empty()
        {
            if prefixed.is_some() {
                return None;
            }
            prefixed = Some((found, name));
        } else if let Some(found) = ecosystem(word) {
            if named.is_some() {
                return None;
            }
            named = Some(found);
        } else {
            rest.push(word);
        }
    }
    let (ecosystem, token) = match (prefixed, named, rest.as_slice()) {
        (Some(found), None, []) => found,
        (None, Some(found), [token]) => (found, *token),
        _ => return None,
    };
    let (name, version) = split_version(token);
    if !is_package_name(name) || !(security || version.is_some()) {
        return None;
    }
    Some(Lookup::Package {
        ecosystem,
        name: name.to_owned(),
        version: version.map(|v| v.trim_start_matches('v').to_owned()),
    })
}

/// The OSV.dev API.
pub struct Osv {
    meta: EngineMeta,
}

impl Osv {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

/// "crates.io time: fixed in 0.2.23" for each affected package.
fn affected(record: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let entries = record.get("affected").and_then(serde_json::Value::as_array);
    for entry in entries.into_iter().flatten() {
        let name = json_str(entry, "package.name");
        if name.is_empty() {
            continue;
        }
        let mut fixed: Vec<String> = Vec::new();
        let ranges = entry.get("ranges").and_then(serde_json::Value::as_array);
        for range in ranges.into_iter().flatten() {
            // Git ranges name commits, which say nothing to a package user.
            if json_str(range, "type") == "GIT" {
                continue;
            }
            let events = range.get("events").and_then(serde_json::Value::as_array);
            for event in events.into_iter().flatten() {
                let version = json_str(event, "fixed");
                if !version.is_empty() && !fixed.contains(&version) {
                    fixed.push(version);
                }
            }
        }
        let mut line = format!("{} {name}", json_str(entry, "package.ecosystem"));
        if !fixed.is_empty() {
            line = format!("{line}: fixed in {}", fixed.join(", "));
        }
        if !out.contains(&line) {
            out.push(line);
        }
    }
    out
}

fn result(record: &serde_json::Value) -> Option<EngineItem> {
    let id = json_str(record, "id");
    // Withdrawn records are retractions, not findings.
    if id.is_empty()
        || record.get("withdrawn").is_some_and(|v| !v.is_null())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
    {
        return None;
    }
    let summary = json_str(record, "summary");
    let details = json_str(record, "details");
    let title = if summary.is_empty() {
        id.clone()
    } else {
        format!("{id}: {summary}")
    };
    let mut packages = affected(record);
    packages.truncate(3);
    let mut content = packages.join("; ");
    if !details.is_empty() {
        let excerpt: String = details.chars().take(SNIPPET_CHARS).collect();
        if !content.is_empty() {
            content.push_str(" — ");
        }
        content.push_str(&excerpt);
    }
    let aliases = record
        .get("aliases")
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    Some(
        ResultBuilder::new(format!("{PAGE_URL}{id}"), title)
            .content(content)
            .published_date(json_str(record, "published"))
            .metadata("aliases", aliases)
            .metadata("severity", json_str(record, "database_specific.severity"))
            .metadata("modified", json_str(record, "modified"))
            .build(),
    )
}

impl Engine for Osv {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn is_applicable(&self, query: &Query) -> bool {
        lookup(&query.query_text()).is_some()
    }

    /// An unknown id is an empty answer, not an engine failure.
    fn accepts_status(&self, status: u16) -> bool {
        status == 404
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let request = match lookup(&query.query_text()) {
            Some(Lookup::Id(id)) => EngineRequest::get(format!("{API_URL}/vulns/{}", encode(&id))),
            Some(Lookup::Package {
                ecosystem,
                name,
                version,
            }) => {
                let mut body =
                    serde_json::json!({"package": {"ecosystem": ecosystem, "name": name}});
                if let Some(version) = version {
                    body["version"] = version.into();
                }
                EngineRequest::post(format!("{API_URL}/query")).json_body(body)
            }
            None => {
                return Err(EngineError::Message(
                    "osv answers advisory and package vulnerability queries".into(),
                ));
            }
        };
        Ok(request.header("Accept", "application/json"))
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        if response.status == 404 {
            return Ok(Vec::new());
        }
        super::check_status(response, "OSV")?;
        let json = response.json()?;
        if let Some(records) = json.get("vulns").and_then(serde_json::Value::as_array) {
            let mut records: Vec<_> = records.iter().collect();
            // The API orders by id; readers want the newest advisories.
            records.sort_by_cached_key(|record| std::cmp::Reverse(json_str(record, "published")));
            return Ok(records
                .into_iter()
                .filter_map(result)
                .take(MAX_RESULTS)
                .collect());
        }
        Ok(result(&json).into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineRegistry, Method};

    fn engine() -> Arc<Osv> {
        Osv::from_config(&EngineConfig::new("osv", "osv", "osv", &["it"])).unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &EngineRegistry::default(), &[])
    }

    fn package(ecosystem: &'static str, name: &str, version: Option<&str>) -> Option<Lookup> {
        Some(Lookup::Package {
            ecosystem,
            name: name.into(),
            version: version.map(str::to_owned),
        })
    }

    #[test]
    fn recognizes_advisory_ids() {
        for (text, id) in [
            ("cve-2021-44228 log4j", "CVE-2021-44228"),
            ("ghsa-JFH8-C2JP-5V3Q", "GHSA-jfh8-c2jp-5v3q"),
            ("RUSTSEC-2021-0003について", "RUSTSEC-2021-0003"),
            ("(PYSEC-2021-19)", "PYSEC-2021-19"),
            ("GO-2023-1987", "GO-2023-1987"),
        ] {
            assert_eq!(lookup(text), Some(Lookup::Id(id.into())), "{text}");
        }
    }

    #[test]
    fn recognizes_package_security_questions() {
        assert_eq!(
            lookup("npm:lodash@4.17.20"),
            package("npm", "lodash", Some("4.17.20"))
        );
        assert_eq!(
            lookup("pypi:jinja2 vulnerabilities"),
            package("PyPI", "jinja2", None)
        );
        assert_eq!(lookup("lodash npm cve"), package("npm", "lodash", None));
        assert_eq!(
            lookup("known security advisory for gem rails@v7.0.0"),
            package("RubyGems", "rails", Some("7.0.0"))
        );
        assert_eq!(
            lookup("npm:@babel/core 脆弱性"),
            package("npm", "@babel/core", None)
        );
        assert_eq!(
            lookup("crate tokioの脆弱性"),
            package("crates.io", "tokio", None)
        );
        assert_eq!(
            lookup("npm lodash의 취약점"),
            package("npm", "lodash", None)
        );
        assert_eq!(
            lookup("pypi:django 취약점"),
            package("PyPI", "django", None)
        );
        assert_eq!(lookup("npm lodash의 보안"), package("npm", "lodash", None));
        assert_eq!(lookup("npm lodash의취약점"), package("npm", "lodash", None));
        assert_eq!(lookup("npm lodash의"), None);
    }

    #[test]
    fn stays_silent_for_ordinary_queries() {
        for text in [
            "rust async runtime",
            "npm lodash",
            "npm:lodash",
            "npm audit fix vulnerabilities",
            "security best practices",
            "python vulnerability",
            "https://osv.dev/vulnerability/CVE-2021-44228",
            "xCVE-2021-44228",
            "mount fuji height",
        ] {
            assert_eq!(lookup(text), None, "{text}");
            assert!(!engine().is_applicable(&query(text)), "{text}");
        }
    }

    #[test]
    fn builds_both_request_shapes() {
        let by_id = engine().build_request(&query("CVE-2021-44228"), 1).unwrap();
        assert_eq!(by_id.method, Method::Get);
        assert_eq!(by_id.url, "https://api.osv.dev/v1/vulns/CVE-2021-44228");
        let by_package = engine()
            .build_request(&query("npm:lodash@4.17.20"), 1)
            .unwrap();
        assert_eq!(by_package.method, Method::Post);
        assert_eq!(by_package.url, "https://api.osv.dev/v1/query");
        assert_eq!(
            by_package.json.unwrap(),
            serde_json::json!({"package":{"ecosystem":"npm","name":"lodash"},"version":"4.17.20"})
        );
        assert!(engine().build_request(&query("hello"), 1).is_err());
    }

    #[test]
    fn parses_single_records_and_lists() {
        let record = serde_json::json!({
            "id": "GHSA-jfh8-c2jp-5v3q", "summary": "Remote code injection",
            "details": "Log4j2 JNDI features.", "published": "2021-12-10T00:40:56Z",
            "aliases": ["CVE-2021-44228"], "database_specific": {"severity": "CRITICAL"},
            "affected": [{"package": {"ecosystem": "Maven", "name": "log4j-core"},
                "ranges": [{"type": "ECOSYSTEM", "events": [{"introduced": "2.0"}, {"fixed": "2.15.0"}]}]}]
        });
        let response = EngineResponse::new(200, API_URL, record.to_string().into_bytes());
        let items = engine().parse(&response, &query("CVE-2021-44228")).unwrap();
        let [EngineItem::Result(found)] = items.as_slice() else {
            panic!("expected one record");
        };
        assert_eq!(
            found.url,
            "https://osv.dev/vulnerability/GHSA-jfh8-c2jp-5v3q"
        );
        assert_eq!(found.title, "GHSA-jfh8-c2jp-5v3q: Remote code injection");
        assert_eq!(
            found.content,
            "Maven log4j-core: fixed in 2.15.0 — Log4j2 JNDI features."
        );
        assert_eq!(found.metadata["aliases"], "CVE-2021-44228");
        assert_eq!(found.metadata["severity"], "CRITICAL");

        let list = serde_json::json!({"vulns": [
            {"id": "OSV-2020-1", "published": "2020-01-01T00:00:00Z"},
            {"id": "OSV-2024-1", "published": "2024-01-01T00:00:00Z"},
            {"id": "OSV-2025-1", "published": "2025-01-01T00:00:00Z", "withdrawn": "2025-02-01T00:00:00Z"}
        ]});
        let response = EngineResponse::new(200, API_URL, list.to_string().into_bytes());
        let items = engine().parse(&response, &query("npm:x cve")).unwrap();
        let titles: Vec<_> = items
            .iter()
            .map(|item| match item {
                EngineItem::Result(result) => result.title.as_str(),
                _ => panic!("expected results"),
            })
            .collect();
        assert_eq!(titles, ["OSV-2024-1", "OSV-2020-1"]);
    }

    #[test]
    fn unknown_ids_are_empty_and_failures_are_structured() {
        assert!(engine().accepts_status(404));
        let missing = EngineResponse::new(404, API_URL, br#"{"code":5}"#.to_vec());
        assert!(engine().parse(&missing, &query("x")).unwrap().is_empty());
        let limited = EngineResponse::new(429, API_URL, Vec::new());
        assert!(matches!(
            engine().parse(&limited, &query("x")),
            Err(EngineError::TooManyRequests)
        ));
        let empty = EngineResponse::new(200, API_URL, b"{}".to_vec());
        assert!(engine().parse(&empty, &query("x")).unwrap().is_empty());
    }
}
