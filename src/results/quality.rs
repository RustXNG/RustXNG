//! Offline ranking regression over a fixed per-engine snapshot.
//!
//! The fixture is a recorded run regrouped per engine (see
//! `tools/build_quality_fixture.py` and `tests/fixtures/quality/README.md`).
//! Nothing here contacts a search provider, so the numbers are a regression
//! signal for the ranker, not a measurement of live search quality.
//!
//! Run with `cargo test --lib results::quality -- --nocapture` to print the
//! before/after table.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Deserialize;

use super::{
    DedupPolicy, EngineItem, RankingOptions, ResultContainer, SearchResult, diversify_for_query,
    query_terms,
};
use crate::query::QueryUnderstanding;
use crate::settings::Settings;

const FIXTURE: &str = "tests/fixtures/quality/engine-snapshots.json";

/// Lowest Hit@1, Hit@5 and MRR@10 the shipped defaults may reach per slice.
/// Raise a floor when a change improves it; never lower one.
const SHIPPED_FLOORS: [(&str, usize, usize, f64); 3] = [
    ("all", 52, 60, 0.6117),
    ("en", 36, 43, 0.6528),
    ("ja", 16, 17, 0.5322),
];

/// The baseline configuration on the current matcher and dedup rules.
const REPLAY: (usize, usize, f64) = (49, 57, 0.584_2);

#[derive(Deserialize)]
struct Fixture {
    version: u32,
    source: Source,
    baseline: Baseline,
    queries: Vec<FixtureQuery>,
}

#[derive(Deserialize)]
struct Source {
    file: String,
    sha256: String,
    questions: usize,
    languages: std::collections::BTreeMap<String, usize>,
}

#[derive(Deserialize)]
struct Baseline {
    #[serde(rename = "hit@1")]
    hit1: Option<usize>,
    #[serde(rename = "hit@5")]
    hit5: Option<usize>,
    #[serde(rename = "mrr@10")]
    mrr: Option<f64>,
}

#[derive(Deserialize)]
struct FixtureQuery {
    id: String,
    lang: String,
    #[serde(default)]
    category: Option<String>,
    query: String,
    gold: Vec<String>,
    engines: Vec<FixtureEngine>,
}

#[derive(Deserialize)]
struct FixtureEngine {
    name: String,
    weight: f64,
    results: Vec<FixtureResult>,
}

#[derive(Deserialize)]
struct FixtureResult {
    position: u32,
    url: String,
    title: String,
    content: String,
}

#[derive(Debug, Clone, Copy)]
struct Config {
    analyze_query: bool,
    url_variants: bool,
    near_duplicates: bool,
    relevance: f64,
    authority: f64,
    consensus: f64,
    text_match: f64,
    max_per_domain: usize,
}

impl Config {
    /// Preserve the recorded baseline without query understanding or fuzzy deduplication.
    fn baseline() -> Self {
        let search = Settings::defaults().search;
        Self {
            analyze_query: false,
            url_variants: false,
            near_duplicates: false,
            relevance: search.relevance_weight,
            authority: search.authority_weight,
            consensus: 0.0,
            text_match: 0.0,
            max_per_domain: 0,
        }
    }

    fn shipped() -> Self {
        let search = Settings::defaults().search;
        Self {
            analyze_query: true,
            url_variants: search.dedup_fuzzy,
            near_duplicates: search.dedup_fuzzy,
            relevance: search.relevance_weight,
            authority: search.authority_weight,
            consensus: search.consensus_weight,
            text_match: search.text_match_weight,
            max_per_domain: search.max_results_per_domain,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct Metrics {
    questions: usize,
    hit1: usize,
    hit5: usize,
    hit10: usize,
    domain_hit5: usize,
    mrr: f64,
}

fn fixture() -> Fixture {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

#[derive(Debug, Default, Clone)]
struct Run {
    all: Metrics,
    by_language: std::collections::BTreeMap<String, Metrics>,
    by_category: std::collections::BTreeMap<String, Metrics>,
    /// Questions whose order the host diversity pass changed.
    spread: usize,
}

fn tally(metrics: &mut Metrics, rank: Option<usize>, domain_hit5: bool) {
    metrics.questions += 1;
    metrics.domain_hit5 += usize::from(domain_hit5);
    if let Some(rank) = rank {
        metrics.hit10 += 1;
        if rank == 1 {
            metrics.hit1 += 1;
        }
        if rank <= 5 {
            metrics.hit5 += 1;
        }
        metrics.mrr += 1.0 / rank as f64;
    }
}

fn finish(metrics: &mut Metrics) {
    metrics.mrr /= metrics.questions.max(1) as f64;
}

fn run(fixture: &Fixture, config: Config) -> Run {
    let mut run = Run::default();
    let has_categories = fixture.queries.iter().any(|query| query.category.is_some());
    for query in &fixture.queries {
        let mut container = ResultContainer::new();
        container.set_dedup(DedupPolicy {
            url_variants: config.url_variants,
            near_duplicates: config.near_duplicates,
        });
        for engine in &query.engines {
            let items: Vec<(u32, EngineItem)> = engine
                .results
                .iter()
                .map(|result| {
                    (
                        result.position,
                        EngineItem::result(SearchResult {
                            url: result.url.clone(),
                            title: result.title.clone(),
                            content: result.content.clone(),
                            ..SearchResult::default()
                        }),
                    )
                })
                .collect();
            container.extend_at_positions(&engine.name, engine.weight, items);
        }
        let terms = query_terms(&query.query);
        // Analyze the recorded search text just as Query::understanding does.
        let understanding = config
            .analyze_query
            .then(|| QueryUnderstanding::analyze(&query.query));
        container.close_with_understanding(
            |_| 1.0,
            &terms,
            &query.query,
            &RankingOptions {
                relevance: config.relevance,
                authority: config.authority,
                consensus: config.consensus,
                text_match: config.text_match,
            },
            understanding.as_ref(),
            |_, _| {},
        );
        let mut ordered = container.ordered().to_vec();
        if let Some(understanding) = &understanding {
            ordered =
                diversify_for_query(ordered, config.max_per_domain, &query.query, understanding);
            let moved = ordered
                .iter()
                .zip(container.ordered())
                .any(|(after, before)| after.url != before.url);
            run.spread += usize::from(moved);
        }
        let urls: Vec<&str> = ordered
            .iter()
            .take(10)
            .map(|result| result.url.as_str())
            .collect();
        let rank = first_hit_rank(&urls, &query.gold);
        let domain_hit5 = has_domain_hit(&urls, &query.gold);
        tally(&mut run.all, rank, domain_hit5);
        tally(
            run.by_language.entry(query.lang.clone()).or_default(),
            rank,
            domain_hit5,
        );
        if has_categories {
            let category = query.category.as_deref().filter(|name| !name.is_empty());
            tally(
                run.by_category
                    .entry(category.unwrap_or("unknown").to_owned())
                    .or_default(),
                rank,
                domain_hit5,
            );
        }
    }
    finish(&mut run.all);
    for metrics in run
        .by_language
        .values_mut()
        .chain(run.by_category.values_mut())
    {
        finish(metrics);
    }
    run
}

// ---------------------------------------------------------------------------
// Reference URL matching, mirroring tools/reference_urls.py. Gold entries are
// prefixes at a path boundary; scheme, fragment and version segments do not
// count; an extensionless gold also accepts its .html/.htm page.
// ---------------------------------------------------------------------------

fn normalize_path(path: &str) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .ok()?
        .to_string();
    let mut segments = Vec::new();
    for segment in decoded.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return None;
        }
        segments.push(if is_version_segment(segment) {
            "*".to_string()
        } else {
            segment.to_string()
        });
    }
    Some(segments.join("/"))
}

fn is_version_segment(segment: &str) -> bool {
    if matches!(segment, "stable" | "current" | "latest") {
        return true;
    }
    let digits = segment.strip_prefix('v').unwrap_or(segment);
    !digits.is_empty()
        && digits
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

fn url_parts(value: &str) -> Option<(String, Option<u16>, String, String)> {
    let parsed = url::Url::parse(value).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port().filter(|port| *port != 80 && *port != 443);
    let path = normalize_path(parsed.path())?;
    Some((host, port, path, parsed.query().unwrap_or("").to_string()))
}

fn matches_reference(candidate: &str, reference: &str) -> bool {
    let (Some(found), Some(gold)) = (url_parts(candidate), url_parts(reference)) else {
        return false;
    };
    if found.0 != gold.0 || found.1 != gold.1 {
        return false;
    }
    if !gold.3.is_empty() && found.3 != gold.3 {
        return false;
    }
    let (path, prefix) = (found.2, gold.2);
    path == prefix
        || path.starts_with(&format!("{prefix}/"))
        || path == format!("{prefix}.html")
        || path == format!("{prefix}.htm")
}

fn first_hit_rank(urls: &[&str], references: &[String]) -> Option<usize> {
    urls.iter()
        .position(|url| {
            references
                .iter()
                .any(|reference| matches_reference(url, reference))
        })
        .map(|index| index + 1)
}

fn normalized_host(value: &str) -> Option<String> {
    let parsed = url::Url::parse(value).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    (!host.is_empty()).then(|| host.to_owned())
}

fn has_domain_hit(urls: &[&str], references: &[String]) -> bool {
    let hosts: BTreeSet<String> = references
        .iter()
        .filter_map(|reference| normalized_host(reference))
        .collect();
    urls.iter()
        .take(5)
        .filter_map(|url| normalized_host(url))
        .any(|host| hosts.contains(&host))
}

#[test]
fn the_fixture_describes_the_recorded_run() {
    let fixture = fixture();
    assert_eq!(fixture.version, 1);
    assert!(fixture.source.file.ends_with(".json.gz"));
    assert_eq!(fixture.source.sha256.len(), 64);
    assert_eq!(fixture.queries.len(), fixture.source.questions);
    assert!(
        fixture.source.questions > 80,
        "the snapshot keeps most questions"
    );
    assert!(fixture.source.languages.contains_key("en"));
    assert!(fixture.source.languages.contains_key("ja"));
    let ids: std::collections::BTreeSet<&str> = fixture
        .queries
        .iter()
        .map(|query| query.id.as_str())
        .collect();
    assert_eq!(
        &ids.len(),
        &fixture.queries.len(),
        "question ids are unique"
    );
}

#[test]
fn the_reference_matcher_follows_the_documented_rules() {
    let gold = vec!["https://docs.e.test/3/library/asyncio".to_string()];
    assert_eq!(
        first_hit_rank(&["https://docs.e.test/3/library/asyncio.html"], &gold),
        Some(1)
    );
    assert_eq!(
        first_hit_rank(&["https://docs.e.test/stable/library/asyncio"], &gold),
        Some(1)
    );
    assert_eq!(
        first_hit_rank(&["https://docs.e.test/3/library/asyncio-old"], &gold),
        None
    );
    assert_eq!(
        first_hit_rank(&["https://other.e.test/3/library/asyncio.html"], &gold),
        None
    );
    let with_query = vec!["https://e.test/watch?v=1".to_string()];
    assert_eq!(
        first_hit_rank(&["https://e.test/watch?v=1"], &with_query),
        Some(1)
    );
    assert_eq!(
        first_hit_rank(&["https://e.test/watch?v=2"], &with_query),
        None
    );
}

#[test]
fn the_baseline_replay_is_stable_and_the_defaults_beat_the_recording() {
    let fixture = fixture();
    let replay = run(&fixture, Config::baseline());
    println!("baseline {replay:?}");
    // Term matching is shared, so the replay moves when tokenization does. An
    // unexplained move still has to be noticed.
    let (hit1, hit5, mrr) = REPLAY;
    assert_eq!(replay.all.hit1, hit1, "replayed hit@1 moved");
    assert_eq!(replay.all.hit5, hit5, "replayed hit@5 moved");
    assert!(
        (replay.all.mrr - mrr).abs() < 1e-4,
        "replayed MRR moved: {} vs {mrr}",
        replay.all.mrr
    );
    let shipped = run(&fixture, Config::shipped());
    let recorded = &fixture.baseline;
    assert!(shipped.all.hit1 > recorded.hit1.expect("recorded hit@1"));
    assert!(shipped.all.hit5 > recorded.hit5.expect("recorded hit@5"));
    assert!(shipped.all.mrr > recorded.mrr.expect("recorded MRR"));
}

#[test]
fn a_fixture_with_categories_groups_uncategorized_queries_under_unknown() {
    let mut fixture = fixture();
    fixture.queries.truncate(2);
    fixture.queries[0].category = Some("docs".to_owned());
    fixture.queries[1].category = None;
    let run = run(&fixture, Config::shipped());
    assert_eq!(run.by_category["docs"].questions, 1);
    assert_eq!(run.by_category["unknown"].questions, 1);
}

#[test]
fn the_shipped_defaults_do_not_lower_the_recorded_snapshot() {
    let fixture = fixture();
    let baseline = run(&fixture, Config::baseline());
    let shipped = run(&fixture, Config::shipped());
    println!(
        "offline fixture (reconstructed recording, not live quality): {} questions",
        baseline.all.questions
    );
    print_comparison("all", &baseline.all, &shipped.all);
    for (lang, before) in &baseline.by_language {
        let after = &shipped.by_language[lang];
        print_comparison(lang, before, after);
        assert!(
            after.hit1 >= before.hit1,
            "{lang} hit@1 fell: {} -> {}",
            before.hit1,
            after.hit1
        );
        assert!(
            after.hit5 >= before.hit5,
            "{lang} hit@5 fell: {} -> {}",
            before.hit5,
            after.hit5
        );
        assert!(
            after.mrr >= before.mrr - 1e-9,
            "{lang} MRR fell: {} -> {}",
            before.mrr,
            after.mrr
        );
    }
    for (slice, hit1, hit5, mrr) in SHIPPED_FLOORS {
        let metrics = shipped.by_language.get(slice).unwrap_or(&shipped.all);
        assert!(
            metrics.hit1 >= hit1,
            "{slice} hit@1: {} < {hit1}",
            metrics.hit1
        );
        assert!(
            metrics.hit5 >= hit5,
            "{slice} hit@5: {} < {hit5}",
            metrics.hit5
        );
        assert!(metrics.mrr >= mrr, "{slice} MRR: {} < {mrr}", metrics.mrr);
    }
    if !baseline.by_category.is_empty() {
        println!("by category:");
        for (category, before) in &baseline.by_category {
            print_comparison(category, before, &shipped.by_category[category]);
        }
    }
    assert!(
        shipped.all.hit1 >= baseline.all.hit1,
        "hit@1 fell: {} -> {}",
        baseline.all.hit1,
        shipped.all.hit1
    );
    assert!(
        shipped.all.hit5 >= baseline.all.hit5,
        "hit@5 fell: {} -> {}",
        baseline.all.hit5,
        shipped.all.hit5
    );
    assert!(
        shipped.all.mrr >= baseline.all.mrr - 1e-9,
        "MRR fell: {} -> {}",
        baseline.all.mrr,
        shipped.all.mrr
    );
}

fn print_comparison(label: &str, before: &Metrics, after: &Metrics) {
    let summary = |metrics: &Metrics| {
        let count = metrics.questions;
        format!(
            "hit@1={}/{count} hit@5={}/{count} hit@10={}/{count} domain_hit@5={}/{count} mrr@10={:.4}",
            metrics.hit1, metrics.hit5, metrics.hit10, metrics.domain_hit5, metrics.mrr
        )
    };
    println!(
        "  {label}: before {} | after {}",
        summary(before),
        summary(after)
    );
}

#[test]
fn host_diversity_does_not_lower_the_recorded_snapshot() {
    let fixture = fixture();
    let with_limit = |max_per_domain| {
        run(
            &fixture,
            Config {
                max_per_domain,
                ..Config::shipped()
            },
        )
    };
    let ranked = with_limit(0);
    for limit in 0..=5 {
        let spread = with_limit(limit);
        println!(
            "max_results_per_domain={limit}: reordered={} all hit@1={} hit@5={} mrr@10={:.4}",
            spread.spread, spread.all.hit1, spread.all.hit5, spread.all.mrr
        );
        for (lang, metrics) in &spread.by_language {
            println!(
                "  {lang}: hit@1={} hit@5={} mrr@10={:.4}",
                metrics.hit1, metrics.hit5, metrics.mrr
            );
        }
    }
    let shipped = run(&fixture, Config::shipped());
    let slices = |run: &Run| -> Vec<Metrics> {
        std::iter::once(run.all)
            .chain(run.by_language.values().copied())
            .collect()
    };
    for (before, after) in slices(&ranked).iter().zip(slices(&shipped)) {
        assert!(after.hit1 >= before.hit1, "{before:?} -> {after:?}");
        assert!(after.hit5 >= before.hit5, "{before:?} -> {after:?}");
        assert!(after.mrr >= before.mrr - 1e-9, "{before:?} -> {after:?}");
    }
}
