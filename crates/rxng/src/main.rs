//! `rxng` — Lightweight ASM/C11/Rust metasearch CLI, HTTP server, and MCP server.

mod doc_catalog;
mod engines;
mod ffi;
mod json;
mod mcp;
mod output;
mod rank;
mod router;
mod runner;
mod server;
mod types;
mod words;

use std::io::{self, Write};
use std::process::ExitCode;

use crate::runner::SearchContext;
use crate::types::{EngineId, OutputFormat, SearchRequest, TimeRange};

const VERSION: &str = "rxng 0.1.0 (ASM+C11+Rust)";

const USAGE: &str = "rxng - Lightweight ASM/C11/Rust metasearch CLI, HTTP server, and MCP server

USAGE:
    rxng search <QUERY> [OPTIONS]
    rxng serve [--bind 127.0.0.1] [--port 29484] [--state-dir DIR] [--proxy URL]
    rxng mcp [--state-dir DIR] [--proxy URL]
    rxng check-engines [--state-dir DIR] [--proxy URL]

SEARCH OPTIONS:
    --format json|jsonl|urls|text   Output format (default: json)
    --json | --jsonl | --urls-only | --text
    -n, --max-results <N>           Max results (default: 10)
    --max-per-domain <N>            Max results per site (default: 2; 0=unlimited)
    --max-chars <N>                 Cap total snippet bytes
    --freshness day|week|month|year Filter by age
    --include-domains <CSV>         Keep only these domains
    --exclude-domains <CSV>         Drop these domains
    --engines <CSV>                 Ask only these engines and wait for all
    --lang <CODE>                   Force language (e.g. ja, en)
    --no-second-query               Disable second Yahoo! JAPAN query
    --no-cache                      Bypass 10-minute SQLite query cache reads
    --timeout-ms <N>                Per-search timeout ms (default: 10000)
    --proxy <URL>                   Upstream proxy URL
    --state-dir <PATH>              SQLite guard state directory
    --explain                       Include category and engines_ok metadata
    -v, --version                   Print version and CPU SIMD features
    -h, --help                      Print this help
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        let _ = io::stdout().write_all(USAGE.as_bytes());
        return ExitCode::SUCCESS;
    }

    match args[0].as_str() {
        "-h" | "--help" | "help" => {
            let _ = io::stdout().write_all(USAGE.as_bytes());
            ExitCode::SUCCESS
        }
        "-v" | "--version" | "version" => {
            println!(
                "{VERSION} [avx2_fma={}, sha_ni={}]",
                ffi::cpu_has_avx2_fma(),
                ffi::cpu_has_shani()
            );
            ExitCode::SUCCESS
        }
        "search" => ExitCode::from(cmd_search(&args[1..]) as u8),
        "serve" => ExitCode::from(cmd_serve(&args[1..]) as u8),
        "mcp" => ExitCode::from(cmd_mcp(&args[1..]) as u8),
        "check-engines" => ExitCode::from(cmd_check_engines(&args[1..]) as u8),
        other => {
            eprintln!("error: unknown command {other:?}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn cmd_search(args: &[String]) -> i32 {
    let mut req = SearchRequest {
        proxy: std::env::var("RXNG_PROXY").ok().filter(|s| !s.is_empty()),
        ..SearchRequest::default()
    };
    let mut format = OutputFormat::Json;
    let mut state_dir: Option<String> = None;
    let mut query_parts: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                let _ = io::stdout().write_all(USAGE.as_bytes());
                return 0;
            }
            "--json" => format = OutputFormat::Json,
            "--jsonl" => format = OutputFormat::Jsonl,
            "--urls-only" => format = OutputFormat::Urls,
            "--text" => format = OutputFormat::Text,
            "--no-second-query" => req.second_query = false,
            "--no-cache" => req.no_cache = true,
            "--explain" => req.explain = true,
            "--format" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: --format needs a value");
                    return 2;
                };
                format = match v.as_str() {
                    "json" => OutputFormat::Json,
                    "jsonl" => OutputFormat::Jsonl,
                    "urls" => OutputFormat::Urls,
                    "text" => OutputFormat::Text,
                    _ => {
                        eprintln!("error: invalid format {v:?}");
                        return 2;
                    }
                };
            }
            "-n" | "--max-results" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("error: --max-results needs an integer");
                    return 2;
                };
                req.max_results = v;
            }
            "--max-per-domain" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("error: --max-per-domain needs an integer");
                    return 2;
                };
                req.max_per_domain = v;
            }
            "--max-chars" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("error: --max-chars needs an integer");
                    return 2;
                };
                req.max_chars = v;
            }
            "--freshness" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| TimeRange::parse(s)) else {
                    eprintln!("error: --freshness must be day|week|month|year");
                    return 2;
                };
                req.time_range = v;
            }
            "--include-domains" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: --include-domains needs CSV");
                    return 2;
                };
                req.include_domains = v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
            }
            "--exclude-domains" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: --exclude-domains needs CSV");
                    return 2;
                };
                req.exclude_domains = v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
            }
            "--engines" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: --engines needs CSV");
                    return 2;
                };
                for part in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let Some(eng) = EngineId::parse(part) else {
                        eprintln!("error: unknown engine {part:?}");
                        return 2;
                    };
                    req.engines.push(eng);
                }
            }
            "--lang" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: --lang needs a code");
                    return 2;
                };
                req.language = Some(v.clone());
            }
            "--timeout-ms" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("error: --timeout-ms needs an integer");
                    return 2;
                };
                req.timeout_ms = v;
            }
            "--proxy" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: --proxy needs a URL");
                    return 2;
                };
                req.proxy = Some(v.clone());
            }
            "--state-dir" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("error: --state-dir needs a path");
                    return 2;
                };
                state_dir = Some(v.clone());
            }
            other if other.starts_with('-') => {
                eprintln!("error: unknown flag {other:?}");
                return 2;
            }
            pos => query_parts.push(pos.to_owned()),
        }
        i += 1;
    }

    req.query = query_parts.join(" ").trim().to_owned();
    if req.query.is_empty() {
        eprintln!("error: search requires a query");
        return 2;
    }

    let Some(ctx) = SearchContext::try_new(state_dir.as_deref()) else {
        eprintln!("error: HTTP pool unavailable");
        return 1;
    };
    let report = runner::execute_search(&ctx, &req);

    if format != OutputFormat::Json {
        for f in &report.failures {
            eprintln!("warn: engine={} kind={} detail={}", f.engine.as_str(), f.kind.as_str(), f.detail);
        }
    }

    let rendered = output::format_report(&report, format, req.explain);
    let _ = io::stdout().write_all(rendered.as_bytes());
    if report.results.is_empty() { 1 } else { 0 }
}

fn cmd_serve(args: &[String]) -> i32 {
    let mut bind = "127.0.0.1".to_owned();
    let mut port: u16 = 29484;
    let mut state_dir: Option<String> = None;
    let mut proxy = std::env::var("RXNG_PROXY").ok().filter(|s| !s.is_empty());

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-b" | "--bind" => {
                i += 1;
                let Some(v) = args.get(i) else { return 2 };
                bind = v.clone();
            }
            "-p" | "--port" => {
                i += 1;
                let Some(v) = args.get(i).and_then(|s| s.parse().ok()) else { return 2 };
                port = v;
            }
            "--state-dir" => {
                i += 1;
                let Some(v) = args.get(i) else { return 2 };
                state_dir = Some(v.clone());
            }
            "--proxy" => {
                i += 1;
                let Some(v) = args.get(i) else { return 2 };
                proxy = Some(v.clone());
            }
            other => {
                eprintln!("error: unknown serve flag {other:?}");
                return 2;
            }
        }
        i += 1;
    }
    server::serve(&bind, port, state_dir.as_deref(), proxy)
}

fn cmd_mcp(args: &[String]) -> i32 {
    let mut state_dir: Option<String> = None;
    let mut proxy = std::env::var("RXNG_PROXY").ok().filter(|s| !s.is_empty());
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--state-dir" => {
                i += 1;
                state_dir = args.get(i).cloned();
            }
            "--proxy" => {
                i += 1;
                proxy = args.get(i).cloned();
            }
            other => {
                eprintln!("error: unknown mcp flag {other:?}");
                return 2;
            }
        }
        i += 1;
    }
    mcp::run_mcp(state_dir.as_deref(), proxy)
}

fn cmd_check_engines(args: &[String]) -> i32 {
    let mut state_dir: Option<String> = None;
    let mut proxy = std::env::var("RXNG_PROXY").ok().filter(|s| !s.is_empty());
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--state-dir" => {
                i += 1;
                state_dir = args.get(i).cloned();
            }
            "--proxy" => {
                i += 1;
                proxy = args.get(i).cloned();
            }
            other => {
                eprintln!("error: unknown check-engines flag {other:?}");
                return 2;
            }
        }
        i += 1;
    }

    let Some(ctx) = SearchContext::try_new(state_dir.as_deref()) else {
        eprintln!("error: HTTP pool unavailable");
        return 1;
    };
    let mut any_ok = false;
    for &eng in EngineId::ALL {
        let probe_q = match eng {
            EngineId::YahooJp => "国税庁 医療費控除",
            EngineId::EgovLaws => "著作権法",
            EngineId::Zenn | EngineId::Qiita => "Rust 所有権",
            EngineId::Arxiv
            | EngineId::OpenAlex
            | EngineId::EuropePmc
            | EngineId::Dblp
            | EngineId::SemanticScholar => "attention is all you need",
            _ => "rust programming language",
        };
        let req = SearchRequest {
            query: probe_q.to_owned(),
            engines: vec![eng],
            max_results: 5,
            no_cache: true,
            timeout_ms: 6_000,
            proxy: proxy.clone(),
            ..SearchRequest::default()
        };
        let rep = runner::execute_search(&ctx, &req);
        if !rep.results.is_empty() {
            any_ok = true;
            println!(
                "OK    {:16} {:3} results  {:4} ms",
                eng.as_str(),
                rep.results.len(),
                rep.elapsed_ms
            );
        } else if let Some(f) = rep.failures.first() {
            println!(
                "FAIL  {:16} {:13} {:4} ms  {}",
                eng.as_str(),
                f.kind.as_str(),
                rep.elapsed_ms,
                f.detail
            );
        } else {
            println!("EMPTY {:16}   0 results  {:4} ms", eng.as_str(), rep.elapsed_ms);
        }
    }
    if any_ok { 0 } else { 1 }
}

#[cfg(test)]
mod tests;
