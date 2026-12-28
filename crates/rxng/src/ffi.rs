//! Safe Rust FFI bindings to the ASM + C11 native core (`rxng_native.h`, `guard_sqlite.h`, `http_multi.h`).

#![allow(dead_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReserveStatus {
    Ok = 0,
    Cooldown = 1,
    Busy = 2,
    Error = -1,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ReserveResult {
    pub status: ReserveStatus,
    pub wait_ms: u32,
    pub retry_after_ms: u32,
    pub identity: u32,
    pub busy_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpIdentity {
    Api = 0,
    Chrome = 1,
    Firefox = 2,
    Safari = 3,
}

impl HttpIdentity {
    pub fn from_u32(v: u32) -> Self {
        match v % 3 {
            0 => Self::Chrome,
            1 => Self::Firefox,
            _ => Self::Safari,
        }
    }

    pub fn to_guard_u32(self) -> u32 {
        match self {
            Self::Chrome | Self::Api => 0,
            Self::Firefox => 1,
            Self::Safari => 2,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpErr {
    Ok = 0,
    Timeout = 1,
    Cancelled = 2,
    TooLarge = 3,
    Network = 4,
    SsrfBlocked = 5,
    InvalidReq = 6,
}

#[repr(C)]
pub struct CHttpReq {
    pub tag: u32,
    pub url: *const c_char,
    pub method: *const c_char,
    pub post_body: *const c_char,
    pub post_body_len: usize,
    pub referer: *const c_char,
    pub accept_language: *const c_char,
    pub cookie: *const c_char,
    pub extra_headers: *const c_char,
    pub proxy_url: *const c_char,
    pub identity: HttpIdentity,
    pub timeout_ms: u32,
    pub max_body_bytes: u32,
    pub follow_redirects: u8,
    pub use_http2: u8,
}

#[repr(C)]
pub struct CHttpResp {
    pub tag: u32,
    pub err: HttpErr,
    pub status_code: i32,
    pub elapsed_ms: u32,
    pub retry_after_secs: u32,
    pub body: *mut u8,
    pub body_len: usize,
    pub effective_url: *mut c_char,
    pub location: *mut c_char,
    pub set_cookies: *mut c_char,
    pub error_detail: *mut c_char,
}

impl Default for CHttpResp {
    fn default() -> Self {
        Self {
            tag: 0,
            err: HttpErr::Network,
            status_code: 0,
            elapsed_ms: 0,
            retry_after_secs: 0,
            body: ptr::null_mut(),
            body_len: 0,
            effective_url: ptr::null_mut(),
            location: ptr::null_mut(),
            set_cookies: ptr::null_mut(),
            error_detail: ptr::null_mut(),
        }
    }
}

pub type OnDoneCb = extern "C" fn(*const CHttpResp, *mut c_void) -> i32;

unsafe extern "C" {
    fn c_cpu_has_avx2_fma() -> c_int;
    fn c_cpu_has_shani() -> c_int;

    fn rxng_ascii_lower(src: *const u8, dst: *mut u8, len: usize);
    fn rxng_collapse_ws(src: *const u8, len: usize, dst: *mut u8) -> usize;
    fn rxng_html_scan_structural(buf: *const u8, len: usize, pos: usize) -> usize;
    fn rxng_memmem_ci(
        hay: *const u8,
        hay_len: usize,
        needle_lower: *const u8,
        needle_len: usize,
    ) -> isize;
    fn rxng_url_hash64(data: *const u8, len: usize) -> u64;
    fn rxng_hash64_fast(data: *const u8, len: usize) -> u64;
    fn rxng_simhash_hamming_256(a: *const u64, b: *const u64) -> u32;
    fn rxng_jaccard_u64(a: *const u64, a_len: usize, b: *const u64, b_len: usize) -> f64;
    fn rxng_term_hits_mask(
        hay: *const u8,
        hay_len: usize,
        needles_lower: *const *const u8,
        needle_lens: *const usize,
        count: usize,
    ) -> u32;
    fn rxng_rrf_score_batch_f64(
        ranks: *const u32,
        weights: *const f64,
        mults: *const f64,
        k: f64,
        n: usize,
        out: *mut f64,
    );
    fn rxng_rank_fuse_batch_f64(
        base: *const f64,
        authority: *const f64,
        bonus: *const f64,
        decay: *const f64,
        n: usize,
        out: *mut f64,
    );

    fn rxng_decode_entities(src: *const u8, len: usize, dst: *mut u8, dst_cap: usize) -> usize;
    fn rxng_html_to_text(src: *const u8, len: usize, dst: *mut u8, dst_cap: usize) -> usize;
    fn rxng_is_safe_url(url: *const c_char, len: usize) -> c_int;
    fn rxng_url_normalize(
        raw: *const c_char,
        raw_len: usize,
        out_url: *mut c_char,
        url_cap: usize,
        out_url_len: *mut usize,
        out_dedup: *mut c_char,
        dedup_cap: usize,
        out_dedup_len: *mut usize,
        out_domain: *mut c_char,
        domain_cap: usize,
        out_domain_len: *mut usize,
        out_hash: *mut u64,
    ) -> c_int;
    fn rxng_date_normalize(
        raw: *const c_char,
        len: usize,
        now_sec: i64,
        out_iso: *mut c_char,
        out_iso_len: *mut usize,
    ) -> c_int;
    fn rxng_date_take_leading(
        snippet: *const c_char,
        len: usize,
        now_sec: i64,
        out_iso: *mut c_char,
        out_rest_offset: *mut usize,
    ) -> c_int;
    fn rxng_date_from_url(url: *const c_char, len: usize, out_iso: *mut c_char) -> c_int;
    fn rxng_sha256_pow_solve(
        prefix: *const u8,
        prefix_len: usize,
        difficulty: u32,
        start_nonce: u64,
        max_iters: u64,
        out_nonce: *mut u64,
        out_hex: *mut c_char,
    ) -> c_int;

    fn rxng_guard_open(db_path: *const c_char) -> *mut c_void;
    fn rxng_guard_close(g: *mut c_void);
    fn rxng_guard_reserve(
        g: *mut c_void,
        engine: *const c_char,
        min_spacing_ms: u32,
        window_secs: u32,
        window_max: u32,
        busy_window_secs: u32,
        max_wait_ms: u32,
    ) -> ReserveResult;
    fn rxng_guard_peek(
        g: *mut c_void,
        engine: *const c_char,
        busy_window_secs: u32,
    ) -> ReserveResult;
    fn rxng_guard_record_ok(g: *mut c_void, engine: *const c_char, identity: u32);
    fn rxng_guard_record_refusal(
        g: *mut c_void,
        engine: *const c_char,
        kind: c_int,
        retry_after_secs: u32,
    ) -> u32;
    fn rxng_guard_rotate_identity(
        g: *mut c_void,
        engine: *const c_char,
        refused_identity: u32,
    ) -> u32;
    fn rxng_guard_get_session(
        g: *mut c_void,
        engine: *const c_char,
        kind: *const c_char,
        out_buf: *mut c_char,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn rxng_guard_set_session(
        g: *mut c_void,
        engine: *const c_char,
        kind: *const c_char,
        value: *const c_char,
        value_len: usize,
        ttl_secs: u32,
    );
    fn rxng_guard_forget_session(g: *mut c_void, engine: *const c_char);
    fn rxng_guard_cache_get(
        g: *mut c_void,
        key: *const c_char,
        out_payload: *mut *mut u8,
        out_len: *mut usize,
    ) -> c_int;
    fn rxng_guard_cache_put(
        g: *mut c_void,
        key: *const c_char,
        payload: *const u8,
        payload_len: usize,
        ttl_secs: u32,
    );
    fn rxng_guard_relay_get(
        g: *mut c_void,
        key: *const c_char,
        out_url: *mut c_char,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn rxng_guard_relay_put(
        g: *mut c_void,
        key: *const c_char,
        url: *const c_char,
        url_len: usize,
        ttl_secs: u32,
    );
    fn rxng_guard_record_latency(g: *mut c_void, engine: *const c_char, elapsed_ms: u32);
    fn rxng_guard_get_latency(g: *mut c_void, engine: *const c_char) -> u32;
    fn rxng_guard_free(p: *mut c_void);

    fn rxng_http_pool_new(max_idle_handles: u32) -> *mut c_void;
    fn rxng_http_pool_free(pool: *mut c_void);
    fn rxng_http_exec_batch(
        pool: *mut c_void,
        reqs: *const CHttpReq,
        count: usize,
        batch_deadline_ms: u32,
        on_done: Option<OnDoneCb>,
        user_ctx: *mut c_void,
        out_resps: *mut CHttpResp,
    ) -> c_int;
    fn rxng_http_exec_one(
        pool: *mut c_void,
        req: *const CHttpReq,
        out_resp: *mut CHttpResp,
    ) -> c_int;
    fn rxng_http_resp_free(resp: *mut CHttpResp);
}

pub fn cpu_has_avx2_fma() -> bool {
    unsafe { c_cpu_has_avx2_fma() != 0 }
}

pub fn cpu_has_shani() -> bool {
    unsafe { c_cpu_has_shani() != 0 }
}

pub fn ascii_lower_str(input: &str) -> String {
    let mut buf = vec![0u8; input.len()];
    if !input.is_empty() {
        unsafe { rxng_ascii_lower(input.as_ptr(), buf.as_mut_ptr(), input.len()) };
    }
    // Lowercasing ASCII bytes preserves valid UTF-8 byte boundaries.
    unsafe { String::from_utf8_unchecked(buf) }
}

pub fn collapse_ws(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut buf = vec![0u8; input.len()];
    let n = unsafe { rxng_collapse_ws(input.as_ptr(), input.len(), buf.as_mut_ptr()) };
    buf.truncate(n);
    String::from_utf8_lossy(&buf).into_owned()
}

pub fn html_scan_structural(buf: &[u8], pos: usize) -> usize {
    if pos >= buf.len() {
        return buf.len();
    }
    unsafe { rxng_html_scan_structural(buf.as_ptr(), buf.len(), pos) }
}

pub fn memmem_ci(hay: &[u8], needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() {
        return Some(0);
    }
    if needle_lower.len() > hay.len() {
        return None;
    }
    let idx = unsafe {
        rxng_memmem_ci(
            hay.as_ptr(),
            hay.len(),
            needle_lower.as_ptr(),
            needle_lower.len(),
        )
    };
    (idx >= 0).then_some(idx as usize)
}

pub fn contains_ci(hay: &str, needle_lower: &str) -> bool {
    memmem_ci(hay.as_bytes(), needle_lower.as_bytes()).is_some()
}

pub fn matches_query_term(query: &str, term_lower: &str) -> bool {
    if term_lower.is_empty() {
        return false;
    }
    if !term_lower.is_ascii() {
        return contains_ci(query, term_lower);
    }
    let bytes = query.as_bytes();
    let mut offset = 0;
    while let Some(pos) = memmem_ci(&bytes[offset..], term_lower.as_bytes()) {
        let start = offset + pos;
        let end = start + term_lower.len();
        if (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
            && !bytes.get(end).is_some_and(u8::is_ascii_alphanumeric)
        {
            return true;
        }
        offset = start + 1;
    }
    false
}

pub fn url_hash64(data: &[u8]) -> u64 {
    unsafe { rxng_url_hash64(data.as_ptr(), data.len()) }
}

pub fn hash64_fast(data: &[u8]) -> u64 {
    unsafe { rxng_hash64_fast(data.as_ptr(), data.len()) }
}

/// Returns the Hamming distance between two 256-bit SimHash signatures.
pub fn simhash_hamming_256(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    unsafe { rxng_simhash_hamming_256(a.as_ptr(), b.as_ptr()) }
}

pub fn jaccard_u64(a: &[u64], b: &[u64]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    unsafe { rxng_jaccard_u64(a.as_ptr(), a.len(), b.as_ptr(), b.len()) }
}

/// Returns a bitmask of up to 32 lowercase needles found in `hay`.
pub fn term_hits_mask(hay: &[u8], needles_lower: &[&[u8]]) -> u32 {
    let count = needles_lower.len().min(32);
    if count == 0 || hay.is_empty() {
        return 0;
    }
    let mut ptrs = [ptr::null::<u8>(); 32];
    let mut lens = [0usize; 32];
    for (i, n) in needles_lower.iter().take(count).enumerate() {
        ptrs[i] = n.as_ptr();
        lens[i] = n.len();
    }
    unsafe {
        rxng_term_hits_mask(
            hay.as_ptr(),
            hay.len(),
            ptrs.as_ptr(),
            lens.as_ptr(),
            count,
        )
    }
}

pub fn rank_fuse_batch(
    base: &[f64],
    authority: &[f64],
    bonus: &[f64],
    decay: &[f64],
    out: &mut [f64],
) {
    let n = base
        .len()
        .min(authority.len())
        .min(bonus.len())
        .min(decay.len())
        .min(out.len());
    if n == 0 {
        return;
    }
    unsafe {
        rxng_rank_fuse_batch_f64(
            base.as_ptr(),
            authority.as_ptr(),
            bonus.as_ptr(),
            decay.as_ptr(),
            n,
            out.as_mut_ptr(),
        );
    }
}

pub fn rrf_score_batch(ranks: &[u32], weights: &[f64], mults: &[f64], k: f64, out: &mut [f64]) {
    let n = ranks
        .len()
        .min(weights.len())
        .min(mults.len())
        .min(out.len());
    if n == 0 {
        return;
    }
    unsafe {
        rxng_rrf_score_batch_f64(
            ranks.as_ptr(),
            weights.as_ptr(),
            mults.as_ptr(),
            k,
            n,
            out.as_mut_ptr(),
        );
    }
}

pub fn decode_entities(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let cap = input.len() + 16;
    let mut buf = vec![0u8; cap];
    let n = unsafe { rxng_decode_entities(input.as_ptr(), input.len(), buf.as_mut_ptr(), cap) };
    buf.truncate(n);
    String::from_utf8_lossy(&buf).into_owned()
}

pub fn html_to_text(html: &str, max_bytes: usize) -> String {
    if html.is_empty() || max_bytes == 0 {
        return String::new();
    }
    let cap = html.len().min(max_bytes) + 16;
    let mut buf = vec![0u8; cap];
    let n = unsafe { rxng_html_to_text(html.as_ptr(), html.len(), buf.as_mut_ptr(), cap) };
    buf.truncate(n.min(max_bytes));
    while !buf.is_empty() && std::str::from_utf8(&buf).is_err() {
        buf.pop();
    }
    String::from_utf8(buf).unwrap_or_default()
}

pub fn is_safe_url(url: &str) -> bool {
    if url.is_empty() {
        return false;
    }
    unsafe { rxng_is_safe_url(url.as_ptr() as *const c_char, url.len()) != 0 }
}

#[derive(Debug, Clone)]
pub struct NormalizedUrl {
    pub url: String,
    pub dedup_key: String,
    pub domain: String,
    pub hash: u64,
}

pub fn normalize_url(raw: &str) -> Option<NormalizedUrl> {
    if raw.is_empty() {
        return None;
    }
    let cap = raw.len().max(256) + 256;
    let mut url_buf = vec![0u8; cap];
    let mut dedup_buf = vec![0u8; cap];
    let mut dom_buf = vec![0u8; 256];
    let mut url_len = 0usize;
    let mut dedup_len = 0usize;
    let mut dom_len = 0usize;
    let mut hash = 0u64;
    let ok = unsafe {
        rxng_url_normalize(
            raw.as_ptr() as *const c_char,
            raw.len(),
            url_buf.as_mut_ptr() as *mut c_char,
            cap,
            &mut url_len,
            dedup_buf.as_mut_ptr() as *mut c_char,
            cap,
            &mut dedup_len,
            dom_buf.as_mut_ptr() as *mut c_char,
            256,
            &mut dom_len,
            &mut hash,
        )
    };
    if ok == 0 {
        return None;
    }
    url_buf.truncate(url_len);
    dedup_buf.truncate(dedup_len);
    dom_buf.truncate(dom_len);
    Some(NormalizedUrl {
        url: String::from_utf8_lossy(&url_buf).into_owned(),
        dedup_key: String::from_utf8_lossy(&dedup_buf).into_owned(),
        domain: String::from_utf8_lossy(&dom_buf).into_owned(),
        hash,
    })
}

pub fn date_normalize(raw: &str, now_sec: i64) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let mut out = [0u8; 32];
    let mut out_len = 0usize;
    let ok = unsafe {
        rxng_date_normalize(
            raw.as_ptr() as *const c_char,
            raw.len(),
            now_sec,
            out.as_mut_ptr() as *mut c_char,
            &mut out_len,
        )
    };
    if ok == 0 || out_len == 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&out[..out_len.min(31)]).into_owned())
}

pub fn date_take_leading(snippet: &str, now_sec: i64) -> Option<(String, usize)> {
    if snippet.is_empty() {
        return None;
    }
    let mut out = [0u8; 16];
    let mut rest_off = 0usize;
    let ok = unsafe {
        rxng_date_take_leading(
            snippet.as_ptr() as *const c_char,
            snippet.len(),
            now_sec,
            out.as_mut_ptr() as *mut c_char,
            &mut rest_off,
        )
    };
    if ok == 0 {
        return None;
    }
    let nul = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    let iso = String::from_utf8_lossy(&out[..nul]).into_owned();
    let off = rest_off.min(snippet.len());
    if !snippet.is_char_boundary(off) {
        return None;
    }
    Some((iso, off))
}

pub fn date_from_url(url: &str) -> Option<String> {
    if url.is_empty() {
        return None;
    }
    let mut out = [0u8; 16];
    let ok = unsafe {
        rxng_date_from_url(
            url.as_ptr() as *const c_char,
            url.len(),
            out.as_mut_ptr() as *mut c_char,
        )
    };
    if ok == 0 {
        return None;
    }
    let nul = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    Some(String::from_utf8_lossy(&out[..nul]).into_owned())
}

pub fn solve_sha256_pow(
    prefix: &[u8],
    difficulty: u32,
    start_nonce: u64,
    max_iters: u64,
) -> Option<(u64, String)> {
    let mut nonce = 0u64;
    let mut hex = [0u8; 65];
    let ok = unsafe {
        rxng_sha256_pow_solve(
            prefix.as_ptr(),
            prefix.len(),
            difficulty,
            start_nonce,
            max_iters,
            &mut nonce,
            hex.as_mut_ptr() as *mut c_char,
        )
    };
    if ok != 1 {
        return None;
    }
    let nul = hex.iter().position(|&b| b == 0).unwrap_or(64);
    Some((nonce, String::from_utf8_lossy(&hex[..nul]).into_owned()))
}

pub struct GuardDb {
    ptr: *mut c_void,
}

// GuardDb serializes all SQLite calls through an internal pthread_mutex_t.
unsafe impl Send for GuardDb {}
unsafe impl Sync for GuardDb {}

impl GuardDb {
    pub fn open(path: &str) -> Option<Self> {
        let c_path = CString::new(path).ok()?;
        let ptr = unsafe { rxng_guard_open(c_path.as_ptr()) };
        if ptr.is_null() {
            None
        } else {
            Some(Self { ptr })
        }
    }

    pub fn reserve(
        &self,
        engine: &str,
        min_spacing_ms: u32,
        window_secs: u32,
        window_max: u32,
        busy_window_secs: u32,
        max_wait_ms: u32,
    ) -> ReserveResult {
        let c_eng = CString::new(engine).unwrap_or_default();
        unsafe {
            rxng_guard_reserve(
                self.ptr,
                c_eng.as_ptr(),
                min_spacing_ms,
                window_secs,
                window_max,
                busy_window_secs,
                max_wait_ms,
            )
        }
    }

    pub fn peek(&self, engine: &str, busy_window_secs: u32) -> ReserveResult {
        let c_eng = CString::new(engine).unwrap_or_default();
        unsafe { rxng_guard_peek(self.ptr, c_eng.as_ptr(), busy_window_secs) }
    }

    pub fn record_ok(&self, engine: &str, identity: u32) {
        if let Ok(c_eng) = CString::new(engine) {
            unsafe { rxng_guard_record_ok(self.ptr, c_eng.as_ptr(), identity) };
        }
    }

    pub fn record_refusal(&self, engine: &str, kind: i32, retry_after_secs: u32) -> u32 {
        let Ok(c_eng) = CString::new(engine) else {
            return 60;
        };
        unsafe { rxng_guard_record_refusal(self.ptr, c_eng.as_ptr(), kind, retry_after_secs) }
    }

    pub fn rotate_identity(&self, engine: &str, refused_identity: u32) -> u32 {
        let Ok(c_eng) = CString::new(engine) else {
            return (refused_identity + 1) % 3;
        };
        unsafe { rxng_guard_rotate_identity(self.ptr, c_eng.as_ptr(), refused_identity) }
    }

    pub fn get_session(&self, engine: &str, kind: &str) -> Option<String> {
        let c_eng = CString::new(engine).ok()?;
        let c_kind = CString::new(kind).ok()?;
        let mut buf = vec![0u8; 8192];
        let mut out_len = 0usize;
        let ok = unsafe {
            rxng_guard_get_session(
                self.ptr,
                c_eng.as_ptr(),
                c_kind.as_ptr(),
                buf.as_mut_ptr() as *mut c_char,
                buf.len(),
                &mut out_len,
            )
        };
        if ok != 1 || out_len == 0 {
            return None;
        }
        buf.truncate(out_len.min(buf.len().saturating_sub(1)));
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    pub fn set_session(&self, engine: &str, kind: &str, val: &str, ttl_secs: u32) {
        if val.len() > i32::MAX as usize {
            return;
        }
        if let (Ok(c_eng), Ok(c_kind)) = (CString::new(engine), CString::new(kind)) {
            unsafe {
                rxng_guard_set_session(
                    self.ptr,
                    c_eng.as_ptr(),
                    c_kind.as_ptr(),
                    val.as_ptr() as *const c_char,
                    val.len(),
                    ttl_secs,
                );
            }
        }
    }

    pub fn forget_session(&self, engine: &str) {
        if let Ok(c_eng) = CString::new(engine) {
            unsafe { rxng_guard_forget_session(self.ptr, c_eng.as_ptr()) };
        }
    }

    pub fn cache_get(&self, key: &str) -> Option<Vec<u8>> {
        let c_key = CString::new(key).ok()?;
        let mut ptr_out: *mut u8 = ptr::null_mut();
        let mut len_out = 0usize;
        let ok = unsafe { rxng_guard_cache_get(self.ptr, c_key.as_ptr(), &mut ptr_out, &mut len_out) };
        if ok == 0 || ptr_out.is_null() {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr_out, len_out) };
        let v = slice.to_vec();
        unsafe { rxng_guard_free(ptr_out as *mut c_void) };
        Some(v)
    }

    pub fn cache_put(&self, key: &str, payload: &[u8], ttl_secs: u32) {
        if payload.len() > i32::MAX as usize {
            return;
        }
        if let Ok(c_key) = CString::new(key) {
            unsafe {
                rxng_guard_cache_put(
                    self.ptr,
                    c_key.as_ptr(),
                    payload.as_ptr(),
                    payload.len(),
                    ttl_secs,
                );
            }
        }
    }

    pub fn relay_get(&self, key: &str) -> Option<String> {
        let c_key = CString::new(key).ok()?;
        let mut buf = vec![0u8; 4096];
        let mut len_out = 0usize;
        let ok = unsafe {
            rxng_guard_relay_get(
                self.ptr,
                c_key.as_ptr(),
                buf.as_mut_ptr() as *mut c_char,
                buf.len(),
                &mut len_out,
            )
        };
        if ok != 1 || len_out == 0 {
            return None;
        }
        buf.truncate(len_out.min(buf.len().saturating_sub(1)));
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    pub fn relay_put(&self, key: &str, url: &str, ttl_secs: u32) {
        if url.len() > i32::MAX as usize {
            return;
        }
        if let Ok(c_key) = CString::new(key) {
            unsafe {
                rxng_guard_relay_put(
                    self.ptr,
                    c_key.as_ptr(),
                    url.as_ptr() as *const c_char,
                    url.len(),
                    ttl_secs,
                );
            }
        }
    }

    pub fn record_latency(&self, engine: &str, elapsed_ms: u32) {
        if let Ok(c_eng) = CString::new(engine) {
            unsafe { rxng_guard_record_latency(self.ptr, c_eng.as_ptr(), elapsed_ms) };
        }
    }

    pub fn get_latency(&self, engine: &str) -> u32 {
        let Ok(c_eng) = CString::new(engine) else {
            return 0;
        };
        unsafe { rxng_guard_get_latency(self.ptr, c_eng.as_ptr()) }
    }
}

impl Drop for GuardDb {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { rxng_guard_close(self.ptr) };
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpRequestSpec {
    pub tag: u32,
    pub url: String,
    pub method: Option<String>,
    pub post_body: Option<Vec<u8>>,
    pub referer: Option<String>,
    pub accept_language: Option<String>,
    pub cookie: Option<String>,
    pub extra_headers: Option<String>,
    pub proxy_url: Option<String>,
    pub identity: HttpIdentity,
    pub timeout_ms: u32,
    pub max_body_bytes: u32,
    pub follow_redirects: bool,
    pub use_http2: bool,
}

impl HttpRequestSpec {
    pub fn get(tag: u32, url: String) -> Self {
        Self {
            tag,
            url,
            method: None,
            post_body: None,
            referer: None,
            accept_language: None,
            cookie: None,
            extra_headers: None,
            proxy_url: None,
            identity: HttpIdentity::Api,
            timeout_ms: 8_000,
            max_body_bytes: 2 * 1024 * 1024,
            follow_redirects: true,
            use_http2: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub tag: u32,
    pub err: HttpErr,
    pub status_code: i32,
    pub elapsed_ms: u32,
    pub retry_after_secs: u32,
    pub body: Vec<u8>,
    pub effective_url: String,
    pub location: String,
    pub set_cookies: Vec<String>,
    pub error_detail: String,
}

pub fn resp_from_c(c: &CHttpResp) -> HttpResponse {
    let body = if !c.body.is_null() && c.body_len > 0 {
        unsafe { std::slice::from_raw_parts(c.body, c.body_len) }.to_vec()
    } else {
        Vec::new()
    };
    let read_cstr = |p: *const c_char| -> String {
        if p.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    };
    let cookies_raw = read_cstr(c.set_cookies);
    let set_cookies = cookies_raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    HttpResponse {
        tag: c.tag,
        err: c.err,
        status_code: c.status_code,
        elapsed_ms: c.elapsed_ms,
        retry_after_secs: c.retry_after_secs,
        body,
        effective_url: read_cstr(c.effective_url),
        location: read_cstr(c.location),
        set_cookies,
        error_detail: read_cstr(c.error_detail),
    }
}

struct OwnedCReq {
    url: CString,
    method: Option<CString>,
    referer: Option<CString>,
    accept_language: Option<CString>,
    cookie: Option<CString>,
    extra_headers: Option<CString>,
    proxy_url: Option<CString>,
    post_body: Option<Vec<u8>>,
    spec_tag: u32,
    identity: HttpIdentity,
    timeout_ms: u32,
    max_body_bytes: u32,
    follow_redirects: u8,
    use_http2: u8,
}

impl OwnedCReq {
    fn from_spec(s: &HttpRequestSpec) -> Self {
        let to_cs = |opt: &Option<String>| {
            opt.as_deref()
                .and_then(|v| CString::new(v.replace('\0', "")).ok())
        };
        Self {
            url: CString::new(s.url.replace('\0', "")).unwrap_or_default(),
            method: to_cs(&s.method),
            referer: to_cs(&s.referer),
            accept_language: to_cs(&s.accept_language),
            cookie: to_cs(&s.cookie),
            extra_headers: to_cs(&s.extra_headers),
            proxy_url: to_cs(&s.proxy_url),
            post_body: s.post_body.clone(),
            spec_tag: s.tag,
            identity: s.identity,
            timeout_ms: s.timeout_ms,
            max_body_bytes: s.max_body_bytes,
            follow_redirects: u8::from(s.follow_redirects),
            use_http2: u8::from(s.use_http2),
        }
    }

    fn as_c(&self) -> CHttpReq {
        let ptr_of = |opt: &Option<CString>| opt.as_ref().map_or(ptr::null(), |c| c.as_ptr());
        let (pb_ptr, pb_len) = match &self.post_body {
            Some(b) if !b.is_empty() => (b.as_ptr() as *const c_char, b.len()),
            _ => (ptr::null(), 0),
        };
        CHttpReq {
            tag: self.spec_tag,
            url: self.url.as_ptr(),
            method: ptr_of(&self.method),
            post_body: pb_ptr,
            post_body_len: pb_len,
            referer: ptr_of(&self.referer),
            accept_language: ptr_of(&self.accept_language),
            cookie: ptr_of(&self.cookie),
            extra_headers: ptr_of(&self.extra_headers),
            proxy_url: ptr_of(&self.proxy_url),
            identity: self.identity,
            timeout_ms: self.timeout_ms,
            max_body_bytes: self.max_body_bytes,
            follow_redirects: self.follow_redirects,
            use_http2: self.use_http2,
        }
    }
}

pub struct HttpPool {
    ptr: *mut c_void,
}

// HttpPool protects its internal handle pool and CURLSH share locks with pthread_mutex_t.
unsafe impl Send for HttpPool {}
unsafe impl Sync for HttpPool {}

impl HttpPool {
    pub fn try_new(max_idle: u32) -> Option<Self> {
        let ptr = unsafe { rxng_http_pool_new(max_idle) };
        (!ptr.is_null()).then_some(Self { ptr })
    }

    pub fn exec_one(&self, req: &HttpRequestSpec) -> HttpResponse {
        let owned = OwnedCReq::from_spec(req);
        let c_req = owned.as_c();
        let mut c_resp = CHttpResp::default();
        unsafe { rxng_http_exec_one(self.ptr, &c_req, &mut c_resp) };
        let resp = resp_from_c(&c_resp);
        unsafe { rxng_http_resp_free(&mut c_resp) };
        resp
    }

    pub fn exec_batch<F>(
        &self,
        reqs: &[HttpRequestSpec],
        batch_deadline_ms: u32,
        mut on_done: F,
    ) -> Vec<HttpResponse>
    where
        F: FnMut(&HttpResponse) -> i32,
    {
        if reqs.is_empty() {
            return Vec::new();
        }
        extern "C" fn trampoline<F: FnMut(&HttpResponse) -> i32>(
            c_resp: *const CHttpResp,
            ctx: *mut c_void,
        ) -> i32 {
            if c_resp.is_null() || ctx.is_null() {
                return -1;
            }
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let cb = unsafe { &mut *(ctx as *mut F) };
                let resp = resp_from_c(unsafe { &*c_resp });
                cb(&resp)
            }))
            .unwrap_or(-1)
        }

        let owned: Vec<OwnedCReq> = reqs.iter().map(OwnedCReq::from_spec).collect();
        let c_reqs: Vec<CHttpReq> = owned.iter().map(OwnedCReq::as_c).collect();
        let mut c_resps: Vec<CHttpResp> = (0..reqs.len()).map(|_| CHttpResp::default()).collect();
        unsafe {
            rxng_http_exec_batch(
                self.ptr,
                c_reqs.as_ptr(),
                c_reqs.len(),
                batch_deadline_ms,
                Some(trampoline::<F>),
                &mut on_done as *mut F as *mut c_void,
                c_resps.as_mut_ptr(),
            );
        }
        let mut out = Vec::with_capacity(c_resps.len());
        for c_resp in &mut c_resps {
            out.push(resp_from_c(c_resp));
            unsafe { rxng_http_resp_free(c_resp) };
        }
        out
    }
}

impl Drop for HttpPool {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { rxng_http_pool_free(self.ptr) };
        }
    }
}
