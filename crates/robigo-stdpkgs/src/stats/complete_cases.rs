use super::common::*;
use robigo_heap::NA_INTEGER;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, Lgl, RResult, Ref, Root, Scope, Sexp, View};

#[cold]
fn type_name(ty: u8) -> &'static str {
    match ty {
        NILSXP => "NULL",
        SYMSXP => "symbol",
        LISTSXP => "pairlist",
        CLOSXP => "closure",
        ENVSXP => "environment",
        PROMSXP => "promise",
        LANGSXP => "language",
        SPECIALSXP => "special",
        BUILTINSXP => "builtin",
        CHARSXP => "char",
        LGLSXP => "logical",
        INTSXP => "integer",
        REALSXP => "double",
        CPLXSXP => "complex",
        STRSXP => "character",
        DOTSXP => "...",
        ANYSXP => "any",
        VECSXP => "list",
        EXPRSXP => "expression",
        BCODESXP => "bytecode",
        EXTPTRSXP => "externalptr",
        WEAKREFSXP => "weakref",
        RAWSXP => "raw",
        OBJSXP => "object",
        _ => "unknown",
    }
}

/// Mark incomplete cases for a single standard/own-ALTREP vector directly from `&Cx`,
/// returning `true` if `u` is a package ALTREP that requires `&mut Cx` fallback.
fn mark_incomplete_borrowed(cx: &Cx, u: Root<'_>, rval: &mut [Lgl]) -> bool {
    let len = rval.len();
    if len == 0 {
        return false;
    }
    match u.bind(cx).view() {
        View::Int(v) => {
            if let Some(s) = v.dataptr_or_null() {
                for chunk in s.chunks(len) {
                    for (dst, &x) in rval.iter_mut().zip(chunk) {
                        if x == NA_INTEGER {
                            *dst = Lgl(0);
                        }
                    }
                }
            } else {
                let n = v.len();
                let mut base = 0;
                while base < n {
                    let take = (n - base).min(len);
                    for (i, dst) in rval[..take].iter_mut().enumerate() {
                        if v.get(base + i) == NA_INTEGER {
                            *dst = Lgl(0);
                        }
                    }
                    base += len;
                }
            }
            false
        }
        View::Lgl(v) => {
            if let Some(s) = v.dataptr_or_null() {
                for chunk in s.chunks(len) {
                    for (dst, &x) in rval.iter_mut().zip(chunk) {
                        if x.0 == NA_INTEGER {
                            *dst = Lgl(0);
                        }
                    }
                }
            } else {
                let n = v.len();
                let mut base = 0;
                while base < n {
                    let take = (n - base).min(len);
                    for (i, dst) in rval[..take].iter_mut().enumerate() {
                        if v.get(base + i).0 == NA_INTEGER {
                            *dst = Lgl(0);
                        }
                    }
                    base += len;
                }
            }
            false
        }
        View::Real(v) => {
            if let Some(s) = v.dataptr_or_null() {
                for chunk in s.chunks(len) {
                    for (dst, &x) in rval.iter_mut().zip(chunk) {
                        if x.is_nan() {
                            *dst = Lgl(0);
                        }
                    }
                }
            } else {
                let n = v.len();
                let mut base = 0;
                while base < n {
                    let take = (n - base).min(len);
                    for (i, dst) in rval[..take].iter_mut().enumerate() {
                        if v.get(base + i).is_nan() {
                            *dst = Lgl(0);
                        }
                    }
                    base += len;
                }
            }
            false
        }
        View::Cplx(v) => {
            if let Some(s) = v.dataptr_or_null() {
                for chunk in s.chunks(len) {
                    for (dst, &c) in rval.iter_mut().zip(chunk) {
                        if c.r.is_nan() || c.i.is_nan() {
                            *dst = Lgl(0);
                        }
                    }
                }
            } else {
                let n = v.len();
                let mut base = 0;
                while base < n {
                    let take = (n - base).min(len);
                    for (i, dst) in rval[..take].iter_mut().enumerate() {
                        let c = v.get(base + i);
                        if c.r.is_nan() || c.i.is_nan() {
                            *dst = Lgl(0);
                        }
                    }
                    base += len;
                }
            }
            false
        }
        View::Str(v) => {
            let na_str = cx.na_string();
            let n = v.len();
            let mut base = 0;
            while base < n {
                let take = (n - base).min(len);
                for (i, dst) in rval[..take].iter_mut().enumerate() {
                    if v.get(base + i) == na_str {
                        *dst = Lgl(0);
                    }
                }
                base += len;
            }
            false
        }
        View::Alt(_) => true,
        _ => unreachable!("leaf types validated before mark_incomplete_borrowed"),
    }
}

#[cold]
fn mark_incomplete_altrep(cx: &mut Cx, u: Root<'_>, ans: Root<'_>, len: usize) -> RResult<()> {
    let ty = u.bind(cx).sexptype();
    let n = xlength(cx, u)?;
    match ty {
        INTSXP => {
            let v = read_int_vec(cx, u)?;
            let mut rval = cx.owned_mut::<Lgl>(ans)?;
            let slice = rval.as_mut_slice();
            for chunk in v[..n].chunks(len) {
                for (dst, &x) in slice.iter_mut().zip(chunk) {
                    if x == NA_INTEGER {
                        *dst = Lgl(0);
                    }
                }
            }
        }
        LGLSXP => {
            let v = read_lgl_vec(cx, u)?;
            let mut rval = cx.owned_mut::<Lgl>(ans)?;
            let slice = rval.as_mut_slice();
            for chunk in v[..n].chunks(len) {
                for (dst, &x) in slice.iter_mut().zip(chunk) {
                    if x == NA_INTEGER {
                        *dst = Lgl(0);
                    }
                }
            }
        }
        REALSXP => {
            let v = read_real_vec(cx, u)?;
            let mut rval = cx.owned_mut::<Lgl>(ans)?;
            let slice = rval.as_mut_slice();
            for chunk in v[..n].chunks(len) {
                for (dst, &x) in slice.iter_mut().zip(chunk) {
                    if x.is_nan() {
                        *dst = Lgl(0);
                    }
                }
            }
        }
        CPLXSXP => {
            let v = read_cplx_vec(cx, u)?;
            let mut rval = cx.owned_mut::<Lgl>(ans)?;
            let slice = rval.as_mut_slice();
            for chunk in v[..n].chunks(len) {
                for (dst, &(r, im)) in slice.iter_mut().zip(chunk) {
                    if r.is_nan() || im.is_nan() {
                        *dst = Lgl(0);
                    }
                }
            }
        }
        STRSXP => {
            let na_sexp = cx.na_string().as_ref().sexp();
            let mut bad = Vec::new();
            for i in 0..n {
                if cx.altstring_elt(u, i)? == na_sexp {
                    bad.push(i % len);
                }
            }
            if !bad.is_empty() {
                let mut rval = cx.owned_mut::<Lgl>(ans)?;
                let slice = rval.as_mut_slice();
                for idx in bad {
                    slice[idx] = Lgl(0);
                }
            }
        }
        _ => unreachable!("leaf types validated before mark_incomplete_altrep"),
    }
    Ok(())
}

// R: stats/src/complete_cases.c:compcases
pub fn compcases(cx: &mut Cx, s: Scope<'_>, args: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let items = pairlist_to_vec(cx, s, args);
    // Skip the leading routine name in `.External`
    let items = if items.is_empty() { &items[..] } else { &items[1..] };

    let mut len: Option<usize> = None;
    let check_len = |len: &mut Option<usize>, candidate: usize, cx: &mut Cx| -> RResult<()> {
        match *len {
            None => {
                *len = Some(candidate);
                Ok(())
            }
            Some(l) if l == candidate => Ok(()),
            Some(_) => Err(cx.error("not all arguments have the same length")),
        }
    };

    let mut leaves: Vec<Root<'_>> = Vec::with_capacity(items.len());
    for &item in items {
        let ty = item.bind(cx).sexptype();
        if ty == NILSXP || ty == LISTSXP {
            for t in pairlist_to_vec(cx, s, item) {
                if is_matrix(cx, t)? {
                    let nr = nrows(cx, t)?;
                    check_len(&mut len, nr, cx)?;
                } else if is_vector(cx, t) {
                    check_len(&mut len, xlength(cx, t)?, cx)?;
                } else {
                    return Err(cx.error(&format!("invalid 'type' ({}) of argument", type_name(t.bind(cx).sexptype()))));
                }
                leaves.push(t);
            }
        } else if ty == VECSXP {
            let nt = xlength(cx, item)?;
            if nt > 0 {
                for it in 0..nt {
                    let elt = if item.bind(cx).is_altrep() {
                        s.capture(cx, |cx, o| cx.altlist_elt(item, it, o))?
                    } else {
                        let lv = item.bind(cx).as_vector::<Ref<'_>>().unwrap();
                        s.root(cx, lv.get(it))
                    };
                    if is_matrix(cx, elt)? {
                        let nr = nrows(cx, elt)?;
                        check_len(&mut len, nr, cx)?;
                    } else if is_vector(cx, elt) {
                        check_len(&mut len, xlength(cx, elt)?, cx)?;
                    } else {
                        return Err(cx.error("invalid 'type' (unknown) of argument"));
                    }
                    leaves.push(elt);
                }
            } else if let Some(rn) = get_attrib(cx, s, item, b"row.names")? {
                if len.is_none() {
                    len = Some(xlength(cx, rn)?);
                } else {
                    // R: else if (len != INTEGER(u)[0]) goto bad;
                    let candidate = if rn.bind(cx).sexptype() == INTSXP && xlength(cx, rn)? > 0 {
                        read_int_vec(cx, rn)?[0] as usize
                    } else {
                        xlength(cx, rn)?
                    };
                    check_len(&mut len, candidate, cx)?;
                }
            }
        } else if is_matrix(cx, item)? {
            let nr = nrows(cx, item)?;
            check_len(&mut len, nr, cx)?;
            leaves.push(item);
        } else if is_vector(cx, item) {
            check_len(&mut len, xlength(cx, item)?, cx)?;
            leaves.push(item);
        } else {
            return Err(cx.error(&format!("invalid 'type' ({}) of argument", type_name(ty))));
        }
    }

    let Some(len) = len else {
        return Err(cx.error("no input has determined the number of cases"));
    };

    if len > 0 {
        for &u in &leaves {
            let ty = u.bind(cx).sexptype();
            if !matches!(ty, INTSXP | LGLSXP | REALSXP | CPLXSXP | STRSXP) {
                return Err(cx.error(&format!("invalid 'type' ({}) of argument", type_name(ty))));
            }
        }
    }

    let out = s.out(cx);
    let ans = out.root();
    let mut has_pkg_altrep = false;
    {
        let mut r = cx.alloc_rooted::<Lgl>(len)?;
        let rcx = r.cx();
        let rval = r.as_mut_slice();
        rval.fill(Lgl(1));
        if len > 0 {
            for &u in &leaves {
                if mark_incomplete_borrowed(rcx, u, rval) {
                    has_pkg_altrep = true;
                }
            }
        }
        out.set(rcx, r.finish());
    }
    if has_pkg_altrep {
        for &u in &leaves {
            if matches!(u.bind(cx).view(), View::Alt(_)) {
                mark_incomplete_altrep(cx, u, ans, len)?;
            }
        }
    }
    Ok(sexp(cx, ans))
}
