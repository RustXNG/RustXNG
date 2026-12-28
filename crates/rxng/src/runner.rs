//! Single-thread `curl_multi` batch orchestrator with SQLite WAL guard, identity rotation,
//! predictive hedging, sub-millisecond early-stop cancellation, and relay resolution.

use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::engines::{self, ParsedEngine, RelayResolution};
use crate::ffi::{self, GuardDb, HttpIdentity, HttpPool, ReserveStatus};
use crate::json::{self, Json};
use crate::rank;
use crate::router;
use crate::types::{
    EngineErrorKind, EngineFailure, EngineId, FreshnessSupport, RawResult, SearchReport,
    SearchRequest, TimeRange,
};

const CACHE_TTL_SECS: u32 = 600;
const RELAY_CACHE_TTL_SECS: u32 = 86_400;
const BUSY_WINDOW_SECS: u32 = 300;
const YAHOO_SECOND_QUERY_BUSY_CAP: u32 = 14;
const YAHOO_SECOND_QUERY_LATENCY_MS: u32 = 1_500;

pub struct SearchContext {
    pub pool: HttpPool,
    pub guard: Option<GuardDb>,
}

impl SearchContext {
    pub fn new(state_dir: Option<&str>) -> Self {
        let pool = HttpPool::new(16);
        let guard = resolve_db_path(state_dir).and_then(|p| GuardDb::open(&p));
        Self { pool, guard }
    }
}

pub fn resolve_db_path(state_dir: Option<&str>) -> Option<String> {
    if let Some(dir) = state_dir {
        if !dir.is_empty() {
            return Some(format!("{}/state-v1.sqlite3", dir.trim_end_matches('/')));
        }
    }
    if let Ok(dir) = std::env::var("RXNG_STATE_DIR") {
        if !dir.is_empty() {
            return Some(format!("{}/state-v1.sqlite3", dir.trim_end_matches('/')));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            return Some(format!(
                "{}/rxng/state-v1.sqlite3",
                xdg.trim_end_matches('/')
            ));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return Some(format!(
                "{}/.cache/rxng/state-v1.sqlite3",
                home.trim_end_matches('/')
            ));
        }
    }
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        if !rt.is_empty() {
            return Some(format!(
                "{}/rxng/state-v1.sqlite3",
                rt.trim_end_matches('/')
            ));
        }
    }
    None
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn cache_key(
    engine: EngineId,
    is_ja: bool,
    tr: TimeRange,
    query: &str,
    include_domains: &[String],
) -> String {
    let eff = engines::effective_query(engine, query, include_domains);
    format!(
        "{}|{}|{}|{}",
        engine.as_str(),
        if is_ja { "ja" } else { "en" },
        tr.as_str(),
        eff
    )
}

fn serialize_raw_cache(items: &[RawResult]) -> Vec<u8> {
    let mut out = String::with_capacity(items.len() * 160);
    out.push('[');
    for (i, it) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"u\":");
        json::push_escaped(&mut out, &it.url);
        out.push_str(",\"t\":");
        json::push_escaped(&mut out, &it.title);
        out.push_str(",\"c\":");
        json::push_escaped(&mut out, &it.content);
        out.push_str(&format!(",\"p\":{}", it.position));
        if let Some(ref d) = it.published_date {
            out.push_str(",\"d\":");
            json::push_escaped(&mut out, d);
        }
        if !it.host_hint.is_empty() {
            out.push_str(",\"h\":");
            json::push_escaped(&mut out, &it.host_hint);
        }
        out.push('}');
    }
    out.push(']');
    out.into_bytes()
}

fn deserialize_raw_cache(
    bytes: &[u8],
    engine: EngineId,
    is_second_query: bool,
) -> Option<Vec<RawResult>> {
    let Json::Arr(arr) = json::parse(bytes)? else {
        return None;
    };
    let mut out = Vec::with_capacity(arr.len());
    for it in arr {
        let url = it.get_str("u")?.to_owned();
        let title = it.get_str("t")?.to_owned();
        let content = it.get_str("c").unwrap_or("").to_owned();
        let position = it.get("p").and_then(Json::as_u64).unwrap_or(1) as usize;
        let published_date = it.get_str("d").map(str::to_owned);
        let host_hint = it.get_str("h").unwrap_or("").to_owned();
        out.push(RawResult {
            url,
            title,
            content,
            engine,
            position,
            published_date,
            host_hint,
            is_second_query,
        });
    }
    Some(out)
}

#[derive(Clone)]
struct Job {
    engine: EngineId,
    query: String,
    is_second_query: bool,
    identity: HttpIdentity,
    cookie: Option<String>,
    token: Option<String>,
}

pub fn execute_search(ctx: &SearchContext, req: &SearchRequest) -> SearchReport {
    let started = Instant::now();
    let now_sec = now_unix_secs();
    let plan = router::plan(req);
    let explicit_engines = !req.engines.is_empty();

    let mut raw_results: Vec<RawResult> = Vec::new();
    let mut engines_ok: Vec<EngineId> = Vec::new();
    let mut failures: Vec<EngineFailure> = Vec::new();

    // Run zero-network doc_catalog immediately.
    if plan.primary.contains(&EngineId::DocCatalog) {
        if req.time_range != TimeRange::Any && explicit_engines {
            failures.push(EngineFailure {
                engine: EngineId::DocCatalog,
                kind: EngineErrorKind::Unsupported,
                detail: "does not support freshness filter".to_owned(),
                http_status: 0,
                elapsed_ms: 0,
                retry_after_secs: 0,
            });
        } else if req.time_range == TimeRange::Any {
            if let ParsedEngine::Ok { results, .. } =
                engines::run_doc_catalog(&req.query, req.max_results)
            {
                engines_ok.push(EngineId::DocCatalog);
                raw_results.extend(results);
            }
        }
    }

    // Check if primary general-web engines are all on cooldown -> promote fallback into Wave 1.
    let mut wave1: Vec<EngineId> = plan
        .primary
        .iter()
        .copied()
        .filter(|e| *e != EngineId::DocCatalog)
        .collect();
    let mut wave2: Vec<EngineId> = plan.fallback.clone();

    let primary_web_healthy = wave1.iter().any(|e| {
        if !e.searches_web() {
            return false;
        }
        ctx.guard
            .as_ref()
            .is_none_or(|g| g.peek(e.as_str(), BUSY_WINDOW_SECS).status != ReserveStatus::Cooldown)
    });
    let mut promoted_fallback = false;
    if !explicit_engines && !primary_web_healthy && !wave2.is_empty() {
        promoted_fallback = true;
        for fb in wave2.drain(..) {
            if !wave1.contains(&fb) {
                wave1.push(fb);
            }
        }
    }

    // Decide whether to attach Yahoo! JAPAN second query (docs boost / long-query shortening).
    let brave_asked = wave1.contains(&EngineId::Brave)
        && ctx.guard.as_ref().is_none_or(|g| {
            g.peek(EngineId::Brave.as_str(), BUSY_WINDOW_SECS).status != ReserveStatus::Cooldown
        });
    let yahoo_throttled = ctx.guard.as_ref().is_some_and(|g| {
        let busy = g.peek(EngineId::YahooJp.as_str(), BUSY_WINDOW_SECS).busy_count
            >= YAHOO_SECOND_QUERY_BUSY_CAP;
        let latency = g.get_latency(EngineId::YahooJp.as_str());
        busy || (latency > 0 && latency >= YAHOO_SECOND_QUERY_LATENCY_MS)
    });
    let second_q = if wave1.contains(&EngineId::YahooJp) && !yahoo_throttled {
        router::second_query(req, plan.category, brave_asked)
    } else {
        None
    };

    let target_count = req.max_results.clamp(1, 6);
    let first_wave = if explicit_engines {
        Wave::Explicit
    } else if promoted_fallback {
        Wave::Promoted
    } else {
        Wave::Primary
    };
    let search_budget_ms = if explicit_engines {
        req.timeout_ms.clamp(1_500, 15_000)
    } else {
        req.timeout_ms.clamp(1_500, 2_800)
    };
    let search_deadline = started + std::time::Duration::from_millis(search_budget_ms as u64);

    run_wave(
        ctx,
        req,
        plan.category,
        plan.is_japanese,
        &wave1,
        second_q.as_deref(),
        first_wave,
        target_count,
        search_deadline,
        &mut raw_results,
        &mut engines_ok,
        &mut failures,
    );

    // Filter by freshness date for `by_date` engines before deciding fallback.
    if let Some(max_age) = req.time_range.max_age_secs() {
        retain_recent(&mut raw_results, now_sec, max_age);
    }

    // Trigger Wave 2 fallback if too few results OR no general-web engine answered.
    let web_answered = engines_ok.iter().any(|e| e.searches_web());
    let may_fallback = !explicit_engines && !wave2.is_empty();
    let preliminary = (may_fallback && web_answered)
        .then(|| rank::rank_results(req, plan.category, &raw_results, now_sec));
    let mut ranked = if may_fallback && preliminary.as_ref().is_none_or(|r| r.len() < target_count)
    {
        run_wave(
            ctx,
            req,
            plan.category,
            plan.is_japanese,
            &wave2,
            None,
            Wave::Fallback,
            target_count,
            search_deadline,
            &mut raw_results,
            &mut engines_ok,
            &mut failures,
        );
        if let Some(max_age) = req.time_range.max_age_secs() {
            retain_recent(&mut raw_results, now_sec, max_age);
        }
        rank::rank_results(req, plan.category, &raw_results, now_sec)
    } else {
        preliminary.unwrap_or_else(|| rank::rank_results(req, plan.category, &raw_results, now_sec))
    };
    if resolve_top_relays(ctx, req, &mut raw_results, &ranked, &mut failures) {
        ranked = rank::rank_results(req, plan.category, &raw_results, now_sec);
    }

    let elapsed_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    let instant_answers = engines::compute_instant_answers(&req.query, &ranked);
    SearchReport {
        query: req.query.clone(),
        category: plan.category,
        elapsed_ms,
        results: ranked,
        engines_ok,
        failures,
        instant_answers,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wave {
    Primary,
    Promoted,
    Fallback,
    Explicit,
}

impl Wave {
    fn deadline_ms(self, timeout_ms: u32) -> u32 {
        match self {
            Self::Explicit => timeout_ms.clamp(1_500, 15_000),
            Self::Primary | Self::Promoted => timeout_ms.clamp(1_200, 2_200),
            Self::Fallback => timeout_ms.clamp(1_200, 2_000),
        }
    }

    fn wait_ms(self, elapsed: u32, distinct_web_ok: usize, total_primary_web: usize) -> i32 {
        let (min_floor_ms, grace_ms): (u32, u32) = match self {
            Self::Explicit => return -1,
            Self::Primary => (460, 100),
            Self::Promoted => (640, 110),
            Self::Fallback => (580, 100),
        };
        if distinct_web_ok >= 2 || distinct_web_ok >= total_primary_web {
            return if elapsed >= 480 { 0 } else { 35 };
        }
        min_floor_ms.saturating_sub(elapsed).max(grace_ms) as i32
    }
}

fn is_academic_engine(engine: EngineId) -> bool {
    matches!(
        engine,
        EngineId::Arxiv
            | EngineId::OpenAlex
            | EngineId::EuropePmc
            | EngineId::Dblp
            | EngineId::SemanticScholar
    )
}

#[allow(clippy::too_many_arguments)]
fn run_wave(
    ctx: &SearchContext,
    req: &SearchRequest,
    category: crate::types::QueryCategory,
    is_japanese: bool,
    engines_list: &[EngineId],
    second_query: Option<&str>,
    wave: Wave,
    target_count: usize,
    search_deadline: Instant,
    raw_results: &mut Vec<RawResult>,
    engines_ok: &mut Vec<EngineId>,
    failures: &mut Vec<EngineFailure>,
) {
    let explicit_engines = wave == Wave::Explicit;
    let mut batch_jobs = Vec::new();
    let mut req_specs = Vec::new();
    let mut multistep_jobs: Vec<Job> = Vec::new();
    let mut max_sleep_ms: u32 = 0;

    // Prepare jobs: check freshness support, 10-min cache, and SQLite guard reservation.
    let mut planned_engines: Vec<EngineId> = engines_list.to_vec();
    let mut specs_to_plan: Vec<(EngineId, String, bool, bool)> = engines_list
        .iter()
        .map(|&e| (e, req.query.clone(), false, false))
        .collect();
    if let Some(sq) = second_query {
        specs_to_plan.push((EngineId::YahooJp, sq.to_owned(), true, false));
    }

    let mut plan_idx = 0usize;
    while plan_idx < specs_to_plan.len() {
        let (engine, query_str, is_second, is_sub) = specs_to_plan[plan_idx].clone();
        plan_idx += 1;

        if !is_second && engines_ok.contains(&engine) {
            continue;
        }
        if req.time_range != TimeRange::Any && engine.freshness() == FreshnessSupport::Unsupported {
            if !is_sub {
                failures.push(EngineFailure {
                    engine,
                    kind: EngineErrorKind::Unsupported,
                    detail: "freshness filter unsupported".to_owned(),
                    http_status: 0,
                    elapsed_ms: 0,
                    retry_after_secs: 0,
                });
            }
            continue;
        }

        // Check 10-minute query cache first (unless --no-cache).
        let ckey = cache_key(
            engine,
            is_japanese,
            req.time_range,
            &query_str,
            &req.include_domains,
        );
        if !req.no_cache {
            if let Some(cached) = ctx.guard.as_ref().and_then(|g| g.cache_get(&ckey)) {
                if let Some(items) = deserialize_raw_cache(&cached, engine, is_second) {
                    if !items.is_empty() {
                        if !engines_ok.contains(&engine) {
                            engines_ok.push(engine);
                        }
                        raw_results.extend(items);
                        continue;
                    }
                }
            }
        }

        // Reserve rate-limit slot in SQLite WAL guard.
        // Paired second query shares the same batch without extra synchronous pre-batch sleep,
        // while still incrementing window & 5-minute busy counters.
        let (base_spacing, win_s, win_max) = engine.guard_policy();
        let spacing = if is_second { 0 } else { base_spacing };
        let max_wait = if explicit_engines {
            60_000
        } else if engine == EngineId::YahooJp {
            450
        } else {
            100
        };

        let mut identity = if engine.uses_browser_identity() {
            HttpIdentity::Chrome
        } else {
            HttpIdentity::Api
        };

        if let Some(ref g) = ctx.guard {
            let res = g.reserve(
                engine.as_str(),
                spacing,
                win_s,
                win_max,
                BUSY_WINDOW_SECS,
                max_wait,
            );
            match res.status {
                ReserveStatus::Ok => {
                    max_sleep_ms = max_sleep_ms.max(res.wait_ms);
                    if engine.uses_browser_identity() {
                        identity = HttpIdentity::from_u32(res.identity);
                    }
                }
                ReserveStatus::Cooldown => {
                    if !is_second && !is_sub {
                        failures.push(EngineFailure {
                            engine,
                            kind: EngineErrorKind::Cooldown,
                            detail: format!(
                                "cooldown ({}s left)",
                                res.retry_after_ms.div_ceil(1000)
                            ),
                            http_status: 0,
                            elapsed_ms: 0,
                            retry_after_secs: res.retry_after_ms.div_ceil(1000),
                        });
                    }
                    if !explicit_engines && !is_second && engine.searches_web() {
                        if let Some(sub) = next_web_substitute(
                            req,
                            is_japanese,
                            &planned_engines,
                            engines_ok,
                        ) {
                            planned_engines.push(sub);
                            specs_to_plan.push((sub, req.query.clone(), false, true));
                        }
                    }
                    continue;
                }
                ReserveStatus::Busy => {
                    if !is_second && !is_sub {
                        failures.push(EngineFailure {
                            engine,
                            kind: EngineErrorKind::Cooldown,
                            detail: format!("spacing/quota busy ({}ms)", res.wait_ms),
                            http_status: 0,
                            elapsed_ms: 0,
                            retry_after_secs: res.retry_after_ms.div_ceil(1000),
                        });
                    }
                    if !explicit_engines && !is_second && engine.searches_web() {
                        if let Some(sub) = next_web_substitute(
                            req,
                            is_japanese,
                            &planned_engines,
                            engines_ok,
                        ) {
                            planned_engines.push(sub);
                            specs_to_plan.push((sub, req.query.clone(), false, true));
                        }
                    }
                    continue;
                }
                ReserveStatus::Error => {}
            }
        }

        let cookie = ctx
            .guard
            .as_ref()
            .and_then(|g| g.get_session(engine.as_str(), "cookie"));
        let token = ctx
            .guard
            .as_ref()
            .and_then(|g| g.get_session(engine.as_str(), "token"));

        let job = Job {
            engine,
            query: query_str.clone(),
            is_second_query: is_second,
            identity,
            cookie: cookie.clone(),
            token,
        };

        let tag = batch_jobs.len() as u32;
        if let Some(spec) =
            engines::build_single_req(tag, engine, &query_str, req, is_japanese, identity, cookie)
        {
            batch_jobs.push(job);
            req_specs.push(spec);
        } else if matches!(engine, EngineId::Ddg | EngineId::Startpage) {
            multistep_jobs.push(job);
        }
    }

    if max_sleep_ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(max_sleep_ms as u64));
    }

    if !batch_jobs.is_empty() {
        let wave_start = Instant::now();
        let rem_search_ms = search_deadline
            .saturating_duration_since(wave_start)
            .as_millis()
            .min(u32::MAX as u128) as u32;
        let deadline_ms = if explicit_engines {
            wave.deadline_ms(req.timeout_ms)
        } else {
            wave.deadline_ms(req.timeout_ms).min(rem_search_ms.max(800))
        };
        let elapsed_ms = || wave_start.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let total_primary_web = batch_jobs
            .iter()
            .filter(|job| !job.is_second_query && job.engine.searches_web())
            .count();
        let has_academic_in_batch = category == crate::types::QueryCategory::Academic
            && batch_jobs.iter().any(|job| is_academic_engine(job.engine));
        let mut parsed_slots: Vec<Option<ParsedEngine>> =
            (0..batch_jobs.len()).map(|_| None).collect();
        let mut web_ok = [false; EngineId::ALL.len()];
        let mut distinct_web_ok = 0usize;
        let mut primary_web_results = 0usize;
        let mut academic_ok = false;

        let resps = ctx.pool.exec_batch(&req_specs, deadline_ms, |resp| {
            let idx = resp.tag as usize;
            let Some(job) = batch_jobs.get(idx) else {
                return -1;
            };
            let parsed = engines::parse_response(
                job.engine,
                &job.query,
                is_japanese,
                job.is_second_query,
                resp,
            );
            if let ParsedEngine::Ok { results, .. } = &parsed {
                if !results.is_empty() {
                    if is_academic_engine(job.engine) {
                        academic_ok = true;
                    }
                    if !job.is_second_query && job.engine.searches_web() {
                        primary_web_results += results.len();
                        if !web_ok[job.engine as usize] {
                            web_ok[job.engine as usize] = true;
                            distinct_web_ok += 1;
                        }
                    }
                }
            }
            parsed_slots[idx] = Some(parsed);
            if distinct_web_ok > 0 && primary_web_results >= target_count {
                let elapsed = elapsed_ms();
                if has_academic_in_batch && !academic_ok && elapsed < 850 {
                    return 850_u32.saturating_sub(elapsed).max(120) as i32;
                }
                return wave.wait_ms(elapsed, distinct_web_ok, total_primary_web);
            }
            -1
        });
        drop(req_specs);

        // Release response bodies before retries and apply outcomes in dispatch order.
        let mut outcomes = Vec::with_capacity(batch_jobs.len());
        let mut retry_specs = Vec::new();
        for (idx, resp) in resps.into_iter().enumerate() {
            let job = &batch_jobs[idx];
            let parsed = parsed_slots[idx].take().unwrap_or_else(|| {
                engines::parse_response(
                    job.engine,
                    &job.query,
                    is_japanese,
                    job.is_second_query,
                    &resp,
                )
            });

            if job.engine.uses_browser_identity()
                && matches!(&parsed, ParsedEngine::Err(f) if matches!(
                    f.kind, EngineErrorKind::Blocked | EngineErrorKind::RateLimited
                ))
                && deadline_ms.saturating_sub(elapsed_ms()) > 300
            {
                let current = job.identity.to_guard_u32();
                let next = ctx.guard.as_ref().map_or((current + 1) % 3, |g| {
                    g.forget_session(job.engine.as_str());
                    g.rotate_identity(job.engine.as_str(), current)
                });
                if let Some(spec) = engines::build_single_req(
                    idx as u32,
                    job.engine,
                    &job.query,
                    req,
                    is_japanese,
                    HttpIdentity::from_u32(next),
                    None,
                ) {
                    retry_specs.push(spec);
                }
            }
            outcomes.push((parsed, job.identity, resp.elapsed_ms));
        }

        drop(parsed_slots);
        let rem_ms = deadline_ms.saturating_sub(elapsed_ms());
        if !retry_specs.is_empty() && rem_ms > 0 {
            let retries = ctx.pool.exec_batch(&retry_specs, rem_ms.min(900), |_| -1);
            for (spec, resp) in retry_specs.iter().zip(retries) {
                let idx = spec.tag as usize;
                let job = &mut batch_jobs[idx];
                job.cookie = None;
                let parsed = engines::parse_response(
                    job.engine,
                    &job.query,
                    is_japanese,
                    job.is_second_query,
                    &resp,
                );
                outcomes[idx] = (parsed, spec.identity, resp.elapsed_ms);
            }
        }

        for (job, (parsed, used_identity, latency)) in batch_jobs.iter().zip(outcomes) {
            apply_engine_outcome(
                ctx,
                job,
                used_identity,
                req,
                is_japanese,
                parsed,
                latency,
                raw_results,
                engines_ok,
                failures,
            );
        }
    }

    // Run multi-step engines (Startpage with SHA-NI PoW / DuckDuckGo d.js) within remaining budget.
    let need_multistep = explicit_engines
        || !engines_ok.iter().any(|e| e.searches_web())
        || raw_results.len() < target_count;
    if need_multistep {
        for job in &multistep_jobs {
            if !explicit_engines
                && engines_ok.iter().any(|e| e.searches_web())
                && raw_results.len() >= target_count
            {
                break;
            }
            let rem_ms = search_deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(u32::MAX as u128) as u32;
            if !explicit_engines && rem_ms < 400 {
                break;
            }
            let mut step_req = req.clone();
            if !explicit_engines {
                step_req.timeout_ms = req.timeout_ms.min(rem_ms.clamp(500, 1_800));
            }
            let t0 = Instant::now();
            let mut used_identity = job.identity;
            let mut outcome = run_multistep_once(
                ctx,
                job,
                &step_req,
                is_japanese,
                used_identity,
                job.cookie.clone(),
                job.token.clone(),
            );
            // Retry once with rotated browser identity if refused and budget allows.
            if let ParsedEngine::Err(ref f) = outcome {
                let retry_rem = search_deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(u32::MAX as u128) as u32;
                if (explicit_engines || retry_rem >= 600)
                    && matches!(
                        f.kind,
                        EngineErrorKind::Blocked | EngineErrorKind::RateLimited
                    )
                {
                    if !explicit_engines {
                        step_req.timeout_ms = req.timeout_ms.min(retry_rem.min(1_200));
                    }
                    let next_id_num =
                        ctx.guard
                            .as_ref()
                            .map_or((job.identity.to_guard_u32() + 1) % 3, |g| {
                                g.forget_session(job.engine.as_str());
                                g.rotate_identity(job.engine.as_str(), job.identity.to_guard_u32())
                            });
                    used_identity = HttpIdentity::from_u32(next_id_num);
                    outcome = run_multistep_once(
                        ctx,
                        job,
                        &step_req,
                        is_japanese,
                        used_identity,
                        None,
                        None,
                    );
                }
            }
            let elapsed = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
            apply_engine_outcome(
                ctx,
                job,
                used_identity,
                req,
                is_japanese,
                outcome,
                elapsed,
                raw_results,
                engines_ok,
                failures,
            );
        }
    }
}

fn next_web_substitute(
    req: &SearchRequest,
    is_japanese: bool,
    planned: &[EngineId],
    engines_ok: &[EngineId],
) -> Option<EngineId> {
    let domain_scoped = !req.include_domains.is_empty() || router::has_site_operator(&req.query);
    [EngineId::Bing, EngineId::Mwmbl]
        .into_iter()
        .find(|&cand| {
            !(is_japanese && cand == EngineId::Mwmbl)
                && !planned.contains(&cand)
                && !engines_ok.contains(&cand)
                && (req.time_range == TimeRange::Any
                    || cand.freshness() != FreshnessSupport::Unsupported)
                && (!domain_scoped || cand.supports_site_op())
        })
}

fn run_multistep_once(
    ctx: &SearchContext,
    job: &Job,
    req: &SearchRequest,
    is_japanese: bool,
    identity: HttpIdentity,
    cookie: Option<String>,
    token: Option<String>,
) -> ParsedEngine {
    match job.engine {
        EngineId::Startpage => engines::run_startpage(
            &ctx.pool,
            &job.query,
            req,
            is_japanese,
            identity,
            cookie,
            token,
        ),
        EngineId::Ddg => {
            engines::run_ddg(&ctx.pool, &job.query, req, is_japanese, identity, cookie)
        }
        _ => ParsedEngine::Err(EngineFailure {
            engine: job.engine,
            kind: EngineErrorKind::Unsupported,
            detail: "unsupported multistep engine".to_owned(),
            http_status: 0,
            elapsed_ms: 0,
            retry_after_secs: 0,
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_engine_outcome(
    ctx: &SearchContext,
    job: &Job,
    used_identity: HttpIdentity,
    req: &SearchRequest,
    is_japanese: bool,
    outcome: ParsedEngine,
    elapsed_ms: u32,
    raw_results: &mut Vec<RawResult>,
    engines_ok: &mut Vec<EngineId>,
    failures: &mut Vec<EngineFailure>,
) {
    match outcome {
        ParsedEngine::Ok {
            results,
            set_cookies,
            session_token,
        } => {
            if let Some(ref g) = ctx.guard {
                g.record_ok(job.engine.as_str(), used_identity.to_guard_u32());
                g.record_latency(job.engine.as_str(), elapsed_ms);
                if !set_cookies.is_empty() {
                    let existing = job.cookie.as_deref().unwrap_or("");
                    let merged = engines::merge_cookies(existing, &set_cookies);
                    if !merged.is_empty() {
                        g.set_session(job.engine.as_str(), "cookie", &merged, 1_800);
                    }
                }
                if let Some(tok) = session_token {
                    g.set_session(job.engine.as_str(), "token", &tok, 900);
                }
                let ckey = cache_key(
                    job.engine,
                    is_japanese,
                    req.time_range,
                    &job.query,
                    &req.include_domains,
                );
                g.cache_put(&ckey, &serialize_raw_cache(&results), CACHE_TTL_SECS);
            }
            if !engines_ok.contains(&job.engine) {
                engines_ok.push(job.engine);
            }
            raw_results.extend(results);
        }
        ParsedEngine::Err(fail) => {
            if let Some(ref g) = ctx.guard {
                match fail.kind {
                    EngineErrorKind::RateLimited => {
                        g.record_refusal(job.engine.as_str(), 1, fail.retry_after_secs);
                    }
                    EngineErrorKind::Blocked => {
                        g.record_refusal(job.engine.as_str(), 2, fail.retry_after_secs);
                    }
                    _ => {}
                }
            }
            if !job.is_second_query {
                failures.push(fail);
            }
        }
    }
}

fn retain_recent(items: &mut Vec<RawResult>, now_sec: i64, max_age_secs: i64) {
    let cutoff = now_sec - max_age_secs;
    items.retain(|it| {
        if it.engine.freshness() != FreshnessSupport::ByDate {
            return true;
        }
        let Some(ref d) = it.published_date else {
            return false;
        };
        let Some(iso) = ffi::date_normalize(d, now_sec) else {
            return false;
        };
        parse_iso_to_epoch(&iso).is_some_and(|ts| ts >= cutoff)
    });
}

fn parse_iso_to_epoch(iso: &str) -> Option<i64> {
    if iso.len() < 4 {
        return None;
    }
    let y: i64 = iso.get(0..4)?.parse().ok()?;
    let m: i64 = iso.get(5..7).and_then(|s| s.parse().ok()).unwrap_or(1);
    let d: i64 = iso.get(8..10).and_then(|s| s.parse().ok()).unwrap_or(1);
    // Howard Hinnant civil-to-days algorithm.
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400)
}

/// Resolves up to six uncached relays under one shared deadline.
fn resolve_top_relays(
    ctx: &SearchContext,
    req: &SearchRequest,
    raw_results: &mut [RawResult],
    ranked: &[crate::types::RankedResult],
    failures: &mut Vec<EngineFailure>,
) -> bool {
    let mut relay_targets = ranked.iter().filter(|r| r.relayed).peekable();
    if relay_targets.peek().is_none() {
        return false;
    }

    // Detect ambiguous (host, title) pairs so we never cache colliding relay keys.
    let mut pair_counts: HashMap<(String, String), usize> = HashMap::new();
    for r in raw_results.iter().filter(|it| rank::is_relay_url(&it.url)) {
        *pair_counts
            .entry((
                rank::hint_domain(&r.host_hint),
                ffi::ascii_lower_str(r.title.trim()),
            ))
            .or_insert(0) += 1;
    }

    let mut resolved_map: HashMap<&str, String> = HashMap::new();
    let mut specs = Vec::new();
    let mut pending = Vec::new();

    for target in relay_targets {
        let eng = target.engine;
        let pair = (
            target.domain.clone(),
            ffi::ascii_lower_str(target.title.trim()),
        );
        let cache_key = (pair_counts.get(&pair).copied().unwrap_or(0) <= 1)
            .then(|| format!("{}-destination|{}|{}", eng.as_str(), pair.0, pair.1));
        if let (Some(g), Some(key)) = (&ctx.guard, &cache_key) {
            if let Some(hit) = g.relay_get(key) {
                if engines::is_web_url(&hit) && ffi::is_safe_url(&hit) {
                    resolved_map.insert(&target.url, hit);
                    continue;
                }
            }
        }
        if specs.len() >= 6 {
            continue;
        }

        let (identity, cookie) = if let Some(g) = &ctx.guard {
            let state = g.peek(eng.as_str(), BUSY_WINDOW_SECS);
            if state.status == ReserveStatus::Cooldown {
                continue;
            }
            (
                HttpIdentity::from_u32(state.identity),
                g.get_session(eng.as_str(), "cookie"),
            )
        } else {
            (HttpIdentity::Chrome, None)
        };
        if let Some(spec) = engines::build_relay_req(
            specs.len() as u32,
            &target.url,
            identity,
            cookie,
            req.proxy.clone(),
            350,
        ) {
            specs.push(spec);
            pending.push((target, cache_key));
        }
    }

    let responses = ctx.pool.exec_batch(&specs, 350, |_| -1);
    let mut refusals: Vec<(EngineId, i32, u32)> = Vec::new();
    for ((target, cache_key), resp) in pending.into_iter().zip(responses) {
        match engines::parse_relay_response(resp) {
            RelayResolution::Found(dest) => {
                if let (Some(g), Some(key)) = (&ctx.guard, cache_key) {
                    g.relay_put(&key, &dest, RELAY_CACHE_TTL_SECS);
                }
                resolved_map.insert(&target.url, dest);
            }
            RelayResolution::Refused(status, retry_after) => {
                // One batch must not multiply an engine's refusal streak.
                if let Some(prev) = refusals.iter_mut().find(|r| r.0 == target.engine) {
                    if retry_after > prev.2 {
                        *prev = (target.engine, status, retry_after);
                    }
                } else {
                    refusals.push((target.engine, status, retry_after));
                }
            }
            RelayResolution::Unknown | RelayResolution::Failed => {}
        }
    }
    for (engine, status, retry_after_secs) in refusals {
        if let Some(g) = &ctx.guard {
            g.record_refusal(
                engine.as_str(),
                if status == 429 { 1 } else { 2 },
                retry_after_secs,
            );
        }
        failures.push(EngineFailure {
            engine,
            kind: if status == 429 {
                EngineErrorKind::RateLimited
            } else {
                EngineErrorKind::Blocked
            },
            detail: "relay resolution refused".to_owned(),
            http_status: status,
            elapsed_ms: 0,
            retry_after_secs,
        });
    }

    if resolved_map.is_empty() {
        return false;
    }
    for item in raw_results.iter_mut() {
        if let Some(dest) = resolved_map.get(item.url.as_str()) {
            item.url = dest.clone();
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::QueryCategory;

    #[test]
    fn second_engine_can_shorten_an_armed_wait() {
        assert_eq!(Wave::Primary.wait_ms(100, 1, 2), 360);
        assert_eq!(Wave::Primary.wait_ms(280, 2, 2), 35);
        assert_eq!(Wave::Primary.wait_ms(500, 2, 2), 0);
        assert_eq!(Wave::Primary.wait_ms(100, 1, 1), 35);
        assert_eq!(Wave::Promoted.wait_ms(200, 2, 3), 35);
        assert_eq!(Wave::Explicit.wait_ms(280, 2, 2), -1);
    }

    #[test]
    fn partial_web_coverage_respects_each_floor_and_grace() {
        assert_eq!(Wave::Primary.wait_ms(500, 1, 2), 100);
        assert_eq!(Wave::Promoted.wait_ms(200, 1, 2), 440);
        assert_eq!(Wave::Fallback.wait_ms(200, 1, 2), 380);
        assert_eq!(Wave::Fallback.wait_ms(800, 1, 2), 100);
    }

    #[test]
    fn deadlines_preserve_explicit_engine_budget() {
        assert_eq!(Wave::Primary.deadline_ms(1), 1_200);
        assert_eq!(Wave::Primary.deadline_ms(10_000), 2_200);
        assert_eq!(Wave::Promoted.deadline_ms(1_800), 1_800);
        assert_eq!(Wave::Fallback.deadline_ms(10_000), 2_000);
        assert_eq!(Wave::Explicit.deadline_ms(1), 1_500);
        assert_eq!(Wave::Explicit.deadline_ms(20_000), 15_000);
    }

    #[test]
    fn cooldown_allows_only_unambiguous_cached_relays() {
        let guard = GuardDb::open(":memory:").unwrap();
        let dest = "https://example.org/article";
        guard.relay_put(
            "brave-destination|example.org|article",
            dest,
            RELAY_CACHE_TTL_SECS,
        );
        guard.record_refusal("brave", 1, 60);
        let ctx = SearchContext {
            pool: HttpPool::new(16),
            guard: Some(guard),
        };
        let req = SearchRequest::default();
        let relay = RawResult {
            engine: EngineId::Brave,
            position: 1,
            url: "https://search.brave.com/go/a".to_owned(),
            title: "Article".to_owned(),
            host_hint: "www.example.org".to_owned(),
            content: String::new(),
            published_date: None,
            is_second_query: false,
        };
        let mut items = vec![
            relay.clone(),
            RawResult {
                url: "https://search.brave.com/go/b".to_owned(),
                ..relay
            },
        ];
        let ranked = rank::rank_results(&req, QueryCategory::EnGeneral, &items, 0);
        assert_eq!(ranked.len(), 2);
        let mut failures = Vec::new();
        assert!(!resolve_top_relays(
            &ctx,
            &req,
            &mut items,
            &ranked,
            &mut failures
        ));
        items.pop();
        let ranked = rank::rank_results(&req, QueryCategory::EnGeneral, &items, 0);
        assert!(resolve_top_relays(
            &ctx,
            &req,
            &mut items,
            &ranked,
            &mut failures
        ));
        assert_eq!(items[0].url, dest);
        assert!(failures.is_empty());
    }

    #[test]
    fn web_substitution_picks_bing_then_mwmbl_without_duplication() {
        let req = SearchRequest::default();
        assert_eq!(
            next_web_substitute(&req, false, &[EngineId::YahooJp, EngineId::Brave], &[]),
            Some(EngineId::Bing)
        );
        assert_eq!(
            next_web_substitute(
                &req,
                false,
                &[EngineId::YahooJp, EngineId::Brave, EngineId::Bing],
                &[]
            ),
            Some(EngineId::Mwmbl)
        );
        assert_eq!(
            next_web_substitute(
                &req,
                true,
                &[EngineId::YahooJp, EngineId::Brave, EngineId::Bing],
                &[]
            ),
            None
        );
        assert_eq!(
            next_web_substitute(
                &req,
                false,
                &[EngineId::YahooJp, EngineId::Brave],
                &[EngineId::Bing]
            ),
            Some(EngineId::Mwmbl)
        );
        let scoped = SearchRequest {
            include_domains: vec!["docs.rs".to_owned()],
            ..SearchRequest::default()
        };
        assert_eq!(
            next_web_substitute(
                &scoped,
                false,
                &[EngineId::YahooJp, EngineId::Brave, EngineId::Bing],
                &[]
            ),
            None
        );
    }
}
