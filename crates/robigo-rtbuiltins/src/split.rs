//! split.c: `.Internal(split(x, f))` (`do_split`, with split-incl.c's two
//! passes): each level's elements of `x` in order (the factor recycled),
//! their names with them, each piece of `x`'s type carrying `x`'s `levels`
//! attribute, the list named by the factor's levels.
use crate::util::not_yet;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Lgl, Out, RResult, Rcomplex, Ref, Root, Scope};

const NA_INTEGER: i32 = i32::MIN;

fn pick<'g>(cx: &'g Cx, x: Ref<'g>, idx: &[usize]) -> Result<Option<Ref<'g>>, robigo_rtcore::NeedGc> {
    macro_rules! plain {
        ($ty:ty) => {{
            let xs = x.as_vector::<$ty>().unwrap().as_slice().unwrap();
            Some(cx.alloc_with::<$ty>(idx.len(), |k| xs[idx[k]])?.finish().into())
        }};
    }
    Ok(match x.sexptype() {
        LGLSXP => plain!(Lgl),
        INTSXP => plain!(i32),
        REALSXP => plain!(f64),
        CPLXSXP => plain!(Rcomplex),
        RAWSXP => plain!(u8),
        STRSXP => {
            let xs = x.as_vector::<Char<'_>>().unwrap();
            let mut r = cx.alloc_vector::<Char<'_>>(idx.len())?;
            for (k, &i) in idx.iter().enumerate() {
                r.set(k, xs.get(i));
            }
            Some(r.finish().into())
        }
        VECSXP => {
            let xs = x.as_vector::<Ref<'_>>().unwrap();
            let mut r = cx.alloc_vector::<Ref<'_>>(idx.len())?;
            for (k, &i) in idx.iter().enumerate() {
                r.set(k, xs.get(i));
            }
            Some(r.finish().into())
        }
        _ => None,
    })
}

// R: split.c:do_split, split-incl.c
pub fn do_split(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("split", true).check_arity(cx, call, args)?;
    let (x, f) = (args.root(0), args.root(1));
    if !crate::attrib::is_vector(x.bind(cx)) {
        return Err(cx.error("first argument must be a vector"));
    }
    let fv = f.bind(cx);
    if !(fv.sexptype() == INTSXP && crate::attrib::inherits(fv, b"factor")) {
        return Err(cx.error("second argument must be a factor"));
    }
    if x.bind(cx).needs_rooted_altrep() || fv.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "split() of a package ALTREP vector"));
    }
    cx.scope(|cx, s| split(cx, s, x, f, out))
}

fn split<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, f: Root<'_>, out: Out<'_>) -> RResult<()> {
    // (a compact sequence, as split.default makes with seq_along, read as
    // its elements)
    cx.materialize(x)?;
    cx.materialize(f)?;
    // nlevels(f): length(getAttrib(f, R_LevelsSymbol))
    let levels = crate::attrib::get_value(f.bind(cx), b"levels");
    let nlevs = levels.map_or(0, |l| crate::coerce::xlength(l));
    let nfac = crate::coerce::xlength(f.bind(cx));
    let nobs = crate::coerce::xlength(x.bind(cx));
    if nfac == 0 && nobs > 0 {
        return Err(cx.error("group length is 0 but data length > 0"));
    }
    if nfac > 0 && !nobs.is_multiple_of(nfac) {
        cx.warning("data length is not a multiple of split variable")?;
    }
    // R: split-incl.c. Count into a flat index, then scatter backwards
    // so the end offsets become starts while preserving input order.
    let mut offsets = vec![0usize; nlevs + 1];
    let fs = f.bind(cx).as_vector::<i32>().unwrap().as_slice().unwrap();
    if nfac == nobs {
        for &j in fs {
            if j != NA_INTEGER {
                if j < 1 || j as usize > nlevs {
                    return Err(cx.error("factor has bad level"));
                }
                offsets[j as usize - 1] += 1;
            }
        }
    } else if nobs > 0 {
        let mut k = 0;
        for _ in 0..nobs {
            let j = fs[k];
            k += 1;
            if k == nfac {
                k = 0;
            }
            if j != NA_INTEGER {
                if j < 1 || j as usize > nlevs {
                    return Err(cx.error("factor has bad level"));
                }
                offsets[j as usize - 1] += 1;
            }
        }
    }
    let mut total = 0;
    for end in &mut offsets {
        total += *end;
        *end = total;
    }
    let mut idx = vec![0usize; total];
    if nfac == nobs {
        for (i, &j) in fs.iter().enumerate().rev() {
            if j != NA_INTEGER {
                let start = &mut offsets[j as usize - 1];
                *start -= 1;
                idx[*start] = i;
            }
        }
    } else if nobs > 0 {
        let mut k = nobs % nfac;
        for i in (0..nobs).rev() {
            k = if k == 0 { nfac - 1 } else { k - 1 };
            let j = fs[k];
            if j != NA_INTEGER {
                let start = &mut offsets[j as usize - 1];
                *start -= 1;
                idx[*start] = i;
            }
        }
    }
    // the second pass's copy, for a type its switch takes; another type is
    // an error once an element would be copied
    let t = x.bind(cx).sexptype();
    let takes = matches!(t, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | VECSXP | RAWSXP);
    if !takes && !idx.is_empty() {
        let msg = format!("unimplemented type '{}' in 'split'\n", crate::util::type2char(t));
        return Err(cx.error(&msg));
    }
    let x_levels = crate::attrib::get_value(x.bind(cx), b"levels").map(|l| s.root(cx, l));
    // getAttrib(x, R_NamesSymbol): a one-dimensional array's dimnames[[1]]
    let names = crate::attrib::names(x.bind(cx)).map(|n| s.root(cx, n));
    // the second pass's STRING_ELT(nm, i), at the first element it copies:
    // its checks (names<-, dimnames<- and setAttrib make names character of
    // x's length; a raw attribute write need not)
    // R: memory.c:STRING_ELT
    if let Some(nm) = names
        && !idx.is_empty()
    {
        let nmv = nm.bind(cx);
        if nmv.sexptype() != STRSXP {
            let msg = format!(
                "STRING_ELT() can only be applied to a 'character vector', not a '{}'",
                crate::util::type_to_char(nmv)
            );
            return Err(cx.error(&msg));
        }
        let len = crate::coerce::xlength(nmv);
        if let Some(i) = idx.iter().copied().filter(|&i| i >= len).min() {
            return Err(cx.error(&format!("attempt access index {i}/{len} in STRING_ELT")));
        }
    }
    // Fill each fresh piece in one pass. fill_list roots the result
    // across collections and retries only the unfinished group.
    let vec = s.capture(cx, |cx, o| {
        cx.fill_list(o, robigo_rtcore::ListKind::List, nlevs, |cx, fill| {
            let xv = x.bind(cx);
            for j in fill.start()..nlevs {
                let ix = &idx[offsets[j]..offsets[j + 1]];
                let piece = pick(cx, xv, ix).and_then(|v| match v {
                    Some(v) => Ok(v),
                    None if t == EXPRSXP => Ok(cx.alloc_expression(0)?.finish().into()),
                    None => Ok(cx.alloc_vector::<Ref<'_>>(0)?.finish().into()),
                });
                if fill.put(j, piece)? {
                    break;
                }
            }
            Ok(Ok(()))
        })
    })?;
    if x_levels.is_some() || names.is_some() {
        for j in 0..nlevs {
            cx.scope(|cx, group| {
                let piece = group.root(cx, vec.bind(cx).as_vector::<Ref<'_>>().unwrap().get(j));
                if let Some(l) = x_levels {
                    crate::attrib::set::set_attrib(cx, piece, b"levels", l)?;
                }
                if let Some(nm) = names {
                    let ix = &idx[offsets[j]..offsets[j + 1]];
                    let nmj = group.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let src = nm.bind(cx).as_vector::<Char<'_>>().expect("robigo: checked: character names");
                            let mut r = cx.alloc_vector::<Char<'_>>(ix.len())?;
                            for (k, &i) in ix.iter().enumerate() {
                                r.set(k, src.get(i));
                            }
                            Ok(r.finish().into())
                        })
                    })?;
                    crate::attrib::set::set_attrib(cx, piece, b"names", nmj)?;
                }
                Ok(())
            })?;
        }
    }
    // setAttrib(vec, R_NamesSymbol, getAttrib(f, R_LevelsSymbol))
    if let Some(l) = crate::attrib::get_value(f.bind(cx), b"levels") {
        let l = s.root(cx, l);
        crate::attrib::set::set_attrib(cx, vec, b"names", l)?;
    }
    out.set(cx, vec.bind(cx));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{Encoding, OwnedIsolate};

    /// Names that are not character (a raw attribute write: R code's
    /// `names<-`, `dimnames<-` and the C API's setAttrib all coerce) are
    /// STRING_ELT's error, as in GNU R, not a panic.
    #[test]
    fn non_character_names_are_string_elts_error() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let x = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1i32, 2])?.finish().into()))).unwrap();
            let bad = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[7i32, 8])?.finish().into()))).unwrap();
            let nm = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"names")?.into()))).unwrap();
            cx.install_attrib(x, nm, bad).unwrap();
            let f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1i32, 1])?.finish().into()))).unwrap();
            let lv = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"a", Encoding::Native))).unwrap();
            let cl = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"factor", Encoding::Native))).unwrap();
            crate::attrib::set::set_attrib(cx, f, b"levels", lv).unwrap();
            crate::attrib::set::set_attrib(cx, f, b"class", cl).unwrap();
            let nil = s.root(cx, cx.nil());
            let args = s.args(cx, &[x.bind(cx), f.bind(cx)], None);
            let out = s.out(cx);
            let e = do_split(cx, nil, args, nil, out).unwrap_err();
            let (msg, _, _) = cx.exit_objects(&e);
            let text = msg.as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec();
            assert_eq!(
                String::from_utf8(text).unwrap(),
                "STRING_ELT() can only be applied to a 'character vector', not a 'integer'"
            );
            cx.resolve_exit(e, None);
        });
    }
}
