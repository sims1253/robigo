//! memory.c's allocating API (and its neighbours: `mkChar*` from envir.c,
//! `install` from names.c, `duplicate`, `lengthgets`, the pairlist
//! conversions), external pointers, weak references, finalizers and the
//! precious set, with L8's allocation parity: each export collects on entry
//! when a collection is due exactly on the paths where GNU R's same
//! function allocates, and allocates nothing on the paths where GNU R's
//! does not (a known symbol, a cached string, `ScalarLogical`).

use crate::entry;
use crate::errors::not_yet;
use robigo_heap::LARGE;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, Encoding, NeedGc, RResult, RSym, Ref, Root, Safepoint, Scope, Sexp};
use std::ffi::{c_char, c_int, c_uint, c_void};

/// `R_XLEN_T_MAX` (Rinternals.h: `4503599627370496` with `LONG_VECTOR_SUPPORT`,
/// `R_LEN_T_MAX = INT_MAX` on 32-bit platforms).
#[cfg(target_pointer_width = "64")]
const R_XLEN_T_MAX: isize = 4503599627370496;
#[cfg(not(target_pointer_width = "64"))]
const R_XLEN_T_MAX: isize = i32::MAX as isize;

/// The collection an allocating export makes on entry when one is due
/// (docs/g3.md §3 item 6): before its first allocation, where GNU R's
/// allocation could collect.
#[inline(always)]
pub(crate) fn safepoint(cx: &mut Cx) -> RResult<()> {
    cx.safepoint(Safepoint::Export)
}

/// Build an export's result under `&Cx` (rerun after a collection if the
/// heap refused an allocation, then GNU R's "cannot allocate" error) and
/// hand it back raw: C holds it from here.
#[inline]
pub(crate) fn build<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    f: impl for<'g> FnMut(&'g Cx) -> Result<Ref<'g>, NeedGc>,
) -> RResult<Sexp> {
    let out = s.out(cx);
    let r = out.root();
    cx.build(out, f)?;
    Ok(r.bind(cx).sexp())
}

/// [`safepoint`] then [`build`]: an export that always allocates.
#[inline]
pub(crate) fn alloc<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    f: impl for<'g> FnMut(&'g Cx) -> Result<Ref<'g>, NeedGc>,
) -> RResult<Sexp> {
    safepoint(cx)?;
    build(cx, s, f)
}

/// A vector of type `t` and length `n` for C: `allocVector3`'s errors and
/// its non-vector types (NULL, pairlists), then the allocation, through
/// `alloc_rooted` for [`LARGE`] requests.
// R: memory.c:allocVector3
pub(crate) fn alloc_vector(cx: &mut Cx, s: Scope<'_>, t: c_uint, n: isize) -> RResult<Sexp> {
    let t8 = u8::try_from(t).unwrap_or(u8::MAX);
    // the scalars GNU R allocates first collect before its checks
    if n == 1 && matches!(t8, REALSXP | INTSXP | LGLSXP) {
        return alloc(cx, s, |cx| fresh_vector(cx, t8, 1));
    }
    #[cfg(target_pointer_width = "64")]
    if n > R_XLEN_T_MAX {
        return Err(cx.error(&format!("cannot allocate vector of length {n}")));
    }
    if n < 0 {
        return Err(cx.error("negative length vectors are not allowed"));
    }
    let elt = match t8 {
        NILSXP => return Ok(cx.nil().sexp()),
        CHARSXP => return Err(cx.error("use of allocVector(CHARSXP ...) is defunct\n")),
        LANGSXP if n == 0 => return Ok(cx.nil().sexp()),
        LANGSXP | LISTSXP => {
            #[cfg(target_pointer_width = "64")]
            if n > i32::MAX as isize {
                return Err(cx.error("invalid length for pairlist"));
            }
            return alloc_list(cx, s, n as usize, t8 == LANGSXP);
        }
        RAWSXP => 1,
        LGLSXP | INTSXP => 4,
        REALSXP => 8,
        CPLXSXP => 16,
        STRSXP | EXPRSXP | VECSXP => 8,
        _ => {
            // (the caller's code, not t8: a code over 255 is named as given)
            let name = robigo_rtbuiltins::util::type2char_warn(cx, t)?;
            return Err(cx.error(&format!("invalid type/length ({name}/{n}) in vector allocation")));
        }
    };
    let n = n as usize;
    if n.saturating_mul(elt) >= LARGE {
        // GNU R collects before a large allocation (memory.c:2709-2714)
        return cx.alloc_vector_rooted_raw(t8, n);
    }
    alloc(cx, s, |cx| fresh_vector(cx, t8, n))
}

/// `allocList(n)` (`allocLang` when `lang`: the first cell a call): `n`
/// cells of R_NilValue.
// R: memory.c:allocList, allocLang
fn alloc_list(cx: &mut Cx, s: Scope<'_>, n: usize, lang: bool) -> RResult<Sexp> {
    if n == 0 {
        return Ok(cx.nil().sexp());
    }
    alloc(cx, s, |cx| {
        let nil = cx.nil();
        let mut r = nil;
        for i in 0..n {
            r = if lang && i == n - 1 { cx.lcons(nil, r)? } else { cx.cons(nil, r)? };
        }
        Ok(r)
    })
}

/// `mkCharLenCE(name, len, enc)`: the cached CHARSXP, allocating (and
/// collecting first if due) only for a string the cache lacks.
// R: envir.c:mkCharLenCE
fn mk_char_len_ce(cx: &mut Cx, s: Scope<'_>, name: *const c_char, len: c_int, enc: c_int) -> RResult<Sexp> {
    let enc = match enc {
        0 | 5 | 99 => Encoding::Native,
        1 => Encoding::Utf8,
        2 => Encoding::Latin1,
        3 => Encoding::Bytes,
        _ => return Err(cx.error(&format!("unknown encoding: {enc}"))),
    };
    let bytes: &[u8] = if len <= 0 || name.is_null() {
        &[]
    } else {
        // SAFETY: C's contract: `len` bytes at `name`.
        unsafe { std::slice::from_raw_parts(name.cast::<u8>(), len as usize) }
    };
    if bytes.contains(&0) {
        // GNU R's EncodeString(c, 0, 0, Rprt_adj_none): a NUL is "\0",
        // printable ASCII itself; robigo has the rest of it for printing
        // only (robigo-text's needs print parameters)
        if !bytes.iter().all(|&b| b == 0 || (0x20..0x7f).contains(&b) && b != b'\\') {
            return Err(not_yet(cx, "the message of an embedded nul in a string with other escapes"));
        }
        let shown: String =
            bytes.iter().map(|&b| if b == 0 { "\\0".to_owned() } else { (b as char).to_string() }).collect();
        return Err(cx.error(&format!("embedded nul in string: '{shown}'")));
    }
    if let Some(c) = cx.find_char(bytes, enc) {
        return Ok(c.as_ref().sexp());
    }
    alloc(cx, s, |cx| Ok(cx.mk_char(bytes, enc)?.as_ref()))
}

/// `strlen(name)` for `mkChar` and `mkCharCE`, with GNU R's limit.
fn c_len(cx: &mut Cx, name: *const c_char) -> RResult<c_int> {
    // SAFETY: C's contract: a NUL-terminated string.
    let n = unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes().len();
    c_int::try_from(n).map_err(|_| cx.error("R character strings are limited to 2^31-1 bytes"))
}

/// `install(name)`: the symbol, allocating (and collecting first if due)
/// only for a name the isolate has not interned.
// R: names.c:install
pub(crate) fn install(cx: &mut Cx, s: Scope<'_>, name: &[u8]) -> RResult<Sexp> {
    if let Some(y) = cx.find_symbol(name) {
        return Ok(y.as_ref().sexp());
    }
    robigo_rtbuiltins::text::check_install_name(name).map_err(|m| cx.error(&m))?;
    alloc(cx, s, |cx| Ok(cx.install(name)?.as_ref()))
}

/// The cons of `car` and `cdr` (a call's cell when `lang`).
fn cons(cx: &mut Cx, s: Scope<'_>, car: Root<'_>, cdr: Root<'_>, lang: bool) -> RResult<Sexp> {
    alloc(cx, s, |cx| if lang { cx.lcons(car.bind(cx), cdr.bind(cx)) } else { cx.cons(car.bind(cx), cdr.bind(cx)) })
}

/// `listN(a...)` or `langN(a...)`: the cells of `items`, the first a call's
/// for `lang`.
fn list_of(cx: &mut Cx, s: Scope<'_>, items: &[Root<'_>], lang: bool) -> RResult<Sexp> {
    alloc(cx, s, |cx| {
        let mut r = cx.nil();
        for (i, x) in items.iter().enumerate().rev() {
            r = if lang && i == 0 { cx.lcons(x.bind(cx), r)? } else { cx.cons(x.bind(cx), r)? };
        }
        Ok(r)
    })
}

/// A length-one vector of `t` holding `v`.
fn scalar<T: robigo_rtcore::Plain + Copy>(cx: &mut Cx, s: Scope<'_>, v: T) -> RResult<Sexp> {
    alloc(cx, s, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))
}

/// Whether GNU R's `duplicate1` copies an object of type `t` (the others
/// it returns as they are, allocating nothing).
// R: duplicate.c:duplicate1
fn duplicates(t: u8) -> bool {
    !matches!(
        t,
        NILSXP | SYMSXP | ENVSXP | SPECIALSXP | BUILTINSXP | EXTPTRSXP | BCODESXP | WEAKREFSXP | CHARSXP | PROMSXP
    )
}

/// `R_MakeWeakRef`'s and `R_MakeWeakRefC`'s `NewWeakRef(key, val, fin,
/// onexit)`: GNU R's key check, the value duplicated if it is referenced,
/// then the reference, registered with the collector.
///
/// `why` says what the reference is to a start's input record: one a
/// start makes is registered with this process's collector, so an image of
/// the start must make it again (robigo_inputs::Kind::WeakRef).
// R: memory.c:NewWeakRef
#[track_caller]
pub(crate) fn new_weak_ref<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    key: Root<'_>,
    val: Root<'_>,
    fin: Root<'_>,
    onexit: bool,
    why: robigo_inputs::Why,
) -> RResult<Sexp> {
    if !matches!(key.bind(cx).sexptype(), NILSXP | ENVSXP | EXTPTRSXP | BCODESXP) {
        return Err(cx.error("can only weakly reference/finalize reference objects"));
    }
    robigo_inputs::volatile(robigo_inputs::Kind::WeakRef, why);
    safepoint(cx)?;
    let val = if val.bind(cx).maybe_referenced() {
        let o = s.out(cx);
        let r = o.root();
        cx.duplicate(val, o)?;
        r
    } else {
        val
    };
    let mut retried = None;
    loop {
        let (k, v, f) = (key.bind(cx).sexp(), val.bind(cx).sexp(), fin.bind(cx).sexp());
        // SAFETY: rooted objects of this isolate; the reference is rooted by
        // the collector's list once made (and by C, which gets it).
        match unsafe { cx.new_weak_ref_raw(k, v, f, onexit) } {
            Ok(w) => return Ok(w),
            // (need_gc raises GNU R's error when a collection cannot make
            // the room; a second refusal after one that did is GNU R's error
            // for its cause)
            Err(e) if retried == Some(e) => return Err(cx.refused_again(e)),
            Err(e) => {
                cx.need_gc(e)?;
                retried = Some(e);
            }
        }
    }
}

/// Register a C finalizer `fun` on `x` (shared by `R_RegisterCFinalizerEx`
/// and `R_new_custom_connection`), returning the created weak reference;
/// `why` as for [`new_weak_ref`].
#[track_caller]
pub(crate) fn register_c_finalizer_ex<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    x: Root<'_>,
    fun: *const c_void,
    onexit: bool,
    why: robigo_inputs::Why,
) -> RResult<Root<'s>> {
    let f = c_finalizer(cx, s, fun)?;
    let nil = s.root(cx, cx.nil());
    let wr = new_weak_ref(cx, s, x, nil, f, onexit, why)?;
    // SAFETY: `wr` is the freshly allocated live WEAKREFSXP of this isolate.
    Ok(s.root(cx, unsafe { Ref::from_sexp(wr, cx) }))
}

/// `MakeCFinalizer(fun)`: GNU R keeps a C finalizer's address in a raw
/// vector, which `R_RunWeakRefFinalizer` recognizes.
// R: memory.c:MakeCFinalizer
fn c_finalizer<'s>(cx: &mut Cx, s: Scope<'s>, fun: *const c_void) -> RResult<Root<'s>> {
    // (a code address kept in the heap, as an external pointer's)
    robigo_inputs::note_extptr(fun as usize);
    let bytes = (fun as usize).to_ne_bytes();
    let out = s.out(cx);
    let r = out.root();
    cx.build(out, |cx| Ok(cx.alloc_copy(&bytes)?.finish().into()))?;
    Ok(r)
}

/// `R_RegisterCFinalizer(s, fun)` from Rust: `fun` runs when `s` is
/// collected.
// R: memory.c:R_RegisterCFinalizer
/// `why` as for [`new_weak_ref`].
#[track_caller]
pub(crate) fn register_c_finalizer(
    cx: &mut Cx,
    x: Root<'_>,
    fun: *const c_void,
    why: robigo_inputs::Why,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let f = c_finalizer(cx, s, fun)?;
        let nil = s.root(cx, cx.nil());
        new_weak_ref(cx, s, x, nil, f, false, why).map(|_| ())
    })
}

/// `R_RegisterFinalizerEx(s, fun, onexit)` of an R function.
// R: memory.c:R_RegisterFinalizerEx
fn register_finalizer(cx: &mut Cx, s: Root<'_>, fun: Root<'_>, onexit: bool) -> RResult<()> {
    robigo_rt::fin::register_finalizer(cx, s, fun, onexit)
}

/// `R_alloc(nelem, eltsize)` from Rust: a block of the R_alloc stack, which
/// C keeps until `vmaxset` frees it. An empty request (`nelem * eltsize`
/// not above 0) is null, as GNU R's is.
// R: memory.c:R_alloc (LONG_VECTOR_SUPPORT)
pub(crate) fn r_alloc(cx: &mut Cx, s: Scope<'_>, nelem: usize, eltsize: c_int) -> RResult<*mut c_void> {
    // GNU R's dsize, in doubles against overflow
    let size = (nelem as f64) * (eltsize as f64);
    if size <= 0.0 {
        return Ok(std::ptr::null_mut());
    }
    if size > R_XLEN_T_MAX as f64 {
        let tb = size / 1024f64.powi(4);
        return Err(cx.error(&format!("cannot allocate memory block of size {tb:.0} Tb")));
    }
    // a raw vector of size + 1 bytes
    let bytes = size as usize + 1;
    let x = if bytes >= LARGE {
        cx.alloc_vector_rooted_raw(RAWSXP, bytes)?
    } else {
        safepoint(cx)?;
        build(cx, s, |cx| fresh_vector(cx, RAWSXP, bytes))?
    };
    // C keeps the block's address, wherever it likes: under
    // ROBIGO_GC_MOVE=1 the block must not move
    // SAFETY: the fresh raw vector, rooted.
    unsafe { cx.hand_to_c(x) };
    // SAFETY: a fresh raw vector of this heap, with no attributes.
    unsafe {
        cx.push_vmax(x);
        Ok(x.std_data().cast())
    }
}

/// `bytes` with a NUL after them in a block of the R_alloc stack, as GNU R's
/// `copyAndFreeStringBuffer` returns a translation.
// R: sysutils.c:copyAndFreeStringBuffer
pub(crate) fn r_alloc_cstr(cx: &mut Cx, s: Scope<'_>, bytes: &[u8]) -> RResult<*const c_char> {
    let p = r_alloc(cx, s, bytes.len() + 1, 1)?.cast::<u8>();
    // a request of at least one byte is never r_alloc's null
    assert!(!p.is_null(), "R_alloc of {} bytes gave null", bytes.len() + 1);
    // SAFETY: p is not null: a fresh block of bytes.len() + 2 bytes
    // (r_alloc's + 1).
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        *p.add(bytes.len()) = 0;
    }
    Ok(p.cast_const().cast())
}

/// Allocate `bytes.len()` bytes on the `R_alloc` stack and copy `bytes` into it.
pub(crate) fn r_alloc_bytes(cx: &mut Cx, s: Scope<'_>, bytes: &[u8]) -> RResult<*const u8> {
    let n = bytes.len().max(1);
    let p = r_alloc(cx, s, n, 1)?.cast::<u8>();
    assert!(!p.is_null(), "R_alloc of {n} bytes gave null");
    if !bytes.is_empty() {
        // SAFETY: `p` is a fresh block of at least `bytes.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
    }
    Ok(p.cast_const())
}

/// Shared start-input disposition for weak references and C finalizers
/// registered directly by C code.
const WEAK_REF_WHY: robigo_inputs::Why =
    robigo_inputs::Why::blocks("a weak reference made by C code (R_MakeWeakRef, R_RegisterCFinalizer)");

crate::entry_internal! {
    /// `allocVector(type, length)`'s full path: api.c's `Rf_allocVector`
    /// calls it when [`robigo_rtapi_alloc_vector_quiet`] cannot make the
    /// vector.
    // R: memory.c:allocVector3
    [2] fn robigo_rtapi_alloc_vector(t: c_uint, n: isize) -> Sexp => |cx, s| {
        alloc_vector(cx, s, t, n)
    }
}

entry! {
    /// `allocList(n)`.
    // R: memory.c:allocList
    [1] fn Rf_allocList(n: c_int) -> Sexp => |cx, s| {
        alloc_list(cx, s, n.max(0) as usize, false)
    }

    /// `allocLang(n)`.
    // R: memory.c:allocLang
    [1] fn Rf_allocLang(n: c_int) -> Sexp => |cx, s| {
        alloc_list(cx, s, n.max(0) as usize, true)
    }

    /// `allocS4Object()`.
    // R: memory.c:allocS4Object
    [0] fn Rf_allocS4Object() -> Sexp => |cx, s| {
        alloc(cx, s, |cx| {
            let nil = cx.nil().sexp();
            // SAFETY: fresh OBJSXP node with nil fields and S4 flag set.
            let x = unsafe { cx.alloc_node_raw(OBJSXP, nil, nil, nil) }?;
            // SAFETY: fresh S4SXP node of this isolate.
            unsafe { x.set_gp(x.gp() | robigo_heap::gp::S4) };
            // SAFETY: fresh S4SXP node of this isolate.
            Ok(unsafe { Ref::from_sexp(x, cx) })
        })
    }

    /// `R_MakeExternalPtrFn(p, tag, prot)`.
    // R: memory.c:R_MakeExternalPtrFn
    [3] fn R_MakeExternalPtrFn(p: *mut c_void, tag: Sexp, prot: Sexp) -> Sexp => |cx, s| {
        alloc(cx, s, |cx| {
            let (nil, t, pr) = (cx.nil().sexp(), tag.bind(cx).sexp(), prot.bind(cx).sexp());
            // SAFETY: rooted objects of this isolate.
            unsafe {
                let x = cx.alloc_node_raw(EXTPTRSXP, nil, pr, t)?;
                x.set_extptr_addr(p.cast());
                Ok(Ref::from_sexp(x, cx))
            }
        })
    }

    /// `cons(car, cdr)` (`CONS`).
    // R: memory.c:cons
    [2] fn Rf_cons(car: Sexp, cdr: Sexp) -> Sexp => |cx, s| {
        cons(cx, s, car, cdr, false)
    }

    /// `lcons(car, cdr)` (`LCONS`).
    // R: Rinlinedfuns.h:lcons
    [2] fn Rf_lcons(car: Sexp, cdr: Sexp) -> Sexp => |cx, s| {
        cons(cx, s, car, cdr, true)
    }

    // R: Rinlinedfuns.h:list1..list5, lang1..lang5
    [1] fn Rf_list1(a: Sexp) -> Sexp => |cx, s| { list_of(cx, s, &[a], false) }
    [2] fn Rf_list2(a: Sexp, b: Sexp) -> Sexp => |cx, s| { list_of(cx, s, &[a, b], false) }
    [3] fn Rf_list3(a: Sexp, b: Sexp, c: Sexp) -> Sexp => |cx, s| { list_of(cx, s, &[a, b, c], false) }
    [4] fn Rf_list4(a: Sexp, b: Sexp, c: Sexp, d: Sexp) -> Sexp => |cx, s| { list_of(cx, s, &[a, b, c, d], false) }
    [5] fn Rf_list5(a: Sexp, b: Sexp, c: Sexp, d: Sexp, e: Sexp) -> Sexp => |cx, s| {
        list_of(cx, s, &[a, b, c, d, e], false)
    }
    [1] fn Rf_lang1(a: Sexp) -> Sexp => |cx, s| { list_of(cx, s, &[a], true) }
    [2] fn Rf_lang2(a: Sexp, b: Sexp) -> Sexp => |cx, s| { list_of(cx, s, &[a, b], true) }
    [3] fn Rf_lang3(a: Sexp, b: Sexp, c: Sexp) -> Sexp => |cx, s| { list_of(cx, s, &[a, b, c], true) }
    [4] fn Rf_lang4(a: Sexp, b: Sexp, c: Sexp, d: Sexp) -> Sexp => |cx, s| { list_of(cx, s, &[a, b, c, d], true) }
    [5] fn Rf_lang5(a: Sexp, b: Sexp, c: Sexp, d: Sexp, e: Sexp) -> Sexp => |cx, s| {
        list_of(cx, s, &[a, b, c, d, e], true)
    }

    /// `mkChar(name)`.
    // R: envir.c:mkChar
    [1] fn Rf_mkChar(name: *const c_char) -> Sexp => |cx, s| {
        let n = c_len(cx, name)?;
        mk_char_len_ce(cx, s, name, n, 0)
    }

    /// `mkCharCE(name, enc)`.
    // R: envir.c:mkCharCE
    [2] fn Rf_mkCharCE(name: *const c_char, enc: c_int) -> Sexp => |cx, s| {
        let n = c_len(cx, name)?;
        mk_char_len_ce(cx, s, name, n, enc)
    }

    /// `mkCharLen(name, len)`.
    // R: envir.c:mkCharLen
    [2] fn Rf_mkCharLen(name: *const c_char, len: c_int) -> Sexp => |cx, s| {
        mk_char_len_ce(cx, s, name, len, 0)
    }

    /// `mkCharLenCE(name, len, enc)`.
    // R: envir.c:mkCharLenCE
    [3] fn Rf_mkCharLenCE(name: *const c_char, len: c_int, enc: c_int) -> Sexp => |cx, s| {
        mk_char_len_ce(cx, s, name, len, enc)
    }

    /// `mkString(s)`: the character vector first (which collects if due),
    /// then the string.
    // R: Rinlinedfuns.h:mkString
    [1] fn Rf_mkString(name: *const c_char) -> Sexp => |cx, s| {
        // SAFETY: C's contract: a NUL-terminated string.
        let bytes = unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes();
        alloc(cx, s, |cx| {
            let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
            v.set(0, cx.mk_char(bytes, Encoding::Native)?);
            Ok(v.finish().into())
        })
    }

    /// `ScalarRaw(x)`.
    // R: Rinlinedfuns.h:ScalarRaw
    [1] fn Rf_ScalarRaw(x: c_uint) -> Sexp => |cx, s| { scalar(cx, s, x as u8) }
}

crate::entry_internal! {
    /// `ScalarInteger(x)`'s full path (api.c's `Rf_ScalarInteger`, as for
    /// `allocVector`).
    // R: Rinlinedfuns.h:ScalarInteger
    [1] fn robigo_rtapi_scalar_integer(x: c_int) -> Sexp => |cx, s| { scalar(cx, s, x) }

    /// `ScalarReal(x)`'s full path (api.c's `Rf_ScalarReal`, as for
    /// `allocVector`).
    // R: Rinlinedfuns.h:ScalarReal
    [0] fn robigo_rtapi_scalar_real(x: f64) -> Sexp => |cx, s| { scalar(cx, s, x) }

    /// `ScalarComplex(x)` body (api.c unpacks the 16-byte `Rcomplex`).
    // R: Rinlinedfuns.h:ScalarComplex
    [0] fn robigo_rtapi_scalar_complex(r: f64, i: f64) -> Sexp => |cx, s| {
        scalar(cx, s, robigo_rtcore::Rcomplex { r, i })
    }
}

entry! {
    /// `allocMatrix(mode, nrow, ncol)`.
    // R: array.c:allocMatrix
    [3] fn Rf_allocMatrix(mode: c_uint, nrow: c_int, ncol: c_int) -> Sexp => |cx, s| {
        if nrow < 0 || ncol < 0 {
            return Err(cx.error("negative extents to matrix"));
        }
        if (nrow as f64) * (ncol as f64) > R_XLEN_T_MAX as f64 {
            return Err(cx.error("allocMatrix: too many elements specified"));
        }
        let n = (nrow as isize) * (ncol as isize);
        let v = alloc_vector(cx, s, mode, n)?;
        // SAFETY: fresh vector of this isolate, rooted right away.
        let vr = s.root(cx, unsafe { Ref::from_sexp(v, cx) });
        let dim = s.out(cx);
        let dimr = dim.root();
        cx.build(dim, |cx| Ok(cx.alloc_copy(&[nrow, ncol])?.finish().into()))?;
        robigo_rtbuiltins::attrib::set::set_attrib(cx, vr, b"dim", dimr)?;
        Ok(vr.bind(cx).sexp())
    }

    /// `alloc3DArray(mode, nrow, ncol, nface)`.
    // R: array.c:alloc3DArray
    [4] fn Rf_alloc3DArray(mode: c_uint, nrow: c_int, ncol: c_int, nface: c_int) -> Sexp => |cx, s| {
        if nrow < 0 || ncol < 0 || nface < 0 {
            return Err(cx.error("negative extents to 3D array"));
        }
        if (nrow as f64) * (ncol as f64) * (nface as f64) > R_XLEN_T_MAX as f64 {
            return Err(cx.error("alloc3Darray: too many elements specified"));
        }
        let n = (nrow as isize) * (ncol as isize) * (nface as isize);
        let v = alloc_vector(cx, s, mode, n)?;
        // SAFETY: fresh vector of this isolate, rooted right away.
        let vr = s.root(cx, unsafe { Ref::from_sexp(v, cx) });
        let dim = s.out(cx);
        let dimr = dim.root();
        cx.build(dim, |cx| Ok(cx.alloc_copy(&[nrow, ncol, nface])?.finish().into()))?;
        robigo_rtbuiltins::attrib::set::set_attrib(cx, vr, b"dim", dimr)?;
        Ok(vr.bind(cx).sexp())
    }

    /// `allocArray(mode, dims)`.
    // R: array.c:allocArray, dim2total
    [2] fn Rf_allocArray(mode: c_uint, dims: Sexp) -> Sexp => |cx, s| {
        let mut dn: f64 = 1.0;
        {
            let r = dims.bind(cx);
            if r.sexptype() == NILSXP || r.len() == Some(0) {
                return Err(cx.error("'dim' cannot be of length 0"));
            }
            let Some(iv) = r.as_vector::<i32>() else {
                let t = crate::errors::r_type_to_char(r);
                return Err(cx.error(&format!("INTEGER() can only be applied to a 'integer', not a '{t}'")));
            };
            for i in 0..iv.len() {
                let d = iv.get(i);
                if d == robigo_heap::NA_INTEGER {
                    return Err(cx.error("the dims contain missing values"));
                }
                if d < 0 {
                    return Err(cx.error("the dims contain negative values"));
                }
                if d != 0 {
                    dn *= d as f64;
                } else {
                    dn = 0.0;
                }
            }
        }
        if dn > R_XLEN_T_MAX as f64 {
            return Err(cx.error("'allocArray': too many elements specified by 'dims'"));
        }
        let n = dn as isize;
        let dup_o = s.out(cx);
        let dup_dims = dup_o.root();
        cx.duplicate(dims, dup_o)?;
        let v = alloc_vector(cx, s, mode, n)?;
        // SAFETY: fresh vector of this isolate, rooted right away.
        let vr = s.root(cx, unsafe { Ref::from_sexp(v, cx) });
        robigo_rtbuiltins::attrib::set::set_attrib(cx, vr, b"dim", dup_dims)?;
        Ok(vr.bind(cx).sexp())
    }

    /// `mkNamed(TYP, names)`: vector of type `TYP` with `names` terminated by `""`.
    // R: Rinlinedfuns.h:mkNamed
    [2] fn Rf_mkNamed(t: c_uint, names: *const c_void) -> Sexp => |cx, s| {
        let ptr = names.cast::<*const c_char>();
        let mut items: Vec<&[u8]> = Vec::new();
        let mut idx = 0usize;
        loop {
            // SAFETY: C's contract: NULL-or-empty-string-terminated array of C strings.
            let p = unsafe { *ptr.add(idx) };
            if p.is_null() {
                break;
            }
            // SAFETY: C's contract: NUL-terminated string.
            let b = unsafe { std::ffi::CStr::from_ptr(p) }.to_bytes();
            if b.is_empty() {
                break;
            }
            items.push(b);
            idx += 1;
        }
        let v = alloc_vector(cx, s, t, items.len() as isize)?;
        // SAFETY: fresh vector of this isolate, rooted right away.
        let vr = s.root(cx, unsafe { Ref::from_sexp(v, cx) });
        let nms = s.out(cx);
        let nmsr = nms.root();
        cx.build(nms, |cx| {
            let mut sv = cx.alloc_vector::<robigo_rtcore::Char<'_>>(items.len())?;
            for (i, b) in items.iter().enumerate() {
                sv.set(i, cx.mk_char(b, Encoding::Native)?);
            }
            Ok(sv.finish().into())
        })?;
        robigo_rtbuiltins::attrib::set::set_attrib(cx, vr, b"names", nmsr)?;
        Ok(vr.bind(cx).sexp())
    }

    /// `ScalarString(x)` of a CHARSXP.
    // R: Rinlinedfuns.h:ScalarString
    [1] fn Rf_ScalarString(x: Sexp) -> Sexp => |cx, s| {
        alloc(cx, s, |cx| {
            let Some(c) = x.bind(cx).as_char() else {
                // SET_STRING_ELT's check
                return Ok(cx.nil());
            };
            let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
            v.set(0, c);
            Ok(v.finish().into())
        })
        .and_then(|r| {
            if r == cx.nil().sexp() {
                Err(crate::errors::charsxp_error(cx, x))
            } else {
                Ok(r)
            }
        })
    }

    /// `install(name)`.
    // R: names.c:install
    [1] fn Rf_install(name: *const c_char) -> Sexp => |cx, s| {
        // SAFETY: C's contract: a NUL-terminated string.
        let bytes = unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes();
        install(cx, s, bytes)
    }

    /// `duplicate(x)`.
    // R: duplicate.c:duplicate
    [1] fn Rf_duplicate(x: Sexp) -> Sexp => |cx, s| {
        if !duplicates(x.bind(cx).sexptype()) {
            return Ok(x.bind(cx).sexp());
        }
        safepoint(cx)?;
        let o = s.out(cx);
        let r = o.root();
        cx.duplicate(x, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `shallow_duplicate(x)`.
    // R: duplicate.c:shallow_duplicate
    [1] fn Rf_shallow_duplicate(x: Sexp) -> Sexp => |cx, s| {
        if !duplicates(x.bind(cx).sexptype()) {
            return Ok(x.bind(cx).sexp());
        }
        safepoint(cx)?;
        let o = s.out(cx);
        let r = o.root();
        cx.shallow_duplicate(x, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `lengthgets(x, len)`.
    // R: builtin.c:lengthgets
    [2] fn Rf_lengthgets(x: Sexp, len: c_int) -> Sexp => |cx, s| {
        lengthgets(cx, s, x, len as isize)
    }

    /// `xlengthgets(x, len)`.
    // R: builtin.c:xlengthgets
    [2] fn Rf_xlengthgets(x: Sexp, len: isize) -> Sexp => |cx, s| {
        lengthgets(cx, s, x, len)
    }

    /// `PairToVectorList(x)`.
    // R: coerce.c:PairToVectorList
    [1] fn Rf_PairToVectorList(x: Sexp) -> Sexp => |cx, s| {
        alloc(cx, s, |cx| robigo_rtbuiltins::coerce::vector::pair_to_vector_list(cx, x.bind(cx)))
    }

    /// `VectorToPairList(x)`.
    // R: coerce.c:VectorToPairList
    [1] fn Rf_VectorToPairList(x: Sexp) -> Sexp => |cx, s| {
        safepoint(cx)?;
        let o = s.out(cx);
        let r = o.root();
        robigo_rtbuiltins::coerce::vector::vector_to_pair_list_fill(cx, x, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `R_PreserveObject(x)`: GNU R conses onto its precious list, so this
    /// collects first if due.
    // R: memory.c:R_PreserveObject
    [1] fn R_PreserveObject(x: Sexp) -> () => |cx, _s| {
        safepoint(cx)?;
        let o = x.bind(cx).sexp();
        // SAFETY: a rooted object of this isolate.
        unsafe { cx.preserve_raw(o) };
        Ok(())
    }

    /// `R_alloc(nelem, eltsize)`: a block of the R_alloc stack, freed by
    /// `vmaxset` (a `.Call`'s end, an exit's stop).
    // R: memory.c:R_alloc
    [2] fn R_alloc(nelem: usize, eltsize: c_int) -> *mut c_void => |cx, s| {
        r_alloc(cx, s, nelem, eltsize)
    }

    /// `R_gc()`: a full collection, then `R_RunPendingFinalizers()`.
    // R: memory.c:R_gc
    [0] fn R_gc() -> () => |cx, _s| {
        robigo_rt::fin::gc(cx);
        Ok(())
    }

    /// `R_RunPendingFinalizers()`.
    // R: memory.c:R_RunPendingFinalizers
    [0] fn R_RunPendingFinalizers() -> () => |cx, _s| {
        robigo_rt::fin::run_pending_finalizers(cx);
        Ok(())
    }

    /// `R_MakeExternalPtr(p, tag, prot)`.
    // R: memory.c:R_MakeExternalPtr
    [3] fn R_MakeExternalPtr(p: *mut c_void, tag: Sexp, prot: Sexp) -> Sexp => |cx, s| {
        alloc(cx, s, |cx| {
            let (nil, t, pr) = (cx.nil().sexp(), tag.bind(cx).sexp(), prot.bind(cx).sexp());
            // SAFETY: rooted objects of this isolate; an EXTPTRSXP's car is
            // its address (untraced), its cdr the protected value, its tag
            // the tag (memory.c's EXTPTR_PROT and EXTPTR_TAG).
            unsafe {
                let x = cx.alloc_node_raw(EXTPTRSXP, nil, pr, t)?;
                x.set_extptr_addr(p.cast());
                Ok(Ref::from_sexp(x, cx))
            }
        })
    }

    /// `R_MakeWeakRef(key, val, fin, onexit)`.
    // R: memory.c:R_MakeWeakRef
    [4] fn R_MakeWeakRef(key: Sexp, val: Sexp, fin: Sexp, onexit: c_int) -> Sexp => |cx, s| {
        if !matches!(fin.bind(cx).sexptype(), NILSXP | CLOSXP | BUILTINSXP | SPECIALSXP) {
            return Err(cx.error("finalizer must be a function or NULL"));
        }
        new_weak_ref(cx, s, key, val, fin, onexit != 0, WEAK_REF_WHY)
    }

    /// `R_RunWeakRefFinalizer(w)`: clear the reference and run its
    /// finalizer now.
    // R: memory.c:R_RunWeakRefFinalizer
    [1] fn R_RunWeakRefFinalizer(w: Sexp) -> () => |cx, _s| {
        robigo_rt::fin::run_weak_ref_finalizer(cx, w)
    }

    /// `R_MakeWeakRefC(key, val, fin, onexit)`.
    // R: memory.c:R_MakeWeakRefC
    [4] fn R_MakeWeakRefC(key: Sexp, val: Sexp, fin: *const c_void, onexit: c_int) -> Sexp => |cx, s| {
        safepoint(cx)?;
        let f = c_finalizer(cx, s, fin)?;
        new_weak_ref(cx, s, key, val, f, onexit != 0, WEAK_REF_WHY)
    }

    /// `R_RegisterCFinalizerEx(s, fun, onexit)`: `R_MakeWeakRefC(s,
    /// R_NilValue, fun, onexit)`.
    // R: memory.c:R_RegisterCFinalizerEx
    [3] fn R_RegisterCFinalizerEx(x: Sexp, fun: *const c_void, onexit: c_int) -> () => |cx, s| {
        safepoint(cx)?;
        let f = c_finalizer(cx, s, fun)?;
        let nil = s.root(cx, cx.nil());
        new_weak_ref(cx, s, x, nil, f, onexit != 0, WEAK_REF_WHY).map(|_| ())
    }

    /// `R_RegisterCFinalizer(s, fun)`.
    // R: memory.c:R_RegisterCFinalizer
    [2] fn R_RegisterCFinalizer(x: Sexp, fun: *const c_void) -> () => |cx, s| {
        safepoint(cx)?;
        let f = c_finalizer(cx, s, fun)?;
        let nil = s.root(cx, cx.nil());
        new_weak_ref(cx, s, x, nil, f, false, WEAK_REF_WHY).map(|_| ())
    }

    /// `R_RegisterFinalizerEx(s, fun, onexit)` of an R function.
    // R: memory.c:R_RegisterFinalizerEx
    [3] fn R_RegisterFinalizerEx(x: Sexp, fun: Sexp, onexit: c_int) -> () => |cx, _s| {
        safepoint(cx)?;
        register_finalizer(cx, x, fun, onexit != 0)
    }

    /// `R_RegisterFinalizer(s, fun)`.
    // R: memory.c:R_RegisterFinalizer
    [2] fn R_RegisterFinalizer(x: Sexp, fun: Sexp) -> () => |cx, _s| {
        safepoint(cx)?;
        register_finalizer(cx, x, fun, false)
    }
}

/// `xlengthgets(x, len)` with builtin.c's checks.
// R: builtin.c:xlengthgets
fn lengthgets(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, len: isize) -> RResult<Sexp> {
    let r = x.bind(cx);
    let t = r.sexptype();
    let vector = robigo_heap::is_vector_type(t) && t != CHARSXP;
    if !vector && !matches!(t, NILSXP | LISTSXP) {
        return Err(cx.error("cannot set length of non-(vector or list)"));
    }
    if len < 0 {
        return Err(cx.error("invalid value"));
    }
    if t == NILSXP && len > 0 {
        cx.warning("length of NULL cannot be changed")?;
    }
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, "lengthgets of an ALTREP vector"));
    }
    let lenx = match t {
        NILSXP => 0,
        LISTSXP => std::iter::successors(x.bind(cx).as_cons(), |c| c.cdr().as_cons()).count(),
        _ => x.bind(cx).len().unwrap_or(0),
    };
    let len = len as usize;
    if lenx == len {
        return Ok(x.bind(cx).sexp());
    }
    // the copy reads INTEGER(x), REAL(x), ... for each element it copies:
    // one of robigo's sequences expands (its Dataptr), unless none is
    if lenx.min(len) > 0 {
        cx.materialize(x)?;
    }
    alloc(cx, s, |cx| xlengthgets(cx, x.bind(cx), lenx, len))
}

/// builtin.c's `xlengthgets` after its checks: a new object of `x`'s type
/// and length `len`, `x`'s first elements, then NA (raw 0, list and
/// pairlist NULL); the names likewise, padded with "" (no other attribute
/// is kept). `lenx` is `xlength(x)`.
// R: builtin.c:xlengthgets
fn xlengthgets<'g>(cx: &'g Cx, x: Ref<'g>, lenx: usize, len: usize) -> Result<Ref<'g>, NeedGc> {
    use robigo_rtcore::{Char, Lgl, Rcomplex, View};
    let t = x.sexptype();
    if t == NILSXP {
        return fresh_vector(cx, NILSXP, len);
    }
    if t == LISTSXP {
        let cells: Vec<_> = std::iter::successors(x.as_cons(), |c| c.cdr().as_cons()).collect();
        let nil = cx.nil();
        let mut r = nil;
        for i in (0..len).rev() {
            r = match cells.get(i) {
                Some(c) => match c.tag().as_sym() {
                    Some(tag) => cx.cons_tagged(c.car(), r, tag)?,
                    None => cx.cons(c.car(), r)?,
                },
                None => cx.cons(nil, r)?,
            };
        }
        return Ok(r);
    }
    let names = robigo_rtbuiltins::attrib::names(x).and_then(|n| n.as_vector::<Char<'g>>());
    macro_rules! plain {
        ($ty:ty, $v:expr, $na:expr) => {{
            let v = $v;
            cx.alloc_with::<$ty>(len, |i| if i < lenx { v.get(i) } else { $na })?.finish().into()
        }};
    }
    let r: Ref<'g> = match x.view() {
        View::Lgl(v) => plain!(Lgl, v, Lgl::NA),
        View::Int(v) => plain!(i32, v, robigo_heap::NA_INTEGER),
        View::Real(v) => plain!(f64, v, robigo_heap::NA_REAL),
        View::Cplx(v) => plain!(Rcomplex, v, Rcomplex { r: robigo_heap::NA_REAL, i: robigo_heap::NA_REAL }),
        View::Raw(v) => plain!(u8, v, 0),
        View::Str(v) => {
            let mut r = cx.alloc_vector::<Char<'g>>(len)?;
            for i in 0..len {
                r.set(i, if i < lenx { v.get(i) } else { cx.na_string() });
            }
            r.finish().into()
        }
        View::List(v) | View::Expr(v) => {
            let mut r = if t == EXPRSXP { cx.alloc_expression(len)? } else { cx.alloc_vector::<Ref<'g>>(len)? };
            for i in 0..lenx.min(len) {
                r.set(i, v.get(i));
            }
            r.finish().into()
        }
        _ => return Ok(x),
    };
    if let Some(nm) = names {
        let mut n = cx.alloc_vector::<Char<'g>>(len)?;
        for i in 0..lenx.min(len) {
            n.set(i, nm.get(i));
        }
        let names = n.finish();
        let sym = cx.sym(RSym::Names);
        let attr = cx.cons_tagged(names.into(), cx.nil(), sym)?;
        // SAFETY: `r` is fresh: its attribute slot takes no barrier, and
        // the pairlist is fresh too.
        unsafe { r.sexp().set_attrib(attr.sexp()) };
    }
    Ok(r)
}

/// A fresh vector of type `t` and length `n` under `&Cx` (NULL for NILSXP).
fn fresh_vector(cx: &Cx, t: u8, n: usize) -> Result<Ref<'_>, NeedGc> {
    if t == NILSXP {
        return Ok(cx.nil());
    }
    let x = cx.alloc_vector_raw(t, n)?;
    // SAFETY: fresh, of this heap.
    Ok(unsafe { Ref::from_sexp(x, cx) })
}

/// `allocVector(t, n)` with no machine entry, for api.c's `Rf_allocVector`,
/// `Rf_ScalarInteger` and `Rf_ScalarReal`: a small vector straight from the
/// heap when its export would neither collect nor fail
/// ([`robigo_rtcore::alloc_vector_for_c`]), else null, and api.c calls the
/// export. It allocates as the export does (the same vector, counted the
/// same way) and never collects.
///
/// # Safety
/// As [`robigo_rtcore::alloc_vector_for_c`]: `g` is the thread's block
/// (`robigo_cg`), not null, and no signal handler or other asynchronous
/// code calls this. Outside a native entry it returns null, and the export
/// aborts.
// R: memory.c:allocVector3
pub(crate) unsafe extern "C" fn robigo_rtapi_alloc_vector_quiet(
    g: *mut robigo_rtcore::CGlobals,
    t: c_uint,
    n: isize,
) -> Sexp {
    // (a negative length is a huge one, which the quiet path refuses, and
    // the export reports)
    // SAFETY: the caller's contract is alloc_vector_for_c's.
    unsafe { robigo_rtcore::alloc_vector_for_c(g, t, n as usize) }.unwrap_or(Sexp::NULL)
}

/// `ScalarLogical(x)` for api.c's `Rf_ScalarLogical`: GNU R's shared
/// `R_TrueValue`, `R_FalseValue` or `R_LogicalNAValue`, allocating nothing
/// ([`robigo_rtcore::logical_for_c`]).
///
/// # Safety
/// As [`robigo_rtapi_alloc_vector_quiet`].
// R: Rinlinedfuns.h:ScalarLogical
pub(crate) unsafe extern "C" fn robigo_rtapi_scalar_logical(g: *mut robigo_rtcore::CGlobals, x: c_int) -> Sexp {
    // SAFETY: the caller's contract is logical_for_c's.
    unsafe { robigo_rtcore::logical_for_c(g, x) }
}

/// `R_ReleaseObject(x)`: cannot collect (GNU R's `DeleteFromList` allocates
/// nothing).
///
/// # Safety
/// C code of the thread's isolate calls it, with an isolate current, and
/// `x` is null or one of its objects that the caller preserved
/// (`R_PreserveObject`): the release ends that preservation, not another
/// owner's ([`robigo_heap::Core::release`]).
// R: memory.c:R_ReleaseObject
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_ReleaseObject(x: Sexp) {
    // SAFETY: called from C code of the thread's isolate; releasing does
    // not collect.
    unsafe { robigo_rtcore::enter_leaf_mut(|cx| cx.release_raw(x)) }
}

/// `vmaxget()`: R_alloc's stack top.
///
/// # Safety
/// C code of the thread's isolate calls it, with an isolate current.
// R: memory.c:vmaxget
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vmaxget() -> *mut c_void {
    // SAFETY: called from C code of the thread's isolate.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.vmax().as_ptr().cast()) }
}

/// `vmaxset(v)`: drop the R_alloc blocks made since `vmaxget()` returned
/// `v`.
///
/// # Safety
/// C code of the thread's isolate calls it, with an isolate current, and
/// `v` is null or what `vmaxget()` returned in a frame still live.
// R: memory.c:vmaxset
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vmaxset(v: *const c_void) {
    // SAFETY: called from C code of the thread's isolate; `v` is what
    // vmaxget returned in a frame still live (C's contract), or null.
    unsafe {
        robigo_rtcore::enter_leaf_mut(|cx| {
            let x = if v.is_null() { cx.nil().sexp() } else { Sexp::from_ptr(v.cast_mut().cast()) };
            cx.set_vmax(x);
        })
    }
}
