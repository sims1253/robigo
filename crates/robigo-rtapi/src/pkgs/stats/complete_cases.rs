//! Pure-Rust port of GNU R 4.6.2's `stats/src/complete_cases.c`:
//! `compcases` (`.External(C_compcases, ...)`).

use super::common::*;
use robigo_heap::NA_INTEGER;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, RResult, Ref, Root, Scope, Sexp};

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

#[cold]
fn mark_incomplete(cx: &mut Cx, u: Root<'_>, rval: &mut [i32]) -> RResult<()> {
    let len = rval.len();
    if len == 0 {
        return Ok(());
    }
    let ty = u.bind(cx).sexptype();
    let n = xlength(cx, u)?;
    match ty {
        INTSXP => {
            let v = read_int_vec(cx, u)?;
            for (i, &x) in v.iter().enumerate().take(n) {
                if x == NA_INTEGER {
                    rval[i % len] = 0;
                }
            }
        }
        LGLSXP => {
            let v = read_lgl_vec(cx, u)?;
            for (i, &x) in v.iter().enumerate().take(n) {
                if x == NA_INTEGER {
                    rval[i % len] = 0;
                }
            }
        }
        REALSXP => {
            let v = read_real_vec(cx, u)?;
            for (i, &x) in v.iter().enumerate().take(n) {
                if x.is_nan() {
                    rval[i % len] = 0;
                }
            }
        }
        CPLXSXP => {
            let v = read_cplx_vec(cx, u)?;
            for (i, &(r, im)) in v.iter().enumerate().take(n) {
                if r.is_nan() || im.is_nan() {
                    rval[i % len] = 0;
                }
            }
        }
        STRSXP => {
            let na_sexp = cx.na_string().as_ref().sexp();
            if u.bind(cx).is_altrep() {
                for i in 0..n {
                    if cx.altstring_elt(u, i)? == na_sexp {
                        rval[i % len] = 0;
                    }
                }
            } else {
                let na_str = cx.na_string();
                let v = u.bind(cx).as_vector::<Char<'_>>().unwrap();
                for i in 0..n {
                    if v.get(i) == na_str {
                        rval[i % len] = 0;
                    }
                }
            }
        }
        _ => {
            return Err(cx.error(&format!("invalid 'type' ({}) of argument", type_name(ty))));
        }
    }
    Ok(())
}

/// `.External(C_compcases, ...)`
// R: stats/src/complete_cases.c:compcases
#[cold]
pub(super) fn compcases(cx: &mut Cx, s: Scope<'_>, args: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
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
            }
        } else if ty == VECSXP {
            let nt = xlength(cx, item)?;
            if nt > 0 {
                for it in 0..nt {
                    let elt = if item.bind(cx).is_altrep() {
                        let raw = cx.altlist_elt(item, it)?;
                        // SAFETY: `altlist_elt` returns a live SEXP of this isolate.
                        s.root(cx, unsafe { Ref::from_sexp(raw, cx) })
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
        } else if is_vector(cx, item) {
            check_len(&mut len, xlength(cx, item)?, cx)?;
        } else {
            return Err(cx.error(&format!("invalid 'type' ({}) of argument", type_name(ty))));
        }
    }

    let Some(len) = len else {
        return Err(cx.error("no input has determined the number of cases"));
    };

    let mut rval = vec![1i32; len];
    for &item in items {
        let ty = item.bind(cx).sexptype();
        if ty == NILSXP || ty == LISTSXP {
            for t in pairlist_to_vec(cx, s, item) {
                mark_incomplete(cx, t, &mut rval)?;
            }
        }
        if ty == VECSXP {
            let nt = xlength(cx, item)?;
            for it in 0..nt {
                let elt = if item.bind(cx).is_altrep() {
                    let raw = cx.altlist_elt(item, it)?;
                    // SAFETY: `altlist_elt` returns a live SEXP of this isolate.
                    s.root(cx, unsafe { Ref::from_sexp(raw, cx) })
                } else {
                    let lv = item.bind(cx).as_vector::<Ref<'_>>().unwrap();
                    s.root(cx, lv.get(it))
                };
                mark_incomplete(cx, elt, &mut rval)?;
            }
        } else if ty != NILSXP && ty != LISTSXP {
            mark_incomplete(cx, item, &mut rval)?;
        }
    }

    let ans = alloc_lgl(cx, s, len)?;
    write_lgl_vec(cx, ans, &rval);
    Ok(sexp(cx, ans))
}
