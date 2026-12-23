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
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Lgl, Out, RResult, RSym, Ref, Root, View};
use std::collections::HashSet;
use std::ffi::{CString, c_int};

// R: src/library/utils/src/init.c:CallEntries (Unix)
static CALL_ENTRIES: &[BuiltinEntry] = &[
    BuiltinEntry { name: b"crc64", fun: crc64, num_args: 1 },
    BuiltinEntry { name: b"flushconsole", fun: flushconsole, num_args: 0 },
    BuiltinEntry { name: b"menu", fun: robigo_stdpkgs::utils_io::menu, num_args: 1 },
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
    BuiltinEntry { name: b"countfields", fun: robigo_stdpkgs::utils_io::countfields, num_args: 6 },
    BuiltinEntry { name: b"readtablehead", fun: robigo_stdpkgs::utils_io::readtablehead, num_args: 7 },
    BuiltinEntry { name: b"typeconvert", fun: robigo_stdpkgs::utils_io::typeconvert, num_args: 6 },
    BuiltinEntry { name: b"writetable", fun: robigo_stdpkgs::utils_io::writetable, num_args: 11 },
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

// ---- helpers -------------------------------------------------------------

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
// R: main/dounzip.c:Runzip, ziplist, zipunzip
#[cold]
fn unzip(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    use std::io::Read;

    if args.len() < 7 {
        return Err(cx.error("invalid arguments to 'unzip'"));
    }
    let zip_arg = args[0];
    if zip_arg.bind(cx).sexptype() != STRSXP || zip_arg.bind(cx).len().unwrap_or(0) != 1 {
        return Err(cx.error("invalid zip name argument"));
    }
    let zip_bytes = match zip_arg.bind(cx).as_vector::<Char<'_>>() {
        Some(v) => v.get(0).bytes().to_vec(),
        None => return Err(cx.error("invalid zip name argument")),
    };
    let zip_expanded = robigo_rt::connections::r_expand_file_name(cx, &zip_bytes)?;
    let zipname = String::from_utf8_lossy(&zip_expanded).into_owned();

    let files_arg = args[1];
    let nfiles = files_arg.bind(cx).len().unwrap_or(0);
    let mut wanted: Vec<String> = Vec::with_capacity(nfiles);
    if nfiles > 0 {
        if files_arg.bind(cx).sexptype() != STRSXP {
            return Err(cx.error("invalid 'files' argument"));
        }
        if let Some(v) = files_arg.bind(cx).as_vector::<Char<'_>>() {
            for i in 0..nfiles {
                wanted.push(String::from_utf8_lossy(v.get(i).bytes()).into_owned());
            }
        }
    }

    let exdir_arg = args[2];
    if exdir_arg.bind(cx).sexptype() != STRSXP || exdir_arg.bind(cx).len().unwrap_or(0) != 1 {
        return Err(cx.error("invalid 'exdir' argument"));
    }
    let exdir_bytes = match exdir_arg.bind(cx).as_vector::<Char<'_>>() {
        Some(v) => v.get(0).bytes().to_vec(),
        None => return Err(cx.error("invalid 'exdir' argument")),
    };
    let exdir_expanded = robigo_rt::connections::r_expand_file_name(cx, &exdir_bytes)?;
    let dest = String::from_utf8_lossy(&exdir_expanded).into_owned();
    if !robigo_inputs::exists(std::path::Path::new(&dest)) {
        return Err(cx.error("'exdir' does not exist"));
    }

    let as_lgl = |cx: &mut Cx, r: Root<'_>, name: &str| -> RResult<bool> {
        let v = robigo_rtbuiltins::util::as_logical(cx, r.bind(cx));
        if v == robigo_heap::NA_LOGICAL {
            return Err(cx.error(&format!("invalid '{name}' argument")));
        }
        Ok(v != 0)
    };
    let list = as_lgl(cx, args[3], "list")?;
    let overwrite = if list { false } else { as_lgl(cx, args[4], "overwrite")? };
    let junk = if list { false } else { as_lgl(cx, args[5], "junkpaths")? };
    let _set_time = if list { false } else { as_lgl(cx, args[6], "setTime")? };

    struct ZipEntry {
        name: String,
        method: u16,
        crc32: u32,
        comp_size: usize,
        uncomp_size: u64,
        local_offset: usize,
        dos_time: u16,
        dos_date: u16,
    }

    fn parse_zip(data: &[u8]) -> Option<Vec<ZipEntry>> {
        if data.len() < 22 {
            return None;
        }
        let search_start = data.len().saturating_sub(22 + 65535);
        let mut eocd = None;
        for pos in (search_start..=data.len() - 22).rev() {
            if &data[pos..pos + 4] == b"PK\x05\x06" {
                eocd = Some(pos);
                break;
            }
        }
        let eocd = eocd?;
        let nentries = u16::from_le_bytes([data[eocd + 10], data[eocd + 11]]) as usize;
        let cd_offset =
            u32::from_le_bytes([data[eocd + 16], data[eocd + 17], data[eocd + 18], data[eocd + 19]]) as usize;
        let mut cur = cd_offset;
        let mut entries = Vec::with_capacity(nentries);
        for _ in 0..nentries {
            let hdr_end = cur.checked_add(46)?;
            if hdr_end > data.len() || &data[cur..cur + 4] != b"PK\x01\x02" {
                return None;
            }
            let flags = u16::from_le_bytes([data[cur + 8], data[cur + 9]]);
            if flags & 1 != 0 {
                return None;
            }
            let method = u16::from_le_bytes([data[cur + 10], data[cur + 11]]);
            let dos_time = u16::from_le_bytes([data[cur + 12], data[cur + 13]]);
            let dos_date = u16::from_le_bytes([data[cur + 14], data[cur + 15]]);
            let crc32 = u32::from_le_bytes([data[cur + 16], data[cur + 17], data[cur + 18], data[cur + 19]]);
            let comp_size =
                u32::from_le_bytes([data[cur + 20], data[cur + 21], data[cur + 22], data[cur + 23]]) as usize;
            let uncomp_size =
                u32::from_le_bytes([data[cur + 24], data[cur + 25], data[cur + 26], data[cur + 27]]) as u64;
            let name_len = u16::from_le_bytes([data[cur + 28], data[cur + 29]]) as usize;
            let extra_len = u16::from_le_bytes([data[cur + 30], data[cur + 31]]) as usize;
            let comment_len = u16::from_le_bytes([data[cur + 32], data[cur + 33]]) as usize;
            let local_offset =
                u32::from_le_bytes([data[cur + 42], data[cur + 43], data[cur + 44], data[cur + 45]]) as usize;
            let name_end = hdr_end.checked_add(name_len)?;
            let next_cur = name_end.checked_add(extra_len)?.checked_add(comment_len)?;
            if next_cur > data.len() {
                return None;
            }
            let name = String::from_utf8_lossy(&data[hdr_end..name_end]).into_owned();
            entries.push(ZipEntry { name, method, crc32, comp_size, uncomp_size, local_offset, dos_time, dos_date });
            cur = next_cur;
        }
        Some(entries)
    }

    let raw_zip = robigo_inputs::read(std::path::Path::new(&zipname)).ok();
    let entries = raw_zip.as_deref().and_then(parse_zip);

    if list {
        let Some(entries) = entries else {
            return Err(cx.error(&format!("zip file '{zipname}' cannot be opened")));
        };
        return cx.build(out, |cx| {
            let n = entries.len();
            let mut names = cx.alloc_vector::<Char<'_>>(n)?;
            let mut lengths = cx.alloc_vector::<f64>(n)?;
            let mut dates = cx.alloc_vector::<Char<'_>>(n)?;
            for (i, e) in entries.iter().enumerate() {
                names.set(i, cx.mk_char(e.name.as_bytes(), Encoding::Native)?);
                lengths.as_mut_slice()[i] = e.uncomp_size as f64;
                let year = 1980 + ((e.dos_date >> 9) & 0x7f) as u32;
                let mon = ((e.dos_date >> 5) & 0x0f) as u32;
                let day = (e.dos_date & 0x1f) as u32;
                let hour = ((e.dos_time >> 11) & 0x1f) as u32;
                let min = ((e.dos_time >> 5) & 0x3f) as u32;
                let ds = format!("{year}-{mon:02}-{day:02} {hour:02}:{min:02}");
                dates.set(i, cx.mk_char(ds.as_bytes(), Encoding::Native)?);
            }
            let mut ans = cx.alloc_vector::<Ref<'_>>(3)?;
            ans.set(0, names.finish().into());
            ans.set(1, lengths.finish().into());
            ans.set(2, dates.finish().into());
            Ok(ans.finish().into())
        });
    }

    let mut extracted: Vec<String> = Vec::new();
    let mut rc: i32 = 0;
    if let (Some(data), Some(entries)) = (raw_zip.as_deref(), entries) {
        let to_extract: Vec<&ZipEntry> = if wanted.is_empty() {
            entries.iter().collect()
        } else {
            let mut matched = Vec::new();
            for w in &wanted {
                if let Some(e) = entries.iter().find(|e| e.name == *w) {
                    matched.push(e);
                } else {
                    rc = -100; // UNZ_END_OF_LIST_OF_FILE
                    break;
                }
            }
            matched
        };
        if rc == 0 {
            for e in to_extract {
                // Reject archive-controlled paths that would escape `dest` (Zip Slip).
                let entry_path = std::path::Path::new(&e.name);
                if entry_path.is_absolute()
                    || entry_path.components().any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    cx.warning(&format!("skipping unsafe zip entry '{}'", e.name))?;
                    continue;
                }
                if e.name.ends_with('/') {
                    if !junk {
                        let dir_path = std::path::Path::new(&dest).join(&e.name);
                        let _ = robigo_inputs::create_dir_all(&dir_path);
                    }
                    continue;
                }
                let lo = e.local_offset;
                let Some(lhdr_end) = lo.checked_add(30) else {
                    rc = -103; // UNZ_BADZIPFILE
                    break;
                };
                if lhdr_end > data.len() || &data[lo..lo + 4] != b"PK\x03\x04" {
                    rc = -103; // UNZ_BADZIPFILE
                    break;
                }
                let l_name_len = u16::from_le_bytes([data[lo + 26], data[lo + 27]]) as usize;
                let l_extra_len = u16::from_le_bytes([data[lo + 28], data[lo + 29]]) as usize;
                let Some(dstart) = lhdr_end.checked_add(l_name_len).and_then(|v| v.checked_add(l_extra_len)) else {
                    rc = -103;
                    break;
                };
                let Some(dend) = dstart.checked_add(e.comp_size) else {
                    rc = -103;
                    break;
                };
                if dend > data.len() {
                    rc = -103;
                    break;
                }
                let comp = &data[dstart..dend];
                let uncomp = match e.method {
                    0 => comp.to_vec(),
                    8 => {
                        let mut dec = flate2::read::DeflateDecoder::new(comp);
                        let cap = (e.uncomp_size as usize).min(comp.len().saturating_mul(1024));
                        let mut buf = Vec::with_capacity(cap);
                        if dec.read_to_end(&mut buf).is_err() {
                            rc = -103;
                            break;
                        }
                        buf
                    }
                    _ => {
                        rc = -103;
                        break;
                    }
                };
                let mut crc = flate2::Crc::new();
                crc.update(&uncomp);
                if crc.sum() != e.crc32 {
                    rc = -105; // UNZ_CRCERROR
                    break;
                }
                let rel = if junk {
                    std::path::Path::new(&e.name).file_name().and_then(|s| s.to_str()).unwrap_or(&e.name)
                } else {
                    e.name.as_str()
                };
                let out_path = if dest == "." { rel.to_owned() } else { format!("{dest}/{rel}") };
                if let Some(parent) = std::path::Path::new(&out_path).parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = robigo_inputs::create_dir_all(parent);
                }
                if !overwrite && robigo_inputs::exists(std::path::Path::new(&out_path)) {
                    cx.warning(&format!(" not overwriting file '{out_path}"))?;
                    continue;
                }
                if let Err(err) = robigo_inputs::write(std::path::Path::new(&out_path), &uncomp) {
                    return Err(
                        cx.error(&format!("cannot open file '{out_path}': {}", robigo_rtcore::clib::strerror(&err)))
                    );
                }
                extracted.push(out_path);
            }
        }
    } else {
        rc = 1;
    }

    if rc != 0 {
        let msg = match rc {
            -100 => "requested file not found in the zip file".to_owned(),
            -103 => "zip file is corrupt".to_owned(),
            -105 => "CRC error in zip file".to_owned(),
            -200 => "write error in extracting from zip file".to_owned(),
            _ => format!("error {rc} in extracting from zip file"),
        };
        cx.warning(&msg)?;
    }
    cx.build(out, |cx| {
        let mut names = cx.alloc_vector::<Char<'_>>(extracted.len())?;
        for (i, p) in extracted.iter().enumerate() {
            names.set(i, cx.mk_char(p.as_bytes(), Encoding::Native)?);
        }
        let names = names.finish();
        let mut ans = cx.alloc_copy(&[rc])?;
        let mut attrs = robigo_rtbuiltins::attrib::Attrs::new();
        attrs.install(robigo_rtbuiltins::attrib::Attr { tag: cx.install(b"extracted")?, value: names.into() });
        attrs.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}
#[cold]
fn rprof(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::prof::do_rprof(cx, args)?;
    out.set(cx, cx.nil());
    Ok(())
}
#[cold]
fn rprofmem(cx: &mut Cx, _call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::prof::do_rprofmem(cx, args)?;
    out.set(cx, cx.nil());
    Ok(())
}

// ---- history / GUI stubs (stubs.c) ---------------------------------------

// R: stubs.c:addhistory
#[cold]
fn addhistory(cx: &mut Cx, call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::history::do_addhistory(cx, call, args)?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: stubs.c:loadhistory
#[cold]
fn loadhistory(cx: &mut Cx, call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::history::do_loadhistory(cx, call, args)?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: stubs.c:savehistory
#[cold]
fn savehistory(cx: &mut Cx, call: Root<'_>, args: &[Root<'_>], _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    robigo_rt::history::do_savehistory(cx, call, args)?;
    out.set(cx, cx.nil());
    Ok(())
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
