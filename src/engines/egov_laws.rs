//! e-Gov Laws API v2 engine (Digital Agency of Japan).
//!
//! Queries the public keyless keyword endpoint under the Public Data License
//! (Version 1.0, CC BY 4.0 compatible) and only runs on Japanese queries.

use std::sync::Arc;

use crate::engine::util::*;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
    FailureKind,
};
use crate::query::Query;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general"],
    shortcut: "egov",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: true,
    weight: 0.9,
    timeout: 4.0,
};

const API_URL: &str = "https://laws.e-gov.go.jp/api/2/keyword";
const LAW_PAGE_URL: &str = "https://laws.e-gov.go.jp/law/";
const PAGE_SIZE: u32 = 10;

/// Japanese laws search backed by Digital Agency's e-Gov Laws API v2.
pub struct EgovLaws {
    meta: EngineMeta,
}

impl EgovLaws {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

fn has_japanese(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0x3040..=0x30ff
                | 0x3400..=0x4dbf
                | 0x4e00..=0x9fff
                | 0xf900..=0xfaff
                | 0xff61..=0xff9f
                | 0x20000..=0x323af
        )
    })
}

/// Strip site selector words ("e-Gov", "法令検索") when substantive terms remain.
fn strip_egov_selector(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 2 {
        return text.to_string();
    }
    let kept: Vec<&str> = words
        .iter()
        .copied()
        .filter(|word| {
            !matches!(
                word.to_lowercase().as_str(),
                "e-gov" | "egov" | "e-gov法令" | "e-gov法令検索" | "法令検索" | "法令"
            )
        })
        .collect();
    if kept.is_empty() || kept.len() == words.len() {
        return text.to_string();
    }
    kept.join(" ")
}

impl Engine for EgovLaws {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn is_applicable(&self, query: &Query) -> bool {
        has_japanese(&query.query_text())
    }

    fn build_request(&self, query: &Query, pageno: u32) -> Result<EngineRequest, EngineError> {
        let offset = pageno.saturating_sub(1).saturating_mul(PAGE_SIZE);
        let pairs = vec![
            ("keyword", strip_egov_selector(&query.query_text())),
            ("limit", PAGE_SIZE.to_string()),
            ("offset", offset.to_string()),
        ];
        Ok(
            EngineRequest::get(format!("{API_URL}?{}", query_string(&pairs)))
                .header("Accept", "application/json"),
        )
    }

    fn accepts_status(&self, status: u16) -> bool {
        status == 404
    }

    fn parse(
        &self,
        response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        // e-Gov Laws API v2 signals zero keyword hits with HTTP 404 and code 404001.
        if response.status == 404 {
            let is_zero_hits = response
                .json()
                .ok()
                .and_then(|json| {
                    json.get("code")
                        .and_then(|value| value.as_str())
                        .map(|code| code == "404001")
                })
                .unwrap_or(false);
            return if is_zero_hits {
                Ok(Vec::new())
            } else {
                Err(EngineError::Network {
                    kind: FailureKind::Http,
                    message: format!("e-gov laws returned HTTP status {}", response.status),
                })
            };
        }
        let json = response.json()?;
        let Some(items) = json.get("items").and_then(|value| value.as_array()) else {
            return Ok(Vec::new());
        };
        let mut results = Vec::new();
        for item in items {
            let law_id = json_str(item, "law_info.law_id");
            let law_title = json_str(item, "revision_info.law_title");
            if law_id.is_empty() || law_title.is_empty() {
                continue;
            }
            let law_num = json_str(item, "law_info.law_num");
            let title = if law_num.is_empty() {
                law_title
            } else {
                format!("{law_title}（{law_num}）")
            };
            let content = item
                .get("sentences")
                .and_then(|value| value.as_array())
                .and_then(|sentences| sentences.first())
                .map(|sentence| strip_tags(&json_str(sentence, "text")))
                .unwrap_or_default();
            let updated = json_str(item, "revision_info.updated");
            let published = if updated.is_empty() {
                json_str(item, "law_info.promulgation_date")
            } else {
                updated
            };
            results.push(
                ResultBuilder::new(format!("{LAW_PAGE_URL}{law_id}"), title)
                    .content(content)
                    .published_date(published)
                    .metadata("source_license", "PDL 1.0")
                    .metadata(
                        "source_license_url",
                        "https://www.digital.go.jp/resources/open_data/public_data_license_v1.0",
                    )
                    .metadata("source_attribution", "出典：e-Gov法令検索（デジタル庁）")
                    .build(),
            );
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineRegistry;

    fn engine() -> Arc<EgovLaws> {
        let config = EngineConfig::new("e-gov laws", "egov_laws", "egov", &["general"]);
        EgovLaws::from_config(&config).unwrap()
    }

    #[test]
    fn only_runs_on_japanese_queries() {
        let engine = engine();
        let ja = Query::parse("個人情報保護法", &EngineRegistry::default(), &[]);
        let en = Query::parse("rust async runtime", &EngineRegistry::default(), &[]);
        assert!(engine.is_applicable(&ja));
        assert!(!engine.is_applicable(&en));
        assert_eq!(
            strip_egov_selector("個人情報保護法 e-Gov"),
            "個人情報保護法"
        );
        assert_eq!(strip_egov_selector("e-Gov 法令検索"), "e-Gov 法令検索");
    }

    #[test]
    fn builds_paged_keyword_request_and_parses_v2_response() {
        let engine = engine();
        let query = Query::parse("個人情報", &EngineRegistry::default(), &[]);
        let req = engine.build_request(&query, 2).unwrap();
        assert!(req.url.starts_with(API_URL));
        assert!(req.url.contains("offset=10"));
        assert!(req.url.contains("limit=10"));

        let body = r#"{
            "items": [{
                "law_info": {
                    "law_id": "415AC0000000057",
                    "law_num": "平成十五年法律第五十七号",
                    "promulgation_date": "2003-05-30"
                },
                "revision_info": {
                    "law_title": "個人情報の保護に関する法律",
                    "updated": "2025-09-08T10:45:13+09:00"
                },
                "sentences": [{
                    "text": "<span>個人情報</span>の適正な取扱いを定める。"
                }]
            }]
        }"#;
        let response = EngineResponse::new(200, req.url, body.as_bytes().to_vec());
        let items = engine.parse(&response, &query).unwrap();
        assert_eq!(items.len(), 1);
        let EngineItem::Result(result) = &items[0] else {
            panic!("expected search result");
        };
        assert_eq!(result.url, "https://laws.e-gov.go.jp/law/415AC0000000057");
        assert_eq!(
            result.title,
            "個人情報の保護に関する法律（平成十五年法律第五十七号）"
        );
        assert_eq!(result.content, "個人情報の適正な取扱いを定める。");
        assert_eq!(
            result.published_date.as_deref(),
            Some("2025-09-08T10:45:13+09:00")
        );
        assert_eq!(result.metadata["source_license"], "PDL 1.0");
    }

    #[test]
    fn treats_404001_as_empty_results_and_other_404s_as_http_error() {
        let engine = engine();
        let query = Query::parse("月面基地", &EngineRegistry::default(), &[]);
        assert!(engine.accepts_status(404));
        assert!(!engine.accepts_status(500));

        let zero_hits = r#"{"code":"404001","message":"取得結果が０件です。"}"#;
        let response = EngineResponse::new(404, API_URL, zero_hits.as_bytes().to_vec());
        assert!(engine.parse(&response, &query).unwrap().is_empty());

        for body in [
            r#"{"code":"404999","message":"not found"}"#,
            "<html>404 Not Found</html>",
        ] {
            let response = EngineResponse::new(404, API_URL, body.as_bytes().to_vec());
            let err = engine.parse(&response, &query).unwrap_err();
            assert_eq!(FailureKind::from(&err), FailureKind::Http);
        }
    }
}
