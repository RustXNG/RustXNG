// SPDX-License-Identifier: AGPL-3.0-or-later
//! Calls Exa's official public MCP tool `web_search_exa`.
//! The endpoint <https://mcp.exa.ai/mcp> also accepts anonymous requests.
// engine-id: exa_mcp

use std::sync::Arc;

use reqwest::header::HeaderValue;
use serde_json::{Value, json};

use crate::engine::util::{ResultBuilder, is_http_url};
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "web"],
    shortcut: "exm",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 4.0,
};

const ENDPOINT: &str = "https://mcp.exa.ai/mcp";
const MAX_RESULTS: usize = 20;

pub struct ExaMcp {
    meta: EngineMeta,
    api_key: Option<HeaderValue>,
    num_results: i64,
    context_max_characters: i64,
}

impl ExaMcp {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let api_key = super::optional_key(config, "EXA_API_KEY")
            .map(|key| super::secret_header("exa_mcp", &key))
            .transpose()?;
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
            api_key,
            num_results: config
                .opt_i64("num_results")
                .unwrap_or(10)
                .clamp(1, MAX_RESULTS as i64),
            context_max_characters: config
                .opt_i64("context_max_characters")
                .unwrap_or(4000)
                .clamp(500, 12000),
        }))
    }
}

impl Engine for ExaMcp {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        let mut request = EngineRequest::post(ENDPOINT)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json_body(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "web_search_exa",
                    "arguments": {
                        "query": query.query_text(),
                        "numResults": self.num_results,
                        "contextMaxCharacters": self.context_max_characters,
                    }
                }
            }));
        if let Some(key) = &self.api_key {
            request.headers.insert("x-api-key", key.clone());
        }
        Ok(request)
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        super::check_status(response, "exa_mcp")?;
        let payload = rpc_payload(&response.text())?;
        let result = &payload["result"];
        // Anonymous quota exhaustion can arrive as an HTTP 200 tool response.
        if result["_meta"]["ai.exa/rateLimited"].as_bool() == Some(true) {
            return Err(EngineError::TooManyRequests);
        }
        let mut text = String::new();
        if let Some(content) = result["content"].as_array() {
            for item in content {
                if item["type"] == "text"
                    && let Some(part) = item["text"].as_str()
                {
                    text.push_str(part);
                    text.push('\n');
                }
            }
        }
        let tool_error = result["isError"].as_bool() == Some(true);
        let items = if tool_error {
            Vec::new()
        } else {
            parse_blocks(&text)
        };
        if items.is_empty() {
            text.make_ascii_lowercase();
            if ["rate limit", "too many requests", "quota", "limit exceeded"]
                .iter()
                .any(|indicator| text.contains(indicator))
            {
                return Err(EngineError::TooManyRequests);
            }
        }
        if tool_error {
            return Err(EngineError::Parse("Exa MCP tool error".into()));
        }
        if payload.get("error").is_some() || !result["content"].is_array() {
            return Err(EngineError::Parse("invalid Exa MCP JSON-RPC result".into()));
        }
        Ok(items)
    }
}

fn rpc_payload(body: &str) -> Result<Value, EngineError> {
    let body = body.trim();
    if body.starts_with('{') {
        return serde_json::from_str(body).map_err(|error| {
            EngineError::Parse(format!("invalid Exa MCP JSON-RPC payload: {error}"))
        });
    }
    let mut data = String::new();
    for line in body.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let Ok(payload) = serde_json::from_str::<Value>(&data)
                && (payload.get("result").is_some() || payload.get("error").is_some())
            {
                return Ok(payload);
            }
            data.clear();
        } else if let Some(part) = line.strip_prefix("data:") {
            data.push_str(part.strip_prefix(' ').unwrap_or(part));
            data.push('\n');
        }
    }
    Err(EngineError::Parse(
        "missing Exa MCP JSON-RPC payload".into(),
    ))
}

fn metadata(value: &str) -> &str {
    let value = value.trim();
    if value.eq_ignore_ascii_case("N/A") || value.eq_ignore_ascii_case("none") {
        ""
    } else {
        value
    }
}

fn excerpt<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines
        .map(|line| {
            let line = line.trim();
            let heading = line.trim_start_matches('#');
            if heading.starts_with(char::is_whitespace) {
                heading
            } else {
                line
            }
        })
        .flat_map(str::split_whitespace)
        .flat_map(|word| word.chars().chain(std::iter::once(' ')))
        .take(500)
        .collect()
}

/// Decodes needlessly percent-encoded unreserved bytes (RFC 3986, 2.3) in the
/// URL path only; reserved escapes and the query stay as Exa sent them.
fn decode_unreserved_path(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.to_string();
    };
    let path = parsed.path();
    if !path.contains('%') {
        return url.to_string();
    }
    let mut decoded = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(start) = rest.find('%') {
        decoded.push_str(&rest[..start]);
        let escape = rest[start + 1..]
            .get(..2)
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(hex) = escape else {
            decoded.push('%');
            rest = &rest[start + 1..];
            continue;
        };
        match u8::from_str_radix(hex, 16) {
            Ok(byte) if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) => {
                decoded.push(char::from(byte));
            }
            _ => {
                decoded.push('%');
                decoded.push_str(hex);
            }
        }
        rest = &rest[start + 3..];
    }
    decoded.push_str(rest);
    if decoded == path {
        return url.to_string();
    }
    parsed.set_path(&decoded);
    parsed.to_string()
}

fn parse_blocks(text: &str) -> Vec<EngineItem> {
    let mut items = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(title) = line.strip_prefix("Title: ").map(str::trim) else {
            continue;
        };
        let mut url = "";
        let mut published = "";
        let mut author = "";
        let mut snippet = String::new();
        let mut block = std::iter::from_fn(|| {
            let line = lines.next_if(|line| !line.starts_with("Title: "))?;
            if line.trim() == "---" {
                while lines.next_if(|next| next.trim().is_empty()).is_some() {}
                if lines.peek().is_none_or(|next| next.starts_with("Title: ")) {
                    return None;
                }
            }
            Some(line)
        });
        while let Some(line) = block.next() {
            match line.trim().split_once(':') {
                Some(("URL", value)) => url = value.trim(),
                Some(("Published", value)) => published = metadata(value),
                Some(("Author", value)) => author = metadata(value),
                Some(("Highlights" | "Text", value)) => {
                    snippet = excerpt(std::iter::once(value).chain(block));
                    break;
                }
                _ => {}
            }
        }
        if title.is_empty() || !is_http_url(url) || url::Url::parse(url).is_err() {
            continue;
        }
        let url = decode_unreserved_path(url);
        items.push(
            ResultBuilder::new(url, title)
                .published_date(published)
                .author(author)
                .content(snippet)
                .build(),
        );
        if items.len() == MAX_RESULTS {
            break;
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineRegistry, Method};

    fn config() -> EngineConfig {
        EngineConfig::new("exa_mcp", "exa_mcp", "exm", &["general", "web"])
    }

    fn query() -> Query {
        Query::parse("rust 日本語", &EngineRegistry::default(), &[])
    }

    fn parse(body: impl Into<String>) -> Result<Vec<EngineItem>, EngineError> {
        let response = EngineResponse::new(200, ENDPOINT, body.into().into_bytes());
        let mut config = config();
        config.api_key = Some("test-key".into());
        ExaMcp::from_config(&config)
            .unwrap()
            .parse(&response, &query())
    }

    #[test]
    fn anonymous_request_uses_search_defaults() {
        let mut engine = ExaMcp::from_config(&config()).unwrap();
        // Keep the test anonymous even when EXA_API_KEY is set.
        Arc::get_mut(&mut engine).unwrap().api_key = None;
        let request = engine.build_request(&query(), 1).unwrap();
        assert_eq!(request.method, Method::Post);
        assert_eq!(request.url, ENDPOINT);
        assert_eq!(request.headers["content-type"], "application/json");
        assert_eq!(
            request.headers["accept"],
            "application/json, text/event-stream"
        );
        assert!(!request.headers.contains_key("x-api-key"));
        assert_eq!(
            request.json.unwrap(),
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "web_search_exa", "arguments": {
                    "query": "rust 日本語", "numResults": 10, "contextMaxCharacters": 4000
                }}
            })
        );
    }

    #[test]
    fn key_is_sensitive_and_options_are_bounded() {
        let mut config = config();
        config.api_key = Some("test-key".into());
        for (count, chars, expected_count, expected_chars) in
            [(0, 15000, 1, 12000), (30, -1, 20, 500)]
        {
            config.extra.insert("num_results".into(), count.into());
            config
                .extra
                .insert("context_max_characters".into(), chars.into());
            let request = ExaMcp::from_config(&config)
                .unwrap()
                .build_request(&query(), 1)
                .unwrap();
            assert_eq!(request.headers["x-api-key"], "test-key");
            assert!(request.headers["x-api-key"].is_sensitive());
            let body = request.json.unwrap();
            let args = &body["params"]["arguments"];
            assert_eq!(args["numResults"], expected_count);
            assert_eq!(args["contextMaxCharacters"], expected_chars);
        }
        config.api_key = Some("bad\nkey".into());
        assert!(ExaMcp::from_config(&config).is_err());
    }

    #[test]
    fn sse_skips_progress_and_joins_result_data_lines() {
        let stream = concat!(
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n",
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\n",
            "data: \"result\":{\"content\":[{\"type\":\"text\",\n",
            "data: \"text\":\"Title: Found\\nURL: https://example.org/\"}]}}\n\n",
            "data: [DONE]\n\n",
        );
        for body in [stream.to_string(), stream.replace('\n', "\r\n")] {
            let items = parse(body).unwrap();
            assert!(matches!(items.as_slice(), [EngineItem::Result(hit)] if hit.title == "Found"));
        }
    }

    #[test]
    fn highlights_keep_embedded_horizontal_rules() {
        let items = parse_blocks(
            "Title: First\nURL: https://example.org/a\nHighlights: Before\n---\n\nAfter\n---\n\n\
             Title: Second\nURL: https://example.org/b\nHighlights: End\n---\n",
        );
        let [EngineItem::Result(first), EngineItem::Result(second)] = items.as_slice() else {
            panic!("expected two results");
        };
        assert_eq!(first.content, "Before --- After");
        assert_eq!(second.content, "End");
    }

    #[test]
    fn url_field_decodes_unreserved_path_escapes_only() {
        let items = parse_blocks(concat!(
            "Title: Polars\n",
            "URL: https://docs.pola.rs/api/python/stable/reference/api/polars.scan%5Fcsv.html\n",
            "Highlights: doc\n",
            "Title: Reserved\n",
            "URL: https://example.org/sources%5Fsinks/a%2Fb?a=%5F\n",
            "Highlights: doc\n",
        ));
        let [EngineItem::Result(polars), EngineItem::Result(reserved)] = items.as_slice() else {
            panic!("expected two results");
        };
        assert_eq!(
            polars.url,
            "https://docs.pola.rs/api/python/stable/reference/api/polars.scan_csv.html"
        );
        assert_eq!(
            reserved.url,
            "https://example.org/sources_sinks/a%2Fb?a=%5F"
        );
    }

    #[test]
    fn quota_text_requires_no_results_even_without_a_tool_error() {
        for message in [
            "Quota exhausted",
            "LIMIT EXCEEDED",
            "Too many requests",
            "Rate limit",
        ] {
            let content = json!([{"type": "text", "text": message}]);
            for result in [
                json!({"content": content}),
                json!({"content": content, "isError": false}),
            ] {
                assert!(matches!(
                    parse(json!({"result": result}).to_string()),
                    Err(EngineError::TooManyRequests)
                ));
            }
        }
        let text = "Title: Quota management\nURL: https://example.org/\nHighlights: Rate limits";
        let body = json!({"result": {"content": [{"type": "text", "text": text}]}});
        assert_eq!(parse(body.to_string()).unwrap().len(), 1);
    }

    #[test]
    fn sse_parses_multilingual_highlights_and_metadata() {
        let text = "Title: PostgreSQL: Indexes
URL: https://example.org/en
Published: 2026-11-19T14:06:20.000Z
Author: N/A
Highlights:
## Chapter 11
  Using   indexes
---
Title: 索引
URL: https://example.org/ja
Published: none
Author: 山田
Highlights: # 検索";
        let payload = json!({"result": {"content": [
            {"type": "text", "text": text},
            {"type": "image", "text": "Title: Skip\nURL: https://example.org/image"},
            {"type": "text", "text": "\nTitle: Next\nURL: http://example.org/next"}
        ]}});
        let items = parse(format!("event: message\ndata: {payload}\n\ndata: [DONE]\n")).unwrap();
        let [
            EngineItem::Result(en),
            EngineItem::Result(ja),
            EngineItem::Result(next),
        ] = items.as_slice()
        else {
            panic!("expected three search results");
        };
        assert_eq!(en.title, "PostgreSQL: Indexes");
        assert_eq!(en.url, "https://example.org/en");
        assert_eq!(
            en.published_date.as_deref(),
            Some("2026-11-19T14:06:20.000Z")
        );
        assert!(en.author.is_none());
        assert_eq!(en.content, "Chapter 11 Using indexes");
        assert_eq!(ja.title, "索引");
        assert_eq!(ja.author.as_deref(), Some("山田"));
        assert!(ja.published_date.is_none());
        assert_eq!(ja.content, "検索");
        assert_eq!(next.title, "Next");
    }

    #[test]
    fn json_text_is_truncated_at_a_character_boundary() {
        let text = format!(
            "Title: Test\nURL: https://example.org/\nText: {}",
            "界".repeat(501)
        );
        let payload = json!({"result": {"content": [{"type": "text", "text": text}]}});
        let items = parse(payload.to_string()).unwrap();
        let EngineItem::Result(item) = &items[0] else {
            panic!("expected a result")
        };
        assert_eq!(item.content, "界".repeat(500));
    }

    #[test]
    fn quota_errors_take_precedence_over_tool_errors() {
        for result in [
            json!({"_meta": {"ai.exa/rateLimited": true}, "isError": true}),
            json!({"_meta": {"ai.exa/rateLimited": true}}),
            json!({"isError": true, "content": [{"type": "text", "text": "Rate Limit reached"}]}),
            json!({"isError": true, "content": [{"type": "text", "text": "Too Many Requests"}]}),
        ] {
            assert!(matches!(
                parse(json!({"result": result}).to_string()),
                Err(EngineError::TooManyRequests)
            ));
        }
    }

    #[test]
    fn rejects_rpc_tool_and_payload_errors() {
        for body in [
            r#"{"error":{"code":-32603}}"#,
            r#"{"result":{"isError":true,"content":[{"type":"text","text":"failed"}]}}"#,
            "event: message\ndata: [DONE]",
            "data: {broken",
        ] {
            assert!(matches!(parse(body), Err(EngineError::Parse(_))));
        }
    }

    #[test]
    fn only_valid_results_count_toward_the_cap() {
        let mut text = String::from("Title:   \nURL: https://example.org/empty\n");
        for url in [
            "javascript:void(0)",
            "file:///tmp/test",
            "/relative",
            "https://[",
        ] {
            text.push_str(&format!("Title: Invalid\nURL: {url}\n"));
        }
        for i in 0..21 {
            text.push_str(&format!("Title: {i}\nURL: https://example.org/{i}\n\n"));
        }
        let items = parse_blocks(&text);
        assert_eq!(items.len(), 20);
        assert!(matches!(&items[19], EngineItem::Result(last) if last.title == "19"));
    }
}
