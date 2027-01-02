use robigo_heap::NA_REAL;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Lgl, NeedGc, RResult, Ref, Root, Scope, Sexp, View};

#[inline]
pub fn is_na_real(x: f64) -> bool {
    x.is_nan() && (x.to_bits() & 0xffff_ffff) == 1954
}

#[cold]
pub fn build_root<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    f: impl for<'g> FnMut(&'g Cx) -> Result<Ref<'g>, NeedGc>,
) -> RResult<Root<'s>> {
    let out = s.out(cx);
    let r = out.root();
    cx.build(out, f)?;
    Ok(r)
}

#[inline]
pub fn flush_nmath(cx: &mut Cx) -> RResult<()> {
    if !robigo_numerics::pending() {
        return Ok(());
    }
    flush_nmath_slow(cx)
}

#[cold]
#[inline(never)]
fn flush_nmath_slow(cx: &mut Cx) -> RResult<()> {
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

// R: memory.c:SHALLOW_DUPLICATE_ATTRIB
#[inline]
pub fn shallow_duplicate_attrib(cx: &mut Cx, to: Root<'_>, from: Root<'_>) -> RResult<()> {
    let (obj, s4, has_attrib) = {
        let f = from.bind(cx);
        (f.is_object(), f.is_s4(), f.attrib().is_some_and(|a| a.sexptype() != NILSXP))
    };
    if !has_attrib && !obj && !s4 {
        let t = to.bind(cx);
        if !t.is_object() && !t.is_s4() && !t.attrib().is_some_and(|a| a.sexptype() != NILSXP) {
            return Ok(());
        }
    }
    shallow_duplicate_attrib_slow(cx, to, from, obj, s4, has_attrib)
}

#[cold]
#[inline(never)]
fn shallow_duplicate_attrib_slow(
    cx: &mut Cx,
    to: Root<'_>,
    from: Root<'_>,
    obj: bool,
    s4: bool,
    has_attrib: bool,
) -> RResult<()> {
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

#[cold]
pub fn alloc_real<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| {
        let mut v = cx.alloc_vector::<f64>(n)?;
        v.as_mut_slice().fill(0.0);
        Ok(v.finish().as_ref())
    })
}

#[cold]
pub fn alloc_real_copy<'s>(cx: &mut Cx, s: Scope<'s>, xs: &[f64]) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_copy(xs).map(|v| v.finish().as_ref()))
}

#[cold]
pub fn alloc_int<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| {
        let mut v = cx.alloc_vector::<i32>(n)?;
        v.as_mut_slice().fill(0);
        Ok(v.finish().as_ref())
    })
}

#[cold]
pub fn alloc_int_copy<'s>(cx: &mut Cx, s: Scope<'s>, xs: &[i32]) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_copy(xs).map(|v| v.finish().as_ref()))
}

#[cold]
pub fn alloc_lgl<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| {
        let mut v = cx.alloc_vector::<Lgl>(n)?;
        v.as_mut_slice().fill(Lgl(0));
        Ok(v.finish().as_ref())
    })
}

#[cold]
pub fn alloc_list<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_vector::<Ref<'_>>(n).map(|v| v.finish().as_ref()))
}

#[cold]
pub fn alloc_str<'s>(cx: &mut Cx, s: Scope<'s>, n: usize) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_vector::<Char<'_>>(n).map(|v| v.finish().as_ref()))
}

#[cold]
pub fn alloc_matrix_real<'s>(cx: &mut Cx, s: Scope<'s>, nrow: usize, ncol: usize) -> RResult<Root<'s>> {
    let n = nrow.checked_mul(ncol).ok_or_else(|| cx.error("allocMatrix: too many elements specified"))?;
    let m = alloc_real(cx, s, n)?;
    let dim = alloc_int_copy(cx, s, &[nrow as i32, ncol as i32])?;
    robigo_rtbuiltins::attrib::set_attrib(cx, m, b"dim", dim)?;
    Ok(m)
}

#[cold]
pub fn alloc_matrix_int<'s>(cx: &mut Cx, s: Scope<'s>, nrow: usize, ncol: usize) -> RResult<Root<'s>> {
    let n = nrow.checked_mul(ncol).ok_or_else(|| cx.error("allocMatrix: too many elements specified"))?;
    let m = alloc_int(cx, s, n)?;
    let dim = alloc_int_copy(cx, s, &[nrow as i32, ncol as i32])?;
    robigo_rtbuiltins::attrib::set_attrib(cx, m, b"dim", dim)?;
    Ok(m)
}

#[cold]
pub fn scalar_real<'s>(cx: &mut Cx, s: Scope<'s>, x: f64) -> RResult<Root<'s>> {
    alloc_real_copy(cx, s, &[x])
}

#[cold]
pub fn scalar_int<'s>(cx: &mut Cx, s: Scope<'s>, x: i32) -> RResult<Root<'s>> {
    alloc_int_copy(cx, s, &[x])
}

#[cold]
pub fn scalar_lgl<'s>(cx: &mut Cx, s: Scope<'s>, x: i32) -> RResult<Root<'s>> {
    build_root(cx, s, |cx| cx.alloc_copy(&[Lgl(x)]).map(|v| v.finish().as_ref()))
}

/// The shared logical `ScalarLogical(x)` returns (`R_TrueValue`,
/// `R_FalseValue`, `R_LogicalNAValue`).
#[cold]
pub fn shared_lgl<'s>(cx: &mut Cx, s: Scope<'s>, x: i32) -> RResult<Root<'s>> {
    Ok(s.root(cx, cx.logical_value(x)))
}

#[cold]
pub fn scalar_str<'s>(cx: &mut Cx, s: Scope<'s>, bytes: &[u8]) -> RResult<Root<'s>> {
    let out = alloc_str(cx, s, 1)?;
    set_str_elt(cx, out, 0, bytes)?;
    Ok(out)
}

#[cold]
pub fn set_vec_elt(cx: &mut Cx, v: Root<'_>, idx: usize, val: Root<'_>) -> RResult<()> {
    cx.set_vector_elt_shared(v, idx, val)
}

#[cold]
pub fn set_str_char(cx: &mut Cx, v: Root<'_>, idx: usize, ch: Root<'_>) -> RResult<()> {
    cx.unique_list(v)?.set(idx, ch);
    Ok(())
}

#[cold]
pub fn set_str_elt(cx: &mut Cx, v: Root<'_>, idx: usize, bytes: &[u8]) -> RResult<()> {
    let enc = if bytes.is_ascii() { Encoding::Native } else { Encoding::Utf8 };
    cx.scope(|cx, s| {
        let cr = build_root(cx, s, |cx| cx.mk_char(bytes, enc).map(|c| c.as_ref()))?;
        cx.unique_list(v)?.set(idx, cr);
        Ok(())
    })
}

#[cold]
pub fn coerce_vec<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, ty: u8) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    robigo_rtbuiltins::coerce::coerce_vector(cx, x, ty, o)?;
    Ok(r)
}

/// Materialize `x` into a `Vec<f64>` only if it is not a contiguous standard `REALSXP`.
/// Returns `Ok(None)` when `borrow_real_slice` can borrow `x`'s payload zero-copy.
#[inline]
pub fn fallback_real_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Option<Vec<f64>>> {
    if matches!(x.bind(cx).view(), View::Real(v) if v.dataptr_or_null().is_some()) {
        Ok(None)
    } else {
        read_real_vec(cx, x).map(Some)
    }
}

/// Borrow `x`'s contiguous `REALSXP` payload, or the pre-materialized fallback slice.
#[inline(always)]
pub fn borrow_real_slice<'a>(cx: &'a Cx, x: Root<'_>, fallback: Option<&'a [f64]>) -> &'a [f64] {
    match fallback {
        Some(s) => s,
        None => x.bind(cx).as_vector::<f64>().unwrap().dataptr_or_null().unwrap(),
    }
}

/// Materialize `x` into a `Vec<i32>` only if it is not a contiguous standard `INTSXP`.
#[inline]
pub fn fallback_int_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Option<Vec<i32>>> {
    if matches!(x.bind(cx).view(), View::Int(v) if v.dataptr_or_null().is_some()) {
        Ok(None)
    } else {
        read_int_vec(cx, x).map(Some)
    }
}

/// Borrow `x`'s contiguous `INTSXP` payload, or the pre-materialized fallback slice.
#[inline(always)]
pub fn borrow_int_slice<'a>(cx: &'a Cx, x: Root<'_>, fallback: Option<&'a [i32]>) -> &'a [i32] {
    match fallback {
        Some(s) => s,
        None => x.bind(cx).as_vector::<i32>().unwrap().dataptr_or_null().unwrap(),
    }
}

#[cold]
pub fn read_real_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<f64>> {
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

#[cold]
pub fn read_int_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<i32>> {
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

#[cold]
pub fn read_lgl_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<i32>> {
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

#[cold]
pub fn get_str_char<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, idx: usize) -> RResult<Root<'s>> {
    if x.bind(cx).is_altrep() {
        s.capture(cx, |cx, o| cx.altstring_elt_root(x, idx, o))
    } else {
        let v = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        Ok(s.root(cx, v.get(idx).as_ref()))
    }
}

#[cold]
pub fn read_cplx_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<(f64, f64)>> {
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

#[cold]
pub fn write_real_vec(cx: &mut Cx, x: Root<'_>, xs: &[f64]) {
    for (i, &val) in xs.iter().enumerate() {
        let _ = cx.set_plain_shared(x, i, val);
    }
}

#[cold]
pub fn write_int_vec(cx: &mut Cx, x: Root<'_>, xs: &[i32]) {
    for (i, &val) in xs.iter().enumerate() {
        let _ = cx.set_plain_shared(x, i, val);
    }
}

#[cold]
pub fn write_lgl_vec(cx: &mut Cx, x: Root<'_>, xs: &[i32]) {
    for (i, &val) in xs.iter().enumerate() {
        let _ = cx.set_plain_shared(x, i, Lgl(val));
    }
}

#[cold]
pub fn get_attrib<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, name: &[u8]) -> RResult<Option<Root<'s>>> {
    let r = build_root(cx, s, |cx| {
        robigo_rtbuiltins::attrib::get_attrib(cx, x.bind(cx), name).map(|opt| opt.unwrap_or_else(|| cx.nil()))
    })?;
    if r.bind(cx).sexptype() == NILSXP { Ok(None) } else { Ok(Some(r)) }
}

#[cold]
pub fn set_attrib(cx: &mut Cx, x: Root<'_>, name: &[u8], val: Root<'_>) -> RResult<()> {
    robigo_rtbuiltins::attrib::set_attrib(cx, x, name, val)
}

#[cold]
pub fn set_names(cx: &mut Cx, x: Root<'_>, names: &[&[u8]]) -> RResult<()> {
    cx.scope(|cx, s| {
        let nv = alloc_str(cx, s, names.len())?;
        for (i, nm) in names.iter().enumerate() {
            set_str_elt(cx, nv, i, nm)?;
        }
        set_attrib(cx, x, b"names", nv)
    })
}

#[inline]
pub fn node_car<'g>(cx: &'g Cx, r: Ref<'g>) -> Ref<'g> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => c.car(),
        View::Closure(c) => c.formals(),
        _ => cx.nil(),
    }
}

#[inline]
pub fn node_cdr<'g>(cx: &'g Cx, r: Ref<'g>) -> Ref<'g> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => c.cdr(),
        View::Closure(c) => c.body(),
        _ => cx.nil(),
    }
}

#[inline]
pub fn node_tag<'g>(cx: &'g Cx, r: Ref<'g>) -> Ref<'g> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => c.tag(),
        View::Closure(c) => c.env(),
        _ => cx.nil(),
    }
}

#[inline]
pub fn xlength(cx: &mut Cx, x: Root<'_>) -> RResult<usize> {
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

#[cold]
pub fn pairlist_to_vec<'s>(cx: &Cx, s: Scope<'s>, list: Root<'_>) -> Vec<Root<'s>> {
    let mut out = Vec::new();
    let mut cur = list.bind(cx);
    while matches!(cur.sexptype(), LISTSXP | LANGSXP | DOTSXP) {
        out.push(s.root(cx, node_car(cx, cur)));
        cur = node_cdr(cx, cur);
    }
    out
}

#[cold]
pub fn make_call<'s>(cx: &mut Cx, s: Scope<'s>, head: Root<'_>, args: &[Root<'_>]) -> RResult<Root<'s>> {
    let mut tail = s.root(cx, cx.nil());
    for &arg in args.iter().rev() {
        tail = build_root(cx, s, |cx| cx.cons(arg.bind(cx), tail.bind(cx)))?;
    }
    build_root(cx, s, |cx| cx.lcons(head.bind(cx), tail.bind(cx)))
}

#[cold]
pub fn install<'s>(cx: &mut Cx, s: Scope<'s>, name: &[u8]) -> RResult<Root<'s>> {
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
            let ch = s.capture(cx, |cx, o| cx.altstring_elt_root(x, 0, o))?;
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
pub fn as_integer(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    if matches!(x.bind(cx).view(), View::Alt(_)) {
        cx.scope(|cx, s| {
            let sc = first_altrep_scalar(cx, s, x)?;
            robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, sc)
        })
    } else {
        robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, x)
    }
}

#[cold]
pub fn as_real(cx: &mut Cx, x: Root<'_>) -> RResult<f64> {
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

#[cold]
pub fn as_logical(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    if matches!(x.bind(cx).view(), View::Alt(_)) {
        cx.scope(|cx, s| {
            let sc = first_altrep_scalar(cx, s, x)?;
            Ok(robigo_rtbuiltins::coerce::vector::as_logical(cx, sc.bind(cx)))
        })
    } else {
        Ok(robigo_rtbuiltins::coerce::vector::as_logical(cx, x.bind(cx)))
    }
}

#[inline]
pub fn is_numeric(cx: &Cx, x: Root<'_>) -> bool {
    robigo_rtbuiltins::util::is_numeric(x.bind(cx))
}

#[inline]
pub fn is_vector(cx: &Cx, x: Root<'_>) -> bool {
    matches!(x.bind(cx).sexptype(), LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP | EXPRSXP)
}

#[cold]
pub fn is_matrix(cx: &mut Cx, x: Root<'_>) -> RResult<bool> {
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

#[cold]
pub fn nrows(cx: &mut Cx, x: Root<'_>) -> RResult<usize> {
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

#[cold]
pub fn ncols(cx: &mut Cx, x: Root<'_>) -> RResult<usize> {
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

#[inline(always)]
pub fn na_or_nan2(a: f64, b: f64) -> Option<f64> {
    if a.is_nan() || b.is_nan() {
        if is_na_real(a) || is_na_real(b) { Some(NA_REAL) } else { Some(f64::NAN) }
    } else {
        None
    }
}

#[inline(always)]
pub fn na_or_nan3(a: f64, b: f64, c: f64) -> Option<f64> {
    if a.is_nan() || b.is_nan() || c.is_nan() {
        if is_na_real(a) || is_na_real(b) || is_na_real(c) { Some(NA_REAL) } else { Some(f64::NAN) }
    } else {
        None
    }
}

#[inline(always)]
pub fn na_or_nan4(a: f64, b: f64, c: f64, d: f64) -> Option<f64> {
    if a.is_nan() || b.is_nan() || c.is_nan() || d.is_nan() {
        if is_na_real(a) || is_na_real(b) || is_na_real(c) || is_na_real(d) { Some(NA_REAL) } else { Some(f64::NAN) }
    } else {
        None
    }
}

#[inline]
pub fn sexp(cx: &Cx, r: Root<'_>) -> Sexp {
    r.bind(cx).sexp()
}
