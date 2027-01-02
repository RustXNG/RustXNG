//! Optional embedding vectors kept next to a local index.
//!
//! RXV1 stores a little-endian header, URL-keyed rows and a SHA-256 trailer.
//! V2 adds input fingerprints. V3 replaces f32 rows with a scale and signed bytes.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap, HashSet, hash_map::Entry};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use tantivy::schema::{Field, Value};

use super::files::{check_size, open_regular};
use super::maintenance::write_atomic;
use super::{Hit, LocalIndex, MAX_INDEX_URL_BYTES, MAX_SEARCH_WINDOW};

/// Vector file kept inside the index directory.
pub const VECTORS_FILE: &str = "vectors.bin";

const MAGIC: &[u8; 4] = b"RXV1";
const VERSION_V1: u32 = 1;
const VERSION_V2: u32 = 2;
const VERSION_V3: u32 = 3;
const HEADER_BYTES: usize = 16;
const CHECKSUM_BYTES: usize = 32;
const MAX_DIMENSION: usize = 65_536;
/// Largest encoded vector file accepted or written.
pub const MAX_VECTOR_BYTES: u64 = 256 * 1024 * 1024;
/// Largest vector count accepted or written.
pub const MAX_VECTORS: usize = 1_000_000;
/// Bytes every encoded vector file needs before its first entry.
pub const VECTOR_FILE_BASE_BYTES: u64 = (HEADER_BYTES + CHECKSUM_BYTES) as u64;
/// Rank constant of reciprocal rank fusion.
const RRF_K: f32 = 60.0;
/// Fewest candidates taken from each ranking before fusion.
const MIN_CANDIDATES: usize = 50;
/// Rows scored per call into the batch kernels.
const SCORE_BATCH_ROWS: usize = 4096;
/// Fewest rows before a top-k scan fans out over row ranges.
const PARALLEL_SCAN_THRESHOLD: usize = 16_384;
/// Row-range threads a top-k scan may use.
const MAX_SCAN_THREADS: usize = 4;
/// Most vector components one filtered kernel call may compact.
const MAX_COMPACT_COMPONENTS: usize = 65_536;

/// Embedding vectors by page URL, normalized to unit length.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VectorStore {
    dimension: usize,
    urls: Vec<Arc<str>>,
    fingerprints: Vec<Option<u64>>,
    positions: HashMap<Arc<str>, usize>,
    values: VectorValues,
}

#[derive(Debug, Clone, PartialEq)]
enum VectorValues {
    F32(Vec<f32>),
    I8 { rows: Vec<i8>, scales: Vec<f32> },
}

impl Default for VectorValues {
    fn default() -> Self {
        Self::F32(Vec::new())
    }
}

fn entry_bytes_without_url(version: u32, dimension: usize) -> usize {
    match version {
        VERSION_V1 => 4 + 4 * dimension,
        VERSION_V2 => 12 + 4 * dimension,
        VERSION_V3 => 16 + dimension,
        _ => unreachable!("validated vector version"),
    }
}

/// Embedding input built from the stored page fields.
///
/// This is the exact text embedded by `rustxng-index embed`: title, newline,
/// then the snippet when present, otherwise the body, capped by characters.
pub fn embedding_input(title: &str, snippet: &str, body: &str) -> String {
    let text = if snippet.trim().is_empty() {
        body
    } else {
        snippet
    };
    [title, "\n", text]
        .into_iter()
        .flat_map(str::chars)
        .take(8_000)
        .collect()
}

/// Stable 64-bit fingerprint of one embedding input.
pub fn input_fingerprint(input: &str) -> u64 {
    let digest = Sha256::digest(input.as_bytes());
    u64::from_le_bytes(digest[..8].try_into().expect("digest has eight bytes"))
}

impl VectorStore {
    /// Loads and verifies the vectors of an index; none when it has none.
    pub fn open(index_dir: &Path) -> Result<Option<Self>, String> {
        Self::open_path(&index_dir.join(VECTORS_FILE))
    }

    /// Loads and verifies a vector file, returning none if it is absent.
    pub fn open_path(path: &Path) -> Result<Option<Self>, String> {
        let file = match open_regular(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("read {path:?}: {error}")),
        };
        Self::read(file)
            .map(Some)
            .map_err(|error| format!("{path:?}: {error}"))
    }

    fn read(mut file: File) -> Result<Self, String> {
        let size = check_size(&file, MAX_VECTOR_BYTES).map_err(|error| error.to_string())? as usize;
        let mut header = [0; HEADER_BYTES];
        file.read_exact(&mut header)
            .map_err(|error| format!("read vector header: {error}"))?;
        Self::header(&header, size)?;
        let mut bytes = Vec::with_capacity(size);
        bytes.extend_from_slice(&header);
        file.take((size - HEADER_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("read vector data: {error}"))?;
        if bytes.len() != size {
            return Err("vector file changed size while being read".to_string());
        }
        Self::decode(&bytes)
    }

    /// Replaces the vectors of an index atomically.
    ///
    /// Vectors are normalized here. All must share one dimension, be finite
    /// and nonzero, and belong to distinct URLs.
    pub fn save_atomic(index_dir: &Path, entries: &[(String, Vec<f32>)]) -> Result<(), String> {
        let bytes = Self::encode(entries)?;
        write_atomic(&index_dir.join(VECTORS_FILE), &bytes)
    }

    /// Replaces vectors atomically in version 2, with input fingerprints.
    pub fn save_atomic_with_fingerprints(
        index_dir: &Path,
        entries: &[(String, u64, Vec<f32>)],
    ) -> Result<(), String> {
        let mut encoder = VectorEncoder::new();
        for (url, fingerprint, vector) in entries {
            encoder.push(url, *fingerprint, vector)?;
        }
        encoder.save_atomic(index_dir)
    }

    /// Atomically replaces the index vectors with symmetric INT8 rows.
    pub fn save_atomic_quantized(
        index_dir: &Path,
        entries: &[(String, u64, Vec<f32>)],
    ) -> Result<(), String> {
        let mut encoder = QuantizedVectorEncoder::new();
        for (url, fingerprint, vector) in entries {
            encoder.push(url, *fingerprint, vector)?;
        }
        encoder.save_atomic(index_dir)
    }

    fn encode(entries: &[(String, Vec<f32>)]) -> Result<Vec<u8>, String> {
        let dimension = entries.first().map_or(0, |(_, vector)| vector.len());
        if !entries.is_empty() && !(1..=MAX_DIMENSION).contains(&dimension) {
            return Err(format!("unsupported vector dimension {dimension}"));
        }
        if entries.len() > MAX_VECTORS {
            return Err("too many vectors".to_string());
        }
        let count = entries.len() as u32;
        let mut size = (HEADER_BYTES + CHECKSUM_BYTES) as u64;
        for (url, vector) in entries {
            super::check_url_size(url)?;
            if vector.len() != dimension {
                return Err(format!(
                    "vector for {url} has dimension {}, expected {dimension}",
                    vector.len()
                ));
            }
            size += (4 + url.len() + 4 * dimension) as u64;
            if size > MAX_VECTOR_BYTES {
                return Err("vector file exceeds its size limit".to_string());
            }
        }
        let mut bytes = Vec::with_capacity(size as usize);
        bytes.extend_from_slice(MAGIC);
        for value in [VERSION_V1, dimension as u32, count] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let mut seen = HashSet::with_capacity(entries.len());
        for (url, vector) in entries {
            if !seen.insert(url.as_str()) {
                return Err(format!("duplicate vector for {url}"));
            }
            let vector = normalized(vector)
                .ok_or_else(|| format!("vector for {url} is zero or not finite"))?;
            let length = url.len() as u32;
            bytes.extend_from_slice(&length.to_le_bytes());
            bytes.extend_from_slice(url.as_bytes());
            for value in vector {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        let checksum = Sha256::digest(&bytes);
        bytes.extend_from_slice(&checksum);
        Ok(bytes)
    }

    fn header(header: &[u8], size: usize) -> Result<(u32, usize, usize), String> {
        if size as u64 > MAX_VECTOR_BYTES {
            return Err("vector file exceeds its size limit".to_string());
        }
        if size < HEADER_BYTES + CHECKSUM_BYTES || !header.starts_with(MAGIC) {
            return Err("not a vector file".to_string());
        }
        let mut rest = &header[MAGIC.len()..];
        let version = take_u32(&mut rest)?;
        if !(VERSION_V1..=VERSION_V3).contains(&version) {
            return Err(format!("unsupported vector file version {version}"));
        }
        let dimension = take_u32(&mut rest)? as usize;
        let count = take_u32(&mut rest)? as usize;
        if dimension > MAX_DIMENSION || (dimension == 0 && count > 0) {
            return Err(format!("unsupported vector dimension {dimension}"));
        }
        if count > MAX_VECTORS {
            return Err("too many vectors".to_string());
        }
        if count
            > (size - HEADER_BYTES - CHECKSUM_BYTES) / entry_bytes_without_url(version, dimension)
        {
            return Err("truncated vector file".to_string());
        }
        Ok((version, dimension, count))
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        let (version, dimension, count) = Self::header(bytes, bytes.len())?;
        let (content, checksum) = bytes.split_at(bytes.len() - CHECKSUM_BYTES);
        if Sha256::digest(content)[..] != *checksum {
            return Err("checksum mismatch".to_string());
        }
        let mut rest = &content[HEADER_BYTES..];
        let mut urls = Vec::with_capacity(count);
        let mut fingerprints = Vec::with_capacity(count);
        let mut positions = HashMap::with_capacity(count);
        let mut values = if version == VERSION_V3 {
            VectorValues::I8 {
                rows: Vec::with_capacity(count * dimension),
                scales: Vec::with_capacity(count),
            }
        } else {
            VectorValues::F32(Vec::with_capacity(count * dimension))
        };
        for _ in 0..count {
            let length = take_u32(&mut rest)? as usize;
            if length > MAX_INDEX_URL_BYTES {
                return Err("vector URL exceeds its size limit".to_string());
            }
            let url = std::str::from_utf8(take(&mut rest, length)?)
                .map_err(|_| "URL is not UTF-8".to_string())?;
            let url = Arc::<str>::from(url);
            if positions.insert(Arc::clone(&url), urls.len()).is_some() {
                return Err(format!("duplicate vector for {url}"));
            }
            let fingerprint = (version >= VERSION_V2)
                .then(|| take_u64(&mut rest))
                .transpose()?;
            urls.push(url);
            fingerprints.push(fingerprint);
            match &mut values {
                VectorValues::F32(rows) => {
                    let start = rows.len();
                    let (components, _) = take(&mut rest, 4 * dimension)?.as_chunks();
                    rows.extend(components.iter().copied().map(f32::from_le_bytes));
                    if !has_unit_norm(&rows[start..]) {
                        return Err("vector must have unit L2 norm".to_string());
                    }
                }
                VectorValues::I8 { rows, scales } => {
                    let scale = f32::from_bits(take_u32(&mut rest)?);
                    if !scale.is_finite() || scale <= 0.0 || scale > 1.05 / 127.0 {
                        return Err("vector scale must represent a unit vector".to_string());
                    }
                    let start = rows.len();
                    rows.extend(take(&mut rest, dimension)?.iter().map(|&byte| byte as i8));
                    let row = &rows[start..];
                    let norm2: f64 = row
                        .iter()
                        .map(|&q| {
                            let v = f64::from(q) * f64::from(scale);
                            v * v
                        })
                        .sum();
                    if !(0.85..=1.15).contains(&norm2) {
                        return Err("quantized vector must have unit L2 norm".to_string());
                    }
                    scales.push(scale);
                }
            }
        }
        if !rest.is_empty() {
            return Err("trailing data in vector file".to_string());
        }
        Ok(Self {
            dimension,
            urls,
            fingerprints,
            positions,
            values,
        })
    }

    pub fn len(&self) -> usize {
        self.urls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.urls.is_empty()
    }

    pub fn is_quantized(&self) -> bool {
        matches!(self.values, VectorValues::I8 { .. })
    }

    /// Length every vector and every query must have; 0 for an empty store.
    pub fn dimension(&self) -> usize {
        self.dimension
    }

    /// Input fingerprint of a vector; nested none means a legacy version-1 vector.
    pub fn fingerprint(&self, url: &str) -> Option<Option<u64>> {
        let position = *self.positions.get(url)?;
        self.fingerprints.get(position).copied()
    }

    pub fn urls(&self) -> impl Iterator<Item = &str> {
        self.urls.iter().map(AsRef::as_ref)
    }

    /// The stored f32 vector of a URL; none for quantized stores.
    pub fn f32_vector(&self, url: &str) -> Option<&[f32]> {
        let position = *self.positions.get(url)?;
        let VectorValues::F32(rows) = &self.values else {
            return None;
        };
        rows.get(position * self.dimension..(position + 1) * self.dimension)
    }

    /// The stored INT8 row and its scale; none for f32 stores.
    pub fn quantized_vector(&self, url: &str) -> Option<(f32, &[i8])> {
        let position = *self.positions.get(url)?;
        let VectorValues::I8 { rows, scales } = &self.values else {
            return None;
        };
        let row = rows.get(position * self.dimension..(position + 1) * self.dimension)?;
        Some((*scales.get(position)?, row))
    }

    fn for_each_score<'a>(&'a self, query: &[f32], mut visit: impl FnMut(Scored<'a>)) {
        let mut emit = |url: &'a str, score: f32| {
            if score.is_finite() {
                visit(Scored { score, url });
            }
        };
        match &self.values {
            VectorValues::F32(rows) => {
                let mut scores = vec![0.0; SCORE_BATCH_ROWS.min(self.len())];
                for (rows, urls) in rows
                    .chunks(SCORE_BATCH_ROWS * self.dimension)
                    .zip(self.urls.chunks(SCORE_BATCH_ROWS))
                {
                    score_f32_rows(rows, query, &mut scores[..urls.len()]);
                    for (url, &score) in urls.iter().zip(&scores) {
                        emit(url, score);
                    }
                }
            }
            VectorValues::I8 { rows, scales } => {
                let Some((query, query_scale)) = quantize_unit_f32(query) else {
                    return;
                };
                let mut scores = vec![0.0; SCORE_BATCH_ROWS.min(self.len())];
                for ((rows, scales), urls) in rows
                    .chunks(SCORE_BATCH_ROWS * self.dimension)
                    .zip(scales.chunks(SCORE_BATCH_ROWS))
                    .zip(self.urls.chunks(SCORE_BATCH_ROWS))
                {
                    score_i8_rows(rows, scales, &query, query_scale, &mut scores[..urls.len()]);
                    for (url, &score) in urls.iter().zip(&scores) {
                        emit(url, score);
                    }
                }
            }
        }
    }

    /// Returns the `top_k` most similar URLs with their cosine similarity.
    ///
    /// A query that is zero, not finite or of another dimension matches nothing.
    /// Large stores scan disjoint row shards on scoped threads; every shard
    /// shares one prepared query, so results match a single-threaded scan.
    pub fn search(&self, query_vec: &[f32], top_k: usize) -> Vec<(String, f32)> {
        // A small heap avoids allocating a score for every row.
        if (1..=256).contains(&top_k) && top_k * 8 < self.len() {
            if query_vec.len() != self.dimension {
                return Vec::new();
            }
            let Some(query) = normalized(query_vec) else {
                return Vec::new();
            };
            let best = self.scan_topk(&query, top_k, &|_| true);
            return best
                .into_sorted_vec()
                .into_iter()
                .map(|Reverse(hit)| (hit.url.to_string(), hit.score))
                .collect();
        }
        self.ranked(query_vec, top_k)
            .take(top_k)
            .map(|(url, score)| (url.to_string(), score))
            .collect()
    }

    /// The `top_k` most similar URLs passing `predicate`.
    ///
    /// Matches a full scan filtered by `predicate`; the heap path skips
    /// scoring rejected rows, while the large-`top_k` fallback filters after.
    pub fn search_filtered<F>(
        &self,
        query_vec: &[f32],
        top_k: usize,
        predicate: F,
    ) -> Vec<(String, f32)>
    where
        F: Fn(&str) -> bool + Sync,
    {
        // Mirrors `search`: bounded-heap scan, else a filtered ranked pass.
        if (1..=256).contains(&top_k) && top_k * 8 < self.len() {
            if query_vec.len() != self.dimension {
                return Vec::new();
            }
            let Some(query) = normalized(query_vec) else {
                return Vec::new();
            };
            let best = self.scan_topk(&query, top_k, &predicate);
            return best
                .into_sorted_vec()
                .into_iter()
                .map(|Reverse(hit)| (hit.url.to_string(), hit.score))
                .collect();
        }
        self.ranked(query_vec, top_k)
            .filter(|&(url, _)| predicate(url))
            .take(top_k)
            .map(|(url, score)| (url.to_string(), score))
            .collect()
    }

    /// Exact top-k scan; large stores fan out over disjoint row ranges.
    fn scan_topk(
        &self,
        query: &[f32],
        top_k: usize,
        predicate: &(impl Fn(&str) -> bool + Sync),
    ) -> BinaryHeap<Reverse<Scored<'_>>> {
        let threads = std::thread::available_parallelism()
            .map_or(1, |cpus| cpus.get())
            .clamp(1, MAX_SCAN_THREADS);
        self.scan_topk_with_threads(query, top_k, threads, predicate)
    }

    fn scan_topk_with_threads(
        &self,
        query: &[f32],
        top_k: usize,
        threads: usize,
        predicate: &(impl Fn(&str) -> bool + Sync),
    ) -> BinaryHeap<Reverse<Scored<'_>>> {
        let quantized = match &self.values {
            VectorValues::F32(_) => None,
            VectorValues::I8 { .. } => quantize_unit_f32(query),
        };
        let quantized = quantized.as_ref();
        let threads = threads.clamp(1, MAX_SCAN_THREADS);
        if threads > 1 && self.len() >= PARALLEL_SCAN_THRESHOLD {
            let chunk_rows = self.len().div_ceil(threads);
            let mut shards = Vec::with_capacity(threads);
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(threads);
                for start in (0..self.len()).step_by(chunk_rows) {
                    let end = (start + chunk_rows).min(self.len());
                    match std::thread::Builder::new().spawn_scoped(scope, move || {
                        self.scan_range_topk(query, quantized, start, end, top_k, predicate)
                    }) {
                        Ok(handle) => handles.push(handle),
                        // Fall back inline under OS thread-limit exhaustion rather than panicking.
                        Err(_) => {
                            shards.push(
                                self.scan_range_topk(
                                    query, quantized, start, end, top_k, predicate,
                                ),
                            );
                        }
                    }
                }
                for handle in handles {
                    shards.push(handle.join().expect("scan thread panicked"));
                }
            });
            // Total `Scored` order with unique URLs keeps the merge deterministic.
            let mut best = BinaryHeap::with_capacity(top_k);
            for shard in shards {
                for Reverse(hit) in shard {
                    push_top_k(&mut best, top_k, hit);
                }
            }
            best
        } else {
            self.scan_range_topk(query, quantized, 0, self.len(), top_k, predicate)
        }
    }

    /// Top-k of rows `[start, end)`, shared by both scan paths.
    fn scan_range_topk(
        &self,
        query: &[f32],
        quantized: Option<&(Vec<i8>, f32)>,
        start: usize,
        end: usize,
        top_k: usize,
        predicate: &(impl Fn(&str) -> bool + Sync),
    ) -> BinaryHeap<Reverse<Scored<'_>>> {
        let urls = &self.urls[start..end];
        let row_range = start * self.dimension..end * self.dimension;
        match &self.values {
            VectorValues::F32(values) => scan_f32_range_topk(
                &values[row_range],
                urls,
                query,
                self.dimension,
                top_k,
                predicate,
            ),
            VectorValues::I8 { rows, scales } => {
                let Some((query_i8, query_scale)) = quantized else {
                    return BinaryHeap::new();
                };
                scan_i8_range_topk(
                    &rows[row_range],
                    &scales[start..end],
                    urls,
                    (query_i8, *query_scale),
                    self.dimension,
                    top_k,
                    predicate,
                )
            }
        }
    }

    /// Orders the best matches first and expands only if hybrid search skips stale hits.
    fn ranked(&self, query_vec: &[f32], limit: usize) -> impl Iterator<Item = (&str, f32)> {
        let mut scored = Vec::new();
        if limit > 0
            && !self.is_empty()
            && query_vec.len() == self.dimension
            && let Some(query) = normalized(query_vec)
        {
            scored.reserve(self.len());
            self.for_each_score(&query, |hit| scored.push(hit));
        }
        let mut batch = limit;
        let mut start = scored.len();
        std::iter::from_fn(move || {
            if scored.len() == start && start > 0 {
                start = start.saturating_sub(batch);
                if start > 0 {
                    scored.select_nth_unstable(start);
                }
                scored[start..].sort_unstable();
                batch = batch.saturating_mul(2);
            }
            scored.pop().map(|best| (best.url, best.score))
        })
    }
}

fn score_i8_rows(rows: &[i8], scales: &[f32], query: &[i8], query_scale: f32, out: &mut [f32]) {
    let dim = query.len();
    #[cfg(feature = "native-kernels")]
    if crate::native_kernels::avx2_fma_available() {
        crate::native_kernels::asm_dot_batch_i8(
            rows,
            scales,
            query,
            query_scale,
            dim,
            out.len(),
            out,
        );
        return;
    }
    for ((row, &scale), score) in rows.chunks_exact(dim).zip(scales).zip(out) {
        *score = dot_i8(row, query) as f32 * (scale * query_scale);
    }
}

fn score_f32_rows(rows: &[f32], query: &[f32], out: &mut [f32]) {
    let dim = query.len();
    #[cfg(feature = "native-kernels")]
    if crate::native_kernels::avx2_fma_available() {
        crate::native_kernels::asm_dot_batch_f32(rows, query, dim, out.len(), out);
        return;
    }
    for (score, row) in out.iter_mut().zip(rows.chunks_exact(dim)) {
        *score = dot(row, query);
    }
}

fn dot_i8(left: &[i8], right: &[i8]) -> i32 {
    // MAX_DIMENSION * 128² fits in an i32 even for untrusted file bytes.
    left.iter()
        .zip(right)
        .map(|(&x, &y)| i32::from(x) * i32::from(y))
        .sum()
}

/// Higher similarity wins, with the lexicographically first URL breaking ties.
struct Scored<'a> {
    score: f32,
    url: &'a str,
}

impl Ord for Scored<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .total_cmp(&other.score)
            .then_with(|| other.url.cmp(self.url))
    }
}

impl PartialOrd for Scored<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Scored<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Scored<'_> {}

/// Keeps `hit` when it belongs to the `top_k` best seen so far.
fn push_top_k<'a>(best: &mut BinaryHeap<Reverse<Scored<'a>>>, top_k: usize, hit: Scored<'a>) {
    let candidate = Reverse(hit);
    if best.len() < top_k {
        best.push(candidate);
    } else if let Some(mut worst) = best.peek_mut()
        && candidate < *worst
    {
        *worst = candidate;
    }
}

/// Top-k of one contiguous INT8 row range, scored in batches.
///
/// Rows whose URL fails `predicate` are never scored; a fully accepted
/// batch scores in place, so unfiltered scans keep their exact behavior.
fn scan_i8_range_topk<'a>(
    rows: &[i8],
    scales: &[f32],
    urls: &'a [Arc<str>],
    query: (&[i8], f32),
    dim: usize,
    top_k: usize,
    predicate: &(impl Fn(&str) -> bool + Sync),
) -> BinaryHeap<Reverse<Scored<'a>>> {
    let (query, query_scale) = query;
    let mut best = BinaryHeap::with_capacity(top_k);
    let mut scores = vec![0.0; SCORE_BATCH_ROWS.min(urls.len())];
    // Bounded scratch: one compacted kernel call stays small at any dimension.
    let rows_per_call = (MAX_COMPACT_COMPONENTS / dim.max(1)).clamp(1, SCORE_BATCH_ROWS);
    let mut kept: Vec<usize> = Vec::new();
    let mut compact_rows: Vec<i8> = Vec::new();
    let mut compact_scales: Vec<f32> = Vec::new();
    for ((rows, scales), urls) in rows
        .chunks(SCORE_BATCH_ROWS * dim)
        .zip(scales.chunks(SCORE_BATCH_ROWS))
        .zip(urls.chunks(SCORE_BATCH_ROWS))
    {
        // Evaluate each URL once: always-true predicates fold to the in-place path.
        if let Some(first_skip) = urls.iter().position(|url| !predicate(url.as_ref())) {
            kept.clear();
            kept.extend(0..first_skip);
            kept.extend((first_skip + 1..urls.len()).filter(|&row| predicate(urls[row].as_ref())));
            for group in kept.chunks(rows_per_call) {
                compact_rows.clear();
                compact_rows.extend(
                    group
                        .iter()
                        .flat_map(|&row| rows[row * dim..(row + 1) * dim].iter().copied()),
                );
                compact_scales.clear();
                compact_scales.extend(group.iter().map(|&row| scales[row]));
                score_i8_rows(
                    &compact_rows,
                    &compact_scales,
                    query,
                    query_scale,
                    &mut scores[..group.len()],
                );
                for (&row, &score) in group.iter().zip(&scores[..group.len()]) {
                    if score.is_finite() {
                        push_top_k(
                            &mut best,
                            top_k,
                            Scored {
                                score,
                                url: &urls[row],
                            },
                        );
                    }
                }
            }
            continue;
        }
        score_i8_rows(rows, scales, query, query_scale, &mut scores[..urls.len()]);
        for (url, &score) in urls.iter().zip(&scores) {
            if score.is_finite() {
                push_top_k(&mut best, top_k, Scored { score, url });
            }
        }
    }
    best
}

/// Top-k of one contiguous f32 row range, scored in batches.
///
/// Rows whose URL fails `predicate` are never scored; a fully accepted
/// batch scores in place, so unfiltered scans keep their exact behavior.
fn scan_f32_range_topk<'a>(
    rows: &[f32],
    urls: &'a [Arc<str>],
    query: &[f32],
    dim: usize,
    top_k: usize,
    predicate: &(impl Fn(&str) -> bool + Sync),
) -> BinaryHeap<Reverse<Scored<'a>>> {
    let mut best = BinaryHeap::with_capacity(top_k);
    let mut scores = vec![0.0; SCORE_BATCH_ROWS.min(urls.len())];
    // Bounded scratch: one compacted kernel call stays small at any dimension.
    let rows_per_call = (MAX_COMPACT_COMPONENTS / dim.max(1)).clamp(1, SCORE_BATCH_ROWS);
    let mut kept: Vec<usize> = Vec::new();
    let mut compact: Vec<f32> = Vec::new();
    for (rows, urls) in rows
        .chunks(SCORE_BATCH_ROWS * dim)
        .zip(urls.chunks(SCORE_BATCH_ROWS))
    {
        // Evaluate each URL once: always-true predicates fold to the in-place path.
        if let Some(first_skip) = urls.iter().position(|url| !predicate(url.as_ref())) {
            kept.clear();
            kept.extend(0..first_skip);
            kept.extend((first_skip + 1..urls.len()).filter(|&row| predicate(urls[row].as_ref())));
            for group in kept.chunks(rows_per_call) {
                compact.clear();
                compact.extend(
                    group
                        .iter()
                        .flat_map(|&row| rows[row * dim..(row + 1) * dim].iter().copied()),
                );
                score_f32_rows(&compact, query, &mut scores[..group.len()]);
                for (&row, &score) in group.iter().zip(&scores[..group.len()]) {
                    if score.is_finite() {
                        push_top_k(
                            &mut best,
                            top_k,
                            Scored {
                                score,
                                url: &urls[row],
                            },
                        );
                    }
                }
            }
            continue;
        }
        score_f32_rows(rows, query, &mut scores[..urls.len()]);
        for (url, &score) in urls.iter().zip(&scores) {
            if score.is_finite() {
                push_top_k(&mut best, top_k, Scored { score, url });
            }
        }
    }
    best
}

/// Encoded byte length of one version-2 vector entry.
pub fn encoded_v2_entry_bytes(url: &str, dimension: usize) -> Result<u64, String> {
    encoded_entry_bytes(VERSION_V2, url, dimension)
}

/// Encoded byte length of one version-3 vector entry.
pub fn encoded_v3_entry_bytes(url: &str, dimension: usize) -> Result<u64, String> {
    encoded_entry_bytes(VERSION_V3, url, dimension)
}

fn encoded_entry_bytes(version: u32, url: &str, dimension: usize) -> Result<u64, String> {
    super::check_url_size(url)?;
    if !(1..=MAX_DIMENSION).contains(&dimension) {
        return Err(format!("unsupported vector dimension {dimension}"));
    }
    Ok(entry_bytes_without_url(version, dimension) as u64 + url.len() as u64)
}

/// Quantizes a finite nonzero vector using a symmetric, per-row scale.
pub fn quantize_unit_f32(unit: &[f32]) -> Option<(Vec<i8>, f32)> {
    let mut max_abs = 0.0_f32;
    for &value in unit {
        if !value.is_finite() {
            return None;
        }
        max_abs = max_abs.max(value.abs());
    }
    let scale = max_abs / 127.0;
    if scale == 0.0 {
        return None;
    }
    let row = unit
        .iter()
        .map(|&v| (v / scale).round().clamp(-127.0, 127.0) as i8)
        .collect();
    Some((row, scale))
}

/// Encodes normalized, fingerprinted vectors in RXV1 version 3.
pub struct QuantizedVectorEncoder(VectorEncoder);

impl Default for QuantizedVectorEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl QuantizedVectorEncoder {
    pub fn new() -> Self {
        Self(VectorEncoder::with_version(VERSION_V3))
    }

    pub fn push(&mut self, url: &str, fingerprint: u64, vector: &[f32]) -> Result<(), String> {
        self.0.push(url, fingerprint, vector)
    }

    /// Adds one row decoded from a verified version-3 file, unchanged.
    pub fn push_raw_quantized(
        &mut self,
        url: &str,
        fingerprint: u64,
        scale: f32,
        row: &[i8],
    ) -> Result<(), String> {
        self.0
            .push_raw_quantized_within_limit(url, fingerprint, scale, row, MAX_VECTOR_BYTES)
    }

    /// Encoded file size if finished now, checksum included.
    pub fn encoded_file_bytes(&self) -> u64 {
        self.0.encoded_file_bytes()
    }

    pub fn finish(self) -> Result<Vec<u8>, String> {
        self.0.finish()
    }

    pub fn save_atomic(self, index_dir: &Path) -> Result<(), String> {
        self.save_atomic_path(&index_dir.join(VECTORS_FILE))
    }

    pub fn save_atomic_path(self, path: &Path) -> Result<(), String> {
        write_atomic(path, &self.finish()?)
    }
}

/// Incremental version-2 vector encoder with its cumulative size checked first.
pub struct VectorEncoder {
    version: u32,
    bytes: Vec<u8>,
    seen: HashSet<String>,
    dimension: Option<usize>,
    count: usize,
}

impl Default for VectorEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VectorEncoder {
    pub fn new() -> Self {
        Self::with_version(VERSION_V2)
    }

    fn with_version(version: u32) -> Self {
        let mut bytes = Vec::with_capacity(HEADER_BYTES);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        Self {
            version,
            bytes,
            seen: HashSet::new(),
            dimension: None,
            count: 0,
        }
    }

    /// Adds one vector after checking that the encoded file stays in budget.
    pub fn push(&mut self, url: &str, fingerprint: u64, vector: &[f32]) -> Result<(), String> {
        self.push_within_limit(url, fingerprint, vector, MAX_VECTOR_BYTES)
    }

    fn push_within_limit(
        &mut self,
        url: &str,
        fingerprint: u64,
        vector: &[f32],
        max_bytes: u64,
    ) -> Result<(), String> {
        self.reserve_entry(url, vector.len(), max_bytes)?;
        let vector =
            normalized(vector).ok_or_else(|| format!("vector for {url} is zero or not finite"))?;
        let quantized = if self.version == VERSION_V3 {
            Some(
                quantize_unit_f32(&vector)
                    .ok_or_else(|| format!("cannot quantize vector for {url}"))?,
            )
        } else {
            None
        };
        self.append_entry(url, fingerprint, vector.len(), &vector, quantized);
        Ok(())
    }

    /// Adds one already-quantized version-3 row without re-quantizing it.
    fn push_raw_quantized_within_limit(
        &mut self,
        url: &str,
        fingerprint: u64,
        scale: f32,
        row: &[i8],
        max_bytes: u64,
    ) -> Result<(), String> {
        if self.version != VERSION_V3 {
            return Err("raw quantized rows need the version-3 encoder".to_string());
        }
        if !scale.is_finite() || scale <= 0.0 || scale > 1.05 / 127.0 {
            return Err(format!(
                "vector scale for {url} must represent a unit vector"
            ));
        }
        self.reserve_entry(url, row.len(), max_bytes)?;
        // Mirrors the decoder: any row bytes pass while the scaled norm holds.
        let norm2: f64 = row
            .iter()
            .map(|&q| {
                let value = f64::from(q) * f64::from(scale);
                value * value
            })
            .sum();
        if !(0.85..=1.15).contains(&norm2) {
            return Err(format!("quantized vector for {url} must have unit L2 norm"));
        }
        self.append_entry(
            url,
            fingerprint,
            row.len(),
            &[],
            Some((row.to_vec(), scale)),
        );
        Ok(())
    }

    /// Validates count, dimension and budget without writing anything.
    fn reserve_entry(&mut self, url: &str, dimension: usize, max_bytes: u64) -> Result<(), String> {
        if self.count >= MAX_VECTORS {
            return Err("too many vectors".to_string());
        }
        if self.seen.contains(url) {
            return Err(format!("duplicate vector for {url}"));
        }
        if !(1..=MAX_DIMENSION).contains(&dimension) {
            return Err(format!("unsupported vector dimension {dimension}"));
        }
        if let Some(expected) = self.dimension
            && dimension != expected
        {
            return Err(format!(
                "vector for {url} has dimension {dimension}, expected {expected}"
            ));
        }
        let addition = encoded_entry_bytes(self.version, url, dimension)?;
        let encoded_size = (self.bytes.len() as u64)
            .saturating_add(addition)
            .saturating_add(CHECKSUM_BYTES as u64);
        if encoded_size > max_bytes {
            return Err("vector file exceeds its size limit".to_string());
        }
        Ok(())
    }

    /// Writes one entry; `quantized` replaces the f32 row in version 3.
    fn append_entry(
        &mut self,
        url: &str,
        fingerprint: u64,
        dimension: usize,
        vector: &[f32],
        quantized: Option<(Vec<i8>, f32)>,
    ) {
        self.dimension.get_or_insert(dimension);
        self.count += 1;
        self.seen.insert(url.to_string());
        self.bytes
            .extend_from_slice(&(url.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(url.as_bytes());
        self.bytes.extend_from_slice(&fingerprint.to_le_bytes());
        if let Some((row, scale)) = quantized {
            self.bytes.extend_from_slice(&scale.to_le_bytes());
            self.bytes.extend(row.into_iter().map(|v| v as u8));
        } else {
            for value in vector {
                self.bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
    }

    /// Encoded file size if finished now, checksum included.
    pub fn encoded_file_bytes(&self) -> u64 {
        self.bytes.len() as u64 + CHECKSUM_BYTES as u64
    }

    /// Finishes the checksum header and returns the encoded file.
    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        let dimension = self.dimension.unwrap_or(0) as u32;
        let count = u32::try_from(self.count).map_err(|_| "too many vectors")?;
        self.bytes[8..12].copy_from_slice(&dimension.to_le_bytes());
        self.bytes[12..16].copy_from_slice(&count.to_le_bytes());
        let checksum = Sha256::digest(&self.bytes);
        self.bytes.extend_from_slice(&checksum);
        Ok(self.bytes)
    }

    /// Finishes the file and replaces the vectors of an index atomically.
    pub fn save_atomic(self, index_dir: &Path) -> Result<(), String> {
        let bytes = self.finish()?;
        write_atomic(&index_dir.join(VECTORS_FILE), &bytes)
    }
}

fn take<'a>(rest: &mut &'a [u8], length: usize) -> Result<&'a [u8], String> {
    let (head, tail) = rest
        .split_at_checked(length)
        .ok_or("truncated vector file")?;
    *rest = tail;
    Ok(head)
}

fn take_u32(rest: &mut &[u8]) -> Result<u32, String> {
    let bytes = take(rest, 4)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn take_u64(rest: &mut &[u8]) -> Result<u64, String> {
    let bytes = take(rest, 8)?;
    Ok(u64::from_le_bytes(bytes.try_into().expect("eight bytes")))
}

fn has_unit_norm(vector: &[f32]) -> bool {
    // At MAX_DIMENSION each f32 lane sums at most 8192 squares (<0.05% relative
    // error near one). Keep a wider margin and use the original f64 check near either bound.
    (0.99..=1.01).contains(&norm2(vector)) || (0.99..=1.01).contains(&norm(vector))
}

fn norm2(vector: &[f32]) -> f32 {
    // Linked AVX2+FMA kernels win first when built with `native-kernels`.
    #[cfg(feature = "native-kernels")]
    if crate::native_kernels::avx2_fma_available() {
        return crate::native_kernels::asm_norm2_f32(vector);
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        // SAFETY: Both target features were detected above.
        return unsafe { norm2_avx2_fma(vector) };
    }
    dot(vector, vector)
}

fn norm(vector: &[f32]) -> f64 {
    vector
        .iter()
        .map(|&value| f64::from(value).powi(2))
        .sum::<f64>()
        .sqrt()
}

/// The vector at unit length; none when it has no direction.
fn normalized(vector: &[f32]) -> Option<Vec<f32>> {
    let norm = norm(vector);
    (norm.is_finite() && norm > 0.0).then(|| {
        vector
            .iter()
            .map(|&value| (f64::from(value) / norm) as f32)
            .collect()
    })
}

/// Dot product using runtime-dispatched SIMD with an 8-lane scalar fallback.
fn dot(left: &[f32], right: &[f32]) -> f32 {
    // Linked AVX2+FMA kernels win first when built with `native-kernels`.
    #[cfg(feature = "native-kernels")]
    if crate::native_kernels::avx2_fma_available() {
        return crate::native_kernels::asm_dot_f32(left, right);
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if is_x86_feature_detected!("avx2") {
            if is_x86_feature_detected!("fma") {
                // SAFETY: Both target features were detected above.
                return unsafe { dot_avx2_fma(left, right) };
            }
            // SAFETY: runtime check confirms AVX2 support; slices are read only within min len.
            return unsafe { dot_avx2(left, right) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: runtime check confirms NEON support; slices are read only within min len.
            return unsafe { dot_neon(left, right) };
        }
    }
    dot_scalar(left, right)
}

/// Scalar 8-lane dot product preserving lane accumulation order.
fn dot_scalar(left: &[f32], right: &[f32]) -> f32 {
    const LANES: usize = 8;
    let mut sums = [0.0_f32; LANES];
    let (left, left_tail) = left.as_chunks::<LANES>();
    let (right, right_tail) = right.as_chunks::<LANES>();
    for (a, b) in left.iter().zip(right) {
        for lane in 0..LANES {
            sums[lane] += a[lane] * b[lane];
        }
    }
    let tail: f32 = left_tail.iter().zip(right_tail).map(|(a, b)| a * b).sum();
    sums.iter().sum::<f32>() + tail
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn dot_avx2(left: &[f32], right: &[f32]) -> f32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    const LANES: usize = 8;
    let len = left.len().min(right.len());
    let chunks = len / LANES;
    // SAFETY: AVX2 is guaranteed by target_feature and pointer reads stay within `len`.
    unsafe {
        let mut acc = _mm256_setzero_ps();
        let mut i = 0;
        for _ in 0..chunks {
            let a = _mm256_loadu_ps(left.as_ptr().add(i));
            let b = _mm256_loadu_ps(right.as_ptr().add(i));
            // Keep mul + add separate so rounding matches dot_scalar bit-for-bit.
            acc = _mm256_add_ps(acc, _mm256_mul_ps(a, b));
            i += LANES;
        }
        let mut sums = [0.0_f32; LANES];
        _mm256_storeu_ps(sums.as_mut_ptr(), acc);
        let tail: f32 = left[i..len]
            .iter()
            .zip(&right[i..len])
            .map(|(a, b)| a * b)
            .sum();
        sums.iter().sum::<f32>() + tail
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
#[inline]
unsafe fn dot_avx2_fma(left: &[f32], right: &[f32]) -> f32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let len = left.len().min(right.len());
    let (left, left_tail) = left[..len].as_chunks::<32>();
    let (right, right_tail) = right[..len].as_chunks::<32>();
    let mut sums = [_mm256_setzero_ps(); 4];
    for (a, b) in left.iter().zip(right) {
        // Independent accumulators hide FMA latency.
        for (i, sum) in sums.iter_mut().enumerate() {
            // SAFETY: Each 32-element block contains four complete 8-float loads.
            unsafe {
                let x = _mm256_loadu_ps(a.as_ptr().add(i * 8));
                let y = _mm256_loadu_ps(b.as_ptr().add(i * 8));
                *sum = _mm256_fmadd_ps(x, y, *sum);
            }
        }
    }
    let (left, left_tail) = left_tail.as_chunks::<8>();
    let (right, right_tail) = right_tail.as_chunks::<8>();
    for (a, b) in left.iter().zip(right) {
        // SAFETY: Each chunk contains exactly eight floats.
        unsafe {
            let x = _mm256_loadu_ps(a.as_ptr());
            let y = _mm256_loadu_ps(b.as_ptr());
            sums[0] = _mm256_fmadd_ps(x, y, sums[0]);
        }
    }
    let [a, b, c, d] = sums;
    let lanes = _mm256_add_ps(_mm256_add_ps(a, b), _mm256_add_ps(c, d));
    let halves = _mm_add_ps(
        _mm256_castps256_ps128(lanes),
        _mm256_extractf128_ps(lanes, 1),
    );
    let pairs = _mm_add_ps(halves, _mm_movehl_ps(halves, halves));
    let mut sum = _mm_cvtss_f32(_mm_add_ss(pairs, _mm_shuffle_ps(pairs, pairs, 1)));
    for (a, b) in left_tail.iter().zip(right_tail) {
        sum += a * b;
    }
    sum
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2,fma")]
unsafe fn norm2_avx2_fma(values: &[f32]) -> f32 {
    // Inlining lets each load feed both operands of the FMA.
    // SAFETY: Both functions require the same target features.
    unsafe { dot_avx2_fma(values, values) }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn dot_neon(left: &[f32], right: &[f32]) -> f32 {
    use std::arch::aarch64::*;

    const LANES: usize = 8;
    let len = left.len().min(right.len());
    let chunks = len / LANES;
    // SAFETY: NEON is guaranteed by target_feature and pointer reads stay within `len`.
    unsafe {
        let mut acc_lo = vdupq_n_f32(0.0);
        let mut acc_hi = vdupq_n_f32(0.0);
        let mut i = 0;
        for _ in 0..chunks {
            let a_lo = vld1q_f32(left.as_ptr().add(i));
            let b_lo = vld1q_f32(right.as_ptr().add(i));
            let a_hi = vld1q_f32(left.as_ptr().add(i + 4));
            let b_hi = vld1q_f32(right.as_ptr().add(i + 4));
            acc_lo = vaddq_f32(acc_lo, vmulq_f32(a_lo, b_lo));
            acc_hi = vaddq_f32(acc_hi, vmulq_f32(a_hi, b_hi));
            i += LANES;
        }
        let mut sums = [0.0_f32; LANES];
        vst1q_f32(sums.as_mut_ptr(), acc_lo);
        vst1q_f32(sums.as_mut_ptr().add(4), acc_hi);
        let tail: f32 = left[i..len]
            .iter()
            .zip(&right[i..len])
            .map(|(a, b)| a * b)
            .sum();
        sums.iter().sum::<f32>() + tail
    }
}

/// Vectors loaded from a file with this modification time and size.
pub(super) struct CachedVectors {
    modified: Option<SystemTime>,
    bytes: u64,
    store: Arc<VectorStore>,
}

struct UsableVector {
    url: String,
    similarity: f32,
    document: Option<tantivy::TantivyDocument>,
}

impl LocalIndex {
    /// Returns whether a vector sidecar file exists for this index.
    pub fn has_vectors(&self) -> bool {
        open_regular(&self.path.join(VECTORS_FILE)).is_ok()
    }

    /// The current vectors, reread only after the file was replaced.
    fn vectors(&self) -> Result<Option<Arc<VectorStore>>, String> {
        let mut cached = self.vectors.lock().map_err(|_| "vector cache poisoned")?;
        let path = self.path.join(VECTORS_FILE);
        let file = match open_regular(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *cached = None;
                return Ok(None);
            }
            Err(error) => return Err(format!("read {path:?}: {error}")),
        };
        let metadata = file
            .metadata()
            .map_err(|error| format!("stat {path:?}: {error}"))?;
        let modified = metadata.modified().ok();
        let bytes = metadata.len();
        if let Some(current) = cached.as_ref()
            && current.modified == modified
            && current.bytes == bytes
        {
            return Ok(Some(Arc::clone(&current.store)));
        }
        let store =
            Arc::new(VectorStore::read(file).map_err(|error| format!("{path:?}: {error}"))?);
        *cached = Some(CachedVectors {
            modified,
            bytes,
            store: Arc::clone(&store),
        });
        Ok(Some(store))
    }

    fn document_input_fingerprint(&self, document: &tantivy::TantivyDocument) -> u64 {
        let text = |field: Field| {
            document
                .get_first(field)
                .and_then(|value| value.as_str())
                .unwrap_or_default()
        };
        input_fingerprint(&embedding_input(
            text(self.fields.title),
            text(self.fields.snippet),
            text(self.fields.body),
        ))
    }

    fn usable_vector(
        &self,
        store: &VectorStore,
        positions: &HashMap<String, usize>,
        url: impl AsRef<str> + Into<String>,
        similarity: f32,
    ) -> Result<Option<UsableVector>, String> {
        let Some(expected) = store.fingerprint(url.as_ref()) else {
            return Ok(None);
        };
        let document = if expected.is_some() || !positions.contains_key(url.as_ref()) {
            let Some(document) = self.stored_document(url.as_ref())? else {
                return Ok(None);
            };
            if let Some(expected) = expected
                && self.document_input_fingerprint(&document) != expected
            {
                return Ok(None);
            }
            Some(document)
        } else {
            None
        };
        Ok(Some(UsableVector {
            url: url.into(),
            similarity,
            document,
        }))
    }

    /// Rank pages by BM25 and, when available, by embedding similarity.
    ///
    /// The rankings are joined by reciprocal rank fusion and `score` is the
    /// fused score. `alpha` is the weight of the vector ranking: 0 is BM25
    /// alone, 1 is vectors alone. Without a query vector or stored vectors this
    /// is [`search`](Self::search).
    pub fn search_hybrid_vector(
        &self,
        query: &str,
        query_vec: Option<&[f32]>,
        limit: usize,
        alpha: f32,
    ) -> Result<Vec<Hit>, String> {
        self.search_hybrid_vector_with_threshold(
            query,
            query_vec,
            limit,
            alpha,
            PARALLEL_SCAN_THRESHOLD,
        )
    }

    fn search_hybrid_vector_with_threshold(
        &self,
        query: &str,
        query_vec: Option<&[f32]>,
        limit: usize,
        alpha: f32,
        parallel_threshold: usize,
    ) -> Result<Vec<Hit>, String> {
        let Some(query_vec) = query_vec else {
            return self.search(query, limit);
        };
        if !(0.0..=1.0).contains(&alpha) {
            return Err(format!("vector weight {alpha} is not between 0 and 1"));
        }
        let Some(store) = self.vectors()?.filter(|store| !store.is_empty()) else {
            return self.search(query, limit);
        };
        if query_vec.len() != store.dimension() {
            return Err(format!(
                "query vector has dimension {}, the index uses {}",
                query_vec.len(),
                store.dimension()
            ));
        }
        if limit == 0 {
            return Ok(Vec::new());
        }
        if limit > MAX_SEARCH_WINDOW {
            return Err(format!(
                "local search window exceeds {MAX_SEARCH_WINDOW} results"
            ));
        }
        let candidates = limit
            .saturating_mul(4)
            .clamp(MIN_CANDIDATES, MAX_SEARCH_WINDOW);
        let contribution = |weight: f32, rank: usize| weight / (RRF_K + rank as f32 + 1.0);

        let lexical_hits = self.search(query, candidates)?;
        let mut hits = Vec::with_capacity(lexical_hits.len());
        let mut positions = HashMap::with_capacity(lexical_hits.len());
        for (rank, mut hit) in lexical_hits.into_iter().enumerate() {
            if let Entry::Vacant(position) = positions.entry(hit.url.clone()) {
                position.insert(hits.len());
                hit.score = contribution(1.0 - alpha, rank);
                hits.push(hit);
            }
        }
        // Delay fusion until we know the bounded window covers all needed ranks.
        let mut usable = Vec::new();
        let mut complete = false;
        if store.len() >= parallel_threshold && candidates <= 128 {
            let fast_window = candidates.saturating_mul(2).min(256);
            let fast_hits = store.search(query_vec, fast_window);
            let exhausted = fast_hits.len() < fast_window;
            usable.reserve(candidates.min(fast_hits.len()));
            for (url, similarity) in fast_hits {
                if let Some(hit) = self.usable_vector(&store, &positions, url, similarity)? {
                    usable.push(hit);
                    if usable.len() == candidates {
                        break;
                    }
                }
            }
            complete = usable.len() == candidates || exhausted;
        }

        let mut fuse = |hit: UsableVector, rank: usize, positions: &mut HashMap<String, usize>| {
            let position = *positions.entry(hit.url).or_insert_with(|| {
                let document = hit.document.expect("new hits have a validated document");
                let index = hits.len();
                hits.push(self.hit(&document, 0.0));
                index
            });
            hits[position].score += contribution(alpha, rank);
            hits[position].semantic = Some(hit.similarity);
        };
        if complete {
            for (rank, hit) in usable.into_iter().enumerate() {
                fuse(hit, rank, &mut positions);
            }
        } else {
            drop(usable);
            // Only usable vectors take a rank, or stale ones would crowd them out.
            let mut rank = 0;
            for (url, similarity) in store.ranked(query_vec, candidates) {
                if let Some(hit) = self.usable_vector(&store, &positions, url, similarity)? {
                    fuse(hit, rank, &mut positions);
                    rank += 1;
                    if rank == candidates {
                        break;
                    }
                }
            }
        }
        hits.retain(|hit| hit.score > 0.0);
        hits.sort_by(|left, right| right.score.total_cmp(&left.score));
        hits.truncate(limit);
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_vector_fast_path_matches_fallback_for_fresh_and_stale_stores() {
        use super::super::Page;

        let dir = tempfile::tempdir().unwrap();
        let index = LocalIndex::open_for_write(dir.path()).unwrap();
        let mut encoder = QuantizedVectorEncoder::new();
        // A 100-hit window needs more than 800 rows to use the bounded heap.
        for i in 0..801 {
            let url = format!("https://example.test/{i:03}");
            let title = if i == 0 || i == 101 { "needle" } else { "page" };
            let page = Page {
                url: &url,
                title,
                body: "body",
                snippet: "excerpt",
                lang: "en",
            };
            index.add(&page).unwrap();
            let fingerprint = input_fingerprint(&embedding_input(title, page.snippet, page.body));
            let vector = if i < 100 { [1.0, 0.0] } else { [1.0, 1.0] };
            encoder.push(&url, fingerprint, &vector).unwrap();
        }
        encoder.save_atomic(dir.path()).unwrap();
        index.commit().unwrap();

        let search = |threshold| {
            index
                .search_hybrid_vector_with_threshold("needle", Some(&[1.0, 0.0]), 5, 0.8, threshold)
                .unwrap()
                .into_iter()
                .map(|hit| (hit.url, hit.score.to_bits(), hit.semantic.map(f32::to_bits)))
                .collect::<Vec<_>>()
        };
        let fresh = search(32);
        assert_eq!(fresh, search(usize::MAX));
        assert_eq!(fresh.len(), 5);
        assert_eq!(fresh[0].0, "https://example.test/000");

        // Leave two usable hits in the window so replaying it twice changes scores.
        for i in 0..98 {
            index
                .add(&Page {
                    url: &format!("https://example.test/{i:03}"),
                    title: "updated",
                    body: "body",
                    snippet: "changed",
                    lang: "en",
                })
                .unwrap();
        }
        index.commit().unwrap();
        let stale = search(32);
        assert_eq!(stale, search(usize::MAX));
        assert_eq!(stale.len(), 5);
        assert!(stale.iter().all(|hit| hit.2.is_some()));
        assert_eq!(stale[0].0, "https://example.test/101");
    }

    #[test]
    fn v3_round_trips_exact_path_and_signed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.rxv");
        assert!(VectorStore::open_path(&path).unwrap().is_none());
        let mut encoder = QuantizedVectorEncoder::new();
        let fingerprint = 0x0102_0304_0506_0708_u64;
        encoder.push("é", fingerprint, &[-3.0, 0.0]).unwrap();
        encoder.push("b", 42, &[0.0, 2.0]).unwrap();
        encoder.save_atomic_path(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let mut expected = b"RXV1".to_vec();
        for n in [3_u32, 2, 2, 2] {
            expected.extend_from_slice(&n.to_le_bytes());
        }
        expected.extend_from_slice("é".as_bytes());
        expected.extend_from_slice(&fingerprint.to_le_bytes());
        expected.extend_from_slice(&(1.0_f32 / 127.0).to_le_bytes());
        expected.extend_from_slice(&[129, 0]);
        assert!(bytes.starts_with(&expected));
        assert_eq!(
            bytes.len(),
            HEADER_BYTES + 2 * (16 + 2) + 3 + CHECKSUM_BYTES
        );

        let store = VectorStore::open_path(&path).unwrap().unwrap();
        assert!(store.is_quantized());
        assert_eq!((store.len(), store.dimension()), (2, 2));
        assert_eq!(store.fingerprint("é"), Some(Some(fingerprint)));
        let results = store.search(&[-8.0, 0.0], 2);
        assert_eq!(results[0].0, "é");
        assert!((results[0].1 - 1.0).abs() < 1e-6);
        assert_eq!(results[1], ("b".to_string(), 0.0));
        for query in [&[0.0, 0.0][..], &[1.0], &[f32::NAN, 1.0]] {
            assert!(store.search(query, 2).is_empty());
        }
        assert!(VectorStore::open(dir.path()).unwrap().is_none());
        VectorStore::save_atomic_quantized(dir.path(), &[]).unwrap();
        let empty = VectorStore::open(dir.path()).unwrap().unwrap();
        assert!(empty.is_quantized() && empty.is_empty());
        assert!(empty.search(&[], 1).is_empty());
    }

    #[test]
    fn v3_rejects_corruption_even_with_a_recomputed_checksum() {
        let mut encoder = QuantizedVectorEncoder::new();
        encoder.push("a", 1, &[1.0]).unwrap();
        assert!(encoder.push("a", 2, &[1.0]).is_err());
        encoder.push("b", 2, &[1.0]).unwrap();
        let mut bytes = encoder.finish().unwrap();
        let end = bytes.len() - CHECKSUM_BYTES;
        bytes[end - 1] ^= 1;
        assert_eq!(
            VectorStore::decode(&bytes).unwrap_err(),
            "checksum mismatch"
        );
        bytes[end - 1] ^= 1;
        let reject = |content: &[u8], reason: &str| {
            let mut sealed = content.to_vec();
            sealed.extend_from_slice(&Sha256::digest(content));
            let error = VectorStore::decode(&sealed).unwrap_err();
            assert!(error.contains(reason), "{error}");
        };
        let content = &bytes[..end];
        for scale in [0.0, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut invalid = content.to_vec();
            let offset = HEADER_BYTES + 4 + 1 + 8;
            invalid[offset..offset + 4].copy_from_slice(&scale.to_le_bytes());
            reject(&invalid, "scale");
        }
        let mut duplicate = content.to_vec();
        duplicate[HEADER_BYTES + 18 + 4] = b'a';
        reject(&duplicate, "duplicate");
        for len in HEADER_BYTES..end {
            reject(&content[..len], "truncated");
        }
        let mut trailing = content.to_vec();
        trailing.push(0);
        reject(&trailing, "trailing");
    }

    #[test]
    fn v3_encoder_checks_inputs_and_exact_byte_budget() {
        let mut encoder = QuantizedVectorEncoder::new();
        for values in [&[][..], &[0.0], &[1.0, f32::NAN], &[f32::INFINITY]] {
            assert!(quantize_unit_f32(values).is_none());
            assert!(encoder.push("a", 1, values).is_err());
        }
        let total = VECTOR_FILE_BASE_BYTES + 16 + 1 + 3;
        let v = [-1.0, 0.0, 1.0];
        assert!(encoder.0.push_within_limit("a", 1, &v, total - 1).is_err());
        encoder.0.push_within_limit("a", 1, &v, total).unwrap();
        assert!(encoder.push("b", 2, &[1.0]).is_err());
        assert_eq!(encoder.finish().unwrap().len() as u64, total);
        assert_eq!(quantize_unit_f32(&v).unwrap().0, [-127, 0, 127]);
    }

    #[test]
    fn v3_rejects_zero_rows_and_inflated_scales_and_reuses_raw_rows() {
        let mut encoder = QuantizedVectorEncoder::new();
        encoder.push("a", 7, &[3.0, 4.0]).unwrap();
        let bytes = encoder.finish().unwrap();
        let content = &bytes[..bytes.len() - CHECKSUM_BYTES];
        let reseal = |content: &[u8]| {
            let mut sealed = content.to_vec();
            sealed.extend_from_slice(&Sha256::digest(content));
            sealed
        };
        // An all-zero row fails the norm check even with a fresh checksum.
        let row = HEADER_BYTES + 4 + 1 + 8 + 4;
        let mut zeroed = content.to_vec();
        zeroed[row..row + 2].fill(0);
        let error = VectorStore::decode(&reseal(&zeroed)).unwrap_err();
        assert!(error.contains("unit L2 norm"), "{error}");
        // A scale above 1.05 / 127.0 cannot represent a unit vector.
        let scale = HEADER_BYTES + 4 + 1 + 8;
        let mut inflated = content.to_vec();
        inflated[scale..scale + 4].copy_from_slice(&(1.05_f32 / 127.0 * 2.0).to_le_bytes());
        let error = VectorStore::decode(&reseal(&inflated)).unwrap_err();
        assert!(error.contains("scale"), "{error}");

        let dir = tempfile::tempdir().unwrap();
        let mut stored = QuantizedVectorEncoder::new();
        stored.push("a", 7, &[3.0, 4.0]).unwrap();
        stored.save_atomic(dir.path()).unwrap();
        let store = VectorStore::open(dir.path()).unwrap().unwrap();
        assert!(store.f32_vector("a").is_none());
        let (scale, row) = store.quantized_vector("a").unwrap();
        assert!(store.quantized_vector("missing").is_none());
        let mut reused = QuantizedVectorEncoder::new();
        reused.push_raw_quantized("a", 7, scale, row).unwrap();
        assert!(reused.push_raw_quantized("a", 7, scale, row).is_err());
        assert!(reused.push_raw_quantized("b", 8, scale, &row[..1]).is_err());
        assert!(
            reused
                .push_raw_quantized("b", 8, 1.05_f32 / 127.0 * 2.0, row)
                .is_err()
        );
        reused.save_atomic(dir.path()).unwrap();
        assert_eq!(VectorStore::open(dir.path()).unwrap().unwrap(), store);
    }

    #[test]
    fn v3_search_and_ranked_break_ties_across_score_batches() {
        let mut encoder = QuantizedVectorEncoder::new();
        for i in (0..4099).rev() {
            encoder.push(&format!("url{i:04}"), i, &[1.0]).unwrap();
        }
        let store = VectorStore::decode(&encoder.finish().unwrap()).unwrap();
        let top = store.search(&[1.0], 5);
        assert_eq!(top.len(), 5);
        assert!(
            top.iter()
                .enumerate()
                .all(|(i, (url, _))| *url == format!("url{i:04}"))
        );
        let mut ranked = store.ranked(&[1.0], 1);
        for (url, score) in top {
            assert_eq!(ranked.next(), Some((url.as_str(), score)));
        }
        assert_eq!(ranked.count(), 4094);
    }

    #[test]
    fn v3_preserves_top_five_and_cosine_accuracy_on_random_384d_rows() {
        for mut seed in [0x1234_5678_u32, 0x9abc_def0, 0xdead_beef] {
            let mut random_vector = || -> Vec<f32> {
                (0..384)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        seed as f32 / u32::MAX as f32 * 2.0 - 1.0
                    })
                    .collect()
            };
            let query = random_vector();
            let mut v2 = VectorEncoder::new();
            let mut v3 = QuantizedVectorEncoder::new();
            for i in 0..64 {
                let url = format!("url{i}");
                let vector = random_vector();
                v2.push(&url, i, &vector).unwrap();
                v3.push(&url, i, &vector).unwrap();
            }
            let exact = VectorStore::decode(&v2.finish().unwrap()).unwrap();
            let quantized = VectorStore::decode(&v3.finish().unwrap()).unwrap();
            assert!(!exact.is_quantized());
            let top = |store: &VectorStore| {
                store
                    .search(&query, 5)
                    .into_iter()
                    .map(|(url, _)| url)
                    .collect::<Vec<_>>()
            };
            assert_eq!(top(&quantized), top(&exact));
            let reference: HashMap<_, _> = exact.search(&query, 64).into_iter().collect();
            let hits = quantized.search(&query, 64);
            assert_eq!(hits.len(), 64);
            for (url, score) in hits {
                assert!((score - reference[&url]).abs() < 0.015, "{url}");
            }
        }
    }

    #[test]
    fn decoder_rejects_duplicate_urls_and_invalid_unit_norms() {
        let valid =
            VectorStore::encode(&[("a".into(), vec![1.0]), ("b".into(), vec![1.0])]).unwrap();
        for (offset, replacement) in [
            (HEADER_BYTES + 9 + 4, vec![b'a']),
            (HEADER_BYTES + 5, 0.0_f32.to_le_bytes().to_vec()),
            (HEADER_BYTES + 5, f32::MAX.to_le_bytes().to_vec()),
            (HEADER_BYTES + 5, f32::NAN.to_le_bytes().to_vec()),
        ] {
            let mut bytes = valid.clone();
            bytes[offset..offset + replacement.len()].copy_from_slice(&replacement);
            let checksum_start = bytes.len() - CHECKSUM_BYTES;
            let checksum = Sha256::digest(&bytes[..checksum_start]);
            bytes[checksum_start..].copy_from_slice(&checksum);
            assert!(VectorStore::decode(&bytes).is_err());
        }
    }

    fn entries() -> Vec<(String, Vec<f32>)> {
        vec![
            ("https://a.example/".to_string(), vec![3.0, 4.0, 0.0]),
            ("https://b.example/".to_string(), vec![0.0, 0.0, 2.0]),
        ]
    }

    #[test]
    fn a_valid_checksum_does_not_excuse_a_malformed_file() {
        let reseal = |content: &[u8]| {
            let mut bytes = content.to_vec();
            bytes.extend_from_slice(&Sha256::digest(content));
            bytes
        };
        let encoded = VectorStore::encode(&entries()).unwrap();
        let content = &encoded[..encoded.len() - CHECKSUM_BYTES];
        assert!(VectorStore::decode(&reseal(content)).is_ok());
        for end in HEADER_BYTES..content.len() {
            assert!(VectorStore::decode(&reseal(&content[..end])).is_err());
        }
        for (offset, value) in [(4, 2_u32), (8, u32::MAX), (8, 0), (12, u32::MAX), (12, 1)] {
            let mut forged = content.to_vec();
            forged[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(VectorStore::decode(&reseal(&forged)).is_err());
        }
    }

    #[test]
    fn ranked_matches_full_sort_including_ties_and_skipped_candidates() {
        let scores = [0.5, f32::NAN, 0.5, -1.0, 0.0, f32::INFINITY, 1.0, 0.5, -0.5];
        for n in 0..=scores.len() {
            let store = VectorStore {
                dimension: 1,
                urls: (0..n).rev().map(|i| Arc::from(format!("url{i}"))).collect(),
                values: VectorValues::F32(scores[..n].to_vec()),
                ..Default::default()
            };
            let mut expected: Vec<_> = store
                .urls
                .iter()
                .zip(&scores[..n])
                .filter(|(_, score)| score.is_finite())
                .map(|(url, score)| (url.to_string(), *score))
                .collect();
            expected.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            for limit in [0, 1, 2, 3, n, n + 1, usize::MAX] {
                assert_eq!(
                    store.search(&[1.0], limit),
                    expected[..limit.min(expected.len())]
                );
                if limit > 0 {
                    assert!(
                        store
                            .ranked(&[1.0], limit)
                            .eq(expected.iter().map(|(url, score)| (url.as_str(), *score)))
                    );
                }
            }
            assert!(store.search(&[f32::NAN], n).is_empty());
        }
    }

    #[test]
    fn bounded_search_matches_ranked_with_ties_and_nonfinite_scores() {
        let n = 2051;
        let store = VectorStore {
            dimension: 1,
            urls: (0..n).rev().map(|i| Arc::from(format!("url{i}"))).collect(),
            values: VectorValues::F32(
                [0.5, f32::NAN, -1.0, f32::INFINITY, 0.0, 0.5]
                    .into_iter()
                    .cycle()
                    .take(n)
                    .collect(),
            ),
            ..Default::default()
        };
        for k in [1, 10, 200, 256, 257] {
            let expected: Vec<_> = store
                .ranked(&[1.0], k)
                .take(k)
                .map(|(url, score)| (url.to_owned(), score.to_bits()))
                .collect();
            let actual: Vec<_> = store
                .search(&[1.0], k)
                .into_iter()
                .map(|(url, score)| (url, score.to_bits()))
                .collect();
            assert_eq!(actual, expected);
        }
        for query in [&[0.0][..], &[f32::NAN], &[1.0, 2.0]] {
            assert!(store.search(query, 10).is_empty());
        }
    }

    #[test]
    fn parallel_topk_matches_single_threaded_exact_for_i8_and_f32() {
        const ROWS: usize = 17_000;
        const DIM: usize = 16;
        const {
            assert!(ROWS > PARALLEL_SCAN_THRESHOLD);
        }
        let mut seed = 0x5eed_c0de_u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32 * 2.0 - 1.0
        };
        // search re-normalizes its input; score against that exact vector.
        let raw: Vec<f32> = (0..DIM).map(|_| random()).collect();
        let input = normalized(&raw).expect("query has a direction");
        let query = normalized(&input).expect("query keeps its direction");
        // Twelve equal top-band rows sit across every shard boundary (score ~1.0);
        // eight second-band rows have separated cosine bands (0.85..0.50) so FMA
        // rounding never reorders the top-20 against scalar; the rest stay <= 0.
        let mut row_vector = |i: usize| -> Vec<f32> {
            if i % 1417 == 0 {
                return query.clone();
            }
            let values: Vec<f32> = (0..DIM).map(|_| random()).collect();
            let projection = dot(&values, &query);
            let orthogonal: Vec<f32> = values
                .iter()
                .zip(&query)
                .map(|(&value, &component)| value - projection * component)
                .collect();
            let ortho = normalized(&orthogonal).expect("fixture row has a direction");
            if let Some(band) = [100, 2500, 5000, 7500, 10000, 12500, 14500, 16500]
                .iter()
                .position(|&row| row == i)
            {
                let alpha = 0.85 - 0.05 * band as f32;
                let beta = (1.0 - alpha * alpha).sqrt();
                let mixed: Vec<f32> = query
                    .iter()
                    .zip(&ortho)
                    .map(|(&q, &o)| alpha * q + beta * o)
                    .collect();
                return normalized(&mixed).expect("mixed band vector has a direction");
            }
            // Keep background rows strictly negative along `query` so none enter top-20.
            let neg: Vec<f32> = ortho
                .iter()
                .zip(&query)
                .map(|(&o, &q)| 0.9 * o - 0.25 * q)
                .collect();
            normalized(&neg).expect("background row has a direction")
        };
        let mut f32_encoder = VectorEncoder::new();
        let mut i8_encoder = QuantizedVectorEncoder::new();
        for i in 0..ROWS {
            let url = format!("https://example.test/{i:05}");
            let vector = row_vector(i);
            f32_encoder.push(&url, i as u64, &vector).unwrap();
            i8_encoder.push(&url, i as u64, &vector).unwrap();
        }
        let stores = [
            VectorStore::decode(&f32_encoder.finish().unwrap()).unwrap(),
            VectorStore::decode(&i8_encoder.finish().unwrap()).unwrap(),
        ];
        assert_eq!(stores[0].len(), ROWS);
        // Independent scalar reference (shares no SIMD/batch helper with `search`).
        let scalar_reference = |store: &VectorStore| -> Vec<(String, f32)> {
            let mut hits: Vec<(String, f32)> = match &store.values {
                VectorValues::F32(rows) => rows
                    .chunks_exact(store.dimension)
                    .zip(&store.urls)
                    .map(|(row, url)| {
                        let score: f32 = row.iter().zip(&query).map(|(a, b)| a * b).sum();
                        (url.to_string(), score)
                    })
                    .collect(),
                VectorValues::I8 { rows, scales } => {
                    let (query_i8, query_scale) = quantize_unit_f32(&query).unwrap();
                    rows.chunks_exact(store.dimension)
                        .zip(scales)
                        .zip(&store.urls)
                        .map(|((row, &scale), url)| {
                            let acc: i32 = row
                                .iter()
                                .zip(&query_i8)
                                .map(|(&a, &b)| i32::from(a) * i32::from(b))
                                .sum();
                            (url.to_string(), acc as f32 * (scale * query_scale))
                        })
                        .collect()
                }
            };
            hits.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            hits.truncate(20);
            hits
        };
        for store in &stores {
            let expected = scalar_reference(store);
            let actual = store.search(&input, 20);
            let forced_1t: Vec<(String, f32)> = store
                .scan_topk_with_threads(&query, 20, 1, &|_| true)
                .into_sorted_vec()
                .into_iter()
                .map(|Reverse(hit)| (hit.url.to_string(), hit.score))
                .collect();
            let forced_4t: Vec<(String, f32)> = store
                .scan_topk_with_threads(&query, 20, 4, &|_| true)
                .into_sorted_vec()
                .into_iter()
                .map(|Reverse(hit)| (hit.url.to_string(), hit.score))
                .collect();
            assert_eq!(actual.len(), 20);
            // 1-thread and 4-thread scans must agree bit-for-bit on URLs and scores.
            assert_eq!(forced_1t.len(), forced_4t.len());
            for (t1, t4) in forced_1t.iter().zip(&forced_4t) {
                assert_eq!(t1.0, t4.0);
                assert_eq!(t1.1.to_bits(), t4.1.to_bits());
            }
            assert_eq!(actual, forced_4t);
            for (got, want) in actual.iter().zip(&expected) {
                assert_eq!(got.0, want.0);
                if store.is_quantized() {
                    assert_eq!(got.1.to_bits(), want.1.to_bits());
                } else {
                    assert!((got.1 - want.1).abs() < 1e-5, "{got:?} vs {want:?}");
                }
            }
            let mut distinct: Vec<_> = actual.iter().map(|(_, score)| score.to_bits()).collect();
            distinct.sort_unstable();
            distinct.dedup();
            assert!(distinct.len() < 20, "fixture must tie inside the top-k");
        }
    }

    #[test]
    fn filtered_search_matches_unfiltered_scan_bit_for_bit() {
        fn keep(url: &str) -> bool {
            url.starts_with("https://keep")
        }
        let mut seed = 0xa11c_e5e5_u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32 * 2.0 - 1.0
        };
        const DIM: usize = 8;
        let mut f32_encoder = VectorEncoder::new();
        let mut i8_encoder = QuantizedVectorEncoder::new();
        for i in 0..600 {
            // Scattered matches and repeated rows exercise ties and both paths.
            let host = if i % 3 == 1 { "keep" } else { "skip" };
            let url = format!("https://{host}{i:03}.test/page");
            let vector = if i % 7 == 0 {
                vec![1.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
            } else {
                (0..DIM).map(|_| random()).collect()
            };
            f32_encoder.push(&url, i, &vector).unwrap();
            i8_encoder.push(&url, i, &vector).unwrap();
        }
        let raw: Vec<f32> = (0..DIM).map(|_| random()).collect();
        let mut stores = vec![
            VectorStore::decode(&f32_encoder.finish().unwrap()).unwrap(),
            VectorStore::decode(&i8_encoder.finish().unwrap()).unwrap(),
        ];
        // A struct-literal store adds kept non-finite scores both paths must drop.
        let n = 300;
        stores.push(VectorStore {
            dimension: 1,
            urls: (0..n)
                .map(|i| {
                    let host = if i % 2 == 1 { "keep" } else { "skip" };
                    Arc::from(format!("https://{host}{i:03}.test/"))
                })
                .collect(),
            values: VectorValues::F32(
                [0.5, f32::NAN, -1.0, f32::INFINITY, 0.0, 0.5]
                    .into_iter()
                    .cycle()
                    .take(n)
                    .collect(),
            ),
            ..Default::default()
        });
        for store in &stores {
            let input: &[f32] = if store.dimension() == DIM {
                &raw
            } else {
                &[1.0]
            };
            let reference: Vec<(String, u32)> = store
                .search(input, store.len())
                .into_iter()
                .filter(|(url, _)| keep(url))
                .map(|(url, score)| (url, score.to_bits()))
                .collect();
            assert!(!reference.is_empty());
            for top_k in [1, 2, 3, 10, 37, 38, 74, 75, 100, 256, 257, usize::MAX] {
                let expected: Vec<(String, u32)> = reference.iter().take(top_k).cloned().collect();
                let actual: Vec<(String, u32)> = store
                    .search_filtered(input, top_k, keep)
                    .into_iter()
                    .map(|(url, score)| (url, score.to_bits()))
                    .collect();
                assert_eq!(actual, expected, "top_k={top_k}");
            }
        }
    }

    #[test]
    fn filtered_search_recovers_matches_dominated_by_excluded_urls() {
        const DIM: usize = 8;
        let query = vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let mut f32_encoder = VectorEncoder::new();
        let mut i8_encoder = QuantizedVectorEncoder::new();
        for i in 0..60 {
            // The 50 excluded rows match the query exactly and would monopolize
            // any unfiltered top-k; accepted rows sit in distinct lower bands.
            let host = if i < 50 { "top" } else { "keep" };
            let url = format!("https://{host}{i:02}.test/");
            let vector = if i < 50 {
                query.clone()
            } else {
                let alpha = 0.9 - 0.09 * (i - 50) as f32;
                let mut vector = vec![0.0; DIM];
                vector[0] = alpha;
                vector[1] = (1.0 - alpha * alpha).sqrt();
                vector
            };
            f32_encoder.push(&url, i, &vector).unwrap();
            i8_encoder.push(&url, i, &vector).unwrap();
        }
        let stores = [
            VectorStore::decode(&f32_encoder.finish().unwrap()).unwrap(),
            VectorStore::decode(&i8_encoder.finish().unwrap()).unwrap(),
        ];
        let keep = |url: &str| url.contains("keep");
        for store in &stores {
            // top_k=5 uses the bounded-heap scan (5 * 8 < 60).
            let top: Vec<String> = store
                .search_filtered(&query, 5, keep)
                .into_iter()
                .map(|(url, _)| url)
                .collect();
            assert_eq!(
                top,
                (0..5)
                    .map(|i| format!("https://keep{}.test/", 50 + i))
                    .collect::<Vec<_>>()
            );
            // top_k=100 exceeds the heap window and takes the ranked path.
            let all: Vec<String> = store
                .search_filtered(&query, 100, keep)
                .into_iter()
                .map(|(url, _)| url)
                .collect();
            assert_eq!(
                all,
                (0..10)
                    .map(|i| format!("https://keep{}.test/", 50 + i))
                    .collect::<Vec<_>>()
            );
            if !store.is_quantized() {
                let scores: Vec<f32> = store
                    .search_filtered(&query, 5, keep)
                    .into_iter()
                    .map(|(_, score)| score)
                    .collect();
                for (ordinal, &score) in scores.iter().enumerate() {
                    let alpha = 0.9 - 0.09 * ordinal as f32;
                    assert!((score - alpha).abs() < 1e-6, "{score} vs {alpha}");
                }
            }
        }
    }

    #[test]
    fn filtered_parallel_scan_matches_single_threaded_bit_for_bit() {
        const ROWS: usize = 17_000;
        const DIM: usize = 8;
        const {
            assert!(ROWS > PARALLEL_SCAN_THRESHOLD);
        }
        let mut seed = 0x7eed_1e55_u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32 * 2.0 - 1.0
        };
        let raw: Vec<f32> = (0..DIM).map(|_| random()).collect();
        let input = normalized(&raw).expect("query has a direction");
        let query = normalized(&input).expect("query keeps its direction");
        let mut f32_encoder = VectorEncoder::new();
        let mut i8_encoder = QuantizedVectorEncoder::new();
        for i in 0..ROWS {
            // Sixteen accepted rows in distinct bands span every shard.
            let matching = i % 1133 == 0;
            let host = if matching { "keep" } else { "row" };
            let url = format!("https://{host}{i:05}.test/");
            let vector = if matching {
                let alpha = 0.95 - 0.06 * (i / 1133) as f32;
                let mut vector = vec![0.0; DIM];
                vector[0] = alpha;
                vector[1] = (1.0 - alpha * alpha).sqrt();
                vector
            } else {
                (0..DIM).map(|_| random()).collect()
            };
            f32_encoder.push(&url, i as u64, &vector).unwrap();
            i8_encoder.push(&url, i as u64, &vector).unwrap();
        }
        let stores = [
            VectorStore::decode(&f32_encoder.finish().unwrap()).unwrap(),
            VectorStore::decode(&i8_encoder.finish().unwrap()).unwrap(),
        ];
        // Four threads split the range into chunks of `chunk` rows.
        let chunk = ROWS.div_ceil(4);
        let expected_matches = (0..ROWS).filter(|i| i % 1133 == 0).count();
        let shards: HashSet<usize> = (0..ROWS)
            .filter(|i| i % 1133 == 0)
            .map(|i| i / chunk)
            .collect();
        assert_eq!(shards.len(), 4);
        let keep = |url: &str| url.starts_with("https://keep");
        for store in &stores {
            let scan = |threads: usize, top_k: usize| -> Vec<(String, u32)> {
                store
                    .scan_topk_with_threads(&query, top_k, threads, &keep)
                    .into_sorted_vec()
                    .into_iter()
                    .map(|Reverse(hit)| (hit.url.to_string(), hit.score.to_bits()))
                    .collect()
            };
            for top_k in [5, 15, 256] {
                let expected = scan(1, top_k);
                assert_eq!(expected.len(), top_k.min(expected_matches));
                assert_eq!(scan(4, top_k), expected, "top_k={top_k}");
                let actual: Vec<(String, u32)> = store
                    .search_filtered(&input, top_k, keep)
                    .into_iter()
                    .map(|(url, score)| (url, score.to_bits()))
                    .collect();
                assert_eq!(actual, expected, "top_k={top_k}");
            }
        }
    }

    #[test]
    fn filtered_search_returns_nothing_without_matches_or_valid_queries() {
        let mut encoder = QuantizedVectorEncoder::new();
        for i in 0..60 {
            encoder
                .push(&format!("https://skip{i:02}.test/"), i, &[1.0, 0.0])
                .unwrap();
        }
        let store = VectorStore::decode(&encoder.finish().unwrap()).unwrap();
        let nothing = |_: &str| false;
        for top_k in [0, 1, 5, 60, usize::MAX] {
            assert!(
                store
                    .search_filtered(&[1.0, 0.0], top_k, nothing)
                    .is_empty()
            );
        }
        let all = |_: &str| true;
        assert!(store.search_filtered(&[1.0, 0.0], 0, all).is_empty());
        assert!(store.search_filtered(&[1.0], 1, all).is_empty());
        assert!(store.search_filtered(&[0.0, 0.0], 1, all).is_empty());
        assert!(store.search_filtered(&[f32::NAN, 0.0], 1, all).is_empty());
        assert!(
            VectorStore::default()
                .search_filtered(&[1.0, 0.0], 5, all)
                .is_empty()
        );
        // An all-true predicate must reproduce the unfiltered search exactly.
        for top_k in [1, 5, 7, 60, 100] {
            assert_eq!(
                store.search_filtered(&[1.0, 0.0], top_k, all),
                store.search(&[1.0, 0.0], top_k),
                "top_k={top_k}"
            );
        }
    }

    #[test]
    fn ranked_breaks_ties_across_batches_for_wide_vectors() {
        let query = vec![1.0; 768];
        let vector = normalized(&query).unwrap();
        let store = VectorStore {
            dimension: query.len(),
            urls: vec!["c".into(), "a".into(), "b".into()],
            values: VectorValues::F32(vector.repeat(3)),
            ..Default::default()
        };
        assert!(
            store
                .ranked(&query, 1)
                .map(|(url, _)| url)
                .eq(["a", "b", "c"])
        );
    }

    #[test]
    fn unit_norm_matches_f64_at_both_boundaries() {
        for dimension in [1, 7, 8, 9, 31, 32, 33, 63, 768, MAX_DIMENSION] {
            for bound in [0.99_f32, 1.01] {
                let component = bound / (dimension as f32).sqrt();
                for value in [component.next_down(), component, component.next_up()] {
                    let vector = vec![value; dimension];
                    assert_eq!(
                        has_unit_norm(&vector),
                        (0.99..=1.01).contains(&norm(&vector))
                    );
                }
            }
        }
    }

    #[test]
    fn dot_products_cover_every_component() {
        for length in [1, 7, 8, 9, 19] {
            let ones = vec![1.0; length];
            assert_eq!(dot(&ones, &ones), length as f32);
        }
    }

    #[test]
    fn dot_matches_scalar_for_exact_products() {
        for length in [0, 1, 7, 8, 9, 15, 16, 17, 127, 384, 768] {
            let a: Vec<f32> = (0..length)
                .map(|i| ((i % 13) as f32 - 6.0) * 0.25)
                .collect();
            let b: Vec<f32> = (0..length)
                .map(|i| ((i % 17) as f32 - 8.0) * 0.125)
                .collect();
            let got = dot(&a, &b);
            let want = dot_scalar(&a, &b);
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "len={length}: {got} != {want}"
            );
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn avx2_kernels_match_scalar_across_lengths() {
        if !is_x86_feature_detected!("avx2") {
            return;
        }
        let mut seed = 0x1234_5678_u32;
        let mut sample = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32 * 2.0 - 1.0
        };
        for length in (0..=200).chain(std::iter::repeat_n(768, 64)) {
            let a: Vec<_> = (0..length).map(|_| sample()).collect();
            let b: Vec<_> = (0..length).map(|_| sample()).collect();
            let expected = dot_scalar(&a, &b);
            // SAFETY: AVX2 was detected above.
            let exact = unsafe { dot_avx2(&a, &b) };
            assert_eq!(exact.to_bits(), expected.to_bits(), "len={length}");
            if is_x86_feature_detected!("fma") {
                // SAFETY: Both AVX2 and FMA were detected above.
                let (product, squared) = unsafe { (dot_avx2_fma(&a, &b), norm2_avx2_fma(&a)) };
                assert_eq!(dot(&a, &b).to_bits(), product.to_bits());
                assert_eq!(norm2(&a).to_bits(), squared.to_bits());
                for (got, want) in [(product, expected), (squared, dot_scalar(&a, &a))] {
                    assert!(
                        (got - want).abs() <= 1e-4_f32.max(1e-5 * want.abs()),
                        "len={length}: {got} != {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn unusable_vectors_are_rejected() {
        for vector in [vec![], vec![0.0, 0.0], vec![f32::NAN, 1.0]] {
            assert!(VectorStore::encode(&[("u".to_string(), vector)]).is_err());
        }
        let mut mixed = entries();
        mixed[1].1.pop();
        assert!(VectorStore::encode(&mixed).is_err());
        let mut duplicate = entries();
        duplicate[1].0 = duplicate[0].0.clone();
        assert!(VectorStore::encode(&duplicate).is_err());
    }

    #[test]
    fn encoder_checks_incremental_budgets_before_mutating_entries() {
        let url = "https://example.test/";
        let vector = [1.0];
        let entry = encoded_v2_entry_bytes(url, 1).unwrap() as usize;
        let total = (HEADER_BYTES + CHECKSUM_BYTES + entry) as u64;
        let mut encoder = VectorEncoder::new();
        let error = encoder
            .push_within_limit(url, 42, &vector, total - 1)
            .unwrap_err();
        assert!(error.contains("size limit"), "{error}");
        assert_eq!(encoder.count, 0);
        assert_eq!(encoder.bytes.len(), HEADER_BYTES);
        encoder.push_within_limit(url, 42, &vector, total).unwrap();
        let store = VectorStore::decode(&encoder.finish().unwrap()).unwrap();
        assert_eq!((store.len(), store.fingerprint(url)), (1, Some(Some(42))));

        let mut encoder = VectorEncoder::new();
        encoder.count = MAX_VECTORS;
        assert!(encoder.push(url, 42, &vector).is_err());
    }

    #[test]
    fn filtered_high_dim_mixed_batch_spans_compact_groups_and_evaluates_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        const DIM: usize = 768;
        const ROWS: usize = 200;
        let mut f32_enc = VectorEncoder::new();
        let mut i8_enc = QuantizedVectorEncoder::new();
        let mut query = vec![0.0_f32; DIM];
        query[0] = 1.0;
        for row in 0..ROWS {
            let keep = row % 2 == 0;
            let host = if keep { "keep" } else { "skip" };
            let mut vec = vec![0.0_f32; DIM];
            let alpha = 0.2 + 0.7 * (row as f32 / ROWS as f32);
            vec[0] = alpha;
            vec[1] = (1.0 - alpha * alpha).sqrt();
            let url = format!("https://{host}{row:03}.test/");
            f32_enc.push(&url, row as u64, &vec).unwrap();
            i8_enc.push(&url, row as u64, &vec).unwrap();
        }
        // `MAX_COMPACT_COMPONENTS / 768 == 85`, so 100 accepted rows span two compact groups.
        for store in [
            VectorStore::decode(&f32_enc.finish().unwrap()).unwrap(),
            VectorStore::decode(&i8_enc.finish().unwrap()).unwrap(),
        ] {
            let calls = AtomicUsize::new(0);
            let got = store.search_filtered(&query, 10, |url| {
                calls.fetch_add(1, Ordering::Relaxed);
                url.starts_with("https://keep")
            });
            assert_eq!(calls.load(Ordering::Relaxed), ROWS);
            let expected: Vec<(String, f32)> = store
                .search(&query, ROWS)
                .into_iter()
                .filter(|(url, _)| url.starts_with("https://keep"))
                .take(10)
                .collect();
            assert_eq!(got.len(), 10);
            for ((gu, gs), (eu, es)) in got.iter().zip(&expected) {
                assert_eq!(gu, eu);
                assert_eq!(gs.to_bits(), es.to_bits());
            }
        }
    }
}
