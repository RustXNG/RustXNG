//! Comprehensive unit and regression tests for `rxng` (ASM + C11 + Rust).

use crate::engines::{self, ParsedEngine};
use crate::ffi::{self, HttpErr, HttpResponse};
use crate::json;
use crate::output;
use crate::rank;
use crate::router;
use crate::types::{EngineErrorKind, EngineId, OutputFormat, QueryCategory, RawResult, SearchReport, SearchRequest, TimeRange};
use crate::words::Words;

fn mock_http(status: i32, body: &str) -> HttpResponse {
    HttpResponse {
        tag: 0,
        err: HttpErr::Ok,
        status_code: status,
        elapsed_ms: 12,
        retry_after_secs: 0,
        body: body.as_bytes().to_vec(),
        effective_url: String::new(),
        location: String::new(),
        set_cookies: Vec::new(),
        error_detail: String::new(),
    }
}

#[test]
fn asm_c11_native_kernels_roundtrip() {
    assert_eq!(ffi::ascii_lower_str("Hello RUSTXNG 世界 123"), "hello rustxng 世界 123");
    assert_eq!(ffi::collapse_ws("  hello\t\n  world \r\n "), "hello world");
    assert_eq!(ffi::memmem_ci(b"Fast AVX2 Engine", b"avx2"), Some(5));
    assert_eq!(ffi::memmem_ci(b"Fast AVX2 Engine", b"missing"), None);

    let cleaned = ffi::html_to_text(
        "<div class='x'>Hello <b>Rust &amp; C11</b><script>alert(1)</script>  世界&#33;</div>",
        256,
    );
    assert_eq!(cleaned, "Hello Rust & C11 世界!");

    // URL unwrapping, arXiv canonicalization, tracking stripping, and SSRF checks.
    let ddg = ffi::normalize_url("//duckduckgo.com/l/?uddg=https%3A%2F%2Fdocs.rs%2Ftokio%2F%3Futm_source%3Dx&rut=1").unwrap();
    assert_eq!(ddg.url, "https://docs.rs/tokio/");
    assert_eq!(ddg.domain, "docs.rs");

    let arxiv = ffi::normalize_url("https://arxiv.org/pdf/2503.12345v2.pdf").unwrap();
    assert_eq!(arxiv.url, "https://arxiv.org/abs/2503.12345");

    assert!(!ffi::is_safe_url("http://127.0.0.1:8080/secret"));
    assert!(!ffi::is_safe_url("http://0x7f.0.0.1/secret"));
    assert!(!ffi::is_safe_url("http://0x7f000001/secret"));
    assert!(!ffi::is_safe_url("http://012.0.0.1/secret"));
    assert!(!ffi::is_safe_url("http://[64:ff9b::127.0.0.1]/secret"));
    assert!(!ffi::is_safe_url("http://[2002:7f00:1::]/secret"));
    assert!(!ffi::is_safe_url("http://198.18.0.1/bench"));
    assert!(!ffi::is_safe_url("http://169.254.169.254/latest/meta-data/"));
    assert!(!ffi::is_safe_url("http://localhost/admin"));
    assert!(!ffi::is_safe_url("https://user:pass@example.com/"));
    assert!(ffi::is_safe_url("https://doc.rust-lang.org/std/"));

    // Leading date extraction and URL date extraction.
    let now = 1_798_329_600i64; // 2026-12-27
    let (iso, off) = ffi::date_take_leading("Nov 7, 2026 ... Detailed explanation.", now).unwrap();
    assert_eq!(iso, "2026-11-07");
    assert_eq!(&"Nov 7, 2026 ... Detailed explanation."[off..], "Detailed explanation.");

    let (iso_ja, _) = ffi::date_take_leading("2日前 - 新しい記事の要約", now).unwrap();
    assert_eq!(iso_ja, "2026-12-25");
    assert_eq!(ffi::date_from_url("https://example.com/blog/2025/04/12/post").as_deref(), Some("2025-04-12"));

    // Hardware SHA-NI (or C11 fallback) PoW solver: verify both difficulty and exact digest replay.
    let (nonce, hex) = ffi::solve_sha256_pow(b"anubis-challenge-test", 4, 0, 500_000).unwrap();
    assert!(hex.starts_with("0000"), "nonce={nonce} hex={hex}");
    assert_eq!(hex.len(), 64);
    let (replay_nonce, replay_hex) =
        ffi::solve_sha256_pow(b"anubis-challenge-test", 0, nonce, 1).unwrap();
    assert_eq!(replay_nonce, nonce);
    assert_eq!(replay_hex, hex);

    // AVX2 RRF batch scoring.
    let mut out = [0.0f64; 5];
    ffi::rrf_score_batch(&[1, 2, 3, 4, 5], &[1.0; 5], &[2.0, 1.5, 1.0, 0.5, 1.0], 6.0, &mut out);
    assert!((out[0] - (2.0 / 7.0)).abs() < 1e-12);
    assert!((out[4] - (1.0 / 11.0)).abs() < 1e-12);
}

#[test]
fn router_and_words_behave_cleanly() {
    let w = Words::of("formal verification of page layout SMT solver Z3 accessibility properties Cassius VizAssert");
    assert!(w.is_long());
    assert_eq!(w.key_query().split_whitespace().count(), 7);

    let p_tech = router::plan(&SearchRequest {
        query: "Rustの所有権".to_owned(),
        ..SearchRequest::default()
    });
    assert_eq!(p_tech.category, QueryCategory::Tech);
    assert!(p_tech.is_japanese);

    let p_ja = router::plan(&SearchRequest {
        query: "確定申告 医療費控除".to_owned(),
        ..SearchRequest::default()
    });
    assert_eq!(p_ja.category, QueryCategory::JaGeneral);

    let p_fresh = router::plan(&SearchRequest {
        query: "日銀 政策金利".to_owned(),
        time_range: TimeRange::Day,
        ..SearchRequest::default()
    });
    assert!(p_fresh.primary.contains(&EngineId::GoogleNews));

    let sq = router::second_query(
        &SearchRequest {
            query: "nginx try_files".to_owned(),
            ..SearchRequest::default()
        },
        QueryCategory::Tech,
        true,
    );
    assert_eq!(sq.as_deref(), Some("nginx try_files documentation"));
}

#[test]
fn yahoo_jp_brave_and_bing_parsers_handle_real_markup_and_reject_decoys() {
    let yj_html = r#"<html><body>
        <div class="sw-Card Algo">
          <div class="sw-Card__title"><a class="sw-Card__titleInner" href="https://www.nta.go.jp/taxes/1120.htm">
            <h3 class="sw-Card__titleMain">医療費控除｜国税庁</h3>
          </a></div>
          <p class="sw-Card__summary">医療費を支払ったときの控除手続き。</p>
        </div>
        <div class="sw-Card Ad"><a class="sw-Card__titleInner" href="https://ad.example.com">広告</a></div>
    </body></html>"#;
    match engines::parse_response(EngineId::YahooJp, "医療費控除", true, false, &mock_http(200, yj_html)) {
        ParsedEngine::Ok { results, .. } => {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].url, "https://www.nta.go.jp/taxes/1120.htm");
            assert_eq!(results[0].title, "医療費控除｜国税庁");
        }
        ParsedEngine::Err(e) => panic!("unexpected yahoo_jp err: {e:?}"),
    }

    let brave_html = r#"<html><body><div id="results">
        <div class="snippet svelte-x" data-pos="0" data-type="web">
          <a href="/go/v1/abc123" class="svelte-y l1">
            <cite class="snippet-url">https://www.nushell.sh › book</cite>
            <div class="title search-snippet-title">Nushell Book</div>
          </a>
          <div class="generic-snippet"><div class="content">A new type of shell written in Rust.</div></div>
        </div>
    </div></body></html>"#;
    match engines::parse_response(EngineId::Brave, "nushell", false, false, &mock_http(200, brave_html)) {
        ParsedEngine::Ok { results, .. } => {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].url, "https://search.brave.com/go/v1/abc123");
            assert_eq!(results[0].host_hint, "www.nushell.sh");
        }
        ParsedEngine::Err(e) => panic!("unexpected brave err: {e:?}"),
    }

    // Regression test for Bing decoy/adult poisoning on "What is the history behind nushell?".
    let bing_decoy = r#"<html><body><ol id="b_results">
        <li class="b_algo"><h2><a href="https://ec.example.jp/yor">ヨル・フォージャー</a></h2><div class="b_caption"><p>スパイファミリー同人</p></div></li>
        <li class="b_algo"><h2><a href="https://jp.pornhub.com/video">Yor Forger gets caught</a></h2><div class="b_caption"><p>unrelated video</p></div></li>
        <li class="b_algo"><h2><a href="https://www.dmm.co.jp/dc/doujin/123">エロ同人版 スパイファミリー</a></h2><div class="b_caption"><p>同人誌</p></div></li>
    </ol></body></html>"#;
    match engines::parse_response(
        EngineId::Bing,
        "What is the history behind nushell?",
        false,
        false,
        &mock_http(200, bing_decoy),
    ) {
        ParsedEngine::Err(f) => assert_eq!(f.kind, EngineErrorKind::Blocked),
        ParsedEngine::Ok { results, .. } => panic!("decoy SERP leaked: {results:?}"),
    }
}

#[test]
fn ranker_puts_primary_docs_first_and_filters_unsolicited_adult_spam() {
    let req = SearchRequest {
        query: "What is the history behind nushell?".to_owned(),
        ..SearchRequest::default()
    };
    let raw = vec![
        RawResult {
            url: "https://jp.pornhub.com/view_video.php?viewkey=abc".to_owned(),
            title: "Yor Forger video".to_owned(),
            content: "unrelated".to_owned(),
            engine: EngineId::Bing,
            position: 1,
            published_date: None,
            host_hint: String::new(),
            is_second_query: false,
        },
        RawResult {
            url: "https://www.dmm.co.jp/dc/doujin/-/detail/123".to_owned(),
            title: "エロ同人版 スパイファミリー".to_owned(),
            content: "unrelated".to_owned(),
            engine: EngineId::Bing,
            position: 2,
            published_date: None,
            host_hint: String::new(),
            is_second_query: false,
        },
        RawResult {
            url: "https://www.nushell.sh/blog/2019-08-23-introducing-nushell.html".to_owned(),
            title: "Introducing Nushell".to_owned(),
            content: "Nushell started in 2019 by Jonathan Turner and Yehuda Katz.".to_owned(),
            engine: EngineId::YahooJp,
            position: 2,
            published_date: None,
            host_hint: String::new(),
            is_second_query: false,
        },
        RawResult {
            url: "https://en.wikipedia.org/wiki/Shell_(computing)".to_owned(),
            title: "Shell (computing) - Wikipedia".to_owned(),
            content: "Command line shells including Bash and Nushell.".to_owned(),
            engine: EngineId::Wikipedia,
            position: 1,
            published_date: None,
            host_hint: String::new(),
            is_second_query: false,
        },
    ];
    let ranked = rank::rank_results(&req, QueryCategory::Tech, &raw, 1_798_329_600);
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].domain, "nushell.sh");
    assert_eq!(ranked[0].published_date.as_deref(), Some("2019-08-23"));
    assert!(!ranked.iter().any(|r| r.domain.contains("pornhub") || r.domain.contains("dmm")));

    let rep = SearchReport {
        query: req.query.clone(),
        category: QueryCategory::Tech,
        elapsed_ms: 42,
        results: ranked,
        engines_ok: vec![EngineId::YahooJp, EngineId::Wikipedia],
        failures: Vec::new(),
        instant_answers: Vec::new(),
    };
    let rendered = output::format_report(&rep, OutputFormat::Json, true);
    let parsed = json::parse(rendered.as_bytes()).unwrap();
    assert_eq!(parsed.get("number_of_results").and_then(json::Json::as_u64), Some(2));
}

#[test]
fn json_requires_exactly_one_root_value() {
    assert!(json::parse(b" {} \n\t\r").is_some());
    for invalid in ["{}[]", "true!", "123 456", r#""ok"garbage"#] {
        assert!(json::parse(invalid.as_bytes()).is_none());
    }
}
