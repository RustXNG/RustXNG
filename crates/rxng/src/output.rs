//! Output formatters: SearXNG/RustXNG-compatible JSON, JSONL, bare URLs, and readable text.

use std::fmt::Write as _;

use crate::json;
use crate::types::{OutputFormat, SearchReport};

pub fn format_report(report: &SearchReport, format: OutputFormat, explain: bool) -> String {
    match format {
        OutputFormat::Json => format_json(report, explain),
        OutputFormat::Jsonl => format_jsonl(report, explain),
        OutputFormat::Urls => format_urls(report),
        OutputFormat::Text => format_text(report),
    }
}

pub fn format_json(report: &SearchReport, explain: bool) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str("{\"query\":");
    json::push_escaped(&mut out, &report.query);
    let _ = write!(
        out,
        ",\"number_of_results\":{},\"elapsed_ms\":{}",
        report.results.len(),
        report.elapsed_ms
    );

    if explain {
        out.push_str(",\"query_understanding\":{\"category\":");
        json::push_escaped(&mut out, report.category.as_str());
        out.push_str(",\"engines_ok\":[");
        for (i, e) in report.engines_ok.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json::push_escaped(&mut out, e.as_str());
        }
        out.push_str("]}");
    }

    if !report.instant_answers.is_empty() {
        out.push_str(",\"instant_answers\":[");
        for (i, a) in report.instant_answers.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"kind\":");
            json::push_escaped(&mut out, a.kind);
            out.push_str(",\"title\":");
            json::push_escaped(&mut out, &a.title);
            out.push_str(",\"value\":");
            json::push_escaped(&mut out, &a.value);
            out.push_str(",\"source\":");
            json::push_escaped(&mut out, &a.source);
            if let Some(ref url) = a.url {
                out.push_str(",\"url\":");
                json::push_escaped(&mut out, url);
            }
            out.push('}');
        }
        out.push(']');
    }

    out.push_str(",\"results\":[");
    for (i, r) in report.results.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"rank\":{},\"url\":", r.rank);
        json::push_escaped(&mut out, &r.url);
        out.push_str(",\"title\":");
        json::push_escaped(&mut out, &r.title);
        out.push_str(",\"content\":");
        json::push_escaped(&mut out, &r.content);
        out.push_str(",\"engine\":");
        json::push_escaped(&mut out, r.engine.as_str());
        out.push_str(",\"engines\":[");
        for (j, e) in r.engines.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            json::push_escaped(&mut out, e.as_str());
        }
        out.push_str("],\"positions\":[");
        for (j, p) in r.positions.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            let _ = write!(out, "{p}");
        }
        let _ = write!(out, "],\"score\":{:.6},\"category\":", r.score);
        json::push_escaped(&mut out, r.category);
        out.push_str(",\"domain\":");
        json::push_escaped(&mut out, &r.domain);
        if let Some(ref d) = r.published_date {
            out.push_str(",\"publishedDate\":");
            json::push_escaped(&mut out, d);
        }
        out.push('}');
    }
    out.push_str("],\"unresponsive_engines\":[");
    for (i, f) in report.failures.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('[');
        json::push_escaped(&mut out, f.engine.as_str());
        out.push(',');
        let msg = format!("{}: {}", f.kind.as_str(), f.detail);
        json::push_escaped(&mut out, &msg);
        out.push(']');
    }
    out.push_str("]}\n");
    out
}

fn format_jsonl(report: &SearchReport, explain: bool) -> String {
    let mut out = String::with_capacity(2048);
    for r in &report.results {
        let _ = write!(out, "{{\"type\":\"result\",\"rank\":{},\"url\":", r.rank);
        json::push_escaped(&mut out, &r.url);
        out.push_str(",\"title\":");
        json::push_escaped(&mut out, &r.title);
        out.push_str(",\"snippet\":");
        json::push_escaped(&mut out, &r.content);
        out.push_str(",\"engines\":[");
        for (j, e) in r.engines.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            json::push_escaped(&mut out, e.as_str());
        }
        let _ = write!(out, "],\"score\":{:.6},\"domain\":", r.score);
        json::push_escaped(&mut out, &r.domain);
        if let Some(ref d) = r.published_date {
            out.push_str(",\"published_at\":");
            json::push_escaped(&mut out, d);
        }
        out.push_str("}\n");
    }
    if explain {
        out.push_str("{\"type\":\"meta\",\"category\":");
        json::push_escaped(&mut out, report.category.as_str());
        let _ = writeln!(out, ",\"elapsed_ms\":{}}}", report.elapsed_ms);
    }
    out
}

fn format_urls(report: &SearchReport) -> String {
    let mut out = String::new();
    for r in &report.results {
        out.push_str(&r.url);
        out.push('\n');
    }
    out
}

fn format_text(report: &SearchReport) -> String {
    let mut out = String::new();
    for r in &report.results {
        let _ = writeln!(out, "{}. {}", r.rank, r.title);
        let _ = writeln!(out, "   {}", r.url);
        if !r.content.is_empty() {
            let mut cut = r.content.len().min(240);
            while cut > 0 && !r.content.is_char_boundary(cut) {
                cut -= 1;
            }
            let _ = writeln!(out, "   {}", &r.content[..cut]);
        }
    }
    out
}
