//! `url()`, `libcurlVersion()` (`curlVersion`), `curlGetHeaders()`, and
//! `download.file(method = "libcurl")` (`curlDownload`): GNU R's
//! `src/main/connections.c:do_url`, `src/main/internet.c:do_curlGetHeaders`,
//! and `src/modules/internet/libcurl.c`, over the system's `libcurl` loaded
//! lazily with `dlopen` (no link-time dependency, no thread-locals).
use super::{
    Conn, FileConn, Imp, NA_INTEGER, OpenResult, checked_open, expand_file_name, next_connection, publish,
    r_expand_file_name, strerror,
};
use robigo_rtbuiltins::attrib::{Attr, Attrs};
use robigo_rtbuiltins::coerce::vector::{as_integer, as_integer_warn};
use robigo_rtbuiltins::options::get_option;
use robigo_rtbuiltins::util::as_logical;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Out, RResult, Root};
use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_void};
#[cfg(unix)]
use std::sync::OnceLock;

type Curl = c_void;
type CurlM = c_void;

// curl.h constants
const CURLOPT_URL: c_int = 10002;
const CURLOPT_ERRORBUFFER: c_int = 10010;
const CURLOPT_NOBODY: c_int = 44;
const CURLOPT_FAILONERROR: c_int = 45;
const CURLOPT_PIPEWAIT: c_int = 237;
const CURLOPT_CAINFO: c_int = 10065;
const CURLOPT_USERAGENT: c_int = 10018;
const CURLOPT_CONNECTTIMEOUT_MS: c_int = 156;
const CURLOPT_TIMEOUT_MS: c_int = 155;
const CURLOPT_FOLLOWLOCATION: c_int = 52;
const CURLOPT_MAXREDIRS: c_int = 68;
const CURLOPT_VERBOSE: c_int = 41;
const CURLOPT_COOKIEFILE: c_int = 10031;
const CURLOPT_NETRC: c_int = 51;
const CURLOPT_NETRC_FILE: c_int = 10118;
const CURLOPT_SSLVERSION: c_int = 32;
const CURLOPT_SSL_VERIFYPEER: c_int = 64;
const CURLOPT_SSL_VERIFYHOST: c_int = 81;
const CURLOPT_TCP_KEEPALIVE: c_int = 213;
const CURLOPT_HTTPHEADER: c_int = 10023;
const CURLOPT_WRITEDATA: c_int = 10001;
const CURLOPT_WRITEFUNCTION: c_int = 20011;
const CURLOPT_HEADERDATA: c_int = 10029;
const CURLOPT_HEADERFUNCTION: c_int = 20079;
const CURLOPT_PRIVATE: c_int = 10103;
const CURLOPT_NOPROGRESS: c_int = 43;
const CURLOPT_XFERINFOFUNCTION: c_int = 20219;
const CURLOPT_XFERINFODATA: c_int = 10057;
const CURLOPT_TIMEOUT: c_int = 13;
const CURLOPT_PREREQFUNCTION: c_int = 20312;
const CURLOPT_PREREQDATA: c_int = 10313;
const CURL_NETRC_OPTIONAL: c_long = 1;
const CURL_SSLVERSION_TLSV1_0: c_long = 4;
const CURL_SSLVERSION_TLSV1_1: c_long = 5;
const CURL_SSLVERSION_TLSV1_2: c_long = 6;
const CURL_SSLVERSION_TLSV1_3: c_long = 7;
const CURL_ERROR_SIZE: usize = 256;
const CURLINFO_EFFECTIVE_URL: c_int = 0x100001;
const CURLINFO_RESPONSE_CODE: c_int = 0x200002;
const CURLINFO_PRIVATE: c_int = 0x100015;
const CURLINFO_CONTENT_TYPE: c_int = 0x100012;
const CURLINFO_SIZE_DOWNLOAD_T: c_int = 0x600008;
const CURLINFO_CONTENT_LENGTH_DOWNLOAD_T: c_int = 0x60000f;
const CURLMOPT_MAX_HOST_CONNECTIONS: c_int = 7;
const CURLE_OK: c_int = 0;
const CURLE_OPERATION_TIMEDOUT: c_int = 28;
const CURLE_ABORTED_BY_CALLBACK: c_int = 42;
const CURLE_SSL_CACERT_BADFILE: c_int = 77;
#[cfg(unix)]
const CURL_GLOBAL_DEFAULT: c_long = 3;
const CURLVERSION_NOW: c_int = 11;

/// Sentinel prefix returned by `url_open` for GNU R's `REprintf` (not
/// `warning`) on non-read `url()` open modes.
pub(crate) const REPRINTF_PREFIX: &str = "\x01REPRINTF:";

#[repr(C)]
struct CurlMsg {
    msg: c_int,
    easy_handle: *mut Curl,
    result: c_int,
}

#[repr(C)]
struct CurlVersionInfo {
    age: c_int,
    version: *const c_char,
    version_num: c_uint,
    host: *const c_char,
    features: c_int,
    ssl_version: *const c_char,
    ssl_version_num: c_long,
    libz_version: *const c_char,
    protocols: *const *const c_char,
    ares: *const c_char,
    ares_num: c_int,
    libidn: *const c_char,
    iconv_ver_num: c_int,
    libssh_version: *const c_char,
}

struct Lib {
    easy_init: unsafe extern "C" fn() -> *mut Curl,
    easy_setopt: unsafe extern "C" fn(*mut Curl, c_int, ...) -> c_int,
    easy_perform: unsafe extern "C" fn(*mut Curl) -> c_int,
    easy_getinfo: unsafe extern "C" fn(*mut Curl, c_int, ...) -> c_int,
    easy_cleanup: unsafe extern "C" fn(*mut Curl),
    easy_strerror: unsafe extern "C" fn(c_int) -> *const c_char,
    multi_init: unsafe extern "C" fn() -> *mut CurlM,
    multi_setopt: unsafe extern "C" fn(*mut CurlM, c_int, ...) -> c_int,
    multi_add_handle: unsafe extern "C" fn(*mut CurlM, *mut Curl) -> c_int,
    multi_remove_handle: unsafe extern "C" fn(*mut CurlM, *mut Curl) -> c_int,
    multi_perform: unsafe extern "C" fn(*mut CurlM, *mut c_int) -> c_int,
    multi_wait: unsafe extern "C" fn(*mut CurlM, *mut c_void, u32, c_int, *mut c_int) -> c_int,
    multi_info_read: unsafe extern "C" fn(*mut CurlM, *mut c_int) -> *mut CurlMsg,
    multi_cleanup: unsafe extern "C" fn(*mut CurlM) -> c_int,
    slist_append: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    slist_free_all: unsafe extern "C" fn(*mut c_void),
    version_info: unsafe extern "C" fn(c_int) -> *const c_void,
}

// SAFETY: `Lib` holds only function pointers loaded from a process-wide
// shared library (`RTLD_NOW`).
#[allow(unsafe_code)]
unsafe impl Send for Lib {}
// SAFETY: `Lib` holds only immutable function pointers safe to share across threads.
#[allow(unsafe_code)]
unsafe impl Sync for Lib {}

#[cfg(unix)]
static LIB: OnceLock<Option<Lib>> = OnceLock::new();

fn lib() -> Option<&'static Lib> {
    #[cfg(not(unix))]
    {
        None
    }
    // SAFETY: dynamically loading libcurl and resolving symbols whose
    // signatures match `<curl/curl.h>`. `curl_global_init` runs once.
    #[cfg(unix)]
    #[allow(unsafe_code)]
    robigo_heap::once_excluding_fork(&LIB, || unsafe {
        let mut h = std::ptr::null_mut();
        for name in [c"libcurl.so.4", c"libcurl.so", c"libcurl-gnutls.so.4"] {
            h = robigo_inputs::dlopen(name, libc::RTLD_NOW);
            if !h.is_null() {
                break;
            }
        }
        if h.is_null() {
            return None;
        }
        macro_rules! sym {
            ($n:literal) => {{
                let p = libc::dlsym(h, concat!($n, "\0").as_ptr().cast());
                if p.is_null() {
                    return None;
                }
                #[allow(clippy::missing_transmute_annotations)]
                std::mem::transmute::<*mut c_void, _>(p)
            }};
        }
        let global_init: unsafe extern "C" fn(c_long) -> c_int = sym!("curl_global_init");
        global_init(CURL_GLOBAL_DEFAULT);
        Some(Lib {
            easy_init: sym!("curl_easy_init"),
            easy_setopt: sym!("curl_easy_setopt"),
            easy_perform: sym!("curl_easy_perform"),
            easy_getinfo: sym!("curl_easy_getinfo"),
            easy_cleanup: sym!("curl_easy_cleanup"),
            easy_strerror: sym!("curl_easy_strerror"),
            multi_init: sym!("curl_multi_init"),
            multi_setopt: sym!("curl_multi_setopt"),
            multi_add_handle: sym!("curl_multi_add_handle"),
            multi_remove_handle: sym!("curl_multi_remove_handle"),
            multi_perform: sym!("curl_multi_perform"),
            multi_wait: sym!("curl_multi_wait"),
            multi_info_read: sym!("curl_multi_info_read"),
            multi_cleanup: sym!("curl_multi_cleanup"),
            slist_append: sym!("curl_slist_append"),
            slist_free_all: sym!("curl_slist_free_all"),
            version_info: sym!("curl_version_info"),
        })
    })
    .as_ref()
}

pub(crate) enum UrlFetchErr {
    Interrupted(usize),
    Transfer(String),
}

struct CurlStream {
    l: &'static Lib,
    hnd: *mut Curl,
    mhnd: *mut CurlM,
    headers: *mut c_void,
    /// Heap-allocated interior-mutable buffer whose `Rc::as_ptr` address is
    /// registered as `CURLOPT_WRITEDATA`. `Rc` preserves pointer provenance
    /// across moves of `CurlStream` (unlike `Box`), and `CurlStream::drop`
    /// cleans up libcurl handles before `self.buf` is dropped.
    buf: std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
    pos: usize,
    running: bool,
    timeout_secs: c_int,
}

impl Drop for CurlStream {
    fn drop(&mut self) {
        // SAFETY: `CurlStream::drop` runs before `self.buf` is dropped, so
        // libcurl handles are always cleaned up while `self.buf` is live.
        #[allow(unsafe_code)]
        unsafe {
            if !self.mhnd.is_null() {
                if !self.hnd.is_null() {
                    (self.l.multi_remove_handle)(self.mhnd, self.hnd);
                }
                (self.l.multi_cleanup)(self.mhnd);
            }
            if !self.hnd.is_null() {
                (self.l.easy_cleanup)(self.hnd);
            }
            if !self.headers.is_null() {
                (self.l.slist_free_all)(self.headers);
            }
        }
    }
}

impl CurlStream {
    // R: libcurl.c:fetchData, curlMultiCheckerrs
    fn fetch_more(&mut self, allow_intr: bool) -> Result<(), UrlFetchErr> {
        {
            let mut b = self.buf.borrow_mut();
            if self.pos > 0 {
                if self.pos >= b.len() {
                    b.clear();
                    self.pos = 0;
                } else {
                    b.drain(..self.pos);
                    self.pos = 0;
                }
            }
        }
        if !self.running {
            return Ok(());
        }
        let l = self.l;
        let mut repeats = 0;
        // SAFETY: `self.mhnd` and `self.hnd` are live handles owned by `self`,
        // `self.buf` is held in an `Rc` whose `Rc::as_ptr` address was
        // registered with `CURLOPT_WRITEDATA`, and no Rust borrow of `self.buf`
        // is held across libcurl calls.
        #[allow(unsafe_code)]
        unsafe {
            let mut running: c_int = 1;
            let mc = (l.multi_perform)(self.mhnd, &mut running);
            if mc > 0 {
                self.running = false;
                return Err(UrlFetchErr::Transfer(format!("curl_multi_perform() failed, code {mc}")));
            }
            self.running = running != 0;
            while self.running && self.buf.borrow().len() == self.pos {
                if allow_intr && robigo_rtcore::sigint_pending() {
                    return Err(UrlFetchErr::Interrupted(0));
                }
                let mut numfds: c_int = 0;
                let mc = (l.multi_wait)(self.mhnd, std::ptr::null_mut(), 0, 100, &mut numfds);
                if mc != 0 {
                    self.running = false;
                    return Err(UrlFetchErr::Transfer(format!("curl_multi_wait() failed, code {mc}")));
                }
                if numfds == 0 {
                    if repeats > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    repeats += 1;
                } else {
                    repeats = 0;
                }
                if allow_intr && robigo_rtcore::sigint_pending() {
                    return Err(UrlFetchErr::Interrupted(0));
                }
                let mc = (l.multi_perform)(self.mhnd, &mut running);
                if mc > 0 {
                    self.running = false;
                    return Err(UrlFetchErr::Transfer(format!("curl_multi_perform() failed, code {mc}")));
                }
                self.running = running != 0;
            }
            if !self.running {
                let mut err_msg: Option<String> = None;
                loop {
                    let mut nmsg: c_int = 0;
                    let msg = (l.multi_info_read)(self.mhnd, &mut nmsg);
                    if msg.is_null() {
                        break;
                    }
                    if (*msg).result != 0 && err_msg.is_none() {
                        err_msg = Some(format_url_error(l, &*msg, self.timeout_secs));
                    }
                    if nmsg <= 0 {
                        break;
                    }
                }
                if let Some(m) = err_msg {
                    return Err(UrlFetchErr::Transfer(m));
                }
            }
        }
        Ok(())
    }
}

pub(crate) struct UrlConn {
    pub(crate) headers: Vec<String>,
    pub(crate) user_agent: Option<CString>,
    pub(crate) timeout: c_int,
    pub(crate) verbose: bool,
    pub(crate) netrc: Option<CString>,
    stream: Option<CurlStream>,
}

impl UrlConn {
    pub(crate) fn read_bytes(&mut self, out: &mut [u8], allow_intr: bool) -> Result<usize, UrlFetchErr> {
        let Some(stream) = self.stream.as_mut() else {
            return Ok(0);
        };
        if out.is_empty() {
            return Ok(0);
        }
        let mut total = 0;
        while total < out.len() {
            let taken = {
                let b = stream.buf.borrow();
                let avail = b.len().saturating_sub(stream.pos);
                if avail > 0 {
                    let take = avail.min(out.len() - total);
                    out[total..total + take].copy_from_slice(&b[stream.pos..stream.pos + take]);
                    stream.pos += take;
                    take
                } else {
                    0
                }
            };
            if taken > 0 {
                total += taken;
                if total == out.len() {
                    break;
                }
            } else if stream.running {
                if let Err(e) = stream.fetch_more(allow_intr) {
                    return Err(match e {
                        UrlFetchErr::Interrupted(_) => UrlFetchErr::Interrupted(total),
                        UrlFetchErr::Transfer(m) => UrlFetchErr::Transfer(m),
                    });
                }
                if stream.buf.borrow().len() == stream.pos && !stream.running {
                    break;
                }
            } else {
                break;
            }
        }
        Ok(total)
    }

    pub(crate) fn close(&mut self) {
        self.stream = None;
    }
}

fn http_errstr(status: c_long) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Request Entity Too Large",
        414 => "Request-URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Requested Range Not Satisfiable",
        417 => "Expectation Failed",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown Error",
    }
}

fn ftp_errstr(status: c_long) -> &'static str {
    match status {
        421 => "Service not available, closing control connection",
        425 => "Cannot open data connection",
        426 => "Connection closed; transfer aborted",
        430 => "Invalid username or password",
        434 => "Requested host unavailable",
        450 => "Requested file action not taken",
        451 => "Requested action aborted; local error in processing",
        452 => "Requested action not taken; insufficient storage space in system",
        501 => "Syntax error in parameters or arguments",
        502 => "Command not implemented",
        503 => "Bad sequence of commands",
        504 => "Command not implemented for that parameter",
        530 => "Not logged in",
        532 => "Need account for storing files",
        550 => "Requested action not taken; file unavailable",
        551 => "Requested action aborted; page type unknown",
        552 => "Requested file action aborted; exceeded storage allocation",
        553 => "Requested action not taken; file name not allowed",
        _ => "Unknown Error",
    }
}

fn now() -> f64 {
    robigo_inputs::system_time(robigo_inputs::Why::process(
        "a download's progress and timeout",
        "a duration measured, never kept",
    ))
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_secs_f64())
    .unwrap_or(0.0)
}

struct CurlOptions {
    user_agent: Option<CString>,
    timeout: c_int,
    verbose: bool,
    netrc: Option<CString>,
}

fn read_options(cx: &mut Cx) -> RResult<CurlOptions> {
    cx.scope(|cx, s| {
        let ua_opt = get_option(cx, s, b"HTTPUserAgent")?;
        let user_agent = match ua_opt.bind(cx).as_vector::<Char<'_>>() {
            Some(sv) if sv.len() == 1 => {
                let p = String::from_utf8_lossy(sv.get(0).bytes());
                if p.starts_with("R (") { None } else { CString::new(p.as_ref()).ok() }
            }
            _ => None,
        };
        let to_opt = get_option(cx, s, b"timeout")?;
        let timeout = as_integer(cx, to_opt.bind(cx)).map_err(|m| cx.error_bytes(&m))?.0;
        let info_opt = get_option(cx, s, b"internet.info")?;
        let verbosity = as_integer(cx, info_opt.bind(cx)).map_err(|m| cx.error_bytes(&m))?.0;
        let netrc_opt = get_option(cx, s, b"netrc")?;
        let netrc = match netrc_opt.bind(cx).as_vector::<Char<'_>>() {
            Some(sv) if sv.len() == 1 => {
                let raw =
                    robigo_rtbuiltins::text::to_native_fp(robigo_rtbuiltins::coerce::text(sv.get(0)), cx.locale())
                        .map(|b| b.into_owned())
                        .map_err(|m| cx.error(&m))?;
                let expanded = r_expand_file_name(cx, &raw)?;
                let nul = expanded.iter().position(|&b| b == 0).unwrap_or(expanded.len());
                CString::new(&expanded[..nul]).ok()
            }
            _ => None,
        };
        Ok(CurlOptions { user_agent, timeout, verbose: verbosity != NA_INTEGER && verbosity < 2, netrc })
    })
}

struct SingleProgress {
    hnd: *mut Curl,
    out: String,
    total: f64,
    ndashes: i32,
}

struct MultiTimeout {
    tstart: std::cell::Cell<f64>,
    current_time: *const std::cell::Cell<f64>,
    timeout_secs: c_int,
}

#[allow(unsafe_code)]
unsafe extern "C" fn progress_single(clientp: *mut c_void, dltotal: i64, dlnow: i64, _: i64, _: i64) -> c_int {
    // SAFETY: `clientp` points to a live `RefCell<SingleProgress>` owned by `do_curldownload`
    // and dropped after `Download` cleans up all curl handles.
    unsafe {
        let cell = &*(clientp as *const std::cell::RefCell<SingleProgress>);
        let mut st_guard = cell.borrow_mut();
        let st = &mut *st_guard;
        let l = lib().unwrap();
        let mut status: c_long = 0;
        (l.easy_getinfo)(st.hnd, CURLINFO_RESPONSE_CODE, &mut status as *mut c_long);
        if status < 300 && dltotal > 0 {
            if st.total == 0.0 {
                st.total = dltotal as f64;
                let mut ty: *const c_char = std::ptr::null();
                (l.easy_getinfo)(st.hnd, CURLINFO_CONTENT_TYPE, &mut ty as *mut *const c_char);
                let ty = if ty.is_null() {
                    "unknown".to_string()
                } else {
                    CStr::from_ptr(ty).to_string_lossy().into_owned()
                };
                st.out.push_str(&format!("Content type '{ty}'"));
                if st.total > 1024.0 * 1024.0 {
                    st.out.push_str(&format!(" length {:.0} bytes ({:.1} MB)\n", st.total, st.total / 1024.0 / 1024.0));
                } else if st.total > 10240.0 {
                    st.out.push_str(&format!(
                        " length {} bytes ({} KB)\n",
                        st.total as i32,
                        (st.total / 1024.0) as i32
                    ));
                } else {
                    st.out.push_str(&format!(" length {} bytes\n", st.total as i32));
                }
            }
            let new = (50.0 * dlnow as f64 / st.total) as i32;
            if new > st.ndashes {
                st.out.push_str(&"=".repeat((new - st.ndashes) as usize));
                st.ndashes = new;
            }
        }
        0
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn progress_multi(clientp: *mut c_void, dltotal: i64, dlnow: i64, _: i64, _: i64) -> c_int {
    // SAFETY: `clientp` points to a live `MultiTimeout` element dropped after `Download`.
    unsafe {
        let mt = &*(clientp as *const MultiTimeout);
        let cur = (*mt.current_time).get();
        let ts = mt.tstart.get();
        if ts == 0.0 && (dlnow > 0 || dltotal > 0) {
            mt.tstart.set(cur);
        } else if ts > 0.0 && mt.timeout_secs > 0 && (cur - ts) > mt.timeout_secs as f64 {
            return 1;
        }
        0
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn prereq_multi(clientp: *mut c_void, _: *mut c_char, _: *mut c_char, _: c_int, _: c_int) -> c_int {
    // SAFETY: `clientp` points to a live `MultiTimeout` element dropped after `Download`.
    unsafe {
        let mt = &*(clientp as *const MultiTimeout);
        mt.tstart.set((*mt.current_time).get());
        0
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn rcv_data(ptr: *const u8, size: usize, nmemb: usize, buf: *mut c_void) -> usize {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `buf` points to a live `RefCell<Vec<u8>>` owned by `CurlStream`
        // with no active Rust borrow while libcurl runs, and libcurl passes
        // `size * nmemb` valid bytes at `ptr`.
        unsafe {
            let n = size * nmemb;
            let cell = &*(buf as *const std::cell::RefCell<Vec<u8>>);
            cell.borrow_mut().extend_from_slice(std::slice::from_raw_parts(ptr, n));
            n
        }
    }))
    .unwrap_or(0)
}

#[allow(unsafe_code)]
unsafe extern "C" fn rcv_headers(ptr: *const u8, size: usize, nmemb: usize, userp: *mut c_void) -> usize {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `userp` points to a live `RefCell<Vec<Vec<u8>>>` owned by
        // `do_curl_get_headers` with no active Rust borrow while libcurl runs,
        // and libcurl passes `size * nmemb` valid bytes at `ptr`.
        unsafe {
            let result = size.saturating_mul(nmemb);
            let cell = &*(userp as *const std::cell::RefCell<Vec<Vec<u8>>>);
            let mut headers = cell.borrow_mut();
            // R: libcurl.c:rcvHeaders caps at 500 header lines of up to 2048 bytes each
            if headers.len() >= 500 {
                return result;
            }
            let res = result.min(2048);
            let raw = if res == 0 { &[] } else { std::slice::from_raw_parts(ptr, res) };
            // Matches C `strncpy` + `mkChar`: stops at first NUL byte if any.
            let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            headers.push(raw[..nul].to_vec());
            result
        }
    }))
    .unwrap_or(0)
}

#[allow(unsafe_code)]
unsafe extern "C" fn rcv_body(_ptr: *const u8, size: usize, nmemb: usize, _userp: *mut c_void) -> usize {
    // R: libcurl.c:rcvBody: discard spurious ftp 'body' otherwise written to stdout
    size.saturating_mul(nmemb)
}

#[allow(unsafe_code)]
unsafe fn curl_common(
    l: &Lib,
    hnd: *mut Curl,
    redirect: bool,
    verify: bool,
    user_agent: &Option<CString>,
    timeout: c_int,
    verbose: bool,
    netrc: Option<&CString>,
) {
    // SAFETY: `hnd` is a live easy handle; libcurl copies string options.
    unsafe {
        if verify {
            if let Some(c) =
                robigo_inputs::var("CURL_CA_BUNDLE").ok().filter(|s| !s.is_empty()).and_then(|s| CString::new(s).ok())
            {
                (l.easy_setopt)(hnd, CURLOPT_CAINFO, c.as_ptr());
            }
        } else {
            (l.easy_setopt)(hnd, CURLOPT_SSL_VERIFYHOST, 0 as c_long);
            (l.easy_setopt)(hnd, CURLOPT_SSL_VERIFYPEER, 0 as c_long);
        }
        match user_agent {
            Some(ua) => {
                (l.easy_setopt)(hnd, CURLOPT_USERAGENT, ua.as_ptr());
            }
            None => {
                let d = (l.version_info)(CURLVERSION_NOW) as *const CurlVersionInfo;
                if !d.is_null() && !(*d).version.is_null() {
                    let mut buf = format!("libcurl/{}", CStr::from_ptr((*d).version).to_string_lossy());
                    buf.truncate(19);
                    let c = CString::new(buf).unwrap_or_default();
                    (l.easy_setopt)(hnd, CURLOPT_USERAGENT, c.as_ptr());
                }
            }
        }
        let timeout_ms: c_long = if timeout == NA_INTEGER { 0 } else { 1000 * timeout as c_long };
        (l.easy_setopt)(hnd, CURLOPT_CONNECTTIMEOUT_MS, timeout_ms);
        (l.easy_setopt)(hnd, CURLOPT_TIMEOUT_MS, timeout_ms);
        if redirect {
            (l.easy_setopt)(hnd, CURLOPT_FOLLOWLOCATION, 1 as c_long);
            (l.easy_setopt)(hnd, CURLOPT_MAXREDIRS, 20 as c_long);
        }
        if verbose {
            (l.easy_setopt)(hnd, CURLOPT_VERBOSE, 1 as c_long);
        }
        (l.easy_setopt)(hnd, CURLOPT_COOKIEFILE, c"".as_ptr());
        if let Some(p) = netrc {
            (l.easy_setopt)(hnd, CURLOPT_NETRC, CURL_NETRC_OPTIONAL);
            (l.easy_setopt)(hnd, CURLOPT_NETRC_FILE, p.as_ptr());
        }
    }
}

#[allow(unsafe_code)]
unsafe fn format_url_error(l: &Lib, msg: &CurlMsg, timeout_secs: c_int) -> String {
    // SAFETY: `msg` came from `curl_multi_info_read` with a live easy handle.
    unsafe {
        let mut url: *const c_char = std::ptr::null();
        let mut status: c_long = 0;
        (l.easy_getinfo)(msg.easy_handle, CURLINFO_EFFECTIVE_URL, &mut url as *mut *const c_char);
        (l.easy_getinfo)(msg.easy_handle, CURLINFO_RESPONSE_CODE, &mut status as *mut c_long);
        let mut url_errs: *mut c_int = std::ptr::null_mut();
        if (l.easy_getinfo)(msg.easy_handle, CURLINFO_PRIVATE, &mut url_errs as *mut *mut c_int) == 0
            && !url_errs.is_null()
        {
            *url_errs += 1;
        }
        let url = if url.is_null() { String::new() } else { CStr::from_ptr(url).to_string_lossy().into_owned() };
        if status >= 400 {
            let (strerr, ty) =
                if url.starts_with('h') { (http_errstr(status), "HTTP") } else { (ftp_errstr(status), "FTP") };
            format!("cannot open URL '{url}': {ty} status was '{status} {strerr}'")
        } else {
            let strerr = CStr::from_ptr((l.easy_strerror)(msg.result)).to_string_lossy().into_owned();
            let timedout = msg.result == CURLE_OPERATION_TIMEDOUT
                || msg.result == CURLE_ABORTED_BY_CALLBACK
                || strerr == "Timeout was reached";
            if timedout {
                format!("URL '{url}': Timeout of {timeout_secs} seconds was reached")
            } else {
                format!("URL '{url}': status was '{strerr}'")
            }
        }
    }
}

// R: libcurl.c:Curl_open
pub(crate) fn url_open(c: &mut Conn, allow_intr: bool) -> OpenResult {
    let mode = c.mode();
    if !mode.starts_with('r') {
        return Err(format!("{REPRINTF_PREFIX}can only open URLs for reading"));
    }
    let url = String::from_utf8_lossy(&c.description).into_owned();
    let Some(l) = lib() else {
        #[cfg(windows)]
        return Err("robigo: url() connections need the system's libcurl (libcurl.dll)".to_string());
        #[cfg(not(windows))]
        return Err("robigo: url() connections need the system's libcurl (libcurl.so.4)".to_string());
    };
    let curl_url = CString::new(url.as_str()).map_err(|_| "embedded nul in string".to_string())?;
    let Imp::Url(u) = &mut c.imp else { unreachable!() };
    let timeout_secs = if u.timeout == NA_INTEGER { 0 } else { u.timeout };
    let mut stream = CurlStream {
        l,
        hnd: std::ptr::null_mut(),
        mhnd: std::ptr::null_mut(),
        headers: std::ptr::null_mut(),
        buf: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
        pos: 0,
        running: true,
        timeout_secs,
    };
    // SAFETY: `l` is loaded; `stream` owns all curl handles and cleans them up
    // in `Drop` before `stream.buf` is freed.
    #[allow(unsafe_code)]
    unsafe {
        for h in &u.headers {
            let cs = CString::new(h.as_str()).map_err(|_| "embedded nul in string".to_string())?;
            let tmp = (l.slist_append)(stream.headers, cs.as_ptr());
            if tmp.is_null() {
                return Err("allocation of url connection failed".to_string());
            }
            stream.headers = tmp;
        }
        stream.hnd = (l.easy_init)();
        if stream.hnd.is_null() {
            return Err("could not create curl handle".to_string());
        }
        let h = stream.hnd;
        (l.easy_setopt)(h, CURLOPT_URL, curl_url.as_ptr());
        (l.easy_setopt)(h, CURLOPT_FAILONERROR, 1 as c_long);
        curl_common(l, h, true, true, &u.user_agent, u.timeout, u.verbose, u.netrc.as_ref());
        (l.easy_setopt)(h, CURLOPT_NOPROGRESS, 1 as c_long);
        (l.easy_setopt)(h, CURLOPT_TCP_KEEPALIVE, 1 as c_long);
        if !stream.headers.is_null() {
            (l.easy_setopt)(h, CURLOPT_HTTPHEADER, stream.headers);
        }
        (l.easy_setopt)(
            h,
            CURLOPT_WRITEFUNCTION,
            rcv_data as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
        );
        (l.easy_setopt)(h, CURLOPT_WRITEDATA, std::rc::Rc::as_ptr(&stream.buf).cast_mut().cast::<c_void>());
        stream.mhnd = (l.multi_init)();
        if stream.mhnd.is_null() {
            return Err("could not create curl handle".to_string());
        }
        (l.multi_add_handle)(stream.mhnd, h);
    }
    if let Err(e) = stream.fetch_more(allow_intr) {
        return match e {
            UrlFetchErr::Interrupted(_) => Err("interrupted".to_string()),
            UrlFetchErr::Transfer(msg) => Err(msg),
        };
    }
    u.stream = Some(stream);
    c.set_isopen(true);
    c.set_canread(true);
    c.set_canwrite(false);
    c.set_text(!(mode.len() >= 2 && mode.ends_with('b')));
    c.c.save = crate::rconn::NO_SAVE;
    Ok(())
}

// R: connections.c:do_url
pub fn do_url(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "url", 6, true)?;
    let url_bytes = match args.get(cx, 0).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 && v.get(0) != cx.na_string() => {
            let s = robigo_rtbuiltins::coerce::text(v.get(0));
            robigo_rtbuiltins::text::to_native(s, cx.locale())
                .map(|b| b.into_owned())
                .unwrap_or_else(|_| v.get(0).bytes().to_vec())
        }
        _ => return Err(cx.error("invalid 'description' argument")),
    };
    let url = String::from_utf8_lossy(&url_bytes).into_owned();
    let inet = ["http://", "ftp://", "https://", "ftps://"].iter().any(|p| url.starts_with(p));
    let open = match args.get(cx, 1).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 => String::from_utf8_lossy(v.get(0).bytes()).into_owned(),
        _ => return Err(cx.error("invalid 'open' argument")),
    };
    let block = as_logical(cx, args.get(cx, 2));
    if block == NA_INTEGER {
        return Err(cx.error("invalid 'blocking' argument"));
    }
    let enc = match args.get(cx, 3).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 && v.get(0).bytes().len() <= 100 => {
            String::from_utf8_lossy(v.get(0).bytes()).into_owned()
        }
        _ => return Err(cx.error("invalid 'encoding' argument")),
    };
    let cmeth = match args.get(cx, 4).as_vector::<Char<'_>>() {
        Some(v) if !v.is_empty() => String::from_utf8_lossy(v.get(0).bytes()).into_owned(),
        _ => "default".to_string(),
    };
    let meth = cmeth == "libcurl" || cmeth == "default";
    if cmeth == "wininet" {
        return Err(cx.error("method = \"wininet\" is only supported on Windows"));
    }
    let headers: Vec<String> = match args.get(cx, 5).as_vector::<robigo_rtcore::Ref<'_>>() {
        Some(lv) if !lv.is_empty() => match lv.get(0).as_vector::<Char<'_>>() {
            Some(sv) => (0..sv.len()).map(|i| String::from_utf8_lossy(sv.get(i).bytes()).into_owned()).collect(),
            None => Vec::new(),
        },
        _ => Vec::new(),
    };
    if !meth {
        if url.starts_with("ftps://") {
            return Err(cx.error("ftps:// URLs are not supported by this method"));
        }
        if url.starts_with("https://") {
            return Err(cx.error("https:// URLs are not supported by the \"internal\" method"));
        }
    }
    if let Some(rest) = url_bytes.strip_prefix(b"file://") {
        let ncon = next_connection(cx)?;
        let mode = if open.is_empty() { "r" } else { &open };
        let mut con =
            Conn::new("file", rest, mode, Imp::File(FileConn { fp: None, rpos: 0, wpos: 0, last_was_write: false }));
        con.set_blocking(block != 0);
        con.set_encname(&enc);
        con.set_canseek(enc.is_empty() || enc == "native.enc");
        publish(cx, ncon, con, "file", out)?;
        if !open.is_empty() {
            checked_open(cx, ncon)?;
        }
        return Ok(());
    }
    if !inet {
        return Err(cx.error("URL scheme unsupported by this method"));
    }
    if !meth {
        return Err(cx.error("the 'internal' method of url() is defunct for http:// and ftp:// URLs"));
    }
    let opts = read_options(cx)?;
    let ncon = next_connection(cx)?;
    let mode = if open.is_empty() { "r" } else { &open };
    let mut con = Conn::new(
        "url-libcurl",
        &url_bytes,
        mode,
        Imp::Url(UrlConn {
            headers,
            user_agent: opts.user_agent,
            timeout: opts.timeout,
            verbose: opts.verbose,
            netrc: opts.netrc,
            stream: None,
        }),
    );
    con.set_canread(true);
    con.set_canwrite(false);
    con.set_blocking(block != 0);
    con.set_encname(&enc);
    publish(cx, ncon, con, "url", out)?;
    if !open.is_empty() {
        checked_open(cx, ncon)?;
    }
    Ok(())
}

// R: modules/internet/libcurl.c:in_do_curlVersion
pub fn do_curl_version(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "curlVersion", 0, true)?;
    let Some(l) = lib() else {
        return cx.build(out, |cx| cx.mk_string(b"", Encoding::Native));
    };
    // SAFETY: `curl_version_info` returns a pointer to libcurl's static data,
    // whose C strings and NULL-terminated `protocols` array live for the process.
    #[allow(unsafe_code)]
    let info = unsafe {
        let d = (l.version_info)(CURLVERSION_NOW) as *const CurlVersionInfo;
        if d.is_null() {
            None
        } else {
            let d = &*d;
            let cstr = |p: *const c_char| {
                if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
            };
            let ver = cstr(d.version);
            let ssl = if d.ssl_version.is_null() { "none".to_string() } else { cstr(d.ssl_version) };
            let ssh = if d.age >= 3 { cstr(d.libssh_version) } else { String::new() };
            let mut protocols = Vec::new();
            if !d.protocols.is_null() {
                let mut p = d.protocols;
                while !(*p).is_null() {
                    protocols.push(cstr(*p));
                    p = p.add(1);
                }
            }
            Some((ver, ssl, ssh, protocols))
        }
    };
    let Some((ver, ssl, ssh, protocols)) = info else {
        return cx.build(out, |cx| cx.mk_string(b"", Encoding::Native));
    };
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(1)?;
        ans.set(0, cx.mk_char(ver.as_bytes(), Encoding::Native)?);
        let ssl_v = cx.mk_string(ssl.as_bytes(), Encoding::Native)?;
        let ssh_v = cx.mk_string(ssh.as_bytes(), Encoding::Native)?;
        let mut prot_v = cx.alloc_vector::<Char<'_>>(protocols.len())?;
        for (i, p) in protocols.iter().enumerate() {
            prot_v.set(i, cx.mk_char(p.as_bytes(), Encoding::Native)?);
        }
        let mut attrs = Attrs::new();
        attrs.install(Attr { tag: cx.install(b"ssl_version")?, value: ssl_v });
        attrs.install(Attr { tag: cx.install(b"libssh_version")?, value: ssh_v });
        attrs.install(Attr { tag: cx.install(b"protocols")?, value: prot_v.finish().into() });
        attrs.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

struct EasyHandle {
    l: &'static Lib,
    hnd: *mut Curl,
}

impl Drop for EasyHandle {
    fn drop(&mut self) {
        // SAFETY: `self.hnd` is a live easy handle owned by `EasyHandle`.
        #[allow(unsafe_code)]
        unsafe {
            if !self.hnd.is_null() {
                (self.l.easy_cleanup)(self.hnd);
            }
        }
    }
}

// R: main/internet.c:do_curlGetHeaders, modules/internet/libcurl.c:in_do_curlGetHeaders
pub fn do_curl_get_headers(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "curlGetHeaders", 5, true)?;
    let Some(l) = lib() else {
        return Err(cx.error("internet routines cannot be loaded"));
    };
    if args.get(cx, 0).sexptype() != STRSXP || args.get(cx, 0).len() != Some(1) {
        return Err(cx.error("invalid url argument"));
    }
    let url_bytes = robigo_rtbuiltins::text::native_elt(cx, args.root(0), 0)?;
    let url_nul = url_bytes.iter().position(|&b| b == 0).unwrap_or(url_bytes.len());
    let url_c = CString::new(&url_bytes[..url_nul]).expect("no interior NUL");

    let redirect = as_logical(cx, args.get(cx, 1));
    if redirect == NA_INTEGER {
        return Err(cx.error("invalid redirect argument"));
    }
    let verify = as_logical(cx, args.get(cx, 2));
    if verify == NA_INTEGER {
        return Err(cx.error("invalid verify argument"));
    }
    let timeout = as_integer_warn(cx, args.root(3))?;
    if timeout == NA_INTEGER {
        return Err(cx.error("invalid timeout argument"));
    }
    let s_tls = args.root(4);
    let tls_ok = s_tls.bind(cx).as_vector::<Char<'_>>().is_some_and(|v| v.len() == 1 && v.get(0) != cx.na_string());
    if !tls_ok {
        return Err(cx.error("invalid TLS argument"));
    }
    let tls_bytes = robigo_rtbuiltins::text::native_elt(cx, s_tls, 0)?;
    let tls_nul = tls_bytes.iter().position(|&b| b == 0).unwrap_or(tls_bytes.len());
    let tls = &tls_bytes[..tls_nul];

    let opts = read_options(cx)?;

    // Declared BEFORE `easy` so reverse drop order always runs `curl_easy_cleanup`
    // before `headers_buf` or `errbuf` is freed.
    let headers_buf: Box<std::cell::RefCell<Vec<Vec<u8>>>> = Box::new(std::cell::RefCell::new(Vec::new()));
    let mut errbuf = Box::new([0u8; CURL_ERROR_SIZE]);

    // SAFETY: `l` is loaded; `easy` owns the handle and drops BEFORE
    // `headers_buf` and `errbuf`.
    #[allow(unsafe_code)]
    let http_code: c_long = unsafe {
        let hnd = (l.easy_init)();
        if hnd.is_null() {
            return Err(cx.error("could not create curl handle"));
        }
        let easy = EasyHandle { l, hnd };
        (l.easy_setopt)(easy.hnd, CURLOPT_URL, url_c.as_ptr());
        (l.easy_setopt)(easy.hnd, CURLOPT_NOPROGRESS, 1 as c_long);
        (l.easy_setopt)(easy.hnd, CURLOPT_NOBODY, 1 as c_long);
        (l.easy_setopt)(
            easy.hnd,
            CURLOPT_HEADERFUNCTION,
            rcv_headers as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
        );
        (l.easy_setopt)(
            easy.hnd,
            CURLOPT_HEADERDATA,
            (&*headers_buf as *const std::cell::RefCell<Vec<Vec<u8>>>).cast_mut().cast::<c_void>(),
        );
        (l.easy_setopt)(
            easy.hnd,
            CURLOPT_WRITEFUNCTION,
            rcv_body as unsafe extern "C" fn(*const u8, usize, usize, *mut c_void) -> usize,
        );
        curl_common(
            l,
            easy.hnd,
            redirect != 0,
            verify != 0,
            &opts.user_agent,
            opts.timeout,
            opts.verbose,
            opts.netrc.as_ref(),
        );
        if timeout > 0 {
            (l.easy_setopt)(easy.hnd, CURLOPT_TIMEOUT, timeout as c_long);
        }
        if !tls.is_empty() {
            let d = (l.version_info)(CURLVERSION_NOW) as *const CurlVersionInfo;
            let ver_num = if d.is_null() { 0 } else { (*d).version_num };
            if ver_num < 0x07_22_00 {
                let major = (ver_num >> 16) & 0xff;
                let minor = (ver_num >> 8) & 0xff;
                return Err(cx.error(&format!("TLS argument is unsupported in this libcurl version {major}.{minor}")));
            }
            let tls_ver = match tls {
                b"1.0" => CURL_SSLVERSION_TLSV1_0,
                b"1.1" => CURL_SSLVERSION_TLSV1_1,
                b"1.2" => CURL_SSLVERSION_TLSV1_2,
                b"1.3" if ver_num >= 0x07_34_00 => CURL_SSLVERSION_TLSV1_3,
                _ => return Err(cx.error("invalid TLS argument")),
            };
            (l.easy_setopt)(easy.hnd, CURLOPT_SSLVERSION, tls_ver);
        }
        errbuf[0] = 0;
        (l.easy_setopt)(easy.hnd, CURLOPT_ERRORBUFFER, errbuf.as_mut_ptr().cast::<c_char>());
        let ret = (l.easy_perform)(easy.hnd);
        if ret != CURLE_OK {
            if errbuf[0] != 0 {
                let msg = CStr::from_bytes_until_nul(&errbuf[..])
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| String::from_utf8_lossy(&errbuf[..]).into_owned());
                return Err(cx.error(&format!("libcurl error code {ret}:\n\t{msg}\n")));
            } else if ret == CURLE_SSL_CACERT_BADFILE {
                return Err(
                    cx.error(&format!("libcurl error code {ret}:\n\tunable to access SSL/TLS CA certificates\n"))
                );
            } else {
                return Err(cx.error(&format!("libcurl error code {ret}\n")));
            }
        }
        let mut code: c_long = 0;
        (l.easy_getinfo)(easy.hnd, CURLINFO_RESPONSE_CODE, &mut code as *mut c_long);
        drop(easy);
        code
    };

    let headers = headers_buf.into_inner();
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(headers.len())?;
        for (i, line) in headers.iter().enumerate() {
            ans.set(i, cx.mk_char(line, Encoding::Native)?);
        }
        let status = cx.alloc_copy(&[http_code as i32])?.finish().into();
        let mut attrs = Attrs::new();
        attrs.install(Attr { tag: cx.install(b"status")?, value: status });
        attrs.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

struct Download {
    l: &'static Lib,
    headers: *mut c_void,
    mhnd: *mut CurlM,
    hnd: Vec<*mut Curl>,
    out: Vec<*mut c_void>,
    errs: Box<[c_int]>,
    paths: Vec<CString>,
    delete_failed: bool,
}

impl Download {
    #[allow(unsafe_code)]
    unsafe fn cleanup_url(&mut self, i: usize) {
        // SAFETY: `hnd[i]` and `out[i]` are null or created by `add_url`.
        unsafe {
            let l = self.l;
            if !self.out[i].is_null() {
                libc::fclose(self.out[i].cast());
                self.out[i] = std::ptr::null_mut();
                let mut dl: i64 = 0;
                (l.easy_getinfo)(self.hnd[i], CURLINFO_SIZE_DOWNLOAD_T, &mut dl as *mut i64);
                if self.delete_failed {
                    let mut status: c_long = 0;
                    (l.easy_getinfo)(self.hnd[i], CURLINFO_RESPONSE_CODE, &mut status as *mut c_long);
                    if status != 200 && dl == 0 {
                        #[cfg(unix)]
                        libc::unlink(self.paths[i].as_ptr());
                        #[cfg(not(unix))]
                        libc::remove(self.paths[i].as_ptr());
                    }
                }
                (l.multi_remove_handle)(self.mhnd, self.hnd[i]);
            }
            if !self.hnd[i].is_null() {
                (l.easy_cleanup)(self.hnd[i]);
                self.hnd[i] = std::ptr::null_mut();
            }
        }
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        // SAFETY: `Download` owns all handles and releases each once.
        #[allow(unsafe_code)]
        unsafe {
            for i in 0..self.hnd.len() {
                self.cleanup_url(i);
            }
            if !self.mhnd.is_null() {
                (self.l.multi_cleanup)(self.mhnd);
            }
            if !self.headers.is_null() {
                (self.l.slist_free_all)(self.headers);
            }
        }
    }
}

// R: modules/internet/libcurl.c:in_do_curlDownload
pub fn do_curldownload(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "curlDownload", 6, true)?;
    let urls: Vec<CString> = match args.get(cx, 0).as_vector::<Char<'_>>() {
        Some(sv) if !sv.is_empty() => {
            (0..sv.len()).map(|i| CString::new(sv.get(i).bytes()).unwrap_or_default()).collect()
        }
        _ => return Err(cx.error("invalid 'url' argument")),
    };
    let nurls = urls.len();
    let single = nurls == 1;
    const MAX_CONCURRENT_URLS: usize = 15;
    let raw_files: Vec<Vec<u8>> = match args.get(cx, 1).as_vector::<Char<'_>>() {
        Some(sv) if !sv.is_empty() => (0..sv.len()).map(|i| sv.get(i).bytes().to_vec()).collect(),
        _ => return Err(cx.error("invalid 'destfile' argument")),
    };
    if raw_files.len() != nurls {
        return Err(cx.error("lengths of 'url' and 'destfile' must match"));
    }
    let quiet = as_logical(cx, args.get(cx, 2));
    if quiet == NA_INTEGER {
        return Err(cx.error("invalid 'quiet' argument"));
    }
    let mode_str = match args.get(cx, 3).as_vector::<Char<'_>>() {
        Some(sv) if sv.len() == 1 => String::from_utf8_lossy(sv.get(0).bytes()).into_owned(),
        _ => return Err(cx.error("invalid 'mode' argument")),
    };
    let cache_ok = as_logical(cx, args.get(cx, 4));
    if cache_ok == NA_INTEGER {
        return Err(cx.error("invalid 'cacheOK' argument"));
    }
    let hdr_type = args.get(cx, 5).sexptype();
    let header_strs: Vec<CString> = if hdr_type == NILSXP {
        Vec::new()
    } else if let Some(sv) = args.get(cx, 5).as_vector::<Char<'_>>() {
        (0..sv.len()).map(|i| CString::new(sv.get(i).bytes()).unwrap_or_default()).collect()
    } else {
        return Err(cx.error("invalid 'headers' argument"));
    };
    let Some(l) = lib() else {
        #[cfg(windows)]
        return Err(cx.error("robigo: download.file(method = \"libcurl\") needs the system's libcurl (libcurl.dll)"));
        #[cfg(not(windows))]
        return Err(cx.error("robigo: download.file(method = \"libcurl\") needs the system's libcurl (libcurl.so.4)"));
    };
    let opts = read_options(cx)?;
    let timeout_secs = if opts.timeout == NA_INTEGER { 0 } else { opts.timeout };
    let mode_c = CString::new(mode_str.as_str()).unwrap_or_default();
    let paths: Vec<CString> =
        raw_files.iter().map(|f| CString::new(expand_file_name(f).0).unwrap_or_default()).collect();
    // Declared BEFORE `d` so Rust's reverse-declaration drop order cleans up
    // `Download`'s curl handles before any callback state is freed.
    // Interior mutability (`Cell` / `RefCell`) avoids aliasing UB with curl callbacks.
    let current_time: Box<std::cell::Cell<f64>> = Box::new(std::cell::Cell::new(now()));
    let single_prog = Box::new(std::cell::RefCell::new(SingleProgress {
        hnd: std::ptr::null_mut(),
        out: String::new(),
        total: 0.0,
        ndashes: 0,
    }));
    let multi_to: Box<[MultiTimeout]> = (0..nurls)
        .map(|_| MultiTimeout {
            tstart: std::cell::Cell::new(0.0),
            current_time: (&*current_time) as *const std::cell::Cell<f64>,
            timeout_secs,
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let mut d = Download {
        l,
        headers: std::ptr::null_mut(),
        mhnd: std::ptr::null_mut(),
        hnd: vec![std::ptr::null_mut(); nurls],
        out: vec![std::ptr::null_mut(); nurls],
        errs: vec![0; nurls].into_boxed_slice(),
        paths,
        delete_failed: mode_str.contains('w'),
    };

    // SAFETY: `l` is loaded, `d` owns all handles and drops BEFORE
    // `single_prog`/`multi_to`/`current_time`.
    #[allow(unsafe_code)]
    unsafe {
        for h in &header_strs {
            let tmp = (l.slist_append)(d.headers, h.as_ptr());
            if tmp.is_null() {
                return Err(cx.error("out of memory"));
            }
            d.headers = tmp;
        }
        if cache_ok == 0 {
            let tmp = (l.slist_append)(d.headers, c"Pragma: no-cache".as_ptr());
            if tmp.is_null() {
                return Err(cx.error("out of memory"));
            }
            d.headers = tmp;
        }
        d.mhnd = (l.multi_init)();
        if d.mhnd.is_null() {
            return Err(cx.error("could not create curl handle"));
        }
        (l.multi_setopt)(d.mhnd, CURLMOPT_MAX_HOST_CONNECTIONS, 6 as c_long);

        let add_url = |cx: &mut Cx,
                       k: usize,
                       mustwork: bool,
                       d: &mut Download,
                       single_prog: &std::cell::RefCell<SingleProgress>,
                       multi_to: &[MultiTimeout]|
         -> RResult<bool> {
            let url = &urls[k];
            d.hnd[k] = (l.easy_init)();
            if d.hnd[k].is_null() {
                if mustwork {
                    d.errs[k] += 1;
                    cx.warning("could not create curl handle")?;
                }
                return Ok(false);
            }
            let h = d.hnd[k];
            (l.easy_setopt)(h, CURLOPT_URL, url.as_ptr());
            (l.easy_setopt)(h, CURLOPT_FAILONERROR, 1 as c_long);
            (l.easy_setopt)(h, CURLOPT_PIPEWAIT, 1 as c_long);
            curl_common(l, h, true, true, &opts.user_agent, opts.timeout, opts.verbose, opts.netrc.as_ref());
            (l.easy_setopt)(h, CURLOPT_TCP_KEEPALIVE, 1 as c_long);
            (l.easy_setopt)(h, CURLOPT_HTTPHEADER, d.headers);
            let file = &d.paths[k];
            #[allow(clippy::disallowed_methods)] // inputs: recorded by note_fopen below
            let out = libc::fopen(file.as_ptr(), mode_c.as_ptr());
            robigo_inputs::note_fopen(file, &mode_c, !out.is_null());
            d.out[k] = out.cast();
            if d.out[k].is_null() {
                (l.easy_cleanup)(d.hnd[k]);
                d.hnd[k] = std::ptr::null_mut();
                if mustwork {
                    let e = std::io::Error::last_os_error();
                    d.errs[k] += 1;
                    cx.warning(&format!(
                        "URL {}: cannot open destfile '{}', reason '{}'",
                        url.to_string_lossy(),
                        file.to_string_lossy(),
                        strerror(&e)
                    ))?;
                }
                return Ok(false);
            }
            (l.easy_setopt)(h, CURLOPT_WRITEDATA, d.out[k]);
            (l.multi_add_handle)(d.mhnd, h);
            (l.easy_setopt)(h, CURLOPT_PRIVATE, d.errs.as_mut_ptr().add(k) as *mut c_void);
            if quiet == 0 && single {
                {
                    let mut sp = single_prog.borrow_mut();
                    sp.hnd = h;
                    sp.total = 0.0;
                    sp.ndashes = 0;
                }
                (l.easy_setopt)(h, CURLOPT_NOPROGRESS, 0 as c_long);
                (l.easy_setopt)(
                    h,
                    CURLOPT_XFERINFOFUNCTION,
                    progress_single as unsafe extern "C" fn(*mut c_void, i64, i64, i64, i64) -> c_int,
                );
                (l.easy_setopt)(
                    h,
                    CURLOPT_XFERINFODATA,
                    (single_prog as *const std::cell::RefCell<SingleProgress>).cast_mut().cast::<c_void>(),
                );
            } else if quiet != 0 && single {
                (l.easy_setopt)(h, CURLOPT_NOPROGRESS, 1 as c_long);
            } else {
                (l.easy_setopt)(h, CURLOPT_NOPROGRESS, 0 as c_long);
                (l.easy_setopt)(h, CURLOPT_TIMEOUT, 0 as c_long);
                let mt_ptr = multi_to.as_ptr().add(k).cast_mut().cast::<c_void>();
                (l.easy_setopt)(
                    h,
                    CURLOPT_XFERINFOFUNCTION,
                    progress_multi as unsafe extern "C" fn(*mut c_void, i64, i64, i64, i64) -> c_int,
                );
                (l.easy_setopt)(h, CURLOPT_XFERINFODATA, mt_ptr);
                (l.easy_setopt)(
                    h,
                    CURLOPT_PREREQFUNCTION,
                    prereq_multi as unsafe extern "C" fn(*mut c_void, *mut c_char, *mut c_char, c_int, c_int) -> c_int,
                );
                (l.easy_setopt)(h, CURLOPT_PREREQDATA, mt_ptr);
            }
            if quiet == 0 {
                cx.reprintf(format!("trying URL '{}'\n", url.to_string_lossy()).as_bytes());
            }
            Ok(true)
        };

        let close_finished = |cx: &mut Cx, d: &mut Download| -> RResult<()> {
            loop {
                let mut nmsg: c_int = 0;
                let msg = (l.multi_info_read)(d.mhnd, &mut nmsg);
                if msg.is_null() {
                    break;
                }
                let mut url_errs: *mut c_int = std::ptr::null_mut();
                (l.easy_getinfo)((*msg).easy_handle, CURLINFO_PRIVATE, &mut url_errs as *mut *mut c_int);
                let k = url_errs.offset_from(d.errs.as_ptr()) as usize;
                if (*msg).result != 0 {
                    let m = format_url_error(l, &*msg, timeout_secs);
                    cx.warning(&m)?;
                }
                d.cleanup_url(k);
                if nmsg <= 0 {
                    break;
                }
            }
            Ok(())
        };

        let flush_prog = |cx: &mut Cx, sp: &std::cell::RefCell<SingleProgress>| {
            let mut sp = sp.borrow_mut();
            if !sp.out.is_empty() {
                cx.reprintf(sp.out.as_bytes());
                sp.out.clear();
            }
        };

        let mut next_url = 0usize;
        let mut added_first = false;
        while next_url < nurls {
            let k = next_url;
            next_url += 1;
            if add_url(cx, k, true, &mut d, &single_prog, &multi_to)? {
                added_first = true;
                break;
            }
        }
        if !added_first {
            return cx.build_scalar(out, 1i32);
        }
        let mut added = 0;
        while added < MAX_CONCURRENT_URLS - 1 && next_url < nurls {
            if add_url(cx, next_url, false, &mut d, &single_prog, &multi_to)? {
                next_url += 1;
                added += 1;
            } else {
                break;
            }
        }

        let mut still_running: c_int = 0;
        let mut repeats = 0;
        (l.multi_perform)(d.mhnd, &mut still_running);
        flush_prog(cx, &single_prog);
        loop {
            if cx.take_user_interrupt() {
                drop(d);
                return Err(crate::conditions::onintr_no_resume(cx));
            }
            if !single {
                current_time.set(now());
            }
            let mut numfds: c_int = 0;
            let mc = (l.multi_wait)(d.mhnd, std::ptr::null_mut(), 0, 100, &mut numfds);
            if mc != 0 {
                cx.warning(&format!("curl_multi_wait() failed, code {mc}"))?;
                break;
            }
            if numfds == 0 {
                if repeats > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                repeats += 1;
            } else {
                repeats = 0;
            }
            if cx.take_user_interrupt() {
                drop(d);
                return Err(crate::conditions::onintr_no_resume(cx));
            }
            if !single {
                current_time.set(now());
            }
            (l.multi_perform)(d.mhnd, &mut still_running);
            flush_prog(cx, &single_prog);
            if !single {
                close_finished(cx, &mut d)?;
            }
            if still_running == 0 {
                while next_url < nurls {
                    let k = next_url;
                    next_url += 1;
                    if add_url(cx, k, true, &mut d, &single_prog, &multi_to)? {
                        still_running += 1;
                        break;
                    }
                }
            }
            let cap = MAX_CONCURRENT_URLS.saturating_sub(still_running as usize);
            let mut added = 0;
            while added < cap && next_url < nurls {
                if add_url(cx, next_url, false, &mut d, &single_prog, &multi_to)? {
                    next_url += 1;
                    added += 1;
                } else {
                    break;
                }
            }
            if !single {
                current_time.set(now());
            }
            (l.multi_perform)(d.mhnd, &mut still_running);
            flush_prog(cx, &single_prog);
            if still_running == 0 && next_url >= nurls {
                break;
            }
        }
        if single_prog.borrow().total > 0.0 {
            single_prog.borrow_mut().out.push('\n');
        }
        flush_prog(cx, &single_prog);
        let mut status: c_long = 0;
        if single {
            (l.easy_getinfo)(d.hnd[0], CURLINFO_RESPONSE_CODE, &mut status as *mut c_long);
            let mut dl: i64 = 0;
            (l.easy_getinfo)(d.hnd[0], CURLINFO_SIZE_DOWNLOAD_T, &mut dl as *mut i64);
            if quiet == 0 && status == 200 {
                if dl > 1024 * 1024 {
                    cx.reprintf(format!("downloaded {:.1} MB\n\n", dl as f64 / 1024.0 / 1024.0).as_bytes());
                } else if dl > 10240 {
                    cx.reprintf(format!("downloaded {} KB\n\n", (dl as f64 / 1024.0) as i32).as_bytes());
                } else {
                    cx.reprintf(format!("downloaded {} bytes\n\n", dl as i32).as_bytes());
                }
            }
            let mut cl: i64 = -1;
            (l.easy_getinfo)(d.hnd[0], CURLINFO_CONTENT_LENGTH_DOWNLOAD_T, &mut cl as *mut i64);
            if cl >= 0 && dl != cl {
                cx.warning(&format!("downloaded length {dl} != reported length {cl}"))?;
            }
        }
        close_finished(cx, &mut d)?;
        let n_err = d.errs.iter().filter(|&&e| e != 0).count();
        let url0 = urls[0].to_string_lossy().into_owned();
        if !single {
            if n_err == nurls {
                return Err(cx.error("cannot download any files"));
            } else if n_err > 0 {
                cx.warning("some files were not downloaded")?;
            }
        } else if n_err > 0 {
            return Err(cx.error(&if status != 200 {
                format!("cannot open URL '{url0}'")
            } else {
                format!("download from '{url0}' failed")
            }));
        }
        if nurls > 1 {
            let retvals: Vec<i32> = d.errs.iter().map(|&e| i32::from(e != 0)).collect();
            cx.build(out, |cx| {
                let mut v = cx.alloc_copy(&[0i32])?;
                let rv = cx.alloc_copy(&retvals)?.finish().into();
                let mut attrs = Attrs::new();
                attrs.install(Attr { tag: cx.install(b"retvals")?, value: rv });
                attrs.apply(cx, &mut v)?;
                Ok(v.finish().into())
            })
        } else {
            cx.build_scalar(out, 0i32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::lib;
    use robigo_rtcore::{OwnedIsolate, Ref, View};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn new_iso() -> OwnedIsolate {
        let mut iso = OwnedIsolate::new();
        crate::install(iso.cx());
        iso
    }

    fn eval_str(iso: &mut OwnedIsolate, src: &str) -> Result<(Vec<String>, Option<i32>, bool), String> {
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let ex = s.out(cx);
            let exr = ex.root();
            if let Err(e) = crate::lower::parse(cx, src, ex) {
                let (v, _, _) = cx.exit_objects(&e);
                let msg = match v.as_vector::<robigo_rtcore::Char<'_>>() {
                    Some(sv) if sv.len() == 1 => String::from_utf8_lossy(sv.get(0).bytes()).into_owned(),
                    _ => format!("<parse exit {:?}>", cx.exit_info(&e)),
                };
                cx.resolve_exit(e, None);
                return Err(msg);
            }
            let n = exr.bind(cx).as_vector::<Ref<'_>>().unwrap().len();
            let g = s.root(cx, cx.global_env());
            let base = s.root(cx, cx.base_env());
            let mut out_strs = Vec::new();
            let mut out_status = None;
            let mut out_vis = true;
            for i in 0..n {
                let e = s.root(cx, exr.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                let out = s.out(cx);
                let v = out.root();
                let mut err_msg = None;
                let done = cx
                    .toplevel(g, base, |cx| match crate::eval(cx, e, g, out) {
                        Ok(()) => {
                            out_vis = cx.visible();
                            Ok(())
                        }
                        Err(err) => {
                            let (ev, _, _) = cx.exit_objects(&err);
                            err_msg = Some(match ev.as_vector::<robigo_rtcore::Char<'_>>() {
                                Some(sv) if sv.len() == 1 => String::from_utf8_lossy(sv.get(0).bytes()).into_owned(),
                                _ => format!("<exit {:?}>", cx.exit_info(&err)),
                            });
                            Err(err)
                        }
                    })
                    .expect("an exit that passed the top level");
                if !done {
                    return Err(err_msg.unwrap_or_default());
                }
                out_strs = match v.bind(cx).view() {
                    View::Str(sv) => {
                        (0..sv.len()).map(|j| String::from_utf8_lossy(sv.get(j).bytes()).into_owned()).collect()
                    }
                    _ => Vec::new(),
                };
                out_status =
                    robigo_rtbuiltins::attrib::get_value(v.bind(cx), b"status").and_then(|st| match st.view() {
                        View::Int(iv) if !iv.is_empty() => Some(iv.get(0)),
                        _ => None,
                    });
            }
            Ok((out_strs, out_status, out_vis))
        })
    }

    #[test]
    fn curl_get_headers_arg_validation() {
        let mut iso = new_iso();
        if lib().is_none() {
            let err = eval_str(&mut iso, r#".Internal(curlGetHeaders("http://127.0.0.1/", TRUE, TRUE, 0L, ""))"#)
                .unwrap_err();
            assert_eq!(err, "internet routines cannot be loaded");
            return;
        }
        let cases = [
            (r#".Internal(curlGetHeaders(123L, TRUE, TRUE, 0L, ""))"#, "invalid url argument"),
            (
                r#".Internal(curlGetHeaders(.Internal(vector("character", 0L)), TRUE, TRUE, 0L, ""))"#,
                "invalid url argument",
            ),
            (r#".Internal(curlGetHeaders(c("a", "b"), TRUE, TRUE, 0L, ""))"#, "invalid url argument"),
            (r#".Internal(curlGetHeaders("http://127.0.0.1/", NA, TRUE, 0L, ""))"#, "invalid redirect argument"),
            (
                r#".Internal(curlGetHeaders("http://127.0.0.1/", .Internal(vector("logical", 0L)), TRUE, 0L, ""))"#,
                "invalid redirect argument",
            ),
            (r#".Internal(curlGetHeaders("http://127.0.0.1/", TRUE, NA, 0L, ""))"#, "invalid verify argument"),
            (
                r#".Internal(curlGetHeaders("http://127.0.0.1/", TRUE, TRUE, NA_integer_, ""))"#,
                "invalid timeout argument",
            ),
            (
                r#".Internal(curlGetHeaders("http://127.0.0.1/", TRUE, TRUE, 0L, NA_character_))"#,
                "invalid TLS argument",
            ),
            (r#".Internal(curlGetHeaders("http://127.0.0.1/", TRUE, TRUE, 0L, 123L))"#, "invalid TLS argument"),
            (
                r#".Internal(curlGetHeaders("http://127.0.0.1/", TRUE, TRUE, 0L, .Internal(vector("character", 0L))))"#,
                "invalid TLS argument",
            ),
            (r#".Internal(curlGetHeaders("http://127.0.0.1/", TRUE, TRUE, 0L, "9.9"))"#, "invalid TLS argument"),
        ];
        for (code, expected) in cases {
            let err = eval_str(&mut iso, code).unwrap_err();
            assert_eq!(err, expected, "for `{code}`");
        }
    }

    #[test]
    fn curl_get_headers_loopback_head_and_status() {
        if lib().is_none() {
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = [0u8; 2048];
            let n = stream.read(&mut req).unwrap_or(0);
            let req_str = String::from_utf8_lossy(&req[..n]).into_owned();
            let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Robigo-Test: hello\r\nContent-Length: 42\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            req_str
        });

        let mut iso = new_iso();
        let code = format!(r#".Internal(curlGetHeaders("http://{addr}/ping", TRUE, TRUE, 5L, ""))"#);
        let (headers, status, vis) = eval_str(&mut iso, &code).unwrap();
        let req_str = server.join().unwrap();

        assert!(vis, "curlGetHeaders() must be visible (eval = 11)");
        assert!(req_str.starts_with("HEAD /ping "), "expected HEAD request (CURLOPT_NOBODY), got: {req_str}");
        assert_eq!(status, Some(200));
        assert!(headers.iter().any(|h| h == "HTTP/1.1 200 OK\r\n"), "headers: {headers:?}");
        assert!(headers.iter().any(|h| h == "X-Robigo-Test: hello\r\n"), "headers: {headers:?}");
    }

    #[test]
    fn curl_get_headers_loopback_redirect_handling() {
        if lib().is_none() {
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // Serve 3 connections: 1 for redirect=FALSE (/start), 2 for redirect=TRUE (/start -> /final).
        let server = thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let first_line = String::from_utf8_lossy(&req[..n]).lines().next().unwrap_or("").to_string();
                let resp = if first_line.contains(" /start ") {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                } else {
                    "HTTP/1.1 200 OK\r\nX-Final: yes\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                };
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let mut iso = new_iso();
        // redirect = FALSE stops at 302.
        let (h_no, st_no, _) =
            eval_str(&mut iso, &format!(r#".Internal(curlGetHeaders("http://{addr}/start", FALSE, TRUE, 5L, ""))"#))
                .unwrap();
        assert_eq!(st_no, Some(302));
        assert!(h_no.iter().any(|h| h == "HTTP/1.1 302 Found\r\n"), "h_no: {h_no:?}");
        assert!(!h_no.iter().any(|h| h == "X-Final: yes\r\n"), "h_no: {h_no:?}");

        // redirect = TRUE follows 302 -> 200 and collects both sets of headers.
        let (h_yes, st_yes, _) =
            eval_str(&mut iso, &format!(r#".Internal(curlGetHeaders("http://{addr}/start", TRUE, TRUE, 5L, ""))"#))
                .unwrap();
        assert_eq!(st_yes, Some(200));
        assert!(h_yes.iter().any(|h| h == "HTTP/1.1 302 Found\r\n"), "h_yes: {h_yes:?}");
        assert!(h_yes.iter().any(|h| h == "HTTP/1.1 200 OK\r\n"), "h_yes: {h_yes:?}");
        assert!(h_yes.iter().any(|h| h == "X-Final: yes\r\n"), "h_yes: {h_yes:?}");

        server.join().unwrap();
    }

    #[test]
    fn curl_get_headers_error_formatting() {
        if lib().is_none() {
            return;
        }
        // Bind then drop to obtain an unbound loopback port.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let mut iso = new_iso();
        let err = eval_str(&mut iso, &format!(r#".Internal(curlGetHeaders("http://{addr}/", FALSE, FALSE, 2L, ""))"#))
            .unwrap_err();
        assert!(err.starts_with("libcurl error code "), "unexpected error: {err}");
    }
}
