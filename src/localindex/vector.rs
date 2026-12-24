//! Optional embedding vectors kept next to a local index.
//!
//! Layout of the file, little-endian: magic, version, dimension and count,
//! then per entry the URL length, the URL, an optional input fingerprint
//! (version 2), and the normalized vector, followed by the SHA-256 of
//! everything before it.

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

/// Embedding vectors by page URL, normalized to unit length.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VectorStore {
    dimension: usize,
    urls: Vec<Arc<str>>,
    fingerprints: Vec<Option<u64>>,
    positions: HashMap<Arc<str>, usize>,
    values: Vec<f32>,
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
        let path = index_dir.join(VECTORS_FILE);
        let file = match open_regular(&path) {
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
        if size < HEADER_BYTES + CHECKSUM_BYTES || !header.starts_with(MAGIC) {
            return Err("not a vector file".to_string());
        }
        let mut rest = &header[MAGIC.len()..];
        let version = take_u32(&mut rest)?;
        if !(VERSION_V1..=VERSION_V2).contains(&version) {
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
        let entry_overhead = if version == VERSION_V2 { 12 } else { 4 };
        if count > (size - HEADER_BYTES - CHECKSUM_BYTES) / (entry_overhead + 4 * dimension) {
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
        let mut values = Vec::with_capacity(count * dimension);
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
            let fingerprint = (version == VERSION_V2)
                .then(|| take_u64(&mut rest))
                .transpose()?;
            urls.push(url);
            fingerprints.push(fingerprint);
            let start = values.len();
            let (components, _) = take(&mut rest, 4 * dimension)?.as_chunks();
            values.extend(components.iter().copied().map(f32::from_le_bytes));
            if !has_unit_norm(&values[start..]) {
                return Err("vector must have unit L2 norm".to_string());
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

    /// Returns the `top_k` most similar URLs with their cosine similarity.
    ///
    /// A query that is zero, not finite or of another dimension matches nothing.
    pub fn search(&self, query_vec: &[f32], top_k: usize) -> Vec<(String, f32)> {
        // Only plain search can discard the tail. Hybrid search may skip stale hits.
        if (1..=256).contains(&top_k) && top_k * 8 < self.len() {
            if query_vec.len() != self.dimension {
                return Vec::new();
            }
            let Some(query) = normalized(query_vec) else {
                return Vec::new();
            };
            let mut best = BinaryHeap::with_capacity(top_k);
            for (vector, url) in self.values.chunks_exact(self.dimension).zip(&self.urls) {
                let score = dot(vector, &query);
                if !score.is_finite() {
                    continue;
                }
                let candidate = Reverse(Scored { score, url });
                if best.len() < top_k {
                    best.push(candidate);
                } else if let Some(mut worst) = best.peek_mut()
                    && candidate < *worst
                {
                    *worst = candidate;
                }
            }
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

    /// Orders the best matches first and expands only if hybrid search skips stale hits.
    fn ranked(&self, query_vec: &[f32], limit: usize) -> impl Iterator<Item = (&str, f32)> {
        let mut scored = Vec::new();
        if limit > 0
            && !self.is_empty()
            && query_vec.len() == self.dimension
            && let Some(query) = normalized(query_vec)
        {
            scored.reserve(self.len());
            for (vector, url) in self.values.chunks_exact(self.dimension).zip(&self.urls) {
                let score = dot(vector, &query);
                if score.is_finite() {
                    scored.push(Scored { score, url });
                }
            }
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

/// Encoded byte length of one version-2 vector entry.
pub fn encoded_v2_entry_bytes(url: &str, dimension: usize) -> Result<u64, String> {
    super::check_url_size(url)?;
    if !(1..=MAX_DIMENSION).contains(&dimension) {
        return Err(format!("unsupported vector dimension {dimension}"));
    }
    let vector_bytes = dimension
        .checked_mul(4)
        .ok_or("vector file exceeds its size limit")?;
    Ok(4_u64
        .saturating_add(url.len() as u64)
        .saturating_add(8)
        .saturating_add(vector_bytes as u64))
}

/// Incremental version-2 vector encoder with its cumulative size checked first.
pub struct VectorEncoder {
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
        let mut bytes = Vec::with_capacity(HEADER_BYTES);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION_V2.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        Self {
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
        if self.count >= MAX_VECTORS {
            return Err("too many vectors".to_string());
        }
        if self.seen.contains(url) {
            return Err(format!("duplicate vector for {url}"));
        }
        let dimension = vector.len();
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
        let addition = encoded_v2_entry_bytes(url, dimension)?;
        let encoded_size = (self.bytes.len() as u64)
            .saturating_add(addition)
            .saturating_add(CHECKSUM_BYTES as u64);
        if encoded_size > max_bytes {
            return Err("vector file exceeds its size limit".to_string());
        }
        let vector =
            normalized(vector).ok_or_else(|| format!("vector for {url} is zero or not finite"))?;
        self.dimension.get_or_insert(dimension);
        self.count += 1;
        self.seen.insert(url.to_string());
        self.bytes
            .extend_from_slice(&(url.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(url.as_bytes());
        self.bytes.extend_from_slice(&fingerprint.to_le_bytes());
        for value in vector {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
        Ok(())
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
        // Only usable vectors take a rank, or stale ones would crowd them out.
        let mut rank = 0;
        for (url, similarity) in store.ranked(query_vec, candidates) {
            let mut validated_document = None;
            match store.fingerprint(url) {
                Some(Some(expected)) => {
                    // A rebuilt vector file can lag behind a document update.
                    let Some(document) = self.stored_document(url)? else {
                        continue;
                    };
                    if self.document_input_fingerprint(&document) != expected {
                        continue;
                    }
                    validated_document = Some(document);
                }
                Some(None) => {}
                None => continue,
            }
            let position = match positions.entry(url.to_string()) {
                Entry::Occupied(position) => *position.get(),
                Entry::Vacant(position) => {
                    // Vectors can outlive the page they were made for.
                    let document = match validated_document {
                        Some(document) => document,
                        None => {
                            let Some(document) = self.stored_document(position.key())? else {
                                continue;
                            };
                            document
                        }
                    };
                    let index = hits.len();
                    hits.push(self.hit(&document, 0.0));
                    position.insert(index);
                    index
                }
            };
            hits[position].score += contribution(alpha, rank);
            hits[position].semantic = Some(similarity);
            rank += 1;
            if rank == candidates {
                break;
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
                values: scores[..n].to_vec(),
                ..Default::default()
            };
            let mut expected: Vec<_> = store
                .urls
                .iter()
                .zip(&store.values)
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
            values: [0.5, f32::NAN, -1.0, f32::INFINITY, 0.0, 0.5]
                .into_iter()
                .cycle()
                .take(n)
                .collect(),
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
    fn ranked_breaks_ties_across_batches_for_wide_vectors() {
        let query = vec![1.0; 768];
        let vector = normalized(&query).unwrap();
        let store = VectorStore {
            dimension: query.len(),
            urls: vec!["c".into(), "a".into(), "b".into()],
            values: vector.repeat(3),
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
}
