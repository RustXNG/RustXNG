//! Zero-dependency stdio MCP JSON-RPC 2.0 server (`rxng mcp`) exposing search, list_engines,
//! and SSRF-safe read_page powered by the same ASM/C11 native engine.

use std::collections::HashSet;
use std::io::{self, Read, Write};

use crate::ffi::{self, HttpIdentity, HttpRequestSpec};
use crate::json::{self, Json};
use crate::output;
use crate::runner::{self, SearchContext};
use crate::types::{EngineId, OutputFormat, SearchRequest, TimeRange};

const MAX_RPC_LINE_BYTES: usize = 256 * 1024;
const MAX_SEEN_URLS: usize = 2048;

fn read_rpc_lines(mut reader: impl Read, mut handle: impl FnMut(&[u8])) -> io::Result<()> {
    let mut chunk = [0u8; 4096];
    let mut line = Vec::with_capacity(chunk.len());
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        for part in chunk[..n].split_inclusive(|&b| b == b'\n') {
            let complete = part.ends_with(b"\n");
            // Keep one extra byte as an oversized-line marker while draining.
            if line.len() <= MAX_RPC_LINE_BYTES {
                let remaining = MAX_RPC_LINE_BYTES + 1 - line.len();
                line.extend_from_slice(&part[..part.len().min(remaining)]);
                if complete || line.len() > MAX_RPC_LINE_BYTES {
                    handle(&line);
                }
            }
            if complete {
                line.clear();
            }
        }
    }
    if !line.is_empty() && line.len() <= MAX_RPC_LINE_BYTES {
        handle(&line);
    }
    Ok(())
}

pub fn run_mcp(state_dir: Option<&str>, proxy: Option<String>) -> i32 {
    let Some(ctx) = SearchContext::try_new(state_dir) else {
        eprintln!("error: HTTP pool unavailable");
        return 1;
    };
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::with_capacity(32 * 1024, stdout.lock());
    let mut seen_urls: HashSet<String> = HashSet::new();
    let result = read_rpc_lines(stdin.lock(), |raw| {
        if raw.len() > MAX_RPC_LINE_BYTES {
            let _ = writeln!(out, "{}", err_rpc("null", -32700, "request line too large"));
            let _ = out.flush();
            return;
        }
        let line = String::from_utf8_lossy(raw);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(req) = json::parse(trimmed.as_bytes()) else {
            let _ = writeln!(out, "{}", err_rpc("null", -32700, "parse error"));
            let _ = out.flush();
            return;
        };
        let method = req.get_str("method").unwrap_or("");
        let Some(id) = req.get("id") else {
            return;
        };
        let id_str = serialize_id(id);
        let resp = match method {
            "initialize" => {
                let ver = req
                    .get("params")
                    .and_then(|p| p.get_str("protocolVersion"))
                    .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26"))
                    .unwrap_or("2025-03-26");
                let mut s = format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id_str},\"result\":{{\"protocolVersion\":"
                );
                json::push_escaped(&mut s, ver);
                s.push_str(",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"rxng\",\"version\":\"0.1.0\"}}}");
                s
            }
            "ping" => format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_str},\"result\":{{}}}}"),
            "tools/list" => format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id_str},\"result\":{{\"tools\":[{{\"name\":\"rxng_search\",\"description\":\"Metasearch across 25 engines with weighted RRF ranking and typed failures.\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"query\":{{\"type\":\"string\"}},\"max_results\":{{\"type\":\"integer\"}},\"max_chars\":{{\"type\":\"integer\"}},\"lang\":{{\"type\":\"string\"}},\"freshness\":{{\"type\":\"string\"}},\"engines\":{{\"type\":\"array\",\"items\":{{\"type\":\"string\"}}}},\"include_domains\":{{\"type\":\"array\",\"items\":{{\"type\":\"string\"}}}}}},\"required\":[\"query\"]}}}},{{\"name\":\"rxng_read_page\",\"description\":\"Fetch and extract clean text from a URL returned by rxng_search in this session.\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"url\":{{\"type\":\"string\"}},\"max_chars\":{{\"type\":\"integer\"}}}},\"required\":[\"url\"]}}}},{{\"name\":\"rxng_list_engines\",\"description\":\"List all supported search engines and their categories.\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{}}}}}}]}}}}"
            ),
            "tools/call" => handle_tool_call(&ctx, &req, &id_str, proxy.as_deref(), &mut seen_urls),
            _ => format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id_str},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}"
            ),
        };
        let _ = writeln!(out, "{resp}");
        let _ = out.flush();
    });
    i32::from(result.is_err())
}

fn serialize_id(v: &Json) -> String {
    let mut s = String::new();
    json::write_json(&mut s, v);
    s
}

fn handle_tool_call(
    ctx: &SearchContext,
    req: &Json,
    id_str: &str,
    proxy: Option<&str>,
    seen_urls: &mut HashSet<String>,
) -> String {
    let Some(params) = req.get("params") else {
        return err_rpc(id_str, -32602, "missing params");
    };
    let name = params.get_str("name").unwrap_or("");
    let args = params.get("arguments");

    match name {
        "rxng_list_engines" => {
            let mut text = String::from("{\"engines\":[");
            for (i, e) in EngineId::ALL.iter().enumerate() {
                if i > 0 {
                    text.push(',');
                }
                text.push_str("{\"name\":");
                json::push_escaped(&mut text, e.as_str());
                text.push_str(",\"category\":");
                json::push_escaped(&mut text, e.category_str());
                text.push('}');
            }
            text.push_str("]}");
            tool_result(id_str, false, &text)
        }
        "rxng_search" => {
            let Some(query) = args.and_then(|a| a.get_str("query")) else {
                return err_rpc(id_str, -32602, "missing required query");
            };
            let mut sreq = SearchRequest {
                query: query.to_owned(),
                max_results: args
                    .and_then(|a| a.get("max_results"))
                    .and_then(Json::as_u64)
                    .map_or(8, |v| (v as usize).clamp(1, 20)),
                max_chars: args
                    .and_then(|a| a.get("max_chars"))
                    .and_then(Json::as_u64)
                    .map_or(8_000, |v| v as usize),
                proxy: proxy.map(str::to_owned),
                ..SearchRequest::default()
            };
            if let Some(lang) = args.and_then(|a| a.get_str("lang")) {
                sreq.language = Some(lang.to_owned());
            }
            if let Some(f) = args
                .and_then(|a| a.get_str("freshness"))
                .and_then(TimeRange::parse)
            {
                sreq.time_range = f;
            }
            if let Some(arr) = args
                .and_then(|a| a.get("engines"))
                .and_then(Json::as_arr)
            {
                sreq.engines = arr
                    .iter()
                    .filter_map(Json::as_str)
                    .filter_map(EngineId::parse)
                    .collect();
            }
            if let Some(arr) = args
                .and_then(|a| a.get("include_domains"))
                .and_then(Json::as_arr)
            {
                sreq.include_domains = arr
                    .iter()
                    .filter_map(Json::as_str)
                    .map(str::to_owned)
                    .collect();
            }
            let report = runner::execute_search(ctx, &sreq);
            if seen_urls.len() + report.results.len() > MAX_SEEN_URLS {
                seen_urls.clear();
            }
            for r in &report.results {
                seen_urls.insert(r.url.clone());
            }
            let body = output::format_report(&report, OutputFormat::Json, true);
            tool_result(id_str, false, &body)
        }
        "rxng_read_page" => {
            let Some(url) = args.and_then(|a| a.get_str("url")) else {
                return err_rpc(id_str, -32602, "missing required url");
            };
            if !seen_urls.contains(url) || !ffi::is_safe_url(url) {
                return err_rpc(
                    id_str,
                    -32602,
                    "url must be a public URL returned by rxng_search in this session",
                );
            }
            let max_chars = args
                .and_then(|a| a.get("max_chars"))
                .and_then(Json::as_u64)
                .map_or(6_000, |v| (v as usize).clamp(256, 20_000));
            let mut hreq = HttpRequestSpec::get(0, url.to_owned());
            hreq.identity = HttpIdentity::Api;
            hreq.timeout_ms = 8_000;
            hreq.proxy_url = proxy.map(str::to_owned);
            let resp = ctx.pool.exec_one(&hreq);
            if resp.err != ffi::HttpErr::Ok || resp.status_code != 200 {
                return tool_result(
                    id_str,
                    true,
                    &format!(
                        "fetch failed ({:?}, HTTP {}, {})",
                        resp.err, resp.status_code, resp.error_detail
                    ),
                );
            }
            let html = String::from_utf8_lossy(&resp.body);
            let text = ffi::html_to_text(&html, max_chars);
            tool_result(id_str, false, &text)
        }
        _ => err_rpc(id_str, -32602, "unknown tool"),
    }
}

fn tool_result(id_str: &str, is_error: bool, text: &str) -> String {
    let mut out = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id_str},\"result\":{{\"isError\":{is_error},\"content\":[{{\"type\":\"text\",\"text\":"
    );
    json::push_escaped(&mut out, text);
    out.push_str("}]}}");
    out
}

fn err_rpc(id_str: &str, code: i32, msg: &str) -> String {
    let mut out = format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_str},\"error\":{{\"code\":{code},\"message\":");
    json::push_escaped(&mut out, msg);
    out.push_str("}}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_lines_preserve_the_next_request() {
        for len in [
            MAX_RPC_LINE_BYTES,
            MAX_RPC_LINE_BYTES + 1,
            MAX_RPC_LINE_BYTES * 5,
        ] {
            let mut input = vec![b'x'; len - 1];
            input.extend_from_slice(b"\n{}\n[]");
            let mut lines = Vec::new();
            read_rpc_lines(&input[..], |line| lines.push(line.to_vec())).unwrap();
            assert_eq!(lines.len(), 3);
            assert_eq!(lines[0].len(), len.min(MAX_RPC_LINE_BYTES + 1));
            assert_eq!(lines[1], b"{}\n");
            assert_eq!(lines[2], b"[]");
        }
    }

    #[test]
    fn fetch_errors_are_tool_results() {
        let response = tool_result("3", true, "fetch failed");
        let msg = json::parse(response.as_bytes()).unwrap();
        assert!(msg.get("error").is_none());
        assert!(matches!(
            msg.get("result").unwrap().get("isError"),
            Some(Json::Bool(true))
        ));
    }
}
