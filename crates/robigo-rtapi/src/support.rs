//! Supporting C API exports for `grDevices.so` and `graphics.so`:
//! per-isolate globals (`R_Home`, `R_TempDir`, `R_Visible`, `OutDec`,
//! `R_print`, `utf8locale`, `known_to_be_latin1`, `R_interrupts_*`,
//! `max_contour_segments`), file/pipe/gz/temp helpers, UTF-8/MBCS/iconv
//! helpers, numeric sorting, `formatReal`/`EncodeReal0` formatting, and
//! headless X11/Cairo stubs.
//!
//! All mutable state is isolate-local in [`SupportState`] (`Cx::ext`, L6),
//! initialized lazily on first call so `--vanilla -e 1` pays zero overhead.

use crate::entry;
use robigo_rtcore::clib::{os_bytes, os_from_bytes};
use robigo_rtcore::{Cx, Encoding, Rcomplex, Sexp};
use robigo_text::PrintParams;
use robigo_text::num::{self, RealFormat};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicU64, Ordering};

/// Per-isolate backing state for C globals and scratch buffers (L6).
pub(crate) struct SupportState {
    r_home: RefCell<Option<CString>>,
    r_tempdir: RefCell<Option<CString>>,
    out_dec: RefCell<CString>,
    locale_charset: RefCell<CString>,
    r_visible: Box<Cell<c_int>>,
    encode_buf: RefCell<Vec<u8>>,
    /// Interned NUL-terminated C strings for native `gettext`/`dgettext`/
    /// `bindtextdomain`/`textdomain`: heap buffers stay at stable addresses
    /// for the isolate's lifetime.
    gettext_strings: RefCell<HashSet<Box<CStr>>>,
}

impl SupportState {
    fn new() -> Self {
        Self {
            r_home: RefCell::new(None),
            r_tempdir: RefCell::new(None),
            out_dec: RefCell::new(CString::new(".").unwrap()),
            locale_charset: RefCell::new(CString::new("UTF-8").unwrap()),
            r_visible: Box::new(Cell::new(1)),
            encode_buf: RefCell::new(Vec::with_capacity(256)),
            gettext_strings: RefCell::new(HashSet::new()),
        }
    }
}

fn intern_gettext_cstr(cx: &Cx, bytes: &[u8]) -> *mut c_char {
    let clean = robigo_rtcore::c_str_bytes(bytes);
    let cstr = CString::new(clean).unwrap_or_else(|_| CString::new("").unwrap()).into_boxed_c_str();
    let st = state(cx);
    let mut set = st.gettext_strings.borrow_mut();
    if let Some(existing) = set.get(cstr.as_ref()) {
        return existing.as_ptr().cast_mut();
    }
    let ptr = cstr.as_ptr().cast_mut();
    set.insert(cstr);
    ptr
}

/// Lazy per-isolate slot so `SupportState` is only allocated on first use
/// (zero startup cost on `--vanilla -e 1`) and accessible from `&Cx` leaves.
struct SupportSlot(OnceCell<Box<SupportState>>);
robigo_rtcore::impl_rebuilt_ext!(SupportSlot);

pub(crate) fn is_initialized(cx: &Cx) -> bool {
    cx.ext::<SupportSlot>().and_then(|s| s.0.get()).is_some()
}

#[inline(always)]
pub(crate) fn install(cx: &mut Cx) {
    cx.set_ext(SupportSlot(OnceCell::new()));
}

fn state(cx: &Cx) -> &SupportState {
    cx.ext::<SupportSlot>()
        .expect("robigo-rtapi: support::install() was not called")
        .0
        .get_or_init(|| Box::new(SupportState::new()))
}

/// Sync `R_Visible` from `cx.visible()` before entering native code or after returning.
pub(crate) fn sync_visible_to_c(cx: &mut Cx) {
    if let Some(st) = cx.ext::<SupportSlot>().and_then(|s| s.0.get()) {
        st.r_visible.set(cx.visible() as c_int);
    }
}

/// Sync `R_Visible` back to `cx.set_visible(...)` if `SupportState` was touched.
pub(crate) fn sync_visible_from_c(cx: &mut Cx) {
    if let Some(v) = cx.ext::<SupportSlot>().and_then(|s| s.0.get()).map(|st| st.r_visible.get() != 0) {
        cx.set_visible(v);
    }
}

fn print_params_from_c(cx: &Cx) -> PrintParams<'static> {
    // SAFETY: `r_print_ptr` is isolate-local on this isolate's thread.
    let pd = unsafe { &*crate::sysutils::r_print_ptr(cx) };
    PrintParams {
        digits: pd.digits.clamp(1, 22),
        scipen: pd.scipen,
        na_width: pd.na_width.max(2),
        na_width_noquote: pd.na_width_noquote.max(2),
        ..PrintParams::DEFAULT
    }
}

/// `R_opendir`'s (api.c) directory listed: recorded as a start's input
/// (robigo-inputs) before the C library lists it.
///
/// # Safety
/// `name` is null or a NUL-terminated string.
pub(crate) unsafe extern "C" fn robigo_rtapi_note_dir_listed(name: *const c_char) {
    if name.is_null() || !robigo_inputs::recording() {
        return;
    }
    // SAFETY: the caller's contract: a NUL-terminated string.
    let n = unsafe { CStr::from_ptr(name) };
    robigo_inputs::note_dir_listed(std::path::Path::new(&*os_from_bytes(n.to_bytes())));
}

// ---- Per-isolate C global getters (leaf) ------------------------------------

/// `R_Home`: returns a NUL-terminated path to `R_HOME`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_R_Home() -> *const c_char {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let st = state(cx);
            let mut slot = st.r_home.borrow_mut();
            if slot.is_none() {
                let bytes =
                    robigo_inputs::var_os("R_HOME").map(|v| os_bytes(v.as_os_str()).to_vec()).unwrap_or_default();
                let clean: Vec<u8> = bytes.into_iter().take_while(|&b| b != 0).collect();
                *slot = Some(CString::new(clean).unwrap_or_else(|_| CString::new("").unwrap()));
            }
            slot.as_ref().unwrap().as_ptr()
        })
    }
}

/// `R_TempDir`: returns a NUL-terminated path to the isolate's tempdir.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_R_TempDir() -> *const c_char {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let dir = cx.temp_dir().unwrap_or_else(|| os_bytes(robigo_inputs::temp_dir().as_os_str()).to_vec());
            let st = state(cx);
            let mut slot = st.r_tempdir.borrow_mut();
            let clean: Vec<u8> = dir.into_iter().take_while(|&b| b != 0).collect();
            let need_update = slot.as_ref().is_none_or(|c| c.as_bytes() != clean.as_slice());
            if need_update {
                *slot = Some(CString::new(clean).unwrap_or_else(|_| CString::new("/tmp").unwrap()));
            }
            slot.as_ref().unwrap().as_ptr()
        })
    }
}

/// `R_Visible`: lvalue pointer to isolate-local visibility flag.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_R_Visible() -> *mut c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let vis = cx.visible() as c_int;
            let st = state(cx);
            st.r_visible.set(vis);
            st.r_visible.as_ptr()
        })
    }
}

/// `utf8locale`: whether the isolate's locale is UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_utf8locale() -> c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.locale().utf8 as c_int) }
}

/// `known_to_be_latin1`: always FALSE on UTF-8/C Linux.
#[unsafe(no_mangle)]
pub extern "C" fn robigo_rtapi_known_to_be_latin1() -> c_int {
    0
}

/// `OutDec`: returns the current `getOption("OutDec")` string (default `"."`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_OutDec() -> *const c_char {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let st = state(cx);
            st.out_dec.borrow().as_ptr()
        })
    }
}

/// `R_interrupts_suspended`: per-isolate lvalue pointer for `Defn.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_R_interrupts_suspended() -> *mut c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.intr_suspended_ptr()) }
}

/// `R_interrupts_pending`: per-isolate lvalue pointer for `Defn.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_R_interrupts_pending() -> *mut c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.intr_pending_ptr()) }
}

/// Whether `x` is one of the process-shared immutable objects (`shared.rs`),
/// guarded by header-mutating C writers in `api.c` (`#1272`).
pub(crate) unsafe extern "C" fn robigo_rtapi_is_shared(x: robigo_rtcore::Sexp) -> c_int {
    if x.is_null() {
        return 0;
    }
    // SAFETY: `x` is a live SEXP passed from `api.c` after its `ROBIGO_FLAG_IMMORTAL` check.
    c_int::from(unsafe { x.heap_id() }.is_shared())
}

/// `max_contour_segments`: default 25000 (updated via `options(max.contour.segments = ...)`).
// R: options.c:max_contour_segments
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_max_contour_segments() -> c_uint {
    25000
}

// ---- File, pipe, system, tmpnam, gzip ---------------------------------------

/// `R_fopen(filename, mode)`.
// R: sysutils.c:R_fopen
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_fopen(filename: *const c_char, mode: *const c_char) -> *mut libc::FILE {
    if filename.is_null() || mode.is_null() {
        return std::ptr::null_mut();
    }
    #[allow(clippy::disallowed_methods)] // inputs: recorded by note_fopen below
    // SAFETY: C's contract: NUL-terminated strings.
    let f = unsafe { libc::fopen(filename, mode) };
    if robigo_inputs::recording() {
        // SAFETY: C's contract: NUL-terminated strings.
        let (path, m) = unsafe { (CStr::from_ptr(filename), CStr::from_ptr(mode)) };
        robigo_inputs::note_fopen(path, m, !f.is_null());
    }
    f
}

/// `R_popen(command, type)`.
// R: unix/sys-unix.c:R_popen
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_popen(command: *const c_char, mode: *const c_char) -> *mut libc::FILE {
    if command.is_null() || mode.is_null() {
        return std::ptr::null_mut();
    }
    robigo_inputs::volatile(
        robigo_inputs::Kind::Child,
        robigo_inputs::Why::blocks("R_popen(): a C package's child process"),
    );
    #[cfg(unix)]
    #[allow(clippy::disallowed_methods)] // inputs: recorded as volatile above
    // SAFETY: C's contract: NUL-terminated strings.
    let f = unsafe { libc::popen(command, mode) };
    #[cfg(windows)]
    let f = {
        unsafe extern "C" {
            fn _popen(command: *const c_char, mode: *const c_char) -> *mut libc::FILE;
        }
        // SAFETY: C's contract: NUL-terminated strings.
        unsafe { _popen(command, mode) }
    };
    #[cfg(not(any(unix, windows)))]
    let f = {
        robigo_rtcore::clib::set_errno(libc::ENOSYS);
        std::ptr::null_mut()
    };
    f
}

/// `R_system(command)`.
// R: unix/sys-unix.c:R_system
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_system(command: *const c_char) -> c_int {
    if command.is_null() {
        return 0;
    }
    robigo_inputs::volatile(
        robigo_inputs::Kind::Child,
        robigo_inputs::Why::blocks("R_system(): a C package's command"),
    );
    #[cfg(any(unix, windows))]
    #[allow(clippy::disallowed_methods)] // inputs: recorded as volatile above
    // SAFETY: C's contract: NUL-terminated string.
    let r = unsafe { libc::system(command) };
    #[cfg(not(any(unix, windows)))]
    let r = {
        robigo_rtcore::clib::set_errno(libc::ENOSYS);
        127
    };
    r
}

/// `R_tmpnam(prefix, tempdir)`: returns a `malloc`-allocated unique filename
/// inside `tempdir` (caller frees with `free()`).
// R: sysutils.c:R_tmpnam
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_tmpnam(prefix: *const c_char, tempdir: *const c_char) -> *mut c_char {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pfx = if prefix.is_null() {
        "file"
    } else {
        // SAFETY: non-null NUL-terminated C string.
        unsafe { CStr::from_ptr(prefix) }.to_str().unwrap_or("file")
    };
    let dir = if tempdir.is_null() {
        "/tmp"
    } else {
        // SAFETY: non-null NUL-terminated C string.
        unsafe { CStr::from_ptr(tempdir) }.to_str().unwrap_or("/tmp")
    };
    let pid = robigo_inputs::pid(robigo_inputs::Why::blocks("R_tmpnam2 (the C API): a temporary file's name"));
    for _ in 0..1000 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = format!("{dir}/{pfx}{pid:x}_{n:x}");
        if !robigo_inputs::exists(&candidate) {
            let len = candidate.len();
            // SAFETY: libc::malloc with NUL terminator; caller frees with free().
            let ptr = unsafe { libc::malloc(len + 1).cast::<u8>() };
            if ptr.is_null() {
                return std::ptr::null_mut();
            }
            // SAFETY: `ptr` has `len + 1` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(candidate.as_ptr(), ptr, len);
                *ptr.add(len) = 0;
            }
            return ptr.cast();
        }
    }
    std::ptr::null_mut()
}

/// Opaque handle behind `R_gzopen` / `R_gzgets` / `R_gzclose`.
struct GzReader {
    inner: BufReader<Box<dyn Read>>,
    line_buf: Vec<u8>,
}

/// `R_gzopen(path, mode)`: opens a gzip-compressed or plain file for reading.
// R: connections.c:R_gzopen (zlib transparent read mode)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_gzopen(path: *const c_char, _mode: *const c_char) -> *mut c_void {
    if path.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: non-null NUL-terminated C string.
    let path_os = os_from_bytes(unsafe { CStr::from_ptr(path) }.to_bytes());
    let Ok(mut file) = robigo_inputs::open(&*path_os) else {
        return std::ptr::null_mut();
    };
    let mut magic = [0u8; 2];
    let n = file.read(&mut magic).unwrap_or(0);
    let _ = std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(0));
    let reader: Box<dyn Read> = if n == 2 && magic == [0x1f, 0x8b] {
        Box::new(flate2::read::MultiGzDecoder::new(file))
    } else {
        Box::new(file)
    };
    Box::into_raw(Box::new(GzReader { inner: BufReader::new(reader), line_buf: Vec::new() })).cast()
}

/// `R_gzgets(file, buf, len)`: reads at most `len - 1` bytes up to and including `\n`.
// R: zlib gzgets
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_gzgets(file: *mut c_void, buf: *mut c_char, len: c_int) -> *mut c_char {
    if file.is_null() || buf.is_null() || len <= 0 {
        return std::ptr::null_mut();
    }
    if len == 1 {
        // SAFETY: `buf` has at least 1 byte.
        unsafe { *buf = 0 };
        return buf;
    }
    // SAFETY: `file` was created by `R_gzopen`.
    let gz = unsafe { &mut *file.cast::<GzReader>() };
    let max_bytes = (len - 1) as usize;
    gz.line_buf.clear();
    let mut taken = 0usize;
    while taken < max_bytes {
        let avail = match gz.inner.fill_buf() {
            Ok([]) => break,
            Ok(b) => b,
            Err(_) => {
                if taken == 0 {
                    return std::ptr::null_mut();
                }
                break;
            }
        };
        let want = (max_bytes - taken).min(avail.len());
        if let Some(pos) = avail[..want].iter().position(|&b| b == b'\n') {
            let n = pos + 1;
            gz.line_buf.extend_from_slice(&avail[..n]);
            gz.inner.consume(n);
            taken += n;
            break;
        }
        gz.line_buf.extend_from_slice(&avail[..want]);
        gz.inner.consume(want);
        taken += want;
    }
    if taken == 0 {
        return std::ptr::null_mut();
    }
    // SAFETY: `buf` has at least `len` bytes (`taken < len`).
    unsafe {
        std::ptr::copy_nonoverlapping(gz.line_buf.as_ptr(), buf.cast::<u8>(), taken);
        *buf.add(taken) = 0;
    }
    buf
}

/// `R_gzclose(file)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_gzclose(file: *mut c_void) -> c_int {
    if file.is_null() {
        return 0;
    }
    // SAFETY: `file` was created by `R_gzopen`.
    unsafe { drop(Box::from_raw(file.cast::<GzReader>())) };
    0
}

// ---- iconv & locale ---------------------------------------------------------

/// `Riconv_open(tocode, fromcode)`.
// R: sysutils.c:Riconv_open
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Riconv_open(tocode: *const c_char, fromcode: *const c_char) -> *mut c_void {
    #[cfg(unix)]
    {
        // SAFETY: C's contract: NUL-terminated encoding names.
        unsafe { libc::iconv_open(tocode, fromcode) }
    }
    #[cfg(not(unix))]
    {
        if tocode.is_null() || fromcode.is_null() {
            robigo_rtcore::clib::set_errno(libc::EINVAL);
            return (-1isize) as *mut c_void;
        }
        // SAFETY: C's contract: NUL-terminated encoding names.
        let to = unsafe { CStr::from_ptr(tocode) }.to_bytes();
        // SAFETY: C's contract: NUL-terminated encoding names.
        let from = unsafe { CStr::from_ptr(fromcode) }.to_bytes();
        match robigo_rtcore::clib::Iconv::open(to, from, true) {
            Ok(ic) => Box::into_raw(Box::new(ic)).cast(),
            Err(_) => {
                robigo_rtcore::clib::set_errno(libc::EINVAL);
                (-1isize) as *mut c_void
            }
        }
    }
}

/// `Riconv(cd, inbuf, inbytesleft, outbuf, outbytesleft)`.
// R: sysutils.c:Riconv
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Riconv(
    cd: *mut c_void,
    inbuf: *mut *const c_char,
    inbytesleft: *mut usize,
    outbuf: *mut *mut c_char,
    outbytesleft: *mut usize,
) -> usize {
    #[cfg(unix)]
    {
        // SAFETY: C's contract for iconv(3).
        unsafe { libc::iconv(cd, inbuf.cast(), inbytesleft, outbuf, outbytesleft) }
    }
    #[cfg(not(unix))]
    {
        if cd.is_null() || cd as isize == -1 {
            robigo_rtcore::clib::set_errno(libc::EINVAL);
            return usize::MAX;
        }
        // SAFETY: `cd` was created by `Riconv_open` on non-Unix.
        let ic = unsafe { &mut *cd.cast::<robigo_rtcore::clib::Iconv>() };
        if outbuf.is_null() || outbytesleft.is_null() {
            return 0;
        }
        // SAFETY: C's contract for iconv(3) outbuf/outbytesleft pointers.
        let out_ptr = unsafe { *outbuf };
        // SAFETY: C's contract for iconv(3) outbytesleft pointer.
        let out_len = unsafe { *outbytesleft };
        // SAFETY: `out_ptr` has `out_len` writable bytes.
        let out_slice = unsafe { std::slice::from_raw_parts_mut(out_ptr.cast::<u8>(), out_len) };
        let input = if inbuf.is_null() || {
            // SAFETY: `inbuf` is non-null; C's contract for iconv(3).
            unsafe { (*inbuf).is_null() }
        } {
            None
        } else {
            // SAFETY: C's contract for iconv(3) inbuf/inbytesleft pointers.
            let in_ptr = unsafe { *inbuf };
            // SAFETY: C's contract for iconv(3) inbytesleft pointer.
            let in_len = unsafe { *inbytesleft };
            // SAFETY: `in_ptr` has `in_len` readable bytes.
            Some(unsafe { std::slice::from_raw_parts(in_ptr.cast::<u8>(), in_len) })
        };
        let (consumed, written, stop) = ic.iconv(input, out_slice);
        if input.is_some() {
            // SAFETY: advancing caller pointers by `consumed <= in_len`.
            unsafe {
                *inbuf = (*inbuf).add(consumed);
                *inbytesleft -= consumed;
            }
        }
        // SAFETY: advancing caller pointers by `written <= out_len`.
        unsafe {
            *outbuf = (*outbuf).add(written);
            *outbytesleft -= written;
        }
        match stop {
            None => 0,
            Some(robigo_rtcore::clib::IconvStop::TooBig) => {
                robigo_rtcore::clib::set_errno(libc::E2BIG);
                usize::MAX
            }
            Some(robigo_rtcore::clib::IconvStop::Illegal) => {
                robigo_rtcore::clib::set_errno(libc::EILSEQ);
                usize::MAX
            }
            Some(robigo_rtcore::clib::IconvStop::Incomplete) => {
                robigo_rtcore::clib::set_errno(libc::EINVAL);
                usize::MAX
            }
        }
    }
}

/// `Riconv_close(cd)`.
// R: sysutils.c:Riconv_close
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Riconv_close(cd: *mut c_void) -> c_int {
    #[cfg(unix)]
    {
        // SAFETY: `cd` was returned by `Riconv_open`.
        unsafe { libc::iconv_close(cd) }
    }
    #[cfg(not(unix))]
    {
        if cd.is_null() || cd as isize == -1 {
            return -1;
        }
        // SAFETY: `cd` was returned by `Riconv_open` on non-Unix.
        unsafe { drop(Box::from_raw(cd.cast::<robigo_rtcore::clib::Iconv>())) };
        0
    }
}

/// `locale2charset(locale)`: returns the character set name for `locale` (e.g. `"UTF-8"` or `"ASCII"`).
// R: main/localecharset.c:locale2charset
#[unsafe(no_mangle)]
pub unsafe extern "C" fn locale2charset(locale: *const c_char) -> *const c_char {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let cs = if !locale.is_null() {
                let s = CStr::from_ptr(locale).to_str().unwrap_or("");
                if let Some((_, after_dot)) = s.split_once('.') {
                    let cs = after_dot.split('@').next().unwrap_or("UTF-8");
                    if cs.eq_ignore_ascii_case("utf8") || cs.eq_ignore_ascii_case("utf-8") {
                        "UTF-8"
                    } else if !cs.is_empty() {
                        cs
                    } else if cx.locale().utf8 {
                        "UTF-8"
                    } else {
                        "ASCII"
                    }
                } else if s == "C" || s == "POSIX" {
                    "ASCII"
                } else if cx.locale().utf8 {
                    "UTF-8"
                } else {
                    "ASCII"
                }
            } else if cx.locale().utf8 {
                "UTF-8"
            } else {
                "ASCII"
            };
            let st = state(cx);
            let mut slot = st.locale_charset.borrow_mut();
            if slot.to_bytes() != cs.as_bytes() {
                *slot = CString::new(cs).unwrap_or_else(|_| CString::new("UTF-8").unwrap());
            }
            slot.as_ptr()
        })
    }
}

// ---- UTF-8 / MBCS / wcwidth -------------------------------------------------

/// `Rf_strIsASCII(str)`: TRUE if all bytes are `< 0x80`.
// R: util.c:strIsASCII
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_strIsASCII(s: *const c_char) -> c_int {
    if s.is_null() {
        return 1;
    }
    // SAFETY: non-null NUL-terminated C string.
    unsafe { CStr::from_ptr(s) }.to_bytes().is_ascii() as c_int
}

/// `Rf_utf8clen(c)`: length in bytes of a UTF-8 sequence starting with `c`.
// R: util.c:utf8clen
#[unsafe(no_mangle)]
pub extern "C" fn Rf_utf8clen(c: c_char) -> c_int {
    let b = c as u8;
    if b < 0x80 {
        1
    } else if b < 0xc0 {
        1
    } else if b < 0xe0 {
        2
    } else if b < 0xf0 {
        3
    } else if b < 0xf8 {
        4
    } else if b < 0xfc {
        5
    } else {
        6
    }
}

/// `Rf_utf8toucs(wc, s)`: decode one UTF-8 character from `s` into `*wc`.
// R: util.c:utf8toucs
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_utf8toucs(wc: *mut libc::wchar_t, s: *const c_char) -> usize {
    if s.is_null() {
        return usize::MAX;
    }
    // SAFETY: `s` points to a NUL-terminated UTF-8 sequence.
    let b0 = unsafe { *s as u8 };
    if b0 == 0 {
        if !wc.is_null() {
            // SAFETY: caller's output pointer.
            unsafe { *wc = 0 };
        }
        return 0;
    }
    let len = Rf_utf8clen(b0 as c_char) as usize;
    let mut bytes = [0u8; 4];
    if len > 4 {
        return usize::MAX;
    }
    for (i, slot) in bytes[..len].iter_mut().enumerate() {
        // SAFETY: reading bytes of the UTF-8 sequence; stop on NUL.
        let b = unsafe { *s.add(i) as u8 };
        if i > 0 && b == 0 {
            return usize::MAX - 1;
        }
        *slot = b;
    }
    match std::str::from_utf8(&bytes[..len]) {
        Ok(st) => {
            if let Some(ch) = st.chars().next() {
                if !wc.is_null() {
                    // SAFETY: caller's output pointer.
                    unsafe { *wc = ch as libc::wchar_t };
                }
                len
            } else {
                usize::MAX
            }
        }
        Err(_) => usize::MAX,
    }
}

/// `Rf_utf8towcs(wc, s, n)`: convert UTF-8 string `s` to `wchar_t` buffer `wc` of size `n`.
// R: util.c:utf8towcs
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_utf8towcs(wc: *mut libc::wchar_t, s: *const c_char, n: usize) -> usize {
    if s.is_null() {
        return 0;
    }
    // SAFETY: non-null NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
    let Ok(st) = std::str::from_utf8(bytes) else {
        return usize::MAX;
    };
    if wc.is_null() {
        return st.chars().count();
    }
    let mut count = 0usize;
    for ch in st.chars() {
        if count >= n {
            break;
        }
        // SAFETY: `wc` has space for `n` wchar_t elements.
        unsafe { *wc.add(count) = ch as libc::wchar_t };
        count += 1;
    }
    if count < n {
        // SAFETY: `count < n`.
        unsafe { *wc.add(count) = 0 };
    }
    count
}

/// `Rf_mbcsToUcs2(in, out, nout, enc)`: convert UTF-8/native string to UCS-2 (`u16`).
// R: util.c:mbcsToUcs2
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_mbcsToUcs2(inp: *const c_char, out: *mut u16, nout: c_int, _enc: c_int) -> usize {
    if inp.is_null() || out.is_null() || nout <= 0 {
        return 0;
    }
    // SAFETY: non-null NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(inp) }.to_bytes();
    let Ok(st) = std::str::from_utf8(bytes) else {
        return usize::MAX;
    };
    let cap = nout as usize;
    let mut count = 0usize;
    for ch in st.chars() {
        if count + 1 >= cap {
            break;
        }
        let cp = ch as u32;
        // SAFETY: `count < cap`.
        unsafe { *out.add(count) = if cp <= 0xFFFF { cp as u16 } else { b'?' as u16 } };
        count += 1;
    }
    // SAFETY: `count < cap`.
    unsafe { *out.add(count) = 0 };
    count
}

/// `Rf_mbcsValid(str)`: whether `str` is valid in the current locale (UTF-8).
// R: util.c:mbcsValid
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_mbcsValid(s: *const c_char) -> c_int {
    if s.is_null() {
        return 1;
    }
    // SAFETY: non-null NUL-terminated string.
    std::str::from_utf8(unsafe { CStr::from_ptr(s) }.to_bytes()).is_ok() as c_int
}

/// `Rf_utf8Valid(str)`: whether `str` is valid UTF-8.
// R: util.c:utf8Valid
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_utf8Valid(s: *const c_char) -> c_int {
    // SAFETY: same contract as Rf_mbcsValid.
    unsafe { Rf_mbcsValid(s) }
}

/// `Rf_utf8Toutf8NoPUA(s)`: pass-through UTF-8 string (no PUA remapping needed for ASCII/standard text).
// R: util.c:utf8Toutf8NoPUA
#[unsafe(no_mangle)]
pub extern "C" fn Rf_utf8Toutf8NoPUA(s: *const c_char) -> *const c_char {
    s
}

/// `Ri18n_wcwidth(c)`: column width of Unicode codepoint `c`.
// R: main/rlocale.c:Ri18n_wcwidth
#[unsafe(no_mangle)]
pub extern "C" fn Ri18n_wcwidth(c: libc::wchar_t) -> c_int {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn wcwidth(c: libc::wchar_t) -> c_int;
        }
        // SAFETY: POSIX wcwidth on Linux/macOS.
        unsafe { wcwidth(c) }
    }
    #[cfg(not(unix))]
    {
        robigo_text::ri18n_wcwidth(c as u32) as c_int
    }
}

// ---- Formatting (format.c / printutils.c) -----------------------------------

/// `Rf_formatReal(x, n, w, d, e, nsmall)`.
// R: main/format.c:formatReal
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_formatReal(
    x: *const f64,
    n: isize,
    w: *mut c_int,
    d: *mut c_int,
    e: *mut c_int,
    nsmall: c_int,
) {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let pp = print_params_from_c(cx);
            let slice = if n <= 0 || x.is_null() { &[] } else { std::slice::from_raw_parts(x, n as usize) };
            let fmt = num::format_real(slice, nsmall, &pp);
            if !w.is_null() {
                *w = fmt.w;
            }
            if !d.is_null() {
                *d = fmt.d;
            }
            if !e.is_null() {
                *e = fmt.e;
            }
        });
    }
}

/// `Rf_formatComplex(x, n, wr, dr, er, wi, di, ei, nsmall)`.
// R: main/format.c:formatComplex
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn Rf_formatComplex(
    x: *const Rcomplex,
    n: isize,
    wr: *mut c_int,
    dr: *mut c_int,
    er: *mut c_int,
    wi: *mut c_int,
    di: *mut c_int,
    ei: *mut c_int,
    nsmall: c_int,
) {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let pp = print_params_from_c(cx);
            let pairs: Vec<(f64, f64)> = if n <= 0 || x.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(x, n as usize).iter().map(|c| (c.r, c.i)).collect()
            };
            let (fr, fi) = num::format_complex(&pairs, nsmall, &pp);
            if !wr.is_null() {
                *wr = fr.w;
            }
            if !dr.is_null() {
                *dr = fr.d;
            }
            if !er.is_null() {
                *er = fr.e;
            }
            if !wi.is_null() {
                *wi = fi.w;
            }
            if !di.is_null() {
                *di = fi.d;
            }
            if !ei.is_null() {
                *ei = fi.e;
            }
        });
    }
}

fn finish_encode_buf(cx: &Cx, f: impl FnOnce(&mut Vec<u8>, &PrintParams)) -> *const c_char {
    let pp = print_params_from_c(cx);
    let st = state(cx);
    let mut buf = st.encode_buf.borrow_mut();
    buf.clear();
    f(&mut buf, &pp);
    buf.push(0);
    buf.as_ptr().cast()
}

/// `Rf_EncodeLogical(x, w)`.
// R: main/printutils.c:EncodeLogical
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_EncodeLogical(x: c_int, w: c_int) -> *const c_char {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| finish_encode_buf(cx, |buf, pp| num::encode_logical(buf, x, w, pp))) }
}

/// `Rf_EncodeInteger(x, w)`.
// R: main/printutils.c:EncodeInteger
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_EncodeInteger(x: c_int, w: c_int) -> *const c_char {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| finish_encode_buf(cx, |buf, pp| num::encode_integer(buf, x, w, pp))) }
}

/// `Rf_EncodeReal0(x, w, d, e, outdec)`.
// R: main/printutils.c:EncodeReal0
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_EncodeReal0(x: f64, w: c_int, d: c_int, e: c_int, outdec: *const c_char) -> *const c_char {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        let dec = if outdec.is_null() { b"." } else { CStr::from_ptr(outdec).to_bytes() };
        robigo_rtcore::enter_leaf(|cx| {
            finish_encode_buf(cx, |buf, pp| num::encode_real0(buf, x, RealFormat { w, d, e }, dec, pp))
        })
    }
}

/// `Rf_EncodeComplex(x, wr, dr, er, wi, di, ei, outdec)`.
// R: main/printutils.c:EncodeComplex
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn Rf_EncodeComplex(
    x: Rcomplex,
    wr: c_int,
    dr: c_int,
    er: c_int,
    wi: c_int,
    di: c_int,
    ei: c_int,
    outdec: *const c_char,
) -> *const c_char {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        let dec = if outdec.is_null() { b"." } else { CStr::from_ptr(outdec).to_bytes() };
        robigo_rtcore::enter_leaf(|cx| {
            finish_encode_buf(cx, |buf, pp| {
                num::encode_complex(
                    buf,
                    (x.r, x.i),
                    RealFormat { w: wr, d: dr, e: er },
                    RealFormat { w: wi, d: di, e: ei },
                    dec,
                    pp,
                )
            })
        })
    }
}

// ---- Headless Cairo / X11 stubs ---------------------------------------------

entry! {
    /// `Rf_ucstoutf8(s, wc)`: encode Unicode code point `wc` as UTF-8 + NUL into `s`.
    // R: sysutils.c:ucstoutf8
    [2] fn Rf_ucstoutf8(s: *mut c_char, wc: libc::c_uint) -> usize => |cx, _s| {
        if s.is_null() {
            return Ok(0);
        }
        if wc == 0 {
            // SAFETY: caller provides a buffer of at least 7 bytes (GNU R's contract).
            unsafe { *s = 0 };
            return Ok(1);
        }
        let Some(ch) = char::from_u32(wc) else {
            return Err(cx.error(&format!("invalid Unicode point {wc}")));
        };
        let mut buf = [0u8; 4];
        let bytes = ch.encode_utf8(&mut buf).as_bytes();
        // SAFETY: caller provides a buffer of at least 7 bytes (GNU R's contract).
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), s, bytes.len());
            *s.add(bytes.len()) = 0;
        }
        Ok(bytes.len())
    }

    /// `R_cairoCdynload(local, now)`: load `R_HOME/library/grDevices/libs/cairo.so`.
    // R: Rdynload.c:R_cairoCdynload
    [2] fn R_cairoCdynload(local: c_int, now: c_int) -> c_int => |cx, _s| {
        cairo_cdynload(cx, local != 0, now != 0)
    }

    /// `R_ShowMessage(s)`: an embedding application's `ptr_R_ShowMessage`;
    /// in the executable a message line to stderr (`Rstd_ShowMessage`).
    // R: unix/system.c:R_ShowMessage, unix/sys-std.c:Rstd_ShowMessage
    [1] fn R_ShowMessage(s: *const c_char) -> () => |cx, _s| {
        // SAFETY: C's contract: NULL or a NUL-terminated message.
        let msg = (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) });
        // (a NULL message reaches the application's callback, as GNU R's
        // R_ShowMessage passes it on; Rstd_ShowMessage shows nothing)
        if cx.front_end_show_message(msg)? {
            return Ok(());
        }
        if let Some(m) = msg {
            cx.reprintf(m.to_bytes());
            cx.reprintf(b"\n");
        }
        Ok(())
    }

    /// `Rf_asRboolean(x)`: identical to `Rf_asBool(x)`, returning `Rboolean` (`c_int`).
    // R: coerce.c:asRboolean
    [1] fn Rf_asRboolean(x: Sexp) -> c_int => |cx, _s| {
        Ok(robigo_rtbuiltins::util::as_bool(cx, x)? as c_int)
    }

    /// `Rf_translateCharFP(x)`: `translateChar` with error if invalid/untranslatable.
    // R: sysutils.c:translateCharFP
    [1] fn Rf_translateCharFP(x: Sexp) -> *const c_char => |cx, s| {
        let r = x.bind(cx);
        let Some(c) = r.as_char() else {
            let t = robigo_rtbuiltins::util::type_to_char(r);
            return Err(cx.error(&format!("'translateCharFP' must be called on a CHARSXP, but got '{t}'")));
        };
        let loc = cx.locale();
        match robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), loc) {
            Ok(std::borrow::Cow::Borrowed(_)) => Ok(c.bytes().as_ptr().cast()),
            Ok(std::borrow::Cow::Owned(b)) => crate::memory::r_alloc_cstr(cx, s, &b),
            Err(e) => Err(cx.error(&e.to_string())),
        }
    }

    /// `do_X11(call, op, args, rho)`: X11 is not available on headless Linux.
    // R: unix/X11.c:do_X11
    [4] fn do_X11(_call: Sexp, _op: Sexp, _args: Sexp, _rho: Sexp) -> Sexp => |cx, _s| {
        Err(cx.error("X11 is not available"))
    }

    /// `do_saveplot(call, op, args, rho)`: X11 is not available on headless Linux.
    // R: unix/X11.c:do_saveplot
    [4] fn do_saveplot(_call: Sexp, _op: Sexp, _args: Sexp, _rho: Sexp) -> Sexp => |cx, _s| {
        Err(cx.error("X11 is not available"))
    }

    /// `do_bmVersion()`: returns `c(libpng="", jpeg="", libtiff="")`.
    // R: unix/X11.c:do_bmVersion
    [0] fn do_bmVersion() -> Sexp => |cx, s| {
        let ans = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(3)?;
                let mut nms = cx.alloc_vector::<robigo_rtcore::Char<'_>>(3)?;
                nms.set(0, cx.mk_char(b"libpng", Encoding::Native)?);
                nms.set(1, cx.mk_char(b"jpeg", Encoding::Native)?);
                nms.set(2, cx.mk_char(b"libtiff", Encoding::Native)?);
                let attr = cx.cons_tagged(nms.finish().into(), cx.nil(), cx.sym(robigo_rtcore::RSym::Names))?;
                v.set_attrib(attr);
                Ok(v.finish().into())
            })
        })?;
        Ok(ans.bind(cx).sexp())
    }
}

/// Load `R_HOME/library/grDevices/libs/cairo.so` into the isolate's DLL table.
// R: Rdynload.c:R_cairoCdynload
pub(crate) fn cairo_cdynload(cx: &mut robigo_rtcore::Cx, local: bool, now: bool) -> robigo_rtcore::RResult<c_int> {
    let Some(r_home) = robigo_inputs::var_os("R_HOME") else {
        return Ok(0);
    };
    let r_home = r_home.to_string_lossy();
    let dllpath = format!("{r_home}/library/grDevices/libs/cairo.so");
    match crate::rdynload::add_dll(cx, &dllpath, local, now)? {
        Ok(_) => Ok(1),
        Err(m) => {
            cx.warning(&format!("unable to load shared object '{dllpath}':\n  {m}"))?;
            Ok(0)
        }
    }
}

// ---- Native gettext / bindtextdomain interposition (leaf) ------------------
//
// Packages compiled against `<libintl.h>` call `dgettext`/`dcgettext`/
// `dngettext`/`dcngettext`/`gettext`/`ngettext`/`bindtextdomain`/`textdomain`.
// Exporting these from the runtime bridges native code to the active isolate's
// `TextDomains`, `LC_MESSAGES`, and `LANGUAGE` without touching process-global
// libc state. Calls outside a native isolate entry fall through to libc via
// `dlsym(RTLD_NEXT, ...)`.

#[cfg(unix)]
const LC_MESSAGES_VAL: c_int = libc::LC_MESSAGES;
#[cfg(not(unix))]
const LC_MESSAGES_VAL: c_int = 5;

/// `dcgettext(domainname, msgid, category)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dcgettext(domainname: *const c_char, msgid: *const c_char, category: c_int) -> *mut c_char {
    if category == LC_MESSAGES_VAL {
        // SAFETY: `try_enter_native_leaf` runs only when the isolate's capability is
        // suspended in a native C call; the closure does not collect, exit, or call back
        // into R/C, and `domainname`/`msgid` follow C's NUL-terminated string contract.
        if let Some(res) = unsafe {
            robigo_rtcore::try_enter_native_leaf(|cx| {
                if msgid.is_null() {
                    return std::ptr::null_mut();
                }
                let dom = if domainname.is_null() {
                    robigo_rtbuiltins::errors::native_textdomain(cx, None).unwrap_or_else(|| b"messages".to_vec())
                } else {
                    CStr::from_ptr(domainname).to_bytes().to_vec()
                };
                let msg = CStr::from_ptr(msgid).to_bytes();
                match robigo_rtbuiltins::errors::native_dgettext(cx, &dom, msg, None) {
                    None => msgid.cast_mut(),
                    Some(tr) => intern_gettext_cstr(cx, &tr),
                }
            })
        } {
            return res;
        }
    }
    #[cfg(unix)]
    // SAFETY: delegate outside native isolate calls (or non-LC_MESSAGES) to libc.
    unsafe {
        let next = libc::dlsym(libc::RTLD_NEXT, c"dcgettext".as_ptr());
        if next.is_null() {
            return msgid.cast_mut();
        }
        let f: unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> *mut c_char = std::mem::transmute(next);
        f(domainname, msgid, category)
    }
    #[cfg(not(unix))]
    {
        msgid.cast_mut()
    }
}

/// `__dcgettext(domainname, msgid, category)` (glibc alias).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __dcgettext(domainname: *const c_char, msgid: *const c_char, category: c_int) -> *mut c_char {
    // SAFETY: same contract as `dcgettext`.
    unsafe { dcgettext(domainname, msgid, category) }
}

/// `dgettext(domainname, msgid)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dgettext(domainname: *const c_char, msgid: *const c_char) -> *mut c_char {
    // SAFETY: same contract as `dcgettext`.
    unsafe { dcgettext(domainname, msgid, LC_MESSAGES_VAL) }
}

/// `__dgettext(domainname, msgid)` (glibc alias).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __dgettext(domainname: *const c_char, msgid: *const c_char) -> *mut c_char {
    // SAFETY: same contract as `dcgettext`.
    unsafe { dcgettext(domainname, msgid, LC_MESSAGES_VAL) }
}

/// `gettext(msgid)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gettext(msgid: *const c_char) -> *mut c_char {
    // SAFETY: same contract as `dcgettext`.
    unsafe { dcgettext(std::ptr::null(), msgid, LC_MESSAGES_VAL) }
}

/// `dcngettext(domainname, msgid1, msgid2, n, category)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dcngettext(
    domainname: *const c_char,
    msgid1: *const c_char,
    msgid2: *const c_char,
    n: c_ulong,
    category: c_int,
) -> *mut c_char {
    if category == LC_MESSAGES_VAL {
        // SAFETY: `try_enter_native_leaf` runs only when the isolate's capability is
        // suspended in a native C call; the closure obeys the leaf contract and
        // `domainname`/`msgid1`/`msgid2` follow C's NUL-terminated string contract.
        if let Some(res) = unsafe {
            robigo_rtcore::try_enter_native_leaf(|cx| {
                if msgid1.is_null() || msgid2.is_null() {
                    return if n == 1 { msgid1 } else { msgid2 }.cast_mut();
                }
                let dom = if domainname.is_null() {
                    robigo_rtbuiltins::errors::native_textdomain(cx, None).unwrap_or_else(|| b"messages".to_vec())
                } else {
                    CStr::from_ptr(domainname).to_bytes().to_vec()
                };
                let m1 = CStr::from_ptr(msgid1).to_bytes();
                let m2 = CStr::from_ptr(msgid2).to_bytes();
                #[allow(clippy::unnecessary_cast)] // c_ulong is u32 on Windows, u64 on Linux/macOS
                let count = n as u64;
                match robigo_rtbuiltins::errors::native_dgettext(cx, &dom, m1, Some((m2, count))) {
                    None => if n == 1 { msgid1 } else { msgid2 }.cast_mut(),
                    Some(tr) => intern_gettext_cstr(cx, &tr),
                }
            })
        } {
            return res;
        }
    }
    #[cfg(unix)]
    // SAFETY: delegate outside native isolate calls (or non-LC_MESSAGES) to libc.
    unsafe {
        let next = libc::dlsym(libc::RTLD_NEXT, c"dcngettext".as_ptr());
        if next.is_null() {
            return if n == 1 { msgid1 } else { msgid2 }.cast_mut();
        }
        let f: unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, c_ulong, c_int) -> *mut c_char =
            std::mem::transmute(next);
        f(domainname, msgid1, msgid2, n, category)
    }
    #[cfg(not(unix))]
    {
        if n == 1 { msgid1 } else { msgid2 }.cast_mut()
    }
}

/// `dngettext(domainname, msgid1, msgid2, n)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dngettext(
    domainname: *const c_char,
    msgid1: *const c_char,
    msgid2: *const c_char,
    n: c_ulong,
) -> *mut c_char {
    // SAFETY: same contract as `dcngettext`.
    unsafe { dcngettext(domainname, msgid1, msgid2, n, LC_MESSAGES_VAL) }
}

/// `ngettext(msgid1, msgid2, n)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ngettext(msgid1: *const c_char, msgid2: *const c_char, n: c_ulong) -> *mut c_char {
    // SAFETY: same contract as `dcngettext`.
    unsafe { dcngettext(std::ptr::null(), msgid1, msgid2, n, LC_MESSAGES_VAL) }
}

/// `bindtextdomain(domainname, dirname)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bindtextdomain(domainname: *const c_char, dirname: *const c_char) -> *mut c_char {
    // SAFETY: `try_enter_native_leaf` runs only when the isolate's capability is
    // suspended in a native C call; the closure obeys the leaf contract and
    // `domainname`/`dirname` follow C's NUL-terminated string contract.
    if let Some(res) = unsafe {
        robigo_rtcore::try_enter_native_leaf(|cx| {
            if domainname.is_null() {
                return std::ptr::null_mut();
            }
            let dom = CStr::from_ptr(domainname).to_bytes();
            let dir = (!dirname.is_null()).then(|| CStr::from_ptr(dirname).to_bytes());
            match robigo_rtbuiltins::errors::native_bindtextdomain(cx, dom, dir) {
                Some(b) => intern_gettext_cstr(cx, &b),
                None => std::ptr::null_mut(),
            }
        })
    } {
        return res;
    }
    #[cfg(unix)]
    // SAFETY: delegate outside native isolate calls to libc.
    unsafe {
        let next = libc::dlsym(libc::RTLD_NEXT, c"bindtextdomain".as_ptr());
        if next.is_null() {
            return std::ptr::null_mut();
        }
        let f: unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_char = std::mem::transmute(next);
        f(domainname, dirname)
    }
    #[cfg(not(unix))]
    {
        dirname.cast_mut()
    }
}

/// `textdomain(domainname)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn textdomain(domainname: *const c_char) -> *mut c_char {
    // SAFETY: `try_enter_native_leaf` runs only when the isolate's capability is
    // suspended in a native C call; the closure obeys the leaf contract and
    // `domainname` follows C's NUL-terminated string contract.
    if let Some(res) = unsafe {
        robigo_rtcore::try_enter_native_leaf(|cx| {
            let dom = (!domainname.is_null()).then(|| CStr::from_ptr(domainname).to_bytes());
            match robigo_rtbuiltins::errors::native_textdomain(cx, dom) {
                Some(b) => intern_gettext_cstr(cx, &b),
                None => std::ptr::null_mut(),
            }
        })
    } {
        return res;
    }
    #[cfg(unix)]
    // SAFETY: delegate outside native isolate calls to libc.
    unsafe {
        let next = libc::dlsym(libc::RTLD_NEXT, c"textdomain".as_ptr());
        if next.is_null() {
            return std::ptr::null_mut();
        }
        let f: unsafe extern "C" fn(*const c_char) -> *mut c_char = std::mem::transmute(next);
        f(domainname)
    }
    #[cfg(not(unix))]
    {
        domainname.cast_mut()
    }
}

/// `bind_textdomain_codeset(domainname, codeset)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bind_textdomain_codeset(domainname: *const c_char, codeset: *const c_char) -> *mut c_char {
    // SAFETY: `try_enter_native_leaf` runs only when the isolate's capability is
    // suspended in a native C call; the closure obeys the leaf contract and
    // `domainname`/`codeset` follow C's NUL-terminated string contract.
    if let Some(res) = unsafe {
        robigo_rtcore::try_enter_native_leaf(|cx| {
            if domainname.is_null() {
                return std::ptr::null_mut();
            }
            let dom = CStr::from_ptr(domainname).to_bytes();
            let cs = (!codeset.is_null()).then(|| CStr::from_ptr(codeset).to_bytes());
            match robigo_rtbuiltins::errors::native_bind_textdomain_codeset(cx, dom, cs) {
                Some(b) => intern_gettext_cstr(cx, &b),
                None => std::ptr::null_mut(),
            }
        })
    } {
        return res;
    }
    #[cfg(unix)]
    // SAFETY: delegate outside native isolate calls to libc.
    unsafe {
        let next = libc::dlsym(libc::RTLD_NEXT, c"bind_textdomain_codeset".as_ptr());
        if next.is_null() {
            return std::ptr::null_mut();
        }
        let f: unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_char = std::mem::transmute(next);
        f(domainname, codeset)
    }
    #[cfg(not(unix))]
    {
        codeset.cast_mut()
    }
}
