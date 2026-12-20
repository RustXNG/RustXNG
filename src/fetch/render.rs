// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::AcceptLanguage;
use super::direct::{MAX_BODY_BYTES, is_fetchable};
use crate::network::{CappedReadError, read_capped_body};

const RENDER_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REQUESTS: usize = 64;
const MAX_RESOURCE_BYTES: usize = 16 * 1024 * 1024;
// Room for the JSON keys around a worst-case base64 payload.
const PROTOCOL_ENVELOPE_BYTES: usize = 256;
static RENDERERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

fn renderer_line_cap(max_bytes: usize) -> usize {
    max_bytes
        .div_ceil(3)
        .saturating_mul(4)
        .saturating_add(PROTOCOL_ENVELOPE_BYTES)
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Message {
    Fetch {
        id: u64,
        url: String,
        method: String,
    },
    Html {
        body: String,
    },
    Error {
        message: String,
    },
}

pub(super) async fn render(
    client: &reqwest::Client,
    command: &[String],
    url: reqwest::Url,
    media_type: &'static str,
    html: String,
    language: &AcceptLanguage,
    max_bytes: usize,
) -> Result<String, String> {
    let job = RenderJob {
        client: client.clone(),
        command: command.to_vec(),
        url,
        media_type,
        html,
        language: language.clone(),
        max_bytes,
    };
    let (cancel, mut cancelled) = tokio::sync::oneshot::channel::<()>();
    // Keep cleanup alive after caller cancellation.
    let result = tokio::spawn(async move {
        let _permit = tokio::select! {
            permit = RENDERERS.acquire() => permit.map_err(|error| error.to_string())?,
            _ = &mut cancelled => return Err("page rendering cancelled".into()),
        };
        run(job, &mut cancelled).await
    })
    .await
    .map_err(|error| format!("page renderer task failed: {error}"))?;
    drop(cancel);
    result
}

/// Everything one render pass needs; [`run`] stays under Clippy's 7-arg limit.
struct RenderJob {
    client: reqwest::Client,
    command: Vec<String>,
    url: reqwest::Url,
    media_type: &'static str,
    html: String,
    language: AcceptLanguage,
    max_bytes: usize,
}

async fn run(
    job: RenderJob,
    cancelled: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<String, String> {
    let RenderJob {
        client,
        command,
        url,
        media_type,
        html,
        language,
        max_bytes,
    } = job;
    let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
    let mut process = tokio::process::Command::new(&command[0]);
    let mut child = super::pdf::safe_child_env(&mut process)
        .args(&command[1..])
        .env("TMPDIR", directory.path())
        .env("TEMP", directory.path())
        .env("TMP", directory.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot start page renderer: {error}"))?;
    let mut input = child.stdin.take().ok_or("page renderer has no stdin")?;
    let output = child.stdout.take().ok_or("page renderer has no stdout")?;
    let mut lines = BufReader::new(output);
    let line_cap = renderer_line_cap(max_bytes);
    let rendering = async {
        write_message(
            &mut input,
            &json!({"url": url.as_str(), "html": html,
                "content_type": media_type, "max_bytes": max_bytes}),
        )
        .await?;
        let mut requests = 0;
        let mut remaining = MAX_RESOURCE_BYTES;
        let rendered = loop {
            let line = read_protocol_line(&mut lines, line_cap)
                .await?
                .ok_or("page renderer exited without HTML")?;
            let message: Message = serde_json::from_str(&line)
                .map_err(|_| "invalid page renderer response".to_string())?;
            match message {
                Message::Fetch { id, url, method } => {
                    requests += 1;
                    if requests > MAX_REQUESTS {
                        write_message(&mut input, &resource_limit_reply(id)).await?;
                        continue;
                    }
                    let (status, headers, body) =
                        resource(&client, &url, &method, remaining, &language).await?;
                    remaining -= body.len();
                    write_message(
                        &mut input,
                        &json!({"id": id, "status": status, "headers": headers,
                            "body": STANDARD.encode(body)}),
                    )
                    .await?;
                }
                Message::Html { body } => {
                    let bytes = STANDARD
                        .decode(body)
                        .map_err(|_| "invalid rendered HTML encoding")?;
                    if bytes.len() > max_bytes {
                        return Err(format!(
                            "rendered HTML exceeds the {} body limit",
                            super::direct::body_limit_label(max_bytes)
                        ));
                    }
                    break String::from_utf8(bytes).map_err(|_| "rendered HTML is not UTF-8")?;
                }
                Message::Error { message } => {
                    let message: String = message.chars().take(1024).collect();
                    return Err(format!("page rendering failed: {message}"));
                }
            }
        };
        drop(input);
        let status = child
            .wait()
            .await
            .map_err(|error| format!("cannot wait for page renderer: {error}"))?;
        if !status.success() {
            return Err(format!("page renderer exited with {status}"));
        }
        Ok(rendered)
    };
    let result = tokio::select! {
        _ = cancelled => Err("page rendering cancelled".into()),
        result = tokio::time::timeout(RENDER_TIMEOUT, rendering) => result
            .map_err(|_| "page rendering exceeded 15 seconds".to_string())
            .and_then(|result| result),
    };
    if result.is_err()
        && !matches!(
            tokio::time::timeout(Duration::from_secs(3), child.wait()).await,
            Ok(Ok(_))
        )
    {
        let _ = child.kill().await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match std::fs::remove_dir_all(directory.path()) {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) if tokio::time::Instant::now() >= deadline => {
                return Err(format!(
                    "cannot remove page renderer temporary files: {error}"
                ));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    result
}

fn resource_limit_reply(id: u64) -> serde_json::Value {
    json!({"id": id, "status": 204, "headers": {}, "body": ""})
}

fn decode_protocol_line(mut line: Vec<u8>) -> Result<String, String> {
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    String::from_utf8(line).map_err(|_| "page renderer response is not UTF-8".to_string())
}

async fn read_protocol_line<R>(reader: &mut R, max_bytes: usize) -> Result<Option<String>, String>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|error| format!("cannot read page renderer: {error}"))?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                decode_protocol_line(line).map(Some)
            };
        }
        let room = max_bytes.saturating_add(1).saturating_sub(line.len());
        if room == 0 {
            return Err(format!(
                "page renderer response exceeds the {max_bytes} byte line limit"
            ));
        }
        let scan = available.len().min(room);
        let newline = available[..scan].iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(scan, |index| index + 1);
        line.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            return decode_protocol_line(line).map(Some);
        }
        if line.len() > max_bytes {
            return Err(format!(
                "page renderer response exceeds the {max_bytes} byte line limit"
            ));
        }
    }
}

async fn write_message(
    input: &mut tokio::process::ChildStdin,
    message: &serde_json::Value,
) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(message).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    input
        .write_all(&bytes)
        .await
        .map_err(|error| format!("cannot write to page renderer: {error}"))
}

async fn resource(
    client: &reqwest::Client,
    url: &str,
    method: &str,
    remaining: usize,
    language: &AcceptLanguage,
) -> Result<(u16, BTreeMap<String, String>, Vec<u8>), String> {
    let url = reqwest::Url::parse(url).map_err(|_| "invalid rendered resource URL")?;
    if !is_fetchable(&url) {
        return Err("only public http(s) rendering resources can be read".into());
    }
    let method = match method {
        "GET" => reqwest::Method::GET,
        "HEAD" => reqwest::Method::HEAD,
        _ => return Err("page rendering only supports GET and HEAD resources".into()),
    };
    let mut response = language
        .apply(client.request(method, url.clone()))
        .send()
        .await
        .map_err(|error| {
            if let Some(source) = std::error::Error::source(&error) {
                format!("rendering resource could not be fetched: {error}: {source}")
            } else {
                format!("rendering resource could not be fetched: {error}")
            }
        })?;
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .filter(|(name, _)| {
            matches!(
                name.as_str(),
                "content-type"
                    | "access-control-allow-origin"
                    | "access-control-allow-credentials"
                    | "access-control-expose-headers"
            )
        })
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.to_string(), value.to_string()))
        })
        .collect();
    let limit = MAX_BODY_BYTES.min(remaining);
    let body = read_capped_body(&mut response, limit)
        .await
        .map_err(|error| match error {
            CappedReadError::Transport(error) => error.to_string(),
            CappedReadError::TooLarge => {
                "page rendering exceeds its decoded resource byte limit".to_string()
            }
        })?;
    Ok((status, headers, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use axum::http::{HeaderMap, header};
    use axum::{Router, routing::get};

    #[tokio::test]
    async fn broker_applies_the_explicit_language_without_weakening_destination_checks() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = requests.clone();
        let app = Router::new().route(
            "/resource",
            get(move |headers: HeaderMap| {
                let language = headers
                    .get(header::ACCEPT_LANGUAGE)
                    .map(|value| value.to_str().unwrap().to_string());
                observed.lock().unwrap().push(language);
                async { "resource text" }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (client, _) = super::super::direct::public_client(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let url = format!("http://example.test:{}/resource", address.port());
        let korean = AcceptLanguage::parse("ko-KR,ko;q=0.9").unwrap();
        for (method, language) in [
            ("GET", AcceptLanguage::default()),
            ("GET", korean.clone()),
            ("HEAD", korean.clone()),
        ] {
            assert_eq!(
                resource(&client, &url, method, 1024, &language)
                    .await
                    .unwrap()
                    .0,
                200
            );
        }
        for (url, method) in [(format!("http://{address}/resource"), "GET"), (url, "POST")] {
            assert!(
                resource(&client, &url, method, 1024, &korean)
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            *requests.lock().unwrap(),
            [
                None,
                Some("ko-kr,ko;q=0.9".into()),
                Some("ko-kr,ko;q=0.9".into())
            ]
        );
        server.abort();
    }

    #[tokio::test]
    async fn resource_redirects_are_followed_inside_the_validated_policy() {
        let app = Router::new()
            .route("/resource", get(|| async { "redirected text" }))
            .route(
                "/jump",
                get(|| async { axum::response::Redirect::temporary("/resource") }),
            )
            .route(
                "/private-jump",
                get(|| async { axum::response::Redirect::temporary("http://127.0.0.1/") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (client, _) = super::super::direct::public_client(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let language = AcceptLanguage::default();
        let jump = format!("http://example.test:{}/jump", address.port());
        let (status, _, body) = resource(&client, &jump, "GET", 1024, &language)
            .await
            .unwrap();
        assert_eq!(status, 200);
        assert_eq!(body.as_slice(), b"redirected text".as_slice());
        let private = format!("http://example.test:{}/private-jump", address.port());
        let error = resource(&client, &private, "GET", 1024, &language)
            .await
            .unwrap_err();
        assert!(
            error.contains("redirect to a non-public address"),
            "{error}"
        );
        server.abort();
    }

    #[test]
    fn line_cap_accepts_a_full_base64_html_envelope() {
        for size in [1, 2, 3, 1024] {
            let body = STANDARD.encode(vec![b'x'; size]);
            let line = serde_json::to_string(&serde_json::json!({
                "type": "html",
                "body": body,
            }))
            .unwrap();
            assert!(
                line.len() <= renderer_line_cap(size),
                "size {size}: {} > {}",
                line.len(),
                renderer_line_cap(size)
            );
        }
    }

    #[tokio::test]
    async fn protocol_line_limit_applies_per_line_not_to_the_whole_stream() {
        let cap = renderer_line_cap(3);
        let fetch = format!(
            "{{\"type\":\"fetch\",\"id\":1,\"url\":\"{}\",\"method\":\"GET\"}}",
            "/".repeat(180)
        );
        let html = serde_json::json!({"type": "html", "body": "eA"}).to_string();
        assert!(fetch.len() < cap && html.len() < cap);
        let input = format!("{fetch}\n{fetch}\n{html}\n");
        assert!(input.len() > cap);
        let mut reader = BufReader::new(input.as_bytes());
        for expected in [fetch.as_str(), fetch.as_str(), html.as_str()] {
            assert_eq!(
                read_protocol_line(&mut reader, cap).await.unwrap(),
                Some(expected.to_string())
            );
        }
        assert_eq!(read_protocol_line(&mut reader, cap).await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_overlong_protocol_line_is_rejected() {
        let cap = renderer_line_cap(3);
        let input = vec![b'x'; cap + 2];
        let mut reader = BufReader::new(input.as_slice());
        let error = read_protocol_line(&mut reader, cap).await.unwrap_err();
        assert!(error.contains("byte line limit"), "{error}");
    }

    #[test]
    fn the_resource_limit_reply_is_empty_but_successful() {
        assert_eq!(
            resource_limit_reply(65),
            serde_json::json!({"id": 65, "status": 204, "headers": {}, "body": ""})
        );
    }
}
