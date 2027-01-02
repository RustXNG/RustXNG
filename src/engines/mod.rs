//! Engine implementations, one module per upstream `searx/engines/*.py`.
//!
//! | module                | upstream                    |
//! |-----------------------|-----------------------------|
//! | `arxiv`               | `arxiv.py`                   |
//! | `bing`                | `bing.py`                    |
//! | `brave`               | `brave.py`                   |
//! | `crates`              | `crates.py`                  |
//! | `crossref`            | `crossref.py`                |
//! | `cinii`               | — (CiNii OpenSearch API)     |
//! | `qiita`               | — (Qiita API v2)             |
//! | `docker_hub`          | `docker_hub.py`              |
//! | `duckduckgo`          | `duckduckgo.py`              |
//! | `github`              | `github.py`                  |
//! | `hackernews`          | `hackernews.py`              |
//! | `mojeek`              | `mojeek.py`                  |
//! | `mwmbl`               | `mwmbl.py`                   |
//! | `npm`                 | `npm.py`                     |
//! | `openstreetmap`       | `openstreetmap.py`           |
//! | `photon`              | `photon.py`                  |
//! | `pypi`                | `pypi.py`                    |
//! | `semantic_scholar`    | `semantic_scholar.py`        |
//! | `stackexchange`       | `stackexchange.py`           |
//! | `wikidata`            | `wikidata.py`                |
//! | `wikipedia`           | `wikipedia.py`               |

pub mod alpinelinux;
pub mod annas_archive;
pub mod apkmirror;
pub mod apple_app_store;
pub mod apple_maps;
pub mod artic;
pub mod arxiv;
pub mod astrophysics_data_system;
pub mod azure;
pub mod bing;
pub mod bing_images;
pub mod bing_news;
pub mod bing_videos;
pub mod bitchute;
pub mod bpb;
pub mod brave;
pub mod braveapi;
pub mod cachy_os;
pub mod ccc_media;
pub mod chatnoir;
pub mod cinii;
pub mod cloudflareai;
pub mod context_dev;
pub mod core;
pub mod crates;
pub mod crossref;
pub mod currency_convert;
pub mod dailymotion;
pub mod dblp;
pub mod deepl;
pub mod deepseek;
pub mod deezer;
pub mod deviantart;
pub mod dictzone;
pub mod discourse;
pub mod doc_catalog;
pub mod docker_hub;
pub mod duckduckgo;
pub mod duckduckgo_definitions;
pub mod duckduckgo_extra;
pub mod duden;
pub mod ebay;
pub mod egov_laws;
pub mod elasticsearch;
pub mod emojipedia;
pub mod europepmc;
pub mod exa_mcp;
pub mod exaapi;
pub mod fdroid;
pub mod findfiles;
pub mod firecrawl;
pub mod five_hundred_px;
pub mod flaticon;
pub mod flickr;
pub mod flickr_noapi;
pub mod freesound;
pub mod geizhals;
pub mod genius;
pub mod giphy;
pub mod gitea;
pub mod github;
pub mod github_code;
pub mod gitlab;
pub mod google_news;
pub mod grokipedia;
pub mod hackernews;
pub mod hatena_bookmark;
pub mod hex;
pub mod iconify;
pub mod imdb;
pub mod imgur;
pub mod iqiyi;
pub mod jina;
pub mod jisho;
pub mod json_engine;
pub mod kagi;
pub mod keenable;
pub mod kickass;
pub mod lemmy;
pub mod lib_rs;
pub mod libretranslate;
pub mod linkup;
pub mod marginalia;
#[cfg(feature = "db-engines")]
pub mod mariadb_server;
pub mod mastodon;
pub mod mediawiki;
pub mod meilisearch;
pub mod microsoft_learn;
pub mod mixcloud;
pub mod mojeek;
#[cfg(feature = "db-engines")]
pub mod mongodb;
pub mod mwmbl;
#[cfg(feature = "db-engines")]
pub mod mysql_server;
pub mod naver;
pub mod ndl_search;
pub mod niconico;
pub mod nine_gag;
pub mod npm;
pub mod nuget;
pub mod nyaa;
pub mod odysee;
pub mod ollama;
pub mod open_meteo;
pub mod openalex;
pub mod openclipart;
pub mod opensemantic;
pub mod openstreetmap;
pub mod openverse;
pub mod osv;
pub mod peertube;
pub mod perplexity;
pub mod pexels;
pub mod photon;
pub mod pinterest;
pub mod piratebay;
pub mod pixabay;
pub mod pixiv;
pub mod pkg_go_dev;
#[cfg(feature = "db-engines")]
pub mod postgresql;
pub mod pub_dev;
pub mod pubmed;
pub mod pypi;
pub mod qiita;
pub mod quark;
pub mod qwant;
pub mod r1337x;
pub mod r360search_videos;
pub mod recoll;
pub mod repology;
pub mod resolver;
pub mod rottentomatoes;
pub mod rumble;
pub mod semantic_scholar;
pub mod sepiasearch;
pub mod serper;
pub mod seznam;
pub mod shopify_stock;
pub mod sogou_images;
pub mod sogou_videos;
pub mod solidtorrents;
pub mod solr;
pub mod soundcloud;
pub mod sourcehut;
pub mod spotify;
pub mod springer;
#[cfg(feature = "db-engines")]
pub mod sqlite;
pub mod stackexchange;
pub mod steam;
pub mod swisscows;
pub mod tavily;
pub mod tinysearch;
pub mod tokyotoshokan;
pub mod tootfinder;
pub mod torznab;
pub mod translated;
pub mod unsplash;
#[cfg(feature = "db-engines")]
pub mod valkey_server;
pub mod vimeo;
pub mod wallhaven;
pub mod wikicommons;
pub mod wikidata;
pub mod wikipedia;
pub mod wolframalpha_api;
pub mod wolframalpha_noapi;
pub mod wordnik;
pub mod www1x;
pub mod xpath;
pub mod yacy;
pub mod yahoo;
pub mod yahoo_japan;
pub mod yandex;
pub mod yandex_api;
pub mod zenn;

use crate::engine::{EngineError, EngineHandle, EngineResponse, FailureKind};
use crate::settings::EngineConfig;

/// The configured API key, falling back to the `variable` environment variable.
fn optional_key(config: &EngineConfig, variable: &str) -> Option<String> {
    [config.api_key.as_deref(), config.opt_str("api_key")]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|key| !key.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var(variable)
                .ok()
                .map(|key| key.trim().to_owned())
                .filter(|key| !key.is_empty())
        })
}

/// A header value that logs and debug output redact.
fn secret_header(engine: &str, value: &str) -> Result<reqwest::header::HeaderValue, String> {
    let mut header = reqwest::header::HeaderValue::from_str(value)
        .map_err(|_| format!("invalid {engine} API key header"))?;
    header.set_sensitive(true);
    Ok(header)
}

/// The required key as a bare secret header value.
fn search_key(
    config: &EngineConfig,
    variable: &str,
) -> Result<reqwest::header::HeaderValue, String> {
    let key = optional_key(config, variable)
        .ok_or_else(|| format!("{} requires api_key or {variable}", config.engine))?;
    secret_header(&config.engine, &key)
}

fn search_bearer(
    config: &EngineConfig,
    variable: &str,
) -> Result<reqwest::header::HeaderValue, String> {
    let key = optional_key(config, variable)
        .ok_or_else(|| format!("{} requires api_key or {variable}", config.engine))?;
    secret_header(&config.engine, &format!("Bearer {key}"))
}

/// Reports a non-2xx answer as the failure the transport would classify.
fn check_status(response: &EngineResponse, provider: &str) -> Result<(), EngineError> {
    match response.status {
        200..=299 => Ok(()),
        429 => Err(EngineError::TooManyRequests),
        // 402 is an exhausted balance; retrying cannot help until it is paid.
        401..=403 => Err(EngineError::AccessDenied),
        status => Err(EngineError::Network {
            kind: FailureKind::Http,
            message: format!("{provider} returned HTTP {status}"),
        }),
    }
}

/// Reads an optional list of bare host names.
fn domain_option(config: &EngineConfig, key: &str, max: usize) -> Result<Vec<String>, String> {
    let Some(value) = config.extra.get(key) else {
        return Ok(Vec::new());
    };
    let invalid = || format!("{} {key} must list at most {max} host names", config.engine);
    let values = value.as_array().ok_or_else(invalid)?;
    if values.len() > max {
        return Err(invalid());
    }
    values
        .iter()
        .map(|value| {
            let host = value.as_str().ok_or_else(invalid)?.trim();
            // Anything else could smuggle operators into a query string.
            let valid = host.len() <= 253
                && host.contains('.')
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                && !host.starts_with(['.', '-']);
            valid.then(|| host.to_ascii_lowercase()).ok_or_else(invalid)
        })
        .collect()
}

/// Reads an optional integer option limited to `1..=max`.
fn count_option(config: &EngineConfig, key: &str, max: i64) -> Result<Option<i64>, String> {
    match config.extra.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_integer()
            .filter(|count| (1..=max).contains(count))
            .map(Some)
            .ok_or_else(|| format!("{} {key} must be between 1 and {max}", config.engine)),
    }
}

/// Normalizes the date spellings search APIs use; `None` for anything else.
fn normalize_date(value: &str) -> Option<String> {
    let value = value.trim();
    if let Ok(date) = chrono::DateTime::parse_from_rfc3339(value)
        .or_else(|_| chrono::DateTime::parse_from_rfc2822(value))
    {
        return Some(date.to_rfc3339());
    }
    if let Ok(date) = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(date.format("%Y-%m-%dT%H:%M:%S").to_string());
    }
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map(|date| date.format("%Y-%m-%d").to_string())
        .ok()
}

fn required_api_key(config: &EngineConfig) -> Result<&str, String> {
    let key = config
        .api_key
        .as_deref()
        .or_else(|| match config.engine.as_str() {
            "deepl" | "freesound" | "giphy" => config.opt_str("api_key"),
            _ => None,
        });
    key.map(str::trim)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| format!("{} requires an api_key", config.engine))
}

fn required_key_header(config: &EngineConfig) -> Result<reqwest::header::HeaderValue, String> {
    let key = required_api_key(config)?;
    let mut header = reqwest::header::HeaderValue::from_str(key)
        .map_err(|_| format!("invalid {} API key header", config.engine))?;
    header.set_sensitive(true);
    Ok(header)
}

/// Build the engine implementation selected by `config.engine`.
pub fn build(config: &EngineConfig) -> Result<EngineHandle, String> {
    // These adapters would otherwise defer missing keys until a search.
    if matches!(
        config.engine.as_str(),
        "chatnoir"
            | "core"
            | "deepl"
            | "flickr"
            | "freesound"
            | "giphy"
            | "pexels"
            | "pixabay"
            | "springer"
            | "unsplash"
            | "wolframalpha_api"
            | "yandex_api"
    ) {
        required_api_key(config)?;
    }
    let handle: EngineHandle = match config.engine.as_str() {
        "arxiv" => arxiv::Arxiv::from_config(config)?,
        "bing" => bing::Bing::from_config(config)?,
        "bing_news" => bing_news::BingNews::from_config(config)?,
        "brave" => brave::Brave::from_config(config)?,
        "crates" => crates::Crates::from_config(config)?,
        "crossref" => crossref::Crossref::from_config(config)?,
        "dailymotion" => dailymotion::Dailymotion::from_config(config)?,
        "dblp" => dblp::Dblp::from_config(config)?,
        "deezer" => deezer::Deezer::from_config(config)?,
        "doc_catalog" => doc_catalog::DocCatalog::from_config(config)?,
        "docker_hub" => docker_hub::DockerHub::from_config(config)?,
        "duckduckgo" => duckduckgo::DuckDuckGo::from_config(config)?,
        "github" => github::GitHub::from_config(config)?,
        "hackernews" => hackernews::HackerNews::from_config(config)?,
        "mojeek" => mojeek::Mojeek::from_config(config)?,
        "mwmbl" => mwmbl::Mwmbl::from_config(config)?,
        "npm" => npm::Npm::from_config(config)?,
        "openstreetmap" => openstreetmap::Openstreetmap::from_config(config)?,
        "openverse" => openverse::Openverse::from_config(config)?,
        "photon" => photon::Photon::from_config(config)?,
        "pypi" => pypi::PyPi::from_config(config)?,
        "resolver" => resolver::Resolver::from_config(config)?,
        "semantic_scholar" => semantic_scholar::SemanticScholar::from_config(config)?,
        "stackexchange" => stackexchange::StackExchange::from_config(config)?,
        "wikicommons" => wikicommons::Wikicommons::from_config(config)?,
        "wikidata" => wikidata::Wikidata::from_config(config)?,
        "wikipedia" => wikipedia::Wikipedia::from_config(config)?,
        "wikipedia_entities" => wikipedia::Wikipedia::entities_from_config(config)?,
        "wikipedia_any" => wikipedia::Wikipedia::any_words_from_config(config)?,
        "json_engine" => json_engine::JsonEngine::from_config(config)?,
        "mediawiki" => mediawiki::MediaWiki::from_config(config)?,
        "xpath" => xpath::XPathEngine::from_config(config)?,
        "apkmirror" => apkmirror::ApkMirror::from_config(config)?,
        "apple_app_store" => apple_app_store::AppleAppStore::from_config(config)?,
        "findfiles" => findfiles::FindFiles::from_config(config)?,
        "500px" => five_hundred_px::FiveHundredPx::from_config(config)?,
        "lemmy" => lemmy::Lemmy::from_config(config)?,
        "mastodon" => mastodon::Mastodon::from_config(config)?,
        "naver" => naver::Naver::from_config(config)?,
        "9gag" => nine_gag::NineGag::from_config(config)?,
        "openclipart" => openclipart::OpenClipart::from_config(config)?,
        "peertube" => peertube::Peertube::from_config(config)?,
        "pexels" => pexels::Pexels::from_config(config)?,
        "pixabay" => pixabay::Pixabay::from_config(config)?,
        "qwant" => qwant::Qwant::from_config(config)?,
        "sepiasearch" => sepiasearch::Sepiasearch::from_config(config)?,
        "tootfinder" => tootfinder::Tootfinder::from_config(config)?,
        "unsplash" => unsplash::Unsplash::from_config(config)?,
        "genius" => genius::Genius::from_config(config)?,
        "imdb" => imdb::Imdb::from_config(config)?,
        "mixcloud" => mixcloud::Mixcloud::from_config(config)?,
        "soundcloud" => soundcloud::Soundcloud::from_config(config)?,
        "wallhaven" => wallhaven::Wallhaven::from_config(config)?,
        "deviantart" => deviantart::Deviantart::from_config(config)?,
        "flickr_noapi" => flickr_noapi::FlickrNoapi::from_config(config)?,
        "giphy" => giphy::Giphy::from_config(config)?,
        "imgur" => imgur::Imgur::from_config(config)?,
        "alpinelinux" => alpinelinux::AlpineLinux::from_config(config)?,
        "annas_archive" => annas_archive::AnnasArchive::from_config(config)?,
        "discourse" => discourse::Discourse::from_config(config)?,
        "duckduckgo_extra" => duckduckgo_extra::DuckDuckGoExtra::from_config(config)?,
        "1337x" => r1337x::_1337x::from_config(config)?,
        "artic" => artic::Artic::from_config(config)?,
        "bing_images" => bing_images::BingImages::from_config(config)?,
        "bing_videos" => bing_videos::BingVideos::from_config(config)?,
        "bitchute" => bitchute::Bitchute::from_config(config)?,
        "bpb" => bpb::Bpb::from_config(config)?,
        "braveapi" => braveapi::BraveApi::from_config(config)?,
        "context_dev" => context_dev::ContextDev::from_config(config)?,
        "tinysearch" => tinysearch::TinySearch::from_config(config)?,
        "cachy_os" => cachy_os::CachyOs::from_config(config)?,
        "ccc_media" => ccc_media::CccMedia::from_config(config)?,
        "cinii" => cinii::Cinii::from_config(config)?,
        "cloudflareai" => cloudflareai::CloudflareAi::from_config(config)?,
        "core" => core::Core::from_config(config)?,
        "360search_videos" => r360search_videos::Videoscarch360::from_config(config)?,
        "iqiyi" => iqiyi::Iqiyi::from_config(config)?,
        "niconico" => niconico::Niconico::from_config(config)?,
        "odysee" => odysee::Odysee::from_config(config)?,
        "rumble" => rumble::Rumble::from_config(config)?,
        "vimeo" => vimeo::Vimeo::from_config(config)?,
        "github_code" => github_code::GitHubCode::from_config(config)?,
        "gitlab" => gitlab::GitLab::from_config(config)?,
        "google_news" => google_news::GoogleNews::from_config(config)?,
        "hatena_bookmark" => hatena_bookmark::HatenaBookmark::from_config(config)?,
        "marginalia" => marginalia::Marginalia::from_config(config)?,
        "seznam" => seznam::Seznam::from_config(config)?,
        "yahoo" => yahoo::Yahoo::from_config(config)?,
        "yahoo_japan" => yahoo_japan::YahooJapan::from_config(config)?,
        "yandex" => yandex::Yandex::from_config(config)?,
        "ebay" => ebay::Ebay::from_config(config)?,
        "europepmc" => europepmc::EuropePmc::from_config(config)?,
        "geizhals" => geizhals::Geizhals::from_config(config)?,
        "gitea" => gitea::Gitea::from_config(config)?,
        "egov_laws" => egov_laws::EgovLaws::from_config(config)?,
        "hex" => hex::Hex::from_config(config)?,
        "openalex" => openalex::OpenAlex::from_config(config)?,
        "pkg_go_dev" => pkg_go_dev::PkgGoDev::from_config(config)?,
        "sogou_images" => sogou_images::SogouImages::from_config(config)?,
        "sogou_videos" => sogou_videos::SogouVideos::from_config(config)?,
        "sourcehut" => sourcehut::SourceHut::from_config(config)?,
        "springer" => springer::Springer::from_config(config)?,
        "steam" => steam::Steam::from_config(config)?,
        "swisscows" => swisscows::Swisscows::from_config(config)?,
        "www1x" => www1x::Www1x::from_config(config)?,
        "duden" => duden::Duden::from_config(config)?,
        "fdroid" => fdroid::Fdroid::from_config(config)?,
        "flaticon" => flaticon::Flaticon::from_config(config)?,
        "flickr" => flickr::Flickr::from_config(config)?,
        "iconify" => iconify::Iconify::from_config(config)?,
        "jisho" => jisho::Jisho::from_config(config)?,
        "pinterest" => pinterest::Pinterest::from_config(config)?,
        "pixiv" => pixiv::Pixiv::from_config(config)?,
        "pubmed" => pubmed::PubMed::from_config(config)?,
        "qiita" => qiita::Qiita::from_config(config)?,
        "quark" => quark::Quark::from_config(config)?,
        "repology" => repology::Repology::from_config(config)?,
        "shopify_stock" => shopify_stock::ShopifyStock::from_config(config)?,
        "wordnik" => wordnik::Wordnik::from_config(config)?,
        "emojipedia" => emojipedia::Emojipedia::from_config(config)?,
        "wolframalpha_api" => wolframalpha_api::WolframAlphaApi::from_config(config)?,
        "currency_convert" => currency_convert::CurrencyConvert::from_config(config)?,
        "dictzone" => dictzone::Dictzone::from_config(config)?,
        "kickass" => kickass::Kickass::from_config(config)?,
        "nyaa" => nyaa::Nyaa::from_config(config)?,
        "open_meteo" => open_meteo::OpenMeteo::from_config(config)?,
        "piratebay" => piratebay::Piratebay::from_config(config)?,
        "solidtorrents" => solidtorrents::SolidTorrents::from_config(config)?,
        "tokyotoshokan" => tokyotoshokan::TokyoToshokan::from_config(config)?,
        "wolframalpha_noapi" => wolframalpha_noapi::WolframAlphaNoapi::from_config(config)?,
        "jina" => jina::Jina::from_config(config)?,
        "lib_rs" => lib_rs::LibRs::from_config(config)?,
        "torznab" => torznab::Torznab::from_config(config)?,
        "apple_maps" => apple_maps::AppleMaps::from_config(config)?,
        "duckduckgo_definitions" => {
            duckduckgo_definitions::DuckDuckGoDefinitions::from_config(config)?
        }
        "grokipedia" => grokipedia::Grokipedia::from_config(config)?,
        "microsoft_learn" => microsoft_learn::MicrosoftLearn::from_config(config)?,
        "rottentomatoes" => rottentomatoes::RottenTomatoes::from_config(config)?,
        "keenable" => keenable::Keenable::from_config(config)?,
        "libretranslate" => libretranslate::LibreTranslate::from_config(config)?,
        "astrophysics_data_system" => {
            astrophysics_data_system::AstrophysicsDataSystem::from_config(config)?
        }
        "chatnoir" => chatnoir::Chatnoir::from_config(config)?,
        "deepl" => deepl::Deepl::from_config(config)?,
        "spotify" => spotify::Spotify::from_config(config)?,
        "exa_mcp" => exa_mcp::ExaMcp::from_config(config)?,
        "exaapi" => exaapi::ExaApi::from_config(config)?,
        "tavily" => tavily::Tavily::from_config(config)?,
        "serper" => serper::Serper::from_config(config)?,
        "firecrawl" => firecrawl::Firecrawl::from_config(config)?,
        "osv" => osv::Osv::from_config(config)?,
        "nuget" => nuget::NuGet::from_config(config)?,
        "pub_dev" => pub_dev::PubDev::from_config(config)?,
        "ndl_search" => ndl_search::NdlSearch::from_config(config)?,
        "perplexity" => perplexity::Perplexity::from_config(config)?,
        "linkup" => linkup::Linkup::from_config(config)?,
        "deepseek" => deepseek::DeepSeek::from_config(config)?,
        "freesound" => freesound::Freesound::from_config(config)?,
        "kagi" => kagi::Kagi::from_config(config)?,
        "ollama" => ollama::Ollama::from_config(config)?,
        "translated" => translated::Translated::from_config(config)?,
        "yacy" => yacy::Yacy::from_config(config)?,
        "azure" => azure::Azure::from_config(config)?,
        "meilisearch" => meilisearch::Meilisearch::from_config(config)?,
        "solr" => solr::Solr::from_config(config)?,
        "elasticsearch" => elasticsearch::Elasticsearch::from_config(config)?,
        "yandex_api" => yandex_api::YandexApi::from_config(config)?,
        "zenn" => zenn::Zenn::from_config(config)?,
        #[cfg(feature = "db-engines")]
        "mariadb_server" => mariadb_server::MariadbServer::from_config(config)?,
        #[cfg(feature = "db-engines")]
        "mongodb" => mongodb::Mongodb::from_config(config)?,
        #[cfg(feature = "db-engines")]
        "mysql_server" => mysql_server::MysqlServer::from_config(config)?,
        "opensemantic" => opensemantic::OpenSemantic::from_config(config)?,
        #[cfg(feature = "db-engines")]
        "postgresql" => postgresql::Postgresql::from_config(config)?,
        "recoll" => recoll::Recoll::from_config(config)?,
        #[cfg(feature = "db-engines")]
        "sqlite" => sqlite::Sqlite::from_config(config)?,
        #[cfg(feature = "db-engines")]
        "valkey_server" => valkey_server::ValkeyServer::from_config(config)?,
        other => {
            return Err(format!(
                "engine {:?} uses the unknown engine type {other:?}",
                config.name
            ));
        }
    };
    Ok(handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn every_default_engine_builds() {
        let settings = Settings::defaults();
        let mut built = 0usize;
        for config in settings.enabled_engines() {
            match build(config) {
                Ok(_) => built += 1,
                Err(error) => {
                    let lower = error.to_ascii_lowercase();
                    assert!(
                        lower.contains("api_key")
                            || lower.contains("api key")
                            || lower.contains("missing values for options"),
                        "engine {:?} failed for non-key reason: {error}",
                        config.name
                    );
                }
            }
        }
        assert!(
            built >= 100,
            "expected unified defaults to build >= 100 engines, got {built}"
        );
    }

    #[test]
    fn search_api_key_precedence() {
        const KEYS: [&str; 2] = ["PERPLEXITY_API_KEY", "LINKUP_API_KEY"];
        if KEYS
            .iter()
            .any(|key| std::env::var(key).as_deref() != Ok(" ENV "))
        {
            let mut test = std::process::Command::new(std::env::current_exe().unwrap());
            for key in KEYS {
                test.env(key, " ENV ");
            }
            assert!(
                test.arg("search_api_key_precedence")
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        let query =
            crate::query::Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        for module in ["perplexity", "linkup"] {
            let mut config = EngineConfig::new(module, module, "test", &["general"]);
            config.api_key = Some(" ".into());
            let check = |config: &EngineConfig, expected: &str| {
                let request = build(config).unwrap().build_request(&query, 1).unwrap();
                assert_eq!(request.headers["authorization"], expected);
                assert!(request.headers["authorization"].is_sensitive());
            };
            check(&config, "Bearer ENV");
            config.extra.insert("api_key".into(), " EXTRA ".into());
            check(&config, "Bearer EXTRA");
            config.api_key = Some(" PRIMARY ".into());
            check(&config, "Bearer PRIMARY");
        }
    }

    #[test]
    fn key_gated_engines_reject_missing_keys_at_startup() {
        // Isolate environment fallbacks without mutating other tests' process.
        let keys = [
            "EXA_API_KEY",
            "CONTEXT_DEV_API_KEY",
            "TINYFISH_API_KEY",
            "PERPLEXITY_API_KEY",
            "LINKUP_API_KEY",
            "DEEPSEEK_API_KEY",
            "TAVILY_API_KEY",
            "SERPER_API_KEY",
            "FIRECRAWL_API_KEY",
            "JINA_API_KEY",
        ];
        if keys.iter().any(|key| std::env::var_os(key).is_some()) {
            let mut test = std::process::Command::new(std::env::current_exe().unwrap());
            for key in keys {
                test.env_remove(key);
            }
            assert!(
                test.arg("key_gated_engines_reject_missing_keys_at_startup")
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }

        for module in [
            "exaapi",
            "context_dev",
            "tinysearch",
            "perplexity",
            "linkup",
            "deepseek",
            "tavily",
            "serper",
            "firecrawl",
            "braveapi",
            "marginalia",
            "astrophysics_data_system",
            "jina",
            "kagi",
            "chatnoir",
            "core",
            "deepl",
            "flickr",
            "freesound",
            "giphy",
            "pexels",
            "pixabay",
            "springer",
            "unsplash",
            "wolframalpha_api",
            "yandex_api",
        ] {
            let mut config = EngineConfig::new(module, module, "test", &["general"]);
            if module == "yandex_api" {
                config.extra.insert("folder_id".into(), "test".into());
            }
            let error = build(&config)
                .err()
                .unwrap_or_else(|| panic!("{module} accepted a missing key"));
            assert!(error.contains("key"), "{module}: {error}");
            config.api_key = Some("test-key".into());
            build(&config).unwrap_or_else(|error| panic!("{module}: {error}"));
        }
    }

    #[test]
    fn key_headers_reject_blank_or_invalid_values_at_startup() {
        for module in ["braveapi", "marginalia"] {
            let mut config = EngineConfig::new(module, module, "test", &["general"]);
            for key in ["", "  ", "invalid\nkey"] {
                config.api_key = Some(key.into());
                assert!(build(&config).is_err(), "{module} accepted an invalid key");
            }
        }
    }

    #[test]
    fn statuses_map_to_structured_failures() {
        let check = |status| check_status(&EngineResponse::new(status, "", Vec::new()), "x");
        assert!(check(200).is_ok());
        assert!(matches!(check(429), Err(EngineError::TooManyRequests)));
        for status in [401, 402, 403] {
            assert!(matches!(check(status), Err(EngineError::AccessDenied)));
        }
        assert!(matches!(
            check(503),
            Err(EngineError::Network {
                kind: FailureKind::Http,
                ..
            })
        ));
    }

    #[test]
    fn domain_options_accept_only_host_names() {
        let mut config = EngineConfig::new("tavily", "tavily", "t", &["general"]);
        assert_eq!(domain_option(&config, "include_domains", 2), Ok(Vec::new()));
        config
            .extra
            .insert("include_domains".into(), vec!["Docs.RS"].into());
        assert_eq!(
            domain_option(&config, "include_domains", 2),
            Ok(vec!["docs.rs".to_string()])
        );
        for value in [
            vec!["a.test OR x"],
            vec!["https://a.test"],
            vec!["localhost"],
            vec!["a.test", "b.test", "c.test"],
        ] {
            config.extra.insert("include_domains".into(), value.into());
            assert!(domain_option(&config, "include_domains", 2).is_err());
        }
    }

    #[test]
    fn dates_are_normalized_or_dropped() {
        assert_eq!(
            normalize_date("2026-12-01T10:00:00.000Z").as_deref(),
            Some("2026-12-01T10:00:00+00:00")
        );
        assert_eq!(
            normalize_date("Tue, 1 Dec 2026 10:00:00 GMT").as_deref(),
            Some("2026-12-01T10:00:00+00:00")
        );
        assert_eq!(normalize_date("2026-12-01").as_deref(), Some("2026-12-01"));
        assert_eq!(normalize_date("3 days ago"), None);
    }

    #[test]
    fn openalex_defaults_to_keyless_works_search() {
        let settings = Settings::defaults();
        let config = settings
            .engines
            .iter()
            .find(|engine| engine.name == "openalex")
            .unwrap();
        assert_eq!(
            config.disabled,
            Some(false),
            "openalex is enabled in unified defaults"
        );
        let query =
            crate::query::Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        let request = build(config).unwrap().build_request(&query, 1).unwrap();
        assert!(request.url.starts_with("https://api.openalex.org/works?"));
        assert!(request.url.contains("search=rust"));
        assert!(!request.url.contains("api_key="));
        assert!(!request.url.contains("mailto="));
    }

    #[test]
    fn unknown_engine_types_are_rejected() {
        let config = EngineConfig::new("nope", "not_an_engine", "np", &["general"]);
        assert!(build(&config).is_err());
    }
}
