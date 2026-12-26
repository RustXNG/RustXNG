//! Dart and Flutter packages, matched locally against pub.dev's name list.
//!
//! pub.dev documents `/api/search` as unsupported. The supported
//! `package-name-completion-data` list is meant to be cached for at least eight
//! hours and searched by the client, so queries never leave the process.
// engine-id: pub_dev

use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::cache::Cache;
use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::network::Network;
use crate::query::Query;
use crate::results::Template;
use crate::settings::{EngineConfig, Settings};

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["it", "packages"],
    shortcut: "pd",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 4.0,
};

const NAMES_URL: &str = "https://pub.dev/api/package-name-completion-data";
const PAGE_URL: &str = "https://pub.dev/packages/";
/// pub.dev asks clients to keep the list at least this long.
const NAMES_TTL: Duration = Duration::from_secs(8 * 3600);
const MAX_RESULTS: usize = 10;

/// Words that ask for a package in general rather than naming one.
const FILLER_WORDS: &[&str] = &[
    "a", "an", "and", "dart", "example", "flutter", "for", "in", "library", "of", "package",
    "packages", "plugin", "pub", "pub.dev", "the", "to", "with",
];

// Used only without the instance transport, as when probing one engine.
static TRANSPORT: LazyLock<Result<Network, String>> = LazyLock::new(|| {
    Network::from_settings(&Settings::default()).map_err(|error| error.to_string())
});

/// pub.dev package name search.
pub struct PubDev {
    meta: EngineMeta,
    names: Mutex<Option<(Instant, Arc<Vec<String>>)>>,
}

impl PubDev {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            names: Mutex::new(None),
        }))
    }

    /// The cached name list, fetched again once it is older than the TTL.
    fn names(&self, network: &Network) -> Result<Arc<Vec<String>>, EngineError> {
        // Holding the lock makes concurrent first searches share one download.
        let mut cached = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((fetched, names)) = cached.as_ref()
            && fetched.elapsed() < NAMES_TTL
        {
            return Ok(names.clone());
        }
        let request = EngineRequest::get(NAMES_URL).header("Accept", "application/json");
        let fetch = network.fetch(request, self.meta.timeout, None, self.proxy());
        let response = if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.block_on(fetch)
        } else {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| EngineError::Message(format!("pub_dev: runtime: {error}")))?
                .block_on(fetch)
        }?;
        let names = Arc::new(parse_names(&response)?);
        *cached = Some((Instant::now(), names.clone()));
        Ok(names)
    }
}

fn parse_names(response: &EngineResponse) -> Result<Vec<String>, EngineError> {
    super::check_status(response, "pub.dev")?;
    let json = response.json()?;
    let names = json
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| EngineError::Parse("missing pub.dev package list".into()))?;
    Ok(names
        .iter()
        .filter_map(serde_json::Value::as_str)
        // Pub names are lowercase identifiers; anything else is not a package.
        .filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
        .map(str::to_owned)
        .collect())
}

fn query_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        .filter(|word| word.len() >= 2 && !FILLER_WORDS.contains(word))
        .map(|word| word.trim_matches('.').to_owned())
        .filter(|word| !word.is_empty())
        .collect()
}

/// Names matching the query, best first; the list order is popularity.
fn matches<'a>(names: &'a [String], words: &[String]) -> Vec<&'a str> {
    if words.is_empty() {
        return Vec::new();
    }
    let joined = words.join("_");
    let compact = words.concat();
    let mut ranked: Vec<(u8, usize, &str)> = names
        .iter()
        .enumerate()
        .filter_map(|(rank, name)| {
            let parts: Vec<&str> = name.split('_').collect();
            let tier = if *name == joined || *name == compact {
                0
            } else if words.iter().all(|word| parts.contains(&word.as_str())) {
                1
            } else if joined.len() >= 4 && name.starts_with(&joined) {
                2
            } else {
                return None;
            };
            Some((tier, rank, name.as_str()))
        })
        .collect();
    ranked.sort_unstable();
    ranked
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, _, name)| name)
        .collect()
}

fn results(names: &[String], query: &Query) -> Vec<EngineItem> {
    matches(names, &query_words(&query.query_text()))
        .into_iter()
        .map(|name| {
            ResultBuilder::new(format!("{PAGE_URL}{name}"), name)
                .content(format!("Dart / Flutter package {name} on pub.dev"))
                .template(Template::Packages)
                .metadata("package_name", name)
                .build()
        })
        .collect()
}

impl Engine for PubDev {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn is_applicable(&self, query: &Query) -> bool {
        // Sentences never name a package, so they should not wait for the list.
        let words = query_words(&query.query_text());
        (1..=4).contains(&words.len())
    }

    fn build_request(&self, _query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Err(EngineError::Message(
            "pub_dev searches a cached list and runs as an offline engine".into(),
        ))
    }

    fn parse(
        &self,
        response: &EngineResponse,
        query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        Ok(results(&parse_names(response)?, query))
    }

    fn is_offline(&self) -> bool {
        true
    }

    fn search_offline(&self, query: &Query, pageno: u32) -> Result<Vec<EngineItem>, EngineError> {
        let transport = TRANSPORT
            .as_ref()
            .map_err(|error| EngineError::Message(error.clone()))?;
        self.search_offline_with(query, pageno, transport, None)
    }

    fn search_offline_with(
        &self,
        query: &Query,
        _pageno: u32,
        network: &Network,
        _cache: Option<&Cache>,
    ) -> Result<Vec<EngineItem>, EngineError> {
        Ok(results(&self.names(network)?, query))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineRegistry;

    const FIXTURE: &str =
        r#"{"packages":["http","flutter_bloc","bloc","http_parser","dio","bloc_test","Bad-Name"]}"#;

    fn engine() -> Arc<PubDev> {
        PubDev::from_config(&EngineConfig::new("pub.dev", "pub_dev", "pd", &["it"])).unwrap()
    }

    fn query(text: &str) -> Query {
        Query::parse(text, &EngineRegistry::default(), &[])
    }

    fn titles(text: &str) -> Vec<String> {
        let response = EngineResponse::new(200, NAMES_URL, FIXTURE.as_bytes().to_vec());
        engine()
            .parse(&response, &query(text))
            .unwrap()
            .into_iter()
            .map(|item| match item {
                EngineItem::Result(result) => result.title,
                _ => panic!("expected results"),
            })
            .collect()
    }

    #[test]
    fn exact_names_lead_then_popular_matches() {
        assert_eq!(titles("bloc"), ["bloc", "flutter_bloc", "bloc_test"]);
        assert_eq!(
            titles("flutter bloc package"),
            ["bloc", "flutter_bloc", "bloc_test"]
        );
        assert_eq!(titles("flutter_bloc"), ["flutter_bloc"]);
        assert_eq!(titles("dart http"), ["http", "http_parser"]);
        assert!(titles("zzz").is_empty());
        assert!(titles("flutter package").is_empty());
    }

    #[test]
    fn links_name_the_package_page() {
        let response = EngineResponse::new(200, NAMES_URL, FIXTURE.as_bytes().to_vec());
        let items = engine().parse(&response, &query("dio")).unwrap();
        let [EngineItem::Result(found)] = items.as_slice() else {
            panic!("expected one package");
        };
        assert_eq!(found.url, "https://pub.dev/packages/dio");
    }

    #[test]
    fn skips_sentences_and_reports_failures() {
        assert!(engine().is_applicable(&query("flutter state management riverpod")));
        assert!(!engine().is_applicable(&query("how do i center a widget vertically")));
        assert!(!engine().is_applicable(&query("flutter package")));
        let limited = EngineResponse::new(429, NAMES_URL, Vec::new());
        assert!(matches!(
            engine().parse(&limited, &query("x")),
            Err(EngineError::TooManyRequests)
        ));
    }

    #[test]
    fn the_name_list_goes_through_the_instance_network() {
        let mut config = EngineConfig::new("pub.dev", "pub_dev", "pd", &["it"]);
        // The unusable proxy fails inside the provided network before any I/O.
        config.proxy = Some("http://".into());
        let engine = PubDev::from_config(&config).unwrap();
        let network = Network::from_settings(&Settings::default()).unwrap();
        let error = engine
            .search_offline_with(&query("dio"), 1, &network, None)
            .unwrap_err();
        assert!(error.to_string().contains("invalid proxy URL"), "{error}");
    }
}
