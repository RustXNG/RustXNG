// SPDX-License-Identifier: AGPL-3.0-or-later

use std::io::{Seek, Write};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_EXTRACT_TIMEOUT_SECS: u64 = 15;
const MIN_EXTRACT_TIMEOUT_SECS: u64 = 1;
const MAX_EXTRACT_TIMEOUT_SECS: u64 = 300;
/// Longer fragments are not words; the cap keeps dehyphenation linear.
const MAX_WORD_CHARS: usize = 64;

fn extract_timeout() -> Duration {
    parse_extract_timeout(std::env::var("RUSTXNG_PDF_TIMEOUT_SECS").ok().as_deref())
}

fn parse_extract_timeout(value: Option<&str>) -> Duration {
    let seconds = value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| {
            value
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| value.parse().unwrap_or(MAX_EXTRACT_TIMEOUT_SECS))
        })
        .unwrap_or(DEFAULT_EXTRACT_TIMEOUT_SECS)
        .clamp(MIN_EXTRACT_TIMEOUT_SECS, MAX_EXTRACT_TIMEOUT_SECS);
    Duration::from_secs(seconds)
}

/// A PDF text extraction with page boundaries preserved.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PdfDocument {
    pub pages: Vec<String>,
    pub text: String,
    pub page_count: usize,
}

pub(crate) async fn extract(bytes: Vec<u8>, max_chars: usize) -> Result<String, String> {
    extract_with_command(bytes, max_chars, Command::new("pdftotext")).await
}

pub async fn extract_document(bytes: Vec<u8>, max_chars: usize) -> Result<PdfDocument, String> {
    extract_document_with_command(bytes, max_chars, Command::new("pdftotext")).await
}

async fn extract_with_command(
    bytes: Vec<u8>,
    max_chars: usize,
    command: Command,
) -> Result<String, String> {
    let raw = extract_raw_text(bytes, command).await?;
    post_process(extract_timeout(), move || flat_text(&raw, max_chars)).await
}

async fn extract_document_with_command(
    bytes: Vec<u8>,
    max_chars: usize,
    command: Command,
) -> Result<PdfDocument, String> {
    let raw = extract_raw_text(bytes, command).await?;
    post_process(extract_timeout(), move || pdf_pages(&raw, max_chars)).await
}

// The legacy reader API is a flat text stream; paragraph structure remains
// available through extract_document for structured callers.
fn flat_text(raw: &str, max_chars: usize) -> Result<String, String> {
    let document = pdf_pages(raw, usize::MAX)?;
    let text = crate::content::normalise(&document.text);
    if text.is_empty() {
        return Err("PDF has no extractable text; scanned documents require OCR".into());
    }
    Ok(crate::content::truncate(&text, max_chars))
}

/// Runs CPU-bound text cleanup off the async workers, within `timeout`.
async fn post_process<T: Send + 'static>(
    timeout: Duration,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::time::timeout(timeout, tokio::task::spawn_blocking(work))
        .await
        .map_err(|_| "PDF text post-processing timed out".to_string())?
        .map_err(|error| format!("PDF text post-processing failed: {error}"))?
}

pub(super) fn safe_child_env(command: &mut Command) -> &mut Command {
    command.env_clear().envs(
        [
            "PATH",
            "HOME",
            "TMPDIR",
            "TEMP",
            "TMP",
            "LANG",
            "LC_ALL",
            "TZ",
            "LD_LIBRARY_PATH",
            "XDG_CACHE_HOME",
            "PLAYWRIGHT_BROWSERS_PATH",
            "SYSTEMROOT",
            "WINDIR",
            "COMSPEC",
            "PATHEXT",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "PROGRAMDATA",
            "PROGRAMFILES",
            "PROGRAMFILES(X86)",
            "COMMONPROGRAMFILES",
            "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE",
        ]
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name, value))),
    )
}

async fn extract_raw_text(bytes: Vec<u8>, mut command: Command) -> Result<String, String> {
    let input = tokio::task::spawn_blocking(move || {
        let mut input = tempfile::tempfile()?;
        input.write_all(&bytes)?;
        input.rewind()?;
        Ok::<_, std::io::Error>(input)
    })
    .await
    .map_err(|error| format!("PDF preparation failed: {error}"))?
    .map_err(|error| format!("PDF preparation failed: {error}"))?;
    let mut child = safe_child_env(&mut command)
        .args(["-enc", "UTF-8", "-", "-"])
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                "PDF extraction requires pdftotext (Poppler) on PATH".to_string()
            } else {
                format!("PDF extractor could not be started: {error}")
            }
        })?;
    let bytes = collect_output(&mut child, extract_timeout(), MAX_OUTPUT_BYTES).await?;
    String::from_utf8(bytes).map_err(|_| "PDF extractor returned invalid UTF-8".to_string())
}

fn pdf_pages(extracted: &str, max_chars: usize) -> Result<PdfDocument, String> {
    const SEPARATOR: &str = "\n\n\x0c\n\n";
    if extracted.trim().is_empty() {
        return Err("PDF has no extractable text; scanned documents require OCR".into());
    }
    // Poppler writes a terminal form feed even when the final page is blank.
    let extracted = extracted.strip_suffix('\x0c').unwrap_or(extracted);
    let mut page_count = 0;
    let mut remaining = max_chars;
    let mut pages = Vec::new();
    let mut text = String::new();
    for page in extracted.split('\x0c') {
        page_count += 1;
        if remaining == 0 {
            continue;
        }
        if page_count > 1 {
            if remaining < SEPARATOR.len() {
                remaining = 0;
                continue;
            }
            remaining -= SEPARATOR.len();
            text.push_str(SEPARATOR);
        }
        let page = clean_pdf_page(page);
        let prefix = crate::content::utf8_prefix(&page, remaining);
        remaining -= prefix.chars().count();
        text.push_str(prefix);
        pages.push(prefix.to_string());
    }
    Ok(PdfDocument {
        pages,
        text,
        page_count,
    })
}

/// Keep paragraph breaks while joining the line wraps pdftotext emits inside them.
fn clean_pdf_page(page: &str) -> String {
    let page = page.replace("\r\n", "\n").replace('\r', "\n");
    let mut paragraphs = Vec::new();
    let mut lines = Vec::new();
    let flush = |lines: &mut Vec<String>, paragraphs: &mut Vec<String>| {
        if !lines.is_empty() {
            paragraphs.push(join_pdf_lines(lines));
            lines.clear();
        }
    };
    for line in page.lines() {
        let line = line.trim();
        if line.is_empty() {
            flush(&mut lines, &mut paragraphs);
        } else {
            lines.push(line.to_string());
        }
    }
    flush(&mut lines, &mut paragraphs);
    paragraphs.join("\n\n")
}

fn join_pdf_lines(lines: &[String]) -> String {
    let mut joined = String::new();
    for line in lines {
        if joined.is_empty() {
            joined.push_str(line);
        } else if !join_hyphen_wrap(&mut joined, line) {
            joined.push(' ');
            joined.push_str(line);
        }
    }
    joined
}

fn join_hyphen_wrap(joined: &mut String, next: &str) -> bool {
    let Some(hyphen) = joined
        .chars()
        .last()
        .filter(|c| matches!(*c, '-' | '\u{ad}'))
    else {
        return false;
    };
    let Some(first) = next.chars().next().filter(|c| c.is_alphanumeric()) else {
        return false;
    };
    let hyphen_len = hyphen.len_utf8();
    let stem_end = joined.len() - hyphen_len;
    let before = &joined[..stem_end];
    if !before.chars().last().is_some_and(|c| c.is_alphabetic()) {
        return false;
    }
    let remove = hyphen == '\u{ad}'
        || (first.is_alphabetic()
            && merged_word_evidence(trailing_word(before), leading_word(next)));
    if remove {
        joined.truncate(stem_end);
    }
    joined.push_str(next);
    true
}

// One char past the cap is kept so oversized fragments stay detectably long.
fn trailing_word(text: &str) -> &str {
    let start = text
        .char_indices()
        .rev()
        .take(MAX_WORD_CHARS + 1)
        .take_while(|(_, c)| c.is_alphabetic())
        .last()
        .map_or(text.len(), |(index, _)| index);
    &text[start..]
}

fn leading_word(text: &str) -> &str {
    let end = text
        .char_indices()
        .take(MAX_WORD_CHARS + 1)
        .take_while(|(_, c)| c.is_alphabetic())
        .last()
        .map_or(0, |(index, c)| index + c.len_utf8());
    &text[..end]
}

fn merged_word_evidence(left: &str, right: &str) -> bool {
    static ENCODING: OnceLock<&tiktoken::CoreBpe> = OnceLock::new();
    let lengths = 2..=MAX_WORD_CHARS;
    if !lengths.contains(&left.chars().count())
        || !lengths.contains(&right.chars().count())
        || !left.chars().all(|c| c.is_lowercase() && c.is_alphabetic())
        || !right.chars().all(|c| c.is_lowercase() && c.is_alphabetic())
    {
        return false;
    }
    let merged = format!("{left}{right}");
    let encoding = ENCODING.get_or_init(|| {
        tiktoken::get_encoding("cl100k_base").expect("bundled cl100k_base encoding")
    });
    // A true word compresses better as one piece; a compound remains most
    // efficient as its two independent parts.
    encoding.count(&merged) < encoding.count(left) + encoding.count(right)
}

async fn collect_output(
    child: &mut Child,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let stdout = child.stdout.take().expect("stdout is piped");
    let result = tokio::time::timeout(timeout, async {
        let mut bytes = Vec::new();
        stdout
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| format!("PDF text could not be read: {error}"))?;
        if bytes.len() > max_bytes {
            return Err(format!(
                "PDF text exceeds the {max_bytes} byte extraction limit"
            ));
        }
        let status = child
            .wait()
            .await
            .map_err(|error| format!("PDF extractor could not be awaited: {error}"))?;
        if !status.success() {
            return Err(format!("PDF text extraction failed ({status})"));
        }
        Ok(bytes)
    })
    .await
    .unwrap_or_else(|_| Err("PDF text extraction timed out".into()));
    if result.is_err() {
        let _ = child.kill().await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_timeout_parsing_is_bounded() {
        assert_eq!(parse_extract_timeout(None), Duration::from_secs(15));
        assert_eq!(parse_extract_timeout(Some("7")), Duration::from_secs(7));
        assert_eq!(parse_extract_timeout(Some(" 9 ")), Duration::from_secs(9));
        assert_eq!(parse_extract_timeout(Some("0")), Duration::from_secs(1));
        assert_eq!(parse_extract_timeout(Some("999")), Duration::from_secs(300));
        assert_eq!(
            parse_extract_timeout(Some("999999999999999999999999")),
            Duration::from_secs(300)
        );
        assert_eq!(parse_extract_timeout(Some("junk")), Duration::from_secs(15));
    }

    #[test]
    fn wrapped_pdf_lines_are_dehyphenated_conservatively() {
        assert_eq!(clean_pdf_page("docu-\nment"), "document");
        assert_eq!(clean_pdf_page("infor-\nmation"), "information");
        assert_eq!(clean_pdf_page("docu\u{ad}\nment"), "document");
        assert_eq!(clean_pdf_page("well-\nknown"), "well-known");
        assert_eq!(clean_pdf_page("long-\nterm"), "long-term");
        assert_eq!(clean_pdf_page("total -\n42"), "total - 42");
    }

    #[test]
    fn oversized_fragments_are_not_tokenized_as_words() {
        let stem = "a".repeat(MAX_WORD_CHARS + 1);
        assert_eq!(
            trailing_word(&format!("x {stem}{stem}")).len(),
            MAX_WORD_CHARS + 1
        );
        assert_eq!(leading_word(&stem.repeat(2)).len(), MAX_WORD_CHARS + 1);
        assert_eq!(
            clean_pdf_page(&format!("{stem}-\nment")),
            format!("{stem}-ment")
        );
    }

    #[test]
    fn hyphen_wrapped_text_is_processed_in_linear_time() {
        // Load the vocabulary outside the timed section.
        assert_eq!(clean_pdf_page("docu-\nment"), "document");
        // These runs merge into an ever longer word, quadratic without the cap.
        let line = format!("{}-\n", "a".repeat(39));
        let page = format!("{}end", line.repeat(2_000));
        let started = std::time::Instant::now();
        let document = pdf_pages(&page, usize::MAX).unwrap();
        let elapsed = started.elapsed();
        assert!(document.text.ends_with("end"));
        assert!(elapsed < Duration::from_millis(250), "took {elapsed:?}");
    }

    #[tokio::test]
    async fn post_processing_is_bounded_and_off_the_async_worker() {
        let worker = std::thread::current().id();
        let other = post_process(Duration::from_secs(5), move || {
            Ok(std::thread::current().id())
        })
        .await
        .unwrap();
        assert_ne!(other, worker);

        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let error = post_process(Duration::from_millis(20), move || {
            let _ = blocked.recv_timeout(Duration::from_secs(5));
            Ok(())
        })
        .await
        .unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        drop(release);
    }

    #[test]
    fn page_limit_preserves_real_blank_pages_and_caps_the_joined_text() {
        let pages = pdf_pages("一二三\x0c\x0c第四頁\x0c\x0c", 100).unwrap();
        assert_eq!(pages.page_count, 4);
        assert_eq!(pages.pages, ["一二三", "", "第四頁", ""]);
        let clipped = pdf_pages("一二三\x0c第四頁\x0c\x0c", 10).unwrap();
        assert_eq!(clipped.page_count, 3);
        assert_eq!(clipped.pages, ["一二三", "第四"]);
        assert_eq!(clipped.text, "一二三\n\n\x0c\n\n第四");
        assert_eq!(clipped.text.chars().count(), 10);
    }

    #[tokio::test]
    async fn missing_extractor_has_an_installation_error() {
        let directory = tempfile::tempdir().unwrap();
        let command = Command::new(directory.path().join("missing-pdftotext"));
        let error = extract_with_command(Vec::new(), 100, command)
            .await
            .unwrap_err();
        assert!(error.contains("requires pdftotext (Poppler) on PATH"));
    }

    #[tokio::test]
    async fn pdf_without_text_requires_ocr() {
        let error = extract(
            include_bytes!("../../tests/fixtures/empty.pdf").to_vec(),
            100,
        )
        .await
        .unwrap_err();
        assert!(error.contains("no extractable text"), "{error}");
    }

    #[tokio::test]
    async fn malformed_pdf_is_an_error() {
        let error = extract(b"%PDF-1.4\ninvalid\n".to_vec(), 100)
            .await
            .unwrap_err();
        assert!(error.contains("PDF text extraction failed"), "{error}");
    }

    fn output_child(mode: &str) -> Child {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "fetch::pdf::tests::child_output", "--nocapture"])
            .env("RUSTXNG_PDF_TEST_CHILD", mode)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    #[test]
    fn child_output() {
        let Ok(mode) = std::env::var("RUSTXNG_PDF_TEST_CHILD") else {
            return;
        };
        if mode == "output" {
            std::io::stdout().write_all(b"fixture output").unwrap();
            std::io::stdout().flush().unwrap();
            std::process::exit(0);
        }
        if mode == "excess" {
            std::io::stdout().write_all(&[b'x'; 4096]).unwrap();
            std::io::stdout().flush().unwrap();
        }
        std::thread::sleep(Duration::from_secs(30));
    }

    #[tokio::test]
    async fn extraction_limits_terminate_and_reap_the_child() {
        let mut excess = output_child("excess");
        let error = collect_output(&mut excess, extract_timeout(), 64)
            .await
            .unwrap_err();
        assert!(error.contains("extraction limit"), "{error}");
        assert!(excess.try_wait().unwrap().is_some());

        let mut stalled = output_child("stall");
        let error = collect_output(&mut stalled, Duration::from_millis(200), 64)
            .await
            .unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        assert!(stalled.try_wait().unwrap().is_some());
    }

    #[tokio::test]
    async fn output_limit_accepts_exactly_the_cap() {
        let output = collect_output(&mut output_child("output"), extract_timeout(), 1024)
            .await
            .unwrap();
        let exact = collect_output(&mut output_child("output"), extract_timeout(), output.len())
            .await
            .unwrap();
        assert_eq!(exact, output);
        assert!(
            collect_output(
                &mut output_child("output"),
                extract_timeout(),
                output.len() - 1,
            )
            .await
            .unwrap_err()
            .contains("extraction limit")
        );
    }
}
