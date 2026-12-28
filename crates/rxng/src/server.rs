//! Lightweight ASM/C11/Rust metasearch HTTP/1.1 loopback server (`rxng serve`), compatible with SearXNG & RustXNG `/search`.
//! Runs single-threaded when idle (~3 MiB VmRSS) and returns HTTP 503 on total engine outage.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::engines;
use crate::output;
use crate::runner::{self, SearchContext};
use crate::types::{EngineErrorKind, EngineId, OutputFormat, SearchReport, SearchRequest, TimeRange};

const MAX_HEAD_BYTES: usize = 16 * 1024;
const HEADER_DEADLINE: Duration = Duration::from_secs(5);
const MAX_QUERY_BYTES: usize = 2048;
const PREWARM_INTERVAL_MS: u64 = 60_000;

static PREWARM_LAST_MS: AtomicU64 = AtomicU64::new(0);

pub fn serve(bind: &str, port: u16, state_dir: Option<&str>, proxy: Option<String>) -> i32 {
    if !matches!(bind, "127.0.0.1" | "localhost" | "::1") {
        eprintln!("error: serve only binds loopback addresses (127.0.0.1, localhost, ::1)");
        return 2;
    }
    let addr = format!("{bind}:{port}");
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: bind {addr}: {e}");
            return 1;
        }
    };
    if !listener.local_addr().is_ok_and(|a| a.ip().is_loopback()) {
        eprintln!("error: resolved bind address is not loopback");
        return 2;
    }
    // Defer libcurl + SQLite initialization until the first /search request so idle RSS stays minimal.
    let ctx_cell: OnceLock<Option<Arc<SearchContext>>> = OnceLock::new();

    for stream in listener.incoming() {
        let Ok(mut conn) = stream else {
            continue;
        };
        let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = conn.set_write_timeout(Some(Duration::from_secs(10)));
        handle_conn(&ctx_cell, state_dir, &mut conn, proxy.as_deref());
    }
    0
}

fn handle_conn(
    ctx_cell: &OnceLock<Option<Arc<SearchContext>>>,
    state_dir: Option<&str>,
    conn: &mut TcpStream,
    default_proxy: Option<&str>,
) {
    let mut buf = [0u8; MAX_HEAD_BYTES];
    let mut total = 0usize;
    let deadline = Instant::now() + HEADER_DEADLINE;
    loop {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            write_response(conn, 408, "Request Timeout", "application/json", "{\"error\":\"timeout\"}\n");
            return;
        };
        let _ = conn.set_read_timeout(Some(rem));
        if total >= buf.len() {
            write_response(conn, 431, "Request Header Fields Too Large", "application/json", "{\"error\":\"headers too large\"}\n");
            return;
        }
        match conn.read(&mut buf[total..]) {
            Ok(0) => return,
            Ok(n) => {
                total += n;
                if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => {
                write_response(conn, 408, "Request Timeout", "application/json", "{\"error\":\"timeout\"}\n");
                return;
            }
        }
    }

    let head = String::from_utf8_lossy(&buf[..total]);
    let Some(req_line) = head.lines().next() else {
        write_response(
            conn,
            400,
            "Bad Request",
            "application/json",
            "{\"error\":\"bad request\"}\n",
        );
        return;
    };
    for line in head.lines().skip(1).take_while(|line| !line.is_empty()) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("host") && !is_loopback_host(value.trim()) {
            write_response(
                conn,
                403,
                "Forbidden",
                "application/json",
                "{\"error\":\"forbidden host\"}\n",
            );
            return;
        }
        if name.trim().eq_ignore_ascii_case("origin") && !is_loopback_origin(value.trim()) {
            write_response(
                conn,
                403,
                "Forbidden",
                "application/json",
                "{\"error\":\"forbidden origin\"}\n",
            );
            return;
        }
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    if method != "GET" && method != "HEAD" {
        let body = "{\"error\":\"method not allowed\"}\n";
        let resp = format!(
            "HTTP/1.1 405 Method Not Allowed\r\nAllow: GET, HEAD\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = conn.write_all(resp.as_bytes());
        return;
    }

    let (path, query_str) = target.split_once('?').unwrap_or((target, ""));
    match path {
        "/" | "/healthz" | "/readyz" => {
            let body = "{\"status\":\"ok\"}\n";
            if method == "HEAD" {
                write_head(conn, 200, "OK", "application/json", body.len());
            } else {
                write_response(conn, 200, "OK", "application/json", body);
            }
        }
        "/search" => {
            let params = parse_query_params(query_str);
            let q = params.get("q").map(String::as_str).unwrap_or("").trim();
            if q.is_empty() || q.len() > MAX_QUERY_BYTES {
                write_response(conn, 400, "Bad Request", "application/json", "{\"error\":\"invalid q parameter\"}\n");
                return;
            }
            let mut req = SearchRequest {
                query: q.to_owned(),
                proxy: default_proxy.map(str::to_owned),
                ..SearchRequest::default()
            };
            if let Some(mr) = params.get("max_results").and_then(|v| v.parse::<usize>().ok()) {
                req.max_results = mr.clamp(1, 30);
            }
            if let Some(mpd) = params.get("max_per_domain").and_then(|v| v.parse::<usize>().ok()) {
                req.max_per_domain = mpd;
            }
            if let Some(mc) = params.get("max_chars").and_then(|v| v.parse::<usize>().ok()) {
                req.max_chars = mc;
            }
            if let Some(inc) = params.get("include_domains") {
                req.include_domains = split_csv(inc);
            }
            if let Some(exc) = params.get("exclude_domains") {
                req.exclude_domains = split_csv(exc);
            }
            if let Some(engs) = params.get("engines") {
                req.engines = split_csv(engs)
                    .into_iter()
                    .filter_map(|e| EngineId::parse(&e))
                    .collect();
            }
            if let Some(lang) = params.get("language")
                && !lang.eq_ignore_ascii_case("auto")
                && !lang.eq_ignore_ascii_case("all")
            {
                req.language = Some(lang.clone());
            }
            if let Some(tr) = params.get("time_range").and_then(|s| TimeRange::parse(s)) {
                req.time_range = tr;
            }
            if params
                .get("no_cache")
                .is_some_and(|v| v == "1" || v == "true")
            {
                req.no_cache = true;
            }
            if params
                .get("explain")
                .is_some_and(|v| v == "1" || v == "true")
            {
                req.explain = true;
            }

            if let Some(timeout) = params.get("timeout_ms").and_then(|s| s.parse::<u32>().ok()) {
                req.timeout_ms = timeout.clamp(1_000, 10_000);
            }
            let Some(ctx) =
                ctx_cell.get_or_init(|| SearchContext::try_new(state_dir).map(Arc::new))
            else {
                let body = "{\"error\":\"HTTP pool unavailable\"}\n";
                if method == "HEAD" {
                    write_head(
                        conn,
                        503,
                        "Service Unavailable",
                        "application/json",
                        body.len(),
                    );
                } else {
                    write_response(conn, 503, "Service Unavailable", "application/json", body);
                }
                return;
            };
            let report = runner::execute_search(ctx, &req);
            maybe_spawn_prewarm(ctx, &report, default_proxy);
            let status = search_http_status(&report);
            let body = output::format_report(&report, OutputFormat::Json, req.explain);
            let reason = if status == 200 { "OK" } else { "Service Unavailable" };
            if method == "HEAD" {
                write_head(conn, status, reason, "application/json; charset=utf-8", body.len());
            } else {
                write_response(conn, status, reason, "application/json; charset=utf-8", &body);
            }
        }
        _ => {
            write_response(conn, 404, "Not Found", "application/json", "{\"error\":\"not found\"}\n");
        }
    }
}

fn maybe_spawn_prewarm(
    ctx: &Arc<SearchContext>,
    report: &SearchReport,
    proxy: Option<&str>,
) {
    let web_failed = report.failures.iter().any(|f| {
        f.engine.searches_web()
            && matches!(
                f.kind,
                EngineErrorKind::RateLimited | EngineErrorKind::Blocked | EngineErrorKind::Cooldown
            )
    });
    if !web_failed {
        return;
    }
    let engine = {
        let Some(g) = ctx.guard.as_ref() else {
            return;
        };
        let startpage_missing = g
            .get_session(EngineId::Startpage.as_str(), "token")
            .is_none()
            || g.get_session(EngineId::Startpage.as_str(), "cookie").is_none();
        if startpage_missing {
            EngineId::Startpage
        } else if g
            .get_session(EngineId::Ddg.as_str(), "cookie")
            .is_none()
        {
            EngineId::Ddg
        } else {
            return;
        }
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let prev = PREWARM_LAST_MS.load(Ordering::Relaxed);
    if prev != 0 && now_ms.saturating_sub(prev) < PREWARM_INTERVAL_MS {
        return;
    }
    if PREWARM_LAST_MS
        .compare_exchange(prev, now_ms.max(1), Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let ctx = Arc::clone(ctx);
    let proxy = proxy.map(str::to_owned);
    let _ = std::thread::Builder::new()
        .name("rxng-prewarm".to_owned())
        .stack_size(512 * 1024)
        .spawn(move || {
            let Some((cookie, token)) = engines::prewarm_session(&ctx.pool, engine, proxy) else {
                return;
            };
            let Some(ref g) = ctx.guard else {
                return;
            };
            if !cookie.is_empty() && g.get_session(engine.as_str(), "cookie").is_none() {
                g.set_session(engine.as_str(), "cookie", &cookie, 1_800);
            }
            if let Some(tok) = token
                && g.get_session(engine.as_str(), "token").is_none()
            {
                g.set_session(engine.as_str(), "token", &tok, 900);
            }
        });
}

fn search_http_status(report: &SearchReport) -> u16 {
    let external_ok = report.engines_ok.iter().any(|e| *e != EngineId::DocCatalog);
    let has_hard_fail = report
        .failures
        .iter()
        .any(|f| f.kind != EngineErrorKind::Empty);
    if report.results.is_empty() && !external_ok && has_hard_fail {
        503
    } else {
        200
    }
}

fn write_head(conn: &mut TcpStream, code: u16, reason: &str, ct: &str, len: usize) {
    let hdr = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
    );
    let _ = conn.write_all(hdr.as_bytes());
}

fn write_response(conn: &mut TcpStream, code: u16, reason: &str, ct: &str, body: &str) {
    let hdr = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = conn.write_all(hdr.as_bytes());
    let _ = conn.write_all(body.as_bytes());
}

fn split_csv(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_query_params(qs: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
            out.push(b[i]);
            i += 1;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_loopback_origin(origin: &str) -> bool {
    origin.split_once("://").is_some_and(|(scheme, host)| {
        (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && is_loopback_host(host)
    })
}

fn is_loopback_host(authority: &str) -> bool {
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !authority.ends_with(']') => (host, Some(port)),
        _ => (authority, None),
    };
    (host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]"))
        && port.is_none_or(|p| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok())
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_require_an_exact_loopback_authority() {
        for origin in [
            "http://127.0.0.1",
            "https://LOCALHOST:443",
            "http://[::1]:8000",
            "http://[::1]",
        ] {
            assert!(is_loopback_origin(origin), "{origin}");
        }
        for origin in [
            "null",
            "https://example.org",
            "http://localhost.evil",
            "https://[::1].evil",
            "http://localhost:80@evil",
            "http://[::1",
            "http://localhost:90000",
        ] {
            assert!(!is_loopback_origin(origin), "{origin}");
        }
    }
}
