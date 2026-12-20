//! Build a local search index of Wikipedia from the official dump.
//!
//! The dump is streamed: HTTP downloads one part, `bzip2` unpacks it, and the
//! pages are indexed as they pass by. Nothing but the index is written to disk.
//! Wikimedia publishes the dumps for exactly this kind of reuse; the text is
//! CC BY-SA, so keep the attribution when showing results.
//!
//! ```text
//! rustxng-wikidump --index index-wikipedia \
//!     --base-url https://ftp.acc.umu.se/mirror/wikimedia.org/dumps/enwiki/20261001/ \
//!     --parallel 3
//! ```
//!
//! Needs `bzip2` on the PATH. A run can be stopped and started
//! again: finished parts are listed in `<index>/parts-done.txt` and skipped.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustxng::localindex::{LocalIndex, Page};
use rustxng::wikitext;

struct Options {
    index: PathBuf,
    base_url: String,
    parallel: usize,
    max_chars: usize,
    min_bytes: usize,
    limit_parts: usize,
    wiki: String,
}

fn usage() -> ! {
    eprintln!(
        "usage: rustxng-wikidump --index DIR --base-url URL [--parallel 3] [--max-chars 800]\n\
         \t[--min-bytes 1500] [--limit-parts N] [--wiki en]\n\n\
         BASE-URL is a dump directory such as\n\
         https://ftp.acc.umu.se/mirror/wikimedia.org/dumps/enwiki/20261001/"
    );
    std::process::exit(2);
}

fn parse_options() -> Options {
    let mut options = Options {
        index: PathBuf::from("index-wikipedia"),
        base_url: String::new(),
        parallel: 3,
        max_chars: 800,
        min_bytes: 1500,
        limit_parts: usize::MAX,
        wiki: "en".to_string(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| usage());
        match flag.as_str() {
            "--index" => options.index = PathBuf::from(value()),
            "--base-url" => options.base_url = value(),
            "--parallel" => options.parallel = value().parse().unwrap_or_else(|_| usage()),
            "--max-chars" => options.max_chars = value().parse().unwrap_or_else(|_| usage()),
            "--min-bytes" => options.min_bytes = value().parse().unwrap_or_else(|_| usage()),
            "--limit-parts" => options.limit_parts = value().parse().unwrap_or_else(|_| usage()),
            "--wiki" => options.wiki = value(),
            _ => usage(),
        }
    }
    if options.base_url.is_empty() {
        usage();
    }
    if !options.base_url.ends_with('/') {
        options.base_url.push('/');
    }
    options.parallel = options.parallel.clamp(1, 4);
    options
}

fn user_agent() -> String {
    rustxng::network::identified_user_agent("")
}

const LISTING_MAX_BYTES: u64 = 8 * 1024 * 1024;
const STDERR_MAX_BYTES: u64 = 8 * 1024;

/// One HTTP GET of `url` with the dump mirrors' connect and total deadlines.
fn fetch(url: &str, max_seconds: u64) -> Result<reqwest::blocking::Response, String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(max_seconds))
        .user_agent(user_agent())
        .build()
        .map_err(|error| format!("download client: {error}"))?;
    let response = client
        .get(url)
        .send()
        .map_err(|error| format!("{url}: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("{url}: HTTP {status}"));
    }
    Ok(response)
}

struct DumpChild {
    child: Child,
    stderr: Option<std::thread::JoinHandle<io::Result<Vec<u8>>>>,
}

impl DumpChild {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        let mut process = Self {
            child: command
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
            stderr: None,
        };
        let stderr = process.child.stderr.take().expect("piped stderr");
        process.stderr = Some(std::thread::Builder::new().spawn(move || {
            let mut stderr = stderr.take(STDERR_MAX_BYTES);
            let mut diagnostic = Vec::new();
            stderr.read_to_end(&mut diagnostic)?;
            io::copy(&mut stderr.into_inner(), &mut io::sink())?;
            Ok(diagnostic)
        })?);
        Ok(process)
    }

    fn wait(&mut self) -> io::Result<(ExitStatus, String)> {
        let status = self.child.wait()?;
        let diagnostic = self
            .stderr
            .take()
            .expect("stderr worker")
            .join()
            .map_err(|_| io::Error::other("stderr worker panicked"))??;
        Ok((
            status,
            String::from_utf8_lossy(&diagnostic).trim().to_owned(),
        ))
    }
}

impl Drop for DumpChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(stderr) = self.stderr.take() {
            let _ = stderr.join();
        }
    }
}

/// The multistream part files listed on a dump page, in listing order.
fn list_parts(base_url: &str) -> Result<Vec<String>, String> {
    let response = fetch(base_url, 60)?;
    let mut listing = Vec::new();
    response
        .take(LISTING_MAX_BYTES + 1)
        .read_to_end(&mut listing)
        .map_err(|error| format!("listing {base_url}: {error}"))?;
    if listing.len() as u64 > LISTING_MAX_BYTES {
        return Err(format!(
            "listing {base_url} exceeds the download size limit"
        ));
    }
    let page = String::from_utf8_lossy(&listing);
    let mut parts = Vec::new();
    let mut rest: &str = &page;
    while let Some(at) = rest.find("href=\"") {
        rest = &rest[at + 6..];
        let Some(end) = rest.find('"') else { break };
        let name = &rest[..end];
        if is_part_name(name) && !parts.iter().any(|known| known == name) {
            parts.push(name.to_string());
        }
        rest = &rest[end..];
    }
    Ok(parts)
}

/// `…-pages-articles-multistream12.xml-p123p456.bz2`, not the index files.
fn is_part_name(name: &str) -> bool {
    name.contains("pages-articles-multistream")
        && !name.contains("index")
        && name.ends_with(".bz2")
        && name.contains(".xml-p")
}

/// One article ready to be indexed.
struct Article {
    url: String,
    title: String,
    body: String,
    snippet: String,
}

/// Largest single line accepted from the dump, in bytes. Legitimate article
/// text sits on one line; this only stops a malformed stream from growing
/// the read buffer without bound.
const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;

/// Reads the dump XML line by line. MediaWiki exports are line-structured,
/// which makes a small scanner enough.
struct Scanner {
    wiki: String,
    max_chars: usize,
    min_bytes: usize,
    seen_pages: u64,
}

impl Scanner {
    /// Feed the whole stream; `sink` receives each article worth indexing.
    fn run(
        &mut self,
        input: impl BufRead,
        mut sink: impl FnMut(Article) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let mut reader = input;
        let mut buffer = Vec::new();
        let mut title = String::new();
        let mut namespace_ok = false;
        let mut redirect = false;
        let mut declared_bytes = 0usize;
        let mut in_page = false;
        let mut in_text = false;
        let mut text = String::new();
        loop {
            buffer.clear();
            // `read_until` alone would let a line without a newline grow the
            // buffer with the whole remaining stream. Article text arrives on
            // a single line, so the cap clears the largest legitimate article
            // several times over while still bounding a corrupt stream.
            let mut limited = std::io::Read::take(&mut reader, MAX_LINE_BYTES as u64 + 1);
            let read = limited.read_until(b'\n', &mut buffer)?;
            if read == 0 {
                if in_page || in_text {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!("the dump ends inside the page {title:?}"),
                    ));
                }
                return Ok(());
            }
            if buffer.len() > MAX_LINE_BYTES && buffer.last() != Some(&b'\n') {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("dump line exceeds {MAX_LINE_BYTES} bytes"),
                ));
            }
            let line = String::from_utf8_lossy(&buffer);
            let trimmed = line.trim_start();
            if in_text {
                if let Some(end) = line.find("</text>") {
                    push_capped(&mut text, &line[..end]);
                    in_text = false;
                } else {
                    push_capped(&mut text, &line);
                }
                continue;
            }
            if trimmed.starts_with("<page>") {
                if in_page {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("a page starts inside the page {title:?}"),
                    ));
                }
                in_page = true;
                title.clear();
                namespace_ok = false;
                redirect = false;
                declared_bytes = 0;
                text.clear();
            } else if let Some(rest) = trimmed.strip_prefix("<title>") {
                title = wikitext::decode_xml(rest.split("</title>").next().unwrap_or(""));
            } else if let Some(rest) = trimmed.strip_prefix("<ns>") {
                namespace_ok = rest.trim_start().starts_with("0</ns>");
            } else if trimmed.starts_with("<redirect") {
                redirect = true;
            } else if trimmed.starts_with("<text") {
                declared_bytes = attribute(trimmed, "bytes")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
                let Some(open_end) = trimmed.find('>') else {
                    continue;
                };
                if trimmed[..open_end].ends_with('/') {
                    continue;
                }
                let content = &trimmed[open_end + 1..];
                match content.find("</text>") {
                    Some(end) => push_capped(&mut text, &content[..end]),
                    None => {
                        push_capped(&mut text, content);
                        in_text = true;
                    }
                }
            } else if trimmed.starts_with("</page>") {
                in_page = false;
                self.seen_pages += 1;
                if namespace_ok && !redirect && declared_bytes >= self.min_bytes {
                    if let Some(article) = self.article(&title, &text) {
                        sink(article)?;
                    }
                }
            }
        }
    }

    fn article(&self, title: &str, wikitext_source: &str) -> Option<Article> {
        if title.is_empty() || title.ends_with("(disambiguation)") {
            return None;
        }
        let source = wikitext::decode_xml(wikitext_source);
        if source
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("#redirect")
        {
            return None;
        }
        let body = wikitext::lead(&source, self.max_chars);
        if body.chars().count() < 80 || body.contains(" may refer to") {
            return None;
        }
        let url = format!(
            "https://{}.wikipedia.org/wiki/{}",
            self.wiki,
            rustxng::engines::wikipedia::wiki_title_path(title)
        );
        let snippet = rustxng::crawl::snippet(&body, 280);
        Some(Article {
            url,
            title: title.to_string(),
            body,
            snippet,
        })
    }
}

/// Keep at most the first part of a very long article in memory.
fn push_capped(target: &mut String, piece: &str) {
    const CAP: usize = 200_000;
    let remaining = CAP.saturating_sub(target.len());
    if piece.len() <= remaining {
        target.push_str(piece);
        return;
    }
    let mut end = remaining;
    while end > 0 && !piece.is_char_boundary(end) {
        end -= 1;
    }
    target.push_str(&piece[..end]);
}

/// The value of `name="…"` in a tag.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let marker = format!("{name}=\"");
    let start = tag.find(&marker)? + marker.len();
    let end = tag[start..].find('"')?;
    Some(&tag[start..start + end])
}

const BATCH_ARTICLES: usize = 2_000;
const BATCH_BYTES: usize = 32 * 1024 * 1024;

fn batch_is_full(articles: usize, bytes: usize) -> bool {
    articles >= BATCH_ARTICLES || bytes >= BATCH_BYTES
}

fn article_footprint(article: &Article) -> usize {
    article.url.len() + article.title.len() + article.body.len() + article.snippet.len()
}

fn flush_articles(
    index: &LocalIndex,
    wiki: &str,
    articles: &mut Vec<Article>,
    indexed: &AtomicU64,
) -> Result<u64, String> {
    if articles.is_empty() {
        return Ok(0);
    }
    let count = articles.len() as u64;
    for article in articles.iter() {
        index.add(&Page {
            url: &article.url,
            title: &article.title,
            body: &article.body,
            lang: wiki,
            snippet: &article.snippet,
        })?;
    }
    index.commit()?;
    articles.clear();
    indexed.fetch_add(count, Ordering::Relaxed);
    Ok(count)
}

/// Index one part, publishing bounded batches as the stream is read.
fn index_part(
    options: &Options,
    index: &LocalIndex,
    name: &str,
    indexed: &AtomicU64,
) -> Result<u64, String> {
    let url = format!("{}{}", options.base_url, name);
    let response = fetch(&url, 7200)?;
    let mut bzip = DumpChild::spawn(Command::new("bzip2").arg("-dc"))
        .map_err(|error| format!("bzip2: {error}"))?;
    let unpacked = bzip.child.stdout.take().ok_or("bzip2 produced no output")?;
    // The response body feeds bzip2 on a worker thread; the scanner drains
    // bzip2's stdout so neither pipe fills up and blocks the other.
    let mut bzip_stdin = bzip.child.stdin.take().ok_or("bzip2 has no stdin")?;
    let writer = std::thread::spawn(move || {
        let mut response = response;
        let result = io::copy(&mut response, &mut bzip_stdin);
        drop(bzip_stdin);
        result
    });
    let mut scanner = Scanner {
        wiki: options.wiki.clone(),
        max_chars: options.max_chars,
        min_bytes: options.min_bytes,
        seen_pages: 0,
    };
    let mut articles = Vec::new();
    let mut batch_bytes = 0usize;
    let mut count = 0_u64;
    let scan_result = scanner.run(BufReader::with_capacity(1 << 20, unpacked), |article| {
        batch_bytes = batch_bytes.saturating_add(article_footprint(&article));
        articles.push(article);
        if batch_is_full(articles.len(), batch_bytes) {
            batch_bytes = 0;
            count += flush_articles(index, &options.wiki, &mut articles, indexed)
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    });
    let (bzip_status, bzip_error) = bzip.wait().map_err(|error| format!("bzip2: {error}"))?;
    let copy_result = writer
        .join()
        .map_err(|_| format!("{name}: download thread panicked"))?;
    scan_result.map_err(|error| format!("{name}: read: {error}"))?;
    copy_result.map_err(|error| format!("{name}: download failed: {error}"))?;
    if !bzip_status.success() {
        return Err(format!("{name}: download or unpack failed: {bzip_error}"));
    }
    if scanner.seen_pages == 0 {
        return Err(format!("{name}: no pages found in the stream"));
    }
    count += flush_articles(index, &options.wiki, &mut articles, indexed)?;
    Ok(count)
}

/// Failed parts, shared by the workers.
#[derive(Default)]
struct FailedParts(Mutex<Vec<String>>);

impl FailedParts {
    /// The list stays valid when a worker panics, so poisoning is ignored.
    fn push(&self, name: String) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(name);
    }

    fn names(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Waits for every worker and returns how many of them panicked.
fn join_workers(workers: Vec<std::thread::JoinHandle<()>>) -> usize {
    workers
        .into_iter()
        .map(|worker| worker.join())
        .filter(Result::is_err)
        .count()
}

/// What went wrong in a run; empty only when every part was finished.
fn run_errors(total: usize, finished: u64, failed: &[String], panicked: usize) -> Vec<String> {
    let mut errors = Vec::new();
    if panicked > 0 {
        errors.push(format!("{panicked} workers panicked"));
    }
    if !failed.is_empty() {
        errors.push(format!(
            "{} parts failed; run the same command again to retry them: {}",
            failed.len(),
            failed.join(", ")
        ));
    }
    if finished != total as u64 {
        errors.push(format!("only {finished} of {total} parts were finished"));
    }
    errors
}

fn main() {
    let options = Arc::new(parse_options());
    let mut parts = match list_parts(&options.base_url) {
        Ok(parts) if !parts.is_empty() => parts,
        Ok(_) => {
            eprintln!("no multistream parts found at {}", options.base_url);
            std::process::exit(1);
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    parts.truncate(options.limit_parts);
    let index = match LocalIndex::open_for_write(&options.index) {
        Ok(index) => Arc::new(index),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    let done_file = options.index.join("parts-done.txt");
    let done: Vec<String> = std::fs::read_to_string(&done_file)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let queue: VecDeque<String> = parts
        .into_iter()
        .filter(|part| !done.contains(part))
        .collect();
    println!(
        "{} parts to index ({} already done), {} at a time",
        queue.len(),
        done.len(),
        options.parallel
    );
    let total = queue.len();
    let queue = Arc::new(Mutex::new(queue));
    let finished = Arc::new(AtomicU64::new(0));
    let indexed = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(FailedParts::default());
    let started = Instant::now();
    let done_lock = Arc::new(Mutex::new(()));

    let workers: Vec<_> = (0..options.parallel)
        .map(|_| {
            let (options, index, queue, finished, indexed, failed, done_lock, done_file) = (
                Arc::clone(&options),
                Arc::clone(&index),
                Arc::clone(&queue),
                Arc::clone(&finished),
                Arc::clone(&indexed),
                Arc::clone(&failed),
                Arc::clone(&done_lock),
                done_file.clone(),
            );
            std::thread::spawn(move || {
                loop {
                    let next = queue
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .pop_front();
                    let Some(name) = next else {
                        return;
                    };
                    let mut result = Err(String::new());
                    for attempt in 1..=3 {
                        result = index_part(&options, &index, &name, &indexed);
                        match &result {
                            Ok(_) => break,
                            Err(error) => eprintln!("attempt {attempt} failed: {error}"),
                        }
                    }
                    match result {
                        Ok(count) => {
                            let completion = index
                                .commit()
                                .and_then(|_| record_done(&done_file, &done_lock, &name));
                            if let Err(error) = completion {
                                eprintln!("completion of {name} failed: {error}");
                                failed.push(name);
                                continue;
                            }
                            let number = finished.fetch_add(1, Ordering::Relaxed) + 1;
                            println!(
                                "[{number}/{total}] {name}: {count} articles (total {}, {:.0} min)",
                                indexed.load(Ordering::Relaxed),
                                started.elapsed().as_secs_f64() / 60.0
                            );
                        }
                        Err(_) => failed.push(name),
                    }
                }
            })
        })
        .collect();
    let panicked = join_workers(workers);
    let final_commit = index.commit();
    println!(
        "indexed {} articles, the index now has {} documents",
        indexed.load(Ordering::Relaxed),
        index.document_count()
    );
    let mut errors = run_errors(
        total,
        finished.load(Ordering::Relaxed),
        &failed.names(),
        panicked,
    );
    if let Err(error) = final_commit {
        errors.push(format!("final commit failed: {error}"));
    }
    for error in &errors {
        eprintln!("{error}");
    }
    if !errors.is_empty() {
        std::process::exit(1);
    }
}

fn record_done(path: &Path, lock: &Mutex<()>, name: &str) -> Result<(), String> {
    let _guard = lock.lock().map_err(|_| "parts-done lock poisoned")?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("open {path:?}: {error}"))?;
    writeln!(file, "{name}").map_err(|error| format!("write {path:?}: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("sync {path:?}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = "<mediawiki>\n  <page>\n    <title>Ada Lovelace</title>\n    <ns>0</ns>\n    <id>1</id>\n    <revision>\n      <text bytes=\"2000\" xml:space=\"preserve\">'''Ada Lovelace''' was an English mathematician and writer, chiefly known for her work on the Analytical Engine.&lt;ref&gt;x&lt;/ref&gt;\n== Life ==\nShe was born in London in 1815 and worked with Charles Babbage on early computing machines.</text>\n    </revision>\n  </page>\n  <page>\n    <title>Ada (redirect)</title>\n    <ns>0</ns>\n    <redirect title=\"Ada Lovelace\" />\n    <revision>\n      <text bytes=\"2000\" xml:space=\"preserve\">#REDIRECT [[Ada Lovelace]]</text>\n    </revision>\n  </page>\n  <page>\n    <title>Talk:Ada Lovelace</title>\n    <ns>1</ns>\n    <revision>\n      <text bytes=\"2000\" xml:space=\"preserve\">A discussion page with enough words to be long enough for the filter, definitely.</text>\n    </revision>\n  </page>\n  <page>\n    <title>Stub</title>\n    <ns>0</ns>\n    <revision>\n      <text bytes=\"300\" xml:space=\"preserve\">Tiny.</text>\n    </revision>\n  </page>\n</mediawiki>\n";

    #[cfg(unix)]
    #[test]
    fn child_stderr_is_drained_with_bounded_diagnostics() {
        let mut child =
            DumpChild::spawn(Command::new("sh").args(["-c", "exec head -c 262144 /dev/zero >&2"]))
                .unwrap();
        let (status, diagnostic) = child.wait().unwrap();
        assert!(status.success());
        assert_eq!(diagnostic.len(), STDERR_MAX_BYTES as usize);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dropping_a_running_child_kills_and_reaps_it() {
        let child = DumpChild::spawn(Command::new("sleep").arg("60")).unwrap();
        let proc_entry = format!("/proc/{}", child.child.id());
        assert!(Path::new(&proc_entry).exists());
        drop(child);
        assert!(!Path::new(&proc_entry).exists());
    }

    #[test]
    fn only_real_articles_are_indexed() {
        let mut scanner = Scanner {
            wiki: "en".into(),
            max_chars: 200,
            min_bytes: 1500,
            seen_pages: 0,
        };
        let mut articles = Vec::new();
        scanner
            .run(DUMP.as_bytes(), |article| {
                articles.push(article);
                Ok(())
            })
            .unwrap();
        assert_eq!(scanner.seen_pages, 4);
        assert_eq!(articles.len(), 1);
        assert_eq!(articles[0].title, "Ada Lovelace");
        assert_eq!(
            articles[0].url,
            "https://en.wikipedia.org/wiki/Ada_Lovelace"
        );
        assert!(
            articles[0]
                .body
                .starts_with("Ada Lovelace was an English mathematician")
        );
        assert!(!articles[0].body.contains("<ref>"));
    }

    #[test]
    fn a_stream_cut_inside_a_page_is_an_error() {
        let scan = |dump: &str| {
            let mut scanner = Scanner {
                wiki: "en".into(),
                max_chars: 200,
                min_bytes: 1500,
                seen_pages: 0,
            };
            scanner.run(dump.as_bytes(), |_| Ok(()))
        };
        // Cut after the first page was read: the count alone looks healthy.
        let second = DUMP.match_indices("<page>").nth(1).unwrap().0;
        for cut in [
            "<page>\n",
            "    <ns>0</ns>\n",
            "REDIRECT [[Ada",
            "</text>\n",
        ] {
            let end = second + DUMP[second..].find(cut).unwrap() + cut.len();
            let error = scan(&DUMP[..end]).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof, "{cut}");
        }
        let closed = second + DUMP[second..].find("</page>\n").unwrap() + "</page>\n".len();
        assert!(scan(&DUMP[..closed]).is_ok());

        let unclosed = DUMP.replacen("</page>", "", 1);
        let error = scan(&unclosed).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_run_succeeds_only_when_every_part_was_finished() {
        let failed = Arc::new(FailedParts::default());
        let shared = Arc::clone(&failed);
        let workers = vec![
            std::thread::spawn(|| {}),
            std::thread::spawn(move || {
                let _held = shared.0.lock().unwrap();
                panic!("worker died while reporting");
            }),
        ];
        let panicked = join_workers(workers);
        assert_eq!(panicked, 1);
        assert!(failed.0.is_poisoned());
        failed.push("part2.bz2".into());
        assert_eq!(failed.names(), ["part2.bz2"]);

        assert!(run_errors(2, 2, &[], 0).is_empty());
        assert!(run_errors(0, 0, &[], 0).is_empty());
        assert_eq!(run_errors(2, 1, &[], 0).len(), 1);
        assert_eq!(run_errors(2, 2, &[], 1).len(), 1);
        assert_eq!(run_errors(2, 2, &failed.names(), 0).len(), 1);
        assert_eq!(run_errors(3, 1, &failed.names(), panicked).len(), 3);
    }

    #[test]
    fn part_names_exclude_index_files() {
        assert!(is_part_name(
            "enwiki-20261001-pages-articles-multistream1.xml-p1p41242.bz2"
        ));
        assert!(!is_part_name(
            "enwiki-20261001-pages-articles-multistream-index1.txt-p1p41242.bz2"
        ));
        assert!(!is_part_name(
            "enwiki-20261001-pages-articles-multistream.xml.bz2"
        ));
    }

    #[test]
    fn capped_text_never_crosses_the_cap_or_splits_utf8() {
        let mut text = "a".repeat(199_999);
        push_capped(&mut text, "éx");
        assert_eq!(text.len(), 199_999);

        let mut text = "a".repeat(199_998);
        push_capped(&mut text, "éx");
        assert_eq!(text.len(), 200_000);
        assert!(text.ends_with('é'));

        let mut text = "a".repeat(199_990);
        push_capped(&mut text, &"b".repeat(64 * 1024 * 1024));
        assert_eq!(text.len(), 200_000);
    }

    #[test]
    fn batch_limits_and_flushes_are_incremental() {
        assert!(!batch_is_full(BATCH_ARTICLES - 1, 0));
        assert!(batch_is_full(BATCH_ARTICLES, 0));
        assert!(batch_is_full(1, BATCH_BYTES));

        let directory = tempfile::tempdir().unwrap();
        let index = LocalIndex::open_for_write(directory.path()).unwrap();
        let indexed = AtomicU64::new(0);
        let mut articles = vec![Article {
            url: "https://en.wikipedia.org/wiki/Test".into(),
            title: "Test".into(),
            body: "indexed body".into(),
            snippet: "indexed body".into(),
        }];
        assert_eq!(
            flush_articles(&index, "en", &mut articles, &indexed).unwrap(),
            1
        );
        assert!(articles.is_empty());
        assert_eq!(indexed.load(Ordering::Relaxed), 1);
        assert_eq!(index.document_count(), 1);
        assert_eq!(
            flush_articles(&index, "en", &mut articles, &indexed).unwrap(),
            0
        );
    }

    #[test]
    fn completion_recording_is_durable_and_failures_are_propagated() {
        let directory = tempfile::tempdir().unwrap();
        let done = directory.path().join("parts-done.txt");
        let lock = Mutex::new(());
        record_done(&done, &lock, "part.bz2").unwrap();
        assert_eq!(std::fs::read_to_string(&done).unwrap(), "part.bz2\n");

        let blocked = directory.path().join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        assert!(record_done(&blocked, &lock, "part.bz2").is_err());
    }
}
