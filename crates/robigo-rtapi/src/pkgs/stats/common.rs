//! Shared helpers for the pure-Rust `stats` native library port.

use robigo_heap::{NA_INTEGER, NA_LOGICAL, NA_REAL};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Lgl, NeedGc, RResult, Ref, Root, Scope, Sexp, View};

/// Whether `x` is R's `NA_real_` payload (not a general `NaN`).
#[inline]
pub(super) fn is_na_real(x: f64) -> bool {
    x.is_nan() && (x.to_bits() & 0xffff_ffff) == 1954
}

/// Retry `f` on `NeedGc` and return a rooted `Root<'s>`.
#[cold]
pub(super) fn build_root<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    f: impl for<'g> FnMut(&'g Cx) -> Result<Ref<'g>, NeedGc>,
) -> RResult<Root<'s>> {
    let out = s.out(cx);
    let r = out.root();
    cx.build(out, f)?;
    Ok(r)
}

/// Flush any warnings or allocation errors queued by `robigo-numerics` onto `cx`.
#[cold]
pub(super) fn flush_nmath(cx: &mut Cx) -> RResult<()> {
    if !robigo_numerics::pending() {
        return Ok(());
    }
    let alloc_err = robigo_numerics::take_alloc_error();
    let warnings = robigo_numerics::take_warnings();
    for w in warnings {
        cx.warning(w.strip_suffix('\n').unwrap_or(&w))?;
    }
    if let Some(err) = alloc_err {
        return Err(cx.error(&err));
    }
    Ok(())
}

/// `SHALLOW_DUPLICATE_ATTRIB(to, from)`: copy `from`'s attributes
/// (shallowly duplicated) and OBJECT/S4 bits onto `to`.
// R: memory.c:SHALLOW_DUPLICATE_ATTRIB
#[cold]
pub(super) fn shallow_duplicate_attrib(cx: &mut Cx, to: Root<'_>, from: Root<'_>) -> RResult<()> {
    let obj = from.bind(cx).is_object();
    let s4 = from.bind(cx).is_s4();
    let has_attrib = from.bind(cx).attrib().is_some_and(|a| a.sexptype() != NILSXP);
    if has_attrib {
        cx.scope(|cx, s| {
            let a = from.bind(cx).attrib().unwrap();
            let ar = s.root(cx, a);
            let o = s.out(cx);
            let dup = o.root();
            cx.shallow_duplicate(ar, o)?;
            cx.set_attrib_list(to, dup);
            Ok(())
        })?;
    } else {
        cx.scope(|cx, s| {
            let nil = s.root(cx, cx.nil());
            cx.set_attrib_list(to, nil);
            Ok(())
        })?;
    }
    cx.set_object_bit(to, obj);
    cx.set_s4_bit(to, s4);
    Ok(())
}

/// Allocate a rooted `REALSXP` of length `n` (zero-initialized).
#[cold]
pub(super) fn alloc_real<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| {
        let mut v = cx.alloc_vector::<f64>(n)?;
        v.as_mut_slice().fill(0.0);
        Ok(v.finish().as_ref())
    })
}

/// Allocate a rooted `REALSXP` initialized from `xs`.
#[cold]
pub(super) fn alloc_real_copy<'s>(cx: &mut Cx, s: Scope<'s>, xs: &[f64]) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_copy(xs).map(|v| v.finish().as_ref()))
}

/// Allocate a rooted `INTSXP` of length `n` (zero-initialized).
#[cold]
pub(super) fn alloc_int<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| {
        let mut v = cx.alloc_vector::<i32>(n)?;
        v.as_mut_slice().fill(0);
        Ok(v.finish().as_ref())
    })
}

/// Allocate a rooted `INTSXP` initialized from `xs`.
#[cold]
pub(super) fn alloc_int_copy<'s>(cx: &mut Cx, s: Scope<'s>, xs: &[i32]) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_copy(xs).map(|v| v.finish().as_ref()))
}

/// Allocate a rooted `LGLSXP` of length `n` (zero-initialized).
#[cold]
pub(super) fn alloc_lgl<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| {
        let mut v = cx.alloc_vector::<Lgl>(n)?;
        v.as_mut_slice().fill(Lgl(0));
        Ok(v.finish().as_ref())
    })
}

/// Allocate a rooted `VECSXP` of length `n` (filled with `R_NilValue`).
#[cold]
pub(super) fn alloc_list<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_vector::<Ref<'_>>(n).map(|v| v.finish().as_ref()))
}

/// Allocate a rooted `STRSXP` of length `n` (filled with `""`).
#[cold]
pub(super) fn alloc_str<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_vector::<Char<'_>>(n).map(|v| v.finish().as_ref()))
}

/// Allocate a rooted `REALSXP` matrix of dimensions `(nrow, ncol)`.
#[cold]
pub(super) fn alloc_matrix_real<'s>(cx: &mut Cx, s: Scope<'s>, nrow: usize, ncol: usize) -> RResult<Root<'s>> {
    let n = nrow.checked_mul(ncol).ok_or_else(|| cx.error("allocMatrix: too many elements specified"))?;
    let m = alloc_real(cx, s, n)?;
    let dim = alloc_int_copy(cx, s, &[nrow as i32, ncol as i32])?;
    robigo_rtbuiltins::attrib::set_attrib(cx, m, b"dim", dim)?;
    Ok(m)
}

/// Allocate a rooted `INTSXP` matrix of dimensions `(nrow, ncol)`.
#[cold]
pub(super) fn alloc_matrix_int<'s>(cx: &mut Cx, s: Scope<'s>, nrow: usize, ncol: usize) -> RResult<Root<'s>> {
    let n = nrow.checked_mul(ncol).ok_or_else(|| cx.error("allocMatrix: too many elements specified"))?;
    let m = alloc_int(cx, s, n)?;
    let dim = alloc_int_copy(cx, s, &[nrow as i32, ncol as i32])?;
    robigo_rtbuiltins::attrib::set_attrib(cx, m, b"dim", dim)?;
    Ok(m)
}

/// Allocate a scalar `REALSXP`.
#[cold]
pub(super) fn scalar_real<'s>(cx: &mut Cx, s: Scope<'s>, x: f64) -> RResult<Root<'s>> {
    alloc_real_copy(cx, s, &[x])
}

/// Allocate a scalar `INTSXP`.
#[cold]
pub(super) fn scalar_int<'s>(cx: &mut Cx, s: Scope<'s>, x: i32) -> RResult<Root<'s>> {
    alloc_int_copy(cx, s, &[x])
}

/// Allocate a scalar `LGLSXP`.
#[cold]
pub(super) fn scalar_lgl<'s>(cx: &mut Cx, s: Scope<'s>, x: i32) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_copy(&[Lgl(x)]).map(|v| v.finish().as_ref()))
}

/// The shared logical `ScalarLogical(x)` returns (`R_TrueValue`,
/// `R_FalseValue`, `R_LogicalNAValue`).
pub(super) fn shared_lgl<'s>(cx: &mut Cx, s: Scope<'s>, x: i32) -> RResult<Root<'s>> {
    Ok(s.root(cx, cx.logical_value(x)))
}

/// Allocate a scalar `STRSXP` from bytes.
#[cold]
pub(super) fn scalar_str<'s>(cx: &mut Cx, s: Scope<'s>, bytes: &[u8]) -> RResult<Root<'s>> {
    let out = alloc_str(cx, s, 1)?;
    set_str_elt(cx, out, 0, bytes)?;
    Ok(out)
}

/// Set element `idx` of a `VECSXP`/`EXPRSXP` to `val`.
#[cold]
pub(super) fn set_vec_elt(cx: &mut Cx, v: Root<'_>, idx: usize, val: Root<'_>) -> RResult<()> {
    cx.set_vector_elt_shared(v, idx, val)
}

/// Set element `idx` of a `STRSXP` to a rooted `CHARSXP`.
#[cold]
pub(super) fn set_str_char(cx: &mut Cx, v: Root<'_>, idx: usize, ch: Root<'_>) -> RResult<()> {
    cx.unique_list(v)?.set(idx, ch);
    Ok(())
}

/// Set element `idx` of a `STRSXP` to `bytes` (native/UTF-8 encoding).
#[cold]
pub(super) fn set_str_elt(cx: &mut Cx, v: Root<'_>, idx: usize, bytes: &[u8]) -> RResult<()> {
    let enc = if bytes.is_ascii() { Encoding::Native } else { Encoding::Utf8 };
    cx.scope(|cx, s| {
        let cr = build_root(cx, s, |cx| cx.mk_char(bytes, enc).map(|c| c.as_ref()))?;
        cx.unique_list(v)?.set(idx, cr);
        Ok(())
    })
}

/// Coerce `x` to `ty`, returning a rooted result.
#[cold]
pub(super) fn coerce_vec<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, ty: u8) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    robigo_rtbuiltins::coerce::coerce_vector(cx, x, ty, o)?;
    Ok(r)
}

/// Read all elements of a `REALSXP` (including built-in and package ALTREP) into a `Vec<f64>`.
#[cold]
pub(super) fn read_real_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<f64>> {
    match x.bind(cx).view() {
        View::Real(r) => Ok(match r.dataptr_or_null() {
            Some(s) => s.to_vec(),
            None => (0..r.len()).map(|i| r.get(i)).collect(),
        }),
        View::Alt(_) if x.bind(cx).sexptype() == REALSXP => {
            let n = cx.altrep_length(x)?;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(cx.altreal_elt(x, i)?);
            }
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
}

/// Read all elements of an `INTSXP` (including built-in and package ALTREP) into a `Vec<i32>`.
#[cold]
pub(super) fn read_int_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<i32>> {
    match x.bind(cx).view() {
        View::Int(v) => Ok(match v.dataptr_or_null() {
            Some(s) => s.to_vec(),
            None => (0..v.len()).map(|i| v.get(i)).collect(),
        }),
        View::Alt(_) if x.bind(cx).sexptype() == INTSXP => {
            let n = cx.altrep_length(x)?;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(cx.altinteger_elt(x, i)?);
            }
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
}

/// Read all elements of a `LGLSXP` (including built-in and package ALTREP) into a `Vec<i32>`.
#[cold]
pub(super) fn read_lgl_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<i32>> {
    match x.bind(cx).view() {
        View::Lgl(v) => Ok(match v.dataptr_or_null() {
            Some(s) => s.iter().map(|l| l.0).collect(),
            None => (0..v.len()).map(|i| v.get(i).0).collect(),
        }),
        View::Alt(_) if x.bind(cx).sexptype() == LGLSXP => {
            let n = cx.altrep_length(x)?;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(cx.altinteger_elt(x, i)?);
            }
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
}

/// Read element `idx` of a `STRSXP` (including package ALTREP) as a rooted `CHARSXP`.
#[cold]
pub(super) fn get_str_char<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, idx: usize) -> RResult<Root<'s>> {
    if x.bind(cx).is_altrep() {
        let raw = cx.altstring_elt(x, idx)?;
        // SAFETY: `altstring_elt` returns a live CHARSXP of this isolate.
        Ok(s.root(cx, unsafe { Ref::from_sexp(raw, cx) }))
    } else {
        let v = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        Ok(s.root(cx, v.get(idx).as_ref()))
    }
}

/// Read all elements of a `CPLXSXP` (including package ALTREP) into a `Vec<(f64, f64)>`.
#[cold]
pub(super) fn read_cplx_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<(f64, f64)>> {
    match x.bind(cx).view() {
        View::Cplx(v) => Ok((0..v.len())
            .map(|i| {
                let c = v.get(i);
                (c.r, c.i)
            })
            .collect()),
        View::Alt(_) if x.bind(cx).sexptype() == CPLXSXP => {
            let n = cx.altrep_length(x)?;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let c = cx.altcomplex_elt(x, i)?;
                out.push((c.r, c.i));
            }
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
}

/// Copy `xs` into a newly allocated dense `REALSXP`.
#[cold]
pub(super) fn write_real_vec(cx: &mut Cx, x: Root<'_>, xs: &[f64]) {
    for (i, &val) in xs.iter().enumerate() {
        let _ = cx.set_plain_shared(x, i, val);
    }
}

/// Copy `xs` into a newly allocated dense `INTSXP`.
#[cold]
pub(super) fn write_int_vec(cx: &mut Cx, x: Root<'_>, xs: &[i32]) {
    for (i, &val) in xs.iter().enumerate() {
        let _ = cx.set_plain_shared(x, i, val);
    }
}

/// Copy `xs` into a newly allocated dense `LGLSXP`.
#[cold]
pub(super) fn write_lgl_vec(cx: &mut Cx, x: Root<'_>, xs: &[i32]) {
    for (i, &val) in xs.iter().enumerate() {
        let _ = cx.set_plain_shared(x, i, Lgl(val));
    }
}

/// Get attribute `name` on `x`, rooted in `s` if present and non-nil.
#[cold]
pub(super) fn get_attrib<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, name: &[u8]) -> RResult<Option<Root<'s>>> {
    let r = build_root(cx, s, |cx| {
        robigo_rtbuiltins::attrib::get_attrib(cx, x.bind(cx), name).map(|opt| opt.unwrap_or_else(|| cx.nil()))
    })?;
    if r.bind(cx).sexptype() == NILSXP { Ok(None) } else { Ok(Some(r)) }
}

/// Set attribute `name` on `x` to `val`.
#[cold]
pub(super) fn set_attrib(cx: &mut Cx, x: Root<'_>, name: &[u8], val: Root<'_>) -> RResult<()> {
    robigo_rtbuiltins::attrib::set_attrib(cx, x, name, val)
}

/// Set `names` attribute on `x` from a slice of byte slices.
#[cold]
pub(super) fn set_names(cx: &mut Cx, x: Root<'_>, names: &[&[u8]]) -> RResult<()> {
    cx.scope(|cx, s| {
        let nv = alloc_str(cx, s, names.len())?;
        for (i, nm) in names.iter().enumerate() {
            set_str_elt(cx, nv, i, nm)?;
        }
        set_attrib(cx, x, b"names", nv)
    })
}

/// `CAR(x)` (or `R_NilValue` if `x` is not a pair/lang/closure node).
#[inline]
pub(super) fn node_car<'g>(cx: &'g Cx, r: Ref<'g>) -> Ref<'g> {
    if matches!(r.sexptype(), LISTSXP | LANGSXP | DOTSXP | CLOSXP) {
        // SAFETY: `r` is a live node of this isolate with a valid `car` slot.
        unsafe { Ref::from_sexp(r.sexp().car(), cx) }
    } else {
        cx.nil()
    }
}

/// `CDR(x)` (or `R_NilValue` if `x` is not a pair/lang/closure node).
#[inline]
pub(super) fn node_cdr<'g>(cx: &'g Cx, r: Ref<'g>) -> Ref<'g> {
    if matches!(r.sexptype(), LISTSXP | LANGSXP | DOTSXP | CLOSXP) {
        // SAFETY: `r` is a live node of this isolate with a valid `cdr` slot.
        unsafe { Ref::from_sexp(r.sexp().cdr(), cx) }
    } else {
        cx.nil()
    }
}

/// `TAG(x)` (or `R_NilValue` if `x` is not a pair/lang/closure node).
#[inline]
pub(super) fn node_tag<'g>(cx: &'g Cx, r: Ref<'g>) -> Ref<'g> {
    if matches!(r.sexptype(), LISTSXP | LANGSXP | DOTSXP | CLOSXP) {
        // SAFETY: `r` is a live node of this isolate with a valid `tag` slot.
        unsafe { Ref::from_sexp(r.sexp().tag(), cx) }
    } else {
        cx.nil()
    }
}

/// Length of an R object (`Rf_xlength` semantics for vectors/pairlists, including package ALTREP).
#[inline]
pub(super) fn xlength(cx: &mut Cx, x: Root<'_>) -> RResult<usize> {
    let r = x.bind(cx);
    if let Some(n) = r.len() {
        Ok(n)
    } else if r.is_altrep() {
        cx.altrep_length(x)
    } else if matches!(r.sexptype(), LISTSXP | LANGSXP | DOTSXP) {
        let mut n = 0usize;
        let mut cur = r;
        while matches!(cur.sexptype(), LISTSXP | LANGSXP | DOTSXP) {
            n += 1;
            cur = node_cdr(cx, cur);
        }
        Ok(n)
    } else if r.sexptype() == NILSXP {
        Ok(0)
    } else {
        Ok(1)
    }
}

/// Extract a pairlist of arguments (from `.External`) into a `Vec<Root<'s>>`.
#[cold]
pub(super) fn pairlist_to_vec<'s>(cx: &Cx, s: Scope<'s>, list: Root<'_>) -> Vec<Root<'s>> {
    let mut out = Vec::new();
    let mut cur = list.bind(cx);
    while matches!(cur.sexptype(), LISTSXP | LANGSXP | DOTSXP) {
        out.push(s.root(cx, node_car(cx, cur)));
        cur = node_cdr(cx, cur);
    }
    out
}

/// Build a `LANGSXP` call node `fn_sym(args...)`.
#[cold]
pub(super) fn make_call<'s>(cx: &mut Cx, s: Scope<'s>, head: Root<'_>, args: &[Root<'_>]) -> RResult<Root<'s>> {
    let mut tail = s.root(cx, cx.nil());
    for &arg in args.iter().rev() {
        tail = build_root(cx, s, |cx| cx.cons(arg.bind(cx), tail.bind(cx)))?;
    }
    build_root(cx, s, |cx| cx.lcons(head.bind(cx), tail.bind(cx)))
}

/// Intern a symbol by name bytes.
#[cold]
pub(super) fn install<'s>(cx: &mut Cx, s: Scope<'s>, name: &[u8]) -> RResult<Root<'s>> {
    cx.install_rooted(s, name)
}

/// Materialize the first element of a package ALTREP vector into a 0- or 1-element
/// standard vector so scalar coercion (`asInteger`/`asReal`/`asLogical`) works identically
/// to GNU R (including coercion warnings).
#[cold]
fn first_altrep_scalar<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    let ty = x.bind(cx).sexptype();
    // GNU R's asInteger/asReal/asLogical return NA for non-atomic inputs (including VECSXP)
    // without calling Length or Elt.
    if !matches!(ty, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP) {
        return Ok(s.root(cx, cx.nil()));
    }
    let n = cx.altrep_length(x)?;
    if n == 0 {
        return Ok(s.root(cx, cx.nil()));
    }
    match ty {
        INTSXP => {
            let v = cx.altinteger_elt(x, 0)?;
            scalar_int(cx, s, v)
        }
        LGLSXP => {
            let v = cx.altinteger_elt(x, 0)?;
            scalar_lgl(cx, s, v)
        }
        REALSXP => {
            let v = cx.altreal_elt(x, 0)?;
            scalar_real(cx, s, v)
        }
        STRSXP => {
            let raw = cx.altstring_elt(x, 0)?;
            // SAFETY: `altstring_elt` returns a live CHARSXP of this isolate.
            let ch = s.root(cx, unsafe { Ref::from_sexp(raw, cx) });
            let sv = alloc_str(cx, s, 1)?;
            set_str_char(cx, sv, 0, ch)?;
            Ok(sv)
        }
        CPLXSXP => {
            let c = cx.altcomplex_elt(x, 0)?;
            build_root(cx, s, |cx| cx.alloc_copy(&[c]).map(|v| v.finish().as_ref()))
        }
        RAWSXP => {
            let b = cx.altraw_elt(x, 0)?;
            build_root(cx, s, |cx| cx.alloc_copy(&[b]).map(|v| v.finish().as_ref()))
        }
        // GNU R's asInteger/asReal/asLogical return NA for non-atomic inputs (including VECSXP)
        // without evaluating list elements.
        _ => Ok(s.root(cx, cx.nil())),
    }
}

/// `asInteger(x)` matching GNU R (ALTREP-aware, emits coercion warnings).
#[cold]
pub(super) fn as_integer(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    if matches!(x.bind(cx).view(), View::Alt(_)) {
        cx.scope(|cx, s| {
            let sc = first_altrep_scalar(cx, s, x)?;
            robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, sc)
        })
    } else {
        robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, x)
    }
}

/// `asReal(x)` matching GNU R (ALTREP-aware, emits coercion warnings).
#[cold]
pub(super) fn as_real(cx: &mut Cx, x: Root<'_>) -> RResult<f64> {
    if x.bind(cx).sexptype() == RAWSXP && xlength(cx, x)? > 0 {
        return Err(cx.error("unimplemented type 'raw' in 'asReal'"));
    }
    if matches!(x.bind(cx).view(), View::Alt(_)) {
        cx.scope(|cx, s| {
            let sc = first_altrep_scalar(cx, s, x)?;
            robigo_rtbuiltins::coerce::vector::as_real_warn(cx, sc)
        })
    } else {
        robigo_rtbuiltins::coerce::vector::as_real_warn(cx, x)
    }
}

/// `asLogical(x)` matching GNU R (ALTREP-aware).
#[cold]
pub(super) fn as_logical(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    if matches!(x.bind(cx).view(), View::Alt(_)) {
        cx.scope(|cx, s| {
            let sc = first_altrep_scalar(cx, s, x)?;
            Ok(robigo_rtbuiltins::coerce::vector::as_logical(cx, sc.bind(cx)))
        })
    } else {
        Ok(robigo_rtbuiltins::coerce::vector::as_logical(cx, x.bind(cx)))
    }
}

/// `Rf_isNumeric(x)` (LGLSXP, INTSXP, REALSXP, and not a factor).
#[inline]
pub(super) fn is_numeric(cx: &Cx, x: Root<'_>) -> bool {
    robigo_rtbuiltins::util::is_numeric(x.bind(cx))
}

/// `Rf_isVector(x)` (atomic vector, list, or expression).
#[inline]
pub(super) fn is_vector(cx: &Cx, x: Root<'_>) -> bool {
    matches!(x.bind(cx).sexptype(), LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP | EXPRSXP)
}

/// `Rf_isMatrix(x)`: vector with integer `dim` of length 2.
#[cold]
pub(super) fn is_matrix(cx: &mut Cx, x: Root<'_>) -> RResult<bool> {
    if !is_vector(cx, x) {
        return Ok(false);
    }
    cx.scope(|cx, s| {
        let Some(dim) = get_attrib(cx, s, x, b"dim")? else {
            return Ok(false);
        };
        Ok(dim.bind(cx).sexptype() == INTSXP && xlength(cx, dim)? == 2)
    })
}

/// `Rf_nrows(x)` for a matrix or vector.
#[cold]
pub(super) fn nrows(cx: &mut Cx, x: Root<'_>) -> RResult<usize> {
    cx.scope(|cx, s| {
        if let Some(dim) = get_attrib(cx, s, x, b"dim")?
            && dim.bind(cx).sexptype() == INTSXP
            && xlength(cx, dim)? >= 1
        {
            let v = read_int_vec(cx, dim)?;
            return Ok(v[0].max(0) as usize);
        }
        xlength(cx, x)
    })
}

/// `Rf_ncols(x)` for a matrix or vector.
#[cold]
pub(super) fn ncols(cx: &mut Cx, x: Root<'_>) -> RResult<usize> {
    cx.scope(|cx, s| {
        if let Some(dim) = get_attrib(cx, s, x, b"dim")?
            && dim.bind(cx).sexptype() == INTSXP
            && xlength(cx, dim)? >= 2
        {
            let v = read_int_vec(cx, dim)?;
            return Ok(v[1].max(0) as usize);
        }
        Ok(1)
    })
}

/// Helper for `ISNA` on `f64` vs `ISNAN` on `f64`.
#[inline]
pub(super) fn na_or_nan2(a: f64, b: f64) -> Option<f64> {
    if is_na_real(a) || is_na_real(b) {
        Some(NA_REAL)
    } else if a.is_nan() || b.is_nan() {
        Some(f64::NAN)
    } else {
        None
    }
}

#[inline]
pub(super) fn na_or_nan3(a: f64, b: f64, c: f64) -> Option<f64> {
    if is_na_real(a) || is_na_real(b) || is_na_real(c) {
        Some(NA_REAL)
    } else if a.is_nan() || b.is_nan() || c.is_nan() {
        Some(f64::NAN)
    } else {
        None
    }
}

#[inline]
pub(super) fn na_or_nan4(a: f64, b: f64, c: f64, d: f64) -> Option<f64> {
    if is_na_real(a) || is_na_real(b) || is_na_real(c) || is_na_real(d) {
        Some(NA_REAL)
    } else if a.is_nan() || b.is_nan() || c.is_nan() || d.is_nan() {
        Some(f64::NAN)
    } else {
        None
    }
}

#[allow(dead_code)]
pub(super) const NA_INT: i32 = NA_INTEGER;
#[allow(dead_code)]
pub(super) const NA_LGL: i32 = NA_LOGICAL;
#[allow(dead_code)]
pub(super) const NA_DBL: f64 = NA_REAL;

/// Return `Sexp` from a `Root`.
#[inline]
pub(super) fn sexp(cx: &Cx, r: Root<'_>) -> Sexp {
    r.bind(cx).sexp()
}
