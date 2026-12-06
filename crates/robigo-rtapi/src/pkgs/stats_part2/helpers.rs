//! Shared R-object helpers for `pkgs::stats_part2`.

use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Ref, Root, Scope, Sexp};

#[inline]
pub(crate) fn as_int(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, x)
}

#[inline]
pub(crate) fn as_real(cx: &mut Cx, x: Root<'_>) -> RResult<f64> {
    robigo_rtbuiltins::coerce::vector::as_real_warn(cx, x)
}

#[inline]
pub(crate) fn as_lgl(cx: &Cx, x: Root<'_>) -> i32 {
    robigo_rtbuiltins::util::as_logical(cx, x.bind(cx))
}

/// GNU R's `nrows(x)`.
#[cold]
pub(crate) fn nrows(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    let r = x.bind(cx);
    let t = r.sexptype();
    if robigo_rtbuiltins::attrib::is_vector(r) || t == NILSXP || t == LISTSXP {
        if let Some(d) = robigo_rtbuiltins::attrib::get_value(r, b"dim") {
            if let Some(iv) = d.as_vector::<i32>()
                && !iv.is_empty()
            {
                return Ok(iv.get(0));
            }
            return Err(cx.error("INTEGER() can only be applied to a 'integer', not a non-integer"));
        }
        return Ok(match t {
            NILSXP => 0,
            LISTSXP => std::iter::successors(r.as_cons(), |c| c.cdr().as_cons()).count() as i32,
            _ => r.len().unwrap_or(0) as i32,
        });
    }
    Err(cx.error("object is not a matrix"))
}

/// GNU R's `ncols(x)`.
#[cold]
pub(crate) fn ncols(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    let r = x.bind(cx);
    let t = r.sexptype();
    if robigo_rtbuiltins::attrib::is_vector(r) || t == NILSXP || t == LISTSXP {
        if let Some(d) = robigo_rtbuiltins::attrib::get_value(r, b"dim") {
            if let Some(iv) = d.as_vector::<i32>() {
                return Ok(if iv.len() >= 2 { iv.get(1) } else { 1 });
            }
            return Err(cx.error("INTEGER() can only be applied to a 'integer', not a non-integer"));
        }
        return Ok(1);
    }
    Err(cx.error("object is not a matrix"))
}

/// Read an existing `REALSXP` vector into a `Vec<f64>`.
#[cold]
pub(crate) fn read_real_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<f64>> {
    let r = x.bind(cx);
    if r.sexptype() != REALSXP {
        return Err(cx.error("REAL() can only be applied to a 'numeric', not a non-numeric"));
    }
    let Some(v) = r.as_vector::<f64>() else {
        return Err(cx.error("REAL() can only be applied to a 'numeric', not a non-numeric"));
    };
    if let Some(sl) = v.as_slice() {
        return Ok(sl.to_vec());
    }
    let n = v.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(v.get(i));
    }
    Ok(out)
}

/// Read an existing `INTSXP` (or `LGLSXP`) vector into a `Vec<i32>`.
#[cold]
pub(crate) fn read_int_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<i32>> {
    let r = x.bind(cx);
    let t = r.sexptype();
    if t != INTSXP && t != LGLSXP {
        return Err(cx.error("INTEGER() can only be applied to a 'integer', not a non-integer"));
    }
    if let Some(v) = r.as_vector::<i32>() {
        if let Some(sl) = v.as_slice() {
            return Ok(sl.to_vec());
        }
        let n = v.len();
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(v.get(i));
        }
        return Ok(out);
    }
    if let Some(v) = r.as_vector::<robigo_rtcore::Lgl>() {
        let n = v.len();
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(v.get(i).0);
        }
        return Ok(out);
    }
    Err(cx.error("INTEGER() can only be applied to a 'integer', not a non-integer"))
}

/// Coerce `x` to `REALSXP` and copy its elements into a `Vec<f64>`.
#[cold]
pub(crate) fn coerce_real_vec(cx: &mut Cx, s: Scope<'_>, x: Root<'_>) -> RResult<Vec<f64>> {
    let o = s.out(cx);
    let r = o.root();
    robigo_rtbuiltins::coerce::coerce_vector(cx, x, REALSXP, o)?;
    read_real_vec(cx, r)
}

/// Coerce `x` to `INTSXP` and copy its elements into a `Vec<i32>`.
#[cold]
pub(crate) fn coerce_int_vec(cx: &mut Cx, s: Scope<'_>, x: Root<'_>) -> RResult<Vec<i32>> {
    let o = s.out(cx);
    let r = o.root();
    robigo_rtbuiltins::coerce::coerce_vector(cx, x, INTSXP, o)?;
    read_int_vec(cx, r)
}

/// Allocate a `REALSXP` vector initialized from `vals`.
#[cold]
pub(crate) fn alloc_real_vec(cx: &mut Cx, vals: &[f64]) -> RResult<Sexp> {
    let mut v = cx.alloc_rooted::<f64>(vals.len())?;
    v.as_mut_slice().copy_from_slice(vals);
    Ok(v.finish().as_ref().sexp())
}

/// Allocate a `REALSXP` vector rooted in `s`.
#[cold]
pub(crate) fn alloc_real_root<'s>(cx: &mut Cx, s: Scope<'s>, vals: &[f64]) -> RResult<Root<'s>> {
    let sp = alloc_real_vec(cx, vals)?;
    // SAFETY: `sp` was just allocated in this isolate.
    Ok(s.root(cx, unsafe { Ref::from_sexp(sp, cx) }))
}

/// Allocate an `INTSXP` vector initialized from `vals`.
#[cold]
pub(crate) fn alloc_int_vec(cx: &mut Cx, vals: &[i32]) -> RResult<Sexp> {
    let mut v = cx.alloc_rooted::<i32>(vals.len())?;
    v.as_mut_slice().copy_from_slice(vals);
    Ok(v.finish().as_ref().sexp())
}

/// Allocate an `INTSXP` vector rooted in `s`.
#[cold]
pub(crate) fn alloc_int_root<'s>(cx: &mut Cx, s: Scope<'s>, vals: &[i32]) -> RResult<Root<'s>> {
    let sp = alloc_int_vec(cx, vals)?;
    // SAFETY: `sp` was just allocated in this isolate.
    Ok(s.root(cx, unsafe { Ref::from_sexp(sp, cx) }))
}

/// Allocate a `LGLSXP` vector initialized from `vals`.
#[cold]
pub(crate) fn alloc_lgl_root<'s>(cx: &mut Cx, s: Scope<'s>, vals: &[i32]) -> RResult<Root<'s>> {
    let sp = {
        let mut v = cx.alloc_rooted::<robigo_rtcore::Lgl>(vals.len())?;
        for (dst, &val) in v.as_mut_slice().iter_mut().zip(vals.iter()) {
            *dst = robigo_rtcore::Lgl(val);
        }
        v.finish().as_ref().sexp()
    };
    // SAFETY: `sp` was just allocated in this isolate.
    Ok(s.root(cx, unsafe { Ref::from_sexp(sp, cx) }))
}

/// Allocate a `REALSXP` matrix (`nrow x ncol`, column-major) rooted in `s`.
#[cold]
pub(crate) fn alloc_real_matrix<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    nrow: usize,
    ncol: usize,
    vals: &[f64],
) -> RResult<Root<'s>> {
    let mat = alloc_real_root(cx, s, vals)?;
    let dim = alloc_int_root(cx, s, &[nrow as i32, ncol as i32])?;
    robigo_rtbuiltins::attrib::set_attrib(cx, mat, b"dim", dim)?;
    Ok(mat)
}

/// Allocate an `INTSXP` matrix (`nrow x ncol`, column-major) rooted in `s`.
#[cold]
pub(crate) fn alloc_int_matrix<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    nrow: usize,
    ncol: usize,
    vals: &[i32],
) -> RResult<Root<'s>> {
    let mat = alloc_int_root(cx, s, vals)?;
    let dim = alloc_int_root(cx, s, &[nrow as i32, ncol as i32])?;
    robigo_rtbuiltins::attrib::set_attrib(cx, mat, b"dim", dim)?;
    Ok(mat)
}

/// Allocate a `STRSXP` vector from ASCII/UTF-8 byte slices rooted in `s`.
#[cold]
pub(crate) fn alloc_str_root<'s>(cx: &mut Cx, s: Scope<'s>, strs: &[&[u8]]) -> RResult<Root<'s>> {
    let sp = crate::memory::build(cx, s, |cx| {
        let mut out = cx.alloc_vector::<Char<'_>>(strs.len())?;
        for (i, &bytes) in strs.iter().enumerate() {
            let ch = cx.mk_char(bytes, Encoding::Native)?;
            out.set(i, ch);
        }
        Ok(out.finish().into())
    })?;
    // SAFETY: `sp` was just allocated by `build` in this isolate.
    Ok(s.root(cx, unsafe { Ref::from_sexp(sp, cx) }))
}

/// Set the `names` attribute of `x` to `names`.
#[cold]
pub(crate) fn set_names(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, names: &[&[u8]]) -> RResult<()> {
    let nms = alloc_str_root(cx, s, names)?;
    robigo_rtbuiltins::attrib::set_attrib(cx, x, b"names", nms)
}

/// Allocate a `VECSXP` (list) with the given rooted elements and optional names.
#[cold]
pub(crate) fn alloc_list_root<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    elems: &[Root<'_>],
    names: Option<&[&[u8]]>,
) -> RResult<Root<'s>> {
    let sp = cx.alloc_rooted::<Ref<'_>>(elems.len())?.finish().as_ref().sexp();
    // SAFETY: `sp` was just allocated in this isolate.
    let list_root = s.root(cx, unsafe { Ref::from_sexp(sp, cx) });
    for (i, &e) in elems.iter().enumerate() {
        cx.set_vector_elt_shared(list_root, i, e)?;
    }
    if let Some(nms) = names {
        set_names(cx, s, list_root, nms)?;
    }
    Ok(list_root)
}

/// Install a symbol by name and root it in `s`.
#[cold]
pub(crate) fn install_root<'s>(cx: &mut Cx, s: Scope<'s>, name: &[u8]) -> RResult<Root<'s>> {
    let sp = crate::memory::install(cx, s, name)?;
    // SAFETY: `sp` is a live symbol of this isolate.
    Ok(s.root(cx, unsafe { Ref::from_sexp(sp, cx) }))
}

/// Extract a named element from a `VECSXP` list (like GNU R's `getListElement`),
/// rooting it in `s` (or returning `None` if not found).
#[cold]
pub(crate) fn get_list_element<'s>(cx: &mut Cx, s: Scope<'s>, list: Root<'_>, name: &[u8]) -> Option<Root<'s>> {
    let r = list.bind(cx);
    let names = robigo_rtbuiltins::attrib::get_value(r, b"names")?;
    let nms = names.as_vector::<Char<'_>>()?;
    let lv = r.as_vector::<Ref<'_>>()?;
    let n = lv.len().min(nms.len());
    for i in 0..n {
        if nms.get(i).bytes() == name {
            let elem = lv.get(i);
            return Some(s.root(cx, elem));
        }
    }
    None
}

/// Check if an `i32` is `NA_INTEGER`.
#[inline]
pub(crate) fn is_na_int(x: i32) -> bool {
    x == i32::MIN
}
