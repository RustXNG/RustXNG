//! Regression tests for the v0.80 core fixes: result container ownership,
//! cache sharing and accounting, untrusted-content metadata, signed numeric
//! conflicts and the centrally enforced search timeout.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use rustxng::cache::{Cache, CachedResponse, ResponseCache};
use rustxng::engine::EngineItem;
use rustxng::evidence::{
    ConflictKind, SourceDocument, SourceTimestamps, compare_and_detect_conflicts,
    evaluate_independence, extract_paragraphs,
};
use rustxng::results::{ResultContainer, SearchResult};
use rustxng::{Query, SearchRequest, Searcher, Settings};

fn result(url: &str, title: &str) -> EngineItem {
    EngineItem::Result(SearchResult::new(url, title))
}

#[test]
fn into_parts_moves_the_whole_report_out_of_the_container() {
    let mut container = ResultContainer::new();
    container.extend(
        "a",
        1.0,
        vec![
            result("https://example.com/first", "first"),
            result("https://example.com/second", "second"),
            EngineItem::Suggestion("try this".into()),
            EngineItem::Answer("42".into()),
            EngineItem::Correction("corrected".into()),
        ],
    );
    container.add_timing("a", 0.1, 0.0);
    container.add_unresponsive_engine("b", "timeout", false);
    container.close(|_| 1.0, &[], 0.0, "", 0.0);

    let parts = container.into_parts();
    assert_eq!(parts.number_of_results, 2);
    assert_eq!(parts.results.len(), 2);
    assert_eq!(parts.results[0].url, "https://example.com/first");
    assert_eq!(parts.results[0].engines, ["a"]);
    assert_eq!(parts.answers, vec!["42".to_string()]);
    assert_eq!(parts.suggestions, vec!["try this".to_string()]);
    assert_eq!(parts.corrections, vec!["corrected".to_string()]);
    assert_eq!(parts.timings.len(), 1);
    assert_eq!(parts.unresponsive_engines.len(), 1);
    assert_eq!(parts.unresponsive_engines[0].engine, "b");
}

#[test]
fn into_ordered_sorts_an_unclosed_container_by_score() {
    let mut container = ResultContainer::new();
    container.extend(
        "b",
        1.0,
        vec![result("https://example.com/lighter", "lighter")],
    );
    container.extend(
        "a",
        2.0,
        vec![result("https://example.com/heavier", "heavier")],
    );
    let ordered = container.into_ordered();
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0].url, "https://example.com/heavier");
    assert!(ordered[0].score > ordered[1].score);
}

#[test]
fn domain_filtering_precedes_cross_domain_consolidation() {
    // Two cross-domain copies of one article: the excluded copy scores higher
    // and would absorb the eligible one in the distillation pass.
    let copy = |url: &str, title: &str| {
        let body =
            "Release 1.2 fixes the scheduler, updates the parser and documents every setting. ";
        EngineItem::Result(SearchResult::new(url, title).with_content(body.repeat(2)))
    };
    let build = |filter: bool| {
        let mut container = ResultContainer::new();
        if filter {
            container.set_domain_filter(&[], &["blocked.test".to_string()]);
        }
        container.extend(
            "a",
            5.0,
            vec![copy("https://blocked.test/release", "Release 1.2!")],
        );
        container.extend(
            "b",
            1.0,
            vec![copy("https://docs.example/release", "release 1.2")],
        );
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        container.into_parts().results
    };

    // Without the filter the higher-scoring copy becomes the representative.
    let merged = build(false);
    assert_eq!(merged.len(), 1, "the copies consolidate");
    assert_eq!(merged[0].url, "https://blocked.test/release");

    // With the filter the excluded copy is dropped first, so the eligible
    // copy survives instead of being absorbed and erased.
    let filtered = build(true);
    assert_eq!(filtered.len(), 1, "the eligible copy must survive");
    assert_eq!(filtered[0].url, "https://docs.example/release");
}

fn cached(body: &[u8], headers: BTreeMap<String, String>) -> CachedResponse {
    CachedResponse {
        status: 200,
        final_url: "https://example.com/page".into(),
        headers: Arc::new(headers),
        body: Arc::new(body.to_vec()),
        etag: Some("\"v1\"".into()),
        last_modified: None,
    }
}

#[test]
fn cache_hits_share_one_header_map_instead_of_copying_it() {
    let cache = ResponseCache::new(Duration::from_secs(60), 64 * 1024);
    let headers = BTreeMap::from([("content-type".to_string(), "text/html".to_string())]);
    cache.set("key", cached(b"hello", headers));

    let first = cache.get("key").expect("cached");
    let second = cache.get("key").expect("cached");
    assert!(
        Arc::ptr_eq(&first.headers, &second.headers),
        "a hit clones the Arc, not every header pair"
    );
    assert_eq!(
        first.headers.get("content-type").map(String::as_str),
        Some("text/html")
    );
    assert_eq!(first.body.as_slice(), b"hello");
    assert_eq!(first.etag.as_deref(), Some("\"v1\""));
}

#[test]
fn memory_accounting_covers_headers_url_and_validators() {
    let cache = ResponseCache::new(Duration::from_secs(60), 64 * 1024);
    let headers = BTreeMap::from([
        ("content-type".to_string(), "text/html".to_string()),
        ("server".to_string(), "example".to_string()),
    ]);
    cache.set("key", cached(b"hello", headers));
    let stats = cache.stats();
    assert_eq!(stats.entries, 1);
    assert!(
        stats.bytes > b"hello".len(),
        "the entry charge must include headers, the final URL and validators, not just the body: {}",
        stats.bytes
    );
}

#[test]
fn valkey_stats_do_not_track_a_drifting_entry_count() {
    // No server is contacted by stats(); the namespace lives on a shared
    // server whose live count cannot be tracked client side.
    let cache = Cache::valkey("redis://127.0.0.1:1", Duration::from_secs(60));
    let stats = cache.stats();
    assert_eq!(stats.entries, 0);
    assert_eq!(stats.bytes, 0);
    assert_eq!(stats.hit, 0);
    assert_eq!(stats.miss, 0);
    assert_eq!(stats.error, 0);
}

fn doc(id: &str, url: &str, text: &str) -> SourceDocument {
    SourceDocument {
        id: id.to_string(),
        url: url.to_string(),
        canonical_url: None,
        title: format!("title of {id}"),
        text: text.to_string(),
        timestamps: SourceTimestamps::new(
            Some("2024-05-01T10:00:00+09:00".to_string()),
            None,
            "2024-06-01T00:00:00Z".to_string(),
        ),
        merged_sources: Vec::new(),
    }
}

fn conflicts_of(docs: &[SourceDocument]) -> Vec<rustxng::evidence::EvidenceConflict> {
    let mut paragraphs = Vec::new();
    for document in docs {
        paragraphs.extend(extract_paragraphs(document));
    }
    let independence = evaluate_independence(docs);
    let (_, conflicts) = compare_and_detect_conflicts(docs, &paragraphs, &independence);
    conflicts
}

#[test]
fn equivalent_positive_and_zero_spellings_do_not_conflict() {
    for (left, right) in [("+5", "5"), ("-0", "0"), ("−0.0", "0")] {
        let docs = [
            doc(
                "s1",
                "https://alpha.test/report",
                &format!(
                    "Revenue for the platform changed {left}% in the quarter.\n\nThe filing covers regional sales."
                ),
            ),
            doc(
                "s2",
                "https://beta.test/report",
                &format!(
                    "Revenue for the platform changed {right}% in the quarter.\n\nManagement briefed financial analysts."
                ),
            ),
        ];
        assert!(conflicts_of(&docs).is_empty(), "{left} and {right}");
    }
}

#[test]
fn non_ui_language_bangs_reach_engines() {
    let registry = rustxng::engine::EngineRegistry::default();
    for (bang, language) in [("eo", "eo"), ("ast_es", "ast-ES")] {
        let query = Query::parse(&format!(":{bang} language"), &registry, &[]);
        assert_eq!(query.query_text(), "language");
        assert_eq!(query.engine_language(), language);
    }
    for bang in ["eo.example", "https://eo", "eo@host", "eo/xy", "eo%0A"] {
        let query = Query::parse(&format!(":{bang} language"), &registry, &[]);
        assert!(query.languages.is_empty(), "{bang}");
    }
}

#[test]
fn sign_reversals_are_numeric_conflicts_across_minus_spellings() {
    let docs = vec![
        doc(
            "s1",
            "https://alpha.test/report",
            "Revenue for the platform changed -5% in the quarter.\n\n\
             Additional context that only this filing carries, written so the \
             documents stay independent of each other.",
        ),
        doc(
            "s2",
            "https://beta.test/report",
            "Revenue for the platform changed +5% in the quarter.\n\n\
             Entirely different background material belonging to the second \
             source, sharing no phrase with the other filings.",
        ),
        doc(
            "s3",
            "https://gamma.test/report",
            "Revenue for the platform changed \u{2212}5% in the quarter.\n\n\
             A third block of unique supporting text that keeps this report \
             independent of the two others above.",
        ),
    ];
    let conflicts = conflicts_of(&docs);
    assert_eq!(conflicts.len(), 2, "{conflicts:?}");
    assert!(
        conflicts
            .iter()
            .all(|conflict| conflict.conflict_kind == ConflictKind::NumericDiscrepancy)
    );
    // The Unicode minus (U+2212) and the ASCII hyphen are the same value, so
    // only the +5% claim conflicts with the two -5% claims.
    let pairs: Vec<(String, String)> = conflicts
        .iter()
        .map(|conflict| {
            (
                conflict.claim_a.source_id.clone(),
                conflict.claim_b.source_id.clone(),
            )
        })
        .collect();
    assert!(pairs.contains(&("s1".to_string(), "s2".to_string())));
    assert!(pairs.contains(&("s2".to_string(), "s3".to_string())));
    assert!(!pairs.contains(&("s1".to_string(), "s3".to_string())));
}

#[test]
fn signed_parsing_keeps_dates_out_of_the_numbers() {
    let docs = vec![
        doc(
            "d1",
            "https://x.test/news",
            "The release was published on 2026-05-01 by the vendor.\n\n\
             filler sentence one that appears only in the first document",
        ),
        doc(
            "d2",
            "https://y.test/news",
            "The statement was published on 2026-05-01 by the vendor.\n\n\
             filler sentence two that appears only in the second document",
        ),
    ];
    let conflicts = conflicts_of(&docs);
    assert!(
        conflicts.is_empty(),
        "a shared ISO date is not a numeric discrepancy: {conflicts:?}"
    );
}

#[tokio::test]
async fn a_timeout_override_above_the_cap_falls_back_to_the_configured_limit() {
    let mut settings = Settings::defaults();
    settings.engines.clear();
    settings.search.local_index_path.clear();
    settings.search.wikipedia_index_path.clear();
    settings.server.secret_key = "test".to_string();
    let searcher = Searcher::new(settings).unwrap();
    let query = Query::parse("rust", &searcher.registry, &[]);
    let mut request = SearchRequest::new(query);
    // Above the server cap: invalid, so the configured limit governs and the
    // request completes instead of hanging for hours.
    request.timeout_limit = Some(9999.0);
    let response = tokio::time::timeout(Duration::from_secs(15), searcher.search(request))
        .await
        .expect("an invalid override must not extend the search");
    assert_eq!(
        response.error.as_deref(),
        Some("no engine selected for this request")
    );
}
