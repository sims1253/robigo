//! serialize.c's persistent streams in the C API: the streams a package
//! makes (`R_InitOutPStream`, `R_InitInPStream`, the structs of
//! `Rinternals.h`) and `R_Serialize`/`R_Unserialize` over them, by
//! robigo-rt's serializer (`robigo_rt::serialize`) through the stream's
//! own callbacks and persistent-name hooks.
//!
//! GNU R's serializer writes and reads the stream as it walks, and a
//! stream's hook may write or read the stream itself: nanonext's hooks
//! write a custom object's bytes between the serializer's (`OutBytes` in
//! the hook) and read them back (`InBytes` in the hook). robigo-rt's
//! writer gives the stream every byte before each call of its hook
//! ([`robigo_rt::serialize::stream::NativeOut`]); its reader takes exactly
//! the bytes each read needs, so the hook's reads find the bytes after the
//! ones the reader has taken.

#![allow(unsafe_code)]

use crate::entry;
use crate::errors::not_yet;
use robigo_rt::serialize::Format;
use robigo_rt::serialize::stream::{NativeIn, NativeOut};
use robigo_rtcore::{Cx, Native6, Out, RResult, Ref, Ret6, Root, Sexp};
use std::ffi::{c_char, c_int, c_void};

type PHook = unsafe extern "C" fn(Sexp, Sexp) -> Sexp;

/// GNU R's `struct R_outpstream_st` (`Rinternals.h`).
#[repr(C)]
struct ROutPStreamSt {
    data: *mut c_void,
    kind: c_int,
    version: c_int,
    out_char: Option<unsafe extern "C" fn(*mut ROutPStreamSt, c_int)>,
    out_bytes: Option<unsafe extern "C" fn(*mut ROutPStreamSt, *mut c_void, c_int)>,
    out_persist_hook_func: Option<PHook>,
    out_persist_hook_data: Sexp,
}

/// `R_CODESET_MAX`.
const R_CODESET_MAX: usize = 63;

/// GNU R's `struct R_inpstream_st` (`Rinternals.h`).
#[repr(C)]
struct RInPStreamSt {
    data: *mut c_void,
    kind: c_int,
    in_char: Option<InCharFn>,
    in_bytes: Option<InBytesFn>,
    in_persist_hook_func: Option<PHook>,
    in_persist_hook_data: Sexp,
    native_encoding: [c_char; R_CODESET_MAX + 1],
    nat2nat_obj: *mut c_void,
    nat2utf8_obj: *mut c_void,
}

type InCharFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type InBytesFn = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int);

/// `R_pstream_format_t`: `R_pstream_any_format` (0), `ascii` (1),
/// `binary` (2), `xdr` (3), `asciihex` (4).
fn format(kind: c_int) -> Option<Format> {
    Some(match kind {
        0 => Format::Any,
        1 => Format::Ascii,
        2 => Format::Binary,
        3 => Format::Xdr,
        4 => Format::AsciiHex,
        _ => return None,
    })
}

/// `R_DefaultSerializeVersion()`: `R_DEFAULT_SERIALIZE_VERSION` if 2 or
/// 3, else 3.
// R: serialize.c:defaultSerializeVersion
fn default_version() -> c_int {
    std::env::var("R_DEFAULT_SERIALIZE_VERSION")
        .ok()
        .and_then(|s| s.parse::<c_int>().ok())
        .filter(|&v| v == 2 || v == 3)
        .unwrap_or(3)
}

/// `hook(x, data)`, a stream's persistent-name hook, to `out`.
fn call_hook(cx: &mut Cx, f: PHook, x: Root<'_>, data: Sexp, out: Out<'_>) -> RResult<()> {
    let a = [x.bind(cx).sexp().as_ptr() as usize, data.as_ptr() as usize, 0, 0, 0, 0];
    // SAFETY: `f` is `SEXP (*)(SEXP, SEXP)`; `x` is rooted, and `data` is
    // the stream's (`PersistHookData`, which C keeps alive, as for GNU R).
    let p = match unsafe { cx.call_native6(f as *const c_void, a, 0b11, Ret6::Word) }? {
        Native6::Word(p) => p,
        _ => unreachable!(),
    };
    // SAFETY: the hook returned a live SEXP of this isolate.
    let v = unsafe { Ref::from_sexp(Sexp::from_ptr(p as *mut u8), cx) };
    out.set(cx, v);
    Ok(())
}

/// The stream of `R_Serialize(s, stream)`.
struct COut(*mut ROutPStreamSt);

impl NativeOut for COut {
    // R: serialize.c:OutBytes callers, OutString (ascii: the final '\n' by OutChar)
    fn write(&mut self, cx: &mut Cx, bytes: &[u8]) -> RResult<()> {
        // SAFETY: the caller's stream, valid for the call.
        let (kind, out_char, out_bytes) = unsafe { ((*self.0).kind, (*self.0).out_char, (*self.0).out_bytes) };
        if matches!(kind, 1 | 4)
            && bytes == b"\n"
            && let Some(f) = out_char
        {
            // the one write GNU R makes by OutChar: a string's end (every
            // other write of a lone '\n' is part of a number's line)
            // SAFETY: `f` is `void (*)(R_outpstream_t, int)`.
            unsafe {
                cx.call_native6(f as *const c_void, [self.0 as usize, b'\n' as usize, 0, 0, 0, 0], 0, Ret6::Word)
            }?;
            return Ok(());
        }
        let Some(f) = out_bytes else {
            return Err(not_yet(cx, "R_Serialize to a stream without OutBytes"));
        };
        // (a write of no bytes is a call all the same: OutString's of "")
        let pieces: Vec<&[u8]> =
            if bytes.is_empty() { vec![bytes] } else { bytes.chunks(c_int::MAX as usize).collect() };
        for piece in pieces {
            let a = [self.0 as usize, piece.as_ptr() as usize, piece.len(), 0, 0, 0];
            // SAFETY: `f` is `void (*)(R_outpstream_t, void *, int)`; the
            // bytes are the writer's, valid for the call.
            unsafe { cx.call_native6(f as *const c_void, a, 0, Ret6::Word) }?;
        }
        Ok(())
    }

    fn has_hook(&self) -> bool {
        // SAFETY: the caller's stream.
        unsafe { (*self.0).out_persist_hook_func.is_some() }
    }

    // R: serialize.c:GetPersistentName
    fn persist(&mut self, cx: &mut Cx, x: Root<'_>, out: Out<'_>) -> RResult<()> {
        // SAFETY: the caller's stream.
        let (f, data) = unsafe { ((*self.0).out_persist_hook_func, (*self.0).out_persist_hook_data) };
        call_hook(cx, f.expect("a stream with a hook"), x, data, out)
    }
}

/// The stream of `R_Unserialize(stream)`.
struct CIn(*mut RInPStreamSt);

impl NativeIn for CIn {
    fn read(&mut self, cx: &mut Cx, buf: &mut [u8]) -> RResult<()> {
        // SAFETY: the caller's stream.
        let Some(f) = (unsafe { (*self.0).in_bytes }) else {
            // (GNU R reads the header by InBytes: it cannot read such a stream)
            return Err(not_yet(cx, "R_Unserialize from a stream without InBytes"));
        };
        for piece in buf.chunks_mut(c_int::MAX as usize) {
            let a = [self.0 as usize, piece.as_mut_ptr() as usize, piece.len(), 0, 0, 0];
            // SAFETY: `f` is `void (*)(R_inpstream_t, void *, int)`; `piece`
            // is ours to write.
            unsafe { cx.call_native6(f as *const c_void, a, 0, Ret6::Word) }?;
        }
        Ok(())
    }

    fn read_char(&mut self, cx: &mut Cx) -> RResult<Option<u8>> {
        // SAFETY: the caller's stream.
        let Some(f) = (unsafe { (*self.0).in_char }) else {
            return Err(not_yet(cx, "R_Unserialize of an ascii stream without InChar"));
        };
        // SAFETY: `f` is `int (*)(R_inpstream_t)`.
        let c = match unsafe { cx.call_native6(f as *const c_void, [self.0 as usize, 0, 0, 0, 0, 0], 0, Ret6::Word) }? {
            Native6::Word(w) => w as c_int,
            _ => unreachable!(),
        };
        // EOF, or the byte (`(char) c`)
        Ok((c != -1).then_some(c as u8))
    }

    fn set_format(&mut self, fmt: Format) {
        let kind = match fmt {
            Format::Any => 0,
            Format::Ascii => 1,
            Format::Binary => 2,
            Format::Xdr => 3,
            Format::AsciiHex => 4,
        };
        // SAFETY: the caller's stream.
        unsafe { (*self.0).kind = kind };
    }

    fn has_hook(&self) -> bool {
        // SAFETY: the caller's stream.
        unsafe { (*self.0).in_persist_hook_func.is_some() }
    }

    // R: serialize.c:PersistentRestore
    fn restore(&mut self, cx: &mut Cx, x: Root<'_>, out: Out<'_>) -> RResult<()> {
        // SAFETY: the caller's stream.
        let (f, data) = unsafe { ((*self.0).in_persist_hook_func, (*self.0).in_persist_hook_data) };
        call_hook(cx, f.expect("a stream with a hook"), x, data, out)
    }
}

entry! {
    /// `R_Serialize(object, stream)`.
    // R: serialize.c:R_Serialize, OutFormat
    [2] fn R_Serialize(object: Sexp, stream: *mut c_void) -> () => |cx, _s| {
        if stream.is_null() {
            return Err(cx.error("invalid output stream"));
        }
        let st = stream as *mut ROutPStreamSt;
        // SAFETY: `stream` is a caller-initialized `struct R_outpstream_st`.
        let (kind, version) = unsafe { ((*st).kind, (*st).version) };
        let Some(fmt) = format(kind) else {
            return Err(cx.error("unknown output format"));
        };
        let mut out = COut(st);
        robigo_rt::serialize::serialize_native(cx, object, fmt, version, &mut out)
    }

    /// `R_Unserialize(stream)`.
    // R: serialize.c:R_Unserialize, InFormat
    [1] fn R_Unserialize(stream: *mut c_void) -> Sexp => |cx, s| {
        if stream.is_null() {
            return Err(cx.error("invalid input stream"));
        }
        let st = stream as *mut RInPStreamSt;
        // SAFETY: `stream` is a caller-initialized `struct R_inpstream_st`.
        let kind = unsafe { (*st).kind };
        let mut io = CIn(st);
        let Some(fmt) = format(kind).filter(|&f| f != Format::AsciiHex) else {
            // InFormat: no header is of this type
            let mut b = [0u8; 2];
            io.read(cx, &mut b)?;
            if !matches!(b, [b'A' | b'B' | b'X', _] | [b'\n', b'A']) {
                return Err(cx.error("unknown input format"));
            }
            if b[0] == b'\n' {
                io.read(cx, &mut b[..1])?;
            }
            return Err(cx.error("input format does not match specified format"));
        };
        let o = s.out(cx);
        let r = o.root();
        robigo_rt::serialize::unserialize_native(cx, Box::new(io), fmt, o)?;
        Ok(r.bind(cx).sexp())
    }
}

/// `R_InitOutPStream(stream, data, type, version, outchar, outbytes, phook, pdata)`.
///
/// # Safety
/// `stream` must point to a writable `struct R_outpstream_st`.
// R: serialize.c:R_InitOutPStream
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_InitOutPStream(
    stream: *mut c_void,
    data: *mut c_void,
    kind: c_int,
    version: c_int,
    out_char: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
    out_bytes: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, c_int)>,
    phook: Option<PHook>,
    pdata: Sexp,
) {
    let ver = if version != 0 { version } else { default_version() };
    // SAFETY: the caller's contract; the callbacks' stream argument is
    // this struct (C's `R_outpstream_t`).
    unsafe {
        *(stream as *mut ROutPStreamSt) = ROutPStreamSt {
            data,
            kind,
            version: ver,
            out_char: std::mem::transmute::<
                Option<unsafe extern "C" fn(*mut c_void, c_int)>,
                Option<unsafe extern "C" fn(*mut ROutPStreamSt, c_int)>,
            >(out_char),
            out_bytes: std::mem::transmute::<
                Option<unsafe extern "C" fn(*mut c_void, *mut c_void, c_int)>,
                Option<unsafe extern "C" fn(*mut ROutPStreamSt, *mut c_void, c_int)>,
            >(out_bytes),
            out_persist_hook_func: phook,
            out_persist_hook_data: pdata,
        };
    }
}

/// `R_InitInPStream(stream, data, type, inchar, inbytes, phook, pdata)`.
///
/// # Safety
/// `stream` must point to a writable `struct R_inpstream_st`.
// R: serialize.c:R_InitInPStream
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_InitInPStream(
    stream: *mut c_void,
    data: *mut c_void,
    kind: c_int,
    in_char: Option<InCharFn>,
    in_bytes: Option<InBytesFn>,
    phook: Option<PHook>,
    pdata: Sexp,
) {
    // SAFETY: the caller's contract; the callbacks' stream argument is
    // this struct (C's `R_inpstream_t`).
    unsafe {
        let st = stream as *mut RInPStreamSt;
        (*st).data = data;
        (*st).kind = kind;
        (*st).in_char = in_char;
        (*st).in_bytes = in_bytes;
        (*st).in_persist_hook_func = phook;
        (*st).in_persist_hook_data = pdata;
        (*st).native_encoding[0] = 0;
        (*st).nat2nat_obj = std::ptr::null_mut();
        (*st).nat2utf8_obj = std::ptr::null_mut();
    }
}
