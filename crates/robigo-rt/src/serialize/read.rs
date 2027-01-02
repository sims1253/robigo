//! `R_Unserialize`, `ReadItem` and `R_SerializeInfo`, ported.
//!
//! Every object under construction is rooted (GNU R's `PROTECT`s, here
//! one scope per level of the read), and every raw `Sexp` is re-read from
//! its root after anything that may collect: an allocation the heap
//! refuses collects and is retried, as GNU R's allocation collects, and
//! the objects built so far survive it (moved, under `ROBIGO_GC_MOVE=1`).
//! So an injected allocation failure (E9, `ROBIGO_FAIL_ALLOC_AT`) changes
//! nothing, and no object is visible to R code before it is complete: the
//! hooks (`PERSISTSXP`'s restore, `findPackageEnv`, `..getNamespace`) see
//! only the strings read for them, and an error leaves the partial objects
//! to the collector.
//!
//! An environment is allocated as a blank unhashed shell and registered in
//! the reference table before its contents are read (its own closures refer
//! to it); once `(enclos, frame, table, attrib)` have been read,
//! robigo-rtcore's `restore_env` (`env/restore.rs`) either keeps it unhashed
//! or converts it in-place to a hashed environment when `table != R_NilValue`.
#![allow(unsafe_code)]

use super::stream::InStream;
use super::*;
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{Cx, Out, RResult, Ref, Root, Scope};

const INITIAL_REFREAD_TABLE_SIZE: usize = 128;
const R_CODESET_MAX: i32 = 63;

/// A codeset the reader can convert from and to (GNU R's `Riconv` on
/// glibc converts between any; robigo has these). Each maps ASCII to
/// itself, which [`record_runs_code`]'s scan relies on (an ASCII string
/// from a known codeset reads as it is): a test pins it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Codeset {
    Utf8,
    Latin1,
    Ascii,
}

fn codeset(name: &[u8]) -> Option<Codeset> {
    let n = String::from_utf8_lossy(name).to_ascii_uppercase();
    match n.as_str() {
        "UTF-8" | "UTF8" => Some(Codeset::Utf8),
        "ISO-8859-1" | "ISO8859-1" | "LATIN1" | "ISO_8859-1" => Some(Codeset::Latin1),
        "ANSI_X3.4-1968" | "ASCII" | "US-ASCII" | "646" => Some(Codeset::Ascii),
        _ => None,
    }
}

fn convert(from: Codeset, to: Codeset, b: &[u8]) -> Option<Vec<u8>> {
    let chars: Vec<char> = match from {
        Codeset::Utf8 => std::str::from_utf8(b).ok()?.chars().collect(),
        Codeset::Latin1 => b.iter().map(|&c| c as char).collect(),
        Codeset::Ascii => {
            if !b.is_ascii() {
                return None;
            }
            b.iter().map(|&c| c as char).collect()
        }
    };
    match to {
        Codeset::Utf8 => Some(chars.iter().collect::<String>().into_bytes()),
        Codeset::Latin1 => chars.iter().map(|&c| u8::try_from(c as u32).ok()).collect(),
        Codeset::Ascii => chars.iter().map(|&c| if c.is_ascii() { Some(c as u8) } else { None }).collect(),
    }
}

fn re_enc3(b: &[u8], from: Codeset, to: Codeset) -> Vec<u8> {
    if let Some(v) = convert(from, to, b) {
        return v;
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let n = if from == Codeset::Utf8 { utf8_len(&b[i..]) } else { Some(1) };
        match n.and_then(|n| convert(from, to, &b[i..i + n])) {
            Some(v) => {
                out.extend_from_slice(&v);
                i += n.unwrap();
            }
            None => {
                out.extend_from_slice(format!("<{:02x}>", b[i]).as_bytes());
                i += 1;
            }
        }
    }
    out
}

fn utf8_len(b: &[u8]) -> Option<usize> {
    let n = match b[0] {
        0..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    (b.len() >= n && std::str::from_utf8(&b[..n]).is_ok()).then_some(n)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Conv {
    Unopened,
    Off,
    Open(Codeset, Codeset),
}

/// `V`: a verbose load's reader (`loadFromConn2(verbose = TRUE)`), which
/// prints what it reads; the plain reader (`V = false`) has none of that
/// code in its loops.
pub(super) struct Reader<'h, 'r, const V: bool, const C: bool> {
    pub inp: InStream,
    refs: Root<'r>,
    nrefs: usize,
    hook: Option<Root<'h>>,
    depth: i32,
    /// `R_InitReadItemDepth`: 0, or `-verbose` for `loadFromConn2`, whose
    /// reader prints the tags and list positions it reads while the
    /// depth is at most 0.
    init_depth: i32,
    lastname: Vec<u8>,
    native: Vec<u8>,
    nat2nat: Conv,
    nat2utf8: Conv,
    tkey: Option<crate::tcache::RecordKey>,
    /// A reference callback (`PERSISTSXP`'s restore hook, `findPackageEnv`,
    /// `..getNamespace`) returned something other than an environment: an
    /// object the stream did not make, which a lazy-load fetch does not
    /// offer to the late freeze ([`unserialize_keyed`]).
    foreign: bool,
    scanning: bool,
    runs_code: bool,
    /// The scan's reference table: each item `AddReadRef` would add, in
    /// order, a symbol's name or None (an environment, a persistent name,
    /// ...), so that a reference in an ALTREP object's class info
    /// ([`Reader::scan_altrep`]) is resolved, and a reference's index is
    /// checked against the table's length.
    scan_refs: Vec<Option<Vec<u8>>>,
    scan_stack: usize,
    /// The deepest `scan_stack` the C stack has been found to have room
    /// for: a level no deeper is not probed again.
    scan_probed: usize,
    scan_code: Vec<i32>,
    scan_materialized: f64,
    /// The stream's strings are in an encoding not the session's (a
    /// version 3 header's), which [`Reader::read_char`] translates: None if
    /// not, else whether the read knows the encoding ([`codeset`]). An
    /// unmarked string is code where the translation can warn or fail
    /// ([`Reader::scan_char_body`]).
    scan_foreign: Option<bool>,
}

/// The C stack [`record_runs_code`] requires there to be for the read it
/// answers for: [`READ_STACK_BASE`] for the frames between a promise's
/// force and the reader (the fetch's `lazyLoadDBfetch`, the stream), and
/// [`READ_STACK_LEVEL`] for each level of nesting the reader goes down
/// (its `read_item`, `read_item_recursive`, a scope and `read_other` take
/// about 1 KB of frames a level in a release build), [`READ_BC_LANG_LEVEL`]
/// for each cell of byte code's language constants (`read_bc_lang`, about
/// 400 B): a record nested deeper than the stack left has room for is
/// "runs code", for the read could signal GNU R's C stack error. Each is
/// about twice what it covers, as the check is against the stack in use
/// at the scan, from which the read would go down (the compile forces the
/// promise where it scanned it). The frames are a release build's (the
/// `release` and `quick` profiles); a `dev` build's, at opt-level 1, are
/// larger, and there a record close to the stack's end can be called
/// code-free and its read signal the C stack error.
const READ_STACK_BASE: usize = 64 << 10;
const READ_STACK_LEVEL: usize = 2 << 10;
const READ_BC_LANG_LEVEL: usize = 1 << 10;

/// The most elements of compact sequences [`record_runs_code`] says a
/// read materializes without running code: the reader expands a compact
/// sequence inside another object ([`Reader::altrep`]), which allocates
/// its elements, and an allocation may fail with an error. Past this, the
/// record's sequences together (128 MB of doubles), the scan answers "runs
/// code" rather than promise the allocations; a sequence that is the
/// record itself stays compact.
const SCAN_MATERIALIZE_MAX: f64 = (1u64 << 24) as f64;

/// Whether [`Reader::altrep`] reads an ALTREP object's serialized state of
/// type `t` and length `len` (robigo-rt's own classes are the compact
/// sequences: their state is `c(n, n1, inc)`, an INTSXP or a REALSXP), the
/// check [`Reader::scan_altrep`] shares.
fn altrep_state_readable(t: u8, len: usize) -> bool {
    matches!(t, INTSXP | REALSXP) && len >= 3
}

// R: serialize.c:CHUNK_SIZE
const CHUNK_SIZE: usize = 8096;

fn elt_width(t: u8) -> usize {
    match t {
        LGLSXP | INTSXP => 4,
        REALSXP => 8,
        CPLXSXP => 16,
        RAWSXP => 1,
        _ => unreachable!("elt_width of a type {t} that is no atomic vector"),
    }
}

const SET_STRING_ELT_CHARSXP: &str = "Value of SET_STRING_ELT() must be a 'CHARSXP'";

// R: serialize.c:ReadItem_Iterative
fn is_cell(flags: i32) -> bool {
    matches!((flags & 255) as u8, LISTSXP | LANGSXP | CLOSXP | PROMSXP | DOTSXP) && flags & 255 <= 25
}

fn unpack(flags: i32) -> (i32, u16, bool, bool, bool) {
    (
        flags & 255,
        (flags >> 12) as u16,
        flags & IS_OBJECT_BIT_MASK != 0,
        flags & HAS_ATTR_BIT_MASK != 0,
        flags & HAS_TAG_BIT_MASK != 0,
    )
}

/// # Safety
/// `x` is live: reachable from a root, or fresh with nothing collected
/// since it was made.
#[inline(always)]
unsafe fn r(cx: &Cx, x: Sexp) -> Ref<'_> {
    // SAFETY: the caller's contract.
    unsafe { Ref::from_sexp(x, cx) }
}

fn decode_version(packed: i32) -> (i32, i32, i32) {
    (packed / 65536, (packed % 65536) / 256, packed % 256)
}

// R: serialize.c:R_Unserialize
pub(super) fn unserialize(cx: &mut Cx, inp: InStream, hook: Option<Root<'_>>, out: Out<'_>) -> RResult<()> {
    let (init_depth, depth) = crate::prims::state(cx).read_item_depth.get();
    if init_depth < 0 {
        return unserialize_at::<true>(cx, inp, hook, None, init_depth, depth, out);
    }
    unserialize_at::<false>(cx, inp, hook, None, 0, 0, out)
}

/// [`unserialize`] of a lazy-load database's record, with the translation
/// cache's key context for it (`tkey`, `crate::tcache::record_key`). The
/// context is this reader's alone: anything a hook unserializes is read
/// with none.
///
/// Returns whether a reference callback returned an object that is not an
/// environment ([`Reader::foreign`]): such a value is not only the
/// stream's, and the caller does not offer it to the late freeze.
pub(super) fn unserialize_keyed(
    cx: &mut Cx,
    inp: InStream,
    hook: Option<Root<'_>>,
    tkey: Option<crate::tcache::RecordKey>,
    out: Out<'_>,
) -> RResult<bool> {
    // (the reader's kind by the stream's source: the lazy-load database's
    // records are memory and take the reader with no sync points; inlined
    // here rather than through `unserialize_at`, whose extra call the
    // lazy-load path paid at every value)
    let (init_depth, depth) = crate::prims::state(cx).read_item_depth.get();
    if init_depth < 0 {
        if inp.is_conn() {
            return unserialize_with::<true, true>(cx, inp, hook, tkey, init_depth, depth, out);
        }
        return unserialize_with::<true, false>(cx, inp, hook, tkey, init_depth, depth, out);
    }
    if inp.is_conn() {
        unserialize_with::<false, true>(cx, inp, hook, tkey, 0, 0, out)
    } else {
        unserialize_with::<false, false>(cx, inp, hook, tkey, 0, 0, out)
    }
}

// R: serialize.c:R_Unserialize, saveload.c:do_loadFromConn2
pub(super) fn unserialize_at<const V: bool>(
    cx: &mut Cx,
    inp: InStream,
    hook: Option<Root<'_>>,
    tkey: Option<crate::tcache::RecordKey>,
    init_depth: i32,
    depth: i32,
    out: Out<'_>,
) -> RResult<()> {
    if inp.is_conn() {
        unserialize_with::<V, true>(cx, inp, hook, tkey, init_depth, depth, out).map(|_| ())
    } else {
        unserialize_with::<V, false>(cx, inp, hook, tkey, init_depth, depth, out).map(|_| ())
    }
}

fn unserialize_with<const V: bool, const C: bool>(
    cx: &mut Cx,
    inp: InStream,
    hook: Option<Root<'_>>,
    tkey: Option<crate::tcache::RecordKey>,
    init_depth: i32,
    depth: i32,
    out: Out<'_>,
) -> RResult<bool> {
    cx.scope(|cx, s| {
        let refs = s.out(cx);
        let refs_root = refs.root();
        cx.build(refs, |cx| Ok(cx.alloc_vector::<Ref<'_>>(INITIAL_REFREAD_TABLE_SIZE)?.finish().into()))?;
        let mut rd: Reader<'_, '_, V, C> = Reader {
            inp,
            refs: refs_root,
            nrefs: 0,
            hook,
            depth,
            init_depth,
            lastname: b"<unknown>".to_vec(),
            native: Vec::new(),
            nat2nat: Conv::Unopened,
            nat2utf8: Conv::Unopened,
            tkey,
            foreign: false,
            scanning: false,
            runs_code: false,
            scan_refs: Vec::new(),
            scan_stack: 0,
            scan_probed: 0,
            scan_code: Vec::new(),
            scan_materialized: 0.0,
            scan_foreign: None,
        };
        let res = (|| -> RResult<bool> {
            rd.in_format(cx)?;
            let version = rd.int(cx)?;
            let writer_version = rd.int(cx)?;
            let min_reader_version = rd.int(cx)?;
            match version {
                2 => {}
                3 => {
                    let nelen = rd.int(cx)?;
                    if !(0..=R_CODESET_MAX).contains(&nelen) {
                        return Err(rd.inp.error(cx, "invalid length of encoding name"));
                    }
                    rd.native = rd.string(cx, nelen as usize)?;
                }
                _ => {
                    let (vw, pw, sw) = decode_version(writer_version);
                    if min_reader_version < 0 {
                        return Err(rd.inp.error(cx, &format!(
                            "cannot read unreleased workspace version {version} written by experimental R {vw}.{pw}.{sw}"
                        )));
                    }
                    let (vm, pm, sm) = decode_version(min_reader_version);
                    return Err(rd.inp.error(cx, &format!(
                        "cannot read workspace version {version} written by R {vw}.{pw}.{sw}; need R {vm}.{pm}.{sm} or newer"
                    )));
                }
            }
            let v = rd.read_item(cx)?;
            // SAFETY: fresh or reachable from the reference table, and nothing
            // has collected since it was returned.
            out.set(cx, unsafe { r(cx, v) });
            rd.inp.raise_pending(cx)?;
            Ok(rd.foreign)
        })();
        if C {
            rd.inp.return_buffered(cx);
        }
        if V && res.is_err() {
            crate::prims::state(cx).read_item_depth.set((init_depth, rd.depth));
        }
        res
    })
}

/// Whether unserializing `data` (a lazy-load record, whose value
/// `lazyLoadDBfetch` forces when it is a promise) would run R code: a
/// persistent name's hook (`PERSISTSXP`, the fetch's `envhook`), a package
/// environment's `findPackageEnv` (`PACKAGESXP`), `..getNamespace` for a
/// namespace not registered (`NAMESPACESXP`: it loads it; for a registered
/// one it returns it from `.Internal(getRegisteredNamespace(name))`, base
/// code no user code sees), or the value a promise; and an ALTREP object
/// the reader does not read as robigo-rt's own class ([`Reader::scan_altrep`]:
/// GNU R would look its class up, maybe loading its package, and call the
/// class's method). True as well for a
/// stream the skip does not read through (whose read would signal an
/// error), and, conservatively, for what the read takes but could run
/// code, warn or fail over: byte code bcEval does not run (read as its
/// first constant), an unmarked string of a foreign encoding the
/// translation may fail or warn for ([`Reader::scan_char_body`]), compact
/// sequences to materialize past
/// [`SCAN_MATERIALIZE_MAX`], nesting past the C stack left
/// ([`READ_STACK_LEVEL`]), and the scan's other conservative answers. It
/// reads the stream's grammar only ([`Reader::skip_item`]): nothing is
/// built, no condition signalled.
// R: serialize.c:ReadItem (PERSISTSXP, PACKAGESXP, NAMESPACESXP),
// R_FindNamespace1, envir.c:R_FindPackageEnv, namespace.R:..getNamespace
pub(super) fn record_runs_code(cx: &mut Cx, data: Vec<u8>) -> RResult<bool> {
    cx.scope(|cx, s| {
        let refs = s.out(cx);
        let refs_root = refs.root();
        cx.build(refs, |cx| Ok(cx.alloc_vector::<Ref<'_>>(1)?.finish().into()))?;
        let mut rd: Reader<'_, '_, false, false> = Reader {
            inp: InStream::memory(data),
            refs: refs_root,
            nrefs: 0,
            hook: None,
            depth: 0,
            init_depth: 0,
            lastname: Vec::new(),
            native: Vec::new(),
            nat2nat: Conv::Unopened,
            nat2utf8: Conv::Unopened,
            tkey: None,
            foreign: false,
            scanning: true,
            runs_code: false,
            scan_refs: Vec::new(),
            scan_stack: 0,
            scan_probed: 0,
            scan_code: Vec::new(),
            scan_materialized: 0.0,
            scan_foreign: None,
        };
        Ok(rd.scan_record(cx).unwrap_or(true))
    })
}

// R: serialize.c:R_SerializeInfo
pub(super) fn serialize_info(cx: &mut Cx, mut inp: InStream, out: Out<'_>) -> RResult<()> {
    let header = (|| -> RResult<(i32, i32, i32, &'static str, Option<Vec<u8>>)> {
        in_format(cx, &mut inp)?;
        let e = |cx: &mut Cx, inp: &mut InStream, m: String| inp.error(cx, &m);
        let version = inp.integer(cx).map_err(|m| e(cx, &mut inp, m))?;
        inp.sync(cx)?;
        let writer_version = inp.integer(cx).map_err(|m| e(cx, &mut inp, m))?;
        inp.sync(cx)?;
        let min_reader_version = inp.integer(cx).map_err(|m| e(cx, &mut inp, m))?;
        inp.sync(cx)?;
        let fmt = match inp.fmt {
            Format::Ascii | Format::AsciiHex => "ascii",
            Format::Binary => "binary",
            Format::Xdr => "xdr",
            Format::Any => return Err(inp.error(cx, "unknown input format")),
        };
        let native = if version == 3 {
            let nelen = inp.integer(cx).map_err(|m| e(cx, &mut inp, m))?;
            inp.sync(cx)?;
            if !(0..=R_CODESET_MAX).contains(&nelen) {
                return Err(inp.error(cx, "invalid length of encoding name"));
            }
            let v = inp.string(cx, nelen as usize).map_err(|m| e(cx, &mut inp, m))?;
            inp.sync(cx)?;
            Some(v)
        } else {
            None
        };
        Ok((version, writer_version, min_reader_version, fmt, native))
    })();
    inp.return_buffered(cx);
    let (version, writer_version, min_reader_version, fmt, native) = header?;
    let (vv, vp, vs) = decode_version(writer_version);
    let wv = format!("{vv}.{vp}.{vs}");
    let mv = (min_reader_version >= 0).then(|| {
        let (a, b, c) = decode_version(min_reader_version);
        format!("{a}.{b}.{c}")
    });
    inp.raise_pending(cx)?;
    cx.build(out, |cx| {
        let n = if native.is_some() { 5 } else { 4 };
        let mut ans = cx.alloc_vector::<Ref<'_>>(n)?;
        let mut names = cx.alloc_vector::<robigo_rtcore::Char<'_>>(n)?;
        names.set(0, cx.mk_char(b"version", Encoding::Native)?);
        ans.set(0, cx.alloc_copy(&[version])?.finish().into());
        names.set(1, cx.mk_char(b"writer_version", Encoding::Native)?);
        ans.set(1, cx_string(cx, wv.as_bytes())?);
        names.set(2, cx.mk_char(b"min_reader_version", Encoding::Native)?);
        ans.set(
            2,
            match &mv {
                Some(m) => cx_string(cx, m.as_bytes())?,
                None => {
                    let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
                    v.set(0, cx.na_string());
                    v.finish().into()
                }
            },
        );
        names.set(3, cx.mk_char(b"format", Encoding::Native)?);
        ans.set(3, cx_string(cx, fmt.as_bytes())?);
        if let Some(nat) = &native {
            names.set(4, cx.mk_char(b"native_encoding", Encoding::Native)?);
            ans.set(4, cx_string(cx, nat)?);
        }
        let mut a = robigo_rtbuiltins::attrib::Attrs::new();
        a.install(robigo_rtbuiltins::attrib::Attr {
            tag: cx.sym(robigo_rtcore::RSym::Names),
            value: names.finish().into(),
        });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

fn cx_string<'g>(cx: &'g Cx, b: &[u8]) -> Result<Ref<'g>, robigo_heap::NeedGc> {
    cx.mk_string(b, Encoding::Native)
}

/// The format a stream's first two bytes name, None for none: `InFormat`'s
/// test, shared by [`in_format`] and [`Reader::scan_record`]. A `"\nA"`
/// header (an ASCII stream written with a newline first) has a third byte,
/// which the caller reads.
// R: serialize.c:InFormat
fn header_format(b: [u8; 2]) -> Option<Format> {
    match b {
        [b'A', _] => Some(Format::Ascii),
        [b'B', _] => Some(Format::Binary),
        [b'X', _] => Some(Format::Xdr),
        [b'\n', b'A'] => Some(Format::Ascii),
        _ => None,
    }
}

// R: serialize.c:InFormat
fn in_format(cx: &mut Cx, inp: &mut InStream) -> RResult<()> {
    let b = match inp.in_bytes(cx, 2) {
        Ok(b) => [b[0], b[1]],
        Err(m) => return Err(inp.error(cx, &m)),
    };
    inp.sync(cx)?;
    let Some(ty) = header_format(b) else { return Err(inp.error(cx, "unknown input format")) };
    if b[0] == b'\n' {
        if let Err(m) = inp.in_bytes(cx, 1) {
            return Err(inp.error(cx, &m));
        }
        inp.sync(cx)?;
    }
    if inp.fmt == Format::Any {
        inp.fmt = ty;
        inp.native_set_format(ty);
    } else if !(ty == inp.fmt || (ty == Format::Ascii && inp.fmt == Format::AsciiHex)) {
        return Err(inp.error(cx, "input format does not match specified format"));
    }
    Ok(())
}

impl<'r, const V: bool, const C: bool> Reader<'_, 'r, V, C> {
    #[inline(always)]
    fn sync(&mut self, cx: &mut Cx) -> RResult<()> {
        if C { self.inp.sync(cx) } else { Ok(()) }
    }

    fn indent(&self, cx: &mut Cx) {
        let n = (2 * (self.depth - self.init_depth)).max(0) as usize;
        cx.rprintf(" ".repeat(n).as_bytes());
    }

    /// `load(verbose = TRUE)`'s line for a pairlist tag: the indent, then
    /// `PrintValue(TAG(s))`. (Out of line and cold: only a verbose load
    /// reaches it, and the reader's loops stay as they were.)
    #[cold]
    #[inline(never)]
    fn trace_tag(&mut self, cx: &mut Cx, tag: Sexp) -> RResult<()> {
        self.sync(cx)?;
        self.indent(cx);
        cx.scope(|cx, s| {
            // SAFETY: the tag of the cell the caller holds rooted.
            let tag = s.root(cx, unsafe { r(cx, tag) });
            let g = s.root(cx, cx.global_env());
            crate::print::print_value_env(cx, tag, g)
        })
    }

    #[cold]
    #[inline(never)]
    fn trace_index(&mut self, cx: &mut Cx, i: usize) -> RResult<()> {
        self.sync(cx)?;
        self.indent(cx);
        cx.rprintf(format!("[{}]\n", i + 1).as_bytes());
        Ok(())
    }

    fn in_format(&mut self, cx: &mut Cx) -> RResult<()> {
        in_format(cx, &mut self.inp)
    }

    #[inline(always)]
    fn int(&mut self, cx: &mut Cx) -> RResult<i32> {
        match self.inp.integer(cx) {
            Ok(v) => Ok(v),
            Err(m) => Err(self.inp.error(cx, &m)),
        }
    }

    fn string(&mut self, cx: &mut Cx, n: usize) -> RResult<Vec<u8>> {
        match self.inp.string(cx, n) {
            Ok(v) => {
                // what the reads held, before the string is made (nothing
                // raw is live across a read here)
                self.sync(cx)?;
                Ok(v)
            }
            Err(m) => Err(self.inp.error(cx, &m)),
        }
    }

    /// `ReadItem`: the next object, raw (rooted by nothing: the caller
    /// stores or roots it before anything else may collect).
    #[inline]
    pub(super) fn read_item(&mut self, cx: &mut Cx) -> RResult<Sexp> {
        // what the reads held, given before anything an item does after
        // its reads (errors raise it themselves: InStream::error)
        self.sync(cx)?;
        let flags = self.int(cx)?;
        if flags == NILVALUE_SXP {
            return Ok(cx.nil().sexp());
        }
        if (flags & 0xff) == REFSXP && (flags >> 8) != 0 {
            return self.get_read_ref(cx, flags >> 8);
        }
        self.read_item_recursive(cx, flags)
    }

    #[inline]
    fn read_deeper(&mut self, cx: &mut Cx) -> RResult<Sexp> {
        self.depth += 1;
        let v = self.read_item(cx)?;
        self.depth -= 1;
        Ok(v)
    }

    // R: serialize.c:GetReadRef
    fn get_read_ref(&mut self, cx: &mut Cx, index: i32) -> RResult<Sexp> {
        let i = index as i64 - 1;
        // SAFETY: the rooted table (a VECSXP).
        let len = unsafe { self.refs.bind(cx).sexp().std_len() } as i64;
        if i < 0 || i >= len {
            return Err(self.inp.error(cx, "reference index out of range"));
        }
        // SAFETY: as above, `i` in range.
        Ok(unsafe { *(self.refs.bind(cx).sexp().std_data() as *const Sexp).add(i as usize) })
    }

    /// `AddReadRef(table, value)`, for `value` rooted by the caller.
    // R: serialize.c:AddReadRef
    fn add_read_ref(&mut self, cx: &mut Cx, value: Root<'_>) -> RResult<()> {
        let count = self.nrefs + 1;
        // SAFETY: the rooted table.
        let len = unsafe { self.refs.bind(cx).sexp().std_len() } as usize;
        if count >= len {
            let refs = self.refs;
            refs.replace_with(cx, |cx| {
                let old = refs.bind(cx);
                let mut v = cx.alloc_vector::<Ref<'_>>(2 * count)?;
                let xs = old.as_vector::<Ref<'_>>().unwrap();
                for i in 0..len {
                    v.set(i, xs.get(i));
                }
                Ok(v.finish().into())
            })?;
        }
        self.nrefs = count;
        let t = self.refs.bind(cx).sexp();
        let v = value.bind(cx).sexp();
        // SAFETY: the rooted table, `count - 1` within it; the store goes
        // through the barrier.
        unsafe { t.set_elt(count - 1, v) };
        Ok(())
    }

    // R: serialize.c:InRefIndex
    fn in_ref_index(&mut self, cx: &mut Cx, flags: i32) -> RResult<i32> {
        let i = flags >> 8;
        if i == 0 { self.int(cx) } else { Ok(i) }
    }

    // R: serialize.c:ReadLENGTH
    fn read_length(&mut self, cx: &mut Cx) -> RResult<usize> {
        let len = self.int(cx)?;
        #[cfg(target_pointer_width = "64")]
        {
            if len < -1 {
                return Err(self.inp.error(cx, "negative serialized length for vector"));
            }
            if len == -1 {
                let len1 = self.int(cx)? as u32;
                let len2 = self.int(cx)? as u32;
                if len1 > 65536 {
                    return Err(self.inp.error(cx, "invalid upper part of serialized vector length"));
                }
                return Ok(((len1 as usize) << 32) + len2 as usize);
            }
            Ok(len as usize)
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            if len < -1 {
                return Err(self.inp.error(cx, "negative serialized length for vector"));
            }
            if len == -1 {
                return Err(self
                    .inp
                    .error(cx, "negative serialized vector length:\nperhaps long vector from 64-bit version of R?"));
            }
            Ok(len as usize)
        }
    }

    // R: serialize.c:InStringVec
    fn in_string_vec<'s>(&mut self, cx: &mut Cx, s: Scope<'s>) -> RResult<Root<'s>> {
        if self.int(cx)? != 0 {
            return Err(self.inp.error(cx, "names in persistent strings are not supported yet"));
        }
        let len = self.int(cx)?;
        let len = usize::try_from(len).map_err(|_| self.inp.error(cx, "negative length vectors are not allowed"))?;
        let o = s.out(cx);
        let v = o.root();
        cx.build(o, |cx| Ok(cx.alloc_vector::<robigo_rtcore::Char<'_>>(len)?.finish().into()))?;
        self.depth += 1;
        for i in 0..len {
            let c = self.read_item(cx)?;
            self.set_string_elt(cx, v, i, c)?;
        }
        self.depth -= 1;
        Ok(v)
    }

    fn set_string_elt(&mut self, cx: &mut Cx, x: Root<'_>, i: usize, c: Sexp) -> RResult<()> {
        // SAFETY: `c` was just read (nothing collected since); `x` rooted.
        unsafe {
            if c.typ() != CHARSXP {
                let t = robigo_rtbuiltins::util::type2char(c.typ());
                return Err(self.inp.error(cx, &format!("Value of SET_STRING_ELT() must be a 'CHARSXP' not a '{t}'")));
            }
            x.bind(cx).sexp().set_elt(i, c);
        }
        Ok(())
    }

    // R: serialize.c:CallHook
    fn call_fn<'s>(&mut self, cx: &mut Cx, s: Scope<'s>, fun: Root<'_>, x: Root<'_>) -> RResult<Root<'s>> {
        if C {
            self.inp.return_buffered(cx);
        }
        self.sync(cx)?;
        let c = s.out(cx);
        let call = c.root();
        cx.build(c, |cx| cx.lang2(fun.bind(cx), x.bind(cx)))?;
        let o = s.out(cx);
        let v = o.root();
        let g = s.root(cx, cx.global_env());
        cx.eval(call, g, o)?;
        Ok(v)
    }

    fn call_named<'s>(
        &mut self,
        cx: &mut Cx,
        s: Scope<'s>,
        name: &[u8],
        args: &[Root<'_>],
        base: bool,
    ) -> RResult<Root<'s>> {
        if C {
            self.inp.return_buffered(cx);
        }
        self.sync(cx)?;
        let f = cx.install_rooted(s, name)?;
        let c = s.out(cx);
        let call = c.root();
        cx.build(c, |cx| {
            let mut l = cx.nil();
            for a in args.iter().rev() {
                l = cx.cons(a.bind(cx), l)?;
            }
            cx.lcons(f.bind(cx), l)
        })?;
        let o = s.out(cx);
        let v = o.root();
        let env = s.root(cx, if base { cx.base_env() } else { cx.global_env() });
        cx.eval(call, env, o)?;
        Ok(v)
    }

    // R: serialize.c:ReadItem_Recursive
    fn read_item_recursive(&mut self, cx: &mut Cx, flags: i32) -> RResult<Sexp> {
        let (t, levs, objf, hasattr, _) = unpack(flags);
        match t {
            NILVALUE_SXP => return Ok(cx.nil().sexp()),
            EMPTYENV_SXP => return Ok(cx.empty_env().sexp()),
            BASEENV_SXP => return Ok(cx.base_env().sexp()),
            GLOBALENV_SXP => return Ok(cx.global_env().sexp()),
            UNBOUNDVALUE_SXP => return Ok(cx.unbound().sexp()),
            MISSINGARG_SXP => return Ok(cx.missing_arg().sexp()),
            BASENAMESPACE_SXP => return Ok(cx.base_namespace().sexp()),
            REFSXP => {
                let i = self.in_ref_index(cx, flags)?;
                return self.get_read_ref(cx, i);
            }
            PERSISTSXP => {
                return cx.scope(|cx, s| {
                    let v = self.in_string_vec(cx, s)?;
                    // R: serialize.c:PersistentRestore (a C API stream's
                    // InPersistHookFunc, or CallHook of unserialize()'s refhook)
                    let x = if self.inp.is_native() {
                        if !self.inp.native_has_hook() {
                            return Err(self.inp.error(cx, "no restore method available"));
                        }
                        let o = s.out(cx);
                        let x = o.root();
                        self.inp.native_restore(cx, v, o)?;
                        x
                    } else {
                        let Some(hook) = self.hook else {
                            return Err(self.inp.error(cx, "no restore method available"));
                        };
                        self.call_fn(cx, s, hook, v)?
                    };
                    self.foreign |= x.bind(cx).sexptype() != ENVSXP;
                    self.add_read_ref(cx, x)?;
                    Ok(x.bind(cx).sexp())
                });
            }
            ALTREP_SXP => return self.altrep(cx, levs, objf),
            PACKAGESXP | NAMESPACESXP => {
                return cx.scope(|cx, s| {
                    let v = self.in_string_vec(cx, s)?;
                    let x = if t == PACKAGESXP {
                        // R_FindPackageEnv: findPackageEnv(info) in base
                        self.call_named(cx, s, b"findPackageEnv", &[v], true)?
                    } else {
                        // R_FindNamespace1: ..getNamespace(info, lastname) in base
                        let name = self.lastname.clone();
                        let o = s.out(cx);
                        let w = o.root();
                        cx.build(o, |cx| cx.mk_string(&name, Encoding::Native))?;
                        self.call_named(cx, s, b"..getNamespace", &[v, w], true)?
                    };
                    // (`registerNamespace` accepts a non-environment)
                    self.foreign |= x.bind(cx).sexptype() != ENVSXP;
                    self.add_read_ref(cx, x)?;
                    Ok(x.bind(cx).sexp())
                });
            }
            _ => {}
        }
        let t = match u8::try_from(t) {
            Ok(t) if t <= OBJSXP => t,
            _ => {
                return match t {
                    CLASSREFSXP => Err(self.inp.error(cx, "this version of R cannot read class references")),
                    GENERICREFSXP => {
                        Err(self.inp.error(cx, "this version of R cannot read generic function references"))
                    }
                    _ => Err(self
                        .inp
                        .error(cx, &format!("ReadItem: unknown type {t}, perhaps written by later version of R"))),
                };
            }
        };
        match t {
            SYMSXP => cx.scope(|cx, s| {
                let pn = self.read_deeper(cx)?;
                // SAFETY: just read.
                let pn = s.root(cx, unsafe { r(cx, pn) });
                let sym = self.install_tr_char(cx, s, pn)?;
                self.add_read_ref(cx, sym)?;
                Ok(sym.bind(cx).sexp())
            }),
            ENVSXP => self.env(cx),
            LISTSXP | LANGSXP | CLOSXP | PROMSXP | DOTSXP => self.read_iterative(cx, flags),
            _ => self.read_other(cx, t, levs, objf, hasattr),
        }
    }

    // R: sysutils.c:installTrChar, names.c:installNoTrChar
    fn install_tr_char<'s>(&mut self, cx: &mut Cx, s: Scope<'s>, pn: Root<'_>) -> RResult<Root<'s>> {
        let c = pn.bind(cx);
        let Some(ch) = c.as_char() else {
            let t = robigo_rtbuiltins::util::type_to_char(c);
            return Err(self.inp.error(cx, &format!("'installTrChar' must be called on a CHARSXP, but got '{t}'")));
        };
        // installTrChar's translation, warning and name checks (Sol S1)
        let (name, w) = match robigo_rtbuiltins::text::install_tr_name(robigo_rtbuiltins::coerce::text(ch), cx.locale())
        {
            Ok((n, w)) => (n.into_owned(), w),
            Err(d) => {
                if C {
                    self.inp.return_buffered(cx);
                }
                return Err(cx.raise(d));
            }
        };
        if let Some(w) = w {
            if C {
                self.inp.return_buffered(cx);
            }
            cx.warning(&w)?;
        }
        let o = s.out(cx);
        let r = o.root();
        cx.build(o, |cx| Ok(cx.install_tr(pn.bind(cx).as_char().unwrap(), &name)?.into()))?;
        Ok(r)
    }

    // R: serialize.c:ReadItem_Iterative
    fn read_iterative(&mut self, cx: &mut Cx, mut flags: i32) -> RResult<Sexp> {
        cx.scope(|cx, s| {
            let first = s.out(cx).root();
            let last = s.out(cx).root();
            let mut have_first = false;
            let nil = cx.nil().sexp();
            loop {
                let (t, levs, objf, hasattr, hastag) = unpack(flags);
                let t = t as u8;
                // SAFETY: nil is immortal; the cell is fresh and rooted
                // before anything else allocates.
                let cell = cx.retry_alloc(|cx| unsafe { cx.alloc_node_raw(t, nil, nil, nil) })?;
                // SAFETY: fresh; nothing collected since.
                unsafe {
                    cell.set_gp(levs);
                    cell.set_object(objf);
                }
                if !have_first {
                    // SAFETY: fresh.
                    first.replace_with(cx, |cx| Ok(unsafe { r(cx, cell) }))?;
                    last.replace_from(cx, first);
                    have_first = true;
                } else {
                    let prev = last.bind(cx).sexp();
                    // SAFETY: `prev` rooted, `cell` fresh: the list's next
                    // cell, now reachable from `first`.
                    unsafe { prev.set_cdr(cell) };
                    // SAFETY: `cell` is reachable from `first` now.
                    last.replace_with(cx, |cx| Ok(unsafe { r(cx, cell) }))?;
                }
                self.depth += 1;
                let mut set_lastname = false;
                if hasattr {
                    let a = self.read_item(cx)?;
                    // SAFETY: rooted cell, just-read value.
                    unsafe { last.bind(cx).sexp().set_attrib(a) };
                }
                if hastag {
                    let tag = self.read_item(cx)?;
                    // SAFETY: as above.
                    unsafe {
                        last.bind(cx).sexp().set_tag(tag);
                        if self.depth == if V { self.init_depth + 1 } else { 1 } && tag.typ() == SYMSXP {
                            self.lastname = tag.sym_name_bytes().to_vec();
                            set_lastname = true;
                        }
                    }
                    if V && self.depth <= 0 {
                        self.trace_tag(cx, tag)?;
                    }
                }
                let car = self.read_item(cx)?;
                // SAFETY: as above.
                unsafe { last.bind(cx).sexp().set_car(car) };
                self.depth -= 1;
                cx.check_c_stack()?;
                // SAFETY: the rooted cell.
                unsafe {
                    let c = last.bind(cx).sexp();
                    if t == CLOSXP && c.tag() == nil {
                        c.set_tag(cx.base_env().sexp());
                    } else if t == PROMSXP && c.tag() == nil {
                        // (a forced promise's PRENV is R_NilValue, which
                        // GNU R's reader also replaces)
                        c.set_tag(cx.base_env().sexp());
                    }
                }
                if set_lastname {
                    self.lastname = b"<unknown>".to_vec();
                }
                flags = self.int(cx)?;
                if !is_cell(flags) {
                    break;
                }
            }
            self.depth += 1;
            let v = self.read_item_recursive(cx, flags)?;
            self.depth -= 1;
            // SAFETY: rooted cell, just-read value.
            unsafe { last.bind(cx).sexp().set_cdr(v) };
            Ok(first.bind(cx).sexp())
        })
    }

    /// An environment (`ENVSXP`): allocated as a blank shell and registered
    /// before its contents are read, then finalized as hashed or unhashed
    /// once `table` is read (`Cx::restore_env`).
    // R: serialize.c:ReadItem_Recursive (ENVSXP)
    fn env(&mut self, cx: &mut Cx) -> RResult<Sexp> {
        let locked = self.int(cx)?;
        cx.scope(|cx, s| {
            let o = s.out(cx);
            let env = o.root();
            cx.build(o, |cx| cx.new_env(cx.nil(), false, 0))?;
            self.add_read_ref(cx, env)?;
            self.depth += 1;
            let mut parts = Vec::with_capacity(4);
            for _ in 0..4 {
                let v = self.read_item(cx)?;
                // SAFETY: just read.
                parts.push(s.root(cx, unsafe { r(cx, v) }));
            }
            self.depth -= 1;
            let (enclos, frame, table, attrib) = (parts[0], parts[1], parts[2], parts[3]);
            cx.restore_env(env, frame, table)?;
            let a = attrib.bind(cx).sexp();
            // SAFETY: the rooted environment and attributes.
            unsafe {
                let e = env.bind(cx).sexp();
                e.set_attrib(a);
                if a != cx.nil().sexp() && has_class(cx, a) {
                    e.set_object(true);
                }
            }
            if locked != 0 {
                cx.lock_environment(env, false)?;
            }
            let enclos = if enclos.bind(cx).sexp() == cx.nil().sexp() { s.root(cx, cx.base_env()) } else { enclos };
            if enclos.bind(cx).sexptype() != ENVSXP {
                return Err(self.inp.error(
                    cx,
                    "robigo: an environment's serialized enclosure that is not an environment is not implemented yet",
                ));
            }
            cx.set_enclos(env, enclos);
            Ok(env.bind(cx).sexp())
        })
    }

    fn scan_record(&mut self, cx: &mut Cx) -> Result<bool, String> {
        if !cx.c_stack_headroom(READ_STACK_BASE) {
            return Err("C stack usage is too close to the limit".into());
        }
        let b = self.inp.in_bytes(cx, 2)?;
        let b = [b[0], b[1]];
        self.inp.fmt = header_format(b).ok_or("unknown input format")?;
        if b[0] == b'\n' {
            self.inp.in_bytes(cx, 1)?;
        }
        let version = self.inp.integer(cx)?;
        self.inp.integer(cx)?;
        self.inp.integer(cx)?;
        match version {
            2 => {}
            3 => {
                let nelen = self.inp.integer(cx)?;
                if !(0..=R_CODESET_MAX).contains(&nelen) {
                    return Err("invalid length of encoding name".into());
                }
                let native = self.inp.string(cx, nelen as usize)?;
                if !native.is_empty() && native != native_encoding(cx).as_bytes() {
                    self.scan_foreign = Some(codeset(&native).is_some());
                }
            }
            _ => return Err("version".into()),
        }
        let flags = self.inp.integer(cx)?;
        if flags & 255 == PROMSXP as i32 {
            return Ok(true);
        }
        self.skip_flags(cx, flags)?;
        Ok(self.runs_code)
    }

    // R: serialize.c:InStringVec
    fn scan_string_vec(&mut self, cx: &mut Cx) -> Result<Option<Vec<Vec<u8>>>, String> {
        if self.inp.integer(cx)? != 0 {
            return Err("names in persistent strings are not supported yet".into());
        }
        let n = self.inp.integer(cx)?;
        let mut v = Vec::new();
        let mut plain = true;
        for _ in 0..n.max(0) {
            let flags = self.inp.integer(cx)?;
            if flags & 255 != CHARSXP as i32 {
                return Err(SET_STRING_ELT_CHARSXP.into());
            }
            let Some(b) = self.scan_char_body(cx, flags)? else {
                plain = false;
                continue;
            };
            plain &= b.is_ascii();
            v.push(b);
        }
        Ok(plain.then_some(v))
    }

    pub(super) fn skip_item(&mut self, cx: &mut Cx) -> Result<(), String> {
        let flags = self.inp.integer(cx)?;
        self.scan_nested(cx, READ_STACK_LEVEL, |rd, cx| rd.skip_flags(cx, flags))
    }

    #[inline]
    fn scan_nested<T>(
        &mut self,
        cx: &mut Cx,
        level: usize,
        f: impl FnOnce(&mut Self, &mut Cx) -> Result<T, String>,
    ) -> Result<T, String> {
        if !self.scanning {
            return f(self, cx);
        }
        self.scan_stack += level;
        if self.scan_stack > self.scan_probed {
            if !cx.c_stack_headroom(READ_STACK_BASE + self.scan_stack) {
                return Err("C stack usage is too close to the limit".into());
            }
            self.scan_probed = self.scan_stack;
        }
        let v = f(self, cx)?;
        self.scan_stack -= level;
        Ok(v)
    }

    fn skip_flags(&mut self, cx: &mut Cx, mut flags: i32) -> Result<(), String> {
        loop {
            let (t, _, _, hasattr, hastag) = unpack(flags);
            match t {
                NILVALUE_SXP | EMPTYENV_SXP | BASEENV_SXP | GLOBALENV_SXP | UNBOUNDVALUE_SXP | MISSINGARG_SXP
                | BASENAMESPACE_SXP => return Ok(()),
                REFSXP => {
                    let i = if flags >> 8 == 0 { self.inp.integer(cx)? } else { flags >> 8 };
                    // (get_read_ref's "reference index out of range")
                    if self.scanning && !(1..=self.scan_refs.len() as i64).contains(&(i as i64)) {
                        return Err("reference index out of range".into());
                    }
                    return Ok(());
                }
                NAMESPACESXP if self.scanning => {
                    // (..getNamespace(info): a registered namespace, by
                    // info[1], runs nothing a user sees)
                    let names = self.scan_string_vec(cx)?;
                    let registered = names.as_ref().and_then(|n| n.first()).is_some_and(|name| {
                        // SAFETY: the registry is a live environment, its
                        // binding's value a live object.
                        unsafe {
                            let ns = crate::cenv::binding_value(cx, cx.namespace_registry().sexp(), name);
                            matches!(ns, Ok(Some(e)) if e.typ() == ENVSXP)
                        }
                    });
                    self.runs_code |= !registered;
                    self.scan_refs.push(None);
                    return Ok(());
                }
                PERSISTSXP | PACKAGESXP | NAMESPACESXP => {
                    self.runs_code |= self.scanning;
                    self.skip_string_vec(cx)?;
                    if self.scanning {
                        self.scan_refs.push(None);
                    }
                    return Ok(());
                }
                ALTREP_SXP if self.scanning => return self.scan_altrep(cx),
                ALTREP_SXP => {
                    for _ in 0..3 {
                        self.skip_item(cx)?;
                    }
                    return Ok(());
                }
                _ => {}
            }
            let Ok(t) = u8::try_from(t) else { return Err("unknown type".into()) };
            match t {
                SYMSXP if self.scanning => {
                    let name = self.scan_char(cx)?;
                    // (installTrChar errors for a name that is no string,
                    // empty or longer than MAXIDSIZE; a name NA or not
                    // ASCII it may translate, with a warning for what does
                    // not translate: "runs code" for these too, more than
                    // the read needs, as a name in base is ASCII)
                    self.runs_code |= !name.as_ref().is_some_and(|n| {
                        !n.is_empty() && n.len() <= robigo_rtbuiltins::text::MAXIDSIZE && n.is_ascii()
                    });
                    self.scan_refs.push(name);
                    return Ok(());
                }
                SYMSXP => return self.skip_item(cx),
                // (the reader's restore_env refuses frames and tables of
                // shapes GNU R reads: an environment is the compile's to
                // leave to cmp.R. makeLazyLoadDB writes every environment
                // other than a namespace's or a package's as a persistent
                // name, so a lazy-load record holds none.)
                ENVSXP => return Err("an environment".into()),
                LISTSXP | LANGSXP | CLOSXP | PROMSXP | DOTSXP => {
                    if hasattr {
                        self.skip_item(cx)?;
                    }
                    if hastag {
                        self.skip_item(cx)?;
                    }
                    self.skip_item(cx)?;
                    flags = self.inp.integer(cx)?;
                    // (read_iterative reads a tail that is no cell one
                    // level down: a compact sequence there is materialized)
                    if self.scanning && !is_cell(flags) {
                        return self.scan_nested(cx, READ_STACK_LEVEL, |rd, cx| rd.skip_flags(cx, flags));
                    }
                    continue;
                }
                EXTPTRSXP => {
                    if self.scanning {
                        self.scan_refs.push(None);
                    }
                    self.skip_item(cx)?;
                    self.skip_item(cx)?;
                }
                WEAKREFSXP => {
                    if self.scanning {
                        self.scan_refs.push(None);
                    }
                }
                OBJSXP => {}
                SPECIALSXP | BUILTINSXP => {
                    let n = self.inp.integer(cx)?;
                    if self.scanning {
                        if n < 0 {
                            return Err("invalid length".into());
                        }
                        let name = self.inp.string(cx, n as usize)?;
                        // (`read_other`'s error for a primitive robigo-rt has not)
                        if !crate::prims::state(cx).defs.iter().any(|d| d.name.as_bytes() == &name[..]) {
                            return Err("a primitive not implemented".into());
                        }
                    } else if n > 0 {
                        self.inp.skip_string(cx, n as usize)?;
                    }
                }
                CHARSXP if self.scanning => {
                    self.scan_char_body(cx, flags)?;
                    return Ok(());
                }
                CHARSXP => {
                    let n = self.inp.integer(cx)?;
                    if n >= 0 {
                        self.inp.skip_string(cx, n as usize)?;
                    }
                }
                LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP | STRSXP | VECSXP | EXPRSXP => {
                    let n = self.skip_length(cx)?;
                    self.skip_vector_body(cx, t, n)?;
                }
                BCODESXP => {
                    // (ReadBC's `allocVector(VECSXP, reps)`: a count no
                    // record has the BCREPDEFs for is the scan's "runs
                    // code", an allocation it does not promise)
                    let reps = self.inp.integer(cx)?;
                    let reps = match usize::try_from(reps) {
                        Ok(n) if !self.scanning || n <= self.inp.remaining() => n,
                        _ if self.scanning => return Err("a count of shared cells the record cannot hold".into()),
                        _ => 0,
                    };
                    // (read_other reads byte code bcEval does not run as
                    // its first constant, which the fetch evaluates if it
                    // is a promise: "runs code" for any such item, more
                    // than a constant there needs. ReadBC's frames, and
                    // ReadBC1's and ReadBCConsts' with their scopes, are a
                    // level of the read's stack more.)
                    let runs = self.scan_nested(cx, READ_STACK_LEVEL, |rd, cx| rd.skip_bc1(cx, reps))?;
                    if !runs && self.scanning {
                        return Err("byte code this R does not run".into());
                    }
                }
                _ => return Err("unknown type".into()),
            }
            if hasattr {
                self.skip_item(cx)?;
            }
            return Ok(());
        }
    }

    fn skip_vector_body(&mut self, cx: &mut Cx, t: u8, n: usize) -> Result<(), String> {
        match (t, self.inp.fmt) {
            // by GNU R's blocks: a C stream's reads are its InBytes calls,
            // which the reader then takes from the look-ahead's buffer
            (LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP, Format::Xdr | Format::Binary) => {
                let mut left = n;
                while left > 0 {
                    let this = CHUNK_SIZE.min(left);
                    self.inp.in_bytes(cx, this * elt_width(t))?;
                    left -= this;
                }
            }
            (LGLSXP | INTSXP, _) => {
                for _ in 0..n {
                    self.inp.integer(cx)?;
                }
            }
            (REALSXP, _) => {
                for _ in 0..n {
                    self.inp.real(cx)?;
                }
            }
            (CPLXSXP, _) => {
                for _ in 0..2 * n {
                    self.inp.real(cx)?;
                }
            }
            (RAWSXP, _) => {
                for _ in 0..n {
                    self.inp.hex_byte(cx)?;
                }
            }
            (STRSXP, _) if self.scanning => {
                for _ in 0..n {
                    let flags = self.inp.integer(cx)?;
                    if flags & 255 != CHARSXP as i32 {
                        return Err(SET_STRING_ELT_CHARSXP.into());
                    }
                    self.scan_char_body(cx, flags)?;
                }
            }
            _ => {
                for _ in 0..n {
                    self.skip_item(cx)?;
                }
            }
        }
        Ok(())
    }

    fn scan_char(&mut self, cx: &mut Cx) -> Result<Option<Vec<u8>>, String> {
        let flags = self.inp.integer(cx)?;
        if flags & 255 != CHARSXP as i32 {
            return Err("a symbol's name that is no CHARSXP".into());
        }
        self.scan_char_body(cx, flags)
    }

    /// A CHARSXP's length, bytes and attributes (its `flags` read), as
    /// `read_other` takes them: None for NA; Err for a length the reader
    /// refuses, and for bytes with a NUL (mk_char's "embedded nul in
    /// string"). An unmarked string of a stream in a foreign encoding sets
    /// `runs_code` where read_char's translation can fail or warn: any, for
    /// an encoding it does not know; one not ASCII, for one it knows (more
    /// than the read needs: latin1 to UTF-8 always converts).
    // R: serialize.c:ReadItem_Recursive (CHARSXP), envir.c:mkCharLenCE
    fn scan_char_body(&mut self, cx: &mut Cx, flags: i32) -> Result<Option<Vec<u8>>, String> {
        let len = self.inp.integer(cx)?;
        if len < -1 {
            return Err("invalid length".into());
        }
        let b = if len == -1 { None } else { Some(self.inp.string(cx, len as usize)?) };
        if b.as_ref().is_some_and(|b| b.contains(&0)) {
            return Err("embedded nul in string".into());
        }
        // (read_char translates an unmarked string from a foreign encoding:
        // an encoding it does not know is its error, and a string not
        // ASCII may not translate, with a warning; ASCII from a known one
        // translates as it is)
        if let Some(known) = self.scan_foreign
            && super::marked_encoding(unpack(flags).1).is_none()
            && b.as_ref().is_some_and(|b| !known || !b.is_ascii())
        {
            self.runs_code = true;
        }
        if unpack(flags).3 {
            self.skip_item(cx)?;
        }
        Ok(b)
    }

    /// [`record_runs_code`]'s `ALTREP_SXP`: what [`Reader::altrep`] reads,
    /// checked as it checks it: the class info `list(class, package,
    /// type)` (two symbols, or references to symbols read before, and an
    /// integer) one of robigo-rt's own classes
    /// ([`robigo_rtcore::altrep::own::OwnClass::from_names`], the reader's
    /// table), and its state one [`altrep_state_readable`] admits; then the
    /// attributes. Anything else is Err: GNU R would look the class up (and
    /// maybe load its package) and call its method, robigo-rt's reader
    /// raises an error; the fetch is cmp.R's to force.
    // R: serialize.c:ReadItem_Recursive (ALTREP_SXP), InRefIndex
    fn scan_altrep(&mut self, cx: &mut Cx) -> Result<(), String> {
        let refuse = || Err("an ALTREP object the reader does not read".to_string());
        let mut names: Vec<Vec<u8>> = Vec::with_capacity(2);
        let mut ty = None;
        for k in 0..3 {
            let (t, _, _, hasattr, hastag) = unpack(self.inp.integer(cx)?);
            if t != LISTSXP as i32 || hasattr || hastag {
                return refuse();
            }
            let flags = self.inp.integer(cx)?;
            let (t, ..) = unpack(flags);
            if k < 2 {
                let name = match t {
                    x if x == SYMSXP as i32 => {
                        let name = self.scan_char(cx)?;
                        self.scan_refs.push(name.clone());
                        name
                    }
                    REFSXP => {
                        let i = if flags >> 8 == 0 { self.inp.integer(cx)? } else { flags >> 8 };
                        // (widened first, as get_read_ref: an index of
                        // i32::MIN is out of range, not an overflow)
                        usize::try_from(i as i64 - 1).ok().and_then(|i| self.scan_refs.get(i).cloned()).flatten()
                    }
                    _ => None,
                };
                let Some(name) = name else { return refuse() };
                names.push(name);
            } else {
                if t != INTSXP as i32 || self.skip_length(cx)? != 1 {
                    return refuse();
                }
                ty = Some(self.inp.integer(cx)?);
                if unpack(flags).3 {
                    self.skip_item(cx)?;
                }
            }
        }
        if self.inp.integer(cx)? & 255 != NILVALUE_SXP {
            return refuse();
        }
        let ty = ty.and_then(|t| u8::try_from(t).ok());
        if ty.is_none_or(|t| {
            robigo_rtcore::altrep::own::OwnClass::from_names(&names[0], &names[1], t)
                .is_none_or(|c| !c.is_compact_seq())
        }) {
            return refuse();
        }
        let flags = self.inp.integer(cx)?;
        let (t, _, _, hasattr, _) = unpack(flags);
        let Ok(t) = u8::try_from(t) else { return refuse() };
        if !matches!(t, INTSXP | REALSXP) {
            return refuse();
        }
        let n = self.skip_length(cx)?;
        if !altrep_state_readable(t, n) {
            return refuse();
        }
        // c(n, n1, inc), as the reader takes them: compact_unserialize's
        // error for an increment other than 1 or -1; a sequence inside
        // another object is materialized (SCAN_MATERIALIZE_MAX)
        let mut st = [0.0; 3];
        for x in &mut st {
            *x = if t == INTSXP { self.inp.integer(cx)? as f64 } else { self.inp.real(cx)? };
        }
        if st[2] != 1.0 && st[2] != -1.0 {
            return refuse();
        }
        if self.scan_stack > 0 {
            // (a negative length the reader takes as 0; NaN, which it
            // also does, is refused: a conservative answer)
            self.scan_materialized += if st[0] < 0.0 { 0.0 } else { st[0] };
            if !(self.scan_materialized <= SCAN_MATERIALIZE_MAX) {
                return refuse();
            }
        }
        self.skip_vector_body(cx, t, n - 3)?;
        if hasattr {
            self.skip_item(cx)?;
        }
        self.skip_item(cx)
    }

    fn skip_length(&mut self, cx: &mut Cx) -> Result<usize, String> {
        let len = self.inp.integer(cx)?;
        #[cfg(target_pointer_width = "64")]
        if len == -1 {
            let a = self.inp.integer(cx)? as u32 as usize;
            let b = self.inp.integer(cx)? as u32 as usize;
            // (read_length's error)
            if a > 65536 {
                return Err("invalid upper part of serialized vector length".into());
            }
            return Ok((a << 32) + b);
        }
        usize::try_from(len).map_err(|_| "negative length".into())
    }

    fn skip_string_vec(&mut self, cx: &mut Cx) -> Result<(), String> {
        self.inp.integer(cx)?;
        let n = self.inp.integer(cx)?;
        for _ in 0..n.max(0) {
            self.skip_item(cx)?;
        }
        Ok(())
    }

    /// Byte code (`reps` its shared cells' count); for the scan, Err for
    /// what the reader refuses: code `R_bcEncode` does not encode
    /// ([`Reader::scan_bc_code`]), a negative count of constants, a shared
    /// cell's index outside `reps` or of another type
    /// ([`Reader::skip_bc_lang`]).
    ///
    /// The scan's answer whether bcEval runs the code
    /// ([`robigo_rtbuiltins::bytecode::encoded_runs`]); true for the skip.
    // R: serialize.c:ReadBC1, ReadBCConsts (the grammar)
    fn skip_bc1(&mut self, cx: &mut Cx, reps: usize) -> Result<bool, String> {
        let runs = if self.scanning {
            self.scan_nested(cx, READ_STACK_LEVEL, |rd, cx| rd.scan_bc_code(cx))?
        } else {
            self.skip_item(cx)?;
            true
        };
        let n = self.inp.integer(cx)?;
        if self.scanning && n < 0 {
            return Err("negative length vectors are not allowed".into());
        }
        for _ in 0..n.max(0) {
            let t = self.inp.integer(cx)?;
            match t {
                x if x == BCODESXP as i32 => {
                    self.scan_nested(cx, READ_STACK_LEVEL, |rd, cx| rd.skip_bc1(cx, reps))?;
                }
                x if x == LANGSXP as i32 || x == LISTSXP as i32 => self.skip_bc_lang(cx, t, reps)?,
                BCREPDEF | BCREPREF | ATTRLANGSXP | ATTRLISTSXP => self.skip_bc_lang(cx, t, reps)?,
                _ => self.skip_item(cx)?,
            }
        }
        Ok(runs)
    }

    /// [`Reader::skip_bc1`]'s code vector, for the scan: an integer vector
    /// `R_bcEncode` encodes, or R_NilValue (empty code). The reader also
    /// takes a logical or double vector, which byte code GNU R writes never
    /// is: Err, as for the rest. Whether bcEval runs the code.
    // R: serialize.c:ReadBC1, eval.c:R_bcEncode
    fn scan_bc_code(&mut self, cx: &mut Cx) -> Result<bool, String> {
        let flags = self.inp.integer(cx)?;
        let (t, _, _, hasattr, _) = unpack(flags);
        if t == NILVALUE_SXP {
            return Ok(false);
        }
        if t != INTSXP as i32 {
            return Err("byte code not an integer vector".into());
        }
        let n = self.skip_length(cx)?;
        if n > self.inp.remaining() {
            return Err("byte code longer than its record".into());
        }
        let mut code = std::mem::take(&mut self.scan_code);
        code.clear();
        code.resize(n, 0);
        self.inp.ints_into(cx, &mut code)?;
        let ok = robigo_rtbuiltins::bytecode::encodes(&code);
        let runs = robigo_rtbuiltins::bytecode::encoded_runs(&code);
        self.scan_code = code;
        if !ok {
            return Err("unknown instruction code".into());
        }
        if hasattr {
            self.skip_item(cx)?;
        }
        Ok(runs)
    }

    // R: serialize.c:ReadBCLang (the grammar)
    fn skip_bc_lang(&mut self, cx: &mut Cx, t: i32, reps: usize) -> Result<(), String> {
        self.scan_nested(cx, READ_BC_LANG_LEVEL, |rd, cx| rd.skip_bc_lang_cell(cx, t, reps))
    }

    // R: serialize.c:ReadBCLang (the grammar), memory.c:VECTOR_ELT,
    // SET_VECTOR_ELT (a shared cell's index)
    fn skip_bc_lang_cell(&mut self, cx: &mut Cx, mut t: i32, reps: usize) -> Result<(), String> {
        let rep_ok = |rd: &Self, i: i32| !rd.scanning || usize::try_from(i).is_ok_and(|i| i < reps);
        if t == BCREPREF {
            let i = self.inp.integer(cx)?;
            if !rep_ok(self, i) {
                return Err("attempt access index in VECTOR_ELT".into());
            }
            return Ok(());
        }
        if t == BCREPDEF || t == LANGSXP as i32 || t == LISTSXP as i32 || t == ATTRLANGSXP || t == ATTRLISTSXP {
            if t == BCREPDEF {
                let i = self.inp.integer(cx)?;
                if !rep_ok(self, i) {
                    return Err("attempt to set index in SET_VECTOR_ELT".into());
                }
                t = self.inp.integer(cx)?;
                // (read_bc_lang's error for a shared cell of another type)
                let cell = t == LANGSXP as i32 || t == LISTSXP as i32 || t == ATTRLANGSXP || t == ATTRLISTSXP;
                if self.scanning && !cell {
                    return Err("a shared cell of byte code not a language or pairlist cell".into());
                }
            }
            if t == ATTRLANGSXP || t == ATTRLISTSXP {
                self.skip_item(cx)?;
            }
            self.skip_item(cx)?;
            let a = self.inp.integer(cx)?;
            self.skip_bc_lang(cx, a, reps)?;
            let d = self.inp.integer(cx)?;
            return self.skip_bc_lang(cx, d, reps);
        }
        self.skip_item(cx)
    }

    /// `ALTREP_SXP`: the class info, state and attributes, then the class's
    /// `UnserializeEX`: base's compact sequences are robigo-rt's own classes
    /// (`robigo_rtcore::altrep::own`); any other class is not implemented
    /// yet. A compact sequence read inside another object is materialized
    /// (its serialized state is its info all the same), so code that reads
    /// that object's elements finds their data.
    // R: serialize.c:ReadItem_Recursive (ALTREP_SXP), altrep.c:ALTREP_UNSERIALIZE_EX,
    // altrep_UnserializeEX_default, altclasses.c:compact_intseq_Unserialize,
    // compact_realseq_Unserialize
    fn altrep(&mut self, cx: &mut Cx, levs: u16, objf: bool) -> RResult<Sexp> {
        cx.scope(|cx, s| {
            self.depth += 1;
            let mut parts = Vec::with_capacity(3);
            for _ in 0..3 {
                let v = self.read_item(cx)?;
                // SAFETY: just read.
                parts.push(s.root(cx, unsafe { r(cx, v) }));
            }
            self.depth -= 1;
            let (info, state, attr) = (parts[0], parts[1], parts[2]);
            let names = |cx: &Cx| -> Option<(Vec<u8>, Vec<u8>, u8)> {
                let i = info.bind(cx).as_cons()?;
                let c = i.car().as_sym()?.name_bytes().to_vec();
                let rest = i.cdr().as_cons()?;
                let p = rest.car().as_sym()?.name_bytes().to_vec();
                let t = rest.cdr().as_cons()?.car().as_scalar::<i32>()?;
                Some((c, p, t as u8))
            };
            let Some((cls, pkg, t)) = names(cx) else {
                return Err(self.inp.error(cx, "cannot unserialize this ALTREP object"));
            };
            // R: altclasses.c: wrapper_UnserializeEX (base's wrap_* ALTREP classes)
            if pkg == b"base"
                && matches!(
                    cls.as_slice(),
                    b"wrap_integer"
                        | b"wrap_real"
                        | b"wrap_logical"
                        | b"wrap_string"
                        | b"wrap_complex"
                        | b"wrap_raw"
                        | b"wrap_list"
                )
            {
                let inner = state.bind(cx).as_cons().map(|c| s.root(cx, c.car()));
                let Some(inner) = inner else {
                    return Err(self.inp.error(cx, "cannot unserialize this ALTREP object"));
                };
                let res = s.capture(cx, |cx, o| {
                    if attr.bind(cx).sexptype() != NILSXP || objf {
                        cx.shallow_duplicate(inner, o)
                    } else {
                        o.set(cx, inner.bind(cx));
                        Ok(())
                    }
                })?;
                if attr.bind(cx).sexptype() != NILSXP {
                    let pairs: Vec<_> = {
                        let mut v = Vec::new();
                        let mut c = attr.bind(cx).as_cons();
                        while let Some(cell) = c {
                            if let Some(sym) = cell.tag().as_sym() {
                                v.push((s.root(cx, sym.as_ref()), s.root(cx, cell.car())));
                            }
                            c = cell.cdr().as_cons();
                        }
                        v
                    };
                    for (tag, val) in pairs {
                        cx.install_attrib(res, tag, val)?;
                    }
                }
                if objf {
                    cx.set_object_bit(res, true);
                }
                let _ = levs;
                return Ok(res.bind(cx).sexp());
            }
            // R: altclasses.c:deferred_string_Unserialize (base::deferred_string)
            if pkg == b"base" && cls.as_slice() == b"deferred_string" && t == STRSXP {
                let (arg, ds_info) = match state.bind(cx).as_cons() {
                    Some(c) => (s.root(cx, c.car()), Some(s.root(cx, c.cdr()))),
                    // R <= 4.4 serialized the data vector itself as the state.
                    None => (s.root(cx, state.bind(cx)), None),
                };
                if !matches!(arg.bind(cx).sexptype(), INTSXP | REALSXP) {
                    return Err(self.inp.error(cx, "cannot unserialize this ALTREP object"));
                }
                // Normalize stream-supplied info to the documented shape:
                // NIL cdr (or a non-INTSXP payload) rebuilds scipen/OutDec
                // from current options, like the legacy (`None`) branch.
                let ds_info = match ds_info {
                    Some(i) if i.bind(cx).sexptype() == INTSXP => Some(i),
                    _ => None,
                };
                let res = s.capture(cx, |cx, o| cx.new_deferred_string_with_info(arg, ds_info, o))?;
                if attr.bind(cx).sexptype() != NILSXP {
                    let pairs: Vec<_> = {
                        let mut v = Vec::new();
                        let mut c = attr.bind(cx).as_cons();
                        while let Some(cell) = c {
                            if let Some(sym) = cell.tag().as_sym() {
                                v.push((s.root(cx, sym.as_ref()), s.root(cx, cell.car())));
                            }
                            c = cell.cdr().as_cons();
                        }
                        v
                    };
                    for (tag, val) in pairs {
                        cx.install_attrib(res, tag, val)?;
                    }
                }
                if objf {
                    cx.set_object_bit(res, true);
                }
                let _ = levs;
                return Ok(res.bind(cx).sexp());
            }
            let Some(class) =
                robigo_rtcore::altrep::own::OwnClass::from_names(&cls, &pkg, t).filter(|c| c.is_compact_seq())
            else {
                // Package ALTREP: R: altrep.c:ALTREP_UNSERIALIZE_EX
                let (csym, psym) = {
                    let i = info.bind(cx).as_cons().unwrap();
                    let rest = i.cdr().as_cons().unwrap();
                    (s.root(cx, i.car()), s.root(cx, rest.car()))
                };
                let mut found = cx.lookup_altrep_class(csym.bind(cx), psym.bind(cx)).map(|c| s.root(cx, c));
                if found.is_none() {
                    // R: altrep.c:ALTREP_UNSERIALIZE_CLASS: call getNamespace(pname)
                    // inside tryCatch(..., error = function(e) NULL), propagating any
                    // non-error exit (interrupt/restart), then retry the registry lookup.
                    cx.scope(|cx, ns_s| {
                        let pname = ns_s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let ch = psym.bind(cx).as_sym().unwrap().name(cx);
                                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                                v.set(0, ch);
                                Ok(v.finish().into())
                            })
                        })?;
                        let try_catch =
                            ns_s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"tryCatch")?.into())))?;
                        let get_ns =
                            ns_s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"getNamespace")?.into())))?;
                        let err_sym = ns_s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"error")?.into())))?;
                        let fn_sym =
                            ns_s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"function")?.into())))?;
                        let e_sym = ns_s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"e")?.into())))?;
                        let call = ns_s.capture(cx, |cx, o| {
                            cx.build(o, |cx| {
                                let nil = cx.nil();
                                let miss = cx.missing_arg();
                                let formals = cx.cons_tagged(miss, nil, e_sym.bind(cx).as_sym().unwrap())?;
                                let fn_args = cx.cons(formals, cx.cons(nil, nil)?)?;
                                let handler = cx.lcons(fn_sym.bind(cx), fn_args)?;
                                let ns_call = cx.lcons(get_ns.bind(cx), cx.cons(pname.bind(cx), nil)?)?;
                                let tc_args = cx.cons(
                                    ns_call,
                                    cx.cons_tagged(handler, nil, err_sym.bind(cx).as_sym().unwrap())?,
                                )?;
                                cx.lcons(try_catch.bind(cx), tc_args)
                            })
                        })?;
                        let base = ns_s.root(cx, cx.base_env());
                        let out = ns_s.out(cx);
                        crate::eval(cx, call, base, out)
                    })?;
                    found = cx.lookup_altrep_class(csym.bind(cx), psym.bind(cx)).map(|c| s.root(cx, c));
                }
                let Some(class_root) = found else {
                    match t {
                        LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP | EXPRSXP => {
                            let msg = format!(
                                "cannot unserialize ALTVEC object of class '{}' from package '{}'; returning length zero vector",
                                String::from_utf8_lossy(&cls),
                                String::from_utf8_lossy(&pkg)
                            );
                            cx.warning(&msg)?;
                            // SAFETY: allocating an empty standard vector of type `t`.
                            return cx.retry_alloc(|cx| cx.alloc_vector_raw(t, 0));
                        }
                        _ => return Err(self.inp.error(cx, "cannot unserialize this ALTREP object")),
                    }
                };
                // SAFETY: `class_root` is a registered ALTREP class object.
                let rtype = unsafe { robigo_rtcore::altrep::class_base_type(class_root.bind(cx).sexp()) };
                if t != rtype {
                    let msg = format!(
                        "serialized class '{}' from package '{}' has type {}; registered class has type {}",
                        String::from_utf8_lossy(&cls),
                        String::from_utf8_lossy(&pkg),
                        robigo_rtbuiltins::util::sexptype2char(t),
                        robigo_rtbuiltins::util::sexptype2char(rtype),
                    );
                    cx.warning(&msg)?;
                }
                let res = s.capture(cx, |cx, o| cx.altrep_unserialize_ex(class_root, state, attr, objf, levs, o))?;
                return Ok(res.bind(cx).sexp());
            };
            // COMPACT_INTSEQ_SERIALIZED_STATE_*: an INTSXP or REALSXP of three
            let seq = |cx: &Cx| -> Option<(f64, f64, f64)> {
                let st = state.bind(cx);
                if !altrep_state_readable(st.sexptype(), st.len().unwrap_or(0)) {
                    return None;
                }
                match st.view() {
                    View::Real(v) if v.len() >= 3 => Some((v.get(0), v.get(1), v.get(2))),
                    View::Int(v) if v.len() >= 3 => Some((v.get(0) as f64, v.get(1) as f64, v.get(2) as f64)),
                    _ => None,
                }
            };
            let Some((n, n1, inc)) = seq(cx) else {
                return Err(self.inp.error(cx, "robigo: a compact sequence's serialized state is not understood"));
            };
            let o = s.out(cx);
            let v = o.root();
            cx.compact_unserialize(class, n as usize, n1, inc, o)?;
            // altrep_UnserializeEX_default: SET_ATTRIB, SET_OBJECT, SETLEVELS
            // SAFETY: the rooted object and attributes.
            unsafe {
                let x = v.bind(cx).sexp();
                x.set_attrib(attr.bind(cx).sexp());
                x.set_object(objf);
                x.set_gp(levs);
            }
            Ok(v.bind(cx).sexp())
        })
    }

    /// A LGLSXP, INTSXP, REALSXP, CPLXSXP or RAWSXP of `len` elements
    /// from a C API stream, as GNU R reads it: the vector made first, then
    /// its elements by blocks of `CHUNK_SIZE` (8096), one `InBytes` call
    /// each in the binary formats. The stream's reads run C code, which may
    /// collect: the vector is rooted across them, and each block is read
    /// into the stream's buffer (or decoded, ascii) before it is copied in.
    // R: serialize.c:InIntegerVec, InRealVec, InComplexVec, ReadItem_Recursive (RAWSXP)
    fn native_vector(&mut self, cx: &mut Cx, t: u8, len: usize) -> RResult<Sexp> {
        let width = elt_width(t);
        cx.scope(|cx, s| {
            let v = cx.retry_alloc(|cx| cx.alloc_vector_raw(t, len))?;
            // SAFETY: fresh, of `len` elements of `t`, filled below before
            // it is read.
            let x = s.root(cx, unsafe { r(cx, v) });
            let binary = matches!(self.inp.fmt, Format::Binary | Format::Xdr);
            let mut done = 0;
            while done < len {
                let this = CHUNK_SIZE.min(len - done);
                let res = if binary {
                    self.inp.prefetch(cx, this * width).and_then(|()| {
                        // SAFETY: the rooted vector's elements `done..done + this`;
                        // the block is in the stream's buffer, so these reads
                        // run no C code.
                        unsafe {
                            let data = x.bind(cx).sexp().std_data();
                            match t {
                                LGLSXP | INTSXP => self
                                    .inp
                                    .ints_into(cx, std::slice::from_raw_parts_mut((data as *mut i32).add(done), this)),
                                REALSXP => self
                                    .inp
                                    .reals_into(cx, std::slice::from_raw_parts_mut((data as *mut f64).add(done), this)),
                                CPLXSXP => self.inp.reals_into(
                                    cx,
                                    std::slice::from_raw_parts_mut((data as *mut f64).add(2 * done), 2 * this),
                                ),
                                _ => self.inp.in_bytes(cx, this).map(|b| {
                                    std::ptr::copy_nonoverlapping(b.as_ptr(), data.add(done), this);
                                }),
                            }
                        }
                    })
                } else {
                    self.native_ascii_elements(cx, t, this, width).map(|b| {
                        // SAFETY: the rooted vector's bytes for elements
                        // `done..done + this`, read after the block's reads.
                        unsafe {
                            let data = x.bind(cx).sexp().std_data();
                            std::ptr::copy_nonoverlapping(b.as_ptr(), data.add(done * width), b.len());
                        }
                    })
                };
                if let Err(m) = res {
                    return Err(self.inp.error(cx, &m));
                }
                done += this;
            }
            Ok(x.bind(cx).sexp())
        })
    }

    /// The elements of an atomic vector of type `t` and length `len` read
    /// from a C API stream in an ascii format, as the vector holds them
    /// (native-endian), before the vector is made: the stream's reads run
    /// C code, which may collect.
    // R: serialize.c:InIntegerVec, InRealVec, InComplexVec, ReadItem_Recursive (RAWSXP)
    fn native_ascii_elements(&mut self, cx: &mut Cx, t: u8, len: usize, width: usize) -> Result<Vec<u8>, String> {
        let mut b = Vec::new();
        // the decoded size is known: one allocation, unless a length read
        // from the stream asks for more than there is (then the reads below
        // meet the stream's end, as without the reservation)
        let _ = b.try_reserve_exact(len.saturating_mul(width));
        match t {
            LGLSXP | INTSXP => {
                for _ in 0..len {
                    b.extend_from_slice(&self.inp.integer(cx)?.to_ne_bytes());
                }
            }
            REALSXP | CPLXSXP => {
                for _ in 0..(if t == CPLXSXP { 2 * len } else { len }) {
                    b.extend_from_slice(&self.inp.real(cx)?.to_ne_bytes());
                }
            }
            _ => {
                for _ in 0..len {
                    b.push(self.inp.hex_byte(cx)?);
                }
            }
        }
        Ok(b)
    }

    // R: serialize.c:ReadItem_Recursive (default)
    fn read_other(&mut self, cx: &mut Cx, t: u8, levs: u16, objf: bool, hasattr: bool) -> RResult<Sexp> {
        if t == CHARSXP && !hasattr {
            let length = self.int(cx)?;
            if length < -1 {
                return Err(self.inp.error(cx, "invalid length"));
            }
            let c = if length == -1 {
                cx.na_string().as_ref().sexp()
            } else if C && self.inp.has_pending() {
                let buf = self.string(cx, length as usize)?;
                self.read_char(cx, &buf, levs)?
            } else {
                let res = match self.inp.string_cow(cx, length as usize) {
                    Ok((cow, pending)) => {
                        if C && pending {
                            let buf = cow.into_owned();
                            self.sync(cx)?;
                            Ok(self.read_char(cx, &buf, levs)?)
                        } else if let Some(c) =
                            read_char_bytes_fast(cx, &cow, levs, &self.native, &mut self.nat2nat, &mut self.nat2utf8)?
                        {
                            Ok(c)
                        } else {
                            let buf = cow.into_owned();
                            if C {
                                self.inp.return_buffered(cx);
                            }
                            read_char_bytes_convert(cx, &buf, &self.native, &mut self.nat2nat, &mut self.nat2utf8)
                        }
                    }
                    Err(m) => Err(CharErr::Stream(m)),
                };
                match res {
                    Ok(c) => c,
                    Err(CharErr::R(e)) => return Err(e),
                    Err(CharErr::Stream(m)) => return Err(self.inp.error(cx, &m)),
                }
            };
            let _ = objf;
            return Ok(c);
        }
        cx.scope(|cx, s| {
            let nil = cx.nil().sexp();
            let x: Root<'_> = match t {
                EXTPTRSXP => {
                    // SAFETY: an EXTPTRSXP's car is its address, cleared below.
                    let p = cx.retry_alloc(|cx| unsafe { cx.alloc_node_raw(EXTPTRSXP, nil, nil, nil) })?;
                    // SAFETY: fresh.
                    unsafe { p.set_extptr_addr(std::ptr::null_mut()) };
                    // SAFETY: fresh, nothing collected since.
                    let x = s.root(cx, unsafe { r(cx, p) });
                    self.add_read_ref(cx, x)?;
                    self.depth += 1;
                    let prot = self.read_item(cx)?;
                    // SAFETY: rooted, just read.
                    unsafe { x.bind(cx).sexp().set_cdr(prot) };
                    let tag = self.read_item(cx)?;
                    // SAFETY: as above.
                    unsafe { x.bind(cx).sexp().set_tag(tag) };
                    self.depth -= 1;
                    x
                }
                WEAKREFSXP => {
                    robigo_inputs::volatile(
                        robigo_inputs::Kind::WeakRef,
                        robigo_inputs::Why::blocks("a weak reference read by unserialize()"),
                    );
                    let mut retried = false;
                    let w = loop {
                        // SAFETY: nil is immortal; the reference is rooted by
                        // the collector's list.
                        match unsafe { cx.new_weak_ref_raw(nil, nil, nil, false) } {
                            Ok(w) => break w,
                            Err(e) if !retried => {
                                cx.need_gc(e)?;
                                retried = true;
                            }
                            Err(e) => {
                                cx.need_gc(e)?;
                                return Err(self.inp.error(cx, "robigo: no room for a weak reference"));
                            }
                        }
                    };
                    // SAFETY: fresh.
                    let x = s.root(cx, unsafe { r(cx, w) });
                    self.add_read_ref(cx, x)?;
                    x
                }
                SPECIALSXP | BUILTINSXP => {
                    let length = self.int(cx)?;
                    if length < 0 {
                        return Err(self.inp.error(cx, "invalid length"));
                    }
                    let name = self.string(cx, length as usize)?;
                    let st = crate::prims::state(cx);
                    let found = st.defs.iter().position(|d| d.name.as_bytes() == &name[..]);
                    match found {
                        Some(i) => {
                            let g = st.objs[i].bind(cx);
                            s.root(cx, g)
                        }
                        None => {
                            let msg = format!(
                                "robigo: the primitive '{}' is not implemented yet",
                                String::from_utf8_lossy(&name)
                            );
                            return Err(self.inp.error(cx, &msg));
                        }
                    }
                }
                CHARSXP => {
                    let length = self.int(cx)?;
                    if length < -1 {
                        return Err(self.inp.error(cx, "invalid length"));
                    }
                    let c = if length == -1 {
                        cx.na_string().as_ref().sexp()
                    } else if C && self.inp.has_pending() {
                        let buf = self.string(cx, length as usize)?;
                        self.read_char(cx, &buf, levs)?
                    } else {
                        let res = match self.inp.string_cow(cx, length as usize) {
                            Ok((cow, pending)) => {
                                if C && pending {
                                    let buf = cow.into_owned();
                                    self.sync(cx)?;
                                    Ok(self.read_char(cx, &buf, levs)?)
                                } else if let Some(c) = read_char_bytes_fast(
                                    cx,
                                    &cow,
                                    levs,
                                    &self.native,
                                    &mut self.nat2nat,
                                    &mut self.nat2utf8,
                                )? {
                                    Ok(c)
                                } else {
                                    let buf = cow.into_owned();
                                    if C {
                                        self.inp.return_buffered(cx);
                                    }
                                    read_char_bytes_convert(
                                        cx,
                                        &buf,
                                        &self.native,
                                        &mut self.nat2nat,
                                        &mut self.nat2utf8,
                                    )
                                }
                            }
                            Err(m) => Err(CharErr::Stream(m)),
                        };
                        match res {
                            Ok(c) => c,
                            Err(CharErr::R(e)) => return Err(e),
                            Err(CharErr::Stream(m)) => return Err(self.inp.error(cx, &m)),
                        }
                    };
                    if !hasattr {
                        let _ = objf;
                        return Ok(c);
                    }
                    // SAFETY: a CHARSXP just made or found (the cache keeps it
                    // until a collection, and none has run).
                    let x = s.root(cx, unsafe { r(cx, c) });
                    self.read_deeper(cx)?;
                    let _ = objf;
                    return Ok(x.bind(cx).sexp());
                }
                LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP if self.inp.is_native() => {
                    let len = self.read_length(cx)?;
                    let v = self.native_vector(cx, t, len)?;
                    // SAFETY: the vector just read.
                    let x = s.root(cx, unsafe { r(cx, v) });
                    self.sync(cx)?;
                    x
                }
                LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP => {
                    let len = self.read_length(cx)?;
                    let v = cx.retry_alloc(|cx| cx.alloc_vector_raw(t, len))?;
                    // SAFETY: fresh, of `len` elements of `t`; filled before
                    // anything else allocates.
                    let res = unsafe {
                        let data = v.std_data();
                        match t {
                            LGLSXP | INTSXP => {
                                self.inp.ints_into(cx, std::slice::from_raw_parts_mut(data as *mut i32, len))
                            }
                            REALSXP => self.inp.reals_into(cx, std::slice::from_raw_parts_mut(data as *mut f64, len)),
                            CPLXSXP => {
                                self.inp.reals_into(cx, std::slice::from_raw_parts_mut(data as *mut f64, 2 * len))
                            }
                            _ => {
                                let out = std::slice::from_raw_parts_mut(data, len);
                                match self.inp.fmt {
                                    Format::Ascii | Format::AsciiHex => {
                                        let mut r = Ok(());
                                        for o in out.iter_mut() {
                                            match self.inp.hex_byte(cx) {
                                                Ok(b) => *o = b,
                                                Err(e) => {
                                                    r = Err(e);
                                                    break;
                                                }
                                            }
                                        }
                                        r
                                    }
                                    _ => self.inp.in_bytes(cx, len).map(|b| out.copy_from_slice(b)),
                                }
                            }
                        }
                    };
                    if let Err(m) = res {
                        return Err(self.inp.error(cx, &m));
                    }
                    // SAFETY: fresh, now filled.
                    let x = s.root(cx, unsafe { r(cx, v) });
                    // (rooted first: what the reads held may run R code)
                    self.sync(cx)?;
                    x
                }
                STRSXP | VECSXP | EXPRSXP => {
                    let len = self.read_length(cx)?;
                    let v = cx.retry_alloc(|cx| cx.alloc_vector_raw(t, len))?;
                    // SAFETY: fresh (its elements R_NilValue or "").
                    let x = s.root(cx, unsafe { r(cx, v) });
                    self.depth += 1;
                    // (the depth is the same at each element: read_item puts it back)
                    let trace = V && t != STRSXP && self.depth <= 0;
                    for i in 0..len {
                        if trace {
                            self.trace_index(cx, i)?;
                        }
                        let e = self.read_item(cx)?;
                        if t == STRSXP {
                            self.set_string_elt(cx, x, i, e)?;
                        } else {
                            // SAFETY: the rooted vector, `i` in range, `e` just read.
                            unsafe { x.bind(cx).sexp().set_elt(i, e) };
                        }
                    }
                    self.depth -= 1;
                    x
                }
                BCODESXP => {
                    let v = self.read_bc(cx)?;
                    // SAFETY: just read.
                    s.root(cx, unsafe { r(cx, v) })
                }
                OBJSXP => {
                    // SAFETY: nil is immortal.
                    let o = cx.retry_alloc(|cx| unsafe { cx.alloc_node_raw(OBJSXP, nil, nil, nil) })?;
                    // SAFETY: fresh.
                    s.root(cx, unsafe { r(cx, o) })
                }
                _ => {
                    return Err(self
                        .inp
                        .error(cx, &format!("ReadItem: unknown type {t}, perhaps written by later version of R")));
                }
            };
            // SAFETY: the rooted object.
            unsafe {
                let o = x.bind(cx).sexp();
                if o.gp() != levs {
                    // (a vector's GROWABLE bit from the stream changes its
                    // cells: through the heap, which moves the charge)
                    cx.set_levels(o, levs);
                }
                if o.is_object() != objf {
                    o.set_object(objf);
                }
            }
            let a = if hasattr {
                self.depth += 1;
                let a = self.read_item(cx)?;
                self.depth -= 1;
                a
            } else {
                nil
            };
            // SAFETY: the rooted object, `a` just read.
            unsafe {
                let o = x.bind(cx).sexp();
                if o.attrib_raw() != a {
                    o.set_attrib(a);
                }
            }
            // byte code this R cannot run reads as its expression
            let v = x.bind(cx);
            if t == BCODESXP && !robigo_rtbuiltins::bytecode::version_ok(v) {
                return Ok(robigo_rtbuiltins::bytecode::expr(cx, v).sexp());
            }
            Ok(v.sexp())
        })
    }

    // R: serialize.c:ReadBC
    fn read_bc(&mut self, cx: &mut Cx) -> RResult<Sexp> {
        let n = self.int(cx)?;
        let Ok(n) = usize::try_from(n) else {
            return Err(self.inp.error(cx, "negative length vectors are not allowed"));
        };
        cx.scope(|cx, s| {
            let v = cx.retry_alloc(|cx| cx.alloc_vector_raw(VECSXP, n))?;
            // SAFETY: fresh.
            let reps = s.root(cx, unsafe { r(cx, v) });
            self.read_bc1(cx, reps)
        })
    }

    /// `ReadBC1`: a BCODESXP, its code encoded as `R_bcEncode` encodes it
    /// before the constants are read; its expression (TAG) R_NilValue.
    /// (`R_registerBC` records the code for the constants check of an R
    /// built with it, which robigo-rt does not have.)
    // R: serialize.c:ReadBC1
    fn read_bc1(&mut self, cx: &mut Cx, reps: Root<'_>) -> RResult<Sexp> {
        cx.scope(|cx, s| {
            let nil = cx.nil().sexp();
            // SAFETY: nil is immortal.
            let b = cx.retry_alloc(|cx| unsafe { cx.alloc_node_raw(BCODESXP, nil, nil, nil) })?;
            // SAFETY: fresh.
            let bc = s.root(cx, unsafe { r(cx, b) });
            // the translation cache's mark, in the order BCODESXPs are made
            if let Some(stub) = self.tkey.as_mut().and_then(|k| k.next_stub()) {
                let bytes = stub.bytes();
                let raw = cx.retry_alloc(|cx| {
                    let v = cx.alloc_vector_raw(RAWSXP, crate::tcache::STUB_BYTES)?;
                    // SAFETY: a fresh RAWSXP of that many bytes; its extra
                    // word is robigo's own: the boot's freeze leaves the
                    // stub ordinary (it is replaced at the first call), H's
                    // half of the pairing in gc/freeze.rs.
                    unsafe {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), v.std_data(), bytes.len());
                        v.set_extra(v.extra() | robigo_heap::extra::vector::NO_FREEZE);
                    }
                    Ok(v)
                })?;
                // SAFETY: the rooted cell; its 4th word is robigo-rt's, traced,
                // and stored with the barrier.
                unsafe { bc.bind(cx).sexp().set_aux(raw) };
            }
            let bytes = self.read_deeper(cx)?;
            // SAFETY: just read.
            let bytes = s.root(cx, unsafe { r(cx, bytes) });
            let code = robigo_rtbuiltins::bytecode::bc_encode(cx, bytes)?;
            let code = match code {
                Some(pc) => s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&pc)?.finish().into())))?,
                None => s.root(cx, cx.nil()),
            };
            // SAFETY: the rooted cell and code.
            unsafe { bc.bind(cx).sexp().set_car(code.bind(cx).sexp()) };
            let consts = self.read_bc_consts(cx, reps)?;
            // SAFETY: the rooted cell, the constants just read.
            unsafe { bc.bind(cx).sexp().set_cdr(consts) };
            Ok(bc.bind(cx).sexp())
        })
    }

    // R: serialize.c:ReadBCConsts
    fn read_bc_consts(&mut self, cx: &mut Cx, reps: Root<'_>) -> RResult<Sexp> {
        let n = self.int(cx)?;
        let Ok(n) = usize::try_from(n) else {
            return Err(self.inp.error(cx, "negative length vectors are not allowed"));
        };
        cx.scope(|cx, s| {
            let v = cx.retry_alloc(|cx| cx.alloc_vector_raw(VECSXP, n))?;
            // SAFETY: fresh.
            let ans = s.root(cx, unsafe { r(cx, v) });
            for i in 0..n {
                let t = self.int(cx)?;
                let c = match t {
                    x if x == BCODESXP as i32 => self.read_bc1(cx, reps)?,
                    x if x == LANGSXP as i32 || x == LISTSXP as i32 => self.read_bc_lang(cx, t, reps)?,
                    BCREPDEF | BCREPREF | ATTRLANGSXP | ATTRLISTSXP => self.read_bc_lang(cx, t, reps)?,
                    _ => self.read_deeper(cx)?,
                };
                // SAFETY: the rooted list, `i` in range, `c` just read.
                unsafe { ans.bind(cx).sexp().set_elt(i, c) };
            }
            Ok(ans.bind(cx).sexp())
        })
    }

    /// `ReadBCLang(type)`: a language or pairlist cell, its CAR and CDR in
    /// the same representation; a `BCREPDEF` cell is entered in `reps`
    /// before its contents are read, so a later `BCREPREF` (inside it too)
    /// finds it. Anything else is an item.
    // R: serialize.c:ReadBCLang
    fn read_bc_lang(&mut self, cx: &mut Cx, t: i32, reps: Root<'_>) -> RResult<Sexp> {
        cx.check_c_stack()?;
        match t {
            BCREPREF => {
                let i = self.int(cx)?;
                let i = rep_index(cx, &mut self.inp, reps, i, "attempt access index {i}/{n} in VECTOR_ELT")?;
                // SAFETY: the rooted list (a standard VECSXP), `i` in range.
                Ok(unsafe { *(reps.bind(cx).sexp().std_data() as *const Sexp).add(i) })
            }
            _ if t == BCREPDEF
                || t == LANGSXP as i32
                || t == LISTSXP as i32
                || t == ATTRLANGSXP
                || t == ATTRLISTSXP =>
            {
                // Walk the CDR spine iteratively inside a single `cx.scope` to
                // avoid opening a new scope and recursing for every cons cell
                // of a bytecode language call.
                cx.scope(|cx, s| {
                    let nil = cx.nil().sexp();
                    let mut head_root: Option<Root<'_>> = None;
                    let mut prev_root: Option<Root<'_>> = None;
                    let mut cur_t = t;
                    loop {
                        let mut pos = None;
                        if cur_t == BCREPDEF {
                            let p = self.int(cx)?;
                            pos = Some(rep_index(
                                cx,
                                &mut self.inp,
                                reps,
                                p,
                                "attempt to set index {i}/{n} in SET_VECTOR_ELT",
                            )?);
                            cur_t = self.int(cx)?;
                        }
                        let (ct, hasattr) = match cur_t {
                            ATTRLANGSXP => (LANGSXP, true),
                            ATTRLISTSXP => (LISTSXP, true),
                            x if x == LANGSXP as i32 || x == LISTSXP as i32 => (x as u8, false),
                            _ => {
                                return Err(self.inp.error(cx, &format!(
                                    "robigo: a shared cell of byte code of type {cur_t} (not a language or pairlist \
                                     cell) is not implemented yet"
                                )));
                            }
                        };
                        // SAFETY: nil is immortal.
                        let c = cx.retry_alloc(|cx| unsafe { cx.alloc_node_raw(ct, nil, nil, nil) })?;
                        // SAFETY: fresh.
                        let cur_root = s.root(cx, unsafe { r(cx, c) });
                        if let Some(prev) = prev_root {
                            // SAFETY: `prev` is the previous rooted cell; `cur_root` is fresh.
                            unsafe { prev.bind(cx).sexp().set_cdr(cur_root.bind(cx).sexp()) };
                        } else {
                            head_root = Some(cur_root);
                        }
                        prev_root = Some(cur_root);
                        if let Some(i) = pos {
                            // SAFETY: the rooted list, `i` in range, the rooted cell.
                            unsafe { reps.bind(cx).sexp().set_elt(i, cur_root.bind(cx).sexp()) };
                        }
                        self.depth += 1;
                        if hasattr {
                            let a = self.read_item(cx)?;
                            // SAFETY: the rooted cell, `a` just read.
                            unsafe { cur_root.bind(cx).sexp().set_attrib(a) };
                        }
                        self.sync(cx)?;
                        let tag_flags = self.int(cx)?;
                        if tag_flags != NILVALUE_SXP {
                            let tag = if (tag_flags & 0xff) == REFSXP && (tag_flags >> 8) != 0 {
                                self.get_read_ref(cx, tag_flags >> 8)?
                            } else {
                                self.read_item_recursive(cx, tag_flags)?
                            };
                            // SAFETY: as above.
                            unsafe { cur_root.bind(cx).sexp().set_tag(tag) };
                        }
                        self.depth -= 1;
                        let a = self.int(cx)?;
                        let car = if a == 0 { self.read_deeper(cx)? } else { self.read_bc_lang(cx, a, reps)? };
                        // SAFETY: the rooted cell, `car` just read.
                        unsafe { cur_root.bind(cx).sexp().set_car(car) };
                        let d = self.int(cx)?;
                        if d == 0 {
                            let cdr = self.read_deeper(cx)?;
                            // SAFETY: the rooted cell, `cdr` just read.
                            unsafe { cur_root.bind(cx).sexp().set_cdr(cdr) };
                            break;
                        } else if d == BCREPDEF
                            || d == LANGSXP as i32
                            || d == LISTSXP as i32
                            || d == ATTRLANGSXP
                            || d == ATTRLISTSXP
                        {
                            cur_t = d;
                        } else {
                            let cdr = self.read_bc_lang(cx, d, reps)?;
                            // SAFETY: the rooted cell, `cdr` just read.
                            unsafe { cur_root.bind(cx).sexp().set_cdr(cdr) };
                            break;
                        }
                    }
                    Ok(head_root.unwrap().bind(cx).sexp())
                })
            }
            _ => self.read_deeper(cx),
        }
    }

    // R: serialize.c:ReadChar, invalid_utf8_warning
    fn read_char(&mut self, cx: &mut Cx, buf: &[u8], levs: u16) -> RResult<Sexp> {
        if let Some(c) = read_char_bytes_fast(cx, buf, levs, &self.native, &mut self.nat2nat, &mut self.nat2utf8)? {
            return Ok(c);
        }
        if C {
            self.inp.return_buffered(cx);
        }
        match read_char_bytes_convert(cx, buf, &self.native, &mut self.nat2nat, &mut self.nat2utf8) {
            Ok(c) => Ok(c),
            Err(CharErr::R(e)) => Err(e),
            Err(CharErr::Stream(m)) => Err(self.inp.error(cx, &m)),
        }
    }
}

enum CharErr {
    R(robigo_rtcore::RError),
    Stream(String),
}

impl From<robigo_rtcore::RError> for CharErr {
    fn from(e: robigo_rtcore::RError) -> CharErr {
        CharErr::R(e)
    }
}

/// Fast path for `ReadChar` when no encoding conversion (and therefore no
/// R warning handler) can run. Returns `Ok(None)` when conversion is needed.
#[inline]
fn read_char_bytes_fast(
    cx: &mut Cx,
    buf: &[u8],
    levs: u16,
    native: &[u8],
    nat2nat: &mut Conv,
    nat2utf8: &mut Conv,
) -> RResult<Option<Sexp>> {
    let mk = |cx: &mut Cx, b: &[u8], e: Encoding| -> RResult<Option<Sexp>> {
        Ok(Some(cx.retry_alloc(|cx| cx.mk_char(b, e).map(|c| c.as_ref().sexp()))?))
    };
    if let Some(e) = marked_encoding(levs) {
        return mk(cx, buf, e);
    }
    if native.is_empty() || (*nat2nat == Conv::Off && *nat2utf8 == Conv::Off) {
        return mk(cx, buf, Encoding::Native);
    }
    let ours = native_encoding(cx).as_bytes();
    if *nat2nat == Conv::Unopened && native == ours {
        *nat2nat = Conv::Off;
        *nat2utf8 = Conv::Off;
        return mk(cx, buf, Encoding::Native);
    }
    Ok(None)
}

#[cold]
#[inline(never)]
fn read_char_bytes_convert(
    cx: &mut Cx,
    buf: &[u8],
    native: &[u8],
    nat2nat: &mut Conv,
    nat2utf8: &mut Conv,
) -> Result<Sexp, CharErr> {
    let mk = |cx: &mut Cx, b: &[u8], e: Encoding| -> Result<Sexp, CharErr> {
        Ok(cx.retry_alloc(|cx| cx.mk_char(b, e).map(|c| c.as_ref().sexp()))?)
    };
    let from_name = String::from_utf8_lossy(native).into_owned();
    let Some(from) = codeset(native) else {
        return Err(CharErr::Stream(format!(
            "robigo: strings serialized in the native encoding '{from_name}' are not implemented yet"
        )));
    };
    let to = if cx.locale().utf8 { Codeset::Utf8 } else { Codeset::Ascii };
    if *nat2nat == Conv::Unopened {
        *nat2nat = Conv::Open(from, to);
    }
    let utf8 = cx.locale().utf8;
    if let Conv::Open(f, t) = *nat2nat {
        let enc = if utf8 { Encoding::Utf8 } else { Encoding::Native };
        if let Some(v) = convert(f, t, buf) {
            return mk(cx, &v, enc);
        }
        if utf8 {
            *nat2utf8 = Conv::Off;
            invalid_utf8_warning_cx(cx, buf, from, &from_name)?;
        }
    }
    if *nat2utf8 == Conv::Unopened {
        *nat2utf8 = Conv::Open(from, Codeset::Utf8);
        cx.warning("strings not representable in native encoding will be translated to UTF-8")?;
    }
    if let Conv::Open(f, t) = *nat2utf8 {
        if let Some(v) = convert(f, t, buf) {
            return mk(cx, &v, Encoding::Utf8);
        }
        invalid_utf8_warning_cx(cx, buf, from, &from_name)?;
    }
    mk(cx, buf, Encoding::Native)
}

fn invalid_utf8_warning_cx(cx: &mut Cx, buf: &[u8], from: Codeset, from_name: &str) -> RResult<()> {
    let ours = if cx.locale().utf8 { Codeset::Utf8 } else { Codeset::Ascii };
    if std::str::from_utf8(buf).is_ok() {
        let shown = String::from_utf8_lossy(&re_enc3(buf, Codeset::Utf8, ours)).into_owned();
        cx.warning(&format!(
            "input string '{shown}' cannot be translated from '{from_name}' to UTF-8, but is valid UTF-8"
        ))
    } else {
        let shown =
            String::from_utf8_lossy(&re_enc3(&re_enc3(buf, from, Codeset::Utf8), Codeset::Utf8, ours)).into_owned();
        cx.warning(&format!("input string '{shown}' cannot be translated to UTF-8, is it valid in '{from_name}'?"))
    }
}

/// # Safety
/// `a` is a live pairlist.
unsafe fn has_class(cx: &Cx, a: Sexp) -> bool {
    let class = cx.sym(robigo_rtcore::RSym::Class).as_ref().sexp();
    let nil = cx.nil().sexp();
    let mut c = a;
    // SAFETY: the caller's contract.
    unsafe {
        while c != nil && c.typ() == LISTSXP {
            if c.tag() == class {
                return c.car() != nil;
            }
            c = c.cdr();
        }
    }
    false
}

// R: memory.c:VECTOR_ELT, SET_VECTOR_ELT (the index check)
/// (The error through `inp`, so that what the stream's reads held is given
/// first, as GNU R gives it in the read.)
fn rep_index(cx: &mut Cx, inp: &mut InStream, reps: Root<'_>, i: i32, msg: &str) -> RResult<usize> {
    // SAFETY: the rooted list.
    let n = unsafe { reps.bind(cx).sexp().std_len() } as i64;
    match usize::try_from(i) {
        Ok(k) if (k as i64) < n => Ok(k),
        _ => Err(inp.error(cx, &msg.replace("{i}", &i.to_string()).replace("{n}", &n.to_string()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions() {
        assert_eq!(convert(Codeset::Latin1, Codeset::Utf8, b"caf\xe9").unwrap(), "café".as_bytes());
        assert_eq!(convert(Codeset::Utf8, Codeset::Latin1, "café".as_bytes()).unwrap(), b"caf\xe9");
        assert!(convert(Codeset::Ascii, Codeset::Utf8, b"caf\xe9").is_none());
        assert_eq!(re_enc3(b"a\xffb", Codeset::Utf8, Codeset::Utf8), b"a<ff>b");
    }

    #[test]
    fn ascii_converts_to_itself() {
        let ascii: Vec<u8> = (1..128).collect();
        let all = [Codeset::Utf8, Codeset::Latin1, Codeset::Ascii];
        for f in all {
            for t in all {
                assert_eq!(convert(f, t, &ascii).as_deref(), Some(&ascii[..]), "{f:?} to {t:?}");
            }
        }
    }

    /// A strictly sequential (non-seekable) `NativeIn` stream with an optional
    /// persistent-object hook that reads inline bytes directly from the stream
    /// (just like `nanonext` / `capi/serialize_pstream_env_guess_kind`).
    struct SeqNativeIn {
        buf: std::collections::VecDeque<u8>,
        hook: bool,
    }

    impl super::super::stream::NativeIn for SeqNativeIn {
        fn read(&mut self, cx: &mut Cx, buf: &mut [u8]) -> RResult<()> {
            if self.buf.len() < buf.len() {
                return Err(cx.error("unexpected EOF in sequential native stream"));
            }
            for b in buf.iter_mut() {
                *b = self.buf.pop_front().unwrap();
            }
            Ok(())
        }

        fn read_char(&mut self, _cx: &mut Cx) -> RResult<Option<u8>> {
            Ok(self.buf.pop_front())
        }

        fn set_format(&mut self, _fmt: Format) {}

        fn has_hook(&self) -> bool {
            self.hook
        }

        fn restore(&mut self, cx: &mut Cx, _x: Root<'_>, out: Out<'_>) -> RResult<()> {
            // Read 4-byte BE length + payload directly from the stream.
            let mut len_bytes = [0u8; 4];
            self.read(cx, &mut len_bytes)?;
            let n = u32::from_be_bytes(len_bytes) as usize;
            let mut payload = vec![0u8; n];
            self.read(cx, &mut payload)?;
            cx.build(out, |cx| cx.mk_string(&payload, robigo_rtcore::Encoding::Utf8))
        }
    }

    struct SeqNativeOut {
        buf: Vec<u8>,
        hook_target: Option<Sexp>,
    }

    impl super::super::stream::NativeOut for SeqNativeOut {
        fn write(&mut self, _cx: &mut Cx, bytes: &[u8]) -> RResult<()> {
            self.buf.extend_from_slice(bytes);
            Ok(())
        }

        fn has_hook(&self) -> bool {
            self.hook_target.is_some()
        }

        fn persist(&mut self, cx: &mut Cx, x: Root<'_>, out: Out<'_>) -> RResult<()> {
            if self.hook_target == Some(x.bind(cx).sexp()) {
                cx.build(out, |cx| cx.mk_string(b"hooked", robigo_rtcore::Encoding::Utf8))
            } else {
                out.set(cx, cx.nil());
                Ok(())
            }
        }
    }

    struct PlainHookIn {
        buf: std::collections::VecDeque<u8>,
    }

    impl super::super::stream::NativeIn for PlainHookIn {
        fn read(&mut self, cx: &mut Cx, buf: &mut [u8]) -> RResult<()> {
            if self.buf.len() < buf.len() {
                return Err(cx.error("unexpected EOF in sequential native stream"));
            }
            for b in buf.iter_mut() {
                *b = self.buf.pop_front().unwrap();
            }
            Ok(())
        }

        fn read_char(&mut self, _cx: &mut Cx) -> RResult<Option<u8>> {
            Ok(self.buf.pop_front())
        }

        fn set_format(&mut self, _fmt: Format) {}

        fn has_hook(&self) -> bool {
            true
        }

        fn restore(&mut self, cx: &mut Cx, x: Root<'_>, out: Out<'_>) -> RResult<()> {
            // Reconstruct a fresh environment holding the persistent name string.
            cx.scope(|cx, s| {
                let env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.global_env(), true, 0)))?;
                let k = cx.install_rooted(s, b"restored")?;
                cx.define_var(k, x, env)?;
                out.set(cx, env.bind(cx));
                Ok(())
            })
        }
    }

    #[test]
    fn non_seekable_stream_deserializes_hashed_unhashed_cyclic_and_hooked_envs() {
        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let cx = iso.cx();
        crate::install(cx);
        cx.scope(|cx, s| {
            // 1. Hashed environment with self-reference (`e$self <- e`) and closure cycle.
            let h_env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.global_env(), true, 0))).unwrap();
            let sym_a = cx.install_rooted(s, b"a").unwrap();
            let sym_self = cx.install_rooted(s, b"self").unwrap();
            let sym_fn = cx.install_rooted(s, b"f").unwrap();
            let val_42 = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[42.0])?.finish().into()))).unwrap();
            let clos_h =
                s.capture(cx, |cx, o| cx.build(o, |cx| cx.closure(cx.nil(), sym_a.bind(cx), h_env.bind(cx)))).unwrap();
            cx.define_var(sym_a, val_42, h_env).unwrap();
            cx.define_var(sym_self, h_env, h_env).unwrap();
            cx.define_var(sym_fn, clos_h, h_env).unwrap();

            let h_bytes = serialize_bytes(cx, h_env, Format::Xdr, 3, None).unwrap();
            let h_out = s.out(cx);
            let h_res = h_out.root();
            unserialize_native(cx, Box::new(SeqNativeIn { buf: h_bytes.into(), hook: false }), Format::Any, h_out)
                .unwrap();
            assert!(cx.env_is_hashed(h_res.bind(cx)), "hashed env stays hashed");
            cx.collect();
            assert!(cx.env_is_hashed(h_res.bind(cx)), "hashed env survives GC after blank-shell conversion");
            let v_out = s.out(cx);
            let v_r = v_out.root();
            cx.find_var_in_frame3(h_res, sym_self, true, v_out).unwrap();
            assert_eq!(v_r.bind(cx).sexp(), h_res.bind(cx).sexp(), "hashed self-cycle identity preserved");
            let f_out = s.out(cx);
            let f_r = f_out.root();
            cx.find_var_in_frame3(h_res, sym_fn, true, f_out).unwrap();
            // SAFETY: rooted closure.
            assert_eq!(unsafe { f_r.bind(cx).sexp().tag() }, h_res.bind(cx).sexp(), "closure CLOENV cycle preserved");

            // 2. Unhashed environment with self-reference, preserving kind and listing order.
            let u_env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.global_env(), false, 0))).unwrap();
            let sym_x = cx.install_rooted(s, b"x").unwrap();
            let sym_y = cx.install_rooted(s, b"y").unwrap();
            let sym_z = cx.install_rooted(s, b"z").unwrap();
            let v1 = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1.0])?.finish().into()))).unwrap();
            let v2 = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[2.0])?.finish().into()))).unwrap();
            cx.define_var(sym_x, v1, u_env).unwrap();
            cx.define_var(sym_y, v2, u_env).unwrap();
            cx.define_var(sym_z, u_env, u_env).unwrap();

            let u_bytes = serialize_bytes(cx, u_env, Format::Xdr, 3, None).unwrap();
            let u_out = s.out(cx);
            let u_res = u_out.root();
            unserialize_native(cx, Box::new(SeqNativeIn { buf: u_bytes.into(), hook: false }), Format::Any, u_out)
                .unwrap();
            assert!(!cx.env_is_hashed(u_res.bind(cx)), "unhashed env stays unhashed");
            cx.collect();
            let s_out = s.out(cx);
            let s_r = s_out.root();
            cx.find_var_in_frame3(u_res, sym_z, true, s_out).unwrap();
            assert_eq!(s_r.bind(cx).sexp(), u_res.bind(cx).sexp(), "unhashed self-cycle identity preserved");
            // FRAME() listing order is newest-first: z, y, x.
            let snap_out = s.out(cx);
            let snap_r = snap_out.root();
            cx.frame_snapshot(u_res, snap_out).unwrap();
            let mut names = Vec::new();
            let mut cur = snap_r.bind(cx);
            while cur != cx.nil() {
                let c = cur.as_cons().unwrap();
                names.push(c.tag().as_sym().unwrap().name_bytes().to_vec());
                cur = c.cdr();
            }
            assert_eq!(names, vec![b"z".to_vec(), b"y".to_vec(), b"x".to_vec()]);

            // 3. Unhashed env whose enclosure holds a hooked PERSISTSXP object on a
            //    non-seekable NativeIn stream (the exact case `peek_env_hashed` got wrong!).
            let hooked_obj = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.global_env(), true, 0))).unwrap();
            let parent_env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(cx.global_env(), false, 0))).unwrap();
            let sym_p = cx.install_rooted(s, b"p").unwrap();
            cx.define_var(sym_p, hooked_obj, parent_env).unwrap();
            let child_env = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(parent_env.bind(cx), false, 0))).unwrap();
            cx.define_var(sym_x, v1, child_env).unwrap();
            cx.define_var(sym_y, v2, child_env).unwrap();

            let mut out_stream = SeqNativeOut { buf: Vec::new(), hook_target: Some(hooked_obj.bind(cx).sexp()) };
            serialize_native(cx, child_env, Format::Xdr, 2, &mut out_stream).unwrap();

            let c_out = s.out(cx);
            let c_res = c_out.root();
            unserialize_native(cx, Box::new(PlainHookIn { buf: out_stream.buf.into() }), Format::Any, c_out).unwrap();
            assert!(
                !cx.env_is_hashed(c_res.bind(cx)),
                "unhashed env with hooked enclosure must stay unhashed without look-ahead"
            );
            let snap2_out = s.out(cx);
            let snap2_r = snap2_out.root();
            cx.frame_snapshot(c_res, snap2_out).unwrap();
            let mut child_names = Vec::new();
            let mut cur = snap2_r.bind(cx);
            while cur != cx.nil() {
                let c = cur.as_cons().unwrap();
                child_names.push(c.tag().as_sym().unwrap().name_bytes().to_vec());
                cur = c.cdr();
            }
            assert_eq!(child_names, vec![b"y".to_vec(), b"x".to_vec()]);
        });
    }
}
