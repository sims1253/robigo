//! serialize.c (L1): GNU R's serialization, its ascii, binary and xdr
//! formats in versions 2 and 3 ([`stream`]), `WriteItem` ([`write`]) and
//! `ReadItem` ([`read`]) with the reference table, the persistent-name
//! hooks, byte code (`WriteBC`, `ReadBC`: the shared language cells as
//! `BCREPDEF`/`BCREPREF`, L1b over C1-BC's BCODESXP) and ALTREP's
//! serialized classes; `R_compile_pkgs`' compile of each closure as it
//! is written (`R_cmpfun1`: the compiler package's `tryCmpfun`), and of a
//! closure robigo-rt's JIT compiled, whose BODY GNU R's JIT has made that
//! byte code; and its builtins: `serialize`,
//! `serializeb`, `unserialize`, `serializeToConn`, `unserializeFromConn`,
//! `serializeInfoFromConn`, and the lazy-load database's
//! `lazyLoadDBinsertValue`, `lazyLoadDBfetch`, `lazyLoadDBflush` and
//! `getVarsFromFrame`.
//!
//! Not yet, and saying so when reached (AGENTS rule 6): a promise
//! robigo-rt's compiled code made, where GNU R's holds the argument's byte
//! code (MAKEPROM's, compiled with its closure: there is no BCODESXP of
//! GNU R's to write; one whose code is a BCODESXP is written as it is),
//! package ALTREP classes
//! (robigo-rtapi's; base's compact sequences are robigo-rt's own,
//! `robigo_rtcore::altrep::own`, written and read as GNU R writes them),
//! and native encodings other than
//! UTF-8, Latin-1 and ASCII.
#![allow(unsafe_code)]

mod inflate;
pub mod read;
pub mod stream;
pub mod write;

use crate::connections;
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Out, RResult, Ref, Root, View};
use stream::{InStream, OutStream};

pub mod saveload;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Any,
    Ascii,
    AsciiHex,
    Binary,
    Xdr,
}

// serialize.c's administrative types
pub(crate) const REFSXP: i32 = 255;
pub(crate) const NILVALUE_SXP: i32 = 254;
pub(crate) const GLOBALENV_SXP: i32 = 253;
pub(crate) const UNBOUNDVALUE_SXP: i32 = 252;
pub(crate) const MISSINGARG_SXP: i32 = 251;
pub(crate) const BASENAMESPACE_SXP: i32 = 250;
pub(crate) const NAMESPACESXP: i32 = 249;
pub(crate) const PACKAGESXP: i32 = 248;
pub(crate) const PERSISTSXP: i32 = 247;
pub(crate) const CLASSREFSXP: i32 = 246;
pub(crate) const GENERICREFSXP: i32 = 245;
pub(crate) const BCREPDEF: i32 = 244;
pub(crate) const BCREPREF: i32 = 243;
pub(crate) const EMPTYENV_SXP: i32 = 242;
pub(crate) const BASEENV_SXP: i32 = 241;
pub(crate) const ATTRLANGSXP: i32 = 240;
pub(crate) const ATTRLISTSXP: i32 = 239;
pub(crate) const ALTREP_SXP: i32 = 238;

pub(crate) const IS_OBJECT_BIT_MASK: i32 = 1 << 8;
pub(crate) const HAS_ATTR_BIT_MASK: i32 = 1 << 9;
pub(crate) const HAS_TAG_BIT_MASK: i32 = 1 << 10;
pub(crate) const MAX_PACKED_INDEX: i32 = i32::MAX >> 8;

pub(crate) const fn r_version(v: i32, p: i32, s: i32) -> i32 {
    v * 65536 + p * 256 + s
}

pub(crate) const R_VERSION: i32 = r_version(4, 6, 2);

pub(crate) fn native_encoding(cx: &Cx) -> &'static str {
    if cx.locale().utf8 { "UTF-8" } else { "ANSI_X3.4-1968" }
}

// R: serialize.c:defaultSerializeVersion
pub(crate) fn default_serialize_version() -> i32 {
    robigo_inputs::var("R_DEFAULT_SERIALIZE_VERSION")
        .ok()
        .map(|v| atoi(v.as_bytes()))
        .filter(|v| matches!(v, 2 | 3))
        .unwrap_or(3)
}

fn atoi(b: &[u8]) -> i32 {
    let s = std::str::from_utf8(b).unwrap_or("").trim_start();
    let end = s
        .char_indices()
        .take_while(|&(i, c)| c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+')))
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    s[..end].parse().unwrap_or(0)
}

fn special_env(cx: &Cx, s: Sexp) -> bool {
    s == cx.global_env().sexp() || s == cx.base_env().sexp() || s == cx.empty_env().sexp()
}

// R: serialize.c:SaveSpecialHook
fn save_special_hook(cx: &Cx, s: Sexp) -> Option<i32> {
    Some(if s == cx.nil().sexp() {
        NILVALUE_SXP
    } else if s == cx.empty_env().sexp() {
        EMPTYENV_SXP
    } else if s == cx.base_env().sexp() {
        BASEENV_SXP
    } else if s == cx.global_env().sexp() {
        GLOBALENV_SXP
    } else if s == cx.unbound().sexp() {
        UNBOUNDVALUE_SXP
    } else if s == cx.missing_arg().sexp() {
        MISSINGARG_SXP
    } else if s == cx.base_namespace().sexp() {
        BASENAMESPACE_SXP
    } else {
        return None;
    })
}

use crate::ns::{is_namespace_env, is_package_env, name_attr, namespace_spec};

/// # Safety
/// `s` is a live namespace environment (not base's).
unsafe fn namespace_env_spec(cx: &Cx, s: Sexp) -> Sexp {
    namespace_spec(cx, s).expect("robigo: not a namespace environment")
}

/// # Safety
/// `s` is a live package environment.
// R: envir.c:R_PackageEnvName
unsafe fn package_env_name(cx: &Cx, s: Sexp) -> Sexp {
    name_attr(cx, s).expect("robigo: not a package environment")
}

/// The connection stream's read: exactly `buf.len()` bytes (`InBytesConn`),
/// so `Ok(())` is a full fill of `buf` (a short read or a gzip stream's -1
/// is an `Err`). What a gzip stream's reader warns or prints is collected
/// into `held` ([`connections::Held`]) instead of being given to R here.
pub(crate) fn conn_read_raw(cx: &Cx, n: i32, buf: &mut [u8], held: &mut Vec<connections::Held>) -> Result<(), String> {
    connections::read_raw(cx, n, buf, held)
}

pub(crate) fn conn_read_raw_buffered(
    cx: &Cx,
    n: i32,
    need: usize,
    dst: &mut Vec<u8>,
    held: &mut Vec<connections::Held>,
) -> Result<usize, String> {
    connections::read_raw_buffered(cx, n, need, dst, held)
}

pub(crate) fn conn_unread_gz(cx: &Cx, n: i32, count: usize) {
    connections::unread_gz(cx, n, count)
}

pub(crate) fn conn_raise_pending(cx: &mut Cx, n: i32, held: Vec<connections::Held>) -> RResult<()> {
    connections::raise_pending(cx, n, held)
}

// ---- argument helpers ---------------------------------------------------------

fn version_arg(cx: &mut Cx, v: Root<'_>) -> RResult<i32> {
    let version = if v.bind(cx).sexptype() == NILSXP {
        default_serialize_version()
    } else {
        robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, v)?
    };
    if version == i32::MIN || version <= 0 {
        return Err(cx.error("bad version value"));
    }
    Ok(version)
}

fn hook_arg<'s>(cx: &Cx, f: Root<'s>) -> Option<Root<'s>> {
    (f.bind(cx).sexptype() != NILSXP).then_some(f)
}

fn raw_vector(cx: &mut Cx, bytes: &[u8], out: Out<'_>) -> RResult<()> {
    cx.build(out, |cx| Ok(cx.alloc_copy(bytes)?.finish().into()))
}

// R: serialize.c:R_InitConnOutPStream, CheckOutConn
pub(super) fn serialize_to_conn(
    cx: &mut Cx,
    n: i32,
    object: Root<'_>,
    fmt: Format,
    version: i32,
    hook: Option<Root<'_>>,
) -> RResult<()> {
    let f = connections::flags(cx, n)?;
    if !f.isopen {
        return Err(cx.error("connection is not open"));
    }
    if !f.canwrite {
        return Err(cx.error("cannot write to this connection"));
    }
    if f.text && !matches!(fmt, Format::Ascii | Format::AsciiHex) {
        return Err(cx.error("only ascii format can be written to text mode connections"));
    }
    if !matches!(version, 2 | 3) && fmt != Format::Any {
        // R_Serialize streams: OutFormat's line is written, then the
        // version refused, before any item (or effect point). An error
        // later in the walk leaves nothing written here, where GNU R has
        // written the items before it: robigo-rt's writer works in memory
        // and may start its walk over, so it has no prefix to give.
        let line: &[u8] = match fmt {
            Format::Ascii | Format::AsciiHex => b"A\n",
            Format::Binary => b"B\n",
            Format::Xdr | Format::Any => b"X\n",
        };
        write_conn(cx, n, f.text, line)?;
        return Err(cx.error(&format!("version {version} not supported")));
    }
    let bytes = write::serialize(cx, object, OutStream::new(fmt, version), hook)?;
    write_conn(cx, n, f.text, &bytes)
}

// R: serialize.c:OutCharConn, OutBytesConn
fn write_conn(cx: &mut Cx, n: i32, text: bool, buf: &[u8]) -> RResult<()> {
    if text {
        connections::printf_write(cx, n, buf)
    } else {
        connections::write_all(cx, n, buf, "error writing to connection")
    }
}

// R: serialize.c:R_InitConnInPStream, CheckInConn
fn conn_in_stream(cx: &mut Cx, n: i32) -> RResult<InStream> {
    let f = connections::flags(cx, n)?;
    if !f.isopen {
        return Err(cx.error("connection is not open"));
    }
    if !f.canread {
        return Err(cx.error("cannot read from this connection"));
    }
    let mut s = InStream::conn(n, f.text);
    if f.text {
        s.fmt = Format::Ascii;
    }
    Ok(s)
}

// ---- the builtins -------------------------------------------------------------

/// `serialize(object, connection, type, version, hook)` (CODE 0),
/// `serializeb(...)` (1) and `unserialize(connection, hook)` (2).
// R: serialize.c:do_serialize, R_serialize, R_serializeb, R_unserialize
pub fn do_serialize<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let name = ["serialize", "serializeb", "unserialize"][CODE as usize];
    crate::prims::check_arity(cx, call, args.len(), name, if CODE == 2 { 2 } else { 5 }, true)?;
    if CODE == 2 {
        let icon = args.root(0);
        let hook = hook_arg(cx, args.root(1));
        let v = cx.scope(|cx, s| {
            let o = s.out(cx);
            let r = o.root();
            unserialize_from(cx, icon, hook, o)?;
            Ok::<_, robigo_rtcore::RError>(r.bind(cx).sexp())
        })?;
        // SAFETY: the result was rooted until the scope ended, and nothing
        // has run since.
        let v = unsafe { Ref::from_sexp(v, cx) };
        if v.sexptype() == PROMSXP {
            return Err(cx.error("cannot return a promise (PROMSXP) object"));
        }
        out.set(cx, v);
        return Ok(());
    }
    let (object, icon, ty, ver) = (args.root(0), args.root(1), args.root(2), args.root(3));
    let hook = hook_arg(cx, args.root(4));
    if CODE == 1 {
        let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, icon)?;
        connections::with_conn(cx, n, |_| ())?;
        let version = version_arg(cx, ver)?;
        let xdr = robigo_rtbuiltins::util::as_logical(cx, ty.bind(cx));
        let fmt = if xdr != 0 { Format::Xdr } else { Format::Binary };
        let bytes = write::serialize(cx, object, OutStream::new(fmt, version), hook)?;
        // (OutBytesBB's buffer of BCONBUFSIZ, written in pieces)
        for chunk in bytes.chunks(4096) {
            connections::write_all(cx, n, chunk, "error writing to connection")?;
        }
        out.set(cx, cx.nil());
        return Ok(());
    }
    let version = version_arg(cx, ver)?;
    let asc = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, ty)?;
    let fmt = match asc {
        1 => Format::Ascii,
        2 => Format::AsciiHex,
        3 => Format::Binary,
        _ => Format::Xdr,
    };
    if icon.bind(cx).sexptype() == NILSXP {
        let bytes = write::serialize(cx, object, OutStream::new(fmt, version), hook)?;
        if bytes.len() > isize::MAX as usize {
            return Err(cx.error("serialization is too large to store in a raw vector"));
        }
        return raw_vector(cx, &bytes, out);
    }
    let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, icon)?;
    serialize_to_conn(cx, n, object, fmt, version, hook)?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: serialize.c:R_unserialize
fn unserialize_from(cx: &mut Cx, icon: Root<'_>, hook: Option<Root<'_>>, out: Out<'_>) -> RResult<()> {
    let r = icon.bind(cx);
    match r.view() {
        View::Str(v) if !v.is_empty() => Err(cx.error("character vectors are no longer accepted by unserialize()")),
        View::Raw(v) => {
            let data = v.as_slice().map(|s| s.to_vec());
            let Some(data) = data else {
                return Err(cx.error("robigo: unserializing a package ALTREP raw vector is not implemented yet"));
            };
            read::unserialize(cx, InStream::memory(data), hook, out)
        }
        _ => {
            let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, icon)?;
            connections::with_conn(cx, n, |_| ())?;
            let s = conn_in_stream(cx, n)?;
            read::unserialize(cx, s, hook, out)
        }
    }
}

// R: serialize.c:do_serializeToConn
pub fn do_serialize_to_conn(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "serializeToConn", 5, true)?;
    let object = args.root(0);
    let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(1))?;
    connections::with_conn(cx, n, |_| ())?;
    let ascii = {
        let v = robigo_rtbuiltins::util::as_logical_n(cx, args.get(cx, 2));
        // asRbool(x, call): NA is kept (the next line's asciihex)
        if robigo_rtbuiltins::util::is_vector_atomic(args.get(cx, 2)) && v.1 > 1 {
            let msg = format!("'length = {}' in coercion to 'logical(1)'", v.1);
            return Err(cx.error_call(Some(call), &msg));
        }
        v.0
    };
    let fmt = if ascii == i32::MIN {
        Format::AsciiHex
    } else if ascii != 0 {
        Format::Ascii
    } else {
        Format::Xdr
    };
    let ver = args.root(3);
    let version = if ver.bind(cx).sexptype() == NILSXP {
        default_serialize_version()
    } else {
        robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, ver)?
    };
    if version == i32::MIN || version <= 0 {
        return Err(cx.error("bad version value"));
    }
    if version < 2 {
        return Err(cx.error(&format!("cannot save to connections in version {version} format")));
    }
    let hook = hook_arg(cx, args.root(4));
    let wasopen = connections::flags(cx, n)?.isopen;
    if !wasopen && !connections::open_with_mode(cx, n, if ascii != 0 { "w" } else { "wb" })? {
        return Err(cx.error("cannot open the connection"));
    }
    let r = (|| {
        let f = connections::flags(cx, n)?;
        if ascii == 0 && f.text {
            return Err(cx.error("binary-mode connection required for ascii=false"));
        }
        if !f.canwrite {
            return Err(cx.error("connection not open for writing"));
        }
        serialize_to_conn(cx, n, object, fmt, version, hook)
    })();
    if !wasopen {
        connections::close_only(cx, n)?;
    }
    r?;
    out.set(cx, cx.nil());
    Ok(())
}

/// `unserializeFromConn(conn, hook)` (CODE 0, readRDS's) and
/// `serializeInfoFromConn(conn)` (1).
// R: serialize.c:do_unserializeFromConn
pub fn do_unserialize_from_conn<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let name = ["unserializeFromConn", "serializeInfoFromConn"][CODE as usize];
    crate::prims::check_arity(cx, call, args.len(), name, if CODE == 0 { 2 } else { 1 }, true)?;
    let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(0))?;
    connections::with_conn(cx, n, |_| ())?;
    let wasopen = connections::flags(cx, n)?.isopen;
    if !wasopen && !connections::open_with_mode(cx, n, "rb")? {
        return Err(cx.error("cannot open the connection"));
    }
    let hook = if CODE == 0 { hook_arg(cx, args.root(1)) } else { None };
    let r = cx.scope(|cx, s| {
        if !connections::flags(cx, n)?.canread {
            return Err(cx.error("connection not open for reading"));
        }
        let st = conn_in_stream(cx, n)?;
        let o = s.out(cx);
        let r = o.root();
        if CODE == 0 {
            read::unserialize(cx, st, hook, o)?;
        } else {
            read::serialize_info(cx, st, o)?;
        }
        Ok(r.bind(cx).sexp())
    });
    if !wasopen {
        connections::close_only(cx, n)?;
    }
    let v = r?;
    // SAFETY: rooted until the scope ended; closing a connection runs no R
    // code and does not collect.
    let v = unsafe { Ref::from_sexp(v, cx) };
    if v.sexptype() == PROMSXP {
        return Err(cx.error("cannot return a promise (PROMSXP) object"));
    }
    out.set(cx, v);
    Ok(())
}

// ---- lazy-load databases ------------------------------------------------------

/// The `.rdb` files read whole (serialize.c's `names`/`ptr` cache: up to
/// 100 files under 10 MB, kept until `lazyLoadDBflush`).
#[derive(Default)]
pub struct RdbCache {
    files: std::cell::RefCell<Vec<Option<(Vec<u8>, Vec<u8>)>>>,
}
robigo_rtcore::impl_rebuilt_ext!(RdbCache);

const NC: usize = 100;
const LEN_LIMIT: u64 = 10 * 1048576;

fn proper_file(cx: &mut Cx, file: Root<'_>) -> RResult<Vec<u8>> {
    let c = match file.bind(cx).view() {
        View::Str(v) if !v.is_empty() => Some(v.get(0)),
        _ => None,
    };
    let Some(c) = c else { return Err(cx.error("not a proper file name")) };
    let b = robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
        .map(|b| b.into_owned())
        .unwrap_or_else(|_| c.bytes().to_vec());
    Ok(b)
}

fn rdb_cache(cx: &Cx) -> &RdbCache {
    cx.ext::<RdbCache>().expect("robigo: the lazy-load cache is not installed (robigo_rt::install)")
}

// R: serialize.c:readRawFromFile
fn read_raw_from_file(cx: &mut Cx, file: Root<'_>, key: Root<'_>) -> RResult<Vec<u8>> {
    let cfile = proper_file(cx, file)?;
    let k = key.bind(cx);
    let (offset, len) = match k.view() {
        View::Int(v) if v.len() == 2 => (v.get(0), v.get(1)),
        _ => return Err(cx.error("bad offset/length argument")),
    };
    if len < 0 {
        return Err(cx.error("negative length vectors are not allowed"));
    }
    read_raw(cx, &cfile, offset as i64, len as usize).map_err(|m| cx.error(&m))
}

fn read_raw(cx: &Cx, cfile: &[u8], offset: i64, len: usize) -> Result<Vec<u8>, String> {
    let shown = String::from_utf8_lossy(cfile).into_owned();
    let path = robigo_rtcore::clib::path_from_bytes(cfile);
    let cached = {
        let c = rdb_cache(cx).files.borrow();
        c.iter().flatten().find(|(n, _)| n == cfile).map(|(_, d)| slice_at(d, offset, len))
    };
    if let Some(v) = cached {
        return v.ok_or_else(|| format!("read failed on {shown}"));
    }
    let vacant = {
        let c = rdb_cache(cx).files.borrow();
        c.iter().position(|e| e.is_none()).or(if c.len() < NC { Some(c.len()) } else { None })
    };
    let mut f =
        robigo_inputs::open(&path).map_err(|e| format!("cannot open file '{shown}': {}", connections::strerror(&e)))?;
    use std::io::{Read, Seek, SeekFrom};
    let filelen = f.seek(SeekFrom::End(0)).map_err(|_| format!("seek failed on {shown}"))?;
    if let Some(i) = vacant
        && filelen < LEN_LIMIT
    {
        f.seek(SeekFrom::Start(0)).map_err(|_| format!("seek failed on {shown}"))?;
        let mut data = Vec::with_capacity(filelen as usize);
        f.read_to_end(&mut data).map_err(|_| format!("read failed on {shown}"))?;
        if data.len() as u64 != filelen {
            return Err(format!("read failed on {shown}"));
        }
        let v = slice_at(&data, offset, len);
        {
            let mut c = rdb_cache(cx).files.borrow_mut();
            if i == c.len() {
                c.push(None);
            }
            c[i] = Some((cfile.to_vec(), data));
        }
        return v.ok_or_else(|| format!("read failed on {shown}"));
    }
    f.seek(SeekFrom::Start(offset.max(0) as u64)).map_err(|_| format!("seek failed on {shown}"))?;
    let mut v = vec![0; len];
    let mut got = 0;
    while got < len {
        match f.read(&mut v[got..]) {
            Ok(0) => break,
            Ok(k) => got += k,
            Err(_) => break,
        }
    }
    if got != len {
        return Err(format!("read failed on {shown}"));
    }
    Ok(v)
}

fn slice_at(d: &[u8], offset: i64, len: usize) -> Option<Vec<u8>> {
    let o = usize::try_from(offset).ok()?;
    d.get(o..o.checked_add(len)?).map(|s| s.to_vec())
}

/// The lazy-load databases' decompressor, reused from record to record
/// ([`decompress1`]). GNU R keeps one in a function-local `static`; ours is
/// the isolate's (a layer state of its own, not an `RtState` field, whose
/// layout the VM reads), as all mutable runtime state is (g3.md §11):
/// isolates run on threads of their own, and a libdeflate decompressor
/// serves one call at a time. A `Cell` taken for the call and put back
/// after it: no use can overlap another, since between the take and the
/// put-back only libdeflate runs (no R code, no allocation of R objects, no
/// safepoint; the warning comes after the put-back). Were one to nest, it
/// would find the cell empty and make its own decompressor; no borrow can
/// panic.
struct RdbInflater(std::cell::Cell<Option<inflate::Decompressor>>);
robigo_rtcore::impl_rebuilt_ext!(RdbInflater);

/// `R_decompress1(in, &err)`: a 4-byte big-endian length, then a zlib
/// stream, decompressed by libdeflate as GNU R's build does
/// ([`inflate::Decompressor`]): its result codes in the warning, and the
/// stream's own length when it is shorter than the header says.
// R: connections.c:R_decompress1 (HAVE_LIBDEFLATE)
fn decompress1(cx: &mut Cx, data: &[u8]) -> RResult<Option<Vec<u8>>> {
    match inflate1(cx, data) {
        Ok(v) => Ok(Some(v)),
        Err(Inflate::Warning(code)) => {
            cx.warning(&format!("internal error {code} in R_decompress1 with libdeflate"))?;
            Ok(None)
        }
        Err(Inflate::NoDecompressor) => Err(cx.error("allocation error in R_decompress1 with libdeflate")),
    }
}

enum Inflate {
    Warning(i32),
    NoDecompressor,
}

fn inflate1(cx: &mut Cx, data: &[u8]) -> Result<Vec<u8>, Inflate> {
    if data.len() < 4 {
        return Err(Inflate::Warning(1));
    }
    let outlen = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    if cx.ext::<RdbInflater>().is_none() {
        cx.set_ext(RdbInflater(std::cell::Cell::new(None)));
    }
    let d = cx.ext::<RdbInflater>().and_then(|c| c.0.take()).or_else(inflate::Decompressor::new);
    let Some(mut d) = d else {
        return Err(Inflate::NoDecompressor);
    };
    // libdeflate_zlib_decompress(d, p + 4, inlen - 4, buf, outlen,
    // &actual_out): `actual_out` bytes, fewer than the header's when the
    // stream is short (a success, as in GNU R)
    let mut buf = vec![0u8; outlen];
    let r = d.zlib_decompress(&data[4..], &mut buf);
    if let Some(c) = cx.ext::<RdbInflater>() {
        c.0.set(Some(d));
    }
    match r {
        Ok(n) => {
            buf.truncate(n);
            Ok(buf)
        }
        Err(code) => Err(Inflate::Warning(code)),
    }
}

// R: connections.c:R_compress1
fn compress1(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut c = flate2::Compress::new(flate2::Compression::new(6), true);
    let mut buf = Vec::with_capacity(data.len() + data.len() / 1000 + 64);
    loop {
        let st = c.compress_vec(&data[c.total_in() as usize..], &mut buf, flate2::FlushCompress::Finish);
        match st {
            Ok(flate2::Status::StreamEnd) => break,
            Ok(_) => buf.reserve(buf.capacity().max(4096)),
            Err(_) => unreachable!("robigo: deflate of a buffer failed"),
        }
    }
    out.extend_from_slice(&buf);
    out
}

fn bz_error_code(err: bzip2::Error) -> i32 {
    match err {
        bzip2::Error::Sequence => -1,  // BZ_SEQUENCE_ERROR
        bzip2::Error::Param => -2,     // BZ_PARAM_ERROR
        bzip2::Error::Data => -4,      // BZ_DATA_ERROR
        bzip2::Error::DataMagic => -5, // BZ_DATA_ERROR_MAGIC
    }
}

/// Raw bzip2 buffer compression mirroring `BZ2_bzBuffToBuffCompress(..., 9, 0, 0)`.
fn bz_compress_buf(data: &[u8]) -> Result<Vec<u8>, i32> {
    use bzip2::{Action, Compress, Compression, Status};
    let cap = data.len().saturating_add(data.len() / 100).saturating_add(600);
    let mut strm = Compress::new(Compression::new(9), 0);
    let mut buf = vec![0u8; cap];
    loop {
        let in0 = strm.total_in() as usize;
        let out0 = strm.total_out() as usize;
        match strm.compress(&data[in0..], &mut buf[out0..], Action::Finish) {
            Ok(Status::StreamEnd) => {
                buf.truncate(strm.total_out() as usize);
                return Ok(buf);
            }
            Ok(Status::Ok | Status::RunOk | Status::FinishOk) => {
                let in1 = strm.total_in() as usize;
                let out1 = strm.total_out() as usize;
                if in1 == in0 && out1 == out0 {
                    return Err(-8); // BZ_OUTBUFF_FULL
                }
            }
            Ok(Status::FlushOk) => return Err(-1),   // BZ_SEQUENCE_ERROR
            Ok(Status::MemNeeded) => return Err(-3), // BZ_MEM_ERROR
            Err(e) => return Err(bz_error_code(e)),
        }
    }
}

/// Raw bzip2 buffer decompression mirroring `BZ2_bzBuffToBuffDecompress(..., 0, 0)`.
fn bz_decompress_buf(src: &[u8], outlen: usize) -> Result<Vec<u8>, i32> {
    use bzip2::{Decompress, Status};
    let mut strm = Decompress::new(false);
    let mut out = vec![0u8; outlen];
    loop {
        let in0 = strm.total_in() as usize;
        let out0 = strm.total_out() as usize;
        match strm.decompress(&src[in0..], &mut out[out0..]) {
            Ok(Status::StreamEnd) => {
                out.truncate(strm.total_out() as usize);
                return Ok(out);
            }
            Ok(Status::Ok) => {
                let in1 = strm.total_in() as usize;
                let out1 = strm.total_out() as usize;
                if in1 == in0 && out1 == out0 {
                    return Err(if out1 == outlen {
                        -8 // BZ_OUTBUFF_FULL
                    } else {
                        -7 // BZ_UNEXPECTED_EOF
                    });
                }
            }
            Ok(Status::MemNeeded) => return Err(-3), // BZ_MEM_ERROR
            Ok(_) => return Err(-1),                 // BZ_SEQUENCE_ERROR
            Err(e) => return Err(bz_error_code(e)),
        }
    }
}

/// `R_compress2(in)` (bzip2 level 9): 4-byte BE length, type byte `'2'`
/// (or `'0'` uncompressed if compressed length exceeds `inlen`), then payload.
// R: connections.c:R_compress2
fn compress2_bytes(data: &[u8]) -> Result<Vec<u8>, i32> {
    let inlen = data.len();
    let compressed = bz_compress_buf(data)?;
    if compressed.len() > inlen {
        let mut out = Vec::with_capacity(5 + inlen);
        out.extend_from_slice(&(inlen as u32).to_be_bytes());
        out.push(b'0');
        out.extend_from_slice(data);
        Ok(out)
    } else {
        let mut out = Vec::with_capacity(5 + compressed.len());
        out.extend_from_slice(&(inlen as u32).to_be_bytes());
        out.push(b'2');
        out.extend_from_slice(&compressed);
        Ok(out)
    }
}

// R: connections.c:R_compress2
fn compress2(cx: &mut Cx, data: &[u8]) -> RResult<Vec<u8>> {
    compress2_bytes(data).map_err(|code| cx.error(&format!("internal error {code} in R_compress2")))
}

/// Raw zlib buffer decompression mirroring `zlib`'s `uncompress()` as used by
/// `R_decompress2` and `R_decompress3`'s type `'1'` branches (returning zlib's
/// `ReturnCode` values, e.g. `Z_DATA_ERROR = -3`, `Z_BUF_ERROR = -5`).
fn uncompress1_zlib(src: &[u8], outlen: usize) -> Result<Vec<u8>, i32> {
    let mut out = vec![0u8; outlen];
    let (decoded, rc) = zlib_rs::decompress_slice(&mut out, src, zlib_rs::InflateConfig::default());
    if rc == zlib_rs::ReturnCode::Ok {
        let len = decoded.len();
        out.truncate(len);
        Ok(out)
    } else {
        Err(rc as i32)
    }
}

/// `R_decompress2(in, &err)`: decode 4-byte BE length + type byte (`'2'`
/// bzip2, `'1'` zlib, `'0'` uncompressed).
// R: connections.c:R_decompress2
fn decompress2(cx: &mut Cx, data: &[u8]) -> RResult<Option<Vec<u8>>> {
    if data.len() < 5 {
        return Ok(None);
    }
    let outlen = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    match data[4] {
        b'2' => match bz_decompress_buf(&data[5..], outlen) {
            Ok(buf) => Ok(Some(buf)),
            Err(code) => {
                cx.warning(&format!("internal error {code} in R_decompress2"))?;
                Ok(None)
            }
        },
        b'1' => match uncompress1_zlib(&data[5..], outlen) {
            Ok(buf) => Ok(Some(buf)),
            Err(code) => {
                cx.warning(&format!("internal error {code} in R_decompress1"))?;
                Ok(None)
            }
        },
        b'0' => Ok(data[5..].get(..outlen).map(<[u8]>::to_vec)),
        _ => {
            cx.warning("unknown type in R_decompress2")?;
            Ok(None)
        }
    }
}

/// `R_compress3(in)` (raw LZMA2, preset 6): 4-byte BE length, type byte `'Z'`
/// (or `'0'` uncompressed if expansion exceeds `inlen + 5`), then payload.
// R: connections.c:R_compress3
fn compress3(data: &[u8]) -> Vec<u8> {
    use liblzma::stream::{Action, Filters, LzmaOptions, Status, Stream};
    let mut out = Vec::with_capacity(data.len() + 5);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let encoded = (|| {
        let opts = LzmaOptions::new_preset(6).ok()?;
        let mut filters = Filters::new();
        filters.lzma2(&opts);
        let mut strm = Stream::new_raw_encoder(&filters).ok()?;
        let mut buf = vec![0u8; data.len() + 5];
        match strm.process(data, &mut buf, Action::Finish) {
            Ok(Status::StreamEnd) if strm.total_in() as usize == data.len() => {
                buf.truncate(strm.total_out() as usize);
                Some(buf)
            }
            _ => None,
        }
    })();
    match encoded {
        Some(buf) => {
            out.push(b'Z');
            out.extend_from_slice(&buf);
        }
        None => {
            out.push(b'0');
            out.extend_from_slice(data);
        }
    }
    out
}

/// `R_decompress3(in, &err)`: decode 4-byte BE length + type byte (`'Z'` raw
/// LZMA2, `'1'` zlib, `'0'` uncompressed).
// R: connections.c:R_decompress3
fn decompress3(cx: &mut Cx, data: &[u8]) -> RResult<Option<Vec<u8>>> {
    if data.len() < 5 {
        return Ok(None);
    }
    let outlen = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    match data[4] {
        b'Z' => {
            use liblzma::stream::{Action, Filters, LzmaOptions, Status, Stream};
            let Ok(opts) = LzmaOptions::new_preset(6) else { return Ok(None) };
            let mut filters = Filters::new();
            filters.lzma2(&opts);
            let Ok(mut strm) = Stream::new_raw_decoder(&filters) else { return Ok(None) };
            let mut out = vec![0u8; outlen];
            match strm.process(&data[5..], &mut out, Action::Finish) {
                Ok(Status::StreamEnd | Status::Ok) => Ok(Some(out)),
                _ => Ok(None),
            }
        }
        b'1' => match uncompress1_zlib(&data[5..], outlen) {
            Ok(buf) => Ok(Some(buf)),
            Err(code) => {
                cx.warning(&format!("internal error {code} in R_decompress1"))?;
                Ok(None)
            }
        },
        b'2' => match bz_decompress_buf(&data[5..], outlen) {
            Ok(buf) => Ok(Some(buf)),
            Err(code) => {
                cx.warning(&format!("internal error {code} in R_decompress2"))?;
                Ok(None)
            }
        },
        b'0' => Ok(data[5..].get(..outlen).map(<[u8]>::to_vec)),
        _ => {
            cx.warning("unknown type in R_decompress3")?;
            Ok(None)
        }
    }
}

// R: serialize.c:do_lazyLoadDBfetch
pub fn do_lazyload_dbfetch(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let probe_start = crate::g6probe::fetch_start(cx);
    crate::prims::check_arity(cx, call, args.len(), "lazyLoadDBfetch", 4, false)?;
    let (key, file) = (args.root(0), args.root(1));
    let compressed = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(2))?;
    let hook = hook_arg(cx, args.root(3));
    let raw = read_raw_from_file(cx, file, key)?;
    let raw_len = raw.len();
    // the translation cache's key: the record of one of the tree's own
    // databases, by its offset, with a checksum of its bytes as stored (they
    // determine what it decompresses to, and are a third the size)
    let off = record_offset(cx, key);
    let tkey = off.and_then(|off| match file.bind(cx).view() {
        View::Str(f) if f.len() == 1 => crate::tcache::record_key(cx, f.get(0).bytes(), off, &raw),
        _ => None,
    });
    let data = match compressed {
        0 => Some(raw),
        2 => decompress2(cx, &raw)?,
        3 => decompress3(cx, &raw)?,
        _ => decompress1(cx, &raw)?,
    };
    let Some(data) = data else {
        let c = match file.bind(cx).view() {
            View::Str(v) => v.get(0).bytes().to_vec(),
            _ => Vec::new(),
        };
        let shown = String::from_utf8_lossy(&c).into_owned();
        return Err(cx.error(&format!("lazy-load database '{shown}' is corrupt")));
    };
    // (the routing witness's provenance: base's and the compiler's code as
    // fetched from their databases, crate::witness::installed_fetch; and a
    // handler table the routing watches from its fetch on,
    // crate::purity::watch_fetched). A fetch whose record is no watched
    // table's (any but cmp.R's own first reads of the three) costs one
    // compare per record left, and no look-up of its package. (`off`, the
    // record's offset, is the translation cache key's, read above.)
    let watched = off.is_some_and(|o| crate::prims::state(cx).watched_fetches.borrow().iter().any(|&(w, _)| w == o));
    let pkg: Option<Vec<u8>> = if watched || crate::witness::enabled(cx) {
        match file.bind(cx).view() {
            View::Str(f) if f.len() == 1 => crate::tcache::pkg_of_file(f.get(0).bytes()).map(<[u8]>::to_vec),
            _ => None,
        }
    } else {
        None
    };
    let theirs = crate::witness::enabled(cx) && matches!(pkg.as_deref(), Some(b"base" | b"compiler"));
    let table = match (watched, pkg.as_deref(), off) {
        (true, Some(b"compiler"), Some(off)) => Some(off),
        _ => None,
    };
    let inflated_len = data.len();
    let res = cx.scope(|cx, s| {
        let o = s.out(cx);
        let v = o.root();
        let foreign = read::unserialize_keyed(cx, InStream::memory(data), hook, tkey, o)?;
        if v.bind(cx).sexptype() == PROMSXP {
            let g = s.root(cx, cx.global_env());
            let o2 = s.out(cx);
            let w = o2.root();
            cx.eval(v, g, o2)?;
            if theirs {
                crate::witness::installed_fetch(cx, w.bind(cx));
            }
            if let Some(off) = table {
                crate::purity::watch_fetched(cx, off, w);
            }
            out.set(cx, w.bind(cx));
            return Ok(());
        }
        if theirs {
            crate::witness::installed_fetch(cx, v.bind(cx));
        }
        if let Some(off) = table {
            crate::purity::watch_fetched(cx, off, v);
        }
        // the late freeze's seed (robigo-heap's `Core::freeze_late`): a
        // value only the stream made, which the promise being forced will
        // hold (a registration is dropped at the next collection; nothing
        // when the late freeze is off)
        if !foreign {
            cx.note_fetched(v.bind(cx));
        }
        out.set(cx, v.bind(cx));
        Ok(())
    });
    if let Some(t0) = probe_start {
        let fname = match file.bind(cx).view() {
            View::Str(f) if f.len() == 1 => String::from_utf8_lossy(f.get(0).bytes()).into_owned(),
            _ => String::new(),
        };
        crate::g6probe::record_fetch(cx, &fname, off, raw_len, inflated_len, t0);
    }
    res
}

/// Whether `lazyLoadDBfetch(key, file, compressed, hook)` would run R code
/// besides reading its record ([`read::record_runs_code`]), the routing's
/// check before it forces a fetch itself (`crate::purity::fetch_runs_code`).
/// True as well for arguments the fetch would coerce, warn of or signal an
/// error for, or a record it could not read: the check signals nothing.
/// The file is cached as the fetch caches it (its read is the fetch's).
// R: serialize.c:do_lazyLoadDBfetch, readRawFromFile, connections.c:R_decompress1
pub(crate) fn fetch_runs_code(cx: &mut Cx, key: Root<'_>, file: Root<'_>, compressed: Root<'_>) -> RResult<bool> {
    let cfile = match file.bind(cx).view() {
        View::Str(v) if !v.is_empty() => {
            let c = v.get(0);
            match robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale()) {
                Ok(b) => b.into_owned(),
                Err(_) => return Ok(true),
            }
        }
        _ => return Ok(true),
    };
    let (offset, len) = match key.bind(cx).view() {
        View::Int(v) if v.len() == 2 && v.get(1) >= 0 => (v.get(0) as i64, v.get(1) as usize),
        _ => return Ok(true),
    };
    let compressed = match compressed.bind(cx).view() {
        View::Int(v) if v.len() == 1 && v.get(0) != i32::MIN => v.get(0),
        View::Lgl(v) if v.len() == 1 && v.get(0) != robigo_rtcore::Lgl(i32::MIN) => v.get(0).0,
        _ => return Ok(true),
    };
    let Ok(raw) = read_raw(cx, &cfile, offset, len) else { return Ok(true) };
    let data = match compressed {
        0 => raw,
        2 | 3 => return Ok(true),
        _ => match inflate1(cx, &raw) {
            Ok(d) => d,
            Err(_) => return Ok(true),
        },
    };
    read::record_runs_code(cx, data)
}

fn record_offset(cx: &Cx, key: Root<'_>) -> Option<u64> {
    match key.bind(cx).view() {
        View::Int(v) if v.len() == 2 => u64::try_from(v.get(0)).ok(),
        _ => None,
    }
}

// R: serialize.c:do_lazyLoadDBflush
pub fn do_lazyload_dbflush(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "lazyLoadDBflush", 1, true)?;
    let name = match args.get(cx, 0).view() {
        View::Str(v) if !v.is_empty() => Some(v.get(0)),
        _ => None,
    };
    let Some(c) = name else { return Err(cx.error("robigo: lazyLoadDBflush of a non-string is not implemented yet")) };
    let cfile = robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
        .map(|b| b.into_owned())
        .unwrap_or_else(|_| c.bytes().to_vec());
    let mut files = rdb_cache(cx).files.borrow_mut();
    if let Some(e) = files.iter_mut().find(|e| e.as_ref().is_some_and(|(n, _)| *n == cfile)) {
        *e = None;
    }
    drop(files);
    out.set(cx, cx.nil());
    Ok(())
}

// R: serialize.c:do_lazyLoadDBinsertValue, R_lazyLoadDBinsertValue, appendRawToFile
pub fn do_lazyload_dbinsert_value(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "lazyLoadDBinsertValue", 5, true)?;
    let (value, file, ascii) = (args.root(0), args.root(1), args.root(2));
    let compress = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(3))?;
    let hook = hook_arg(cx, args.root(4));
    let version = default_serialize_version();
    let asc = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, ascii)?;
    let fmt = match asc {
        1 => Format::Ascii,
        2 => Format::AsciiHex,
        3 => Format::Binary,
        _ => Format::Xdr,
    };
    let raw = write::serialize(cx, value, OutStream::new(fmt, version), hook)?;
    let stored = match compress {
        0 => None,
        2 => Some(compress2(cx, &raw)?),
        3 => Some(compress3(&raw)),
        _ => Some(compress1(&raw)),
    };
    let bytes: &[u8] = stored.as_deref().unwrap_or(&raw);
    // appendRawToFile
    let ok = matches!(file.bind(cx).view(), View::Str(v) if !v.is_empty());
    if !ok {
        return Err(cx.error("not a proper file name"));
    }
    let cfile = proper_file(cx, file)?;
    let shown = String::from_utf8_lossy(&cfile).into_owned();
    let path = robigo_rtcore::clib::path_from_bytes(&cfile);
    use std::io::{Seek, Write};
    let mut f = robigo_inputs::open_with(std::fs::OpenOptions::new().append(true).create(true), &path, false)
        .map_err(|e| cx.error(&format!("cannot open file '{shown}': {}", connections::strerror(&e))))?;
    let pos = f.seek(std::io::SeekFrom::End(0)).map_err(|_| cx.error("could not determine file position"))?;
    if f.write_all(bytes).is_err() {
        return Err(cx.error("write failed"));
    }
    drop(f);
    let len = bytes.len();
    if let Some(key) = crate::tcache::install_record_key(cx, &cfile, pos, bytes) {
        drop(stored);
        translate_record_for_cache(cx, raw, key);
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&[pos as i32, len as i32])?.finish().into()))
}

/// The install-time writer ([`crate::tcache::install_record_key`]): the
/// record just written (`raw`, its serialized bytes) read back with its
/// key, as `lazyLoadDBfetch` will read it, and its closures translated
/// ([`crate::compile::translate_value_for_cache`]). A reference to another
/// record's environment (`env::<n>`, the database's own `envhook` at a
/// load) reads as the empty environment: each environment is a record of
/// its own, and a closure's translation does not look at its environment.
/// The cache is an optimization: whatever fails here leaves the record's
/// translations out, never the install.
fn translate_record_for_cache(cx: &mut Cx, raw: Vec<u8>, key: crate::tcache::RecordKey) {
    let _ = cx.scope(|cx, s| -> RResult<()> {
        let exprs = s.capture(cx, |cx, o| crate::lower::parse(cx, "function(name) emptyenv()", o))?;
        let e = s.root(cx, exprs.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
        let base = s.root(cx, cx.base_env());
        let o = s.out(cx);
        let hook = o.root();
        crate::eval(cx, e, base, o)?;
        let o = s.out(cx);
        let v = o.root();
        read::unserialize_keyed(cx, InStream::memory(raw), Some(hook), Some(key), o)?;
        crate::compile::translate_value_for_cache(cx, v)
    });
}

// R: serialize.c:do_getVarsFromFrame, R_getVarsFromFrame
pub fn do_get_vars_from_frame(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "getVarsFromFrame", 3, true)?;
    let (vars, env) = (args.root(0), args.root(1));
    match env.bind(cx).sexptype() {
        NILSXP => return Err(cx.error("use of NULL environment is defunct")),
        ENVSXP => {}
        _ => return Err(cx.error("bad environment")),
    }
    let n = match vars.bind(cx).view() {
        View::Str(v) => v.len(),
        _ => return Err(cx.error("bad variable names")),
    };
    let force = robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 2));
    if force == i32::MIN {
        return Err(cx.error_call(None, "NA in coercion to boolean"));
    }
    cx.scope(|cx, s| {
        let vals: Vec<Root<'_>> = (0..n).map(|_| s.out(cx).root()).collect();
        for (i, &slot) in vals.iter().enumerate() {
            cx.scope(|cx, t| {
                // R: serialize.c:R_getVarsFromFrame (`installTrChar(STRING_ELT(vars, i))`)
                let sym = robigo_rtbuiltins::text::install_tr_char(cx, t, vars, i)?;
                let o = t.out(cx);
                let v = o.root();
                cx.find_var_in_frame3(env, sym, true, o)?;
                if v.bind(cx).sexp() == cx.unbound().sexp() {
                    // R: error(_("object '%s' not found"), EncodeChar(STRING_ELT(vars, i)))
                    let c = vars.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
                    let shown = cx.encode_char(c.bytes(), c.enc());
                    return Err(cx.error(&format!("object '{shown}' not found")));
                }
                if force != 0 && v.bind(cx).sexptype() == PROMSXP {
                    let g = t.root(cx, cx.global_env());
                    let o = t.out(cx);
                    let f = o.root();
                    cx.eval(v, g, o)?;
                    slot.replace_from(cx, f);
                } else {
                    slot.replace_from(cx, v);
                }
                Ok(())
            })?;
        }
        cx.build(out, |cx| {
            let mut list = cx.alloc_vector::<Ref<'_>>(n)?;
            for (i, r) in vals.iter().enumerate() {
                list.set(i, r.bind(cx));
            }
            let mut a = robigo_rtbuiltins::attrib::Attrs::new();
            a.install(robigo_rtbuiltins::attrib::Attr {
                tag: cx.sym(robigo_rtcore::RSym::Names),
                value: vars.bind(cx),
            });
            a.apply(cx, &mut list)?;
            Ok(list.finish().into())
        })
    })
}

fn marked_encoding(levs: u16) -> Option<Encoding> {
    use robigo_heap::gp::charsxp as gp;
    if levs & gp::UTF8 != 0 {
        Some(Encoding::Utf8)
    } else if levs & gp::LATIN1 != 0 {
        Some(Encoding::Latin1)
    } else if levs & gp::BYTES != 0 {
        Some(Encoding::Bytes)
    } else if levs & gp::ASCII != 0 {
        Some(Encoding::Native)
    } else {
        None
    }
}

// ---- for Rust callers ---------------------------------------------------------

pub fn unserialize_bytes(cx: &mut Cx, data: Vec<u8>, hook: Option<Root<'_>>, out: Out<'_>) -> RResult<()> {
    read::unserialize(cx, InStream::memory(data), hook, out)
}

pub fn serialize_bytes(
    cx: &mut Cx,
    object: Root<'_>,
    fmt: Format,
    version: i32,
    hook: Option<Root<'_>>,
) -> RResult<Vec<u8>> {
    write::serialize(cx, object, OutStream::new(fmt, version), hook)
}

// R: serialize.c:R_Serialize
pub fn serialize_native(
    cx: &mut Cx,
    object: Root<'_>,
    fmt: Format,
    version: i32,
    stream: &mut dyn stream::NativeOut,
) -> RResult<()> {
    write::serialize_to(cx, object, OutStream::new_chunked(fmt, version), None, Some(stream)).map(|_| ())
}

// R: serialize.c:R_Unserialize
pub fn unserialize_native(cx: &mut Cx, stream: Box<dyn stream::NativeIn>, fmt: Format, out: Out<'_>) -> RResult<()> {
    let mut inp = InStream::native(stream);
    inp.fmt = fmt;
    read::unserialize(cx, inp, None, out)
}

/// Fuzz target entry point (`fuzz/fuzz_targets/rds.rs`): decode raw bytes as an
/// RDS/serialize stream in a fresh isolate. Malformed input must return `false`,
/// never panic.
pub fn fuzz_decode(data: &[u8]) -> bool {
    let mut iso = robigo_rtcore::OwnedIsolate::new();
    let cx = iso.cx();
    crate::install(cx);
    cx.scope(|cx, s| {
        let out = s.out(cx);
        unserialize_bytes(cx, data.to_vec(), None, out).is_ok()
    })
}

#[cfg(test)]
mod fuzz_tests {
    use super::{compress2_bytes, fuzz_decode};

    #[test]
    fn fuzz_decode_handles_primitive_stream() {
        // GNU R 4.6.2: serialize(.Primitive("+"), NULL)
        let stream: &[u8] = &[
            0x58, 0x0a, 0x00, 0x00, 0x00, 0x03, 0x00, 0x04, 0x06, 0x02, 0x00, 0x03, 0x05, 0x00, 0x00, 0x00, 0x00, 0x05,
            0x55, 0x54, 0x46, 0x2d, 0x38, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x2b,
        ];
        assert!(fuzz_decode(stream));
        assert!(!fuzz_decode(b"not an rds stream"));
    }

    #[test]
    fn bzip2_compress2_header_and_fallback() {
        // Empty input: BZ2 output (14 bytes) > inlen (0), so GNU R falls back to type '0'.
        assert_eq!(compress2_bytes(b"").unwrap(), b"\x00\x00\x00\x000");

        // Short incompressible input: compressed > inlen -> type '0' raw fallback.
        let short = b"abc";
        let packed_short = compress2_bytes(short).unwrap();
        assert_eq!(&packed_short[..4], &(short.len() as u32).to_be_bytes());
        assert_eq!(packed_short[4], b'0');
        assert_eq!(&packed_short[5..], short);

        // Compressible input: type '2' with bzip2 magic "BZh9" (level 9).
        let rep = vec![b'A'; 4096];
        let packed_rep = compress2_bytes(&rep).unwrap();
        assert_eq!(&packed_rep[..4], &(rep.len() as u32).to_be_bytes());
        assert_eq!(packed_rep[4], b'2');
        assert_eq!(&packed_rep[5..9], b"BZh9");
        assert!(packed_rep.len() - 5 <= rep.len());
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // inputs: a test, an example or a build script reads the machine directly, no start
mod bzip2_lazyload_tests {
    use super::{compress1, compress2_bytes, decompress2, decompress3};
    use robigo_rtcore::{Cx, OwnedIsolate};

    fn with_rt<R>(f: impl FnOnce(&mut Cx) -> R) -> R {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        crate::install(cx);
        f(cx)
    }

    fn capture_warning(
        cx: &mut Cx,
        f: impl FnOnce(&mut Cx) -> robigo_rtcore::RResult<Option<Vec<u8>>>,
    ) -> (Option<Vec<u8>>, Vec<String>) {
        cx.clear_warnings();
        let res = f(cx).unwrap();
        let warns =
            cx.collected_warnings().into_iter().map(|(_, m)| String::from_utf8_lossy(m.bytes()).into_owned()).collect();
        (res, warns)
    }

    #[test]
    fn decompress2_roundtrip_all_types() {
        with_rt(|cx| {
            // Empty input ('0' fallback)
            assert_eq!(decompress2(cx, b"\x00\x00\x00\x000").unwrap(), Some(Vec::new()));

            // Short raw fallback ('0')
            let raw = compress2_bytes(b"hello world").unwrap();
            assert_eq!(raw[4], b'0');
            assert_eq!(decompress2(cx, &raw).unwrap(), Some(b"hello world".to_vec()));

            // Truncated raw ('0') returns None
            assert_eq!(decompress2(cx, b"\x00\x00\x00\x050abc").unwrap(), None);

            // Short input (< 5 bytes) returns None
            assert_eq!(decompress2(cx, b"\x00\x00\x00\x01").unwrap(), None);

            // Compressible bzip2 ('2')
            let payload: Vec<u8> = (0..8192).map(|i| (i % 7) as u8).collect();
            let bz = compress2_bytes(&payload).unwrap();
            assert_eq!(bz[4], b'2');
            assert_eq!(decompress2(cx, &bz).unwrap(), Some(payload.clone()));

            // Empty valid bzip2 stream ('2')
            let mut empty_bz = vec![0u8, 0, 0, 0, b'2'];
            empty_bz.extend_from_slice(&super::bz_compress_buf(b"").unwrap());
            assert_eq!(decompress2(cx, &empty_bz).unwrap(), Some(Vec::new()));

            // Type '1' (zlib) inside decompress2
            let z = compress1(&payload);
            let mut z2 = Vec::with_capacity(z.len() + 1);
            z2.extend_from_slice(&z[..4]);
            z2.push(b'1');
            z2.extend_from_slice(&z[4..]);
            assert_eq!(decompress2(cx, &z2).unwrap(), Some(payload.clone()));

            // Type '0' truncates to header outlen (matching GNU R R_decompress2 / R_decompress3)
            assert_eq!(decompress2(cx, b"\x00\x00\x00\x030abcdef").unwrap(), Some(b"abc".to_vec()));
            assert_eq!(decompress3(cx, b"\x00\x00\x00\x030abcdef").unwrap(), Some(b"abc".to_vec()));
            assert_eq!(decompress3(cx, b"\x00\x00\x00\x050abc").unwrap(), None);

            // Type '2' inside decompress3 (used by lazy-load compress = 3 with bzip2 entries)
            assert_eq!(decompress3(cx, &bz).unwrap(), Some(payload));
        });
    }

    #[test]
    fn decompress2_and_decompress3_verbatim_warnings() {
        // Unknown type in R_decompress2
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress2(cx, b"\x00\x00\x00\x01Xabc"));
            assert!(v.is_none());
            assert_eq!(warns, vec!["unknown type in R_decompress2"]);
        });

        // Bad magic in R_decompress2 (BZ_DATA_ERROR_MAGIC = -5)
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress2(cx, b"\x00\x00\x00\x042nope"));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -5 in R_decompress2"]);
        });

        // Truncated bzip2 stream mid-block in R_decompress2 (BZ_UNEXPECTED_EOF = -7)
        let payload = vec![b'Z'; 4096];
        let mut truncated = compress2_bytes(&payload).unwrap();
        truncated.truncate(12);
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress2(cx, &truncated));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -7 in R_decompress2"]);
        });

        // Truncated bzip2 footer whose decoded output fills outlen returns BZ_OUTBUFF_FULL (-8)
        let mut truncated_footer = compress2_bytes(&payload).unwrap();
        truncated_footer.pop();
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress2(cx, &truncated_footer));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -8 in R_decompress2"]);
        });

        // Undersized output length header (BZ_OUTBUFF_FULL = -8)
        let mut undersized = compress2_bytes(&payload).unwrap();
        undersized[..4].copy_from_slice(&10u32.to_be_bytes());
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress2(cx, &undersized));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -8 in R_decompress2"]);
        });

        // Corrupt type '1' (zlib) in R_decompress2 and R_decompress3 emits exact GNU R warning
        // without "with libdeflate" suffix (Z_DATA_ERROR = -3)
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress2(cx, b"\x00\x00\x00\x041nope"));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -3 in R_decompress1"]);
        });
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress3(cx, b"\x00\x00\x00\x041nope"));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -3 in R_decompress1"]);
        });

        // Undersized type '1' (zlib) buffer returns Z_BUF_ERROR (-5)
        let z = compress1(&payload);
        let mut z_short = Vec::with_capacity(z.len() + 1);
        z_short.extend_from_slice(&10u32.to_be_bytes());
        z_short.push(b'1');
        z_short.extend_from_slice(&z[4..]);
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress2(cx, &z_short));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -5 in R_decompress1"]);
        });

        // Truncated type '1' (zlib) Adler-32 trailer after output fills outlen returns Z_BUF_ERROR (-5)
        // (matching GNU zlib's uncompress(): avail_out == 0 && left == 0).
        let mut z_trunc_trailer = Vec::with_capacity(z.len() + 1);
        z_trunc_trailer.extend_from_slice(&z[..4]);
        z_trunc_trailer.push(b'1');
        z_trunc_trailer.extend_from_slice(&z[4..z.len() - 2]);
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress2(cx, &z_trunc_trailer));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -5 in R_decompress1"]);
        });

        // Truncated type '1' (zlib) stream mid-block with spare output space returns Z_DATA_ERROR (-3).
        let mut z_trunc_mid = Vec::with_capacity(z.len() + 1);
        z_trunc_mid.extend_from_slice(&z[..4]);
        z_trunc_mid.push(b'1');
        z_trunc_mid.extend_from_slice(&z[4..4 + (z.len() - 4) / 2]);
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress2(cx, &z_trunc_mid));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -3 in R_decompress1"]);
        });

        // Bad magic in R_decompress3 type '2' also warns "internal error -5 in R_decompress2"
        with_rt(|cx| {
            let (v, warns) = capture_warning(cx, |cx| decompress3(cx, b"\x00\x00\x00\x042nope"));
            assert!(v.is_none());
            assert_eq!(warns, vec!["internal error -5 in R_decompress2"]);
        });
    }

    #[test]
    #[cfg(not(target_os = "wasi"))]
    fn lazyload_db_insert_and_fetch_bzip2_roundtrip() {
        let dir = std::env::temp_dir().join(format!("robigo-bzip2-lazyload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.rdb");
        let db_str = db.to_string_lossy().replace('\\', "/");
        let big_str = "abcdefgh".repeat(512);

        with_rt(|cx| {
            cx.scope(|cx, s| -> robigo_rtcore::RResult<()> {
                let code = format!(
                    r#"
                    k_big <- .Internal(lazyLoadDBinsertValue("{big_str}", "{db_str}", FALSE, 2L, NULL))
                    k_small <- .Internal(lazyLoadDBinsertValue(42L, "{db_str}", FALSE, 2L, NULL))
                    got_big <- lazyLoadDBfetch(k_big, "{db_str}", 2L, NULL)
                    got_small <- lazyLoadDBfetch(k_small, "{db_str}", 2L, NULL)
                    .Internal(lazyLoadDBflush("{db_str}"))
                    got_big3 <- lazyLoadDBfetch(k_big, "{db_str}", 3L, NULL)
                    .Internal(lazyLoadDBflush("{db_str}"))
                    "#
                );
                let exprs = s.capture(cx, |cx, o| crate::lower::parse(cx, &code, o))?;
                let n = exprs.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().len();
                let base = s.root(cx, cx.base_env());
                for i in 0..n {
                    let e = s.root(cx, exprs.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().get(i));
                    let o = s.out(cx);
                    crate::eval(cx, e, base, o)?;
                }
                let lookup = |cx: &mut Cx, name: &[u8]| -> (usize, usize) {
                    cx.scope(|cx, t| {
                        let sym = cx.install_rooted(t, name).unwrap();
                        let o = t.out(cx);
                        let r = o.root();
                        cx.find_var_in_frame3(base, sym, true, o).unwrap();
                        let kv = r.bind(cx).as_vector::<i32>().unwrap();
                        (kv.get(0) as usize, kv.get(1) as usize)
                    })
                };
                let (off_big, len_big) = lookup(cx, b"k_big");
                let (off_small, len_small) = lookup(cx, b"k_small");
                let bytes = std::fs::read(&db).unwrap();
                assert_eq!(bytes[off_big + 4], b'2', "expected bzip2 type byte '2' in lazy-load DB record");
                assert_eq!(&bytes[off_big + 5..off_big + 9], b"BZh9", "expected level-9 bzip2 stream header");
                assert!(off_big + len_big <= bytes.len());
                assert!(off_small + len_small <= bytes.len());

                let read_str = |cx: &mut Cx, name: &[u8]| -> Vec<u8> {
                    cx.scope(|cx, t| {
                        let sym = cx.install_rooted(t, name).unwrap();
                        let o = t.out(cx);
                        let r = o.root();
                        cx.find_var_in_frame3(base, sym, true, o).unwrap();
                        r.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap().get(0).bytes().to_vec()
                    })
                };
                let read_int = |cx: &mut Cx, name: &[u8]| -> i32 {
                    cx.scope(|cx, t| {
                        let sym = cx.install_rooted(t, name).unwrap();
                        let o = t.out(cx);
                        let r = o.root();
                        cx.find_var_in_frame3(base, sym, true, o).unwrap();
                        r.bind(cx).as_vector::<i32>().unwrap().get(0)
                    })
                };
                assert_eq!(read_str(cx, b"got_big"), big_str.as_bytes());
                assert_eq!(read_str(cx, b"got_big3"), big_str.as_bytes());
                assert_eq!(read_int(cx, b"got_small"), 42);
                Ok(())
            })
            .unwrap();
        });

        let _ = std::fs::remove_dir_all(&dir);
    }
}
