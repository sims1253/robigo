//! sysutils.c's and util.c's exports that GNU R's base-package natives use
//! (the A5 note): string translation (`translateChar`,
//! `translateCharUTF8`, `getCharCE`, `installTrChar`), `Mbrtowc`, and the
//! file helpers `R_FileExists` and `RC_fopen`.

use crate::entry;
use crate::memory::r_alloc_cstr;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Root, Sexp};
use std::borrow::Cow;
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};

/// Fixed-address per-isolate buffer for `R_ExpandFileName` (matches GNU R's
/// static `newFileName[PATH_MAX]` buffer without violating L6).
struct ExpandBuf(RefCell<Box<[u8; 4096]>>);
robigo_rtcore::impl_rebuilt_ext!(ExpandBuf);

/// Per-isolate `R_PrintData` (matching `internal/Defn.h:R_PrintData`),
/// boxed so `robigo_rtapi_r_print()` returns a stable pointer (L6).
#[repr(C)]
pub struct RPrintDataC {
    pub width: c_int,
    pub na_width: c_int,
    pub na_width_noquote: c_int,
    pub digits: c_int,
    pub scipen: c_int,
    pub gap: c_int,
    pub quote: c_int,
    pub right: c_int,
    pub max: c_int,
    pub na_string: Sexp,
    pub na_string_noquote: Sexp,
    pub use_source: c_int,
    pub cutoff: c_int,
    pub env: Sexp,
    pub call_args: Sexp,
}

struct PrintDataCell {
    data: Box<std::cell::UnsafeCell<RPrintDataC>>,
    encode_buf: RefCell<Vec<u8>>,
    /// Permanent isolate roots for `R_print.na_string` (`"NA"`) and
    /// `R_print.na_string_noquote` (`"<NA>"`) so GC never collects them while
    /// cached in the untraced `RPrintDataC` struct.
    na_roots: RefCell<Option<(robigo_rtcore::Global, robigo_rtcore::Global)>>,
}
robigo_rtcore::impl_rebuilt_ext!(PrintDataCell);

pub(crate) fn has_na_roots(cx: &Cx) -> bool {
    cx.ext::<PrintDataCell>().is_some_and(|p| p.na_roots.borrow().is_some())
}

#[inline(always)]
pub(crate) fn install(cx: &mut Cx) {
    let nil = cx.nil().sexp();
    cx.set_ext(PrintDataCell {
        data: Box::new(std::cell::UnsafeCell::new(RPrintDataC {
            width: 80,
            na_width: 2,
            na_width_noquote: 4,
            digits: 7,
            scipen: 0,
            gap: 1,
            quote: 1,
            right: 0,
            max: 99999,
            na_string: nil,
            na_string_noquote: nil,
            use_source: 1,
            cutoff: 60,
            env: nil,
            call_args: nil,
        })),
        encode_buf: RefCell::new(Vec::with_capacity(256)),
        na_roots: RefCell::new(None),
    });
}

pub(crate) fn r_print_ptr(cx: &Cx) -> *mut RPrintDataC {
    cx.ext::<PrintDataCell>().expect("robigo-rtapi: sysutils::install not called").data.get()
}

/// `CHECK_CHARSXP(x)` in function `f`: the CHARSXP `x` is.
// R: sysutils.c:CHECK_CHARSXP
fn check_charsxp(cx: &mut Cx, x: Root<'_>, f: &str) -> RResult<()> {
    let r = x.bind(cx);
    if r.as_char().is_some() {
        return Ok(());
    }
    let t = robigo_rtbuiltins::util::type_to_char(r);
    Err(cx.error(&format!("'{f}' must be called on a CHARSXP, but got '{t}'")))
}

/// The CHARSXP `x` (checked) translated by `f` in the isolate's locale.
fn translated<T>(cx: &Cx, x: Root<'_>, f: impl FnOnce(Char<'_>, robigo_rtcore::Locale) -> T) -> T {
    let loc = cx.locale();
    let c: Char<'_> = x.bind(cx).as_char().unwrap();
    f(c, loc)
}

/// `translateChar(c)`: None when the string is already native.
fn native(c: Char<'_>, loc: robigo_rtcore::Locale) -> Result<Option<Vec<u8>>, String> {
    robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), loc).map(owned).map_err(|e| e.to_string())
}

/// What a translation gives C: `CHAR(x)` when nothing changes, else a copy
/// on the R_alloc stack (`copyAndFreeStringBuffer`).
fn hand_out(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'_>,
    x: Root<'_>,
    t: Result<Option<Vec<u8>>, String>,
) -> RResult<*const c_char> {
    match t {
        Ok(None) => {
            let c = x.bind(cx).as_char().unwrap();
            Ok(c.bytes().as_ptr().cast())
        }
        Ok(Some(b)) => r_alloc_cstr(cx, s, &b),
        Err(m) => Err(cx.error(&m)),
    }
}

/// A translation as [`hand_out`] takes it: none when it borrows.
fn owned(t: Cow<'_, [u8]>) -> Option<Vec<u8>> {
    match t {
        Cow::Borrowed(_) => None,
        Cow::Owned(v) => Some(v),
    }
}

entry! {
    /// `translateChar(x)`: the string in the native encoding (what cannot
    /// be converted escaped).
    // R: sysutils.c:translateChar
    [1] fn Rf_translateChar(x: Sexp) -> *const c_char => |cx, s| {
        check_charsxp(cx, x, "translateChar")?;
        let t = translated(cx, x, native);
        hand_out(cx, s, x, t)
    }

    /// `translateCharUTF8(x)`: the string in UTF-8.
    // R: sysutils.c:translateCharUTF8
    [1] fn Rf_translateCharUTF8(x: Sexp) -> *const c_char => |cx, s| {
        check_charsxp(cx, x, "translateCharUTF8")?;
        let t = translated(cx, x, |c, loc| {
            robigo_rtbuiltins::text::to_utf8(robigo_rtbuiltins::coerce::text(c), loc).map(owned).map_err(|e| e.to_string())
        });
        hand_out(cx, s, x, t)
    }

    /// `getCharCE(x)`: the declared encoding, as `cetype_t` (CE_NATIVE 0,
    /// CE_UTF8 1, CE_LATIN1 2, CE_BYTES 3).
    // R: sysutils.c:getCharCE
    [1] fn Rf_getCharCE(x: Sexp) -> c_int => |cx, _s| {
        check_charsxp(cx, x, "getCharCE")?;
        Ok(match x.bind(cx).as_char().unwrap().enc() {
            Encoding::Utf8 => 1,
            Encoding::Latin1 => 2,
            Encoding::Bytes => 3,
            Encoding::Native => 0,
        })
    }

    /// `installTrChar(x)`: the symbol of the string translated (with
    /// escapes where it cannot be: GNU R's back-compatible warning).
    // R: sysutils.c:installTrChar
    [1] fn Rf_installTrChar(x: Sexp) -> Sexp => |cx, s| {
        install_tr_char(cx, s, x)
    }

    /// `installChar(x)`: in R >= 4.0, identical to `installTrChar(x)`.
    // R: sysutils.c:installChar
    [1] fn Rf_installChar(x: Sexp) -> Sexp => |cx, s| {
        install_tr_char(cx, s, x)
    }

    /// `charIsASCII(x)`: whether CHARSXP `x` is pure ASCII.
    // R: sysutils.c:charIsASCII
    [1] fn Rf_charIsASCII(x: Sexp) -> c_int => |cx, _s| {
        check_charsxp(cx, x, "charIsASCII")?;
        Ok(x.bind(cx).as_char().unwrap().bytes().is_ascii() as c_int)
    }

    /// `Rstrdup(s)`: `malloc`-allocated copy of `s` (freed by caller with `free()`).
    // R: util.c:Rstrdup
    [1] fn Rstrdup(s: *const c_char) -> *mut c_void => |cx, _s| {
        // SAFETY: C's contract: NUL-terminated string.
        let bytes = unsafe { CStr::from_ptr(s) }.to_bytes_with_nul();
        // SAFETY: libc::malloc of bytes.len() bytes.
        let p = unsafe { libc::malloc(bytes.len()) };
        if p.is_null() {
            return Err(cx.error("cannot allocate memory for string"));
        }
        // SAFETY: `p` is freshly allocated with `bytes.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len()) };
        Ok(p)
    }

    /// `PrintValue(s)`: print `s` in `R_GlobalEnv`.
    // R: print.c:PrintValue
    [1] fn Rf_PrintValue(x: Sexp) -> () => |cx, s| {
        let global = s.root(cx, cx.global_env());
        robigo_rt::print::print_value_env(cx, x, global)
    }

    /// `R_ExpandFileName(s)`: expand leading `~` into a stable per-isolate
    /// buffer; returns `s` directly when no tilde expansion is needed.
    // R: unix/sys-unix.c:R_ExpandFileName
    [1] fn R_ExpandFileName(s: *const c_char) -> *const c_char => |cx, _s| {
        if s.is_null() {
            return Ok(s);
        }
        // SAFETY: C's contract: NUL-terminated string.
        let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
        if !bytes.starts_with(b"~") {
            return Ok(s);
        }
        let expanded = robigo_rt::connections::r_expand_file_name(cx, bytes)?;
        if expanded.len() >= 4096 {
            return Ok(s);
        }
        if cx.ext::<ExpandBuf>().is_none() {
            cx.set_ext(ExpandBuf(RefCell::new(Box::new([0u8; 4096]))));
        }
        let buf = cx.ext::<ExpandBuf>().unwrap();
        let mut guard = buf.0.borrow_mut();
        guard[..expanded.len()].copy_from_slice(&expanded);
        guard[expanded.len()] = 0;
        Ok(guard.as_ptr().cast())
    }

    /// `R_CheckStack()`.
    // R: errors.c:R_CheckStack
    [0] fn R_CheckStack() -> () => |cx, _s| {
        cx.check_c_stack()
    }

    /// `R_CheckStack2(extra)`.
    // R: errors.c:R_CheckStack2
    [1] fn R_CheckStack2(extra: usize) -> () => |cx, _s| {
        cx.check_c_stack_extra(extra)
    }

    /// `Mbrtowc(wc, s, n, ps)`: one character of `s` (at most `n` bytes)
    /// as a wide character in `*wc` (when `wc` is not null): the bytes it
    /// took, 0 at the end. An invalid or incomplete character is GNU R's
    /// error, the string shown with `<xx>` for the bytes that are not
    /// characters. robigo models UTF-8 and C `LC_CTYPE`s (a byte is a
    /// character in C); `ps` keeps no state between calls in either.
    // R: util.c:Mbrtowc
    [4] fn Rf_mbrtowc(wc: *mut c_void, s: *const c_char, n: usize, ps: *mut c_void) -> usize => |cx, _s| {
        let _ = ps;
        // SAFETY: C's contract: a NUL-terminated string.
        let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
        if n == 0 || bytes.is_empty() {
            return Ok(0);
        }
        let utf8 = cx.locale().utf8;
        match mb_char(&bytes[..bytes.len().min(n)], utf8) {
            Some((ch, used)) => {
                if !wc.is_null() {
                    // SAFETY: C's contract: room for a wchar_t (4 bytes).
                    unsafe { *wc.cast::<u32>() = ch };
                }
                Ok(used)
            }
            None => {
                // a readable version: the characters as they are, `<xx>`
                // for each byte that is not one
                // (n is GNU R's size_t: it counts down past 0 by wrapping,
                // and with no bytes left a character is incomplete)
                let mut err = Vec::new();
                let mut p = 0;
                let mut left = n;
                while p < bytes.len() {
                    match mb_char(&bytes[p..bytes.len().min(p.saturating_add(left))], utf8) {
                        Some((_, used)) => {
                            err.extend_from_slice(&bytes[p..p + used]);
                            p += used;
                            left = left.wrapping_sub(used);
                        }
                        None => {
                            err.extend_from_slice(format!("<{:02x}>", bytes[p]).as_bytes());
                            p += 1;
                            left = left.wrapping_sub(1);
                        }
                    }
                }
                Err(cx.error(&format!("invalid multibyte string at '{}'", String::from_utf8_lossy(&err))))
            }
        }
    }

    /// `R_FileExists(path)`: `stat` of the path, `~` expanded, succeeds.
    // R: sysutils.c:R_FileExists (Unix)
    [1] fn R_FileExists(path: *const c_char) -> c_int => |cx, _s| {
        // SAFETY: C's contract: a NUL-terminated string.
        let p = unsafe { CStr::from_ptr(path) }.to_bytes().to_vec();
        let p = robigo_rt::connections::r_expand_file_name(cx, &p)?;
        Ok(robigo_inputs::exists(&*robigo_rtcore::clib::os_from_bytes(&p)) as c_int)
    }

    /// `RC_fopen(fn, mode, expand)`: `fopen` of the file name `fn` (a
    /// CHARSXP) translated (`translateCharFP`), `~` expanded if asked; NULL
    /// for NA.
    // R: sysutils.c:RC_fopen
    [3] fn RC_fopen(fname: Sexp, mode: *const c_char, expand: c_int) -> *mut c_void => |cx, _s| {
        check_charsxp(cx, fname, "translateCharFP")?;
        if fname.bind(cx).sexp() == cx.na_string().as_ref().sexp() {
            return Ok(std::ptr::null_mut());
        }
        let name: Result<Vec<u8>, String> = translated(cx, fname, |c, loc| {
            robigo_rtbuiltins::text::to_native_fp(robigo_rtbuiltins::coerce::text(c), loc).map(|b| b.into_owned())
        });
        let name = match name {
            Ok(b) => b,
            Err(m) => return Err(cx.error(&m)),
        };
        let name = if expand != 0 { robigo_rt::connections::r_expand_file_name(cx, &name)? } else { name };
        let Ok(cname) = CString::new(name) else { return Ok(std::ptr::null_mut()) };
        #[allow(clippy::disallowed_methods)] // inputs: recorded by note_fopen below
        // SAFETY: a NUL-terminated path and C's mode string.
        let f = unsafe { libc::fopen(cname.as_ptr(), mode) };
        if robigo_inputs::recording() {
            // SAFETY: C's mode string, NUL-terminated.
            let m = unsafe { std::ffi::CStr::from_ptr(mode) };
            robigo_inputs::note_fopen(&cname, m, !f.is_null());
        }
        Ok(f.cast())
    }

    /// `Rf_deparse1(call, abbrev, opts)` (`deparse.c:deparse1`).
    // R: deparse.c:deparse1
    [3] fn Rf_deparse1(call: Sexp, abbrev: bool, opts: c_int) -> Sexp => |cx, s| {
        let lines = match robigo_rt::deparse::deparse1(cx, call.bind(cx), abbrev, opts) {
            Ok(d) => d.lines,
            Err(e) => return Err(cx.error(&e.to_string())),
        };
        crate::memory::alloc(cx, s, |cx| {
            let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(lines.len())?;
            for (i, line) in lines.iter().enumerate() {
                v.set(i, cx.mk_char(line, Encoding::Native)?);
            }
            Ok(v.finish().into())
        })
    }

    /// `Rf_deparse1line(call, abbrev)` (`deparse.c:deparse1line`).
    // R: deparse.c:deparse1line
    [2] fn Rf_deparse1line(call: Sexp, abbrev: bool) -> Sexp => |cx, s| {
        // SIMPLEDEPARSE = 0 in Defn.h
        let line = match robigo_rt::deparse::deparse1line(cx, call.bind(cx), abbrev, 0) {
            Ok(b) => b,
            Err(e) => return Err(cx.error(&e.to_string())),
        };
        crate::memory::alloc(cx, s, |cx| {
            let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
            v.set(0, cx.mk_char(&line, Encoding::Native)?);
            Ok(v.finish().into())
        })
    }

    /// `Rf_EncodeChar(x)` (`printutils.c:EncodeChar`).
    /// Reuses an isolate-local formatting buffer (matching GNU R's `R_StringBuffer`
    /// in `printutils.c`) without allocating on the R heap.
    // R: printutils.c:EncodeChar
    [1] fn Rf_EncodeChar(x: Sexp) -> *const c_char => |cx, _s| {
        check_charsxp(cx, x, "EncodeChar")?;
        let encoded = {
            let c = x.bind(cx).as_char().unwrap();
            let bytes = c.bytes();
            let enc = c.enc();
            cx.encode_char(bytes, enc).into_bytes()
        };
        if cx.ext::<EncodeCharBuf>().is_none() {
            cx.set_ext(EncodeCharBuf(std::cell::RefCell::new(Vec::new())));
        }
        let buf = cx.ext::<EncodeCharBuf>().unwrap();
        let mut b = buf.0.borrow_mut();
        b.clear();
        b.extend_from_slice(&encoded);
        b.push(0);
        Ok(b.as_ptr().cast::<c_char>())
    }

    /// `Rf_wtransChar(x)`: `CHARSXP` converted to NUL-terminated `wchar_t *`
    /// on the `R_alloc` stack (src/main/sysutils.c; called by utils/src/utils.c:charClass).
    // R: sysutils.c:Rf_wtransChar
    [1] fn Rf_wtransChar(x: Sexp) -> *mut c_void => |cx, s| {
        check_charsxp(cx, x, "wtransChar")?;
        let utf8: Vec<u8> = {
            let loc = cx.locale();
            let c = x.bind(cx).as_char().unwrap();
            match robigo_rtbuiltins::text::to_utf8(robigo_rtbuiltins::coerce::text(c), loc) {
                Ok(cow) => cow.into_owned(),
                Err(e) => return Err(cx.error(&e.to_string())),
            }
        };
        let text = String::from_utf8_lossy(&utf8);
        let mut wide: Vec<u8> = Vec::with_capacity((text.chars().count() + 1) * std::mem::size_of::<libc::wchar_t>());
        for ch in text.chars() {
            // (a code point, at most 0x10FFFF, fits wchar_t's 32 bits: i32
            // on x86-64, u32 on aarch64)
            let w = u32::from(ch) as libc::wchar_t;
            wide.extend_from_slice(&w.to_ne_bytes());
        }
        let nul: libc::wchar_t = 0;
        wide.extend_from_slice(&nul.to_ne_bytes());
        let ptr = crate::memory::r_alloc_bytes(cx, s, &wide)?;
        Ok(ptr.cast_mut().cast())
    }

    /// `R_ReadConsole(prompt, buf, len, addtohistory)` (src/unix/sys-std.c;
    /// declared in Rinterface.h): reads from the isolate's shared `ConsoleStdin`
    /// so interactive `menu()` / `scan()` see lines already buffered by the REPL.
    /// In an embedding application that replaced `ptr_R_ReadConsole`, its
    /// callback (unix/system.c's `R_ReadConsole`).
    // R: unix/sys-std.c:Rstd_ReadConsole, unix/system.c:R_ReadConsole
    [4] fn R_ReadConsole(prompt: *const c_char, buf: *mut c_void, len: c_int, addtohistory: c_int) -> c_int => |cx, _s| {
        // (a bounded host transition: the callback may call back into R)
        // SAFETY: R_ReadConsole's contract, the caller's: `prompt` a
        // NUL-terminated string, `buf` `len` writable bytes.
        if let Some(n) = unsafe { cx.front_end_read_console(prompt, buf, len, addtohistory) }? {
            return Ok(n);
        }
        let prompt_bytes: &[u8] = if robigo_rtbuiltins::sysutils::interactive(cx) && !prompt.is_null() {
            // SAFETY: NUL-terminated prompt string.
            unsafe { CStr::from_ptr(prompt) }.to_bytes()
        } else {
            b""
        };
        if buf.is_null() || len <= 1 {
            if !prompt_bytes.is_empty() {
                cx.write_console_out(prompt_bytes);
            }
            cx.flush_console();
            return Ok(0);
        }
        let Some(line) = robigo_rt::repl::read_console_bytes(cx, prompt_bytes, len as usize)? else {
            return Ok(0);
        };
        let n = line.len().min((len as usize) - 1);
        let dst = buf.cast::<u8>();
        // SAFETY: caller provides `buf` of size `len > n`.
        unsafe {
            std::ptr::copy_nonoverlapping(line.as_ptr(), dst, n);
            *dst.add(n) = 0;
        }
        Ok(1)
    }

    /// `R_strtod5(str, endptr, dec, NA, exact)` (src/main/util.c):
    /// propagates `numerals = "warn.loss"` accuracy-loss warnings.
    // R: util.c:R_strtod5
    [5] fn R_strtod5(
        s: *const c_char,
        endptr: *mut c_void,
        dec: c_int,
        na: c_int,
        exact: c_int,
    ) -> f64 => |cx, _s| {
        let endp = endptr.cast::<*mut c_char>();
        if s.is_null() {
            if !endp.is_null() {
                // SAFETY: caller's writable `endptr`.
                unsafe { *endp = std::ptr::null_mut() };
            }
            return Ok(0.0);
        }
        // SAFETY: `s` is a NUL-terminated C string.
        let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
        let (val, consumed, warn_loss) =
            robigo_text::strtod::r_strtod5_checked(bytes, (dec & 0xff) as u8, na != 0, exact);
        if !endp.is_null() {
            // SAFETY: `consumed <= bytes.len()`, within the C string.
            unsafe { *endp = s.add(consumed).cast_mut() };
        }
        if warn_loss {
            let shown = String::from_utf8_lossy(bytes);
            cx.warning(&format!("accuracy loss in conversion from \"{shown}\" to numeric"))?;
        }
        Ok(val)
    }

    /// `Rf_PrintDefaults()`: populate the isolate's `R_print` from `options()`.
    // R: print.c:PrintDefaults
    [0] fn Rf_PrintDefaults() -> () => |cx, s| {
        let opt_i32 = |cx: &mut Cx, name: &[u8]| -> RResult<Option<i32>> {
            let v = robigo_rtbuiltins::options::get_option(cx, s, name)?;
            let r = v.bind(cx);
            Ok(match r.view() {
                robigo_rtcore::View::Int(iv) if !iv.is_empty() => Some(iv.get(0)),
                robigo_rtcore::View::Real(rv) if !rv.is_empty() => {
                    let d = rv.get(0);
                    if d.is_finite() && d >= i32::MIN as f64 && d <= i32::MAX as f64 {
                        Some(d as i32)
                    } else {
                        None
                    }
                }
                _ => None,
            })
        };
        let digits = opt_i32(cx, b"digits")?.filter(|d| (1..=22).contains(d)).unwrap_or(7);
        let scipen = opt_i32(cx, b"scipen")?.filter(|&sp| sp != i32::MIN).unwrap_or(0);
        let width = opt_i32(cx, b"width")?.filter(|w| (10..=10000).contains(w)).unwrap_or(80);
        let max = opt_i32(cx, b"max.print")?.filter(|&m| m >= 0).unwrap_or(99999);
        let cutoff = opt_i32(cx, b"deparse.cutoff")?.filter(|c| (12..=500).contains(c)).unwrap_or(60);
        let (na_str_live, na_nq_live) = {
            let existing = cx
                .ext::<PrintDataCell>()
                .expect("robigo-rtapi: sysutils::install not called")
                .na_roots
                .borrow()
                .as_ref()
                .map(|(a, b)| (a.bind(cx).sexp(), b.bind(cx).sexp()));
            match existing {
                Some(pair) => pair,
                None => {
                    let na_str =
                        crate::memory::alloc(cx, s, |cx| Ok(cx.mk_char(b"NA", robigo_rtcore::Encoding::Native)?.into()))?;
                    // SAFETY: `na_str` is a freshly allocated live CHARSXP; root across the next allocation.
                    let na_str_r = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(na_str, cx) });
                    let na_nq = crate::memory::alloc(cx, s, |cx| {
                        Ok(cx.mk_char(b"<NA>", robigo_rtcore::Encoding::Native)?.into())
                    })?;
                    // SAFETY: `na_nq` is a freshly allocated live CHARSXP of this isolate.
                    let na_nq_r = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(na_nq, cx) });
                    let g_str = cx.global(na_str_r.bind(cx));
                    let g_nq = cx.global(na_nq_r.bind(cx));
                    let pair = (g_str.bind(cx).sexp(), g_nq.bind(cx).sexp());
                    *cx.ext::<PrintDataCell>()
                        .expect("robigo-rtapi: sysutils::install not called")
                        .na_roots
                        .borrow_mut() = Some((g_str, g_nq));
                    pair
                }
            }
        };
        let global_env = cx.global_env().sexp();
        // SAFETY: per-isolate `R_PrintData` initialized by `sysutils::install`.
        unsafe {
            let p = &mut *r_print_ptr(cx);
            p.width = width;
            p.na_width = 2;
            p.na_width_noquote = 4;
            p.digits = digits;
            p.scipen = scipen;
            p.gap = 1;
            p.quote = 1;
            p.right = 0;
            p.max = max;
            p.na_string = na_str_live;
            p.na_string_noquote = na_nq_live;
            p.use_source = 1;
            p.cutoff = cutoff;
            p.env = global_env;
        }
        Ok(())
    }

    /// `Rf_EncodeElement0(x, indx, quote, dec)` (src/main/printutils.c; called
    /// by utils/src/io.c:writetable): formats into the isolate's reusable
    /// buffer (no R heap allocation, no GC safepoint). The returned pointer is
    /// valid only until the next `Rf_EncodeElement0` call on this isolate: the
    /// shared buffer is cleared (and may reallocate) then, so C callers must
    /// consume or copy it before calling again.
    // R: printutils.c:EncodeElement0
    [4] fn Rf_EncodeElement0(x: Sexp, indx: isize, quote: c_int, dec: *const c_char) -> *const c_char => |cx, _s| {
        let r = x.bind(cx);
        if !matches!(
            r.view(),
            robigo_rtcore::View::Lgl(_)
                | robigo_rtcore::View::Int(_)
                | robigo_rtcore::View::Real(_)
                | robigo_rtcore::View::Str(_)
                | robigo_rtcore::View::Cplx(_)
                | robigo_rtcore::View::Raw(_)
        ) {
            let t = robigo_rtbuiltins::util::type_to_char(r);
            return Err(cx.error(&format!("unimplemented type '{t}' in 'EncodeElement0'")));
        }
        debug_assert!(indx >= 0, "Rf_EncodeElement0: negative indx");
        let idx = usize::try_from(indx).unwrap_or(0);
        let quote_byte = (quote as u32 & 0xff) as u8;
        // SAFETY: `dec` is NULL or a NUL-terminated C string.
        let dec_bytes: &[u8] = if dec.is_null() { b"." } else { unsafe { CStr::from_ptr(dec) }.to_bytes() };
        let cell = cx.ext::<PrintDataCell>().expect("robigo-rtapi: sysutils::install not called");
        // SAFETY: per-isolate `R_PrintData` initialized by `sysutils::install`.
        let p = unsafe { &*cell.data.get() };
        let pp = robigo_text::PrintParams {
            digits: p.digits.clamp(1, 22),
            scipen: p.scipen,
            na_string: robigo_text::Str::new(b"NA", robigo_text::Enc::Native),
            na_string_noquote: robigo_text::Str::new(b"<NA>", robigo_text::Enc::Native),
            na_width: 2,
            na_width_noquote: 4,
            locale: robigo_rtbuiltins::text::ctype(cx.locale()),
        };
        let mut buf = cell.encode_buf.borrow_mut();
        buf.clear();
        robigo_rt::deparse::encode_element0(cx, r, idx, quote_byte, dec_bytes, &pp, &mut buf);
        buf.push(0);
        Ok(buf.as_ptr().cast())
    }
}

/// Reusable isolate-local buffer for `Rf_EncodeChar` (GNU R's `printutils.c` buffer).
struct EncodeCharBuf(std::cell::RefCell<Vec<u8>>);
robigo_rtcore::impl_rebuilt_ext!(EncodeCharBuf);

/// Shared body of `Rf_installTrChar` and `Rf_installChar`.
// R: sysutils.c:installTrChar
pub(crate) fn install_tr_char(cx: &mut Cx, s: robigo_rtcore::Scope<'_>, x: Root<'_>) -> RResult<Sexp> {
    check_charsxp(cx, x, "installTrChar")?;
    let r = {
        let c = x.bind(cx).as_char().unwrap();
        robigo_rtbuiltins::text::install_tr_name(robigo_rtbuiltins::coerce::text(c), cx.locale())
            .map(|(n, w)| (n.into_owned(), w))
    };
    let (name, w) = r.map_err(|d| cx.raise(d))?;
    if let Some(w) = w {
        cx.warning(&w)?;
    }
    if let Some(sym) = cx.find_symbol(&name) {
        return Ok(sym.as_ref().sexp());
    }
    crate::memory::alloc(cx, s, |cx| Ok(cx.install_tr(x.bind(cx).as_char().unwrap(), &name)?.into()))
}

/// Per-isolate `R_print` accessor (`internal/Print.h`).
///
/// # Safety
/// Called from C code of the thread's isolate.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_r_print() -> *mut RPrintDataC {
    // SAFETY: called from C code of the thread's isolate; does not collect.
    unsafe { robigo_rtcore::enter_leaf(r_print_ptr) }
}

/// `Ri18n_wctype(name)` (`rlocale.c`): character-class descriptor in the
/// isolate's `LC_CTYPE` (`C.UTF-8` or `C`), independent of ambient C locale.
///
/// # Safety
/// `name` is a NUL-terminated C string; called from C code of the thread's isolate.
// R: main/rlocale.c:Ri18n_wctype
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Ri18n_wctype(name: *const c_char) -> libc::c_ulong {
    if name.is_null() {
        return 0;
    }
    // SAFETY: NUL-terminated C string; called inside an isolate.
    let cstr = unsafe { CStr::from_ptr(name) };
    // SAFETY: called from C code of the thread's isolate; reading locale does not collect.
    let utf8 = unsafe { robigo_rtcore::enter_leaf(|cx| cx.locale().utf8) };
    robigo_rtcore::clib::wctype_in_locale(cstr, utf8)
}

/// `Ri18n_iswctype(wc, desc)` (`rlocale.c`): classify `wc` using the C
/// library's `iswctype_l` in the isolate's `LC_CTYPE` (`C.UTF-8` or `C`).
///
/// # Safety
/// Called from C code of the thread's isolate, with `desc` either `0` or a
/// descriptor returned by [`Ri18n_wctype`] under the isolate's current locale.
// R: main/rlocale.c:Ri18n_iswctype
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Ri18n_iswctype(wc: libc::c_uint, desc: libc::c_ulong) -> c_int {
    // SAFETY: called from C code of the thread's isolate; reading locale does not collect.
    let utf8 = unsafe { robigo_rtcore::enter_leaf(|cx| cx.locale().utf8) };
    // SAFETY: caller guarantees `desc` came from `Ri18n_wctype` in the same locale.
    unsafe { robigo_rtcore::clib::iswctype_in_locale(wc, desc, utf8) }
}

// The front end's callbacks through C's entry points: in libR.so each
// runs in a bounded host transition under an export's capability, as the
// evaluator's calls of them do (robigo_rtcore::HostFn's contract), so the
// application's code may call back into R, and an R error it raises lands
// at the call and goes on from the export as GNU R's would jump from it.
// In the executable (no front end) none enters the isolate but
// R_FlushConsole, which flushes its console.
crate::entry_internal! {
    /// `R_FlushConsole()` with a front end: the console flushed, then the
    /// application's callback.
    [0] fn robigo_rtapi_fe_flush_console() -> () => |cx, _s| {
        cx.r_flush_console()
    }
    /// `R_ClearerrConsole()` with a front end.
    [0] fn robigo_rtapi_fe_clearerr_console() -> () => |cx, _s| {
        cx.r_clearerr_console()
    }
    /// `R_ProcessEvents()` with a front end.
    [0] fn robigo_rtapi_fe_process_events() -> () => |cx, _s| {
        cx.process_events()
    }
    /// `R_Busy(which)` with a front end.
    [1] fn robigo_rtapi_fe_busy(which: c_int) -> () => |cx, _s| {
        cx.r_busy(which)
    }
}

/// `R_ClearerrConsole()` (src/unix/sys-std.c; called by utils/src/io.c):
/// an embedding application's `ptr_R_ClearerrConsole` (`Rstd_ClearerrConsole`
/// by default); nothing in the executable.
///
/// # Safety
/// Called from C code of the thread's isolate.
// R: unix/system.c:R_ClearerrConsole
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_ClearerrConsole() {
    if robigo_rtcore::front_end().is_some() {
        // SAFETY: the caller's contract, the export's.
        unsafe { robigo_rtapi_fe_clearerr_console() };
    }
}

/// `R_FlushConsole()`: flush the isolate's console output, then an
/// embedding application's `ptr_R_FlushConsole`.
///
/// # Safety
/// Called from C code of the thread's isolate.
// R: main.c:R_FlushConsole, unix/system.c:R_FlushConsole
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_FlushConsole() {
    if robigo_rtcore::front_end().is_some() {
        // SAFETY: the caller's contract, the export's.
        unsafe { robigo_rtapi_fe_flush_console() };
    } else {
        // SAFETY: called from C code of the thread's isolate; flushing does not collect.
        unsafe { robigo_rtcore::enter_leaf(|cx| cx.flush_console()) };
    }
}

/// `R_ProcessEvents()`: an embedding application's `ptr_R_ProcessEvents`
/// and `R_PolledEvents`; nothing in the executable (non-GUI Unix).
///
/// # Safety
/// Called from C code of the thread's isolate.
// R: unix/sys-unix.c:R_ProcessEvents
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_ProcessEvents() {
    if robigo_rtcore::front_end().is_some() {
        // SAFETY: the caller's contract, the export's.
        unsafe { robigo_rtapi_fe_process_events() };
    }
}

/// `R_Busy(which)`: an embedding application's `ptr_R_Busy`; nothing in
/// the executable (non-GUI Unix).
///
/// # Safety
/// Called from C code of the thread's isolate.
// R: unix/system.c:R_Busy
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_Busy(which: c_int) {
    if robigo_rtcore::front_end().is_some() {
        // SAFETY: the caller's contract, the export's.
        unsafe { robigo_rtapi_fe_busy(which) };
    }
}

// --- Adobe Symbol & reEnc (util.c, sysutils.c) -----------------------------

const CE_NATIVE: c_int = 0;
const CE_UTF8: c_int = 1;
const CE_LATIN1: c_int = 2;
const CE_SYMBOL: c_int = 5;
const CE_ANY: c_int = 99;

/// R: util.c:s2u (Adobe Symbol byte 32..=255 -> UCS-2 with PUA)
#[rustfmt::skip]
const S2U: [u16; 224] = [
    0x0020, 0x0021, 0x2200, 0x0023, 0x2203, 0x0025, 0x0026, 0x220D,
    0x0028, 0x0029, 0x2217, 0x002B, 0x002C, 0x2212, 0x002E, 0x002F,
    0x0030, 0x0031, 0x0032, 0x0033, 0x0034, 0x0035, 0x0036, 0x0037,
    0x0038, 0x0039, 0x003A, 0x003B, 0x003C, 0x003D, 0x003E, 0x003F,
    0x2245, 0x0391, 0x0392, 0x03A7, 0x0394, 0x0395, 0x03A6, 0x0393,
    0x0397, 0x0399, 0x03D1, 0x039A, 0x039B, 0x039C, 0x039D, 0x039F,
    0x03A0, 0x0398, 0x03A1, 0x03A3, 0x03A4, 0x03A5, 0x03C2, 0x03A9,
    0x039E, 0x03A8, 0x0396, 0x005B, 0x2234, 0x005D, 0x22A5, 0x005F,
    0xF8E5, 0x03B1, 0x03B2, 0x03C7, 0x03B4, 0x03B5, 0x03C6, 0x03B3,
    0x03B7, 0x03B9, 0x03D5, 0x03BA, 0x03BB, 0x03BC, 0x03BD, 0x03BF,
    0x03C0, 0x03B8, 0x03C1, 0x03C3, 0x03C4, 0x03C5, 0x03D6, 0x03C9,
    0x03BE, 0x03C8, 0x03B6, 0x007B, 0x007C, 0x007D, 0x223C, 0x0020,
    0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020,
    0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020,
    0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020,
    0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020,
    0x20AC, 0x03D2, 0x2032, 0x2264, 0x2044, 0x221E, 0x0192, 0x2663,
    0x2666, 0x2665, 0x2660, 0x2194, 0x2190, 0x2191, 0x2192, 0x2193,
    0x00B0, 0x00B1, 0x2033, 0x2265, 0x00D7, 0x221D, 0x2202, 0x2022,
    0x00F7, 0x2260, 0x2261, 0x2248, 0x2026, 0xF8E6, 0xF8E7, 0x21B5,
    0x2135, 0x2111, 0x211C, 0x2118, 0x2297, 0x2295, 0x2205, 0x2229,
    0x222A, 0x2283, 0x2287, 0x2284, 0x2282, 0x2286, 0x2208, 0x2209,
    0x2220, 0x2207, 0xF6DA, 0xF6D9, 0xF6DB, 0x220F, 0x221A, 0x22C5,
    0x00AC, 0x2227, 0x2228, 0x21D4, 0x21D0, 0x21D1, 0x21D2, 0x21D3,
    0x25CA, 0x2329, 0xF8E8, 0xF8E9, 0xF8EA, 0x2211, 0xF8EB, 0xF8EC,
    0xF8ED, 0xF8EE, 0xF8EF, 0xF8F0, 0xF8F1, 0xF8F2, 0xF8F3, 0xF8F4,
    0x0020, 0x232A, 0x222B, 0x2320, 0xF8F5, 0x2321, 0xF8F6, 0xF8F7,
    0xF8F8, 0xF8F9, 0xF8FA, 0xF8FB, 0xF8FC, 0xF8FD, 0xF8FE, 0x0020,
];

/// R: util.c:s2unicode (Adobe Symbol byte 32..=255 -> Unicode without PUA)
#[rustfmt::skip]
const S2UNICODE: [u16; 224] = [
    0x0020, 0x0021, 0x2200, 0x0023, 0x2203, 0x0025, 0x0026, 0x220D,
    0x0028, 0x0029, 0x2217, 0x002B, 0x002C, 0x2212, 0x002E, 0x002F,
    0x0030, 0x0031, 0x0032, 0x0033, 0x0034, 0x0035, 0x0036, 0x0037,
    0x0038, 0x0039, 0x003A, 0x003B, 0x003C, 0x003D, 0x003E, 0x003F,
    0x2245, 0x0391, 0x0392, 0x03A7, 0x0394, 0x0395, 0x03A6, 0x0393,
    0x0397, 0x0399, 0x03D1, 0x039A, 0x039B, 0x039C, 0x039D, 0x039F,
    0x03A0, 0x0398, 0x03A1, 0x03A3, 0x03A4, 0x03A5, 0x03C2, 0x03A9,
    0x039E, 0x03A8, 0x0396, 0x005B, 0x2234, 0x005D, 0x22A5, 0x005F,
    0x23AF, 0x03B1, 0x03B2, 0x03C7, 0x03B4, 0x03B5, 0x03C6, 0x03B3,
    0x03B7, 0x03B9, 0x03D5, 0x03BA, 0x03BB, 0x03BC, 0x03BD, 0x03BF,
    0x03C0, 0x03B8, 0x03C1, 0x03C3, 0x03C4, 0x03C5, 0x03D6, 0x03C9,
    0x03BE, 0x03C8, 0x03B6, 0x007B, 0x007C, 0x007D, 0x223C, 0x0020,
    0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020,
    0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020,
    0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020,
    0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020, 0x0020,
    0x20AC, 0x03D2, 0x2032, 0x2264, 0x2044, 0x221E, 0x0192, 0x2663,
    0x2666, 0x2665, 0x2660, 0x2194, 0x2190, 0x2191, 0x2192, 0x2193,
    0x00B0, 0x00B1, 0x2033, 0x2265, 0x00D7, 0x221D, 0x2202, 0x2022,
    0x00F7, 0x2260, 0x2261, 0x2248, 0x2026, 0x23D0, 0x23AF, 0x21B5,
    0x2135, 0x2111, 0x211C, 0x2118, 0x2297, 0x2295, 0x2205, 0x2229,
    0x222A, 0x2283, 0x2287, 0x2284, 0x2282, 0x2286, 0x2208, 0x2209,
    0x2220, 0x2207, 0x00AE, 0x00A9, 0x2122, 0x220F, 0x221A, 0x22C5,
    0x00AC, 0x2227, 0x2228, 0x21D4, 0x21D0, 0x21D1, 0x21D2, 0x21D3,
    0x25CA, 0x2329, 0x00AE, 0x00A9, 0x2122, 0x2211, 0x239B, 0x239C,
    0x239D, 0x23A1, 0x23A2, 0x23A3, 0x23A7, 0x23A8, 0x23A9, 0x23AA,
    0x0020, 0x232A, 0x222B, 0x2320, 0x23AE, 0x2321, 0x239E, 0x239F,
    0x23A0, 0x23A4, 0x23A5, 0x23A6, 0x23AB, 0x23AC, 0x23AD, 0x0020,
];

fn adobe_symbol_to_utf8_bytes(bytes: &[u8], use_pua: bool) -> Vec<u8> {
    let table = if use_pua { &S2U } else { &S2UNICODE };
    let mut out = Vec::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b < 32 {
            out.push(b' ');
        } else {
            let u = table[(b - 32) as usize] as u32;
            if u < 0x80 {
                out.push(u as u8);
            } else if u < 0x800 {
                out.push((0xc0 | (u >> 6)) as u8);
                out.push((0x80 | (u & 0x3f)) as u8);
            } else {
                out.push((0xe0 | (u >> 12)) as u8);
                out.push((0x80 | ((u >> 6) & 0x3f)) as u8);
                out.push((0x80 | (u & 0x3f)) as u8);
            }
        }
    }
    out
}

fn push_subst(out: &mut Vec<u8>, bad: &[u8], subst: c_int) {
    match subst {
        1 => {
            for &b in bad {
                let hex = b"0123456789abcdef";
                out.push(b'<');
                out.push(hex[(b >> 4) as usize]);
                out.push(hex[(b & 0xf) as usize]);
                out.push(b'>');
            }
        }
        2 => {
            for _ in bad {
                out.push(b'.');
            }
        }
        3 => {
            for _ in bad {
                out.push(b'?');
            }
        }
        _ => {}
    }
}

fn utf8_to_latin1(bytes: &[u8], subst: c_int) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match mb_char(&bytes[i..], true) {
            Some((cp, used)) => {
                if cp <= 0xff {
                    out.push(cp as u8);
                } else {
                    push_subst(&mut out, &bytes[i..i + used], subst);
                }
                i += used;
            }
            None => {
                push_subst(&mut out, &bytes[i..i + 1], subst);
                i += 1;
            }
        }
    }
    out
}

fn latin1_to_utf8(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        if b < 0x80 {
            out.push(b);
        } else {
            out.push(0xc0 | (b >> 6));
            out.push(0x80 | (b & 0x3f));
        }
    }
    out
}

/// `Rf_AdobeSymbol2ucs2(n)`.
// R: util.c:Rf_AdobeSymbol2ucs2
#[unsafe(no_mangle)]
pub extern "C" fn Rf_AdobeSymbol2ucs2(n: c_int) -> c_int {
    if (32..256).contains(&n) { S2U[(n - 32) as usize] as c_int } else { 0 }
}

/// `Rf_AdobeSymbol2utf8(work, c0, nwork, usePUA)`.
///
/// # Safety
/// `c0` is a NUL-terminated string and `work` has room for `nwork` bytes.
// R: util.c:Rf_AdobeSymbol2utf8
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_AdobeSymbol2utf8(
    work: *mut c_char,
    c0: *const c_char,
    nwork: usize,
    use_pua: c_int,
) -> *mut c_void {
    if work.is_null() || nwork == 0 {
        return work.cast();
    }
    // SAFETY: C's contract: `c0` is a NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(c0) }.to_bytes();
    let table = if use_pua != 0 { &S2U } else { &S2UNICODE };
    // SAFETY: `work` is writable for `nwork` bytes.
    let dst = unsafe { std::slice::from_raw_parts_mut(work.cast::<u8>(), nwork) };
    let mut pos = 0usize;
    for &b in bytes {
        let glyph_len = if b < 32 {
            1
        } else {
            let u = table[(b - 32) as usize] as u32;
            if u < 0x80 {
                1
            } else if u < 0x800 {
                2
            } else {
                3
            }
        };
        if pos + glyph_len >= nwork {
            break;
        }
        if b < 32 {
            dst[pos] = b' ';
            pos += 1;
        } else {
            let u = table[(b - 32) as usize] as u32;
            if u < 0x80 {
                dst[pos] = u as u8;
                pos += 1;
            } else if u < 0x800 {
                dst[pos] = (0xc0 | (u >> 6)) as u8;
                dst[pos + 1] = (0x80 | (u & 0x3f)) as u8;
                pos += 2;
            } else {
                dst[pos] = (0xe0 | (u >> 12)) as u8;
                dst[pos + 1] = (0x80 | ((u >> 6) & 0x3f)) as u8;
                dst[pos + 2] = (0x80 | (u & 0x3f)) as u8;
                pos += 3;
            }
        }
        if pos + 6 > nwork {
            break;
        }
    }
    dst[pos] = 0;
    work.cast()
}

entry! {
    /// `Rf_reEnc(x, ce_in, ce_out, subst)`: re-encode a C string (returns `x`
    /// unchanged without allocating when no conversion is needed or possible).
    // R: sysutils.c:reEnc, reEncode
    [4] fn Rf_reEnc(x: *const c_char, ce_in: c_int, ce_out: c_int, subst: c_int) -> *const c_char => |cx, s| {
        if ce_in == ce_out || ce_out == CE_SYMBOL || ce_in == CE_ANY || ce_out == CE_ANY {
            return Ok(x);
        }
        // SAFETY: C's contract: `x` is a NUL-terminated string.
        let bytes = unsafe { CStr::from_ptr(x) }.to_bytes();
        if ce_in == CE_SYMBOL {
            if ce_out != CE_UTF8 {
                return Ok(x);
            }
            let out = adobe_symbol_to_utf8_bytes(bytes, true);
            return r_alloc_cstr(cx, s, &out);
        }
        if bytes.is_ascii() {
            return Ok(x);
        }
        let loc = cx.locale();
        let eff_in = if ce_in == CE_NATIVE && loc.utf8 { CE_UTF8 } else { ce_in };
        let eff_out = if ce_out == CE_NATIVE && loc.utf8 { CE_UTF8 } else { ce_out };
        if eff_in == eff_out {
            return Ok(x);
        }
        let out = match (eff_in, eff_out) {
            (CE_UTF8, CE_LATIN1) => utf8_to_latin1(bytes, subst),
            (CE_LATIN1, CE_UTF8) => latin1_to_utf8(bytes),
            (CE_UTF8, CE_NATIVE) => {
                // Non-UTF-8 (C) locale: ASCII passes, non-ASCII substituted.
                let mut v = Vec::with_capacity(bytes.len());
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] < 0x80 {
                        v.push(bytes[i]);
                        i += 1;
                    } else if let Some((_, used)) = mb_char(&bytes[i..], true) {
                        push_subst(&mut v, &bytes[i..i + used], subst);
                        i += used;
                    } else {
                        push_subst(&mut v, &bytes[i..i + 1], subst);
                        i += 1;
                    }
                }
                v
            }
            (CE_NATIVE, CE_UTF8 | CE_LATIN1) | (CE_LATIN1, CE_NATIVE) => {
                // Non-UTF-8 (C) locale: ASCII passes, non-ASCII bytes are substituted.
                let mut v = Vec::with_capacity(bytes.len());
                for &b in bytes {
                    if b < 0x80 {
                        v.push(b);
                    } else {
                        push_subst(&mut v, &[b], subst);
                    }
                }
                v
            }
            _ => return Ok(x),
        };
        r_alloc_cstr(cx, s, &out)
    }

    /// `Rf_utf8ToLatin1AdobeSymbol2utf8(in, usePUA)`.
    // R: util.c:Rf_utf8ToLatin1AdobeSymbol2utf8
    [2] fn Rf_utf8ToLatin1AdobeSymbol2utf8(input: *const c_char, use_pua: c_int) -> *const c_char => |cx, s| {
        // SAFETY: C's contract: `input` is a NUL-terminated UTF-8 string.
        let bytes = unsafe { CStr::from_ptr(input) }.to_bytes();
        let latin = if bytes.is_ascii() { bytes.to_vec() } else { utf8_to_latin1(bytes, 2) };
        let out = adobe_symbol_to_utf8_bytes(&latin, use_pua != 0);
        r_alloc_cstr(cx, s, &out)
    }
}

/// One character at the start of `b` in the locale: its code point and
/// length, None if `b` does not start with a whole valid one (mbrtowc's
/// (size_t) -1 and -2).
fn mb_char(b: &[u8], utf8: bool) -> Option<(u32, usize)> {
    // mbrtowc of no bytes: (size_t) -2, incomplete
    b.first()?;
    if !utf8 {
        return Some((b[0] as u32, 1));
    }
    let n = match b[0] {
        0x00..=0x7f => return Some((b[0] as u32, 1)),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    let s = std::str::from_utf8(b.get(..n)?).ok()?;
    Some((s.chars().next()? as u32, n))
}

#[cfg(test)]
mod tests {
    use super::mb_char;

    #[test]
    fn mb_char_reads_one_character() {
        assert_eq!(mb_char(b"a", true), Some((0x61, 1)));
        assert_eq!(mb_char("é".as_bytes(), true), Some((0xe9, 2)));
        assert_eq!(mb_char("€x".as_bytes(), true), Some((0x20ac, 3)));
        assert_eq!(mb_char(&[0xe2, 0x82], true), None);
        assert_eq!(mb_char(&[0xff], true), None);
        assert_eq!(mb_char(&[0xe9], false), Some((0xe9, 1)));
        assert_eq!(mb_char(&[], true), None);
    }
}
