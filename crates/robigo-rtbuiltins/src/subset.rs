use crate::attrib::set::set_attrib;
use crate::attrib::{self, Attr, Attrs};
use crate::subscript::{self, Names, Sindex, Subscript, get1index, make_subscript};
use crate::util;
use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Lgl, NeedGc, Out, RResult, Rcomplex, Ref, Root, Scope, View};

const NA_REAL: f64 = crate::kernel::arith::NA_REAL;
const NA_INTEGER: i32 = i32::MIN;

/// The arguments of a subsetting call after `ExtractArg` took out `drop`
/// and `exact` (the first argument so named, anywhere): the window
/// positions that remain, in order.
pub struct SubArgs {
    pub pos: Vec<usize>,
    pub drop: Option<usize>,
    pub exact: Option<usize>,
}

impl SubArgs {
    /// `ExtractArg(args, R_DropSymbol)` if `drop`, then
    /// `ExtractArg(args, R_ExactSymbol)` if `exact`.
    // R: subset.c:ExtractArg
    pub fn of(cx: &Cx, args: Args<'_>, drop: bool, exact: bool) -> SubArgs {
        let mut pos: Vec<usize> = (0..args.len()).collect();
        let mut take = |name: &[u8]| {
            let idx = pos.iter().position(|&i| args.name(cx, i).is_some_and(|s| s.name_bytes() == name))?;
            // R: subset.c:ExtractArg — when found at head of args (idx == 0),
            // `args = CDR(args)` only updates the local parameter; the caller's
            // list still starts with that argument.
            if idx == 0 { Some(pos[0]) } else { Some(pos.remove(idx)) }
        };
        let drop = if drop { take(b"drop") } else { None };
        let exact = if exact { take(b"exact") } else { None };
        SubArgs { pos, drop, exact }
    }
}

/// `ExtractDropArg`: `asLogical` of the `drop` argument, NA (or none) TRUE.
// R: subset.c:ExtractDropArg
fn drop_arg(cx: &Cx, args: Args<'_>, a: &SubArgs) -> bool {
    match a.drop {
        None => true,
        Some(i) => {
            let d = util::as_logical(cx, args.get(cx, i));
            d == NA_INTEGER || d != 0
        }
    }
}

/// `ExtractExactArg`: 1 exact (the default), 0 partial, -1 partial with a
/// warning (NA).
// R: subset.c:ExtractExactArg
fn exact_arg(cx: &Cx, args: Args<'_>, a: &SubArgs) -> i32 {
    match a.exact {
        None => 1,
        Some(i) => {
            let v = args.get(cx, i);
            if v.sexptype() == NILSXP {
                return 1;
            }
            let e = util::as_logical(cx, v);
            if e == NA_INTEGER { -1 } else { e }
        }
    }
}

// R: subset.c:scalarIndex
fn scalar_index(s: Ref<'_>) -> i64 {
    if attrib::has_attrib(s) {
        return -1;
    }
    match s.view() {
        View::Int(v) if v.len() == 1 => {
            let i = v.get(0);
            if i == NA_INTEGER { -1 } else { i as i64 }
        }
        View::Real(v) if v.len() == 1 => {
            let d = v.get(0);
            if d.is_finite() { d as i64 } else { -1 }
        }
        _ => -1,
    }
}

fn scalar_of<'g>(cx: &'g Cx, x: Ref<'g>, i: usize) -> Option<Result<Ref<'g>, NeedGc>> {
    Some(match x.view() {
        View::Real(v) => cx.alloc_copy(&[v.get(i)]).map(|v| v.finish().into()),
        View::Int(v) => cx.alloc_copy(&[v.get(i)]).map(|v| v.finish().into()),
        View::Lgl(v) => cx.alloc_copy(&[v.get(i)]).map(|v| v.finish().into()),
        View::Cplx(v) => cx.alloc_copy(&[v.get(i)]).map(|v| v.finish().into()),
        View::Raw(v) => cx.alloc_copy(&[v.get(i)]).map(|v| v.finish().into()),
        _ => return None,
    })
}

/// `[`'s scalar fast paths: [`scalar_of`], but for a logical the shared
/// `ScalarLogical` value (`[[` makes a new vector: `allocVector`).
// R: subset.c:do_subset_dflt (ScalarLogical(LOGICAL_ELT(x, i-1)))
fn subset_scalar(cx: &mut Cx, x: Root<'_>, i: usize, out: Out<'_>) -> RResult<()> {
    if let View::Lgl(v) = x.bind(cx).view() {
        let e = v.get(i).0;
        return cx.scalar_logical(out, e);
    }
    cx.build(out, |cx| scalar_of(cx, x.bind(cx), i).unwrap())
}

#[cold]
#[inline(never)]
fn extract_subset_compact_int<'g>(
    cx: &'g Cx,
    x: Ref<'g>,
    idx: &Subscript,
    n: usize,
    nx: i64,
) -> Result<Ref<'g>, NeedGc> {
    let (_, n1, inc) = x.compact_info();
    let (n1, inc) = (n1 as i64, inc as i64);
    cx.alloc_with(n, |i| {
        let ii = idx.get(i);
        if ii > 0 && ii <= nx { (n1 + (ii - 1) * inc) as i32 } else { NA_INTEGER }
    })
    .map(|v| v.finish().into())
}

#[cold]
#[inline(never)]
fn extract_subset_compact_real<'g>(
    cx: &'g Cx,
    x: Ref<'g>,
    idx: &Subscript,
    n: usize,
    nx: i64,
) -> Result<Ref<'g>, NeedGc> {
    let (_, n1, inc) = x.compact_info();
    cx.alloc_with(n, |i| {
        let ii = idx.get(i);
        if ii > 0 && ii <= nx { n1 + ((ii - 1) as f64) * inc } else { NA_REAL }
    })
    .map(|v| v.finish().into())
}

// R: subset.c:ExtractSubset
pub fn extract_subset<'g>(cx: &'g Cx, x: Ref<'g>, idx: &Subscript) -> Result<Ref<'g>, NeedGc> {
    let n = idx.len();
    let nx = x.len().unwrap_or(0) as i64;
    // the 0-based position of index i, or None
    let at = |i: usize| {
        let ii = idx.get(i);
        (ii > 0 && ii <= nx).then(|| (ii - 1) as usize)
    };
    macro_rules! slice_at {
        ($xs:expr, $i:expr, $na:expr) => {{
            let ii = idx.get($i);
            if ii > 0 {
                match usize::try_from(ii - 1) {
                    Ok(j) => $xs.get(j).copied().unwrap_or($na),
                    Err(_) => $na,
                }
            } else {
                $na
            }
        }};
    }
    macro_rules! plain {
        ($v:expr, $na:expr) => {{
            let v = $v;
            match v.dataptr_or_null() {
                Some(xs) => cx.alloc_with(n, |i| slice_at!(xs, i, $na)),
                None => cx.alloc_with(n, |i| at(i).map_or($na, |j| v.get(j))),
            }
            .map(|v| v.finish().into())
        }};
    }
    match x.view() {
        View::Null => Ok(x),
        View::Lgl(v) => plain!(v, Lgl::NA),
        View::Int(v) => match v.dataptr_or_null() {
            Some(xs) => cx.alloc_with(n, |i| slice_at!(xs, i, NA_INTEGER)).map(|v| v.finish().into()),
            None if x.is_compact_seq() => extract_subset_compact_int(cx, x, idx, n, nx),
            None => cx.alloc_with(n, |i| at(i).map_or(NA_INTEGER, |j| v.get(j))).map(|v| v.finish().into()),
        },
        View::Real(v) => match v.dataptr_or_null() {
            Some(xs) => cx.alloc_with(n, |i| slice_at!(xs, i, NA_REAL)).map(|v| v.finish().into()),
            None if x.is_compact_seq() => extract_subset_compact_real(cx, x, idx, n, nx),
            None => cx.alloc_with(n, |i| at(i).map_or(NA_REAL, |j| v.get(j))).map(|v| v.finish().into()),
        },
        View::Cplx(v) => plain!(v, Rcomplex { r: NA_REAL, i: NA_REAL }),
        View::Raw(v) => plain!(v, 0u8),
        View::Str(v) => {
            let xs = v.as_slice().unwrap();
            let mut r = cx.alloc_vector::<Char<'g>>(n)?;
            let na = cx.na_string();
            for i in 0..n {
                r.set(i, slice_at!(xs, i, na));
            }
            Ok(r.finish().into())
        }
        View::List(v) | View::Expr(v) => {
            let xs = v.as_slice().unwrap();
            let mut r = if x.sexptype() == EXPRSXP { cx.alloc_expression(n)? } else { cx.alloc_vector::<Ref<'g>>(n)? };
            for i in 0..n {
                let ii = idx.get(i);
                if ii > 0
                    && let Ok(j) = usize::try_from(ii - 1)
                    && let Some(&elt) = xs.get(j)
                {
                    r.set(i, elt);
                }
            }
            Ok(r.finish().into())
        }
        _ => unreachable!("robigo: ExtractSubset of a non-vector"),
    }
}

// R: subset.c:VectorSubset
fn vector_subset(cx: &mut Cx, x: Root<'_>, s: Root<'_>, call: Root<'_>, out: Out<'_>) -> RResult<()> {
    if s.bind(cx) == cx.missing_arg() {
        return cx.duplicate(x, out);
    }
    // special matrix subscripting: a matrix with a column per extent
    if subscript::is_matrix_index(x.bind(cx), s.bind(cx)) {
        return cx.scope(|cx, sc| {
            let m = sc.capture(cx, |cx, o| subscript::matrix_index(cx, x, s, Some(call), Some(call), o))?;
            vector_subset_by(cx, x, m, call, out)
        });
    }
    vector_subset_by(cx, x, s, call, out)
}

fn vector_subset_by(cx: &mut Cx, x: Root<'_>, s: Root<'_>, call: Root<'_>, out: Out<'_>) -> RResult<()> {
    let idx = make_subscript(cx, x, s, true, Some(call))?;
    if x.bind(cx).needs_rooted_altrep() {
        return vector_subset_package_altrep(cx, x, &idx, call, out);
    }
    let mut need_rooted_names = false;
    let res = out.root();
    cx.build(out, |cx| {
        let xv = x.bind(cx);
        let r = extract_subset(cx, xv, &idx)?;
        if r.sexptype() == NILSXP {
            return Ok(r);
        }
        let mut a = Attrs::new();
        let names = attrib::names(xv).or_else(|| {
            // a 1-d array's row names
            (attrib::is_array(xv) && attrib::len(attrib::get_value(xv, b"dimnames")) == 1)
                .then(|| attrib::get_value(xv, b"dimnames"))
                .flatten()
                .and_then(|dn| dn.as_vector::<Ref<'_>>().map(|l| l.get(0)))
                .filter(|n| n.sexptype() != NILSXP)
        });
        if let Some(nm) = names {
            if nm.needs_rooted_altrep() {
                need_rooted_names = true;
                return Ok(r);
            }
            let tag = cx.sym(RSym::Names);
            a.install(Attr { tag, value: extract_subset(cx, nm, &idx)? });
        }
        if let Some(sr) = attrib::get(xv, b"srcref").filter(|a| a.value.sexptype() == VECSXP) {
            a.install(Attr { tag: sr.tag, value: extract_subset(cx, sr.value, &idx)? });
        }
        set_attrs(cx, r, &a)
    })?;
    if need_rooted_names {
        let out = res.reset(cx);
        return vector_subset_package_altrep(cx, x, &idx, call, out);
    }
    Ok(())
}

// R: subset.c:ExtractSubset (ALTVEC_EXTRACT_SUBSET)
#[cold]
#[inline(never)]
fn extract_subset_package_altrep(
    cx: &mut Cx,
    x: Root<'_>,
    idx: &Subscript,
    call: Option<Root<'_>>,
    out: Out<'_>,
) -> RResult<()> {
    // R: altclasses.c:deferred_string_Extract_subset — subset the underlying
    // INTSXP/REALSXP source and wrap in a new deferred_string with the same info.
    if !x.bind(cx).is_object()
        && !attrib::has_attrib(x.bind(cx))
        && cx.deferred_string_arg_and_info(x.bind(cx)).is_some()
    {
        return cx.scope(|cx, s| {
            let (arg, info) = cx.deferred_string_arg_and_info(x.bind(cx)).unwrap();
            let arg_r = s.root(cx, arg);
            let info_r = s.root(cx, info);
            let sub = s.capture(cx, |cx, o| {
                if arg_r.bind(cx).needs_rooted_altrep() {
                    extract_subset_package_altrep(cx, arg_r, idx, call, o)
                } else {
                    cx.build(o, |cx| extract_subset(cx, arg_r.bind(cx), idx))
                }
            })?;
            cx.new_deferred_string_with_info(sub, Some(info_r), out)
        });
    }
    let nx = cx.altrep_length(x)?;
    let n = idx.len();
    cx.scope(|cx, s| {
        if let Some(call) = call {
            let indx = s.capture(cx, |cx, o| {
                let need_real = (0..n).any(|i| {
                    let p = idx.get(i);
                    p != subscript::NA_IDX && p > i32::MAX as i64
                });
                if need_real {
                    let mut v = Vec::with_capacity(n);
                    for i in 0..n {
                        let p = idx.get(i);
                        v.push(if p == subscript::NA_IDX { robigo_text::NA_REAL } else { p as f64 });
                    }
                    cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into()))
                } else {
                    let mut v = Vec::with_capacity(n);
                    for i in 0..n {
                        let p = idx.get(i);
                        v.push(if p == subscript::NA_IDX { i32::MIN } else { p as i32 });
                    }
                    cx.build(o, |cx| Ok(cx.alloc_copy(&v)?.finish().into()))
                }
            })?;
            let ex = s.out(cx);
            let exr = ex.root();
            if cx.altvec_extract_subset(x, indx, call, ex)? {
                out.set(cx, exr.bind(cx));
                return Ok(());
            }
        }
        let ans = s.out(cx);
        let ansr = ans.root();
        let mode = x.bind(cx).sexptype();
        match mode {
            INTSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    let p = idx.get(i);
                    if p != subscript::NA_IDX && p >= 1 && (p as usize) <= nx {
                        vals.push(cx.altinteger_elt(x, p as usize - 1)?);
                    } else {
                        vals.push(i32::MIN);
                    }
                }
                cx.build(ans, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            LGLSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    let p = idx.get(i);
                    if p != subscript::NA_IDX && p >= 1 && (p as usize) <= nx {
                        vals.push(Lgl(cx.altlogical_elt(x, p as usize - 1)?));
                    } else {
                        vals.push(Lgl(i32::MIN));
                    }
                }
                cx.build(ans, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            REALSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    let p = idx.get(i);
                    if p != subscript::NA_IDX && p >= 1 && (p as usize) <= nx {
                        vals.push(cx.altreal_elt(x, p as usize - 1)?);
                    } else {
                        vals.push(robigo_text::NA_REAL);
                    }
                }
                cx.build(ans, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            RAWSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    let p = idx.get(i);
                    if p != subscript::NA_IDX && p >= 1 && (p as usize) <= nx {
                        vals.push(cx.altraw_elt(x, p as usize - 1)?);
                    } else {
                        vals.push(0);
                    }
                }
                cx.build(ans, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            CPLXSXP => {
                let mut vals = Vec::with_capacity(n);
                for i in 0..n {
                    let p = idx.get(i);
                    if p != subscript::NA_IDX && p >= 1 && (p as usize) <= nx {
                        vals.push(cx.altcomplex_elt(x, p as usize - 1)?);
                    } else {
                        vals.push(Rcomplex { r: robigo_text::NA_REAL, i: robigo_text::NA_REAL });
                    }
                }
                cx.build(ans, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))?;
            }
            STRSXP => {
                cx.build(ans, |cx| Ok(cx.alloc_vector::<Char<'_>>(n)?.finish().into()))?;
                for i in 0..n {
                    let p = idx.get(i);
                    if p != subscript::NA_IDX && p >= 1 && (p as usize) <= nx {
                        cx.scope(|cx, t| {
                            let ch = t.capture(cx, |cx, o| cx.altstring_elt_root(x, p as usize - 1, o))?;
                            cx.owned_list(ansr)?.set(i, ch);
                            Ok(())
                        })?;
                    } else {
                        cx.scope(|cx, t| {
                            let na = t.root(cx, cx.na_string().as_ref());
                            cx.owned_list(ansr)?.set(i, na);
                            Ok(())
                        })?;
                    }
                }
            }
            VECSXP | EXPRSXP => {
                cx.build(ans, |cx| {
                    if mode == EXPRSXP {
                        Ok(cx.alloc_expression(n)?.finish().into())
                    } else {
                        Ok(cx.alloc_vector::<Ref<'_>>(n)?.finish().into())
                    }
                })?;
                for i in 0..n {
                    let p = idx.get(i);
                    if p != subscript::NA_IDX && p >= 1 && (p as usize) <= nx {
                        cx.scope(|cx, t| {
                            let el = t.capture(cx, |cx, o| cx.altlist_elt(x, p as usize - 1, o))?;
                            cx.owned_list(ansr)?.set(i, el);
                            Ok(())
                        })?;
                    }
                }
            }
            _ => return Err(util::not_yet(cx, call, "'[' of this ALTREP type")),
        }
        out.set(cx, ansr.bind(cx));
        Ok(())
    })
}

#[cold]
#[inline(never)]
fn vector_subset_package_altrep(
    cx: &mut Cx,
    x: Root<'_>,
    idx: &Subscript,
    call: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ansr = s.capture(cx, |cx, o| {
            if x.bind(cx).needs_rooted_altrep() {
                extract_subset_package_altrep(cx, x, idx, Some(call), o)
            } else {
                cx.build(o, |cx| extract_subset(cx, x.bind(cx), idx))
            }
        })?;
        // Attach subsetted names (or 1-d array row names) and srcref if present on `x`
        // (matching GNU R's `VectorSubset`, which applies them unconditionally after `ExtractSubset`).
        if ansr.bind(cx).sexptype() != NILSXP {
            let names = {
                let xv = x.bind(cx);
                attrib::names(xv)
                    .or_else(|| {
                        (attrib::is_array(xv) && attrib::len(attrib::get_value(xv, b"dimnames")) == 1)
                            .then(|| attrib::get_value(xv, b"dimnames"))
                            .flatten()
                            .and_then(|dn| dn.as_vector::<Ref<'_>>().map(|l| l.get(0)))
                            .filter(|n| n.sexptype() != NILSXP)
                    })
                    .map(|nm| s.root(cx, nm))
            };
            if let Some(nm) = names {
                let sub_nm = s.capture(cx, |cx, o| {
                    if nm.bind(cx).needs_rooted_altrep() {
                        extract_subset_package_altrep(cx, nm, idx, Some(call), o)
                    } else {
                        cx.build(o, |cx| extract_subset(cx, nm.bind(cx), idx))
                    }
                })?;
                set_attrib(cx, ansr, b"names", sub_nm)?;
            }
            let srcref =
                attrib::get_value(x.bind(cx), b"srcref").filter(|v| v.sexptype() == VECSXP).map(|v| s.root(cx, v));
            if let Some(sr) = srcref {
                let sub_sr = s.capture(cx, |cx, o| {
                    if sr.bind(cx).needs_rooted_altrep() {
                        extract_subset_package_altrep(cx, sr, idx, Some(call), o)
                    } else {
                        cx.build(o, |cx| extract_subset(cx, sr.bind(cx), idx))
                    }
                })?;
                set_attrib(cx, ansr, b"srcref", sub_sr)?;
            }
        }
        out.set(cx, ansr.bind(cx));
        Ok(())
    })
}

fn set_attrs<'g>(cx: &'g Cx, r: Ref<'g>, a: &Attrs<'g>) -> Result<Ref<'g>, NeedGc> {
    if a.is_empty() {
        return Ok(r);
    }
    macro_rules! with {
        ($t:ty) => {{
            let mut v = cx.alloc_copy(r.as_vector::<$t>().unwrap().as_slice().unwrap())?;
            a.apply(cx, &mut v)?;
            Ok(v.finish().into())
        }};
    }
    // the fresh result is re-made with its attributes: a builder applies
    // them to an unpublished vector
    match r.view() {
        View::Lgl(_) => with!(Lgl),
        View::Int(_) => with!(i32),
        View::Real(_) => with!(f64),
        View::Cplx(_) => with!(Rcomplex),
        View::Raw(_) => with!(u8),
        View::Str(v) => {
            let xs = v.as_slice().unwrap();
            let mut n = cx.alloc_vector::<Char<'g>>(xs.len())?;
            for (i, &c) in xs.iter().enumerate() {
                n.set(i, c);
            }
            a.apply(cx, &mut n)?;
            Ok(n.finish().into())
        }
        View::List(v) | View::Expr(v) => {
            let xs = v.as_slice().unwrap();
            let mut n = if r.sexptype() == EXPRSXP {
                cx.alloc_expression(xs.len())?
            } else {
                cx.alloc_vector::<Ref<'g>>(xs.len())?
            };
            for (i, &e) in xs.iter().enumerate() {
                n.set(i, e);
            }
            a.apply(cx, &mut n)?;
            Ok(n.finish().into())
        }
        _ => unreachable!("robigo: attributes for a non-vector result"),
    }
}

fn pairs_to_list<'g>(cx: &'g Cx, x: Ref<'g>) -> Result<Ref<'g>, NeedGc> {
    let mut items = Vec::new();
    let mut tags = Vec::new();
    let mut any = false;
    let mut c = x.as_cons();
    while let Some(cell) = c {
        items.push(cell.car());
        let t = cell.tag().as_sym().map(|s| s.name(cx));
        any |= t.is_some();
        tags.push(t);
        c = cell.cdr().as_cons();
    }
    let mut v = cx.alloc_vector::<Ref<'g>>(items.len())?;
    for (i, &e) in items.iter().enumerate() {
        v.set(i, e);
    }
    if any {
        let mut nm = cx.alloc_vector::<Char<'g>>(tags.len())?;
        for (i, t) in tags.iter().enumerate() {
            nm.set(i, t.unwrap_or_else(|| cx.blank_string()));
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
        a.apply(cx, &mut v)?;
    }
    Ok(v.finish().into())
}

fn list_to_call<'g>(cx: &'g Cx, l: Ref<'g>) -> Result<crate::coerce::vector::Coerced<'g>, NeedGc> {
    let v = l.as_vector::<Ref<'g>>().unwrap();
    let (tags, w) = match crate::coerce::vector::pairlist_tags(cx, attrib::names(l), v.len(), true)? {
        Ok(r) => r,
        Err(d) => return Ok(robigo_rtcore::Built::fail(d)),
    };
    let mut tail = cx.nil();
    for i in (0..v.len()).rev() {
        let tag = tags.get(i).copied().flatten();
        tail = match (i, tag) {
            (0, Some(t)) => cx.lcons_tagged(v.get(i), tail, t)?,
            (0, None) => cx.lcons(v.get(i), tail)?,
            (_, Some(t)) => cx.cons_tagged(v.get(i), tail, t)?,
            (_, None) => cx.cons(v.get(i), tail)?,
        };
    }
    Ok(robigo_rtcore::Built::Done(tail, w))
}

/// The symbol `name`, after a collection if the table needs room.
pub fn install_sym<'s>(cx: &mut Cx, s: Scope<'s>, name: &[u8]) -> RResult<Root<'s>> {
    cx.install_rooted(s, name)
}

fn scalar_type(x: Ref<'_>) -> bool {
    matches!(x.sexptype(), REALSXP | INTSXP | LGLSXP | CPLXSXP | RAWSXP) && !x.needs_rooted_altrep()
}

/// `do_subset_dflt`: `[`'s default method, the builtin `.subset`. The
/// window holds `x`, the subscripts (`R_MissingArg` for an empty one) and
/// `drop =`.
// R: subset.c:do_subset_dflt
pub fn do_subset_dflt(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = args.len();
    // one index, not named: a scalar of a vector without attributes
    if n == 2 && args.name(cx, 1).is_none() {
        let x = args.get(cx, 0);
        if !attrib::has_attrib(x) && scalar_type(x) {
            let i = scalar_index(args.get(cx, 1));
            if i >= 1 && (i as usize) <= x.len().unwrap_or(0) {
                return subset_scalar(cx, args.root(0), i as usize - 1, out);
            }
        }
    } else if n == 3 && args.name(cx, 1).is_none() && args.name(cx, 2).is_none() {
        let x = args.get(cx, 0);
        if let Some(a) = x.attrib().and_then(|a| a.as_cons())
            && a.tag().as_sym().is_some_and(|s| s.name_bytes() == b"dim")
            && a.cdr().sexptype() == NILSXP
            && let Some(d) = a.car().as_vector::<i32>()
            && d.len() == 2
            && scalar_type(x)
        {
            let (i, j) = (scalar_index(args.get(cx, 1)), scalar_index(args.get(cx, 2)));
            let (nrow, ncol) = (d.get(0) as i64, d.get(1) as i64);
            if i > 0 && j > 0 && i <= nrow && j <= ncol {
                let k = (i - 1 + nrow * (j - 1)) as usize;
                if k < x.len().unwrap_or(0) {
                    return subset_scalar(cx, args.root(0), k, out);
                }
            }
        }
    }
    let sa = SubArgs::of(cx, args, true, false);
    let drop = drop_arg(cx, args, &sa);
    let Some((&xpos, subs)) = sa.pos.split_first() else {
        return Err(util::not_yet(cx, Some(call), "'[' without an object"));
    };
    let xr = args.root(xpos);
    let (t, is_vec) = {
        let x = xr.bind(cx);
        (x.sexptype(), attrib::is_vector(x))
    };
    if t == NILSXP {
        out.set(cx, cx.nil());
        return Ok(());
    }
    let nsubs = subs.len();
    cx.scope(|cx, s| {
        let ax = if is_vec {
            xr
        } else if matches!(t, LISTSXP | LANGSXP) {
            let o = s.out(cx);
            let r = o.root();
            cx.build(o, |cx| pairs_to_list(cx, xr.bind(cx)))?;
            if attrib::dims(xr.bind(cx)).is_some_and(|d| d.len() > 1) {
                // allocArray(VECSXP, dim), then the dimnames, and (as GNU R
                // does) the dimnames as names; no names from the tags
                let nil = s.root(cx, cx.nil());
                set_attrib(cx, r, b"names", nil)?;
                let dim = s.capture(cx, |cx, o| {
                    let d = s.root(cx, attrib::get_value(xr.bind(cx), b"dim").unwrap());
                    cx.duplicate(d, o)
                })?;
                set_attrib(cx, r, b"dim", dim)?;
                let dn = s.root(cx, attrib::get_value(xr.bind(cx), b"dimnames").unwrap_or_else(|| cx.nil()));
                set_attrib(cx, r, b"dimnames", dn)?;
                set_attrib(cx, r, b"names", dn)?;
            }
            r
        } else {
            return Err(subscript::not_subsettable(cx, Some(call), xr));
        };
        let ans = s.out(cx);
        let ansr = ans.root();
        if nsubs < 2 {
            let ndim = attrib::dims(xr.bind(cx)).map_or(0, |d| d.len());
            let sub = if nsubs == 1 { args.root(subs[0]) } else { s.root(cx, cx.missing_arg()) };
            vector_subset(cx, ax, sub, call, ans)?;
            // one-dimensional arrays went through here: their dimension is
            // dropped only if the result has length one and drop is TRUE
            if ndim == 1 {
                let len = attrib::len(Some(ansr.bind(cx)));
                if !drop || len > 1 {
                    one_d_array(cx, ansr, xr)?;
                }
            }
        } else {
            let ndim = attrib::dims(xr.bind(cx)).map_or(0, |d| d.len());
            if nsubs != ndim {
                return Err(cx.error_call(Some(call), "incorrect number of dimensions"));
            }
            let si: Vec<Root<'_>> = subs.iter().map(|&i| args.root(i)).collect();
            if nsubs == 2 {
                matrix_subset(cx, ax, &si, call, drop, ans)?;
            } else {
                array_subset(cx, ax, &si, call, drop, ans)?;
            }
        }
        // pair-based results are not coerced back, but calls are
        if t == LANGSXP {
            let o = s.out(cx);
            let r = o.root();
            let w = cx.build_with(o, |cx| {
                let a = ansr.bind(cx);
                if a.len().unwrap_or(0) == 0 {
                    Ok(robigo_rtcore::Built::Done(cx.nil(), crate::coerce::vector::Warns::new()))
                } else {
                    list_to_call(cx, a)
                }
            })?;
            w.signal(cx)?;
            if r.bind(cx).sexptype() != NILSXP {
                for name in [&b"dim"[..], b"dimnames"] {
                    if let Some(v) = attrib::get_value(ansr.bind(cx), name) {
                        let v = s.root(cx, v);
                        set_attrib(cx, r, name, v)?;
                    }
                }
            }
            ansr.replace_from(cx, r);
        }
        // remove probably erroneous attributes
        for name in [&b"tsp"[..], b"class"] {
            if attrib::get(ansr.bind(cx), name).is_some() {
                let sym = install_sym(cx, s, name)?;
                cx.remove_attrib(ansr, sym)?;
            }
        }
        out.set(cx, ansr.bind(cx));
        Ok(())
    })
}

/// `VECTOR_ELT(dimnames, i)`, or `CAR` of a pairlist's cell `i` (dimnames
/// a C caller left as a pairlist).
fn dimnames_elt<'g>(cx: &'g Cx, dn: Ref<'g>, i: usize) -> Ref<'g> {
    match dn.view() {
        View::List(l) if i < l.len() => l.get(i),
        View::Pairlist(_) => {
            let mut c = dn.as_cons();
            for _ in 0..i {
                c = c.and_then(|c| c.cdr().as_cons());
            }
            c.map_or_else(|| cx.nil(), |c| c.car())
        }
        _ => cx.nil(),
    }
}

/// The elements of the vector `x` at the 1-based positions `flat` (NA,
/// [`subscript::NA_IDX`], gives NA), rooted in `s`, without attributes.
/// Matrix/array data extraction uses `Elt` (not `ALTVEC_EXTRACT_SUBSET`),
/// matching GNU R's `MatrixSubset` and `ArraySubset`.
fn extract_rooted<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, flat: Vec<i64>) -> RResult<Root<'s>> {
    let flat = Subscript::of(flat);
    if x.bind(cx).needs_rooted_altrep() {
        return s.capture(cx, |cx, o| extract_subset_package_altrep(cx, x, &flat, None, o));
    }
    s.capture(cx, |cx, o| cx.build(o, |cx| extract_subset(cx, x.bind(cx), &flat)))
}

fn new_dim<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, bound: &[usize]) -> RResult<Root<'s>> {
    let d = s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let v: Vec<i32> = bound.iter().map(|&b| b as i32).collect();
            Ok(cx.alloc_copy(&v)?.finish().into())
        })
    })?;
    if let Some(n) = attrib::get_value(x.bind(cx), b"dim").and_then(attrib::names) {
        let n = s.root(cx, n);
        set_attrib(cx, d, b"names", n)?;
    }
    Ok(d)
}

fn subset_dimnames(
    cx: &mut Cx,
    x: Root<'_>,
    r: Root<'_>,
    subs: &[Vec<i64>],
    call: Root<'_>,
    keep: impl Fn(usize) -> bool,
) -> RResult<()> {
    if attrib::get_value(x.bind(cx), b"dimnames").is_none() {
        return Ok(());
    }
    cx.scope(|cx, s| {
        let k = subs.len();
        let idx: Vec<Subscript> = subs.iter().map(|v| Subscript::of(v.clone())).collect();
        let dn_has_altrep = {
            let dn = attrib::get_value(x.bind(cx), b"dimnames").unwrap();
            dn.needs_rooted_altrep() || (0..k).any(|i| keep(i) && dimnames_elt(cx, dn, i).needs_rooted_altrep())
        };
        let nd = if !dn_has_altrep {
            s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let dn = attrib::get_value(x.bind(cx), b"dimnames").unwrap();
                    let mut l = cx.alloc_vector::<Ref<'_>>(k)?;
                    for (i, ix) in idx.iter().enumerate() {
                        if keep(i) {
                            l.set(i, extract_subset(cx, dimnames_elt(cx, dn, i), ix)?);
                        }
                    }
                    Ok(l.finish().into())
                })
            })?
        } else {
            let dn = s.root(cx, attrib::get_value(x.bind(cx), b"dimnames").unwrap());
            let dn_std = if dn.bind(cx).needs_rooted_altrep() {
                s.capture(cx, |cx, o| cx.altrep_to_std_vec(dn, false, o))?
            } else {
                dn
            };
            let nd = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(k)?.finish().into())))?;
            for (i, ix) in idx.iter().enumerate() {
                if !keep(i) {
                    continue;
                }
                let elt = s.root(cx, dimnames_elt(cx, dn_std.bind(cx), i));
                let sub = s.capture(cx, |cx, o| {
                    if elt.bind(cx).needs_rooted_altrep() {
                        extract_subset_package_altrep(cx, elt, ix, Some(call), o)
                    } else {
                        cx.build(o, |cx| extract_subset(cx, elt.bind(cx), ix))
                    }
                })?;
                cx.owned_list(nd)?.set(i, sub);
            }
            nd
        };
        let dnn = attrib::get_value(x.bind(cx), b"dimnames").and_then(attrib::names);
        let dnn = s.root(cx, dnn.unwrap_or_else(|| cx.nil()));
        set_attrib(cx, nd, b"names", dnn)?;
        set_attrib(cx, r, b"dimnames", nd)
    })
}

// R: subset.c:MatrixSubset
fn matrix_subset(cx: &mut Cx, x: Root<'_>, si: &[Root<'_>], call: Root<'_>, drop: bool, out: Out<'_>) -> RResult<()> {
    let dims = {
        let d = attrib::dims(x.bind(cx)).unwrap();
        [d[0], d[1]]
    };
    let sr = subscript::array_subscript(cx, 0, si[0], &dims, x, Some(call))?;
    let sc = subscript::array_subscript(cx, 1, si[1], &dims, x, Some(call))?;
    let (nr, nrs, ncs) = (dims[0].max(0) as i64, sr.len(), sc.len());
    // R_XLEN_T_MAX
    if nrs as f64 * ncs as f64 > 4503599627370496.0 {
        return Err(cx.error("dimensions would exceed maximum size of array"));
    }
    let t = x.bind(cx).sexptype();
    if !matches!(t, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | VECSXP | EXPRSXP | RAWSXP) {
        return Err(cx.error_call(Some(call), "matrix subscripting not handled for this type"));
    }
    cx.scope(|cx, s| {
        // MATRIX_SUBSET_LOOP: column by column (the positions are in range:
        // int_arraySubscript checked them)
        let mut flat = Vec::with_capacity(nrs * ncs);
        for &jj in &sc {
            for &ii in &sr {
                flat.push(if ii == subscript::NA_IDX || jj == subscript::NA_IDX {
                    subscript::NA_IDX
                } else {
                    ii + (jj - 1) * nr
                });
            }
        }
        let r = extract_rooted(cx, s, x, flat)?;
        // When `drop` is true, at least one extent is 1, and the result is
        // non-empty, `drop_dims` always removes `dim` and `dimnames` and leaves
        // a 1D vector with at most a `names` attribute. Compute `names` directly
        // instead of setting `dim`, setting `dimnames`, and tearing them down in
        // `drop_dims`. Zero-length results fall through to `drop_dims`.
        if drop && (nrs == 1 || ncs == 1) && nrs * ncs > 0 {
            if let Some(dn) = attrib::get_value(x.bind(cx), b"dimnames")
                && dn.sexptype() != NILSXP
            {
                let dn_root = s.root(cx, dn);
                let dn_std = if dn_root.bind(cx).needs_rooted_altrep() {
                    s.capture(cx, |cx, o| cx.altrep_to_std_vec(dn_root, false, o))?
                } else {
                    dn_root
                };
                let dnv = dn_std.bind(cx);
                let d0 = dimnames_elt(cx, dnv, 0);
                let d1 = dimnames_elt(cx, dnv, 1);
                let chosen: Option<(usize, &[i64])> = if nrs * ncs != 1 {
                    if nrs != 1 {
                        (d0.sexptype() != NILSXP).then_some((0, sr.as_slice()))
                    } else if ncs != 1 {
                        (d1.sexptype() != NILSXP).then_some((1, sc.as_slice()))
                    } else {
                        None
                    }
                } else {
                    match (d0.sexptype() != NILSXP, d1.sexptype() != NILSXP) {
                        (true, false) => Some((0, sr.as_slice())),
                        (false, true) => Some((1, sc.as_slice())),
                        _ => None,
                    }
                };
                if let Some((dim_idx, sub)) = chosen {
                    let ix = Subscript::of(sub.to_vec());
                    let elt = s.root(cx, dimnames_elt(cx, dn_std.bind(cx), dim_idx));
                    let newnames = s.capture(cx, |cx, o| {
                        if elt.bind(cx).needs_rooted_altrep() {
                            extract_subset_package_altrep(cx, elt, &ix, Some(call), o)
                        } else {
                            cx.build(o, |cx| extract_subset(cx, elt.bind(cx), &ix))
                        }
                    })?;
                    if newnames.bind(cx).sexptype() != NILSXP {
                        set_attrib(cx, r, b"names", newnames)?;
                    }
                }
            }
            out.set(cx, r.bind(cx));
            return Ok(());
        }
        let d = new_dim(cx, s, x, &[nrs, ncs])?;
        set_attrib(cx, r, b"dim", d)?;
        subset_dimnames(cx, x, r, &[sr, sc], call, |_| true)?;
        if drop {
            crate::array::drop_dims(cx, r)?;
        }
        out.set(cx, r.bind(cx));
        Ok(())
    })
}

// R: subset.c:ArraySubset, findASubIndex
fn array_subset(cx: &mut Cx, x: Root<'_>, si: &[Root<'_>], call: Root<'_>, drop: bool, out: Out<'_>) -> RResult<()> {
    let dims: Vec<i32> = attrib::dims(x.bind(cx)).unwrap().to_vec();
    let k = dims.len();
    let mut subs = Vec::with_capacity(k);
    for (i, &s) in si.iter().enumerate() {
        subs.push(subscript::array_subscript(cx, i, s, &dims, x, Some(call))?);
    }
    let bound: Vec<usize> = subs.iter().map(Vec::len).collect();
    let n: usize = bound.iter().product();
    let mut offset = vec![1i64; k];
    for i in 1..k {
        offset[i] = offset[i - 1] * dims[i - 1] as i64;
    }
    let t = x.bind(cx).sexptype();
    if !matches!(t, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | VECSXP | EXPRSXP | RAWSXP) {
        return Err(cx.error_call(Some(call), "array subscripting not handled for this type"));
    }
    cx.scope(|cx, s| {
        // ARRAY_SUBSET_LOOP: the first subscript varies fastest
        let mut flat = Vec::with_capacity(n);
        let mut indx = vec![0usize; k];
        for _ in 0..n {
            let mut ii = 1i64;
            for j in 0..k {
                let jj = subs[j][indx[j]];
                if jj == subscript::NA_IDX {
                    ii = subscript::NA_IDX;
                    break;
                }
                ii += (jj - 1) * offset[j];
            }
            flat.push(ii);
            if n > 1 {
                let mut j = 0;
                loop {
                    indx[j] += 1;
                    if indx[j] < bound[j] {
                        break;
                    }
                    indx[j] = 0;
                    j = (j + 1) % k;
                }
            }
        }
        let r = extract_rooted(cx, s, x, flat)?;
        let d = new_dim(cx, s, x, &bound)?;
        set_attrib(cx, r, b"dim", d)?;
        subset_dimnames(cx, x, r, &subs, call, |i| bound[i] > 0)?;
        if drop {
            crate::array::drop_dims(cx, r)?;
        }
        out.set(cx, r.bind(cx));
        Ok(())
    })
}

/// A 1-d array's subset `ans` (fresh) keeps its dimension: `dim` set to
/// the length (with the names of `x`'s dim), and, if `x` has dimnames,
/// those reinstated with the subset's names first and the names removed.
// R: subset.c:do_subset_dflt
fn one_d_array(cx: &mut Cx, ans: Root<'_>, x: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        // grabbed before the dim is set
        let nm = s.root(cx, attrib::names(ans.bind(cx)).unwrap_or_else(|| cx.nil()));
        let len = attrib::len(Some(ans.bind(cx)));
        let d = new_dim(cx, s, x, &[len])?;
        set_attrib(cx, ans, b"dim", d)?;
        if let Some(dn) = attrib::get_value(x.bind(cx), b"dimnames") {
            // reinstate the dimnames, with the names of the dimnames
            let dn = s.root(cx, dn);
            let nd = s.capture(cx, |cx, o| cx.duplicate(dn, o))?;
            cx.unique_list(nd)?.set(0, nm);
            set_attrib(cx, ans, b"dimnames", nd)?;
            let nil = s.root(cx, cx.nil());
            set_attrib(cx, ans, b"names", nil)?;
        }
        Ok(())
    })
}

enum Found<'g> {
    Value(Ref<'g>),
    Elt(Ref<'g>, usize),
    Null,
}

// R: subset.c:do_subset2_dflt
pub fn do_subset2_dflt(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let sa = SubArgs::of(cx, args, true, true);
    let exact = exact_arg(cx, args, &sa);
    let pok = if exact == -1 { -1 } else { (exact == 0) as i32 };
    if sa.pos.is_empty() {
        return Err(cx.error_call(Some(call), "robigo: '[[' without an object is not implemented yet"));
    }
    let subs: Vec<usize> = sa.pos[1..].to_vec();
    let nsubs = subs.len();
    if nsubs == 0 {
        return Err(cx.error_call(Some(call), "no index specified"));
    }
    let x = args.get(cx, sa.pos[0]);
    if x.sexptype() == NILSXP {
        if args.get(cx, subs[0]) == cx.missing_arg() {
            // errorcallMissingSubs(x, call)
            return Err(subscript::missing_subscript(cx, Some(call), Some(args.root(sa.pos[0]))));
        }
        out.set(cx, x);
        return Ok(());
    }
    cx.scope(|cx, s| {
        let mut xr = s.root(cx, args.get(cx, sa.pos[0]));
        if xr.bind(cx).sexptype() == OBJSXP {
            // R: subset.c:do_subset2_dflt: R_getS4DataSlot(x, ANYSXP)
            match attrib::get_s4_data_slot_readonly(xr.bind(cx), ANYSXP) {
                Some(slot) => xr = s.root(cx, slot),
                None => {
                    let kind = if xr.bind(cx).is_s4() { "S4" } else { "object" };
                    return Err(cx.error_call(Some(call), &format!("this {kind} class is not subsettable")));
                }
            }
        }
        let x = xr.bind(cx);
        let ndims = attrib::dims(x).map_or(0, |d| d.len());
        if nsubs > 1 && nsubs != ndims {
            return Err(cx.error_call(Some(call), "incorrect number of subscripts"));
        }
        if x.sexptype() == ENVSXP {
            return subset_env(cx, call, xr, args.root(subs[0]), nsubs, out);
        }
        if !(attrib::is_vector(x) || matches!(x.sexptype(), LISTSXP | LANGSXP)) {
            return Err(subscript::not_subsettable(cx, Some(call), xr));
        }
        let offset = if nsubs == 1 {
            let thesub = args.root(subs[0]);
            let len = thesub.bind(cx).len().unwrap_or(0);
            if len > 1 {
                let getter = is_getter_call(cx, call);
                if getter && cx.shared(xr.bind(cx)) {
                    let o = s.out(cx);
                    let r = o.root();
                    cx.shallow_duplicate(xr, o)?;
                    xr.replace_from(cx, r);
                }
                vector_index(cx, xr, thesub, 0, len - 1, pok, call, getter)?;
            }
            // R: subset.c:1062-1065: xlength(x) (1 for non-vectors such as closures
            // reached by recursive indexing).
            let nx = if xr.bind(cx).needs_rooted_altrep() {
                cx.altrep_length(xr)?
            } else {
                crate::builtin::length(cx, xr.bind(cx)).unwrap_or(0)
            };
            // Avoid a second `attrib::names` scan on the hot path: `Names::of`
            // returns `Names::None` for an unexpanded `DeferredString` names
            // attribute, so materialize and retry only when `names` came back
            // empty on an attributed object with a character subscript.
            let first_try = {
                let cx = &*cx;
                let xv = xr.bind(cx);
                let names = Names::of(cx, xv);
                if matches!(names, Names::None)
                    && thesub.bind(cx).sexptype() == STRSXP
                    && attrib::has_attrib(xv)
                    && attrib::names(xv)
                        .is_some_and(|nm| nm.is_altrep() && nm.own_class().is_some() && !nm.own_is_expanded())
                {
                    None
                } else {
                    Some(get1index(cx, thesub.bind(cx), &names, nx, pok, (len > 1).then(|| len - 1)))
                }
            };
            let (off, warnings) = match first_try {
                Some(res) => res,
                None => {
                    let nm_r = s.root(cx, attrib::names(xr.bind(cx)).expect("deferred names"));
                    cx.materialize(nm_r)?;
                    let cx = &*cx;
                    let xv = xr.bind(cx);
                    let names = Names::of(cx, xv);
                    get1index(cx, thesub.bind(cx), &names, nx, pok, (len > 1).then(|| len - 1))
                }
            }
            .map_err(|m| subscript::raise_get1(cx, Some(call), m))?;
            for (m, with_call) in warnings {
                cx.warning_call(if with_call { Some(call) } else { None }, &m)?;
            }
            let xv = xr.bind(cx);
            if off < 0 || off >= nx as i64 {
                if off < 0 && matches!(xv.sexptype(), VECSXP | EXPRSXP | NILSXP | LISTSXP | LANGSXP) {
                    out.set(cx, cx.nil());
                    return Ok(());
                }
                // errorcallOutOfBoundsSEXP(x, -1, thesub, call)
                return Err(subscript::out_of_bounds(cx, Some(call), xr, -1, Sindex::Value(thesub), None));
            }
            off as usize
        } else {
            // matrix or array indexing: one position per dimension
            let mut off = 0i64;
            let mut pos = Vec::with_capacity(nsubs);
            for (i, &si) in subs.iter().enumerate() {
                let r = {
                    let cx = &*cx;
                    let xv = xr.bind(cx);
                    let dims = attrib::dims(xv).unwrap();
                    let dn = attrib::get_value(xv, b"dimnames");
                    let names = match dn.and_then(|d| d.as_vector::<Ref<'_>>()) {
                        Some(l) if i < l.len() => Names::of_vector(l.get(i)),
                        _ => Names::None,
                    };
                    get1index(cx, args.get(cx, si), &names, dims[i] as usize, pok, None).map(|(o, _)| (o, dims[i]))
                };
                let (p, d) = r.map_err(|m| subscript::raise_get1(cx, Some(call), m))?;
                if p < 0 || p >= d as i64 {
                    // errorcallOutOfBoundsSEXP(x, i, thesub, call)
                    return Err(subscript::out_of_bounds(
                        cx,
                        Some(call),
                        xr,
                        i as i32,
                        Sindex::Value(args.root(si)),
                        None,
                    ));
                }
                pos.push(p);
            }
            let dims = attrib::dims(xr.bind(cx)).unwrap().to_vec();
            for i in (1..nsubs).rev() {
                off = (off + pos[i]) * dims[i - 1] as i64;
            }
            (off + pos[0]) as usize
        };
        // R: subset.c:1122: non-list/pairlist reaches `allocVector(TYPEOF(x), 1)`,
        // which fails with `invalid type/length` for non-vector types (e.g. a
        // closure reached via recursive indexing).
        let ty = xr.bind(cx).sexptype();
        if !matches!(
            ty,
            LGLSXP
                | INTSXP
                | REALSXP
                | CPLXSXP
                | STRSXP
                | RAWSXP
                | VECSXP
                | EXPRSXP
                | LISTSXP
                | LANGSXP
                | DOTSXP
                | NILSXP
        ) {
            return Err(
                cx.error(&format!("invalid type/length ({}/1) in vector allocation", crate::util::type2char(ty)))
            );
        }
        if xr.bind(cx).needs_rooted_altrep() {
            return cx.altrep_elt_scalar(xr, offset, out);
        }
        cx.build(out, |cx| {
            let xv = xr.bind(cx);
            Ok(match found(cx, xv, offset) {
                Found::Value(v) => v,
                Found::Elt(v, i) => scalar_of(cx, v, i).unwrap_or_else(|| element_string(cx, v, i))?,
                Found::Null => cx.nil(),
            })
        })
    })
}

fn element_string<'g>(cx: &'g Cx, v: Ref<'g>, i: usize) -> Result<Ref<'g>, NeedGc> {
    let c = v.as_vector::<Char<'g>>().unwrap().get(i);
    let mut r = cx.alloc_vector::<Char<'g>>(1)?;
    r.set(0, c);
    Ok(r.finish().into())
}

fn found<'g>(cx: &'g Cx, x: Ref<'g>, offset: usize) -> Found<'g> {
    let _ = cx;
    match x.view() {
        View::Pairlist(_) | View::Lang(_) | View::Dots(_) => {
            let mut c = x.as_cons();
            for _ in 0..offset {
                c = c.and_then(|cell| cell.cdr().as_cons());
            }
            c.map_or(Found::Null, |cell| Found::Value(cell.car()))
        }
        View::List(v) | View::Expr(v) => Found::Value(v.get(offset)),
        _ => Found::Elt(x, offset),
    }
}

fn is_getter_call(cx: &Cx, call: Root<'_>) -> bool {
    call.bind(cx)
        .as_cons()
        .and_then(|c| c.cdr().as_cons())
        .and_then(|c| c.car().as_sym())
        .is_some_and(|s| s.name_bytes() == b"*tmp*")
}

/// `vectorIndex(x, thesub, start, stop, pok, call, dup)`: index the list
/// or pairlist in root `x` recursively by `thesub`'s elements `start..stop`;
/// the root ends as the element reached. With `dup` (an assignment), an
/// element that may be shared is duplicated and stored back first.
// R: subscript.c:vectorIndex
#[allow(clippy::too_many_arguments)]
pub fn vector_index(
    cx: &mut Cx,
    x: Root<'_>,
    thesub: Root<'_>,
    start: usize,
    stop: usize,
    pok: i32,
    call: Root<'_>,
    dup: bool,
) -> RResult<()> {
    if dup && x.bind(cx).maybe_shared() {
        return Err(cx.error("should only be called in an assignment context."));
    }
    for i in start..stop {
        let xv = x.bind(cx);
        let t = xv.sexptype();
        // isVectorList || isPairList (a call and `...` are pairlists too)
        if !matches!(t, VECSXP | EXPRSXP | NILSXP | LISTSXP | LANGSXP | DOTSXP) {
            let msg = if i > 0 {
                format!("recursive indexing failed at level {}\n", i + 1)
            } else {
                "attempt to select more than one element in vectorIndex".to_owned()
            };
            return Err(cx.error_call(Some(call), &msg));
        }
        let nx_usize =
            if x.bind(cx).needs_rooted_altrep() { cx.altrep_length(x)? } else { x.bind(cx).len().unwrap_or(0) };
        let r = {
            let cx = &*cx;
            let xv = x.bind(cx);
            let names = Names::of(cx, xv);
            get1index(cx, thesub.bind(cx), &names, nx_usize, pok, Some(i))
        };
        let (offset, _) = r.map_err(|m| subscript::raise_get1(cx, Some(call), m))?;
        let nx = nx_usize as i64;
        if offset < 0 || offset >= nx {
            let msg = format!("no such index at level {}\n", i + 1);
            return Err(cx.error_call(Some(call), &msg));
        }
        let offset = offset as usize;
        cx.scope(|cx, s| {
            let container = s.root(cx, x.bind(cx));
            let is_alt = container.bind(cx).needs_rooted_altrep();
            let er = if is_alt {
                s.capture(cx, |cx, o| cx.altlist_elt(container, offset, o))?
            } else {
                let e = match found(cx, container.bind(cx), offset) {
                    Found::Value(e) => e,
                    _ => unreachable!(),
                };
                s.root(cx, e)
            };
            if dup && cx.shared(er.bind(cx)) {
                let o = s.out(cx);
                let d = o.root();
                cx.shallow_duplicate(er, o)?;
                if matches!(container.bind(cx).sexptype(), LISTSXP | LANGSXP | DOTSXP) {
                    let mut c = container.bind(cx).as_cons().unwrap();
                    for _ in 0..offset {
                        c = c.cdr().as_cons().unwrap();
                    }
                    let cell = s.root(cx, c.as_ref());
                    cx.set_car(cell, d);
                } else if is_alt {
                    cx.altlist_set_elt(container, offset, d)?;
                } else {
                    // the container is this walk's own (the caller's x, or
                    // the copy stored at the level above): a bare write
                    cx.owned_list(container)?.set(offset, d);
                }
                er.replace_from(cx, d);
            }
            x.replace_from(cx, er);
            Ok(())
        })?;
    }
    Ok(())
}

fn subset_env(cx: &mut Cx, call: Root<'_>, env: Root<'_>, sub: Root<'_>, nsubs: usize, out: Out<'_>) -> RResult<()> {
    let name = match sub.bind(cx).as_vector::<Char<'_>>() {
        Some(v) if nsubs == 1 && v.len() == 1 => crate::text::to_native(crate::coerce::text(v.get(0)), cx.locale())
            .map(|b| b.into_owned())
            .unwrap_or_else(|_| v.get(0).bytes().to_vec()),
        _ => return Err(cx.error_call(Some(call), "wrong arguments for subsetting an environment")),
    };
    env_value(cx, env, &name, out)
}

pub fn env_value(cx: &mut Cx, env: Root<'_>, name: &[u8], out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let sym = install_sym(cx, s, name)?;
        env_value_sym(cx, env, sym, out)
    })
}

/// [`env_value`] of the symbol `sym`. `R_subset3_dflt` of an environment
/// and an ASCII symbol's name is this: `installTrChar(PRINTNAME(sym))` is
/// `sym` itself.
pub fn env_value_sym(cx: &mut Cx, env: Root<'_>, sym: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let v = s.out(cx);
        let vr = v.root();
        cx.find_var_in_frame3(env, sym, true, v)?;
        let val = vr.bind(cx);
        if val == cx.unbound() {
            out.set(cx, cx.nil());
        } else if val.sexptype() == PROMSXP {
            // R: y = eval(y, R_GlobalEnv)
            cx.eval_promise(vr, out)?;
        } else {
            out.set(cx, val);
        }
        Ok(())
    })
}

fn list_elt<'g>(cx: &'g Cx, x: Root<'_>, i: usize) -> Ref<'g> {
    x.bind(cx).as_vector::<Ref<'g>>().unwrap().get(i)
}

// R: subset.c:pstrmatch
fn pstrmatch(target: Option<&[u8]>, input: &[u8]) -> u8 {
    let Some(st) = target else { return 0 };
    if !input.is_empty() && st.starts_with(input) { if st.len() == input.len() { 2 } else { 1 } } else { 0 }
}

// R: subset.c:R_subset3_dflt, isVectorList branch. Borrow the translated
// name until we have the match. Only a warning needs owned text across a
// safepoint. Exact hits need neither a getter check nor warning setup.
fn subset3_list(cx: &mut Cx, x: Root<'_>, input: Root<'_>, call: Root<'_>, out: Out<'_>) -> RResult<()> {
    let want = input.bind(cx).as_char().expect("robigo: '$' takes a CHARSXP name");
    let inp = match crate::text::to_native(crate::coerce::text(want), cx.locale()) {
        Ok(b) => b,
        Err(e) => return Err(cx.error(&e.to_string())),
    };
    let Some(names) = attrib::names(x.bind(cx)).and_then(|n| n.as_vector::<Char<'_>>()) else {
        out.set(cx, cx.nil());
        return Ok(());
    };
    let names_slice = names.as_slice().unwrap();
    // pstrmatch translates NA_STRING to "NA". An exact hit takes
    // precedence over every prefix, even an earlier one.
    if let Some(Some(i)) = cx.name_cache_lookup(names.as_ref(), names_slice, want, false, true) {
        out.set(cx, list_elt(cx, x, i));
        return Ok(());
    }
    let mut first = None;
    let mut ambiguous = false;
    for (i, &nm) in names_slice.iter().enumerate() {
        if nm == want && !inp.is_empty() {
            out.set(cx, list_elt(cx, x, i));
            return Ok(());
        }
        let b = match crate::text::to_native(crate::coerce::text(nm), cx.locale()) {
            Ok(b) => b,
            Err(e) => return Err(cx.error(&e.to_string())),
        };
        match pstrmatch(Some(&b), &inp) {
            2 => {
                out.set(cx, list_elt(cx, x, i));
                return Ok(());
            }
            1 if first.is_none() => first = Some((i, b)),
            1 => ambiguous = true,
            _ => {}
        }
    }
    let Some((i, target)) = first else {
        out.set(cx, cx.nil());
        return Ok(());
    };
    let warning = (!ambiguous && cx.warn_partial_match_dollar()).then(|| {
        format!("partial match of '{}' to '{}'", String::from_utf8_lossy(&inp), String::from_utf8_lossy(&target))
    });
    // The first partial match is marked not mutable in a getter call
    // ("partial matches can cause aliasing in eval.c:evalseq").
    if is_getter_call(cx, call) {
        cx.scope(|cx, s| {
            let v = s.root(cx, list_elt(cx, x, i));
            cx.mark_not_mutable(v);
        });
    }
    if let Some(msg) = warning {
        cx.warning_call(Some(call), &msg)?;
    }
    out.set(cx, if ambiguous { cx.nil() } else { list_elt(cx, x, i) });
    Ok(())
}

// R: subset.c:R_subset3_dflt
pub fn subset3_dflt(cx: &mut Cx, x: Root<'_>, input: Root<'_>, call: Root<'_>, out: Out<'_>) -> RResult<()> {
    let (xt, s4, alt) = {
        let xv = x.bind(cx);
        (xv.sexptype(), xv.is_s4(), xv.needs_rooted_altrep())
    };
    if matches!(xt, VECSXP | EXPRSXP) && !alt {
        return subset3_list(cx, x, input, call, out);
    }
    let inp = {
        let c = input.bind(cx).as_char().expect("robigo: '$' takes a CHARSXP name");
        // (one copy, on the stack for a short name: the name outlives the
        // `&mut Cx` uses below; GNU R reads translateChar(input) in place)
        match crate::text::to_native(crate::coerce::text(c), cx.locale()) {
            Ok(b) => robigo_rtcore::NameBuf::new(&b),
            Err(e) => return Err(cx.error(&e.to_string())),
        }
    };
    match xt {
        OBJSXP if s4 => {
            // R: subset.c:R_subset3_dflt — R_getS4DataSlot(x, ANYSXP)
            cx.scope(|cx, s| {
                let xv = x.bind(cx);
                let data = attrib::get_value(xv, b".Data").or_else(|| attrib::get_value(xv, b".xData"));
                match data {
                    Some(d) => {
                        let d = s.root(cx, d);
                        subset3_dflt(cx, d, input, call, out)
                    }
                    None => Err(cx.error_call(Some(call), "$ operator not defined for this S4 class")),
                }
            })
        }
        LISTSXP | LANGSXP | NILSXP => {
            let getter = is_getter_call(cx, call);
            let warn_msg = cx.scope(|cx, s| {
                // the exact match's value, or the partially matched cells
                let mut cells = Vec::new();
                let mut exact = None;
                {
                    let cx = &*cx;
                    let mut c = x.bind(cx).as_cons();
                    while let Some(cell) = c {
                        let tag = cell.tag().as_sym().map(|s| s.name_bytes());
                        match pstrmatch(tag, &inp) {
                            2 => {
                                exact = Some(s.root(cx, cell.car()));
                                break;
                            }
                            1 => cells.push(s.root(cx, cell.as_ref())),
                            _ => {}
                        }
                        c = cell.cdr().as_cons();
                    }
                }
                if let Some(v) = exact {
                    out.set(cx, v.bind(cx));
                    return None;
                }
                let mut warn_msg = None;
                if cells.len() == 1 && cx.warn_partial_match_dollar() {
                    let target = cells[0].bind(cx).as_cons().unwrap().tag();
                    let st = target
                        .as_sym()
                        .map(|sym| String::from_utf8_lossy(sym.name_bytes()).into_owned())
                        .unwrap_or_default();
                    let inp_s = String::from_utf8_lossy(&inp);
                    warn_msg = Some(format!("partial match of '{inp_s}' to '{st}'"));
                }
                if getter {
                    for &c in &cells {
                        cx.mark_not_mutable(c);
                    }
                }
                let v = if cells.len() == 1 { cells[0].bind(cx).as_cons().unwrap().car() } else { cx.nil() };
                out.set(cx, v);
                warn_msg
            });
            if let Some(msg) = warn_msg {
                cx.warning_call(Some(call), &msg)?;
            }
            Ok(())
        }
        VECSXP | EXPRSXP => Err(util::not_yet(cx, Some(call), "'$' of an ALTREP list")),
        ENVSXP => {
            // installTrChar(input): a name that needs translating is
            // translated with its warning (translateChar's, for a list or
            // pairlist above, gives none)
            let c = input.bind(cx).as_char().expect("robigo: '$' takes a CHARSXP name");
            if c.is_ascii() {
                // (install's checks: an empty name, one past 10000 bytes)
                if let Err(m) = crate::text::check_install_name(&inp) {
                    return Err(cx.error(&m));
                }
                return env_value(cx, x, &inp, out);
            }
            let (name, w) = match crate::text::install_tr_name(crate::coerce::text(c), cx.locale()) {
                Ok((n, w)) => (robigo_rtcore::NameBuf::new(&n), w),
                Err(d) => return Err(cx.raise(d)),
            };
            if let Some(w) = w {
                cx.warning(&w)?;
            }
            env_value(cx, x, &name, out)
        }
        LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP => {
            Err(cx.error_call(Some(call), "$ operator is invalid for atomic vectors"))
        }
        _ => Err(subscript::not_subsettable(cx, Some(call), x)),
    }
}
