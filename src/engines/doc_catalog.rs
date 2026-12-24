//! Official documentation pages by title, from a catalog built into the binary.
//!
//! Free search APIs find a project's home page but rarely the page the query
//! asks for. The catalog lists URLs and titles that projects publish in Sphinx
//! inventories, sitemaps and contents pages (`tools/build_doc_catalog.py`).
//! Only queries that name a cataloged project are answered.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, BufRead, BufReader, Write};
use std::sync::{Arc, OnceLock};

use crate::engine::util::ResultBuilder;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

// engine-id: doc_catalog

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "it"],
    shortcut: "docs",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 2.0,
};

const CATALOG: &[u8] = include_bytes!("../../data/doc-catalog.tsv.gz");
const MAX_RESULTS: usize = 5;
/// Candidates decoded for URL-based rescoring before the final cut.
const POOL: usize = 3 * MAX_RESULTS;
/// Share of a score taken from pages under `/faq/` or `/c-api/` nobody asked for.
const OFF_TOPIC_PENALTY: f64 = 0.45;
/// Share of a score added to `/tutorial/` and `/guide/` pages for beginner queries.
const TUTORIAL_LIFT: f64 = 0.3;
/// Words that name a thing a page documents rather than the page itself.
const SOFT_TERMS: &[&[u8]] = &[b"method"];
/// Words asking for a beginner path through the documentation.
const TUTORIAL_WORDS: &[&str] = &[
    "tutorial",
    "getting started",
    "チュートリアル",
    "入門",
    "튜토리얼",
    "입문",
];
/// Words asking for FAQ or C-API pages by name.
const OFF_TOPIC_WORDS: &[&str] = &[
    "faq",
    "c-api",
    "c api",
    "capi",
    "cpython",
    "unittest",
    "よくある質問",
    "자주",
];
/// Smallest share of the query's information a page must cover.
const MIN_COVERAGE: f64 = 0.5;
/// Weight of a match in the documented names against one in the title.
const KEYWORD_WEIGHT: f64 = 0.6;

/// Words that ask for documentation in general, not for a particular page.
const GENERIC: &[&str] = &[
    "a",
    "an",
    "and",
    "api",
    "doc",
    "documentation",
    "example",
    "for",
    "guide",
    "how",
    "in",
    "is",
    "manual",
    "of",
    "official",
    "on",
    "or",
    "page",
    "reference",
    "site",
    "the",
    "to",
    "tutorial",
    "use",
    "using",
    "website",
    "what",
    "with",
];
/// ASCII words that ask for a project's documentation (whole tokens only).
const DOCUMENTATION_ASCII: &[&str] = &["doc", "documentation", "manual", "tutorial"];
/// CJK words that ask for a project's documentation (substring match).
const DOCUMENTATION_CJK: &[&str] = &[
    "ドキュメント",
    "リファレンス",
    "マニュアル",
    "入門",
    "日本語",
    "チュートリアル",
    "문서",
];
const GENERIC_CJK: &[&str] = &[
    "公式",
    "ドキュメント",
    "リファレンス",
    "マニュアル",
    "使い方",
    "入門",
    "日本語",
    "とは",
    "サイト",
    "ガイド",
    "方法",
    "一覧",
    "書き方",
    "参照",
    "手順",
    "概要",
    "基本",
    "解説",
    "공식",
    "가이드",
    "입문",
    "레퍼런스",
    "참조",
    "설명",
    "사용법",
    "기본",
    "개요",
    "목록",
    "한국어",
    "방법",
    "문서",
];

// Sorted by source. English aliases use the same singular forms as tokens_into.
const CJK_TERMS: &[(&str, &[&str])] = &[
    ("インストール", &["install"]),
    ("インデックス", &["index", "indexing"]),
    ("エラー", &["error"]),
    ("カーネル", &["kernel"]),
    ("キャッシュ", &["cache", "caching"]),
    ("クエリ", &["query"]),
    ("クラス", &["class"]),
    ("コンパイラ", &["compiler"]),
    ("コンパイル", &["compile", "compiler"]),
    ("ジェネリクス", &["generic"]),
    ("スキーマ", &["schema"]),
    ("スケジューラ", &["scheduler"]),
    ("スレッド", &["thread"]),
    ("チュートリアル", &["tutorial"]),
    ("テスト", &["test", "testing"]),
    ("ディレクティブ", &["directive"]),
    ("デプロイ", &["deploy", "deployment"]),
    ("トレイト", &["trait"]),
    ("ネットワーク", &["network"]),
    ("ハンドブック", &["handbook"]),
    ("パッケージ", &["package"]),
    ("ファイル", &["file"]),
    ("フック", &["hook"]),
    ("マイグレーション", &["migration"]),
    ("マクロ", &["macro"]),
    ("マニフェスト", &["manifest"]),
    ("ミドルウェア", &["middleware"]),
    ("メソッド", &["method"]),
    ("メモリ", &["memory"]),
    ("モジュール", &["module"]),
    ("ライフタイム", &["lifetime"]),
    ("ランタイム", &["runtime"]),
    ("リスト", &["list"]),
    ("ルーティング", &["routing", "route"]),
    ("ログ", &["log", "logging"]),
    ("並列", &["concurrency", "parallel"]),
    ("例外", &["exception"]),
    ("借用", &["borrowing", "borrow"]),
    ("列挙型", &["enum"]),
    ("型", &["type"]),
    ("型ヒント", &["typing", "type"]),
    ("所有権", &["ownership"]),
    ("文字列", &["string"]),
    ("日付", &["date", "datetime"]),
    ("検索", &["search"]),
    ("構造体", &["struct"]),
    ("正規表現", &["regex"]),
    ("索引", &["indexing", "index"]),
    ("設定", &["config", "configuration"]),
    ("認証", &["auth", "authentication"]),
    ("辞書", &["dict", "dictionary"]),
    ("配列", &["array"]),
    ("関数", &["function"]),
    ("非同期", &["async", "asynchronous"]),
    ("非同期処理", &["async", "promise"]),
    ("검색", &["search"]),
    ("구조체", &["struct"]),
    ("날짜", &["date", "datetime"]),
    ("네트워크", &["network"]),
    ("딕셔너리", &["dict", "dictionary"]),
    ("라우팅", &["routing", "route"]),
    ("라이프타임", &["lifetime"]),
    ("러스트", &["rust"]),
    ("런타임", &["runtime"]),
    ("로그", &["log", "logging"]),
    ("리스트", &["list"]),
    ("마이그레이션", &["migration"]),
    ("매니페스트", &["manifest"]),
    ("매크로", &["macro"]),
    ("메모리", &["memory"]),
    ("메서드", &["method"]),
    ("모듈", &["module"]),
    ("문자열", &["string"]),
    ("미들웨어", &["middleware"]),
    ("배열", &["array"]),
    ("배포", &["deploy", "deployment"]),
    ("병렬", &["concurrency", "parallel"]),
    ("비동기", &["async", "asynchronous"]),
    ("비동기처리", &["async", "promise"]),
    ("빌림", &["borrowing", "borrow"]),
    ("설정", &["config", "configuration"]),
    ("설치", &["install"]),
    ("소유권", &["ownership"]),
    ("스레드", &["thread"]),
    ("스케줄러", &["scheduler"]),
    ("스키마", &["schema"]),
    ("열거형", &["enum"]),
    ("예외", &["exception"]),
    ("오류", &["error"]),
    ("인덱스", &["index", "indexing"]),
    ("인덱싱", &["indexing", "index"]),
    ("인증", &["auth", "authentication"]),
    ("정규식", &["regex"]),
    ("제네릭", &["generic"]),
    ("지시어", &["directive"]),
    ("캐시", &["cache", "caching"]),
    ("커널", &["kernel"]),
    ("컴파일", &["compile", "compiler"]),
    ("컴파일러", &["compiler"]),
    ("쿼리", &["query"]),
    ("클래스", &["class"]),
    ("타입", &["type", "typing"]),
    ("타입힌트", &["typing", "type"]),
    ("테스트", &["test", "testing"]),
    ("튜토리얼", &["tutorial"]),
    ("트레이트", &["trait"]),
    ("파일", &["file"]),
    ("패키지", &["package"]),
    ("함수", &["function"]),
    ("핸드북", &["handbook"]),
    ("훅", &["hook"]),
];

const BLOCK_ROWS: usize = 16;
const JAPANESE: u8 = 1 << 7;
const HTML: u8 = 1 << 6;
const TOKEN_MASK: u8 = HTML - 1;

#[derive(Debug, PartialEq)]
struct Row {
    url: String,
    title: String,
}

#[derive(Default)]
struct Project {
    start: u32,
    end: u32,
    prefix: String,
    // Depth, path length and first matching row for each language.
    entries: [Option<(usize, usize, u32)>; 2],
}

#[derive(Default)]
struct Catalog {
    names: HashMap<String, Vec<usize>>,
    projects: Vec<Project>,
    terms: Vec<u8>,
    term_starts: Vec<u32>,
    term_offsets: Vec<u32>,
    // Each sorted posting stores the title bit below the row number.
    postings: Vec<u32>,
    row_flags: Vec<u8>,
    block_row_offsets: Vec<u32>,
    blocks: Vec<Box<[u8]>>,
}

fn path_depth(url: &str) -> usize {
    url.trim_end_matches('/').matches('/').count()
}

/// Score shift for pages the query did not ask for, or asked for by kind.
fn page_kind_bias(url: &str, wants_tutorial: bool, wants_off_topic: bool) -> f64 {
    let path = url.split_once("://").map_or(url, |(_, rest)| rest);
    let has = |dir: &str| path.contains(dir);
    let mut bias = 0.0;
    if !wants_off_topic && (has("/faq/") || has("/c-api/")) {
        bias -= OFF_TOPIC_PENALTY;
    }
    if wants_tutorial && (has("/tutorial/") || has("/guide/")) {
        bias += TUTORIAL_LIFT;
    }
    bias
}

fn is_japanese(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff)
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0xac00..=0xd7ff)
}

fn is_cjk(c: char) -> bool {
    is_japanese(c) || is_hangul(c)
}

/// True for Kana/Kanji queries without Hangul, so Korean never selects `/ja/` pages.
fn is_japanese_script(query: &str) -> bool {
    !query.chars().any(is_hangul) && query.chars().any(is_japanese)
}

fn is_valid_catalog_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty()
        && !url.bytes().any(|b| {
            b.is_ascii_whitespace()
                || b.is_ascii_control()
                || matches!(b, b'<' | b'>' | b'{' | b'}')
        })
}

fn aliases(word: &[u8]) -> Option<&'static [&'static str]> {
    CJK_TERMS
        .binary_search_by_key(&word, |&(source, _)| source.as_bytes())
        .ok()
        .map(|i| CJK_TERMS[i].1)
}

fn split_cjk_word<'a>(word: &'a str, words: &mut Vec<&'a str>) {
    let mut start = 0;
    let mut previous_cjk = false;
    for (i, c) in word.char_indices() {
        if i < start {
            continue;
        }
        let cjk = is_cjk(c);
        let filler = if cjk {
            GENERIC_CJK.iter().find(|&&s| word[i..].starts_with(s))
        } else {
            None
        };
        // Project names can abut a topic or a particle without a space.
        if cjk != previous_cjk || filler.is_some() {
            if start < i {
                words.push(&word[start..i]);
            }
            start = i + filler.map_or(0, |s| s.len());
        }
        previous_cjk = cjk;
    }
    if start < word.len() {
        words.push(&word[start..]);
    }
}

fn query_tokens_into(word: &str, out: &mut Tokens) {
    let mut start = 0;
    for (i, c) in word.char_indices() {
        if i < start || !is_cjk(c) {
            continue;
        }
        let first = &word[i..i + c.len_utf8()];
        let from = CJK_TERMS.partition_point(|&(source, _)| source < first);
        let matched = CJK_TERMS[from..]
            .iter()
            .take_while(|(source, _)| source.starts_with(c))
            .filter(|(source, _)| word[i..].starts_with(source))
            .max_by_key(|(source, _)| source.len());
        if let Some(&(source, _)) = matched {
            tokens_into(&word[start..i], out);
            // Keep the longest concept intact so aliases share one coverage weight.
            let offset = out.bytes.len();
            out.bytes.extend_from_slice(source.as_bytes());
            out.spans.push((offset as u32, out.bytes.len() as u32));
            start = i + source.len();
        }
    }
    tokens_into(&word[start..], out);
}

#[derive(Default)]
struct Tokens {
    bytes: Vec<u8>,
    spans: Vec<(u32, u32)>,
}

impl Tokens {
    fn clear(&mut self) {
        self.bytes.clear();
        self.spans.clear();
    }

    fn iter(&self) -> impl Iterator<Item = (u32, &[u8])> {
        self.spans
            .iter()
            .map(|&(start, end)| (start, &self.bytes[start as usize..end as usize]))
    }
}

fn tokens_into(text: &str, out: &mut Tokens) {
    let mut previous: Option<char> = None;
    let mut start = out.bytes.len();
    let mut buf = [0; 4];
    // Greek final sigma needs context, which char::to_lowercase lacks.
    let lower;
    let text = if text.contains('Σ') {
        lower = text.to_lowercase();
        &lower
    } else {
        text
    };
    for c in text.chars().flat_map(char::to_lowercase).chain([' ']) {
        let cjk = is_cjk(c);
        if !cjk && c.is_alphanumeric() {
            out.bytes
                .extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            previous = None;
            continue;
        }
        if start < out.bytes.len() {
            let word = &out.bytes[start..];
            if word.len() >= 4
                && word.ends_with(b"s")
                && !matches!(word[word.len() - 2], b's' | b'u' | b'i')
            {
                out.bytes.pop();
            }
            out.spans.push((start as u32, out.bytes.len() as u32));
            start = out.bytes.len();
        }
        if cjk {
            if let Some(before) = previous {
                out.bytes
                    .extend_from_slice(before.encode_utf8(&mut buf).as_bytes());
                out.bytes
                    .extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                out.spans.push((start as u32, out.bytes.len() as u32));
                start = out.bytes.len();
            }
            previous = Some(c);
        } else {
            previous = None;
        }
    }
}

fn tokens(text: &str) -> Vec<String> {
    let mut out = Tokens::default();
    tokens_into(text, &mut out);
    out.iter()
        .map(|(_, word)| str::from_utf8(word).unwrap().to_owned())
        .collect()
}

fn catalog() -> Option<&'static Catalog> {
    static LOADED: OnceLock<Option<Catalog>> = OnceLock::new();
    LOADED.get_or_init(|| load(CATALOG)).as_ref()
}

fn load(compressed: &[u8]) -> Option<Catalog> {
    index(|| BufReader::new(flate2::read::GzDecoder::new(compressed)))
        .inspect_err(|error| tracing::warn!(%error, "documentation catalog is unreadable"))
        .ok()
}

#[derive(Clone, Copy, Default)]
struct Term {
    start: u32,
    end: u32,
    count: u32,
}

impl Term {
    fn word(self, bytes: &[u8]) -> &[u8] {
        &bytes[self.start as usize..self.end as usize]
    }
}

// Linear probing keeps all temporary keys in one byte arena.
#[derive(Default)]
struct Counts {
    bytes: Vec<u8>,
    slots: Vec<Term>,
    len: usize,
}

impl Counts {
    fn slot(&self, word: &[u8]) -> usize {
        let mut hasher = DefaultHasher::new();
        hasher.write(word);
        let mask = self.slots.len() - 1;
        let mut i = hasher.finish() as usize & mask;
        while self.slots[i].count != 0 && self.slots[i].word(&self.bytes) != word {
            i = (i + 1) & mask;
        }
        i
    }

    fn add(&mut self, word: &[u8]) {
        if self.len * 2 >= self.slots.len() {
            let size = (self.slots.len() * 2).max(64);
            let old = std::mem::replace(&mut self.slots, vec![Term::default(); size]);
            for term in old.into_iter().filter(|t| t.count != 0) {
                let i = self.slot(term.word(&self.bytes));
                self.slots[i] = term;
            }
        }
        let start = self.bytes.len() as u32;
        let i = self.slot(word);
        let slot = &mut self.slots[i];
        if slot.count == 0 {
            *slot = Term {
                start,
                end: start + word.len() as u32,
                count: 1,
            };
            self.bytes.extend_from_slice(word);
            self.len += 1;
        } else {
            slot.count += 1;
        }
    }

    fn finish(mut self, catalog: &mut Catalog) {
        self.slots.retain(|t| t.count != 0);
        self.slots.sort_unstable_by_key(|t| t.word(&self.bytes));
        catalog.terms = Vec::with_capacity(self.bytes.len());
        catalog.term_starts = Vec::with_capacity(self.len + 1);
        catalog.term_offsets = Vec::with_capacity(self.len + 1);
        let mut offset = 0;
        for term in self.slots {
            catalog.term_starts.push(catalog.terms.len() as u32);
            catalog.terms.extend_from_slice(term.word(&self.bytes));
            catalog.term_offsets.push(offset);
            offset += term.count;
        }
        catalog.term_starts.push(catalog.terms.len() as u32);
        catalog.term_offsets.push(offset);
    }
}

struct Record<'a> {
    names: &'a str,
    japanese: bool,
    url: &'a str,
    title: &'a str,
    title_count: usize,
    title_end: u32,
    tokens: &'a Tokens,
}

fn read_rows(
    mut reader: impl BufRead,
    mut visit: impl FnMut(u32, Record<'_>) -> io::Result<()>,
) -> io::Result<usize> {
    let mut line = String::new();
    let mut tokens = Tokens::default();
    let mut row = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let mut fields = line.trim_end_matches(['\r', '\n']).splitn(5, '\t');
        let (Some(names), Some(language), Some(url), Some(title)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !is_valid_catalog_url(url) {
            continue;
        }
        tokens.clear();
        tokens_into(title, &mut tokens);
        let title_count = tokens.spans.len();
        let title_end = tokens.bytes.len() as u32;
        tokens_into(fields.next().unwrap_or_default(), &mut tokens);
        // Keep the first occurrence so title matches take priority over keywords.
        let word = |&(start, end): &(u32, u32)| &tokens.bytes[start as usize..end as usize];
        tokens
            .spans
            .sort_unstable_by_key(|span| (word(span), span.0));
        tokens.spans.dedup_by_key(|span| word(span));
        visit(
            row,
            Record {
                names,
                japanese: language == "ja",
                url,
                title,
                title_count,
                title_end,
                tokens: &tokens,
            },
        )?;
        row += 1;
    }
    Ok(row as usize)
}

type EntryKey = (u8, u8, usize, usize, u32);

fn entry_key(url: &str, row: u32) -> EntryKey {
    let lower = url.to_ascii_lowercase();
    let without_query = lower.split(['?', '#']).next().unwrap_or(&lower);
    let bad_kind = u8::from(
        without_query.contains("/faq/")
            || without_query.contains("/c-api/")
            || without_query.ends_with(".svg")
            || without_query.ends_with(".png")
            || without_query.ends_with(".jpg")
            || without_query.ends_with(".gif")
            || without_query.ends_with(".pdf"),
    );
    let is_dir_or_index = without_query.ends_with('/')
        || without_query.ends_with("/index.html")
        || without_query.ends_with("/index.htm");
    let non_index = u8::from(!is_dir_or_index);
    let path = url.trim_end_matches("index.html").trim_end_matches('/');
    (
        bad_kind,
        non_index,
        path.matches('/').count(),
        path.len(),
        row,
    )
}

fn index<R: BufRead>(reader: impl Fn() -> R) -> io::Result<Catalog> {
    let mut catalog = Catalog::default();
    let mut counts = Counts::default();
    let mut current = String::new();
    let mut entry_keys: Vec<[Option<EntryKey>; 2]> = Vec::new();
    let rows = read_rows(reader(), |row, record| {
        if row == 0 || current != record.names {
            current.clear();
            current.push_str(record.names);
            let id = catalog.projects.len();
            for name in record.names.split(',') {
                catalog.names.entry(name.to_owned()).or_default().push(id);
            }
            catalog.projects.push(Project {
                start: row,
                prefix: record.url.to_owned(),
                ..Project::default()
            });
            entry_keys.push([None, None]);
        }
        let project = catalog.projects.last_mut().unwrap();
        project.end = row + 1;
        if !record.url.starts_with(&project.prefix) {
            let mut common = project
                .prefix
                .bytes()
                .zip(record.url.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            while !project.prefix.is_char_boundary(common) {
                common -= 1;
            }
            project.prefix.truncate(common);
        }
        let lang = record.japanese as usize;
        let ranked = entry_key(record.url, row);
        let best = &mut entry_keys.last_mut().unwrap()[lang];
        if best.is_none_or(|prev| ranked < prev) {
            *best = Some(ranked);
            project.entries[lang] = Some((ranked.2, ranked.3, row));
        }
        for (_, word) in record.tokens.iter() {
            counts.add(word);
        }
        Ok(())
    })?;
    counts.finish(&mut catalog);
    catalog.postings = vec![0; *catalog.term_offsets.last().unwrap() as usize];
    catalog.row_flags = Vec::with_capacity(rows);
    catalog.block_row_offsets = Vec::with_capacity(rows);
    catalog.blocks = Vec::with_capacity(rows.div_ceil(BLOCK_ROWS));
    let mut cursors = catalog.term_offsets.clone();
    let mut block = Vec::new();
    let mut project = 0;
    read_rows(reader(), |row, record| {
        if row == catalog.projects[project].end {
            project += 1;
        }
        for (start, word) in record.tokens.iter() {
            let cursor = &mut cursors[catalog.term_id(word).unwrap()];
            catalog.postings[*cursor as usize] = (row << 1) | u32::from(start < record.title_end);
            *cursor += 1;
        }
        let mut flags = record.title_count.min(TOKEN_MASK as usize) as u8;
        if record.japanese {
            flags |= JAPANESE;
        }
        let mut suffix = &record.url[catalog.projects[project].prefix.len()..];
        if let Some(short) = suffix.strip_suffix(".html") {
            flags |= HTML;
            suffix = short;
        }
        catalog.row_flags.push(flags);
        catalog.block_row_offsets.push(block.len() as u32);
        block.extend_from_slice(suffix.as_bytes());
        block.push(b'\t');
        block.extend_from_slice(record.title.as_bytes());
        if catalog.row_flags.len() % BLOCK_ROWS == 0 || catalog.row_flags.len() == rows {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(&block)?;
            catalog.blocks.push(encoder.finish()?.into_boxed_slice());
            block.clear();
        }
        Ok(())
    })?;
    Ok(catalog)
}

/// Merge sorted `base` and `over` by row; `over` wins on the same row.
fn override_merge(base: &[(u32, bool)], over: &[(u32, bool)], out: &mut Vec<(u32, bool)>) {
    out.clear();
    out.reserve(base.len() + over.len());
    let (mut a, mut b) = (0, 0);
    while a < base.len() && b < over.len() {
        match base[a].0.cmp(&over[b].0) {
            std::cmp::Ordering::Less => {
                out.push(base[a]);
                a += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(over[b]);
                b += 1;
            }
            std::cmp::Ordering::Equal => {
                // A joined keyword hit must not downgrade a title match.
                out.push((over[b].0, over[b].1 | base[a].1));
                a += 1;
                b += 1;
            }
        }
    }
    out.extend_from_slice(&base[a..]);
    out.extend_from_slice(&over[b..]);
}

impl Catalog {
    fn term_id(&self, word: &[u8]) -> Option<usize> {
        let mut low = 0;
        let mut high = self.term_starts.len() - 1;
        while low < high {
            let mid = (low + high) / 2;
            let range = self.term_starts[mid] as usize..self.term_starts[mid + 1] as usize;
            match self.terms[range].cmp(word) {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    fn postings(&self, term: &[u8]) -> &[u32] {
        let Some(id) = self.term_id(term) else {
            return &[];
        };
        &self.postings[self.term_offsets[id] as usize..self.term_offsets[id + 1] as usize]
    }

    fn decode_block(
        &self,
        id: usize,
        until: usize,
        buf: &mut Vec<u8>,
        inflate: &mut flate2::Decompress,
    ) {
        inflate.reset(true);
        buf.clear();
        let data = &self.blocks[id];
        // Stop as soon as the furthest needed row end is available.
        loop {
            buf.reserve(4096);
            let consumed = inflate.total_in() as usize;
            let before = buf.len();
            let status = inflate
                .decompress_vec(&data[consumed..], buf, flate2::FlushDecompress::None)
                .expect("internally compressed block");
            if buf.len() >= until
                || status == flate2::Status::StreamEnd
                || (buf.len() == before && inflate.total_in() as usize == consumed)
            {
                break;
            }
        }
    }

    /// End offset of `row` within its block; `usize::MAX` marks the block end.
    fn row_end(&self, row: usize) -> usize {
        if (row + 1) % BLOCK_ROWS == 0 || row + 1 == self.row_flags.len() {
            usize::MAX
        } else {
            self.block_row_offsets[row + 1] as usize
        }
    }

    fn row(&self, row: usize, block: &[u8]) -> Row {
        let start = self.block_row_offsets[row] as usize;
        let end = self.row_end(row).min(block.len());
        // Decode only this row slice so partial inflate never splits a later row's UTF-8.
        let text = std::str::from_utf8(&block[start..end]).expect("internally compressed block");
        let (suffix, title) = text.split_once('\t').unwrap();
        let project = self.projects.partition_point(|p| p.end <= row as u32);
        let mut url = self.projects[project].prefix.clone();
        url.push_str(suffix);
        if self.row_flags[row] & HTML != 0 {
            url.push_str(".html");
        }
        Row {
            url,
            title: title.to_owned(),
        }
    }

    fn project_name(&self, word: &str) -> Option<&Vec<usize>> {
        self.names.get(word).or_else(|| {
            let (stem, extension) = word.rsplit_once('.')?;
            match extension {
                "toml" | "json" | "yaml" | "yml" | "cfg" | "ini" | "conf" => self.names.get(stem),
                _ => None,
            }
        })
    }

    fn projects(&self, query: &str, cjk: bool, mut topic: impl FnMut(&str)) -> HashSet<usize> {
        let rest = query.to_lowercase();
        let mut words = Vec::new();
        for word in rest
            .split(|c: char| c.is_whitespace() || ",?!()\"'、。？".contains(c))
            .filter(|word| !word.is_empty())
        {
            if cjk {
                split_cjk_word(word, &mut words);
            } else {
                words.push(word);
            }
        }
        let mut projects = HashSet::new();
        let mut used = vec![false; words.len()];
        // Longer names first: "react native" is not "react".
        for size in (1..=3).rev() {
            for start in 0..(words.len() + 1).saturating_sub(size) {
                let span = start..start + size;
                if used[span.clone()].contains(&true) {
                    continue;
                }
                let found = if size == 1 {
                    self.project_name(words[start])
                } else {
                    self.names.get(words[span.clone()].join(" ").as_str())
                };
                if let Some(found) = found {
                    projects.extend(found);
                    used[span].fill(true);
                }
            }
        }
        if cjk && projects.is_empty() {
            for (i, word) in words.iter().enumerate() {
                if let Some(names) = aliases(word.as_bytes())
                    && let Some(found) = names.iter().find_map(|&name| self.names.get(name))
                {
                    projects.extend(found);
                    used[i] = true;
                    break;
                }
            }
        }
        for (word, taken) in words.into_iter().zip(used) {
            if !taken {
                topic(word);
            }
        }
        projects
    }

    /// Rows holding `term` inside the ranges, and whether the title holds it.
    fn hits(&self, term: &[u8], ranges: &[(u32, u32)]) -> impl Iterator<Item = (u32, bool)> {
        let rows = self.postings(term);
        ranges.iter().flat_map(move |(start, end)| {
            let from = rows.partition_point(|&value| value >> 1 < *start);
            let to = rows.partition_point(|&value| value >> 1 < *end);
            rows[from..to]
                .iter()
                .map(|&value| (value >> 1, value & 1 != 0))
        })
    }

    fn abbreviated_titles(&self, term: &[u8], ranges: &[(u32, u32)]) -> Vec<u32> {
        for len in (3..term.len()).rev() {
            let rows: Vec<_> = self
                .hits(&term[..len], ranges)
                .filter(|&(row, title)| {
                    title && self.row_flags[row as usize] & (TOKEN_MASK | JAPANESE) == 1
                })
                .map(|(row, _)| row)
                .take(MAX_RESULTS)
                .collect();
            if !rows.is_empty() {
                return rows;
            }
        }
        Vec::new()
    }

    fn concept_hits(
        &self,
        term: &[u8],
        aliases: &[&str],
        ranges: &[(u32, u32)],
        prefer_local: bool,
    ) -> Vec<(u32, bool)> {
        // Each mapped character occupies three bytes. Native titles use overlapping bigrams.
        let mut bigrams = term.windows(6).step_by(3);
        let mut hits = Vec::new();
        if let Some(first) = bigrams.next() {
            hits.extend(self.hits(first, ranges));
            for bigram in bigrams {
                if hits.is_empty() {
                    break;
                }
                let rows = self.postings(bigram);
                hits.retain_mut(|(row, title)| {
                    let Ok(i) = rows.binary_search_by_key(row, |&value| value >> 1) else {
                        return false;
                    };
                    *title &= rows[i] & 1 != 0;
                    true
                });
            }
        }
        // A localized page can fully answer a single-concept Japanese query.
        if prefer_local
            && hits
                .iter()
                .any(|&(row, _)| self.row_flags[row as usize] & JAPANESE != 0)
        {
            return hits;
        }
        for alias in aliases {
            hits.extend(self.hits(alias.as_bytes(), ranges));
        }
        hits.sort_unstable_by_key(|&(row, title)| (row, !title));
        hits.dedup_by_key(|(row, _)| *row);
        hits
    }

    fn entry_point(&self, projects: &HashSet<usize>, japanese: bool) -> Option<Row> {
        let (_, _, _, row) = projects
            .iter()
            .filter_map(|&id| {
                let [other, ja] = self.projects[id].entries;
                if japanese {
                    if let Some((depth, len, row)) = ja {
                        return Some((false, depth, len, row));
                    }
                }
                other.map(|(depth, len, row)| (japanese, depth, len, row))
            })
            .min_by_key(|&(fallback, depth, len, _)| (fallback, depth, len))?;
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        self.decode_block(
            row as usize / BLOCK_ROWS,
            self.row_end(row as usize),
            &mut block,
            &mut inflate,
        );
        Some(self.row(row as usize, &block))
    }

    /// Shallowest tutorial or guide page whose title names a tutorial.
    fn tutorial_entry(
        &self,
        projects: &HashSet<usize>,
        japanese: bool,
        reach: usize,
    ) -> Option<Row> {
        let mut ranges: Vec<_> = projects
            .iter()
            .map(|&id| (self.projects[id].start, self.projects[id].end))
            .collect();
        ranges.sort_unstable();
        let hits = if japanese {
            let term = "チュートリアル";
            self.concept_hits(term.as_bytes(), &["tutorial"], &ranges, true)
        } else {
            self.hits(b"tutorial", &ranges).collect()
        };
        let mut rows: Vec<u32> = hits
            .into_iter()
            .filter(|&(row, title)| {
                title && (japanese || self.row_flags[row as usize] & JAPANESE == 0)
            })
            .map(|(row, _)| row)
            .take(POOL)
            .collect();
        rows.sort_unstable();
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let mut best: Option<(bool, usize, usize, Row)> = None;
        for row in rows {
            let id = row as usize / BLOCK_ROWS;
            self.decode_block(id, self.row_end(row as usize), &mut block, &mut inflate);
            let found = self.row(row as usize, &block);
            if page_kind_bias(&found.url, true, false) <= 0.0 || path_depth(&found.url) > reach {
                continue;
            }
            let local = self.row_flags[row as usize] & JAPANESE != 0;
            let key = (!local, path_depth(&found.url), found.url.len());
            if best.as_ref().is_none_or(|b| key < (b.0, b.1, b.2)) {
                best = Some((key.0, key.1, key.2, found));
            }
        }
        best.map(|b| b.3)
    }

    /// In a multi-product catalog group (e.g. HashiCorp), prefer the landing
    /// page whose last path segment matches the project named in the query.
    fn named_entry(&self, projects: &HashSet<usize>, lower: &str, japanese: bool) -> Option<Row> {
        let mut ranges: Vec<_> = projects
            .iter()
            .map(|&id| (self.projects[id].start, self.projects[id].end))
            .collect();
        ranges.sort_unstable();
        let query_words: Vec<String> = tokens(lower)
            .into_iter()
            .filter(|w| w.len() >= 3 && !GENERIC.contains(&w.as_str()))
            .collect();
        if query_words.is_empty() {
            return None;
        }
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let mut best: Option<(bool, usize, usize, Row)> = None;
        for word in &query_words {
            let suffix = format!("/{word}");
            let rows: Vec<u32> = self
                .hits(word.as_bytes(), &ranges)
                .filter(|&(row, title)| {
                    title && (japanese || self.row_flags[row as usize] & JAPANESE == 0)
                })
                .map(|(row, _)| row)
                .take(POOL)
                .collect();
            for row in rows {
                let id = row as usize / BLOCK_ROWS;
                self.decode_block(id, self.row_end(row as usize), &mut block, &mut inflate);
                let found = self.row(row as usize, &block);
                let trimmed = found
                    .url
                    .trim_end_matches("index.html")
                    .trim_end_matches("index.htm")
                    .trim_end_matches('/');
                if !trimmed.to_ascii_lowercase().ends_with(&suffix) {
                    continue;
                }
                let local = self.row_flags[row as usize] & JAPANESE != 0;
                let key = (!local, path_depth(&found.url), found.url.len());
                if best.as_ref().is_none_or(|b| key < (b.0, b.1, b.2)) {
                    best = Some((key.0, key.1, key.2, found));
                }
            }
        }
        best.map(|b| b.3)
    }

    fn search(&self, query: &str) -> Vec<Row> {
        let cjk = query.chars().any(is_cjk);
        let japanese = is_japanese_script(query);
        let mut scratch = Tokens::default();
        let projects = self.projects(query, cjk, |word| {
            if cjk {
                query_tokens_into(word, &mut scratch);
            } else {
                tokens_into(word, &mut scratch);
            }
        });
        if projects.is_empty() {
            return Vec::new();
        }
        let lower = query.to_lowercase();
        let wants_tutorial = TUTORIAL_WORDS.iter().any(|word| lower.contains(word));
        let wants_off_topic = OFF_TOPIC_WORDS.iter().any(|word| lower.contains(word));
        let mut seen = HashSet::new();
        let terms: Vec<_> = scratch
            .iter()
            .map(|(_, word)| word)
            .filter(|word| !GENERIC.iter().any(|g| g.as_bytes() == *word) && seen.insert(*word))
            .collect();
        if terms.is_empty() {
            // Only "<project> documentation" asks for the entry point.
            let wanted = tokens(&lower)
                .iter()
                .any(|word| DOCUMENTATION_ASCII.contains(&word.as_str()))
                || DOCUMENTATION_CJK.iter().any(|word| lower.contains(word));
            return if wanted {
                let entry = self.entry_point(&projects, japanese);
                // A tutorial counts as an entry point only near the project's own.
                let reach = entry
                    .as_ref()
                    .map_or(usize::MAX, |e| path_depth(&e.url) + 1);
                let tutorial = if wants_tutorial {
                    self.tutorial_entry(&projects, japanese, reach)
                } else {
                    None
                };
                let named = if wants_tutorial {
                    None
                } else {
                    self.named_entry(&projects, &lower, japanese)
                };
                tutorial.or(named).or(entry).into_iter().collect()
            } else {
                Vec::new()
            };
        }
        let mut ranges: Vec<_> = projects
            .iter()
            .map(|&id| {
                let p = &self.projects[id];
                (p.start, p.end)
            })
            .collect();
        // Sorted ranges keep hit lists row-ordered for the merges below.
        ranges.sort_unstable();
        let size: u32 = ranges.iter().map(|(start, end)| end - start).sum();
        // (row, share * weight) pairs in term order; one sorted pass per term
        // replaces the per-row HashMap, keeping the same addition order.
        let mut contributions: Vec<(u32, f64)> = Vec::new();
        let mut total = 0.0;
        // Page names often join words: "create index" is sql-createindex.
        let joined: Vec<Vec<(u32, bool)>> = terms
            .windows(2)
            .map(|pair| self.hits(&pair.concat(), &ranges).collect())
            .collect();
        let mut merged: Vec<(u32, bool)> = Vec::new();
        for (position, term) in terms.iter().enumerate() {
            let first = position.saturating_sub(1);
            let pairs = &joined[first..(position + 1).min(joined.len())];
            let mut hits = if cjk
                && !term.is_ascii()
                && let Some(equivalents) = aliases(term)
            {
                self.concept_hits(term, equivalents, &ranges, japanese && terms.len() == 1)
            } else {
                self.hits(term, &ranges).collect()
            };
            // Later pairs override earlier ones, which override the term hits.
            for pair in pairs.iter().filter(|pair| !pair.is_empty()) {
                override_merge(&hits, pair, &mut merged);
                std::mem::swap(&mut hits, &mut merged);
            }
            // A word the project never uses says little about which page is meant.
            let weight = if hits.is_empty() {
                1.0
            } else {
                (1.0 + f64::from(size) / hits.len() as f64).ln()
            };
            // "list methods" is about lists: the soft word only adds to pages that have it.
            let soft = terms.len() > 1 && SOFT_TERMS.contains(term);
            let weight = if soft { weight * 0.15 } else { weight };
            if !soft {
                total += weight;
            }
            contributions.reserve(hits.len());
            for &(row, in_title) in &hits {
                let share = if in_title { 1.0 } else { KEYWORD_WEIGHT };
                contributions.push((row, share * weight));
            }
        }
        let mut heading = Tokens::default();
        tokens_into(query, &mut heading);
        let heading_terms: Vec<&[u32]> = heading
            .iter()
            .filter(|(_, word)| {
                let word = std::str::from_utf8(word).expect("tokenized text");
                !GENERIC.contains(&word)
            })
            .map(|(_, word)| self.postings(word))
            .collect();
        // Stable sort keeps each row's contributions in term order, so the
        // running sum matches the previous per-row accumulation exactly.
        contributions.sort_by_key(|&(row, _)| row);
        let mut candidates: Vec<(f64, u32)> = Vec::new();
        let mut i = 0;
        while i < contributions.len() {
            let row = contributions[i].0;
            let mut score = contributions[i].1;
            i += 1;
            while i < contributions.len() && contributions[i].0 == row {
                score += contributions[i].1;
                i += 1;
            }
            let coverage = score / total;
            let flags = self.row_flags[row as usize];
            if coverage < MIN_COVERAGE || (!japanese && flags & JAPANESE != 0) {
                continue;
            }
            let precision = terms.len() as f64 / (flags & TOKEN_MASK).max(1) as f64;
            let local = if flags & JAPANESE != 0 { 0.15 } else { 0.0 };
            let named = heading_terms
                .iter()
                .all(|rows| rows.binary_search(&((row << 1) | 1)).is_ok());
            let exact = if named { 0.1 } else { 0.0 };
            candidates.push((coverage + 0.3 * precision.min(1.0) + local + exact, row));
        }
        // Only ties at the cutoff need URLs to decide which rows survive.
        if candidates.len() > POOL {
            let cutoff = candidates
                .select_nth_unstable_by(POOL - 1, |a, b| b.0.total_cmp(&a.0))
                .1
                .0;
            candidates.retain(|&(score, _)| score >= cutoff);
        }
        candidates.sort_unstable_by_key(|&(_, row)| row);
        // Inflate each touched block once, and only up to its furthest needed row.
        let mut groups: Vec<(usize, usize)> = Vec::new();
        for &(_, row) in &candidates {
            let id = row as usize / BLOCK_ROWS;
            let end = self.row_end(row as usize);
            match groups.last_mut() {
                Some((block, until)) if *block == id => *until = (*until).max(end),
                _ => groups.push((id, end)),
            }
        }
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let mut current = usize::MAX;
        let mut group = 0;
        let mut ranked = Vec::with_capacity(candidates.len());
        for (score, row) in candidates {
            let id = row as usize / BLOCK_ROWS;
            if groups[group].0 != id {
                group += 1;
            }
            if current != group {
                self.decode_block(id, groups[group].1, &mut block, &mut inflate);
                current = group;
            }
            let row = self.row(row as usize, &block);
            ranked.push((
                score + page_kind_bias(&row.url, wants_tutorial, wants_off_topic),
                row,
            ));
        }
        // Stemming indexes "Vectors" as "vector". Check literal titles only when
        // every hit was decoded and the single topic leaves room for API names.
        if let [term] = terms.as_slice()
            && !cjk
            && (5..=32).contains(&term.len())
            && term.is_ascii()
            && ranked.len() < MAX_RESULTS
            && ranked.len() == contributions.len()
            && !ranked.iter().any(|(_, row)| {
                row.title
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word.as_bytes().eq_ignore_ascii_case(term))
            })
        {
            for row in self.abbreviated_titles(term, &ranges) {
                if contributions.iter().any(|&(id, _)| id == row) {
                    continue;
                }
                let row = row as usize;
                self.decode_block(
                    row / BLOCK_ROWS,
                    self.row_end(row),
                    &mut block,
                    &mut inflate,
                );
                let found = self.row(row, &block);
                let score = 0.85 + page_kind_bias(&found.url, wants_tutorial, wants_off_topic);
                ranked.push((score, found));
            }
        }
        ranked.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then(a.1.url.len().cmp(&b.1.url.len()))
                .then(a.1.url.cmp(&b.1.url))
        });
        ranked.truncate(MAX_RESULTS);
        ranked.into_iter().map(|(_, row)| row).collect()
    }
}

/// The built-in documentation catalog.
pub struct DocCatalog {
    meta: EngineMeta,
}

impl DocCatalog {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

impl Engine for DocCatalog {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, _query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Err(EngineError::Message(
            "doc_catalog is an offline engine".into(),
        ))
    }

    fn parse(
        &self,
        _response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        Ok(Vec::new())
    }

    fn is_applicable(&self, query: &Query) -> bool {
        catalog().is_some_and(|catalog| {
            let text = query.query_text();
            !catalog
                .projects(&text, text.chars().any(is_cjk), |_| {})
                .is_empty()
        })
    }

    fn is_offline(&self) -> bool {
        true
    }

    fn search_offline(&self, query: &Query, _pageno: u32) -> Result<Vec<EngineItem>, EngineError> {
        let catalog = catalog()
            .ok_or_else(|| EngineError::Message("documentation catalog is unreadable".into()))?;
        Ok(catalog
            .search(&query.query_text())
            .into_iter()
            .map(|row| ResultBuilder::new(row.url, row.title).build())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
acme,acme db\ten\thttps://docs.acme.test/window-functions.html\tWindow Functions
acme,acme db\ten\thttps://docs.acme.test/json.html\tJSON Functions and Operators
acme,acme db\tja\thttps://docs.acme.test/ja/window.html\tウィンドウ関数
acme,acme db\ten\thttps://docs.acme.test/sql-createindex.html\tsql createindex
other\ten\thttps://other.test/docs/json\tjson
";

    fn urls(query: &str) -> Vec<String> {
        index(|| SAMPLE.as_bytes())
            .unwrap()
            .search(query)
            .into_iter()
            .map(|row| row.url)
            .collect()
    }

    #[test]
    fn finds_the_page_inside_the_named_project() {
        assert_eq!(
            urls("acme db json function documentation"),
            ["https://docs.acme.test/json.html"]
        );
        assert_eq!(
            urls("acme window functions")[0],
            "https://docs.acme.test/window-functions.html"
        );
    }

    #[test]
    fn stays_silent_without_a_project_or_a_topic() {
        assert!(urls("json functions").is_empty());
        assert!(urls("acme").is_empty());
        assert!(urls("acme quarterly revenue").is_empty());
    }

    #[test]
    fn joined_words_and_entry_points_are_found() {
        assert_eq!(
            urls("acme create index")[0],
            "https://docs.acme.test/sql-createindex.html"
        );
        assert_eq!(
            urls("acme documentation"),
            ["https://docs.acme.test/json.html"]
        );
    }

    #[test]
    fn japanese_pages_answer_japanese_queries_only() {
        assert_eq!(
            urls("acme ウィンドウ関数 使い方"),
            ["https://docs.acme.test/ja/window.html"]
        );
        assert!(
            !urls("acme window functions")
                .iter()
                .any(|url| url.contains("/ja/"))
        );
    }

    const ENGLISH: &str = "\
acme\ten\thttps://acme.test/\tHome
acme\ten\thttps://acme.test/ownership\tOwnership and Borrowing
acme\ten\thttps://acme.test/async\tAsynchronous Runtime
acme\ten\thttps://acme.test/config\tConfiguration
acme\ten\thttps://acme.test/tutorial\tTutorial
acme\ten\thttps://acme.test/arrays\tArray Indexing
acme\ten\thttps://acme.test/promises\tPromises
acme\ten\thttps://acme.test/types\tTypes
acme\ten\thttps://acme.test/enum\tEnums
acme\ten\thttps://acme.test/borrow\tBorrow
acme\ten\thttps://acme.test/hooks\tHooks
";

    #[test]
    fn bridges_japanese_and_korean_topics_to_english() {
        let catalog = index(|| ENGLISH.as_bytes()).unwrap();
        for (query, title) in [
            ("acme 所有権 借用", "Ownership and Borrowing"),
            ("acme 非同期 ランタイム", "Asynchronous Runtime"),
            ("acme.toml 設定", "Configuration"),
            ("acme 소유권 빌림", "Ownership and Borrowing"),
            ("acme 튜토리얼 문서", "Tutorial"),
            ("acme 배열 인덱싱", "Array Indexing"),
            ("acme 所有権と借用の概要", "Ownership and Borrowing"),
            ("acmeの所有権と借用", "Ownership and Borrowing"),
            ("acme 비동기런타임 사용법", "Asynchronous Runtime"),
            ("acme チュートリアル 一覧", "Tutorial"),
            ("acme 型", "Types"),
            ("acme 훅", "Hooks"),
        ] {
            let rows = catalog.search(query);
            assert_eq!(
                rows.first().map(|r| r.title.as_str()),
                Some(title),
                "{query}"
            );
        }
        assert_eq!(
            catalog.search("acme 非同期処理"),
            catalog.search("acme promise")
        );
        assert_eq!(catalog.search("acme 列挙型"), catalog.search("acme enum"));
    }

    #[test]
    fn localized_queries_keep_native_matches_and_korean_prefers_english() {
        let sample = "\
rust\ten\thttps://docs.test/en\tOwnership
rust\tja\thttps://docs.test/ja\t所有権 Ownership
rust\tja\thttps://docs.test/other\t所有物
";
        let catalog = index(|| sample.as_bytes()).unwrap();
        assert_eq!(
            catalog.search("러스트 소유권"),
            catalog.search("rust ownership")
        );
        let rows = catalog.search("rust 所有権");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "所有権 Ownership");
    }

    #[test]
    fn concepts_are_sorted_and_aliases_match_index_tokens() {
        assert!(CJK_TERMS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for &(source, equivalents) in CJK_TERMS {
            let mut tokens = Tokens::default();
            query_tokens_into(source, &mut tokens);
            assert!(tokens.iter().map(|(_, t)| t).eq([source.as_bytes()]));
            for alias in equivalents {
                assert_eq!(super::tokens(alias), [*alias]);
            }
        }
    }

    #[test]
    fn alias_hits_count_once_and_prefer_titles() {
        let sample = "\
acme\ten\thttps://acme.test/a\tConfiguration\tconfig
acme\ten\thttps://acme.test/b\tConfig\tconfiguration
acme\ten\thttps://acme.test/c\tOptions\tconfig configuration
acme\ten\thttps://acme.test/d\tConfig Configuration
acme\ten\thttps://acme.test/e\tSettings\t設定
";
        let catalog = index(|| sample.as_bytes()).unwrap();
        let rows = catalog.search("acme 設定");
        let titles: Vec<_> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Configuration",
                "Config",
                "Config Configuration",
                "Options",
                "Settings"
            ]
        );
    }

    #[test]
    fn filenames_fall_back_only_for_known_extensions_and_missing_names() {
        let sample = format!("{ENGLISH}acme.ini\ten\thttps://ini.test/\tConfig\n");
        let catalog = index(|| sample.as_bytes()).unwrap();
        for extension in ["toml", "json", "yaml", "yml", "cfg", "conf"] {
            assert_eq!(
                catalog.search(&format!("ACME.{extension} 설정")),
                catalog.search("acme configuration")
            );
        }
        assert_eq!(catalog.search("acme.ini 設定")[0].url, "https://ini.test/");
        assert!(catalog.search("acme.xml 設定").is_empty());
        assert!(catalog.search("acme.toml").is_empty());
    }

    #[test]
    fn english_queries_keep_literal_tokens_and_order() {
        let catalog = index(|| ENGLISH.as_bytes()).unwrap();
        for (query, expected) in [
            ("acme borrow", "Borrow"),
            ("acme borrowing", "Ownership and Borrowing"),
            ("acme hooks hook", "Hooks"),
            ("acme tutorial", "Home"),
        ] {
            let rows = catalog.search(query);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].title, expected, "{query}");
        }
        assert!(catalog.search("acme config").is_empty());
        assert!(catalog.search("acme async").is_empty());
    }

    #[test]
    fn matches_uncompressed_search_results() {
        let extra = "\
acme,acme db\ten\thttps://docs.acme.test/z.html\tHooks\thooks hooks
acme,acme db\ten\thttps://docs.acme.test/a.html\tHooks
acme,acme db\ten\thttps://docs.acme.test/long.html\tHooks
acme,acme db\ten\thttps://docs.acme.test/b.html\tEvent handlers\thook hook
acme,acme db\ten\thttps://docs.acme.test/c.html\tHooks hooks
acme,acme db\ten\thttps://docs.acme.test/d.html\tHook options
acme,acme db\ten\thttps://docs.acme.test/e.html\tAcme hooks
acme,acme db\tja\thttps://docs.acme.test/ja/index.html\t入門\t関数
";
        let text = SAMPLE.replace("other\t", &format!("{extra}other\t"));
        let catalog = index(|| text.as_bytes()).unwrap();
        let rows: Vec<_> = text
            .lines()
            .map(|line| {
                let mut fields = line.split('\t').skip(2);
                (fields.next().unwrap(), fields.next().unwrap())
            })
            .collect();
        // Ordered row numbers captured from the uncompressed index.
        let cases: &[(&str, &[usize])] = &[
            ("acme hooks", &[5, 4, 6, 10, 8]),
            ("acme db json functions", &[1]),
            ("acme create index", &[3]),
            ("acme ウィンドウ関数 使い方", &[2]),
            ("acme 関数", &[2, 11]),
            ("acme documentation", &[4]),
            ("acme 日本語", &[11]),
            ("other 日本語", &[12]),
            ("acme hook options", &[9]),
            ("acme event", &[7]),
            ("acme window functions", &[0]),
        ];
        for &(query, expected) in cases {
            let result = catalog.search(query);
            let actual: Vec<_> = result
                .iter()
                .map(|r| (r.url.as_str(), r.title.as_str()))
                .collect();
            assert_eq!(
                actual,
                expected.iter().map(|&i| rows[i]).collect::<Vec<_>>(),
                "{query}"
            );
        }
    }

    #[test]
    fn token_boundaries_and_inflections_are_preserved() {
        assert_eq!(
            tokens("HOOKS CSS status basis class 日ABC日本語한글 ΟΣ"),
            [
                "hook", "css", "status", "basis", "class", "abc", "日本", "本語", "語한", "한글",
                "ος"
            ]
        );
    }

    fn catalog_urls(query: &str) -> Vec<String> {
        let catalog = catalog().expect("catalog");
        catalog.search(query).into_iter().map(|r| r.url).collect()
    }

    #[test]
    fn vector_finds_the_standard_module_after_the_book_chapter() {
        let urls = catalog_urls("rust vector documentation");
        assert!(urls[0].ends_with("/book/ch08-01-vectors.html"));
        assert!(
            urls.iter()
                .take(3)
                .any(|url| url == "https://doc.rust-lang.org/std/vec/index.html")
        );
    }

    #[test]
    fn abbreviations_require_project_titles_and_yield_to_literal_hits() {
        let sample = "\
acme	en	https://acme.test/vec	Vec
acme	en	https://acme.test/keyword	Other	vec
acme	en	https://acme.test/short	Fo
other	en	https://other.test/vector	Vector operations
other	en	https://other.test/vec	Vec
";
        let catalog = index(|| sample.as_bytes()).unwrap();
        let rows = catalog.search("acme vector");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].url, "https://acme.test/vec");
        assert!(catalog.search("acme vect").is_empty());
        assert!(catalog.search("acme foobar").is_empty());
        let rows = catalog.search("other vector");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Vector operations");
    }

    #[test]
    fn list_methods_prefer_tutorial_pages_over_faq_and_c_api() {
        let urls = catalog_urls("python list methods documentation");
        let position = |url: &str| urls.iter().position(|u| u == url);
        assert_eq!(
            urls[0],
            "https://docs.python.org/3/tutorial/datastructures.html"
        );
        for (i, url) in urls.iter().enumerate() {
            if url.contains("/faq/") || url.contains("/c-api/") {
                assert!(
                    i > position("https://docs.python.org/3/tutorial/datastructures.html").unwrap()
                );
            }
        }
    }

    #[test]
    fn beginner_queries_lift_the_tutorial_over_faq_index() {
        for query in ["python 入門 公式", "python チュートリアル"] {
            assert_eq!(
                catalog_urls(query)[0],
                "https://docs.python.org/ja/3/tutorial/index.html",
                "{query}"
            );
        }
        assert_eq!(
            catalog_urls("python tutorial")[0],
            "https://docs.python.org/3/tutorial/index.html"
        );
    }

    #[test]
    fn explicit_faq_queries_still_rank_faq_pages() {
        let urls = catalog_urls("python faq");
        assert!(urls.iter().filter(|u| u.contains("/faq/")).count() >= 4);
        assert!(
            catalog_urls("python unittest mock")
                .iter()
                .all(|u| u.contains("unittest.mock"))
        );
    }

    #[test]
    fn other_projects_keep_their_documented_pages() {
        assert!(
            catalog_urls("rust vec methods")[0].starts_with("https://doc.rust-lang.org/std/vec/")
        );
        assert_eq!(
            catalog_urls("django queries")[0],
            "https://docs.djangoproject.com/en/6.1/topics/db/queries/"
        );
        assert!(catalog_urls("kubernetes pods")[0].contains("/pod-v1/"));
        assert_eq!(
            catalog_urls("django tutorial"),
            ["https://www.djangoproject.com/start/"]
        );
    }

    #[test]
    fn page_kind_bias_is_neutral_without_a_matching_directory() {
        assert_eq!(
            page_kind_bias("https://a.test/docs/x.html", true, false),
            0.0
        );
        assert!(page_kind_bias("https://a.test/faq/x.html", false, false) < 0.0);
        assert_eq!(
            page_kind_bias("https://a.test/faq/x.html", false, true),
            0.0
        );
        assert!(page_kind_bias("https://a.test/guide/x.html", true, false) > 0.0);
    }

    #[test]
    fn built_in_catalog_loads() {
        let catalog = catalog().expect("catalog");
        assert!(catalog.row_flags.len() > 100_000);
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let reader = BufReader::new(flate2::read::GzDecoder::new(CATALOG));
        let count = read_rows(reader, |id, original| {
            let i = id as usize;
            if i % BLOCK_ROWS == 0 {
                catalog.decode_block(i / BLOCK_ROWS, usize::MAX, &mut block, &mut inflate);
            }
            let row = catalog.row(i, &block);
            assert_eq!(row.url, original.url);
            assert_eq!(row.title, original.title);
            assert_eq!(
                (catalog.row_flags[i] & TOKEN_MASK) as usize,
                original.title_count
            );
            assert!(is_valid_catalog_url(&row.url) && url::Url::parse(&row.url).is_ok());
            assert!(!row.title.is_empty());
            // Partial inflation up to a row end must yield the same row.
            if i % 997 == 0 {
                let mut partial = Vec::new();
                let mut inflate = flate2::Decompress::new(true);
                catalog.decode_block(
                    i / BLOCK_ROWS,
                    catalog.row_end(i),
                    &mut partial,
                    &mut inflate,
                );
                let pr = catalog.row(i, &partial);
                assert_eq!(pr.url, row.url);
                assert_eq!(pr.title, row.title);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(count, catalog.row_flags.len());
    }

    #[test]
    fn joined_keyword_hits_do_not_downgrade_title_matches() {
        const DATA: &str = "\
acme\ten\thttps://docs.acme.test/ref/forms/models/\tModel forms\tmodelform
acme\ten\thttps://docs.acme.test/ref/other/\tOther page\tother
";
        let found: Vec<String> = index(|| DATA.as_bytes())
            .unwrap()
            .search("acme model forms validation")
            .into_iter()
            .map(|row| row.url)
            .collect();
        assert_eq!(found, ["https://docs.acme.test/ref/forms/models/"]);
    }

    #[test]
    fn korean_queries_do_not_select_japanese_pages() {
        let found = urls("acme 문서");
        assert_eq!(found, ["https://docs.acme.test/json.html"]);
        assert!(!is_japanese_script("python 문서"));
        assert!(is_japanese_script("python 入門"));
        let catalog = catalog().expect("catalog");
        for query in ["python 문서", "kubernetes 공식 문서"] {
            let results = catalog.search(query);
            assert!(!results.is_empty(), "expected English entry for {query:?}");
            assert!(
                results.iter().all(|row| !row.url.contains("/ja/")),
                "Korean query {query:?} returned Japanese pages"
            );
        }
    }

    #[test]
    fn bare_project_names_containing_doc_stay_silent() {
        const DATA: &str = "\
docker\ten\thttps://docs.docker.test/\tDocker Documentation
docker\ten\thttps://docs.docker.test/compose/\tDocker Compose
";
        let catalog = index(|| DATA.as_bytes()).unwrap();
        assert!(catalog.search("docker").is_empty());
        for query in ["docker docs", "docker documentation"] {
            let found: Vec<String> = catalog.search(query).into_iter().map(|r| r.url).collect();
            assert_eq!(found, ["https://docs.docker.test/"], "{query}");
        }
    }

    #[test]
    fn malformed_urls_are_skipped_during_indexing() {
        const DATA: &str = "\
acme\ten\thttps://acme.test/docs/{{ full_url }}\tTemplate Page
acme\ten\thttps://acme.test/<\tBroken Angle
acme\ten\tjavascript:alert(1)\tScript Link
acme\ten\thttps://acme.test/valid.html\tValid Page
";
        let catalog = index(|| DATA.as_bytes()).unwrap();
        assert_eq!(catalog.row_flags.len(), 1);
        assert!(!is_valid_catalog_url("https:///x"));
    }

    #[test]
    fn entry_point_skips_faq_assets_and_prefers_index_pages() {
        const DATA: &str = "\
acme\ten\thttps://docs.acme.test/docs/faq/\tFAQ\t
acme\ten\thttps://docs.acme.test/docs/current/gin.svg\tgin svg\t
acme\ten\thttps://docs.acme.test/docs/6.3/a01.htm\ta01\t
acme\ten\thttps://docs.acme.test/docs/current/index.html\tDocumentation\t
";
        let found: Vec<String> = index(|| DATA.as_bytes())
            .unwrap()
            .search("acme documentation")
            .into_iter()
            .map(|r| r.url)
            .collect();
        assert_eq!(found, ["https://docs.acme.test/docs/current/index.html"]);
    }

    #[test]
    fn postgresql_entry_point_avoids_faq_and_svg_assets() {
        let urls = catalog_urls("postgresql 日本語 ドキュメント");
        assert!(!urls.is_empty());
        assert!(
            !urls[0].contains("/faq/") && !urls[0].ends_with(".svg"),
            "unexpected entry point: {}",
            urls[0]
        );
    }

    #[test]
    fn terraform_entry_point_matches_terraform_not_hcp() {
        let urls = catalog_urls("terraform documentation");
        assert_eq!(
            urls.first().map(String::as_str),
            Some("https://developer.hashicorp.com/terraform")
        );
    }

    #[test]
    fn partial_inflate_decodes_multibyte_rows_cleanly() {
        let catalog = catalog().expect("catalog");
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let mut checked = 0usize;
        for row in 0..catalog.row_flags.len().min(2_048) {
            let is_multibyte = catalog.row_flags[row] & JAPANESE != 0;
            if row % 64 != 0 && !is_multibyte {
                continue;
            }
            let id = row / BLOCK_ROWS;
            catalog.decode_block(id, catalog.row_end(row), &mut block, &mut inflate);
            let partial = catalog.row(row, &block);
            catalog.decode_block(id, usize::MAX, &mut block, &mut inflate);
            let full = catalog.row(row, &block);
            assert_eq!(partial, full);
            checked += 1;
        }
        assert!(checked > 20);
    }
}
