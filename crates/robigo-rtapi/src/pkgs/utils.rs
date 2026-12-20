//! Pure-Rust implementation of GNU R 4.6.2's `utils` package native routines
//! (all 15 Unix `CallEntries` + 26 Unix `ExtEntries` from
//! `src/library/utils/src/`).
//!
//! All mutable per-isolate state (e.g. console buffer for `menu`/`countfields`/
//! `readtablehead`) lives on `cx.ext` (zero `static mut`, zero `thread_local!`,
//! 100% multi-isolate safe). All entry points are `#[cold]` so `--vanilla -e 1`
//! faults zero extra `.text` pages.

use super::{BuiltinEntry, BuiltinPackage};
use crate::errors::not_yet;
use crate::hashtab::{
    HT_TYPE_ADDRESS, HT_TYPE_IDENTICAL, as_hashtable_impl, clrhash_impl, gethash_impl, is_hashtable_impl, maphash_impl,
    mkhashtab_impl, numhash_impl, remhash_impl, sethash_impl, typhash_impl,
};
use robigo_rt::rconn::RconnC;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Lgl, Out, RResult, RSym, Rcomplex, Ref, Root, Sexp, View};
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{CStr, CString, c_int};

// R: src/library/utils/src/init.c:CallEntries (Unix)
static CALL_ENTRIES: &[BuiltinEntry] = &[
    BuiltinEntry { name: b"crc64", fun: crc64, num_args: 1 },
    BuiltinEntry { name: b"flushconsole", fun: flushconsole, num_args: 0 },
    BuiltinEntry { name: b"menu", fun: menu, num_args: 1 },
    BuiltinEntry { name: b"nsl", fun: nsl, num_args: 1 },
    BuiltinEntry { name: b"objectSize", fun: object_size, num_args: 1 },
    BuiltinEntry { name: b"processevents", fun: processevents, num_args: 0 },
    BuiltinEntry { name: b"octsize", fun: octsize, num_args: 1 },
    BuiltinEntry { name: b"charClass", fun: char_class, num_args: 2 },
    BuiltinEntry { name: b"tzcode_type", fun: tzcode_type, num_args: 0 },
    // Sockets
    BuiltinEntry { name: b"sockconnect", fun: sockconnect, num_args: 2 },
    BuiltinEntry { name: b"sockread", fun: sockread, num_args: 2 },
    BuiltinEntry { name: b"sockclose", fun: sockclose, num_args: 1 },
    BuiltinEntry { name: b"sockopen", fun: sockopen, num_args: 1 },
    BuiltinEntry { name: b"socklisten", fun: socklisten, num_args: 1 },
    BuiltinEntry { name: b"sockwrite", fun: sockwrite, num_args: 2 },
    // Windows-specific CallEntries (src/library/utils/src/init.c #ifdef Win32)
    #[cfg(windows)]
    BuiltinEntry { name: b"winver", fun: win_ver, num_args: 0 },
    #[cfg(windows)]
    BuiltinEntry { name: b"dllversion", fun: win_unimpl, num_args: 1 },
    #[cfg(windows)]
    BuiltinEntry { name: b"getClipboardFormats", fun: win_unimpl, num_args: 0 },
    #[cfg(windows)]
    BuiltinEntry { name: b"readClipboard", fun: win_unimpl, num_args: 2 },
    #[cfg(windows)]
    BuiltinEntry { name: b"writeClipboard", fun: win_unimpl, num_args: 2 },
    #[cfg(windows)]
    BuiltinEntry { name: b"getIdentification", fun: win_unimpl, num_args: 0 },
    #[cfg(windows)]
    BuiltinEntry { name: b"getWindowTitle", fun: win_unimpl, num_args: 0 },
    #[cfg(windows)]
    BuiltinEntry { name: b"setWindowTitle", fun: win_unimpl, num_args: 1 },
    #[cfg(windows)]
    BuiltinEntry { name: b"setStatusBar", fun: win_unimpl, num_args: 1 },
    #[cfg(windows)]
    BuiltinEntry { name: b"chooseFiles", fun: win_unimpl, num_args: 5 },
    #[cfg(windows)]
    BuiltinEntry { name: b"chooseDir", fun: win_unimpl, num_args: 2 },
    #[cfg(windows)]
    BuiltinEntry { name: b"getWindowsHandle", fun: win_unimpl, num_args: 1 },
    #[cfg(windows)]
    BuiltinEntry { name: b"getWindowsHandles", fun: win_unimpl, num_args: 2 },
    #[cfg(windows)]
    BuiltinEntry { name: b"loadRconsole", fun: win_unimpl, num_args: 1 },
    #[cfg(windows)]
    BuiltinEntry { name: b"shortpath", fun: win_shortpath, num_args: 1 },
];

// R: src/library/utils/src/init.c:ExtEntries
static EXT_ENTRIES: &[BuiltinEntry] = &[
    #[cfg(windows)]
    BuiltinEntry { name: b"download", fun: download, num_args: 7 },
    #[cfg(not(windows))]
    BuiltinEntry { name: b"download", fun: download, num_args: 6 },
    BuiltinEntry { name: b"unzip", fun: unzip, num_args: 7 },
    BuiltinEntry { name: b"Rprof", fun: rprof, num_args: 10 },
    BuiltinEntry { name: b"Rprofmem", fun: rprofmem, num_args: 3 },
    BuiltinEntry { name: b"countfields", fun: countfields, num_args: 6 },
    BuiltinEntry { name: b"readtablehead", fun: readtablehead, num_args: 7 },
    BuiltinEntry { name: b"typeconvert", fun: typeconvert, num_args: 6 },
    BuiltinEntry { name: b"writetable", fun: writetable, num_args: 11 },
    BuiltinEntry { name: b"addhistory", fun: addhistory, num_args: 1 },
    BuiltinEntry { name: b"loadhistory", fun: loadhistory, num_args: 1 },
    BuiltinEntry { name: b"savehistory", fun: savehistory, num_args: 1 },
    BuiltinEntry { name: b"dataentry", fun: dataentry, num_args: 2 },
    BuiltinEntry { name: b"dataviewer", fun: dataviewer, num_args: 2 },
    BuiltinEntry { name: b"edit", fun: edit, num_args: 4 },
    BuiltinEntry { name: b"fileedit", fun: fileedit, num_args: 3 },
    BuiltinEntry { name: b"selectlist", fun: selectlist, num_args: 4 },
    // Hash Tables
    BuiltinEntry { name: b"hashtab_Ext", fun: hashtab_ext, num_args: 2 },
    BuiltinEntry { name: b"gethash_Ext", fun: gethash_ext, num_args: 3 },
    BuiltinEntry { name: b"sethash_Ext", fun: sethash_ext, num_args: 3 },
    BuiltinEntry { name: b"remhash_Ext", fun: remhash_ext, num_args: 2 },
    BuiltinEntry { name: b"numhash_Ext", fun: numhash_ext, num_args: 1 },
    BuiltinEntry { name: b"typhash_Ext", fun: typhash_ext, num_args: 1 },
    BuiltinEntry { name: b"maphash_Ext", fun: maphash_ext, num_args: 2 },
    BuiltinEntry { name: b"clrhash_Ext", fun: clrhash_ext, num_args: 1 },
    BuiltinEntry { name: b"ishashtab_Ext", fun: ishashtab_ext, num_args: 1 },
    // Windows-specific ExtEntries (src/library/utils/src/init.c #ifdef Win32)
    #[cfg(windows)]
    BuiltinEntry { name: b"winProgressBar", fun: win_unimpl, num_args: 6 },
    #[cfg(windows)]
    BuiltinEntry { name: b"closeWinProgressBar", fun: win_unimpl, num_args: 1 },
    #[cfg(windows)]
    BuiltinEntry { name: b"setWinProgressBar", fun: win_unimpl, num_args: 4 },
    #[cfg(windows)]
    BuiltinEntry { name: b"winDialog", fun: win_unimpl, num_args: 2 },
    #[cfg(windows)]
    BuiltinEntry { name: b"winDialogString", fun: win_unimpl, num_args: 2 },
    #[cfg(windows)]
    BuiltinEntry { name: b"winMenuNames", fun: win_unimpl, num_args: 0 },
    #[cfg(windows)]
    BuiltinEntry { name: b"winMenuItems", fun: win_unimpl, num_args: 1 },
    #[cfg(windows)]
    BuiltinEntry { name: b"winMenuAdd", fun: win_unimpl, num_args: 3 },
    #[cfg(windows)]
    BuiltinEntry { name: b"winMenuDel", fun: win_unimpl, num_args: 2 },
    #[cfg(windows)]
    BuiltinEntry { name: b"readRegistry", fun: win_unimpl, num_args: 4 },
    #[cfg(windows)]
    BuiltinEntry { name: b"arrangeWindows", fun: win_unimpl, num_args: 4 },
];

#[cfg(windows)]
#[cold]
fn win_ver(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let ver = match robigo_rtcore::clib::uname() {
        Some([_, rel, ver, _, _]) => {
            format!("Windows x64 {} ({})", String::from_utf8_lossy(&rel), String::from_utf8_lossy(&ver))
        }
        None => "Windows x64".to_string(),
    };
    cx.build(out, |cx| cx.mk_string(ver.as_bytes(), Encoding::Native))
}

#[cfg(windows)]
#[cold]
fn win_shortpath(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if let Some(a) = args.first() {
        out.set(cx, a.bind(cx));
        Ok(())
    } else {
        Err(cx.error("invalid 'path' argument"))
    }
}

#[cfg(windows)]
#[cold]
fn win_unimpl(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    Err(not_yet(cx, "Windows GUI/registry utils routine"))
}

pub static PACKAGE: BuiltinPackage =
    BuiltinPackage { name: "utils", call_entries: CALL_ENTRIES, ext_entries: EXT_ENTRIES, on_unload: None };

// ---- per-isolate console buffer state (io.c:ConsoleBuf) ------------------

#[derive(Default)]
struct UtilsConsoleState {
    buf: Vec<u8>,
    pos: usize,
    prompt: Vec<u8>,
}

struct UtilsState {
    console: RefCell<UtilsConsoleState>,
}
robigo_rtcore::impl_rebuilt_ext!(UtilsState);

impl Default for UtilsState {
    fn default() -> Self {
        Self { console: RefCell::new(UtilsConsoleState::default()) }
    }
}

#[cold]
fn ensure_utils_state(cx: &mut Cx) -> &UtilsState {
    if cx.ext::<UtilsState>().is_none() {
        cx.set_ext(UtilsState::default());
    }
    cx.ext::<UtilsState>().unwrap()
}

fn translate_str_elt(cx: &mut Cx, x: Root<'_>, idx: usize) -> RResult<Vec<u8>> {
    let res = if let Some(sv) = x.bind(cx).as_vector::<Char<'_>>() {
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(idx)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|e| e.to_string())
    } else {
        let ch = cx.altstring_elt(x, idx)?;
        // SAFETY: live CHARSXP returned by `altstring_elt` for this isolate.
        let r = unsafe { Ref::from_sexp(ch, cx) };
        let c = r.as_char().expect("ALTSTRING Elt must return CHARSXP");
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|e| e.to_string())
    };
    res.map_err(|m| cx.error(&m))
}

// ---- crc64 (utils.c:crc64, matching lzma_crc64 / CRC-64-XZ) --------------

/// CRC-64-XZ (ECMA-182 reflected polynomial `0xC96C_5795_D787_0F42`), identical
/// to liblzma's `lzma_crc64(buf, len, 0)`.
fn lzma_crc64_bytes(bytes: &[u8]) -> u64 {
    const POLY: u64 = 0xC96C_5795_D787_0F42;
    let mut crc = !0u64;
    for &b in bytes {
        crc ^= u64::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ POLY;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

// R: utils.c:crc64
#[cold]
fn crc64(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let r = args[0].bind(cx);
    let Some(sv) = r.as_vector::<Char<'_>>() else {
        return Err(cx.error("input must be a character string"));
    };
    let bytes = if sv.is_empty() { &[][..] } else { sv.get(0).bytes() };
    let crc = lzma_crc64_bytes(bytes);
    let hex = format!("{crc:x}");
    cx.build(out, |cx| cx.mk_string(hex.as_bytes(), Encoding::Native))
}

// ---- flushconsole / processevents / octsize / tzcode_type ----------------

// R: stubs.c:flushconsole
#[cold]
fn flushconsole(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    // R_FlushConsole()
    cx.r_flush_console()?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: stubs.c:processevents
#[cold]
fn processevents(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    // R_ProcessEvents(): an embedding application's callbacks
    cx.process_events()?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: stubs.c:octsize
#[cold]
fn octsize(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let mut s = robigo_rtbuiltins::coerce::vector::as_real_warn(cx, args[0])?;
    if !s.is_finite() && s >= 0.0 {
        return Err(cx.error("size must be finite and >= 0"));
    }
    let mut ra = [0u8; 11];
    for i in 0..11 {
        let s2 = (s / 8.0).floor();
        let t = s - 8.0 * s2;
        s = s2;
        ra[10 - i] = (48.0 + t) as u8;
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&ra)?.finish().into()))
}

// R: utils.c:tzcode_type
#[cold]
fn tzcode_type(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    #[cfg(target_env = "gnu")]
    let s: &[u8] = b"system (glibc)";
    #[cfg(not(target_env = "gnu"))]
    let s: &[u8] = b"system";
    cx.build(out, |cx| cx.mk_string(s, Encoding::Native))
}

// ---- charClass (utils.c:charClass) ---------------------------------------

/// Read element 0 of a length-1 `STRSXP` (standard or ALTREP, including
/// package ALTREP) as `(bytes, is_ascii, enc)`.
fn str1_char_info(cx: &mut Cx, x: Root<'_>) -> RResult<(Vec<u8>, bool, Encoding)> {
    if let Some(sv) = x.bind(cx).as_vector::<Char<'_>>() {
        let c = sv.get(0);
        return Ok((c.bytes().to_vec(), c.is_ascii(), c.enc()));
    }
    let ch = cx.altstring_elt(x, 0)?;
    // SAFETY: live CHARSXP returned by `altstring_elt` for this isolate.
    let r = unsafe { Ref::from_sexp(ch, cx) };
    let c = r.as_char().expect("ALTSTRING Elt must return CHARSXP");
    Ok((c.bytes().to_vec(), c.is_ascii(), c.enc()))
}

fn str_len(cx: &mut Cx, x: Root<'_>) -> RResult<usize> {
    match x.bind(cx).len() {
        Some(n) => Ok(n),
        None => cx.altrep_length(x),
    }
}

// R: utils.c:charClass
#[cold]
fn char_class(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args[1].bind(cx).sexptype() != STRSXP || str_len(cx, args[1])? != 1 {
        return Err(cx.error("argument 'class' must be a character string"));
    }
    let (cl_bytes, _, _) = str1_char_info(cx, args[1])?;
    let utf8_locale = cx.locale().utf8;
    let cl_cstr = CString::new(cl_bytes.clone()).unwrap_or_default();
    let wcl = robigo_rtcore::clib::wctype_in_locale(&cl_cstr, utf8_locale);
    if wcl == 0 {
        let cl_s = String::from_utf8_lossy(&cl_bytes);
        return Err(cx.error(&format!("character class \"{cl_s}\" is invalid")));
    }

    if args[0].bind(cx).sexptype() == STRSXP {
        if str_len(cx, args[0])? != 1 {
            return Err(cx.error("argument 'x' must be a length-1 character vector"));
        }
        let (bytes, is_ascii, enc) = str1_char_info(cx, args[0])?;
        let ok =
            is_ascii || enc == Encoding::Utf8 || (utf8_locale && enc != Encoding::Latin1 && enc != Encoding::Bytes);
        if !ok {
            return Err(cx.error("argument 'x' must be UTF-8 encoded (including ASCII)"));
        }
        // Match GNU R's `Rf_wtransChar` / `utf8towcs` (`util.c:utf8toucs`):
        // decodes 1..4-byte UTF-8 sequences (including 4-byte sequences above
        // U+10FFFF as GNU R's `utf8toucs` does on glibc), and expands each
        // invalid byte to `<xx>` (4 ASCII chars).
        let mut ans = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let b0 = bytes[i];
            let decoded: Option<(u32, usize)> = if b0 < 0x80 {
                Some((u32::from(b0), 1))
            } else if (0xC2..=0xDF).contains(&b0) && i + 1 < bytes.len() && (bytes[i + 1] & 0xC0) == 0x80 {
                let cp = (u32::from(b0 & 0x1F) << 6) | u32::from(bytes[i + 1] & 0x3F);
                Some((cp, 2))
            } else if (0xE0..=0xEF).contains(&b0)
                && i + 2 < bytes.len()
                && (bytes[i + 1] & 0xC0) == 0x80
                && (bytes[i + 2] & 0xC0) == 0x80
            {
                let cp = (u32::from(b0 & 0x0F) << 12)
                    | (u32::from(bytes[i + 1] & 0x3F) << 6)
                    | u32::from(bytes[i + 2] & 0x3F);
                if cp >= 0x800 && !(0xD800..=0xDFFF).contains(&cp) { Some((cp, 3)) } else { None }
            } else if (0xF0..=0xF7).contains(&b0)
                && i + 3 < bytes.len()
                && (bytes[i + 1] & 0xC0) == 0x80
                && (bytes[i + 2] & 0xC0) == 0x80
                && (bytes[i + 3] & 0xC0) == 0x80
            {
                let cp = (u32::from(b0 & 0x07) << 18)
                    | (u32::from(bytes[i + 1] & 0x3F) << 12)
                    | (u32::from(bytes[i + 2] & 0x3F) << 6)
                    | u32::from(bytes[i + 3] & 0x3F);
                if cp >= 0x10000 { Some((cp, 4)) } else { None }
            } else {
                None
            };
            if let Some((cp, len)) = decoded {
                // SAFETY: `wcl` was returned by `wctype_in_locale` for the same `utf8_locale`.
                let v = unsafe { robigo_rtcore::clib::iswctype_in_locale(cp, wcl, utf8_locale) };
                ans.push(Lgl((v != 0) as i32));
                i += len;
            } else {
                let hex = format!("<{b0:02x}>");
                for ch in hex.chars() {
                    // SAFETY: `wcl` was returned by `wctype_in_locale` for the same `utf8_locale`.
                    let v = unsafe { robigo_rtcore::clib::iswctype_in_locale(ch as u32, wcl, utf8_locale) };
                    ans.push(Lgl((v != 0) as i32));
                }
                i += 1;
            }
        }
        cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
    } else {
        cx.scope(|cx, s| {
            let iv = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::vector::coerce_vector(cx, args[0], INTSXP, o))?;
            let vals: Vec<i32> = if let Some(v) = iv.bind(cx).as_vector::<i32>() {
                (0..v.len()).map(|i| v.get(i)).collect()
            } else {
                let n = cx.altrep_length(iv)?;
                let ptr = cx.altvec_dataptr(iv, false)?.cast::<i32>();
                if n == 0 {
                    Vec::new()
                } else {
                    // SAFETY: `altvec_dataptr` returns a valid pointer for `n` `i32`s.
                    unsafe { std::slice::from_raw_parts(ptr, n) }.to_vec()
                }
            };
            let mut ans = Vec::with_capacity(vals.len());
            for code in vals {
                if code < 0 {
                    ans.push(Lgl(robigo_heap::NA_LOGICAL));
                } else {
                    // SAFETY: `wcl` was returned by `wctype_in_locale` for the same `utf8_locale`.
                    let v = unsafe { robigo_rtcore::clib::iswctype_in_locale(code as u32, wcl, utf8_locale) };
                    ans.push(Lgl((v != 0) as i32));
                }
            }
            cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
        })
    }
}

// ---- nsl (utils.c:nsl) ---------------------------------------------------

// R: utils.c:nsl
#[cold]
fn nsl(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let name = {
        let ok = args[0].bind(cx).as_vector::<Char<'_>>().is_some_and(|sv| sv.len() == 1);
        if !ok {
            return Err(cx.error("'hostname' must be a character vector of length 1"));
        }
        translate_str_elt(cx, args[0], 0)?
    };
    let name_s = String::from_utf8_lossy(&name).into_owned();
    let ip = std::net::ToSocketAddrs::to_socket_addrs(&(name_s.as_str(), 0u16)).ok().and_then(|mut addrs| {
        addrs.find_map(|a| match a {
            std::net::SocketAddr::V4(v4) => Some(*v4.ip()),
            std::net::SocketAddr::V6(_) => None,
        })
    });
    let Some(ip) = ip else {
        cx.warning(&format!("nsl() was unable to resolve host '{name_s}'"))?;
        out.set(cx, cx.nil());
        return Ok(());
    };
    let ip_str = ip.to_string();
    cx.build(out, |cx| cx.mk_string(ip_str.as_bytes(), Encoding::Native))
}

// ---- objectSize (size.c:objectSize) --------------------------------------
// Reports GNU R 4.6.2's exact sizes on 64-bit platforms (docs/g3.md §12):
// sizeof(SEXPREC) = 56, sizeof(SEXPREC_ALIGN) = 48.

const GNU_SIZEOF_SEXPREC: usize = 56;
const GNU_SIZEOF_SEXPREC_ALIGN: usize = 48;
const GNU_SIZEOF_VOID_PTR: usize = 8;

#[inline]
fn byte2vec(n: usize) -> usize {
    if n > 0 { ((n - 1) / 8) + 1 } else { 0 }
}

#[inline]
fn int2vec(n: usize) -> usize {
    if n > 0 { ((n - 1) / 2) + 1 } else { 0 }
}

#[inline]
fn vec_node_size(vcnt: usize) -> usize {
    let extra = if vcnt > 16 {
        8 * vcnt
    } else if vcnt > 8 {
        128
    } else if vcnt > 6 {
        64
    } else if vcnt > 4 {
        48
    } else if vcnt > 2 {
        32
    } else if vcnt > 1 {
        16
    } else if vcnt > 0 {
        8
    } else {
        0
    };
    GNU_SIZEOF_SEXPREC_ALIGN.saturating_add(extra)
}

fn gnu_objectsize(cx: &Cx, s: Ref<'_>, depth: usize) -> usize {
    if depth > 10_000 {
        return 0;
    }
    let mut cnt: usize = 0;
    let mut vcnt: usize = 0;
    let mut is_vec = false;

    let mut cur = s;
    let ty = cur.sexptype();
    match ty {
        NILSXP => return 0,
        SYMSXP | ENVSXP | PROMSXP | SPECIALSXP | BUILTINSXP | ANYSXP => {}
        LISTSXP | LANGSXP | BCODESXP | DOTSXP => {
            loop {
                let is_bcode = cur.sexptype() == BCODESXP;
                // SAFETY: `cur` is a live pairlist/lang/bcode/dots node.
                let (tag, car, attrib, cdr) = unsafe {
                    let sx = cur.sexp();
                    (
                        Ref::from_sexp(sx.tag(), cx),
                        Ref::from_sexp(sx.car(), cx),
                        Ref::from_sexp(sx.attrib_raw(), cx),
                        Ref::from_sexp(sx.cdr(), cx),
                    )
                };
                cnt = cnt.saturating_add(gnu_objectsize(cx, tag, depth + 1));
                // On 64-bit GNU R with threaded bytecode (`THREADED_CODE`),
                // `BCODE_CODE(s)` (`CAR(s)`) is an `INTSXP` of length
                // `2 * n_ops` (one 8-byte `BCODE` slot per op), whereas
                // robigo stores compact 32-bit `INTSXP` of length `n_ops`.
                if is_bcode && car.sexptype() == INTSXP {
                    let n = car.len().unwrap_or(0);
                    cnt = cnt.saturating_add(vec_node_size(int2vec(n.saturating_mul(2))));
                    if let Some(ca) = car.attrib() {
                        cnt = cnt.saturating_add(gnu_objectsize(cx, ca, depth + 1));
                    }
                } else {
                    cnt = cnt.saturating_add(gnu_objectsize(cx, car, depth + 1));
                }
                cnt = cnt.saturating_add(GNU_SIZEOF_SEXPREC);
                cnt = cnt.saturating_add(gnu_objectsize(cx, attrib, depth + 1));
                cur = cdr;
                match cur.sexptype() {
                    LISTSXP | LANGSXP | BCODESXP | DOTSXP => continue,
                    NILSXP => return cnt,
                    _ => {
                        cnt = cnt.saturating_add(gnu_objectsize(cx, cur, depth + 1));
                        break;
                    }
                }
            }
            // Note: in size.c, after breaking out of the loop (non-null non-list tail),
            // it falls through to add sizeof(SEXPREC) and ATTRIB(s) for the final `s`.
            // However `s` was already advanced to the tail and counted above, matching size.c:73,159,161.
        }
        CLOSXP => {
            if let View::Closure(c) = cur.view() {
                cnt = cnt.saturating_add(gnu_objectsize(cx, c.formals(), depth + 1));
                cnt = cnt.saturating_add(gnu_objectsize(cx, c.body(), depth + 1));
            }
        }
        CHARSXP => {
            let n = cur.as_char().map_or(0, |c| c.bytes().len());
            vcnt = byte2vec(n + 1);
            is_vec = true;
        }
        LGLSXP | INTSXP => {
            let n = cur.len().unwrap_or(0);
            vcnt = int2vec(n);
            is_vec = true;
        }
        REALSXP => {
            vcnt = cur.len().unwrap_or(0);
            is_vec = true;
        }
        CPLXSXP => {
            vcnt = 2 * cur.len().unwrap_or(0);
            is_vec = true;
        }
        STRSXP => {
            let n = cur.len().unwrap_or(0);
            vcnt = n;
            let mut seen: HashSet<Ref<'_>> = HashSet::new();
            let na_ref = cx.na_string().as_ref();
            if let Some(sv) = cur.as_vector::<Char<'_>>() {
                for i in 0..n {
                    let c = sv.get(i).as_ref();
                    if c != na_ref && seen.insert(c) {
                        cnt = cnt.saturating_add(gnu_objectsize(cx, c, depth + 1));
                    }
                }
            }
            is_vec = true;
        }
        VECSXP | EXPRSXP | WEAKREFSXP => {
            let n = cur.len().unwrap_or(0);
            vcnt = n;
            if let Some(lv) = cur.as_vector::<Ref<'_>>() {
                for i in 0..n {
                    cnt = cnt.saturating_add(gnu_objectsize(cx, lv.get(i), depth + 1));
                }
            }
            is_vec = true;
        }
        EXTPTRSXP => {
            cnt = cnt.saturating_add(GNU_SIZEOF_VOID_PTR);
            // SAFETY: `cur` is a live EXTPTRSXP; cdr is prot, tag is tag.
            let (prot, tag) = unsafe {
                let sx = cur.sexp();
                (Ref::from_sexp(sx.cdr(), cx), Ref::from_sexp(sx.tag(), cx))
            };
            cnt = cnt.saturating_add(gnu_objectsize(cx, prot, depth + 1));
            cnt = cnt.saturating_add(gnu_objectsize(cx, tag, depth + 1));
        }
        RAWSXP => {
            vcnt = byte2vec(cur.len().unwrap_or(0));
            is_vec = true;
        }
        OBJSXP => {
            // SAFETY: `cur` is a live OBJSXP.
            let tag = unsafe { Ref::from_sexp(cur.sexp().tag(), cx) };
            cnt = cnt.saturating_add(gnu_objectsize(cx, tag, depth + 1));
        }
        _ => {}
    }

    if is_vec {
        cnt = cnt.saturating_add(vec_node_size(vcnt));
    } else {
        cnt = cnt.saturating_add(GNU_SIZEOF_SEXPREC);
    }

    if cur.sexptype() != CHARSXP
        && let Some(attr) = cur.attrib()
    {
        cnt = cnt.saturating_add(gnu_objectsize(cx, attr, depth + 1));
    }
    cnt
}

// R: size.c:objectSize
#[cold]
fn object_size(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let sz = gnu_objectsize(cx, args[0].bind(cx), 0) as f64;
    cx.build(out, |cx| Ok(cx.alloc_copy(&[sz])?.finish().into()))
}

// ---- sockets & internet delegates (sock.c -> src/main/internet.c) --------

#[cold]
fn sockconnect(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::internet::rsock_connect(cx, args[0], args[1], out)
}
#[cold]
fn sockread(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::internet::rsock_read(cx, args[0], args[1], out)
}
#[cold]
fn sockclose(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::internet::rsock_close(cx, args[0], out)
}
#[cold]
fn sockopen(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::internet::rsock_open(cx, args[0], out)
}
#[cold]
fn socklisten(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::internet::rsock_listen(cx, args[0], out)
}
#[cold]
fn sockwrite(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::internet::rsock_write(cx, args[0], args[1], out)
}
#[cold]
fn download(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let arg = |i: usize| args.get(i).copied().unwrap_or_else(|| s.root(cx, cx.nil()));
        crate::internet::do_rdownload_args(cx, arg(0), arg(1), arg(2), arg(3), arg(4), arg(5), out)
    })
}
#[cold]
fn unzip(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    Err(not_yet(cx, "unzip"))
}
#[cold]
fn rprof(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    Err(not_yet(cx, "Rprof"))
}
#[cold]
fn rprofmem(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    Err(not_yet(cx, "Rprofmem"))
}

// ---- history / GUI stubs (stubs.c) ---------------------------------------

// R: stubs.c:addhistory
#[cold]
fn addhistory(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    out.set(cx, cx.nil());
    Ok(())
}

// R: stubs.c:loadhistory
#[cold]
fn loadhistory(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    Err(cx.error("no history mechanism available"))
}

// R: stubs.c:savehistory
#[cold]
fn savehistory(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    Err(cx.error("no history mechanism available"))
}

// R: stubs.c:dataentry
#[cold]
fn dataentry(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    Err(cx.error("X11 is not available"))
}

// R: stubs.c:dataviewer
#[cold]
fn dataviewer(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    Err(cx.error("X11 is not available"))
}

// R: stubs.c:edit -> main/edit.c:do_edit
#[cold]
fn edit(cx: &mut Cx, call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::source::do_edit_args(cx, call, args, out)
}

// R: stubs.c:fileedit
#[cold]
fn fileedit(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    let fn_arg = args[0];
    let ti_arg = args[1];
    let ed_arg = args[2];
    if ed_arg.bind(cx).sexptype() != STRSXP || str_len(cx, ed_arg)? != 1 {
        return Err(cx.error("invalid 'editor' specification"));
    }
    let n = str_len(cx, fn_arg)?;
    if n > 0 {
        if fn_arg.bind(cx).sexptype() != STRSXP {
            return Err(cx.error("invalid 'filename' specification"));
        }
        let na_sexp = cx.na_string().as_ref().sexp();
        for i in 0..n {
            let is_na = if let Some(fv) = fn_arg.bind(cx).as_vector::<Char<'_>>() {
                fv.get(i).as_ref().sexp() == na_sexp
            } else {
                cx.altstring_elt(fn_arg, i)? == na_sexp
            };
            if is_na {
                return Err(cx.error("'filename' contains missing values"));
            }
        }
        let ti_len = if ti_arg.bind(cx).sexptype() == STRSXP { str_len(cx, ti_arg)? } else { 0 };
        for i in 0..n {
            let _ = translate_str_elt(cx, fn_arg, 0)?;
            if i < ti_len {
                let _ = translate_str_elt(cx, ti_arg, i)?;
            }
        }
    }
    let _ = translate_str_elt(cx, ed_arg, 0)?;
    Err(not_yet(cx, "file.edit"))
}

// R: stubs.c:selectlist
#[cold]
fn selectlist(cx: &mut Cx, _call: Root<'_>, _args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    out.set(cx, cx.nil());
    Ok(())
}

// ---- Hash table ExtEntries (hashtab.c) -----------------------------------

fn ht_type_from_string(cx: &mut Cx, x: Root<'_>) -> RResult<c_int> {
    let r = x.bind(cx);
    let Some(sv) = r.as_vector::<Char<'_>>() else {
        return Err(cx.error("hash table type must be a scalar string"));
    };
    if sv.len() != 1 {
        return Err(cx.error("hash table type must be a scalar string"));
    }
    let b = sv.get(0).bytes();
    if b == b"identical" {
        Ok(HT_TYPE_IDENTICAL)
    } else if b == b"address" {
        Ok(HT_TYPE_ADDRESS)
    } else {
        let s = String::from_utf8_lossy(b);
        Err(cx.error(&format!("hash table type '{s}' is not supported")))
    }
}

// R: hashtab.c:hashtab_Ext
#[cold]
fn hashtab_ext(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() != 2 {
        return Err(cx.error("wrong argument count"));
    }
    let ht_type = ht_type_from_string(cx, args[0])?;
    let k = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args[1])?;
    cx.scope(|cx, s| {
        let ht = mkhashtab_impl(cx, s, ht_type, k)?;
        // SAFETY: freshly allocated live EXTPTRSXP.
        let ht_r = s.root(cx, unsafe { Ref::from_sexp(ht, cx) });
        cx.build(out, |cx| {
            let mut v = cx.alloc_vector::<Ref<'_>>(1)?;
            v.set(0, ht_r.bind(cx));
            let cls = cx.mk_string(b"hashtab", Encoding::Native)?;
            let attrs = cx.cons_tagged(cls, cx.nil(), cx.sym(RSym::Class))?;
            v.set_attrib(attrs);
            v.set_object(true);
            Ok(v.finish().into())
        })
    })
}

// R: hashtab.c:gethash_Ext
#[cold]
fn gethash_ext(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() != 3 {
        return Err(cx.error("wrong argument count"));
    }
    cx.scope(|cx, s| {
        let h_sexp = as_hashtable_impl(cx, args[0])?;
        // SAFETY: validated live EXTPTRSXP.
        let h = s.root(cx, unsafe { Ref::from_sexp(h_sexp, cx) });
        let res = gethash_impl(cx, s, h, args[1], args[2])?;
        // SAFETY: live SEXP returned from gethash_impl.
        out.set(cx, unsafe { Ref::from_sexp(res, cx) });
        Ok(())
    })
}

// R: hashtab.c:sethash_Ext
#[cold]
fn sethash_ext(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() != 3 {
        return Err(cx.error("wrong argument count"));
    }
    cx.scope(|cx, s| {
        let h_sexp = as_hashtable_impl(cx, args[0])?;
        // SAFETY: validated live EXTPTRSXP.
        let h = s.root(cx, unsafe { Ref::from_sexp(h_sexp, cx) });
        let res = sethash_impl(cx, s, h, args[1], args[2])?;
        // SAFETY: live SEXP returned from sethash_impl.
        out.set(cx, unsafe { Ref::from_sexp(res, cx) });
        Ok(())
    })
}

// R: hashtab.c:remhash_Ext
#[cold]
fn remhash_ext(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() != 2 {
        return Err(cx.error("wrong argument count"));
    }
    cx.scope(|cx, s| {
        let h_sexp = as_hashtable_impl(cx, args[0])?;
        // SAFETY: validated live EXTPTRSXP.
        let h = s.root(cx, unsafe { Ref::from_sexp(h_sexp, cx) });
        let removed = remhash_impl(cx, s, h, args[1])?;
        out.set(cx, cx.logical_value(removed as i32));
        Ok(())
    })
}

// R: hashtab.c:numhash_Ext
#[cold]
fn numhash_ext(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() != 1 {
        return Err(cx.error("wrong argument count"));
    }
    cx.scope(|cx, s| {
        let h_sexp = as_hashtable_impl(cx, args[0])?;
        // SAFETY: validated live EXTPTRSXP.
        let h = s.root(cx, unsafe { Ref::from_sexp(h_sexp, cx) });
        let n = numhash_impl(cx, h)?;
        cx.build(out, |cx| Ok(cx.alloc_copy(&[n])?.finish().into()))
    })
}

// R: hashtab.c:typhash_Ext
#[cold]
fn typhash_ext(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() != 1 {
        return Err(cx.error("wrong argument count"));
    }
    cx.scope(|cx, s| {
        let h_sexp = as_hashtable_impl(cx, args[0])?;
        // SAFETY: validated live EXTPTRSXP.
        let h = s.root(cx, unsafe { Ref::from_sexp(h_sexp, cx) });
        let t = typhash_impl(cx, h)?;
        let label: &[u8] = match t {
            HT_TYPE_IDENTICAL => b"identical",
            HT_TYPE_ADDRESS => b"address",
            _ => return Err(cx.error("bad hash table type")),
        };
        cx.build(out, |cx| cx.mk_string(label, Encoding::Native))
    })
}

// R: hashtab.c:maphash_Ext
#[cold]
fn maphash_ext(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() != 2 {
        return Err(cx.error("wrong argument count"));
    }
    cx.scope(|cx, s| {
        let h_sexp = as_hashtable_impl(cx, args[0])?;
        // SAFETY: validated live EXTPTRSXP.
        let h = s.root(cx, unsafe { Ref::from_sexp(h_sexp, cx) });
        let _ = maphash_impl(cx, s, h, args[1])?;
        out.set(cx, cx.nil());
        Ok(())
    })
}

// R: hashtab.c:clrhash_Ext
#[cold]
fn clrhash_ext(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() != 1 {
        return Err(cx.error("wrong argument count"));
    }
    cx.scope(|cx, s| {
        let h_sexp = as_hashtable_impl(cx, args[0])?;
        // SAFETY: validated live EXTPTRSXP.
        let h = s.root(cx, unsafe { Ref::from_sexp(h_sexp, cx) });
        clrhash_impl(cx, h)?;
        out.set(cx, cx.nil());
        Ok(())
    })
}

// R: hashtab.c:ishashtab_Ext
#[cold]
fn ishashtab_ext(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() != 1 {
        return Err(cx.error("wrong argument count"));
    }
    let is_ht = is_hashtable_impl(cx, args[0]);
    out.set(cx, cx.logical_value(is_ht as i32));
    Ok(())
}

// ---- io.c helpers (menu, countfields, readtablehead, typeconvert, writetable) ----

const R_EOF: i32 = -1;
const NO_COMCHAR: i32 = 100_000;
const CONSOLE_BUFFER_SIZE: usize = 4096;

#[inline]
fn r_space(c: i32, is_latin1_locale: bool) -> bool {
    c == b' ' as i32 || c == b'\t' as i32 || c == b'\n' as i32 || c == b'\r' as i32 || (is_latin1_locale && c == 0xa0)
}

fn console_getchar(cx: &mut Cx) -> RResult<i32> {
    let prompt = {
        let st = ensure_utils_state(cx);
        let mut c = st.console.borrow_mut();
        if c.pos < c.buf.len() {
            let b = c.buf[c.pos];
            c.pos += 1;
            return Ok(i32::from(b));
        }
        c.prompt.clone()
    };
    let prompt_bytes = if robigo_rtbuiltins::sysutils::interactive(cx) { &prompt[..] } else { b"" };
    let Some(line) = robigo_rt::repl::read_console_bytes(cx, prompt_bytes, CONSOLE_BUFFER_SIZE)? else {
        return Ok(R_EOF);
    };
    if line.is_empty() {
        return Ok(R_EOF);
    }
    let first = i32::from(line[0]);
    let st = ensure_utils_state(cx);
    let mut c = st.console.borrow_mut();
    c.buf = line;
    c.pos = 1;
    Ok(first)
}

struct ScanData {
    sepchar: i32,
    quoteset: Vec<u8>,
    comchar: i32,
    ttyflag: bool,
    con: *mut RconnC,
    wasopen: bool,
    save: i32,
    skip_nul: bool,
}

impl ScanData {
    fn scanchar_raw(&mut self, cx: &mut Cx) -> RResult<i32> {
        let mut c =
            if self.ttyflag { console_getchar(cx)? } else { robigo_rt::connections::rconn_fgetc(cx, self.con)? };
        if c == 0 && self.skip_nul {
            while c == 0 {
                c = if self.ttyflag {
                    console_getchar(cx)?
                } else {
                    robigo_rt::connections::rconn_fgetc(cx, self.con)?
                };
            }
        }
        Ok(c)
    }

    fn unscanchar(&mut self, c: i32) {
        self.save = c;
    }

    fn scanchar(&mut self, cx: &mut Cx, in_quote: bool) -> RResult<i32> {
        let mut next = if self.save != 0 {
            let s = self.save;
            self.save = 0;
            s
        } else {
            self.scanchar_raw(cx)?
        };
        if next == self.comchar && !in_quote {
            loop {
                next = self.scanchar_raw(cx)?;
                if next == b'\n' as i32 || next == R_EOF {
                    break;
                }
            }
        }
        Ok(next)
    }

    fn in_quoteset(&self, c: i32) -> bool {
        (0..=255).contains(&c) && self.quoteset.contains(&(c as u8))
    }
}

fn set_conn_mode(con: *mut RconnC, mode: &[u8]) {
    // SAFETY: `con` is a live `RconnC` returned by `get_connection`; `mode` fits in `[c_char; 5]`.
    unsafe {
        let dst = &mut (*con).mode;
        dst.fill(0);
        for (i, &b) in mode.iter().take(4).enumerate() {
            dst[i] = b as libc::c_char;
        }
    }
}

// R: io.c:menu
#[cold]
fn menu(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let choices_r = args[0].bind(cx);
    let Some(sv) = choices_r.as_vector::<Char<'_>>() else {
        return Err(cx.error("invalid 'choices' argument"));
    };
    let nchoices = sv.len();
    {
        let st = ensure_utils_state(cx);
        st.console.borrow_mut().prompt = b"Selection: ".to_vec();
    }
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let c = console_getchar(cx)?;
        if c == b'\n' as i32 || c == R_EOF {
            break;
        }
        if buf.len() < 8190 {
            buf.push(c as u8);
        }
    }
    ensure_utils_state(cx).console.borrow_mut().prompt.clear();

    let trimmed = buf.iter().position(|&b| !r_space(i32::from(b), false)).map(|i| &buf[i..]).unwrap_or(&[]);
    let mut first = (nchoices + 1) as f64;
    if trimmed.first().is_some_and(u8::is_ascii_digit) {
        let (val, _, _) = robigo_text::strtod::r_strtod5_checked(&buf, b'.', true, 0);
        first = val;
    } else {
        for j in 0..nchoices {
            if translate_str_elt(cx, args[0], j)? == buf {
                first = (j + 1) as f64;
                break;
            }
        }
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&[first as i32])?.finish().into()))
}

// R: io.c:countfields
#[cold]
fn countfields(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let file_arg = args[0];
    let sep_arg = args[1];
    let quotes_arg = args[2];
    let mut nskip = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args[3])?;
    let mut blskip = robigo_rtbuiltins::util::as_logical(cx, args[4].bind(cx));
    let comstr_arg = args[5];

    let comchar = {
        let len = match comstr_arg.bind(cx).as_vector::<Char<'_>>() {
            Some(sv) => sv.len(),
            None => return Err(cx.error("invalid 'comment.char' argument")),
        };
        if len != 1 {
            return Err(cx.error("invalid 'comment.char' argument"));
        }
        let b = translate_str_elt(cx, comstr_arg, 0)?;
        if b.len() > 1 {
            return Err(cx.error("invalid 'comment.char' argument"));
        } else if b.len() == 1 {
            i32::from(b[0])
        } else {
            NO_COMCHAR
        }
    };
    if nskip < 0 || nskip == robigo_heap::NA_INTEGER {
        nskip = 0;
    }
    if blskip == robigo_heap::NA_LOGICAL {
        blskip = 1;
    }
    let sepchar = {
        let ty = sep_arg.bind(cx).sexptype();
        if ty == NILSXP {
            0
        } else if let Some(sv) = sep_arg.bind(cx).as_vector::<Char<'_>>() {
            if sv.is_empty() {
                0
            } else {
                let b = translate_str_elt(cx, sep_arg, 0)?;
                b.first().map_or(0, |&c| i32::from(c))
            }
        } else {
            return Err(cx.error("invalid 'sep' argument"));
        }
    };
    let quoteset = {
        let ty = quotes_arg.bind(cx).sexptype();
        if ty == NILSXP {
            Vec::new()
        } else if let Some(sv) = quotes_arg.bind(cx).as_vector::<Char<'_>>() {
            if sv.is_empty() { Vec::new() } else { translate_str_elt(cx, quotes_arg, 0)? }
        } else {
            return Err(cx.error("invalid quote symbol set"));
        }
    };

    let con_idx = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, file_arg)?;
    let con = robigo_rt::connections::get_connection(cx, con_idx)?;
    // SAFETY: `con` is a live `RconnC` returned by `get_connection`.
    let wasopen = unsafe { (*con).isopen != 0 };
    let ttyflag = con_idx == 0;
    let mut data = ScanData { sepchar, quoteset, comchar, ttyflag, con, wasopen, save: 0, skip_nul: false };

    if !ttyflag {
        if !wasopen {
            set_conn_mode(con, b"r");
            if !robigo_rt::connections::c_open(cx, con)? {
                return Err(cx.error("cannot open the connection"));
            }
            // SAFETY: `con` is open.
            if unsafe { (*con).canread == 0 } {
                let _ = robigo_rt::connections::c_close(cx, con);
                return Err(cx.error("cannot read from this connection"));
            }
        } else {
            // SAFETY: `con` is open.
            if unsafe { (*con).canread == 0 } {
                return Err(cx.error("cannot read from this connection"));
            }
        }
        for _ in 0..nskip {
            loop {
                let c = data.scanchar(cx, false)?;
                if c == b'\n' as i32 || c == R_EOF {
                    break;
                }
            }
        }
    }

    let is_latin1 = false;
    let mut ans: Vec<i32> = Vec::with_capacity(64);
    let mut nfields: i32 = 0;
    let mut inquote: i32 = 0;
    let mut quote: i32 = 0;

    loop {
        let c = data.scanchar(cx, inquote > 0)?;
        if c == R_EOF {
            if nfields != 0 {
                ans.push(nfields);
            }
            break;
        } else if c == b'\n' as i32 {
            if inquote != 0 {
                ans.push(robigo_heap::NA_INTEGER);
            } else if nfields != 0 || blskip == 0 {
                ans.push(nfields);
                nfields = 0;
                inquote = 0;
            }
        } else if data.sepchar != 0 {
            if nfields == 0 {
                nfields += 1;
            }
            if inquote != 0 && c == quote {
                inquote = 0;
            } else if data.in_quoteset(c) {
                inquote = (ans.len() as i32) + 1;
                quote = c;
            }
            if c == data.sepchar && inquote == 0 {
                nfields += 1;
            }
        } else if !r_space(c, is_latin1) {
            if data.in_quoteset(c) {
                quote = c;
                inquote = (ans.len() as i32) + 1;
                loop {
                    let c2 = data.scanchar(cx, inquote > 0)?;
                    if c2 == quote {
                        break;
                    }
                    if c2 == R_EOF {
                        if !data.wasopen {
                            let _ = robigo_rt::connections::c_close(cx, data.con);
                        }
                        return Err(cx.error(&format!("quoted string on line {inquote} terminated by EOF")));
                    } else if c2 == b'\n' as i32 {
                        ans.push(robigo_heap::NA_INTEGER);
                    }
                }
                inquote = 0;
            } else {
                let mut c2;
                loop {
                    c2 = data.scanchar(cx, false)?;
                    if r_space(c2, is_latin1) || c2 == R_EOF {
                        break;
                    }
                }
                if c2 == R_EOF {
                    c2 = b'\n' as i32;
                }
                data.unscanchar(c2);
            }
            nfields += 1;
        }
    }

    if data.save != 0 && !data.ttyflag && data.wasopen {
        let b = [data.save as u8];
        robigo_rt::connections::c_push_back(cx, data.con, false, &b)?;
    }
    if !data.wasopen {
        robigo_rt::connections::c_close(cx, data.con)?;
    }
    if ans.is_empty() {
        out.set(cx, cx.nil());
        return Ok(());
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}

// R: io.c:readtablehead
#[cold]
fn readtablehead(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let file_arg = args[0];
    let nlines_i = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args[1])?;
    let comstr_arg = args[2];
    let mut blskip = robigo_rtbuiltins::util::as_logical(cx, args[3].bind(cx));
    let quotes_arg = args[4];
    let sep_arg = args[5];
    let skip_nul = robigo_rtbuiltins::util::as_logical(cx, args[6].bind(cx));

    if nlines_i <= 0 || nlines_i == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'nlines' argument"));
    }
    let nlines = nlines_i as usize;
    if blskip == robigo_heap::NA_LOGICAL {
        blskip = 1;
    }
    let quoteset = {
        let ty = quotes_arg.bind(cx).sexptype();
        if ty == NILSXP {
            Vec::new()
        } else if let Some(sv) = quotes_arg.bind(cx).as_vector::<Char<'_>>() {
            if sv.is_empty() { Vec::new() } else { translate_str_elt(cx, quotes_arg, 0)? }
        } else {
            return Err(cx.error("invalid quote symbol set"));
        }
    };
    let comchar = {
        let len = match comstr_arg.bind(cx).as_vector::<Char<'_>>() {
            Some(sv) => sv.len(),
            None => return Err(cx.error("invalid 'comment.char' argument")),
        };
        if len != 1 {
            return Err(cx.error("invalid 'comment.char' argument"));
        }
        let b = translate_str_elt(cx, comstr_arg, 0)?;
        if b.len() > 1 {
            return Err(cx.error("invalid 'comment.char' argument"));
        } else if b.len() == 1 {
            i32::from(b[0] as i8)
        } else {
            NO_COMCHAR
        }
    };
    let sepchar = {
        let ty = sep_arg.bind(cx).sexptype();
        if ty == NILSXP {
            0
        } else if let Some(sv) = sep_arg.bind(cx).as_vector::<Char<'_>>() {
            if sv.is_empty() {
                0
            } else {
                let b = translate_str_elt(cx, sep_arg, 0)?;
                b.first().map_or(0, |&c| i32::from(c))
            }
        } else {
            return Err(cx.error("invalid 'sep' argument"));
        }
    };
    if skip_nul == robigo_heap::NA_LOGICAL {
        return Err(cx.error("invalid 'skipNul' argument"));
    }

    let con_idx = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, file_arg)?;
    let con = robigo_rt::connections::get_connection(cx, con_idx)?;
    // SAFETY: `con` is a live `RconnC`.
    let wasopen = unsafe { (*con).isopen != 0 };
    let ttyflag = con_idx == 0;
    let mut data = ScanData { sepchar, quoteset, comchar, ttyflag, con, wasopen, save: 0, skip_nul: skip_nul != 0 };

    if !wasopen {
        set_conn_mode(con, b"r");
        if !robigo_rt::connections::c_open(cx, con)? {
            return Err(cx.error("cannot open the connection"));
        }
    } else {
        // SAFETY: `con` is open.
        let nonblocking_seek = unsafe { (*con).canseek != 0 && (*con).blocking == 0 };
        if nonblocking_seek {
            let pos = robigo_rt::connections::c_seek(cx, con, -1.0, 1, 1)?;
            let _ = robigo_rt::connections::c_seek(cx, con, pos, 1, 1)?;
        }
    }

    let is_latin1 = false;
    let mut lines: Vec<Vec<u8>> = Vec::with_capacity(nlines);
    let mut quote: i32 = 0;
    let mut incomplete = false;
    let mut buf: Vec<u8> = Vec::with_capacity(1000);

    while lines.len() < nlines {
        buf.clear();
        let mut empty = true;
        let mut skip = false;
        let mut firstnonwhite = true;
        if data.ttyflag {
            ensure_utils_state(cx).console.borrow_mut().prompt = format!("{}: ", lines.len()).into_bytes();
        }
        let mut last_c;
        loop {
            let c = data.scanchar(cx, true)?;
            last_c = c;
            if c == R_EOF {
                break;
            }
            if quote != 0 {
                if data.sepchar == 0 && c == b'\\' as i32 {
                    buf.push(c as u8);
                    let c2 = data.scanchar(cx, true)?;
                    if c2 == R_EOF {
                        if !data.wasopen {
                            let _ = robigo_rt::connections::c_close(cx, data.con);
                        }
                        return Err(cx.error("\\ followed by EOF"));
                    }
                    buf.push(c2 as u8);
                    continue;
                } else if c == quote {
                    if data.sepchar == 0 {
                        quote = 0;
                    } else {
                        let c2 = data.scanchar(cx, true)?;
                        if c2 == quote {
                            buf.push(c as u8);
                        } else {
                            data.unscanchar(c2);
                            quote = 0;
                        }
                    }
                }
            } else if !skip && (firstnonwhite || data.sepchar != 0) && data.in_quoteset(c) {
                quote = c;
            } else if !skip && data.sepchar == 0 && r_space(c, is_latin1) {
                firstnonwhite = true;
            } else if c != b' ' as i32 && c != b'\t' as i32 {
                firstnonwhite = false;
            }

            if empty && !skip && c != b'\n' as i32 && c != data.comchar {
                empty = false;
            }
            if quote == 0 && !skip && c == data.comchar {
                skip = true;
            }
            if quote != 0 || c != b'\n' as i32 {
                buf.push(c as u8);
            } else {
                break;
            }
        }
        if data.ttyflag && empty {
            incomplete = !buf.is_empty();
            break;
        }
        if !empty || (last_c != R_EOF && blskip == 0) {
            let nul_pos = buf.iter().position(|&b| b == 0);
            let slice = match nul_pos {
                Some(p) => &buf[..p],
                None => &buf[..],
            };
            lines.push(slice.to_vec());
            if nul_pos.is_some() {
                cx.warning(&format!("line {} appears to contain embedded nulls", lines.len()))?;
            }
        }
        if last_c == R_EOF {
            incomplete = !buf.is_empty();
            break;
        }
    }

    if !data.wasopen {
        robigo_rt::connections::c_close(cx, data.con)?;
    }
    if incomplete {
        // SAFETY: `data.con` is a live `RconnC`.
        let (is_text, is_blocking, desc) = unsafe {
            let c = &*data.con;
            let d = if c.description.is_null() {
                String::new()
            } else {
                CStr::from_ptr(c.description).to_string_lossy().into_owned()
            };
            (c.text != 0, c.blocking != 0, d)
        };
        if is_text && is_blocking {
            cx.warning(&format!("incomplete final line found by readTableHeader on '{desc}'"))?;
        } else {
            return Err(cx.error(&format!("incomplete final line found by readTableHeader on '{desc}'")));
        }
    }

    cx.build(out, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(lines.len())?;
        for (i, line) in lines.iter().enumerate() {
            v.set(i, cx.mk_char(line, Encoding::Native)?);
        }
        Ok(v.finish().into())
    })
}

// ---- typeconvert (io.c:typeconvert) --------------------------------------

fn is_na_string(s: &[u8], na_strings: &[Vec<u8>]) -> bool {
    na_strings.iter().any(|na| na.as_slice() == s)
}

/// Port of `io.c:Strtoi(nptr, 10)` (strict base-10 signed 32-bit integer,
/// leading whitespace allowed as `strtol` does, no trailing characters).
fn strtoi_base10(s: &[u8]) -> i32 {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    if i >= s.len() {
        return robigo_heap::NA_INTEGER;
    }
    let neg = if s[i] == b'-' {
        i += 1;
        true
    } else if s[i] == b'+' {
        i += 1;
        false
    } else {
        false
    };
    if i >= s.len() || !s[i].is_ascii_digit() {
        return robigo_heap::NA_INTEGER;
    }
    let mut acc: i64 = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        acc = acc.saturating_mul(10).saturating_add(i64::from(s[i] - b'0'));
        if acc > i64::from(i32::MAX) + 1 {
            return robigo_heap::NA_INTEGER;
        }
        i += 1;
    }
    if i != s.len() {
        return robigo_heap::NA_INTEGER;
    }
    let val = if neg { -acc } else { acc };
    // Note: i32::MIN is NA_INTEGER in R.
    if val > i64::from(i32::MAX) || val <= i64::from(i32::MIN) { robigo_heap::NA_INTEGER } else { val as i32 }
}

/// Port of `io.c:strtoc`.
fn strtoc_bytes(
    s: &[u8],
    dec: u8,
    na: bool,
    exact: i32,
    loc: robigo_text::Locale,
    mut warnings: Option<&mut Vec<Vec<u8>>>,
) -> Result<(Rcomplex, usize), Vec<u8>> {
    let (x, c1, w1) = robigo_text::strtod::r_strtod5_checked(s, dec, na, exact);
    if w1 && let Some(ws) = warnings.as_deref_mut() {
        ws.push(s.to_vec());
    }
    let rest1 = &s[c1..];
    if robigo_text::strtod::is_blank_string(rest1, loc)? {
        return Ok((Rcomplex { r: x, i: 0.0 }, s.len()));
    }
    if rest1.first() == Some(&b'i') {
        if c1 == 0 {
            return Ok((Rcomplex { r: robigo_heap::NA_REAL, i: robigo_heap::NA_REAL }, c1));
        }
        return Ok((Rcomplex { r: 0.0, i: x }, c1 + 1));
    }
    let (y, c2, w2) = robigo_text::strtod::r_strtod5_checked(rest1, dec, na, exact);
    if w2 && let Some(ws) = warnings {
        ws.push(rest1.to_vec());
    }
    let rest2 = &rest1[c2..];
    if rest2.first() == Some(&b'i') {
        Ok((Rcomplex { r: x, i: y }, c1 + c2 + 1))
    } else {
        Ok((Rcomplex { r: robigo_heap::NA_REAL, i: robigo_heap::NA_REAL }, 0))
    }
}

fn emit_accuracy_loss_warning(cx: &mut Cx, raw: &[u8]) -> RResult<()> {
    let mut msg = Vec::with_capacity(45 + raw.len());
    msg.extend_from_slice(b"accuracy loss in conversion from \"");
    msg.extend_from_slice(raw);
    msg.extend_from_slice(b"\" to numeric");
    cx.warning_bytes(&msg)
}

struct TypeCvtInfo {
    is_logical: bool,
    is_integer: bool,
    is_real: bool,
    is_complex: bool,
}

fn ruleout_types(
    s: &[u8],
    info: &mut TypeCvtInfo,
    dec: u8,
    exact: bool,
    loc: robigo_text::Locale,
) -> Result<(), Vec<u8>> {
    if info.is_logical {
        if s == b"F" || s == b"T" || s == b"FALSE" || s == b"TRUE" {
            info.is_integer = false;
            info.is_real = false;
            info.is_complex = false;
            return Ok(());
        }
        info.is_logical = false;
    }
    if info.is_integer && strtoi_base10(s) == robigo_heap::NA_INTEGER {
        info.is_integer = false;
    }
    if info.is_real {
        let (_, consumed, _) = robigo_text::strtod::r_strtod5_checked(s, dec, true, exact as i32);
        if !robigo_text::strtod::is_blank_string(&s[consumed..], loc)? {
            info.is_real = false;
        }
    }
    if info.is_complex {
        let (_, consumed) = strtoc_bytes(s, dec, true, exact as i32, loc, None)?;
        if !robigo_text::strtod::is_blank_string(&s[consumed..], loc)? {
            info.is_complex = false;
        }
    }
    Ok(())
}

// R: io.c:typeconvert
#[cold]
fn typeconvert(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let cvec = args[0];
    if cvec.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("the first argument must be of mode character"));
    }
    let na_strings: Vec<Vec<u8>> = {
        let r = args[1].bind(cx);
        let Some(sv) = r.as_vector::<Char<'_>>() else {
            return Err(cx.error("invalid 'na.strings' argument"));
        };
        (0..sv.len()).map(|i| sv.get(i).bytes().to_vec()).collect()
    };
    let as_is = {
        let v = robigo_rtbuiltins::util::as_logical(cx, args[2].bind(cx));
        v != 0 && v != robigo_heap::NA_LOGICAL
    };
    let dec: u8 = {
        let is_nonempty_str = args[3].bind(cx).as_vector::<Char<'_>>().is_some_and(|sv| !sv.is_empty());
        if is_nonempty_str {
            let b = translate_str_elt(cx, args[3], 0)?;
            b.first().copied().unwrap_or(0)
        } else {
            b'.'
        }
    };
    let (i_exact, exact) = {
        let r = args[4].bind(cx);
        if let Some(sv) = r.as_vector::<Char<'_>>()
            && !sv.is_empty()
        {
            let b = sv.get(0).bytes();
            if b == b"allow.loss" {
                (0i32, false)
            } else if b == b"warn.loss" {
                (robigo_heap::NA_INTEGER, false)
            } else if b == b"no.loss" {
                (1i32, true)
            } else {
                let s = String::from_utf8_lossy(b);
                return Err(cx.error(&format!("invalid 'numerals' string: \"{s}\"")));
            }
        } else {
            (0i32, false)
        }
    };
    let try_logical = {
        let v = robigo_rtbuiltins::util::as_logical(cx, args[5].bind(cx));
        v != 0 && v != robigo_heap::NA_LOGICAL
    };

    let mut info = TypeCvtInfo { is_logical: try_logical, is_integer: true, is_real: true, is_complex: true };

    cx.scope(|cx, s| {
        let dims = match robigo_rtbuiltins::attrib::get_value(cvec.bind(cx), b"dim") {
            Some(d) => s.root(cx, d),
            None => s.root(cx, cx.nil()),
        };
        let is_arr = dims.bind(cx).sexptype() != NILSXP && dims.bind(cx).len().unwrap_or(0) > 0;
        let names_attr_key = if is_arr { b"dimnames".as_slice() } else { b"names".as_slice() };
        let names = match robigo_rtbuiltins::attrib::get_value(cvec.bind(cx), names_attr_key) {
            Some(n) => s.root(cx, n),
            None => s.root(cx, cx.nil()),
        };

        let len = cvec.bind(cx).as_vector::<Char<'_>>().unwrap().len();
        let na_sexp = cx.na_string().as_ref().sexp();
        let loc = if cx.locale().utf8 { robigo_text::Locale::Utf8 } else { robigo_text::Locale::C };

        // Screen on first non-NA entry.
        let screen_err: Result<(), Vec<u8>> = (|| {
            let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
            for i in 0..len {
                let c = sv.get(i);
                let b = c.bytes();
                if c.as_ref().sexp() != na_sexp
                    && !b.is_empty()
                    && !is_na_string(b, &na_strings)
                    && !robigo_text::strtod::is_blank_string(b, loc)?
                {
                    ruleout_types(b, &mut info, dec, exact, loc)?;
                    break;
                }
            }
            Ok(())
        })();
        if let Err(m) = screen_err {
            return Err(cx.error_bytes(&m));
        }

        let mut result: Option<Root<'_>> = None;

        if info.is_logical {
            let mut v = Vec::with_capacity(len);
            let step_err: Result<(), Vec<u8>> = (|| {
                let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                for i in 0..len {
                    let c = sv.get(i);
                    let b = c.bytes();
                    if c.as_ref().sexp() == na_sexp
                        || b.is_empty()
                        || is_na_string(b, &na_strings)
                        || robigo_text::strtod::is_blank_string(b, loc)?
                    {
                        v.push(Lgl(robigo_heap::NA_LOGICAL));
                    } else if b == b"F" || b == b"FALSE" {
                        v.push(Lgl(0));
                    } else if b == b"T" || b == b"TRUE" {
                        v.push(Lgl(1));
                    } else {
                        info.is_logical = false;
                        ruleout_types(b, &mut info, dec, exact, loc)?;
                        break;
                    }
                }
                Ok(())
            })();
            if let Err(m) = step_err {
                return Err(cx.error_bytes(&m));
            }
            if info.is_logical {
                result = Some(s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into())))?);
            }
        }

        if result.is_none() && info.is_integer {
            let mut v = Vec::with_capacity(len);
            let step_err: Result<(), Vec<u8>> = (|| {
                let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                for i in 0..len {
                    let c = sv.get(i);
                    let b = c.bytes();
                    if c.as_ref().sexp() == na_sexp
                        || b.is_empty()
                        || is_na_string(b, &na_strings)
                        || robigo_text::strtod::is_blank_string(b, loc)?
                    {
                        v.push(robigo_heap::NA_INTEGER);
                    } else {
                        let parsed = strtoi_base10(b);
                        if parsed == robigo_heap::NA_INTEGER {
                            info.is_integer = false;
                            ruleout_types(b, &mut info, dec, exact, loc)?;
                            break;
                        }
                        v.push(parsed);
                    }
                }
                Ok(())
            })();
            if let Err(m) = step_err {
                return Err(cx.error_bytes(&m));
            }
            if info.is_integer {
                result = Some(s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into())))?);
            }
        }

        if result.is_none() && info.is_real {
            let mut v = Vec::with_capacity(len);
            let mut warnings: Vec<Vec<u8>> = Vec::new();
            let step_err: Result<(), Vec<u8>> = (|| {
                let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                let mut last: Option<(_, f64)> = None;
                for i in 0..len {
                    let c = sv.get(i);
                    let c_sexp = c.as_ref().sexp();
                    // Pointer equality is byte equality: CHARSXP bytes never
                    // change and stay pinned for `'g`, so the cached value is
                    // exactly what a re-parse would yield. `warn_loss` and
                    // NA/blank elements stay uncached so their warnings and
                    // classification are still recomputed per occurrence.
                    if let Some((_, val)) = last.filter(|(s, _)| *s == c_sexp) {
                        v.push(val);
                        continue;
                    }
                    let b = c.bytes();
                    if c_sexp == na_sexp
                        || b.is_empty()
                        || is_na_string(b, &na_strings)
                        || robigo_text::strtod::is_blank_string(b, loc)?
                    {
                        v.push(robigo_heap::NA_REAL);
                    } else {
                        let (val, consumed, warn_loss) = robigo_text::strtod::r_strtod5_checked(b, dec, false, i_exact);
                        if warn_loss {
                            warnings.push(b.to_vec());
                        }
                        if consumed < b.len() && !robigo_text::strtod::is_blank_string(&b[consumed..], loc)? {
                            info.is_real = false;
                            ruleout_types(b, &mut info, dec, exact, loc)?;
                            break;
                        }
                        if !warn_loss {
                            last = Some((c_sexp, val));
                        }
                        v.push(val);
                    }
                }
                Ok(())
            })();
            for w in &warnings {
                emit_accuracy_loss_warning(cx, w)?;
            }
            if let Err(m) = step_err {
                return Err(cx.error_bytes(&m));
            }
            if info.is_real {
                result = Some(s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into())))?);
            }
        }

        if result.is_none() && info.is_complex {
            let mut v = Vec::with_capacity(len);
            let mut warnings: Vec<Vec<u8>> = Vec::new();
            let step_err: Result<(), Vec<u8>> = (|| {
                let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                for i in 0..len {
                    let c = sv.get(i);
                    let b = c.bytes();
                    if c.as_ref().sexp() == na_sexp
                        || b.is_empty()
                        || is_na_string(b, &na_strings)
                        || robigo_text::strtod::is_blank_string(b, loc)?
                    {
                        v.push(Rcomplex { r: robigo_heap::NA_REAL, i: robigo_heap::NA_REAL });
                    } else {
                        let (z, consumed) = strtoc_bytes(b, dec, false, i_exact, loc, Some(&mut warnings))?;
                        if consumed < b.len() && !robigo_text::strtod::is_blank_string(&b[consumed..], loc)? {
                            info.is_complex = false;
                            ruleout_types(b, &mut info, dec, exact, loc)?;
                            break;
                        }
                        v.push(z);
                    }
                }
                Ok(())
            })();
            for w in &warnings {
                emit_accuracy_loss_warning(cx, w)?;
            }
            if let Err(m) = step_err {
                return Err(cx.error_bytes(&m));
            }
            if info.is_complex {
                result = Some(s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into())))?);
            }
        }

        let rval = match result {
            Some(r) => r,
            None if as_is => {
                let dup = s.capture(cx, |cx, o| cx.duplicate(cvec, o))?;
                let dup_sexp = dup.bind(cx).sexp();
                for i in 0..len {
                    let is_na = {
                        let sv = dup.bind(cx).as_vector::<Char<'_>>().unwrap();
                        is_na_string(sv.get(i).bytes(), &na_strings)
                    };
                    if is_na {
                        // SAFETY: `dup` is a freshly duplicated standard STRSXP; `i < len`.
                        unsafe {
                            let dst = dup_sexp.std_data().cast::<Sexp>().add(i);
                            dup_sexp.store(dst, na_sexp);
                        }
                    }
                }
                dup
            }
            None => {
                // Build a factor with sorted unique non-NA levels.
                let dup = s.capture(cx, |cx, o| robigo_rtbuiltins::unique::duplicated(cx, cvec, false, o))?;
                let mut lev_indices: Vec<usize> = Vec::new();
                {
                    let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                    let dv = dup.bind(cx).as_vector::<Lgl>().unwrap();
                    for i in 0..len {
                        let c = sv.get(i);
                        if c.as_ref().sexp() == na_sexp {
                            continue;
                        }
                        if dv.get(i).0 == 0 && !is_na_string(c.bytes(), &na_strings) {
                            lev_indices.push(i);
                        }
                    }
                }
                let levs = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let sv = cvec.bind(cx).as_vector::<Char<'_>>().unwrap();
                        let mut lv = cx.alloc_vector::<Char<'_>>(lev_indices.len())?;
                        for (j, &idx) in lev_indices.iter().enumerate() {
                            lv.set(j, sv.get(idx));
                        }
                        Ok(lv.finish().into())
                    })
                })?;
                crate::attrib::sort_vector_in_place(cx, levs, false)?;
                let nil = s.root(cx, cx.nil());
                let nm_root = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| Ok(cx.alloc_copy(&[robigo_heap::NA_INTEGER])?.finish().into()))
                })?;
                let match_args = s.args(cx, &[cvec.bind(cx), levs.bind(cx), nm_root.bind(cx), nil.bind(cx)], None);
                let codes = s.capture(cx, |cx, o| robigo_rtbuiltins::unique::do_match(cx, nil, match_args, env, o))?;
                let fac_str = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"factor", Encoding::Native)))?;
                robigo_rtbuiltins::attrib::set_attrib(cx, codes, b"levels", levs)?;
                robigo_rtbuiltins::attrib::set_attrib(cx, codes, b"class", fac_str)?;
                codes
            }
        };

        robigo_rtbuiltins::attrib::set_attrib(cx, rval, b"dim", dims)?;
        robigo_rtbuiltins::attrib::set_attrib(cx, rval, if is_arr { b"dimnames" } else { b"names" }, names)?;
        out.set(cx, rval.bind(cx));
        Ok(())
    })
}

// ---- writetable (io.c:writetable) ----------------------------------------

fn is_na_elem(cx: &Cx, x: Ref<'_>, idx: usize) -> bool {
    match x.view() {
        View::Lgl(v) => v.get(idx).0 == robigo_heap::NA_LOGICAL,
        View::Int(v) => v.get(idx) == robigo_heap::NA_INTEGER,
        View::Real(v) => v.get(idx).is_nan(),
        View::Str(v) => v.get(idx) == cx.na_string(),
        View::Cplx(v) => {
            let z = v.get(idx);
            z.r.is_nan() || z.i.is_nan()
        }
        _ => false,
    }
}

fn encode_element2(
    cx: &mut Cx,
    x_root: Root<'_>,
    idx: isize,
    quote: bool,
    qmethod: bool,
    dec: &[u8],
    pp: &robigo_text::PrintParams<'_>,
    buf: &mut Vec<u8>,
) -> RResult<()> {
    let x = x_root.bind(cx);
    let n = x.len().unwrap_or(0) as isize;
    if idx < 0 || idx >= n {
        return Err(cx.error("index out of range"));
    }
    let idx = idx as usize;
    buf.clear();
    let is_str = x_root.bind(cx).sexptype() == STRSXP;
    if is_str {
        let p0 = translate_str_elt(cx, x_root, idx)?;
        if !quote {
            buf.extend_from_slice(&p0);
            return Ok(());
        }
        buf.push(b'"');
        for &b in &p0 {
            if b == b'"' {
                buf.push(if qmethod { b'\\' } else { b'"' });
            }
            buf.push(b);
        }
        buf.push(b'"');
        return Ok(());
    }
    robigo_rt::deparse::encode_element0(cx, x_root.bind(cx), idx, if quote { b'"' } else { 0 }, dec, pp, buf);
    Ok(())
}

// R: io.c:writetable
#[cold]
fn writetable(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let x = args[0];
    let file_arg = args[1];
    if !robigo_rtbuiltins::attrib::inherits(file_arg.bind(cx), b"connection") {
        return Err(cx.error("'file' is not a connection"));
    }
    let con_idx = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, file_arg)?;
    let con = robigo_rt::connections::get_connection(cx, con_idx)?;
    // SAFETY: `con` is a live `RconnC`.
    if unsafe { (*con).canwrite == 0 } {
        return Err(cx.error("cannot write to this connection"));
    }
    // SAFETY: `con` is a live `RconnC`.
    let wasopen = unsafe { (*con).isopen != 0 };
    if !wasopen {
        set_conn_mode(con, b"wt");
        if !robigo_rt::connections::c_open(cx, con)? {
            return Err(cx.error("cannot open the connection"));
        }
    }

    let close_if_needed = |cx: &mut Cx| {
        if !wasopen {
            let _ = robigo_rt::connections::c_close(cx, con);
        }
    };

    let res = writetable_body(cx, x, con, args);
    close_if_needed(cx);
    res?;
    out.set(cx, cx.nil());
    Ok(())
}

#[cold]
fn writetable_body(cx: &mut Cx, x: Root<'_>, con: *mut RconnC, args: &[Root<'_>]) -> RResult<()> {
    let nr = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args[2])?;
    let nc = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args[3])?;
    let rnames = args[4];
    let sep = args[5];
    let eol = args[6];
    let na = args[7];
    let dec = args[8];
    let quote = args[9];
    let qmethod0 = robigo_rtbuiltins::util::as_logical(cx, args[10].bind(cx));

    if nr == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'nr' argument"));
    }
    if nc == robigo_heap::NA_INTEGER {
        return Err(cx.error("invalid 'nc' argument"));
    }
    if rnames.bind(cx).sexptype() != NILSXP && rnames.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'rnames' argument"));
    }
    if qmethod0 == robigo_heap::NA_LOGICAL {
        return Err(cx.error("invalid 'qmethod' argument"));
    }
    let qmethod = qmethod0 != 0;
    let first_str = |cx: &mut Cx, r: Root<'_>, what: &str| -> RResult<Vec<u8>> {
        let ok = r.bind(cx).as_vector::<Char<'_>>().is_some_and(|sv| !sv.is_empty());
        if !ok {
            return Err(cx.error(&format!("invalid '{what}' argument")));
        }
        translate_str_elt(cx, r, 0)
    };
    let csep = first_str(cx, sep, "sep")?;
    let ceol = first_str(cx, eol, "eol")?;
    let cna = first_str(cx, na, "na")?;
    let sdec = first_str(cx, dec, "dec")?;
    if sdec.len() != 1 {
        return Err(cx.error("'dec' must be a single character"));
    }

    let nr_u = nr.max(0) as usize;
    let nc_u = nc.max(0) as usize;
    let mut quote_rn = false;
    let mut quote_col = vec![false; nc_u];
    if let Some(qv) = quote.bind(cx).as_vector::<i32>() {
        for i in 0..qv.len() {
            let v = qv.get(i);
            if v == 0 {
                quote_rn = true;
            } else if v > 0 && (v as usize) <= nc_u {
                quote_col[(v - 1) as usize] = true;
            }
        }
    }

    let scipen: i32 = cx.scope(|cx, s| {
        let v = robigo_rtbuiltins::options::get_option(cx, s, b"scipen")?;
        Ok(match v.bind(cx).view() {
            View::Int(iv) if !iv.is_empty() && iv.get(0) != robigo_heap::NA_INTEGER => iv.get(0),
            View::Real(rv) if !rv.is_empty() && rv.get(0).is_finite() => rv.get(0) as i32,
            _ => 0,
        })
    })?;

    // R: DBL_DIG = 15 (MAX precision)
    let pp = robigo_text::PrintParams {
        digits: 15,
        scipen,
        na_string: robigo_text::Str::new(b"NA", robigo_text::Enc::Native),
        na_string_noquote: robigo_text::Str::new(b"<NA>", robigo_text::Enc::Native),
        na_width: 2,
        na_width_noquote: 4,
        locale: robigo_rtbuiltins::text::ctype(cx.locale()),
    };

    let has_rnames = rnames.bind(cx).sexptype() != NILSXP;
    let mut elem_buf: Vec<u8> = Vec::with_capacity(256);
    let mut line_buf: Vec<u8> = Vec::with_capacity(512);

    if x.bind(cx).sexptype() == VECSXP {
        // Data frame
        cx.scope(|cx, s| {
            let mut cols: Vec<Root<'_>> = Vec::with_capacity(nc_u);
            let mut levels: Vec<Option<Root<'_>>> = Vec::with_capacity(nc_u);
            for j in 0..nc_u {
                let xj = s.root(cx, x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(j));
                if xj.bind(cx).len().unwrap_or(0) != nr_u {
                    return Err(
                        cx.error(&format!("corrupt data frame -- length of column {} does not match nrows", j + 1))
                    );
                }
                let lev = if robigo_rtbuiltins::attrib::inherits(xj.bind(cx), b"factor") {
                    robigo_rtbuiltins::attrib::get_value(xj.bind(cx), b"levels").map(|l| s.root(cx, l))
                } else {
                    None
                };
                cols.push(xj);
                levels.push(lev);
            }

            for i in 0..nr_u {
                if i % 1000 == 999 {
                    cx.check_user_interrupt()?;
                }
                line_buf.clear();
                if has_rnames {
                    encode_element2(cx, rnames, i as isize, quote_rn, qmethod, &sdec, &pp, &mut elem_buf)?;
                    line_buf.extend_from_slice(&elem_buf);
                    line_buf.extend_from_slice(&csep);
                }
                for j in 0..nc_u {
                    if j > 0 {
                        line_buf.extend_from_slice(&csep);
                    }
                    let is_na = is_na_elem(cx, cols[j].bind(cx), i);
                    if is_na {
                        line_buf.extend_from_slice(&cna);
                    } else if let Some(lev_r) = levels[j] {
                        let lev_idx: isize = match cols[j].bind(cx).view() {
                            View::Int(iv) => (iv.get(i) as isize) - 1,
                            View::Real(rv) => (rv.get(i) as isize) - 1,
                            _ => {
                                return Err(cx.error(&format!(
                                    "column {} claims to be a factor but does not have numeric codes",
                                    j + 1
                                )));
                            }
                        };
                        encode_element2(cx, lev_r, lev_idx, quote_col[j], qmethod, &sdec, &pp, &mut elem_buf)?;
                        line_buf.extend_from_slice(&elem_buf);
                    } else {
                        encode_element2(cx, cols[j], i as isize, quote_col[j], qmethod, &sdec, &pp, &mut elem_buf)?;
                        line_buf.extend_from_slice(&elem_buf);
                    }
                }
                line_buf.extend_from_slice(&ceol);
                robigo_rt::connections::c_vfprintf(cx, con, &line_buf)?;
            }
            Ok(())
        })
    } else {
        // Matrix
        let x_ref = x.bind(cx);
        if !robigo_rtbuiltins::util::is_vector_atomic(x_ref) {
            let t = robigo_rtbuiltins::util::sexptype2char(x_ref.sexptype());
            return Err(cx.error(&format!("unimplemented type '{t}' in 'write.table, matrix method'")));
        }
        if x_ref.len().unwrap_or(0) != nr_u.saturating_mul(nc_u) {
            return Err(cx.error("corrupt matrix -- dims do not match length"));
        }
        for i in 0..nr_u {
            if i % 1000 == 999 {
                cx.check_user_interrupt()?;
            }
            line_buf.clear();
            if has_rnames {
                encode_element2(cx, rnames, i as isize, quote_rn, qmethod, &sdec, &pp, &mut elem_buf)?;
                line_buf.extend_from_slice(&elem_buf);
                line_buf.extend_from_slice(&csep);
            }
            for j in 0..nc_u {
                if j > 0 {
                    line_buf.extend_from_slice(&csep);
                }
                let idx = i + j * nr_u;
                if is_na_elem(cx, x.bind(cx), idx) {
                    line_buf.extend_from_slice(&cna);
                } else {
                    encode_element2(cx, x, idx as isize, quote_col[j], qmethod, &sdec, &pp, &mut elem_buf)?;
                    line_buf.extend_from_slice(&elem_buf);
                }
            }
            line_buf.extend_from_slice(&ceol);
            robigo_rt::connections::c_vfprintf(cx, con, &line_buf)?;
        }
        Ok(())
    }
}
