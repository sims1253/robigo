//! Windows CRT / Win32 backend for `robigo-rtcore::clib` (`#1269`).
//!
//! Works with both `x86_64-pc-windows-gnu` (MinGW-w64) and
//! `x86_64-pc-windows-msvc` without requiring external POSIX emulation
//! libraries (`pthreads`, `libiconv`, `libintl`, `glob`).

#![allow(unsafe_code)]

use super::{EnvLocale, FileStat, GlobRes, IconvOpenError, IconvStop, LocaleConv, Ready, Strftime, Tm, env_read};
use std::cmp::Ordering;
use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_ulong, c_void};
use std::path::{Path, PathBuf};

/// Byte-slice view of `OsStr` on Windows (UTF-8 / WTF-8 encoded bytes).
pub(super) trait OsStrExt {
    fn as_bytes(&self) -> &[u8];
}

impl OsStrExt for OsStr {
    fn as_bytes(&self) -> &[u8] {
        self.as_encoded_bytes()
    }
}

pub(super) fn path_from_bytes(b: &[u8]) -> PathBuf {
    match std::str::from_utf8(b) {
        Ok(s) => PathBuf::from(s),
        Err(_) => PathBuf::from(String::from_utf8_lossy(b).into_owned()),
    }
}

// ---- Windows CRT & Win32 FFI bindings --------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct WinTm {
    tm_sec: c_int,
    tm_min: c_int,
    tm_hour: c_int,
    tm_mday: c_int,
    tm_mon: c_int,
    tm_year: c_int,
    tm_wday: c_int,
    tm_yday: c_int,
    tm_isdst: c_int,
}

impl WinTm {
    fn from_tm(t: &Tm) -> Self {
        Self {
            tm_sec: t.sec,
            tm_min: t.min,
            tm_hour: t.hour,
            tm_mday: t.mday,
            tm_mon: t.mon,
            tm_year: t.year,
            tm_wday: t.wday,
            tm_yday: t.yday,
            tm_isdst: t.isdst,
        }
    }

    fn into_tm(self) -> Tm {
        Tm {
            sec: self.tm_sec,
            min: self.tm_min,
            hour: self.tm_hour,
            mday: self.tm_mday,
            mon: self.tm_mon,
            year: self.tm_year,
            wday: self.tm_wday,
            yday: self.tm_yday,
            isdst: self.tm_isdst,
            gmtoff: 0,
        }
    }
}

type LocaleT = *mut c_void;

unsafe extern "C" {
    fn _errno() -> *mut c_int;
    fn _localtime64_s(tm: *mut WinTm, time: *const i64) -> c_int;
    fn _gmtime64_s(tm: *mut WinTm, time: *const i64) -> c_int;
    fn _mktime64(tm: *mut WinTm) -> i64;
    fn _tzset();
    fn __tzname() -> *mut *mut c_char;
    fn _putenv_s(name: *const c_char, value: *const c_char) -> c_int;
    fn _read(fd: c_int, buf: *mut c_void, count: u32) -> c_int;
    fn _create_locale(category: c_int, locale: *const c_char) -> LocaleT;
    fn _free_locale(locale: LocaleT);
    fn _strcoll_l(a: *const c_char, b: *const c_char, locale: LocaleT) -> c_int;
    fn strftime(buf: *mut c_char, maxsize: usize, format: *const c_char, tm: *const WinTm) -> usize;
    fn _wcstod_l(nptr: *const u16, endptr: *mut *mut u16, locale: LocaleT) -> f64;
    fn wctype(property: *const c_char) -> u16;
    fn iswctype(wc: u16, desc: u16) -> c_int;
    fn _iswctype_l(wc: u16, desc: u16, locale: LocaleT) -> c_int;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetComputerNameA(buf: *mut u8, size: *mut u32) -> i32;
    fn GetFileType(h_file: *mut c_void) -> u32;
    fn GetModuleHandleA(module_name: *const c_char) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, proc_name: *const c_char) -> *mut c_void;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetUserNameA(buf: *mut u8, size: *mut u32) -> i32;
}

// ---- errno -----------------------------------------------------------------

pub(super) fn errno() -> i32 {
    // SAFETY: `_errno()` returns a valid thread-local pointer in MSVCRT/UCRT.
    unsafe { *_errno() }
}

pub(super) fn set_errno(e: i32) {
    // SAFETY: as for `errno`.
    unsafe { *_errno() = e };
}

// ---- time & timezone -------------------------------------------------------

pub(super) unsafe fn tzset() {
    // SAFETY: caller holds `ENV` exclusive.
    unsafe { _tzset() };
}

pub(super) unsafe fn current_tzname() -> [*const c_char; 2] {
    // SAFETY: `__tzname()` returns a 2-element pointer array maintained by the CRT;
    // caller holds `ENV` exclusive.
    unsafe {
        let arr = __tzname();
        if arr.is_null() {
            [c"UTC".as_ptr(), c"UTC".as_ptr()]
        } else {
            [*arr as *const c_char, *arr.add(1) as *const c_char]
        }
    }
}

pub(super) fn localtime_raw(t: i64) -> Option<Tm> {
    // SAFETY: zeroed `WinTm` is a valid out-argument for `_localtime64_s`.
    unsafe {
        let mut tm: WinTm = std::mem::zeroed();
        if _localtime64_s(&mut tm, &t) == 0 { Some(tm.into_tm()) } else { None }
    }
}

pub(super) fn gmtime_raw(t: i64) -> Option<Tm> {
    // SAFETY: zeroed `WinTm` is a valid out-argument for `_gmtime64_s`.
    unsafe {
        let mut tm: WinTm = std::mem::zeroed();
        if _gmtime64_s(&mut tm, &t) == 0 { Some(tm.into_tm()) } else { None }
    }
}

pub(super) fn mktime_raw(tm: &mut Tm) -> (f64, bool) {
    let mut c = WinTm::from_tm(tm);
    // SAFETY: `_errno()` and `_mktime64` operate on `c` while caller holds `ENV` exclusive.
    let (r, had_err) = unsafe {
        *_errno() = 0;
        let r = _mktime64(&mut c);
        (r, *_errno() != 0 || r == -1)
    };
    *tm = c.into_tm();
    (r as f64, had_err)
}

pub(super) fn c_utf8() -> Option<LocaleT> {
    static LOC: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let l = *LOC.get_or_init(|| {
        for name in [c".UTF8", c"C"] {
            // SAFETY: NUL-terminated locale name; kept for process lifetime.
            let p = unsafe { _create_locale(category::LC_CTYPE, name.as_ptr()) };
            if !p.is_null() {
                return p as usize;
            }
        }
        0
    });
    (l != 0).then_some(l as LocaleT)
}

pub(super) fn c_locale() -> Option<LocaleT> {
    static LOC: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let l = *LOC.get_or_init(|| {
        // SAFETY: "C" is always valid; kept for process lifetime.
        unsafe { _create_locale(category::LC_CTYPE, c"C".as_ptr()) as usize }
    });
    (l != 0).then_some(l as LocaleT)
}

pub(super) fn mb_cur_max(utf8: bool) -> Option<usize> {
    if cfg!(miri) {
        return None;
    }
    Some(if utf8 { 4 } else { 1 })
}

pub(super) fn wcstod_of(s: &[u32]) -> Option<(f64, usize)> {
    let loc = c_locale()?;
    // Skip leading Unicode whitespace (including em space U+2003), matching
    // C.UTF-8 `iswspace` behavior expected by `wcstod_of` callers.
    let mut start = 0;
    while start < s.len() {
        let ch = char::from_u32(s[start]);
        if ch.is_some_and(char::is_whitespace) {
            start += 1;
        } else {
            break;
        }
    }
    let mut buf: Vec<u16> = Vec::with_capacity(s.len() - start + 1);
    for &cp in &s[start..] {
        if cp <= 0xFFFF {
            buf.push(cp as u16);
        } else {
            // Non-BMP cannot be part of a numeric token; stop conversion here.
            break;
        }
    }
    buf.push(0);
    let mut end: *mut u16 = std::ptr::null_mut();
    // SAFETY: NUL-terminated UTF-16 buffer, valid out-pointer `end`, live `loc`.
    let v = unsafe { _wcstod_l(buf.as_ptr(), &mut end, loc) };
    // SAFETY: `end` points into `buf`.
    let consumed = unsafe { end.offset_from(buf.as_ptr()) } as usize;
    let used = if consumed == 0 { 0 } else { (start + consumed).min(s.len()) };
    Some((v, used))
}

pub(super) fn wctype_in_locale(name: &CStr, _utf8: bool) -> c_ulong {
    // SAFETY: `name` is NUL-terminated.
    unsafe { wctype(name.as_ptr()) as c_ulong }
}

pub(super) unsafe fn iswctype_in_locale(wc: u32, desc: c_ulong, utf8: bool) -> c_int {
    if desc == 0 || wc > 0xFFFF {
        return 0;
    }
    if let Some(loc) = if utf8 { c_utf8() } else { c_locale() } {
        // SAFETY: `loc` is a live `_locale_t`; `desc` came from `wctype`.
        unsafe { _iswctype_l(wc as u16, desc as u16, loc) }
    } else {
        // SAFETY: `desc` came from `wctype`.
        unsafe { iswctype(wc as u16, desc as u16) }
    }
}

// ---- LcTime & strftime -----------------------------------------------------

pub(super) struct LcTimeInner {
    loc: LocaleT,
}

impl LcTimeInner {
    pub(super) fn new(name: &[u8]) -> Option<Self> {
        let mapped = map_locale_name(name);
        let n = CString::new(mapped).ok()?;
        let _env = env_read();
        // SAFETY: `n` is NUL-terminated; owned and freed in Drop.
        let loc = unsafe { _create_locale(category::LC_TIME, n.as_ptr()) };
        if !loc.is_null() {
            return Some(Self { loc });
        }
        // Fall back to "C" if Windows CRT does not know a POSIX name like "C.UTF-8".
        if matches!(name, b"C.UTF-8" | b"C.utf8" | b"POSIX" | b"") {
            let loc = unsafe { _create_locale(category::LC_TIME, c"C".as_ptr()) };
            if !loc.is_null() {
                return Some(Self { loc });
            }
        }
        None
    }
}

impl Drop for LcTimeInner {
    fn drop(&mut self) {
        if !self.loc.is_null() {
            // SAFETY: `self.loc` came from `_create_locale`, freed once.
            unsafe { _free_locale(self.loc) };
        }
    }
}

type StrftimeLFn = unsafe extern "C" fn(*mut c_char, usize, *const c_char, *const WinTm, LocaleT) -> usize;

fn resolve_strftime_l() -> Option<StrftimeLFn> {
    static FN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let addr = *FN.get_or_init(|| {
        for dll in [c"ucrtbase.dll", c"msvcrt.dll"] {
            // SAFETY: NUL-terminated DLL and export names; handles for CRT DLLs stay loaded.
            let h = unsafe { GetModuleHandleA(dll.as_ptr()) };
            if !h.is_null() {
                // SAFETY: `h` is a loaded module handle and `"_strftime_l"` is NUL-terminated.
                let p = unsafe { GetProcAddress(h, c"_strftime_l".as_ptr()) };
                if !p.is_null() {
                    return p as usize;
                }
            }
        }
        0
    });
    if addr == 0 {
        None
    } else {
        // SAFETY: `addr` came from `GetProcAddress` for CRT's `_strftime_l`.
        Some(unsafe { std::mem::transmute::<usize, StrftimeLFn>(addr) })
    }
}

pub(super) fn strftime_raw(
    fmt: &[u8],
    tm: &Tm,
    _zone: Option<&[u8]>,
    mktime_first: bool,
    lc: &LcTimeInner,
) -> Strftime {
    let mut c = WinTm::from_tm(tm);
    if mktime_first {
        // SAFETY: caller holds `ENV` exclusive.
        unsafe { _mktime64(&mut c) };
    }
    let f = CString::new(fmt).unwrap_or_default();
    let mut buf = vec![0u8; 2049];
    // SAFETY: 2049-byte writable buffer, NUL-terminated format, valid WinTm and `_locale_t`.
    let n = unsafe {
        if let Some(strftime_l) = resolve_strftime_l()
            && !lc.loc.is_null()
        {
            strftime_l(buf.as_mut_ptr().cast(), buf.len(), f.as_ptr(), &c, lc.loc)
        } else {
            strftime(buf.as_mut_ptr().cast(), buf.len(), f.as_ptr(), &c)
        }
    };
    buf.truncate(n);
    Strftime { bytes: buf, zero: n == 0 }
}

// ---- Environment -----------------------------------------------------------

pub(super) fn env_set_raw(name: &[u8], value: &[u8]) -> bool {
    let (Ok(n), Ok(v)) = (CString::new(name), CString::new(value)) else {
        return false;
    };
    // SAFETY: `ENV` is held exclusive by caller; `_putenv_s` takes NUL-terminated strings.
    let ok = unsafe { _putenv_s(n.as_ptr(), v.as_ptr()) == 0 };
    if ok {
        #[allow(clippy::disallowed_methods)] // inputs: Windows env mirror
        // SAFETY: `ENV` is held exclusive by caller.
        unsafe {
            std::env::set_var(path_from_bytes(name).as_os_str(), path_from_bytes(value).as_os_str());
        }
        robigo_inputs::note_env_written(name);
    }
    ok
}

pub(super) fn env_unset_raw(name: &[u8]) {
    let Ok(n) = CString::new(name) else {
        return;
    };
    // SAFETY: `_putenv_s(name, "")` removes `name` from the CRT environment.
    let ok = unsafe { _putenv_s(n.as_ptr(), c"".as_ptr()) == 0 };
    #[allow(clippy::disallowed_methods)] // inputs: Windows env mirror
    // SAFETY: `ENV` is held exclusive by caller.
    unsafe {
        std::env::remove_var(path_from_bytes(name).as_os_str());
    }
    if ok {
        robigo_inputs::note_env_written(name);
    }
}

// ---- User / Host / Console / FS helpers ------------------------------------

pub(super) fn passwd_home(user: Option<&[u8]>) -> Option<Vec<u8>> {
    if user.is_some() {
        return None;
    }
    if let Some(v) = robigo_inputs::var_os("R_USER").filter(|v| !v.is_empty()) {
        return Some(v.as_bytes().to_vec());
    }
    if let Some(v) = robigo_inputs::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(v.as_bytes().to_vec());
    }
    if let Some(v) = robigo_inputs::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Some(v.as_bytes().to_vec());
    }
    match (robigo_inputs::var_os("HOMEDRIVE"), robigo_inputs::var_os("HOMEPATH")) {
        (Some(d), Some(p)) if !d.is_empty() => {
            let mut out = d.as_bytes().to_vec();
            out.extend_from_slice(p.as_bytes());
            Some(out)
        }
        _ => None,
    }
}

pub(super) fn login_name() -> Option<Vec<u8>> {
    let mut buf = [0u8; 257];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is writable for `len` bytes.
    if unsafe { GetUserNameA(buf.as_mut_ptr(), &mut len) } != 0 && len > 1 {
        return Some(buf[..(len as usize - 1)].to_vec());
    }
    robigo_inputs::var_os("USERNAME").filter(|v| !v.is_empty()).map(|v| v.as_bytes().to_vec())
}

pub(super) fn passwd_name(_uid: u32) -> Option<Vec<u8>> {
    login_name()
}

pub(super) fn group_name(_gid: u32) -> Option<Vec<u8>> {
    None
}

pub(super) fn uid() -> u32 {
    0
}

pub(super) fn euid() -> u32 {
    0
}

pub(super) fn uname() -> Option<[Vec<u8>; 5]> {
    let mut host = [0u8; 256];
    let mut len = host.len() as u32;
    // SAFETY: `host` is writable for `len` bytes.
    let nodename = if unsafe { GetComputerNameA(host.as_mut_ptr(), &mut len) } != 0 && len > 0 {
        host[..len as usize].to_vec()
    } else {
        robigo_inputs::var_os("COMPUTERNAME").map(|v| v.as_bytes().to_vec()).unwrap_or_else(|| b"localhost".to_vec())
    };
    Some([b"Windows".to_vec(), b"10 x64".to_vec(), b"build 19045".to_vec(), nodename, b"x86-64".to_vec()])
}

pub(super) fn wait_readable_or(_fd: i32, mut pending: impl FnMut() -> bool) -> std::io::Result<Ready> {
    if pending() { Ok(Ready::Interrupt) } else { Ok(Ready::Input) }
}

pub(super) fn read_fd(fd: i32, buf: &mut [u8]) -> std::io::Result<usize> {
    let count = buf.len().min(u32::MAX as usize) as u32;
    // SAFETY: `buf` is writable for `count` bytes.
    let r = unsafe { _read(fd, buf.as_mut_ptr().cast(), count) };
    if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(r as usize) }
}

pub(super) fn readlink(path: &[u8], max_len: usize) -> Result<Vec<u8>, i32> {
    let p = path_from_bytes(path);
    match std::fs::read_link(&p) {
        Ok(target) => {
            let mut b = target.into_os_string().into_encoded_bytes();
            b.truncate(max_len);
            Ok(b)
        }
        Err(_) => Err(libc::EINVAL),
    }
}

pub(super) fn utimensat(path: &[u8], sec: i64, nsec: i64) -> bool {
    let p = path_from_bytes(path);
    let dur = if sec >= 0 {
        std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(sec as u64, nsec.clamp(0, 999_999_999) as u32))
    } else {
        std::time::UNIX_EPOCH.checked_sub(std::time::Duration::new(sec.unsigned_abs(), 0))
    };
    let Some(t) = dur else {
        return false;
    };
    let Ok(f) = std::fs::OpenOptions::new().write(true).open(&p) else {
        return false;
    };
    f.set_modified(t).is_ok()
}

pub(super) fn fstat(f: &std::fs::File) -> std::io::Result<FileStat> {
    use std::os::windows::io::AsRawHandle;
    const FILE_TYPE_CHAR: u32 = 0x0002;
    let md = f.metadata()?;
    // SAFETY: `f` owns a live Win32 handle.
    let ftype = unsafe { GetFileType(f.as_raw_handle().cast()) };
    Ok(FileStat {
        is_reg: md.is_file(),
        is_chr: ftype == FILE_TYPE_CHAR,
        is_dir: md.is_dir(),
        blksize: 4096,
        size: md.len(),
    })
}

pub(super) fn close_file(f: std::fs::File) -> std::io::Result<()> {
    drop(f);
    Ok(())
}

pub(super) fn mkdtemp(template: &[u8], why: robigo_inputs::Why) -> Option<Vec<u8>> {
    robigo_inputs::volatile(robigo_inputs::Kind::TempDir, why);
    let n = template.len();
    if n < 6 || &template[n - 6..] != b"XXXXXX" || template.contains(&0) {
        set_errno(libc::EINVAL);
        return None;
    }
    let mut buf = template.to_vec();
    let mut seed =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0u64, |d| d.as_nanos() as u64)
            ^ ((std::process::id() as u64) << 17);
    for attempt in 0..100u64 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407 ^ attempt);
        let mut r = seed;
        for b in &mut buf[n - 6..] {
            *b = b'A' + (r & 15) as u8 + ((r & 16) as u8 * 2);
            r >>= 5;
        }
        let p = path_from_bytes(&buf);
        match robigo_inputs::create_dir(&p) {
            Ok(()) => return Some(buf),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                set_errno(e.raw_os_error().unwrap_or(libc::EIO));
                return None;
            }
        }
    }
    set_errno(libc::EEXIST);
    None
}

// ---- Glob (pure Rust implementation for Windows) ---------------------------

pub(super) struct WinGlob {
    matches: Vec<Vec<u8>>,
}

impl WinGlob {
    pub(super) fn new() -> Self {
        Self { matches: Vec::new() }
    }

    pub(super) fn append(&mut self, pattern: &[u8], mark: bool) -> GlobRes {
        let found = glob_expand(pattern, mark);
        self.matches.extend(found);
        GlobRes::Ok
    }

    pub(super) fn append_nocheck(&mut self, pattern: &[u8]) -> GlobRes {
        let found = glob_expand(pattern, false);
        if found.is_empty() {
            let end = pattern.iter().position(|&b| b == 0).unwrap_or(pattern.len());
            self.matches.push(pattern[..end].to_vec());
        } else {
            self.matches.extend(found);
        }
        GlobRes::Ok
    }

    pub(super) fn paths(&self) -> Vec<Vec<u8>> {
        self.matches.clone()
    }
}

fn has_glob_meta(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, b'*' | b'?' | b'['))
}

fn glob_match(pat: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0, 0);
    let (mut star_p, mut star_t) = (None, 0);
    while ti < text.len() {
        if pi < pat.len() && pat[pi] == b'*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if pi < pat.len() && pat[pi] == b'?' {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == b'[' {
            if let Some((matched, next_p)) = match_bracket(&pat[pi + 1..], text[ti]) {
                if matched {
                    pi = pi + 1 + next_p;
                    ti += 1;
                    continue;
                }
            }
            if let Some(sp) = star_p {
                pi = sp + 1;
                star_t += 1;
                ti = star_t;
            } else {
                return false;
            }
        } else if pi < pat.len() && pat[pi].eq_ignore_ascii_case(&text[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

fn match_bracket(pat: &[u8], ch: u8) -> Option<(bool, usize)> {
    let mut i = 0;
    let negate = if i < pat.len() && matches!(pat[i], b'!' | b'^') {
        i += 1;
        true
    } else {
        false
    };
    let mut matched = false;
    while i < pat.len() {
        if pat[i] == b']' && i > usize::from(negate) {
            return Some((matched ^ negate, i + 1));
        }
        if i + 2 < pat.len() && pat[i + 1] == b'-' && pat[i + 2] != b']' {
            if ch >= pat[i] && ch <= pat[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == pat[i] {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

fn glob_expand(pattern: &[u8], mark: bool) -> Vec<Vec<u8>> {
    let end = pattern.iter().position(|&b| b == 0).unwrap_or(pattern.len());
    let pat_str = String::from_utf8_lossy(&pattern[..end]);
    let norm = pat_str.replace('\\', "/");
    if !has_glob_meta(&norm) {
        let p = Path::new(norm.as_str());
        if let Ok(md) = std::fs::metadata(p) {
            let mut out = norm.into_bytes();
            if mark && md.is_dir() && !out.ends_with(b"/") {
                out.push(b'/');
            }
            return vec![out];
        }
        return Vec::new();
    }
    // Split prefix (drive / leading slash) and path segments.
    let (prefix, rest) = if norm.len() >= 3 && norm.as_bytes()[1] == b':' && norm.as_bytes()[2] == b'/' {
        (&norm[..3], &norm[3..])
    } else if let Some(r) = norm.strip_prefix('/') {
        ("/", r)
    } else {
        ("", norm.as_str())
    };
    let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let mut cur: Vec<String> = vec![prefix.to_string()];
    for seg in &segs {
        let mut next = Vec::new();
        for base in &cur {
            if !has_glob_meta(seg) {
                let cand = if base.is_empty() || base.ends_with('/') {
                    format!("{base}{seg}")
                } else {
                    format!("{base}/{seg}")
                };
                if Path::new(&cand).exists() {
                    next.push(cand);
                }
            } else {
                let dir = if base.is_empty() { "." } else { base.as_str() };
                if let Ok(rd) = std::fs::read_dir(dir) {
                    let mut names: Vec<String> = rd
                        .filter_map(Result::ok)
                        .filter_map(|e| e.file_name().into_string().ok())
                        .filter(|name| {
                            if name.starts_with('.') && !seg.starts_with('.') {
                                return false;
                            }
                            glob_match(seg.as_bytes(), name.as_bytes())
                        })
                        .collect();
                    names.sort();
                    for name in names {
                        let cand = if base.is_empty() || base.ends_with('/') {
                            format!("{base}{name}")
                        } else {
                            format!("{base}/{name}")
                        };
                        next.push(cand);
                    }
                }
            }
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    cur.sort();
    cur.into_iter()
        .map(|s| {
            let mut b = s.into_bytes();
            if mark && Path::new(std::str::from_utf8(&b).unwrap_or("")).is_dir() && !b.ends_with(b"/") {
                b.push(b'/');
            }
            b
        })
        .collect()
}

// ---- Locales ---------------------------------------------------------------

/// Windows CRT locale categories (`<locale.h>`): `LC_ALL=0..LC_TIME=5` plus a
/// synthetic `LC_MESSAGES=6` slot for R's `Sys.getlocale("LC_MESSAGES")`.
pub mod category {
    pub use libc::{LC_ALL, LC_COLLATE, LC_CTYPE, LC_MONETARY, LC_NUMERIC, LC_TIME, c_int};
    pub const LC_MESSAGES: c_int = 6;
}

const CATEGORIES: [(c_int, &str); 7] = [
    (category::LC_ALL, "LC_ALL"),
    (category::LC_COLLATE, "LC_COLLATE"),
    (category::LC_CTYPE, "LC_CTYPE"),
    (category::LC_MONETARY, "LC_MONETARY"),
    (category::LC_NUMERIC, "LC_NUMERIC"),
    (category::LC_TIME, "LC_TIME"),
    (category::LC_MESSAGES, "LC_MESSAGES"),
];

fn map_locale_name(name: &[u8]) -> &[u8] {
    match name {
        b"POSIX" => b"C",
        b"C.UTF-8" | b"C.utf8" => b".UTF8",
        _ => name,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LocaleNamesInner {
    names: Vec<Vec<u8>>,
}

impl LocaleNamesInner {
    pub(super) fn c() -> Self {
        Self { names: vec![b"C".to_vec(); CATEGORIES.len()] }
    }

    pub(super) fn default_utf8() -> Self {
        let mut n = Self::c();
        for cat in
            [category::LC_CTYPE, category::LC_COLLATE, category::LC_TIME, category::LC_MONETARY, category::LC_MESSAGES]
        {
            n.names[cat as usize] = b"C.UTF-8".to_vec();
        }
        n
    }

    pub(super) fn collate(&self) -> &[u8] {
        &self.names[category::LC_COLLATE as usize]
    }

    pub(super) fn get(&self, cat: c_int) -> Vec<u8> {
        assert!(CATEGORIES.iter().any(|c| c.0 == cat), "robigo: locale category {cat} is not supported");
        if cat != category::LC_ALL {
            return self.names[cat as usize].clone();
        }
        let first = &self.names[category::LC_CTYPE as usize];
        let same = CATEGORIES
            .iter()
            .filter(|c| c.0 != category::LC_ALL && c.0 != category::LC_MESSAGES)
            .all(|c| self.names[c.0 as usize] == *first);
        if same {
            return if first == b"POSIX" { b"C".to_vec() } else { first.clone() };
        }
        let mut s = Vec::new();
        for (c, name) in CATEGORIES.iter().filter(|c| c.0 != category::LC_ALL && c.0 != category::LC_MESSAGES) {
            s.extend_from_slice(name.as_bytes());
            s.push(b'=');
            s.extend_from_slice(&self.names[*c as usize]);
            s.push(b';');
        }
        s.pop();
        s
    }

    pub(super) fn set(&mut self, cat: c_int, name: &[u8]) -> Option<Vec<u8>> {
        if cat == category::LC_ALL || name.contains(&b';') {
            return None;
        }
        let resolved = if matches!(name, b"C" | b"POSIX") {
            b"C".to_vec()
        } else if matches!(name, b"C.UTF-8" | b"C.utf8" | b"") {
            b"C.UTF-8".to_vec()
        } else if cat == category::LC_MESSAGES {
            name.to_vec()
        } else {
            let mapped = map_locale_name(name);
            let cname = CString::new(mapped).ok()?;
            let _env = env_read();
            // SAFETY: probes whether Windows CRT supports this locale.
            let loc = unsafe { _create_locale(cat, cname.as_ptr()) };
            if loc.is_null() {
                return None;
            }
            // SAFETY: frees the probe locale immediately.
            unsafe { _free_locale(loc) };
            name.to_vec()
        };
        self.names[cat as usize] = resolved.clone();
        Some(resolved)
    }
}

pub(super) struct CollateLocaleInner {
    loc: Option<LocaleT>,
}

impl CollateLocaleInner {
    pub(super) fn new(name: &[u8]) -> Option<Self> {
        if name.contains(&b';') {
            return None;
        }
        if matches!(name, b"C" | b"POSIX" | b"C.UTF-8" | b"C.utf8") {
            return Some(Self { loc: None });
        }
        let mapped = map_locale_name(name);
        let cname = CString::new(mapped).ok()?;
        let _env = env_read();
        // SAFETY: `cname` is NUL-terminated; owned and freed in Drop.
        let loc = unsafe { _create_locale(category::LC_COLLATE, cname.as_ptr()) };
        (!loc.is_null()).then_some(Self { loc: Some(loc) })
    }

    pub(super) fn strcoll(&self, a: &[u8], b: &[u8]) -> Ordering {
        let Some(loc) = self.loc else {
            return a.cmp(b);
        };
        let (Ok(ca), Ok(cb)) = (CString::new(a), CString::new(b)) else {
            return a.cmp(b);
        };
        // SAFETY: two NUL-terminated strings and a live `_locale_t`.
        unsafe { _strcoll_l(ca.as_ptr(), cb.as_ptr(), loc) }.cmp(&0)
    }
}

impl Drop for CollateLocaleInner {
    fn drop(&mut self) {
        if let Some(loc) = self.loc {
            // SAFETY: `loc` came from `_create_locale`, freed once.
            unsafe { _free_locale(loc) };
        }
    }
}

pub(super) fn ctype_codeset(name: &[u8]) -> Option<Vec<u8>> {
    if name.contains(&b';') {
        return None;
    }
    if matches!(name, b"C" | b"POSIX") {
        return Some(b"ASCII".to_vec());
    }
    if name.is_empty()
        || name.eq_ignore_ascii_case(b"C.UTF-8")
        || name.eq_ignore_ascii_case(b"C.utf8")
        || name.ends_with(b".UTF-8")
        || name.ends_with(b".utf8")
        || name.ends_with(b".UTF8")
        || name.ends_with(b".65001")
    {
        return Some(b"UTF-8".to_vec());
    }
    let cname = CString::new(name).ok()?;
    let _env = env_read();
    // SAFETY: probes locale validity.
    let loc = unsafe { _create_locale(category::LC_CTYPE, cname.as_ptr()) };
    if loc.is_null() {
        return None;
    }
    // SAFETY: frees the probe locale.
    unsafe { _free_locale(loc) };
    Some(b"UTF-8".to_vec())
}

pub(super) fn env_locale() -> EnvLocale {
    let names = super::LocaleNames(LocaleNamesInner::default_utf8());
    EnvLocale { codeset: b"UTF-8".to_vec(), failed: Vec::new(), names }
}

pub(super) fn localeconv_for(_numeric: &[u8], _monetary: &[u8]) -> LocaleConv {
    let max = i8::MAX as i32;
    LocaleConv {
        decimal_point: b".".to_vec(),
        thousands_sep: Vec::new(),
        grouping: Vec::new(),
        int_curr_symbol: Vec::new(),
        currency_symbol: Vec::new(),
        mon_decimal_point: Vec::new(),
        mon_thousands_sep: Vec::new(),
        mon_grouping: Vec::new(),
        positive_sign: Vec::new(),
        negative_sign: Vec::new(),
        int_frac_digits: max,
        frac_digits: max,
        p_cs_precedes: max,
        p_sep_by_space: max,
        n_cs_precedes: max,
        n_sep_by_space: max,
        p_sign_posn: max,
        n_sign_posn: max,
    }
}

// ---- Pure-Rust Iconv for Windows -------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Enc {
    Utf8,
    Ascii,
    Latin1,
    Cp1252,
    Utf16Le,
    Utf16Be,
    Utf32Le,
    Utf32Be,
}

fn parse_enc(raw: &[u8], utf8_default: bool) -> Option<(Enc, bool, bool)> {
    let s = std::str::from_utf8(raw).ok()?.trim();
    let mut translit = false;
    let mut ignore = false;
    let mut base = s;
    loop {
        if let Some(rest) = base.strip_suffix("//TRANSLIT").or_else(|| base.strip_suffix("//translit")) {
            translit = true;
            base = rest;
        } else if let Some(rest) = base.strip_suffix("//IGNORE").or_else(|| base.strip_suffix("//ignore")) {
            ignore = true;
            base = rest;
        } else {
            break;
        }
    }
    let up = base.to_ascii_uppercase();
    let enc = match up.as_str() {
        "" => {
            if utf8_default {
                Enc::Utf8
            } else {
                Enc::Ascii
            }
        }
        "UTF-8" | "UTF8" | "65001" | "CP65001" => Enc::Utf8,
        "ASCII" | "US-ASCII" | "ANSI_X3.4-1968" | "C" => Enc::Ascii,
        "LATIN1" | "LATIN-1" | "ISO-8859-1" | "ISO8859-1" | "ISO_8859-1" | "8859-1" => Enc::Latin1,
        "CP1252" | "WINDOWS-1252" | "1252" | "WIN-1252" => Enc::Cp1252,
        "UTF-16LE" | "UTF16LE" | "UCS-2LE" | "UCS2LE" | "WCHAR_T" => Enc::Utf16Le,
        "UTF-16BE" | "UTF16BE" | "UCS-2BE" | "UCS2BE" => Enc::Utf16Be,
        "UTF-32LE" | "UTF32LE" | "UCS-4LE" | "UCS4LE" => Enc::Utf32Le,
        "UTF-32BE" | "UTF32BE" | "UCS-4BE" | "UCS4BE" => Enc::Utf32Be,
        _ => return None,
    };
    Some((enc, translit, ignore))
}

const CP1252_80_9F: [u32; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x008D,
    0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A,
    0x0153, 0x009D, 0x017E, 0x0178,
];

fn decode_one(enc: Enc, inp: &[u8]) -> Result<(char, usize), IconvStop> {
    if inp.is_empty() {
        return Err(IconvStop::Incomplete);
    }
    match enc {
        Enc::Ascii => {
            if inp[0] < 0x80 {
                Ok((inp[0] as char, 1))
            } else {
                Err(IconvStop::Illegal)
            }
        }
        Enc::Latin1 => Ok((char::from(inp[0]), 1)),
        Enc::Cp1252 => {
            let b = inp[0];
            if (0x80..=0x9F).contains(&b) {
                let cp = CP1252_80_9F[(b - 0x80) as usize];
                Ok((char::from_u32(cp).unwrap_or('\u{FFFD}'), 1))
            } else {
                Ok((char::from(b), 1))
            }
        }
        Enc::Utf8 => match std::str::from_utf8(inp) {
            Ok(s) => {
                let ch = s.chars().next().unwrap();
                Ok((ch, ch.len_utf8()))
            }
            Err(e) => {
                if e.valid_up_to() > 0 {
                    let s = std::str::from_utf8(&inp[..e.valid_up_to()]).unwrap();
                    let ch = s.chars().next().unwrap();
                    Ok((ch, ch.len_utf8()))
                } else if e.error_len().is_none() {
                    Err(IconvStop::Incomplete)
                } else {
                    Err(IconvStop::Illegal)
                }
            }
        },
        Enc::Utf16Le | Enc::Utf16Be => {
            if inp.len() < 2 {
                return Err(IconvStop::Incomplete);
            }
            let u1 = if enc == Enc::Utf16Le {
                u16::from_le_bytes([inp[0], inp[1]])
            } else {
                u16::from_be_bytes([inp[0], inp[1]])
            };
            if (0xD800..=0xDBFF).contains(&u1) {
                if inp.len() < 4 {
                    return Err(IconvStop::Incomplete);
                }
                let u2 = if enc == Enc::Utf16Le {
                    u16::from_le_bytes([inp[2], inp[3]])
                } else {
                    u16::from_be_bytes([inp[2], inp[3]])
                };
                if !(0xDC00..=0xDFFF).contains(&u2) {
                    return Err(IconvStop::Illegal);
                }
                let cp = 0x10000 + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                Ok((char::from_u32(cp).ok_or(IconvStop::Illegal)?, 4))
            } else if (0xDC00..=0xDFFF).contains(&u1) {
                Err(IconvStop::Illegal)
            } else {
                Ok((char::from_u32(u1 as u32).ok_or(IconvStop::Illegal)?, 2))
            }
        }
        Enc::Utf32Le | Enc::Utf32Be => {
            if inp.len() < 4 {
                return Err(IconvStop::Incomplete);
            }
            let cp = if enc == Enc::Utf32Le {
                u32::from_le_bytes([inp[0], inp[1], inp[2], inp[3]])
            } else {
                u32::from_be_bytes([inp[0], inp[1], inp[2], inp[3]])
            };
            Ok((char::from_u32(cp).ok_or(IconvStop::Illegal)?, 4))
        }
    }
}

fn encode_one(enc: Enc, ch: char, out: &mut [u8]) -> Result<usize, IconvStop> {
    match enc {
        Enc::Utf8 => {
            let need = ch.len_utf8();
            if out.len() < need {
                return Err(IconvStop::TooBig);
            }
            ch.encode_utf8(&mut out[..need]);
            Ok(need)
        }
        Enc::Ascii => {
            if (ch as u32) >= 0x80 {
                return Err(IconvStop::Illegal);
            }
            if out.is_empty() {
                return Err(IconvStop::TooBig);
            }
            out[0] = ch as u8;
            Ok(1)
        }
        Enc::Latin1 => {
            if (ch as u32) > 0xFF {
                return Err(IconvStop::Illegal);
            }
            if out.is_empty() {
                return Err(IconvStop::TooBig);
            }
            out[0] = ch as u8;
            Ok(1)
        }
        Enc::Cp1252 => {
            let b = if (ch as u32) < 0x80 || ((ch as u32) >= 0xA0 && (ch as u32) <= 0xFF) {
                ch as u8
            } else if let Some(idx) = CP1252_80_9F.iter().position(|&cp| cp == ch as u32) {
                0x80 + idx as u8
            } else {
                return Err(IconvStop::Illegal);
            };
            if out.is_empty() {
                return Err(IconvStop::TooBig);
            }
            out[0] = b;
            Ok(1)
        }
        Enc::Utf16Le | Enc::Utf16Be => {
            let mut u = [0u16; 2];
            let s = ch.encode_utf16(&mut u);
            let need = s.len() * 2;
            if out.len() < need {
                return Err(IconvStop::TooBig);
            }
            for (i, &w) in s.iter().enumerate() {
                let bytes = if enc == Enc::Utf16Le { w.to_le_bytes() } else { w.to_be_bytes() };
                out[2 * i] = bytes[0];
                out[2 * i + 1] = bytes[1];
            }
            Ok(need)
        }
        Enc::Utf32Le | Enc::Utf32Be => {
            if out.len() < 4 {
                return Err(IconvStop::TooBig);
            }
            let bytes = if enc == Enc::Utf32Le { (ch as u32).to_le_bytes() } else { (ch as u32).to_be_bytes() };
            out[..4].copy_from_slice(&bytes);
            Ok(4)
        }
    }
}

pub(super) struct WinIconv {
    to: Enc,
    from: Enc,
    translit: bool,
    ignore: bool,
}

impl WinIconv {
    pub(super) fn open(to: &[u8], from: &[u8], utf8: bool) -> Result<Self, IconvOpenError> {
        let (to_enc, translit, ignore) = parse_enc(to, utf8).ok_or(IconvOpenError::Unsupported)?;
        let (from_enc, _, _) = parse_enc(from, utf8).ok_or(IconvOpenError::Unsupported)?;
        Ok(Self { to: to_enc, from: from_enc, translit, ignore })
    }

    pub(super) fn iconv(&mut self, input: Option<&[u8]>, out: &mut [u8]) -> (usize, usize, Option<IconvStop>) {
        let Some(inp) = input else {
            return (0, 0, None);
        };
        let (mut ri, mut wi) = (0usize, 0usize);
        while ri < inp.len() {
            match decode_one(self.from, &inp[ri..]) {
                Ok((ch, used)) => match encode_one(self.to, ch, &mut out[wi..]) {
                    Ok(n) => {
                        ri += used;
                        wi += n;
                    }
                    Err(IconvStop::TooBig) => return (ri, wi, Some(IconvStop::TooBig)),
                    Err(IconvStop::Illegal) => {
                        if self.ignore {
                            ri += used;
                        } else if self.translit {
                            if wi >= out.len() {
                                return (ri, wi, Some(IconvStop::TooBig));
                            }
                            out[wi] = b'?';
                            ri += used;
                            wi += 1;
                        } else {
                            return (ri, wi, Some(IconvStop::Illegal));
                        }
                    }
                    Err(other) => return (ri, wi, Some(other)),
                },
                Err(IconvStop::Illegal) if self.ignore => {
                    ri += 1;
                }
                Err(stop) => return (ri, wi, Some(stop)),
            }
        }
        (ri, wi, None)
    }
}
