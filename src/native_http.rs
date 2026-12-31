//! Safe wrapper over the C11 `curl_multi` client in `native/c/http_multi.c`.
//!
//! libcurl is loaded at run time, so [`NativeHttpPool::new`] fails cleanly on
//! hosts without it. Calls block; async callers must use `spawn_blocking`.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::time::Duration;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    #[repr(C)]
    pub(super) struct Pool {
        _opaque: [u8; 0],
    }

    #[repr(C)]
    pub(super) struct Request {
        pub(super) tag: u32,
        pub(super) url: *const c_char,
        pub(super) method: *const c_char,
        pub(super) post_body: *const c_char,
        pub(super) post_body_len: usize,
        pub(super) referer: *const c_char,
        pub(super) accept_language: *const c_char,
        pub(super) cookie: *const c_char,
        pub(super) extra_headers: *const c_char,
        pub(super) proxy_url: *const c_char,
        pub(super) identity: c_int,
        pub(super) timeout_ms: u32,
        pub(super) max_body_bytes: u32,
        pub(super) follow_redirects: u8,
        pub(super) use_http2: u8,
    }

    #[repr(C)]
    pub(super) struct Response {
        pub(super) tag: u32,
        pub(super) err: c_int,
        pub(super) status_code: i32,
        pub(super) elapsed_ms: u32,
        pub(super) retry_after_secs: u32,
        pub(super) body: *mut u8,
        pub(super) body_len: usize,
        pub(super) effective_url: *mut c_char,
        pub(super) location: *mut c_char,
        pub(super) set_cookies: *mut c_char,
        pub(super) error_detail: *mut c_char,
    }

    pub(super) type OnDone = unsafe extern "C" fn(*const Response, *mut c_void) -> i32;

    unsafe extern "C" {
        pub(super) fn rxng_http_pool_new(max_idle_handles: u32) -> *mut Pool;
        pub(super) fn rxng_http_pool_free(pool: *mut Pool);
        pub(super) fn rxng_http_exec_batch(
            pool: *mut Pool,
            reqs: *const Request,
            count: usize,
            batch_deadline_ms: u32,
            on_done: Option<OnDone>,
            user_ctx: *mut c_void,
            out_resps: *mut Response,
        ) -> c_int;
        pub(super) fn rxng_http_resp_free(resp: *mut Response);
    }
}

/// Request headers and TLS profile presented to the origin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NativeHttpIdentity {
    /// Identifiable rustxng User-Agent for public APIs.
    #[default]
    Api,
    Chrome,
    Firefox,
    Safari,
}

impl NativeHttpIdentity {
    fn raw(self) -> c_int {
        match self {
            Self::Api => 0,
            Self::Chrome => 1,
            Self::Firefox => 2,
            Self::Safari => 3,
        }
    }
}

/// Why a request or a whole batch failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeHttpErr {
    /// libcurl could not be loaded or the pool could not be allocated.
    Unavailable,
    Timeout,
    Cancelled,
    /// Response body or `Set-Cookie` headers exceeded their size limit.
    TooLarge,
    Network,
    SsrfBlocked,
    InvalidRequest,
    CallbackPanicked,
}

impl NativeHttpErr {
    fn from_raw(code: c_int) -> Option<Self> {
        match code {
            0 => None,
            1 => Some(Self::Timeout),
            2 => Some(Self::Cancelled),
            3 => Some(Self::TooLarge),
            5 => Some(Self::SsrfBlocked),
            6 => Some(Self::InvalidRequest),
            _ => Some(Self::Network),
        }
    }
}

impl fmt::Display for NativeHttpErr {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unavailable => "native HTTP client is unavailable",
            Self::Timeout => "request timed out",
            Self::Cancelled => "request was cancelled",
            Self::TooLarge => "response is too large",
            Self::Network => "network error",
            Self::SsrfBlocked => "request blocked by the SSRF guard",
            Self::InvalidRequest => "invalid request",
            Self::CallbackPanicked => "completion callback panicked",
        })
    }
}

impl std::error::Error for NativeHttpErr {}

/// One request in a batch.
#[derive(Debug, Clone)]
pub struct NativeHttpRequest {
    /// Caller identifier echoed in the response.
    pub tag: u32,
    pub url: String,
    /// `GET` when `None`; `POST` and `HEAD` are also accepted.
    pub method: Option<String>,
    pub post_body: Option<Vec<u8>>,
    pub referer: Option<String>,
    pub accept_language: Option<String>,
    pub cookie: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    pub proxy_url: Option<String>,
    pub identity: NativeHttpIdentity,
    /// Zero selects the 10 s default.
    pub timeout: Duration,
    /// Zero selects the 2 MiB default.
    pub max_body_bytes: u32,
    pub follow_redirects: bool,
    pub http2: bool,
}

impl NativeHttpRequest {
    pub fn new(tag: u32, url: impl Into<String>) -> Self {
        Self {
            tag,
            url: url.into(),
            method: None,
            post_body: None,
            referer: None,
            accept_language: None,
            cookie: None,
            extra_headers: Vec::new(),
            proxy_url: None,
            identity: NativeHttpIdentity::Api,
            timeout: DEFAULT_TIMEOUT,
            max_body_bytes: 0,
            follow_redirects: true,
            http2: true,
        }
    }
}

/// The owned result of one request.
#[derive(Debug, Clone)]
pub struct NativeHttpResponse {
    pub tag: u32,
    pub error: Option<NativeHttpErr>,
    pub error_detail: Option<String>,
    /// Zero on a transport error.
    pub status: u16,
    pub elapsed: Duration,
    pub retry_after: Option<Duration>,
    pub body: Vec<u8>,
    pub effective_url: Option<String>,
    pub location: Option<String>,
    /// Raw `Set-Cookie` header values from the final response origin.
    pub set_cookies: Vec<String>,
}

/// Borrowed view of a finished request, passed to the completion callback.
#[derive(Debug, Clone, Copy)]
pub struct NativeHttpDone<'a> {
    pub tag: u32,
    pub error: Option<NativeHttpErr>,
    pub status: u16,
    pub body: &'a [u8],
}

/// Strings that must outlive the FFI call which borrows them.
struct RequestStrings {
    url: CString,
    method: Option<CString>,
    referer: Option<CString>,
    accept_language: Option<CString>,
    cookie: Option<CString>,
    extra_headers: Option<CString>,
    proxy_url: Option<CString>,
}

fn c_string(value: &str) -> Result<CString, NativeHttpErr> {
    CString::new(value).map_err(|_| NativeHttpErr::InvalidRequest)
}

fn optional_c_string(value: Option<&str>) -> Result<Option<CString>, NativeHttpErr> {
    value.map(c_string).transpose()
}

fn header_block(headers: &[(String, String)]) -> Result<Option<CString>, NativeHttpErr> {
    let mut block = String::new();
    for (name, value) in headers {
        // A line break would smuggle a second header into the block.
        if name.contains(['\r', '\n', ':']) || value.contains(['\r', '\n']) {
            return Err(NativeHttpErr::InvalidRequest);
        }
        block.push_str(name);
        block.push_str(": ");
        block.push_str(value);
        block.push('\n');
    }
    (!block.is_empty()).then(|| c_string(&block)).transpose()
}

impl RequestStrings {
    fn new(request: &NativeHttpRequest) -> Result<Self, NativeHttpErr> {
        Ok(Self {
            url: c_string(&request.url)?,
            method: optional_c_string(request.method.as_deref())?,
            referer: optional_c_string(request.referer.as_deref())?,
            accept_language: optional_c_string(request.accept_language.as_deref())?,
            cookie: optional_c_string(request.cookie.as_deref())?,
            extra_headers: header_block(&request.extra_headers)?,
            proxy_url: optional_c_string(request.proxy_url.as_deref())?,
        })
    }

    fn raw(&self, request: &NativeHttpRequest) -> ffi::Request {
        fn pointer(value: &Option<CString>) -> *const c_char {
            value.as_ref().map_or(ptr::null(), |value| value.as_ptr())
        }
        let body = request.post_body.as_deref();
        let timeout = if request.timeout.is_zero() {
            DEFAULT_TIMEOUT
        } else {
            request.timeout
        };
        ffi::Request {
            tag: request.tag,
            url: self.url.as_ptr(),
            method: pointer(&self.method),
            post_body: body.map_or(ptr::null(), |body| body.as_ptr().cast()),
            post_body_len: body.map_or(0, <[u8]>::len),
            referer: pointer(&self.referer),
            accept_language: pointer(&self.accept_language),
            cookie: pointer(&self.cookie),
            extra_headers: pointer(&self.extra_headers),
            proxy_url: pointer(&self.proxy_url),
            identity: request.identity.raw(),
            timeout_ms: millis(timeout),
            max_body_bytes: request.max_body_bytes,
            follow_redirects: u8::from(request.follow_redirects),
            use_http2: u8::from(request.http2),
        }
    }
}

/// Rounds up so that a short non-zero wait never becomes "no limit".
fn millis(duration: Duration) -> u32 {
    u32::try_from(duration.as_nanos().div_ceil(1_000_000)).unwrap_or(u32::MAX)
}

/// # Safety
/// `data` is null or points to `len` initialized bytes that outlive `'a`.
unsafe fn bytes<'a>(data: *const u8, len: usize) -> &'a [u8] {
    if data.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: non-null and sized by the caller's contract.
        unsafe { std::slice::from_raw_parts(data, len) }
    }
}

/// # Safety
/// `text` is null or a NUL-terminated string.
unsafe fn owned_text(text: *const c_char) -> Option<String> {
    // SAFETY: non-null pointers are NUL-terminated by the caller's contract.
    (!text.is_null()).then(|| {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    })
}

/// Frees the C buffers even when conversion unwinds.
struct RawResponses(Vec<ffi::Response>);

impl Drop for RawResponses {
    fn drop(&mut self) {
        for response in &mut self.0 {
            // SAFETY: each slot is zeroed or filled by C, and freed exactly once.
            unsafe { ffi::rxng_http_resp_free(response) };
        }
    }
}

fn owned_response(raw: &ffi::Response) -> NativeHttpResponse {
    // SAFETY: C keeps these buffers valid until `rxng_http_resp_free`.
    unsafe {
        NativeHttpResponse {
            tag: raw.tag,
            error: NativeHttpErr::from_raw(raw.err),
            error_detail: owned_text(raw.error_detail),
            status: u16::try_from(raw.status_code).unwrap_or(0),
            elapsed: Duration::from_millis(raw.elapsed_ms.into()),
            retry_after: (raw.retry_after_secs > 0)
                .then(|| Duration::from_secs(raw.retry_after_secs.into())),
            body: bytes(raw.body, raw.body_len).to_vec(),
            effective_url: owned_text(raw.effective_url),
            location: owned_text(raw.location),
            set_cookies: owned_text(raw.set_cookies)
                .map(|cookies| cookies.lines().map(str::to_owned).collect())
                .unwrap_or_default(),
        }
    }
}

type Callback<'a> = dyn FnMut(NativeHttpDone<'_>) -> Option<Duration> + 'a;

struct CallbackState<'a, 'f> {
    on_done: &'a mut Callback<'f>,
    panicked: bool,
}

unsafe extern "C" fn trampoline(response: *const ffi::Response, context: *mut c_void) -> i32 {
    // SAFETY: C passes back the pointers it was given; both are checked for null.
    let (Some(response), Some(state)) = (unsafe {
        (
            response.as_ref(),
            context.cast::<CallbackState<'_, '_>>().as_mut(),
        )
    }) else {
        return -1;
    };
    if state.panicked {
        return 0;
    }
    // Unwinding must not cross the C frame.
    let wait = catch_unwind(AssertUnwindSafe(|| {
        (state.on_done)(NativeHttpDone {
            tag: response.tag,
            error: NativeHttpErr::from_raw(response.err),
            status: u16::try_from(response.status_code).unwrap_or(0),
            // SAFETY: the body stays allocated for the duration of the callback.
            body: unsafe { bytes(response.body, response.body_len) },
        })
    }));
    match wait {
        Ok(None) => -1,
        Ok(Some(wait)) => i32::try_from(millis(wait)).unwrap_or(i32::MAX),
        Err(_) => {
            state.panicked = true;
            0
        }
    }
}

/// A reusable connection pool shared by concurrent batches.
#[derive(Debug)]
pub struct NativeHttpPool {
    raw: NonNull<ffi::Pool>,
}

// SAFETY: the C pool guards all shared state with mutexes, and `Drop` needs `&mut`.
unsafe impl Send for NativeHttpPool {}
// SAFETY: see `Send`.
unsafe impl Sync for NativeHttpPool {}

impl NativeHttpPool {
    /// Creates a pool keeping up to `max_idle_handles` (0 = default, max 64).
    pub fn new(max_idle_handles: u32) -> Result<Self, NativeHttpErr> {
        // SAFETY: no preconditions; failure is reported as null.
        let raw = unsafe { ffi::rxng_http_pool_new(max_idle_handles) };
        NonNull::new(raw)
            .map(|raw| Self { raw })
            .ok_or(NativeHttpErr::Unavailable)
    }

    /// Runs all requests concurrently, returning responses in request order.
    ///
    /// A zero `deadline` leaves only the per-request timeouts.
    pub fn exec_batch(
        &self,
        requests: &[NativeHttpRequest],
        deadline: Duration,
    ) -> Result<Vec<NativeHttpResponse>, NativeHttpErr> {
        self.run(requests, deadline, None)
    }

    /// Like [`Self::exec_batch`], with early stop controlled by `on_done`.
    ///
    /// `on_done` returns `None` to keep waiting, or `Some(grace)` to cancel the
    /// remaining transfers after `grace` (zero cancels immediately).
    pub fn exec_batch_with<F>(
        &self,
        requests: &[NativeHttpRequest],
        deadline: Duration,
        mut on_done: F,
    ) -> Result<Vec<NativeHttpResponse>, NativeHttpErr>
    where
        F: FnMut(NativeHttpDone<'_>) -> Option<Duration>,
    {
        self.run(requests, deadline, Some(&mut on_done))
    }

    fn run(
        &self,
        requests: &[NativeHttpRequest],
        deadline: Duration,
        on_done: Option<&mut Callback<'_>>,
    ) -> Result<Vec<NativeHttpResponse>, NativeHttpErr> {
        let strings = requests
            .iter()
            .map(RequestStrings::new)
            .collect::<Result<Vec<_>, _>>()?;
        let raw_requests: Vec<ffi::Request> = strings
            .iter()
            .zip(requests)
            .map(|(strings, request)| strings.raw(request))
            .collect();
        let mut responses = RawResponses(
            requests
                .iter()
                // SAFETY: all-zero is a valid, empty response (integers and null pointers).
                .map(|_| unsafe { std::mem::zeroed() })
                .collect(),
        );
        let mut state = on_done.map(|on_done| CallbackState {
            on_done,
            panicked: false,
        });
        let callback: Option<ffi::OnDone> = state.is_some().then_some(trampoline as ffi::OnDone);
        let context = state
            .as_mut()
            .map_or(ptr::null_mut(), |state| ptr::from_mut(state).cast());
        // SAFETY: both arrays hold `requests.len()` items, and every borrowed
        // pointer and the callback state outlive this blocking call.
        let status = unsafe {
            ffi::rxng_http_exec_batch(
                self.raw.as_ptr(),
                raw_requests.as_ptr(),
                raw_requests.len(),
                millis(deadline),
                callback,
                context,
                responses.0.as_mut_ptr(),
            )
        };
        if state.is_some_and(|state| state.panicked) {
            return Err(NativeHttpErr::CallbackPanicked);
        }
        if status != 0 {
            return Err(NativeHttpErr::Network);
        }
        Ok(responses.0.iter().map(owned_response).collect())
    }
}

impl Drop for NativeHttpPool {
    fn drop(&mut self) {
        // SAFETY: the pointer came from `rxng_http_pool_new` and is freed once.
        unsafe { ffi::rxng_http_pool_free(self.raw.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    use super::*;

    // Never dialled: with a proxy the client only validates the literal address.
    const ORIGIN: &str = "http://1.1.1.1";
    // Mirrors MAX_SET_COOKIE_BYTES in native/c/http_multi.c (not exported in http_multi.h).
    const MAX_SET_COOKIE_BYTES: usize = 64 * 1024;

    fn read_head(stream: &mut TcpStream) -> Option<String> {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).ok()? == 0 {
                return None;
            }
            head.push(byte[0]);
        }
        String::from_utf8(head).ok()
    }

    /// Serves one tunnelled request; `/slow` is left unanswered until hangup.
    fn serve_tunnel(mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let Some(connect) = read_head(&mut stream) else {
            return;
        };
        if !connect.starts_with("CONNECT ") || stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").is_err()
        {
            return;
        }
        let Some(request) = read_head(&mut stream) else {
            return;
        };
        // Invariant: all proxied tests send GET requests with a complete request line
        // (early EOF/timeout already returned from read_head above).
        let path = request
            .strip_prefix("GET ")
            .and_then(|rest| rest.split_once(' ').map(|(p, _)| p))
            .unwrap_or_else(|| panic!("expected GET request line, got: {request:?}"));
        let response: &[u8] = match path {
            "/slow" => {
                let _ = stream.read(&mut [0]);
                return;
            }
            "/cookies-at-limit" | "/cookies-over-limit" => {
                let over = usize::from(path == "/cookies-over-limit");
                // Subtract "k1="/"k2=" (3 bytes each) and the '\n' join separator (1 byte)
                // so the combined Set-Cookie value equals MAX_SET_COOKIE_BYTES + over.
                let first = "a".repeat(MAX_SET_COOKIE_BYTES / 2 - 3);
                let second = "b".repeat(MAX_SET_COOKIE_BYTES / 2 - 4 + over);
                // libcurl aborts /cookies-over-limit mid-header, producing BrokenPipe/ConnectionReset.
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\
                         Set-Cookie: k1={first}\r\nSet-Cookie: k2={second}\r\n\
                         Connection: close\r\n\r\n"
                    )
                    .as_bytes(),
                );
                return;
            }
            "/redirect-cross-origin" => {
                b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\nSet-Cookie: hop1=secret\r\n\
                  Location: http://2.2.2.2/final\r\nConnection: close\r\n\r\n"
            }
            "/redirect-same-origin" => {
                b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\nSet-Cookie: hop1=keep\r\n\
                  Location: http://1.1.1.1/final\r\nConnection: close\r\n\r\n"
            }
            "/final" => {
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nSet-Cookie: hop2=ok\r\n\
                  Connection: close\r\n\r\n"
            }
            "/fast" => {
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nSet-Cookie: a=1\r\n\
                  Connection: close\r\n\r\nhello"
            }
            other => panic!("unexpected proxied test path: {other}"),
        };
        let _ = stream.write_all(response);
    }

    fn proxy() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || serve_tunnel(stream));
            }
        });
        format!("http://{address}")
    }

    fn proxied(tag: u32, path: &str, proxy: &str) -> NativeHttpRequest {
        let mut request = NativeHttpRequest::new(tag, format!("{ORIGIN}{path}"));
        request.proxy_url = Some(proxy.to_owned());
        request.http2 = false;
        request
    }

    fn pool() -> NativeHttpPool {
        NativeHttpPool::new(4).expect("libcurl.so.4 is required by native-kernels tests")
    }

    #[test]
    fn pools_are_built_and_dropped_repeatedly() {
        for idle in [0, 1, 1_000] {
            let pool = NativeHttpPool::new(idle).expect("pool");
            assert!(
                pool.exec_batch(&[], Duration::from_secs(1))
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn private_and_metadata_addresses_are_blocked() {
        let urls = [
            "http://127.0.0.1/",
            "http://169.254.169.254/",
            "http://[::1]/",
            "http://10.0.0.1/",
        ];
        let requests: Vec<_> = (0..)
            .zip(urls)
            .map(|(tag, url)| NativeHttpRequest::new(tag, url))
            .collect();
        let responses = pool()
            .exec_batch(&requests, Duration::from_secs(5))
            .unwrap();
        for (tag, response) in (0..).zip(&responses) {
            assert_eq!(response.tag, tag);
            assert_eq!(response.error, Some(NativeHttpErr::SsrfBlocked));
            assert_eq!(response.status, 0);
            assert!(response.body.is_empty());
        }
        assert_eq!(responses.len(), urls.len());
    }

    #[test]
    fn nul_bytes_and_header_injection_are_errors() {
        let pool = pool();
        let mut nul_url = NativeHttpRequest::new(0, "http://1.1.1.1/\0");
        let mut nul_cookie = NativeHttpRequest::new(0, ORIGIN);
        nul_cookie.cookie = Some("a=\0".into());
        let mut injected = NativeHttpRequest::new(0, ORIGIN);
        injected.extra_headers = vec![("X-A".into(), "1\r\nX-B: 2".into())];
        for request in [&nul_url, &nul_cookie, &injected] {
            let result = pool.exec_batch(std::slice::from_ref(request), Duration::from_secs(1));
            assert_eq!(result.unwrap_err(), NativeHttpErr::InvalidRequest);
        }
        nul_url.url = ORIGIN.into();
        nul_url.method = Some("DELETE".into());
        let responses = pool.exec_batch(&[nul_url], Duration::from_secs(1)).unwrap();
        assert_eq!(responses[0].error, Some(NativeHttpErr::InvalidRequest));
    }

    #[test]
    fn loopback_batch_fetches_and_cancels_the_slow_transfer() {
        let proxy = proxy();
        let pool = pool();
        let requests = [proxied(7, "/slow", &proxy), proxied(8, "/fast", &proxy)];
        let mut seen = Vec::new();
        let responses = pool
            .exec_batch_with(&requests, Duration::from_secs(8), |done| {
                seen.push((done.tag, done.status, done.body.to_vec()));
                (done.status == 200).then_some(Duration::ZERO)
            })
            .unwrap();
        assert_eq!(seen, [(8, 200, b"hello".to_vec())]);
        assert_eq!(responses[0].tag, 7);
        assert_eq!(responses[0].error, Some(NativeHttpErr::Cancelled));
        let fast = &responses[1];
        assert_eq!(fast.error, None, "{:?}", fast.error_detail);
        assert_eq!(fast.status, 200);
        assert_eq!(fast.body, b"hello");
        assert_eq!(fast.set_cookies, ["a=1"]);
        assert!(responses[0].elapsed < Duration::from_secs(8));
    }

    #[test]
    fn a_panicking_callback_becomes_an_error_and_the_pool_survives() {
        let proxy = proxy();
        let pool = pool();
        let requests = [proxied(1, "/fast", &proxy)];
        let result = pool.exec_batch_with(&requests, Duration::from_secs(8), |_| {
            panic!("callback failure")
        });
        assert_eq!(result.unwrap_err(), NativeHttpErr::CallbackPanicked);
        let responses = pool.exec_batch(&requests, Duration::from_secs(8)).unwrap();
        assert_eq!(responses[0].status, 200);
    }

    #[test]
    fn set_cookie_limit_and_redirect_reset() {
        let proxy = proxy();
        let requests = [
            proxied(1, "/cookies-at-limit", &proxy),
            proxied(2, "/cookies-over-limit", &proxy),
            proxied(3, "/redirect-cross-origin", &proxy),
            proxied(4, "/redirect-same-origin", &proxy),
        ];
        let responses = pool()
            .exec_batch(&requests, Duration::from_secs(8))
            .unwrap();
        let [at, over, cross, same] = &responses[..] else {
            panic!("expected 4 responses, got {}", responses.len());
        };
        assert_eq!(at.error, None, "{:?}", at.error_detail);
        assert_eq!(at.status, 200);
        assert_eq!(at.set_cookies.len(), 2);
        // The C layer joins Set-Cookie headers with '\n' and caps the combined byte length.
        assert_eq!(at.set_cookies.join("\n").len(), MAX_SET_COOKIE_BYTES);
        assert_eq!(over.error, Some(NativeHttpErr::TooLarge));
        assert_eq!(
            over.error_detail.as_deref(),
            Some("Response Set-Cookie headers exceed their limit")
        );
        assert!(over.set_cookies.is_empty());
        assert_eq!(cross.error, None, "{:?}", cross.error_detail);
        assert_eq!(cross.effective_url.as_deref(), Some("http://2.2.2.2/final"));
        assert_eq!(cross.set_cookies, ["hop2=ok"]);
        assert_eq!(same.error, None, "{:?}", same.error_detail);
        assert_eq!(same.effective_url.as_deref(), Some("http://1.1.1.1/final"));
        assert_eq!(same.set_cookies, ["hop1=keep", "hop2=ok"]);
    }
}
