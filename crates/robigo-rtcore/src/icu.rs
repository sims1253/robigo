//! Lazy dynamic loader for the system's ICU library (`libicui18n.so`),
//! ported from GNU R 4.6.2 (`src/main/util.c:do_ICUset`, `do_ICUget`,
//! `Scollate`).
//!
//! Only loaded on demand when `icuSetCollate` requests a tailored locale or
//! collator attribute; default `C.UTF-8` root collation stays on ICU4X
//! (`robigo-text`) with zero `dlopen` overhead at startup.

#![allow(unsafe_code)]

use std::cmp::Ordering;
use std::ffi::{CStr, CString, c_char, c_int};
use std::sync::{Mutex, OnceLock};

type UErrorCode = i32;
enum UCollator {}

// R: util.c's copy of ucol.h (UColAttribute, UColAttributeValue)
pub const FRENCH_COLLATION: i32 = 0;
pub const ALTERNATE_HANDLING: i32 = 1;
pub const CASE_FIRST: i32 = 2;
pub const CASE_LEVEL: i32 = 3;
pub const NORMALIZATION_MODE: i32 = 4;
pub const HIRAGANA_QUATERNARY_MODE: i32 = 6;
pub const OFF: i32 = 16;
pub const ON: i32 = 17;
pub const SHIFTED: i32 = 20;
pub const NON_IGNORABLE: i32 = 21;
pub const LOWER_FIRST: i32 = 24;
pub const UPPER_FIRST: i32 = 25;
const ACTUAL_LOCALE: c_int = 0;
const VALID_LOCALE: c_int = 1;

/// R: util.c:ATtable (GNU R 4.6.2 lines 2492-2513). The entries with a
/// trailing space never match, matching GNU R verbatim.
pub const AT_TABLE: &[(&str, i32)] = &[
    ("case_first", CASE_FIRST),
    ("upper", UPPER_FIRST),
    ("lower", LOWER_FIRST),
    ("default ", -1),
    ("strength", 999),
    ("primary ", 0),
    ("secondary ", 1),
    ("tertiary ", 2),
    ("quaternary ", 3),
    ("identical ", 15),
    ("french_collation", FRENCH_COLLATION),
    ("on", ON),
    ("off", OFF),
    ("normalization", NORMALIZATION_MODE),
    ("alternate_handling", ALTERNATE_HANDLING),
    ("non_ignorable", NON_IGNORABLE),
    ("shifted", SHIFTED),
    ("case_level", CASE_LEVEL),
    ("hiragana_quaternary", HIRAGANA_QUATERNARY_MODE),
];

struct Lib {
    uloc_set_default: unsafe extern "C" fn(*const c_char, *mut UErrorCode),
    open: unsafe extern "C" fn(*const c_char, *mut UErrorCode) -> *mut UCollator,
    close: unsafe extern "C" fn(*mut UCollator),
    set_strength: unsafe extern "C" fn(*mut UCollator, c_int),
    set_attribute: unsafe extern "C" fn(*mut UCollator, c_int, c_int, *mut UErrorCode),
    get_locale_by_type: unsafe extern "C" fn(*const UCollator, c_int, *mut UErrorCode) -> *const c_char,
    strcoll_utf8:
        unsafe extern "C" fn(*const UCollator, *const c_char, i32, *const c_char, i32, *mut UErrorCode) -> c_int,
}

#[cfg(all(unix, not(robigo_no_c)))]
fn soname(major: Option<u32>) -> CString {
    let name = match major {
        Some(n) => format!("libicui18n.so.{n}"),
        None => "libicui18n.so".to_string(),
    };
    CString::new(name).unwrap_or_default()
}

#[cfg(all(unix, not(robigo_no_c)))]
fn cached() -> &'static [Option<u32>] {
    static CACHED: OnceLock<Vec<Option<u32>>> = OnceLock::new();
    robigo_heap::once_excluding_fork(&CACHED, || {
        let mut v = robigo_inputs::read("/etc/ld.so.cache").map(|c| ld_cache_icu(&c)).unwrap_or_default();
        v.sort_by_key(|m| std::cmp::Reverse(m.unwrap_or(u32::MAX)));
        v.dedup();
        v
    })
}

#[cfg(all(unix, not(robigo_no_c)))]
const CACHE_FLAGS: Option<i32> = if cfg!(not(all(target_os = "linux", target_env = "gnu"))) {
    None
} else if cfg!(target_arch = "x86_64") {
    Some(0x0303) // FLAG_X8664_LIB64 | FLAG_ELF_LIBC6
} else if cfg!(target_arch = "aarch64") {
    Some(0x0a03) // FLAG_AARCH64_LIB64 | FLAG_ELF_LIBC6
} else {
    None
};

#[cfg(all(unix, not(robigo_no_c)))]
fn ld_cache_icu(cache: &[u8]) -> Vec<Option<u32>> {
    let mut out = Vec::new();
    let Some(flags) = CACHE_FLAGS else { return out };
    if !cache.starts_with(b"glibc-ld.so.cache1.1") || cache.len() < 48 {
        return out;
    }
    let u32_at = |i: usize| cache.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    const NAME: &[u8] = b"libicui18n.so";
    let n = u32_at(20).unwrap_or(0) as usize;
    for e in (0..n).map(|i| 48 + 24 * i) {
        let (Some(f), Some(key)) = (u32_at(e), u32_at(e + 4)) else { break };
        let key = key as usize;
        if f as i32 != flags || cache.get(key..key + NAME.len()) != Some(NAME) {
            continue;
        }
        let rest = cache[key + NAME.len()..].split(|&c| c == 0).next().unwrap_or_default();
        match rest {
            [] => out.push(None),
            [b'.', digits @ ..] => {
                if let Some(n) = std::str::from_utf8(digits).ok().and_then(|d| d.parse().ok()) {
                    out.push(Some(n));
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(all(unix, not(robigo_no_c)))]
fn candidates() -> Vec<(CString, Option<u32>)> {
    let mut v: Vec<_> = cached().iter().map(|&major| (soname(major), major)).collect();
    if cfg!(target_os = "macos") {
        v.push((c"libicucore.A.dylib".to_owned(), None));
    } else {
        v.push((soname(None), None));
        v.extend((50..=99).rev().map(|n| (soname(Some(n)), Some(n))));
    }
    v
}

#[cold]
#[inline(never)]
fn lib() -> Option<&'static Lib> {
    static LIB: OnceLock<Option<Lib>> = OnceLock::new();
    robigo_heap::once_excluding_fork(&LIB, load).as_ref()
}

/// A target that runs no native code (`robigo_no_c`) or Windows (which uses
/// ICU4X root collation in `robigo-text`) loads no system ICU library.
#[cfg(any(robigo_no_c, windows))]
fn load() -> Option<Lib> {
    None
}

/// The system's ICU, opened with `dlopen`, or None.
#[cfg(all(unix, not(robigo_no_c)))]
fn load() -> Option<Lib> {
    // SAFETY: ICU's C API symbols from ucol.h / uloc.h, matched with the
    // library's version suffix (`_NN` or unsuffixed).
    unsafe {
        for (name, major) in candidates() {
            let h = robigo_inputs::dlopen(&name, libc::RTLD_NOW | libc::RTLD_LOCAL);
            if h.is_null() {
                continue;
            }
            let suffixes: Vec<String> = match major {
                Some(n) => vec![format!("_{n}"), String::new()],
                None => (cached().iter().flatten().copied())
                    .chain((50..=99).rev())
                    .map(|n| format!("_{n}"))
                    .chain([String::new()])
                    .collect(),
            };
            let Some(suffix) = suffixes.into_iter().find(|s| {
                let n = CString::new(format!("ucol_strcollUTF8{s}")).unwrap_or_default();
                !libc::dlsym(h, n.as_ptr()).is_null()
            }) else {
                libc::dlclose(h);
                continue;
            };
            let sym = |n: &str| {
                let n = CString::new(format!("{n}{suffix}")).unwrap_or_default();
                libc::dlsym(h, n.as_ptr())
            };
            macro_rules! sym {
                ($n:literal) => {{
                    let p: *mut std::ffi::c_void = sym($n);
                    if p.is_null() {
                        libc::dlclose(h);
                        continue;
                    }
                    #[allow(clippy::missing_transmute_annotations)]
                    std::mem::transmute::<*mut std::ffi::c_void, _>(p)
                }};
            }
            return Some(Lib {
                uloc_set_default: sym!("uloc_setDefault"),
                open: sym!("ucol_open"),
                close: sym!("ucol_close"),
                set_strength: sym!("ucol_setStrength"),
                set_attribute: sym!("ucol_setAttribute"),
                get_locale_by_type: sym!("ucol_getLocaleByType"),
                strcoll_utf8: sym!("ucol_strcollUTF8"),
            });
        }
        None
    }
}

/// Failure opening a system ICU collator.
#[derive(Debug)]
pub enum OpenError {
    Locale(i32),
    Collator(i32),
}

/// An open `UCollator` owned by one isolate, closed on drop.
pub struct Collator {
    lib: &'static Lib,
    ptr: *mut UCollator,
}

impl Drop for Collator {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is an open UCollator owned exclusively by `self`.
        unsafe { (self.lib.close)(self.ptr) }
    }
}

/// ICU's default locale is process-wide; serialize `uloc_setDefault` + `ucol_open(NULL)`.
static DEFAULT_LOCALE: Mutex<()> = Mutex::new(());

impl Collator {
    /// `uloc_setDefault(locale)` and `ucol_open(NULL)`, as GNU R's `do_ICUset` opens it.
    #[cold]
    #[inline(never)]
    pub fn open_default(locale: &str) -> Result<Collator, OpenError> {
        let Some(lib) = lib() else { return Err(OpenError::Collator(-1)) };
        let locale = locale.as_bytes();
        let n = locale.iter().position(|&c| c == 0).unwrap_or(locale.len());
        let locale = CString::new(&locale[..n]).unwrap_or_default();
        let _guard = DEFAULT_LOCALE.lock().unwrap_or_else(|e| e.into_inner());
        let mut status: UErrorCode = 0;
        // SAFETY: `locale` is NUL-terminated; `NULL` opens the default locale's collator.
        unsafe {
            (lib.uloc_set_default)(locale.as_ptr(), &mut status);
            if status > 0 {
                return Err(OpenError::Locale(status));
            }
            let ptr = (lib.open)(std::ptr::null(), &mut status);
            if status > 0 || ptr.is_null() {
                if !ptr.is_null() {
                    (lib.close)(ptr);
                }
                return Err(OpenError::Collator(status));
            }
            Ok(Collator { lib, ptr })
        }
    }

    #[cold]
    #[inline(never)]
    pub fn set_strength(&self, strength: i32) {
        // SAFETY: `self.ptr` is an open collator.
        unsafe { (self.lib.set_strength)(self.ptr, strength) }
    }

    #[cold]
    #[inline(never)]
    pub fn set_attribute(&self, attr: i32, value: i32) -> Result<(), i32> {
        let mut status: UErrorCode = 0;
        // SAFETY: `self.ptr` is an open collator.
        unsafe { (self.lib.set_attribute)(self.ptr, attr, value, &mut status) };
        if status > 0 { Err(status) } else { Ok(()) }
    }

    #[cold]
    #[inline(never)]
    pub fn locale(&self, valid: bool) -> Option<String> {
        let mut status: UErrorCode = 0;
        let t = if valid { VALID_LOCALE } else { ACTUAL_LOCALE };
        // SAFETY: `self.ptr` is an open collator; returned pointer lives as long as `self`.
        unsafe {
            let p = (self.lib.get_locale_by_type)(self.ptr, t, &mut status);
            (status <= 0 && !p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
        }
    }

    #[inline(never)]
    pub fn cmp(&self, a: &[u8], b: &[u8]) -> Result<Ordering, i32> {
        let Ok(la) = i32::try_from(a.len()) else { return Err(1) };
        let Ok(lb) = i32::try_from(b.len()) else { return Err(1) };
        let mut status: UErrorCode = 0;
        // SAFETY: `self.ptr` is an open collator and `a`/`b` are UTF-8 byte slices.
        let r = unsafe { (self.lib.strcoll_utf8)(self.ptr, a.as_ptr().cast(), la, b.as_ptr().cast(), lb, &mut status) };
        if status > 0 {
            return Err(status);
        }
        Ok(r.cmp(&0))
    }
}
