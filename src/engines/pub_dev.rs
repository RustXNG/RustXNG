//! Dart and Flutter packages, matched locally against pub.dev's name list.
//!
//! pub.dev documents `/api/search` as unsupported. The supported
//! `package-name-completion-data` list is meant to be cached for at least eight
//! hours and searched by the client, so queries never leave the process.
// engine-id: pub_dev

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, PoisonError, RwLock};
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
const MAX_FETCH_TIMEOUT: Duration = Duration::from_secs(4);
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

#[derive(Clone)]
struct CachedNames {
    fetched: Instant,
    names: Arc<Vec<String>>,
}

struct RefreshGuard<'a>(&'a AtomicBool);

impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// pub.dev package name search.
pub struct PubDev {
    meta: EngineMeta,
    names: Arc<RwLock<Option<CachedNames>>>,
    refreshing: AtomicBool,
}

impl PubDev {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            names: Arc::new(RwLock::new(None)),
            refreshing: AtomicBool::new(false),
        }))
    }

    fn read_cached(&self) -> Option<CachedNames> {
        self.names
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn names_with<F>(&self, fetch: F) -> Result<Arc<Vec<String>>, EngineError>
    where
        F: FnOnce(Duration) -> Result<Vec<String>, EngineError>,
    {
        let cached = self.read_cached();
        if let Some(entry) = cached.as_ref()
            && entry.fetched.elapsed() < NAMES_TTL
        {
            return Ok(entry.names.clone());
        }
        // Only one caller refreshes at a time; others return immediately without blocking.
        if self
            .refreshing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(cached.map(|entry| entry.names).unwrap_or_default());
        }
        let _guard = RefreshGuard(&self.refreshing);

        if let Some(entry) = self.read_cached()
            && entry.fetched.elapsed() < NAMES_TTL
        {
            return Ok(entry.names);
        }
        let timeout = self.meta.timeout.min(MAX_FETCH_TIMEOUT);
        let names = Arc::new(fetch(timeout)?);
        *self.names.write().unwrap_or_else(PoisonError::into_inner) = Some(CachedNames {
            fetched: Instant::now(),
            names: names.clone(),
        });
        Ok(names)
    }

    /// The cached name list, fetched again once it is older than the TTL.
    fn names(&self, network: &Network) -> Result<Arc<Vec<String>>, EngineError> {
        self.names_with(|timeout| {
            let request = EngineRequest::get(NAMES_URL).header("Accept", "application/json");
            let fetch = network.fetch(request, timeout, None, self.proxy());
            let response = if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.block_on(fetch)
            } else {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| EngineError::Message(format!("pub_dev: runtime: {error}")))?
                    .block_on(fetch)
            }?;
            parse_names(&response)
        })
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
        .map(|word| word.trim_matches('.'))
        .filter(|word| word.len() >= 2 && !FILLER_WORDS.contains(word))
        .map(str::to_owned)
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

    #[test]
    fn concurrent_callers_do_not_block_during_a_slow_refresh() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::mpsc;

        let mut config = EngineConfig::new("pub.dev", "pub_dev", "pd", &["it"]);
        config.timeout = Some(30.0);
        let engine = PubDev::from_config(&config).unwrap();

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let fetches = Arc::new(AtomicUsize::new(0));
        let observed_timeout = Arc::new(std::sync::Mutex::new(None));

        let slow_engine = Arc::clone(&engine);
        let slow_fetches = Arc::clone(&fetches);
        let slow_timeout = Arc::clone(&observed_timeout);
        let leader = std::thread::spawn(move || {
            slow_engine.names_with(|timeout| {
                slow_fetches.fetch_add(1, Ordering::SeqCst);
                *slow_timeout.lock().unwrap() = Some(timeout);
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(vec!["dio".into(), "bloc".into()])
            })
        });

        started_rx.recv().unwrap();

        // While the slow refresh is in flight, concurrent callers return immediately.
        let followers: Vec<_> = (0..4)
            .map(|_| {
                let follower_engine = Arc::clone(&engine);
                let follower_fetches = Arc::clone(&fetches);
                std::thread::spawn(move || {
                    follower_engine
                        .names_with(|_| {
                            follower_fetches.fetch_add(1, Ordering::SeqCst);
                            Ok(vec!["unexpected".into()])
                        })
                        .unwrap()
                })
            })
            .collect();

        for follower in followers {
            assert!(follower.join().unwrap().is_empty());
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        release_tx.send(()).unwrap();
        let refreshed = leader.join().unwrap().unwrap();
        assert_eq!(refreshed.as_slice(), ["dio", "bloc"]);
        assert_eq!(*observed_timeout.lock().unwrap(), Some(MAX_FETCH_TIMEOUT));

        // Stale cache is served immediately while another refresh is in flight.
        *engine.names.write().unwrap() = Some(CachedNames {
            fetched: Instant::now() - NAMES_TTL - Duration::from_secs(1),
            names: Arc::new(vec!["stale_pkg".into()]),
        });
        let (stale_started_tx, stale_started_rx) = mpsc::channel();
        let (stale_release_tx, stale_release_rx) = mpsc::channel();
        let stale_leader_engine = Arc::clone(&engine);
        let stale_leader = std::thread::spawn(move || {
            stale_leader_engine.names_with(|_| {
                stale_started_tx.send(()).unwrap();
                stale_release_rx.recv().unwrap();
                Err(EngineError::Message("upstream stalled".into()))
            })
        });

        stale_started_rx.recv().unwrap();
        let during_refresh = engine
            .names_with(|_| panic!("concurrent caller must not start a second refresh"))
            .unwrap();
        assert_eq!(during_refresh.as_slice(), ["stale_pkg"]);

        stale_release_tx.send(()).unwrap();
        assert!(stale_leader.join().unwrap().is_err());

        // Failed refresh resets the guard so a later caller can retry.
        let recovered = engine.names_with(|_| Ok(vec!["fresh_pkg".into()])).unwrap();
        assert_eq!(recovered.as_slice(), ["fresh_pkg"]);
    }
}
