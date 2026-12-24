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
/// Words that ask for a project's documentation as a whole.
const DOCUMENTATION: &[&str] = &[
    "doc",
    "documentation",
    "manual",
    "tutorial",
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
    "チュートリアル",
    "ガイド",
    "方法",
    "공식",
    "문서",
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

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff | 0xac00..=0xd7ff)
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

fn index<R: BufRead>(reader: impl Fn() -> R) -> io::Result<Catalog> {
    let mut catalog = Catalog::default();
    let mut counts = Counts::default();
    let mut current = String::new();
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
        let path = record
            .url
            .trim_end_matches("index.html")
            .trim_end_matches('/');
        let key = (path.matches('/').count(), path.len(), row);
        let entry = &mut project.entries[record.japanese as usize];
        if entry.is_none_or(|best| key < best) {
            *entry = Some(key);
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
                out.push(over[b]);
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

    /// The projects a query names, and the words left once names are removed.
    fn projects(&self, query: &str) -> (HashSet<usize>, Vec<Vec<u8>>) {
        let mut rest = query.to_lowercase();
        // contains() avoids allocating when the query has no CJK filler.
        for word in GENERIC_CJK {
            if rest.contains(word) {
                rest = rest.replace(word, " ");
            }
        }
        let words: Vec<&str> = rest
            .split(|c: char| c.is_whitespace() || ",?!()\"'、。？".contains(c))
            .filter(|word| !word.is_empty())
            .collect();
        let mut projects = HashSet::new();
        let mut used = vec![false; words.len()];
        // Longer names first: "react native" is not "react".
        for size in (1..=3).rev() {
            for start in 0..(words.len() + 1).saturating_sub(size) {
                let span = start..start + size;
                if used[span.clone()].contains(&true) {
                    continue;
                }
                if let Some(found) = self.names.get(words[span.clone()].join(" ").as_str()) {
                    projects.extend(found);
                    used[span].fill(true);
                }
            }
        }
        let mut seen = HashSet::new();
        let mut scratch = Tokens::default();
        let mut left = Vec::new();
        for (word, _) in words.iter().zip(&used).filter(|(_, taken)| !**taken) {
            scratch.clear();
            tokens_into(word, &mut scratch);
            for (_, token) in scratch.iter() {
                if !GENERIC.iter().any(|g| g.as_bytes() == token) && seen.insert(token.to_vec()) {
                    left.push(token.to_vec());
                }
            }
        }
        (projects, left)
    }

    /// Rows holding `term` inside the ranges, and whether the title holds it.
    fn hits(&self, term: &[u8], ranges: &[(u32, u32)]) -> Vec<(u32, bool)> {
        let rows = self.postings(term);
        ranges
            .iter()
            .flat_map(|(start, end)| {
                let from = rows.partition_point(|&value| value >> 1 < *start);
                let to = rows.partition_point(|&value| value >> 1 < *end);
                rows[from..to]
                    .iter()
                    .map(|&value| (value >> 1, value & 1 != 0))
            })
            .collect()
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

    fn search(&self, query: &str) -> Vec<Row> {
        let (projects, terms) = self.projects(query);
        if projects.is_empty() {
            return Vec::new();
        }
        let japanese = query.chars().any(is_cjk);
        if terms.is_empty() {
            // Only "<project> documentation" asks for the entry point.
            let lower = query.to_lowercase();
            let wanted = tokens(&lower)
                .iter()
                .any(|word| DOCUMENTATION.contains(&word.as_str()))
                || DOCUMENTATION.iter().any(|word| lower.contains(word));
            return if wanted {
                self.entry_point(&projects, japanese).into_iter().collect()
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
            .map(|pair| self.hits(&pair.concat(), &ranges))
            .collect();
        let mut merged: Vec<(u32, bool)> = Vec::new();
        for (position, term) in terms.iter().enumerate() {
            let first = position.saturating_sub(1);
            let pairs = &joined[first..(position + 1).min(joined.len())];
            let mut hits = self.hits(term, &ranges);
            // Later pairs override earlier ones, which override the term hits.
            for pair in pairs {
                override_merge(&hits, pair, &mut merged);
                std::mem::swap(&mut hits, &mut merged);
            }
            // A word the project never uses says little about which page is meant.
            let weight = if hits.is_empty() {
                1.0
            } else {
                (1.0 + f64::from(size) / hits.len() as f64).ln()
            };
            total += weight;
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
        if candidates.len() > MAX_RESULTS {
            let cutoff = candidates
                .select_nth_unstable_by(MAX_RESULTS - 1, |a, b| b.0.total_cmp(&a.0))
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
            ranked.push((score, self.row(row as usize, &block)));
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
        catalog().is_some_and(|catalog| !catalog.projects(&query.query_text()).0.is_empty())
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
            let url = url::Url::parse(&row.url).unwrap();
            assert!(matches!(url.scheme(), "http" | "https") && url.has_host());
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
