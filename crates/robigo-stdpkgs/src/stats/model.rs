use super::common::*;
use robigo_heap::{NA_INTEGER, NA_LOGICAL, NA_REAL};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Lgl, RResult, Ref, Root, Scope, Sexp, View};
use std::collections::HashSet;

#[cold]
fn inherits_str(cx: &mut Cx, x: Root<'_>, what: &[u8]) -> RResult<bool> {
    if !x.bind(cx).is_object() {
        return Ok(false);
    }
    cx.scope(|cx, s| {
        let Some(cl) = get_attrib(cx, s, x, b"class")? else {
            return Ok(false);
        };
        if let Some(cv) = cl.bind(cx).as_vector::<Char<'_>>() {
            for i in 0..cv.len() {
                if cv.get(i).bytes() == what {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    })
}

#[cold]
fn is_unordered_int(cx: &mut Cx, x: Root<'_>) -> RResult<bool> {
    Ok(x.bind(cx).sexptype() == INTSXP && inherits_str(cx, x, b"factor")? && !inherits_str(cx, x, b"ordered")?)
}

#[cold]
fn is_ordered_int(cx: &mut Cx, x: Root<'_>) -> RResult<bool> {
    Ok(x.bind(cx).sexptype() == INTSXP && inherits_str(cx, x, b"factor")? && inherits_str(cx, x, b"ordered")?)
}

#[cold]
fn is_factor(cx: &mut Cx, x: Root<'_>) -> RResult<bool> {
    Ok(x.bind(cx).sexptype() == INTSXP && inherits_str(cx, x, b"factor")?)
}

#[cold]
fn is_data_frame(cx: &mut Cx, x: Root<'_>) -> RResult<bool> {
    inherits_str(cx, x, b"data.frame")
}

#[cold]
fn nlevels(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    cx.scope(|cx, s| {
        let Some(lev) = get_attrib(cx, s, x, b"levels")? else {
            return Ok(0);
        };
        if lev.bind(cx).sexptype() == STRSXP { Ok(xlength(cx, lev)? as i32) } else { Ok(0) }
    })
}

#[cold]
fn type_name_model(ty: u8) -> &'static str {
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
        VECSXP => "list",
        EXPRSXP => "expression",
        RAWSXP => "raw",
        OBJSXP => "object",
        _ => "unknown",
    }
}

#[cold]
fn translate_elt(cx: &mut Cx, x: Root<'_>, idx: usize) -> RResult<Vec<u8>> {
    cx.scope(|cx, s| {
        let ch = get_str_char(cx, s, x, idx)?;
        let res = robigo_rtbuiltins::text::to_native(
            robigo_rtbuiltins::coerce::text(ch.bind(cx).as_char().unwrap()),
            cx.locale(),
        )
        .map(|b| b.into_owned())
        .map_err(|m| m.to_string());
        res.map_err(|m| cx.error(&m))
    })
}

#[cold]
fn dup<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    cx.duplicate(x, o)?;
    Ok(r)
}

#[cold]
fn shallow_dup<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    cx.shallow_duplicate(x, o)?;
    Ok(r)
}

#[cold]
fn eval_in<'s>(cx: &mut Cx, s: Scope<'s>, expr: Root<'_>, env: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    cx.eval(expr, env, o)?;
    Ok(r)
}

#[inline]
fn car<'s>(cx: &Cx, s: Scope<'s>, x: Root<'_>) -> Root<'s> {
    s.root(cx, node_car(cx, x.bind(cx)))
}

#[inline]
fn cdr<'s>(cx: &Cx, s: Scope<'s>, x: Root<'_>) -> Root<'s> {
    s.root(cx, node_cdr(cx, x.bind(cx)))
}

#[inline]
fn cadr<'s>(cx: &Cx, s: Scope<'s>, x: Root<'_>) -> Root<'s> {
    s.root(cx, node_car(cx, node_cdr(cx, x.bind(cx))))
}

#[inline]
fn caddr<'s>(cx: &Cx, s: Scope<'s>, x: Root<'_>) -> Root<'s> {
    s.root(cx, node_car(cx, node_cdr(cx, node_cdr(cx, x.bind(cx)))))
}

#[inline]
fn same(cx: &Cx, a: Root<'_>, b: Root<'_>) -> bool {
    a.bind(cx).sexp() == b.bind(cx).sexp()
}

// R: stats/src/model.c:modelframe
#[cold]
pub fn modelframe(
    cx: &mut Cx,
    s: Scope<'_>,
    _call: Root<'_>,
    _op: Root<'_>,
    args: Root<'_>,
    rho: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let items = pairlist_to_vec(cx, s, args);
    let args = if items.is_empty() { &items[..] } else { &items[1..] };

    let terms = args[0];
    let row_names = args[1];
    let variables = args[2];
    let varnames = args[3];
    let dots = args[4];
    let dotnames = args[5];
    let subset = args[6];
    let na_action = args[7];

    if variables.bind(cx).sexptype() != VECSXP {
        return Err(cx.error("invalid variables"));
    }
    if varnames.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid variable names"));
    }
    let nvars = xlength(cx, variables)?;
    if nvars != xlength(cx, varnames)? {
        return Err(cx.error("number of variables != number of variable names"));
    }

    if dots.bind(cx).sexptype() != VECSXP {
        return Err(cx.error("invalid extra variables"));
    }
    let ndots = xlength(cx, dots)?;
    if ndots != xlength(cx, dotnames)? {
        return Err(cx.error("number of variables != number of variable names"));
    }
    if ndots > 0 && dotnames.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid extra variable names"));
    }

    let mut nactualdots = 0usize;
    for i in 0..ndots {
        let is_nil = {
            let dv = dots.bind(cx).as_vector::<Ref<'_>>().unwrap();
            dv.get(i).sexptype() == NILSXP
        };
        if !is_nil {
            nactualdots += 1;
        }
    }

    let mut data = alloc_list(cx, s, nvars + nactualdots)?;
    let names = alloc_str(cx, s, nvars + nactualdots)?;

    for i in 0..nvars {
        let v = {
            let vv = variables.bind(cx).as_vector::<Ref<'_>>().unwrap();
            s.root(cx, vv.get(i))
        };
        let nm = get_str_char(cx, s, varnames, i)?;
        set_vec_elt(cx, data, i, v)?;
        set_str_char(cx, names, i, nm)?;
    }
    let mut j = 0usize;
    for i in 0..ndots {
        let v = {
            let dv = dots.bind(cx).as_vector::<Ref<'_>>().unwrap();
            s.root(cx, dv.get(i))
        };
        if v.bind(cx).sexptype() == NILSXP {
            continue;
        }
        let ss = translate_elt(cx, dotnames, i)?;
        if ss.len() + 3 > 256 {
            let s_str = String::from_utf8_lossy(&ss);
            return Err(cx.error(&format!("overlong names in '{s_str}'")));
        }
        let mut buf = Vec::with_capacity(ss.len() + 2);
        buf.push(b'(');
        buf.extend_from_slice(&ss);
        buf.push(b')');
        set_vec_elt(cx, data, nvars + j, v)?;
        set_str_elt(cx, names, nvars + j, &buf)?;
        j += 1;
    }
    set_attrib(cx, data, b"names", names)?;

    let nc = xlength(cx, data)?;
    let mut nr = 0usize;
    if nc > 0 {
        for i in 0..nc {
            let col = {
                let dv = data.bind(cx).as_vector::<Ref<'_>>().unwrap();
                s.root(cx, dv.get(i))
            };
            let ty = col.bind(cx).sexptype();
            if !matches!(ty, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP) {
                let nm = translate_elt(cx, names, i)?;
                return Err(cx.error(&format!(
                    "invalid type ({}) for variable '{}'",
                    type_name_model(ty),
                    String::from_utf8_lossy(&nm)
                )));
            }
            let first_col = {
                let dv = data.bind(cx).as_vector::<Ref<'_>>().unwrap();
                s.root(cx, dv.get(0))
            };
            nr = nrows(cx, first_col)?;
            if nrows(cx, col)? != nr {
                let nm = translate_elt(cx, names, i)?;
                return Err(
                    cx.error(&format!("variable lengths differ (found for '{}')", String::from_utf8_lossy(&nm)))
                );
            }
        }
    } else {
        nr = xlength(cx, row_names)?;
    }

    let df_cls = scalar_str(cx, s, b"data.frame")?;
    set_attrib(cx, data, b"class", df_cls)?;
    if row_names.bind(cx).sexptype() != NILSXP && xlength(cx, row_names)? == nr {
        set_attrib(cx, data, b"row.names", row_names)?;
    } else {
        let rn = if nr > 0 { alloc_int_copy(cx, s, &[NA_INTEGER, nr as i32])? } else { alloc_int(cx, s, 0)? };
        set_attrib(cx, data, b"row.names", rn)?;
    }

    if subset.bind(cx).sexptype() != NILSXP {
        let sub_fn = install(cx, s, b"[.data.frame")?;
        let missing = s.root(cx, cx.missing_arg());
        let false_s = scalar_lgl(cx, s, 0)?;
        let call = make_call(cx, s, sub_fn, &[data, subset, missing, false_s])?;
        data = eval_in(cx, s, call, rho)?;
    }

    let ans = if na_action.bind(cx).sexptype() != NILSXP {
        set_attrib(cx, data, b"terms", terms)?;
        let na_fn = if na_action.bind(cx).sexptype() == STRSXP && xlength(cx, na_action)? > 0 {
            let b = translate_elt(cx, na_action, 0)?;
            install(cx, s, &b)?
        } else {
            na_action
        };
        let call = make_call(cx, s, na_fn, &[data])?;
        let mut res = eval_in(cx, s, call, rho)?;
        res = shallow_dup(cx, s, res)?;
        if res.bind(cx).sexptype() != VECSXP || xlength(cx, res)? != xlength(cx, data)? {
            return Err(cx.error("invalid result from na.action"));
        }
        let n_res = xlength(cx, res)?;
        for i in (0..n_res).rev() {
            let d_elt = {
                let dv = data.bind(cx).as_vector::<Ref<'_>>().unwrap();
                s.root(cx, dv.get(i))
            };
            let a_elt = {
                let av = res.bind(cx).as_vector::<Ref<'_>>().unwrap();
                s.root(cx, av.get(i))
            };
            if !same(cx, d_elt, a_elt) {
                let a_dup = shallow_dup(cx, s, a_elt)?;
                set_vec_elt(cx, res, i, a_dup)?;
                crate::util::copy_most_attrib(cx, s, d_elt, a_dup, true)?;
            }
        }
        res
    } else {
        data
    };

    Ok(sexp(cx, ans))
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn firstfactor_slice<T: Copy>(
    x: &mut [f64],
    x_off: usize,
    nrx: usize,
    c: &[f64],
    nrc: usize,
    ncc: usize,
    v: &[T],
    adj: i32,
    as_i32: impl Fn(T) -> i32,
) {
    if nrx == 0 || ncc == 0 {
        return;
    }
    let v = &v[..nrx];
    for j in 0..ncc {
        let xcol = &mut x[x_off + j * nrx..x_off + (j + 1) * nrx];
        let ccol = &c[j * nrc..(j + 1) * nrc];
        for (dst, &vt) in xcol.iter_mut().zip(v) {
            let vi = as_i32(vt);
            *dst = if vi == NA_INTEGER { NA_REAL } else { ccol[(vi - 1 + adj) as usize] };
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn addfactor_slice<T: Copy>(
    x: &mut [f64],
    x_off: usize,
    nrx: usize,
    ncx: usize,
    c: &[f64],
    nrc: usize,
    ncc: usize,
    v: &[T],
    adj: i32,
    as_i32: impl Fn(T) -> i32,
) {
    if nrx == 0 || ncx == 0 || ncc == 0 {
        return;
    }
    let v = &v[..nrx];
    let block = ncx * nrx;
    let base = &mut x[x_off..x_off + ncc * block];
    for k in (1..ncc).rev() {
        let (src_block, rest) = base.split_at_mut(k * block);
        let dst_block = &mut rest[..block];
        let ccol = &c[k * nrc..(k + 1) * nrc];
        for j in 0..ncx {
            let src = &src_block[j * nrx..(j + 1) * nrx];
            let dst = &mut dst_block[j * nrx..(j + 1) * nrx];
            for ((d, &s), &vt) in dst.iter_mut().zip(src).zip(v) {
                let vi = as_i32(vt);
                *d = if vi == NA_INTEGER { NA_REAL } else { ccol[(vi - 1 + adj) as usize] * s };
            }
        }
    }
    let ccol = &c[..nrc];
    for j in 0..ncx {
        let dst = &mut base[j * nrx..(j + 1) * nrx];
        for (d, &vt) in dst.iter_mut().zip(v) {
            let vi = as_i32(vt);
            *d = if vi == NA_INTEGER { NA_REAL } else { ccol[(vi - 1 + adj) as usize] * *d };
        }
    }
}

fn firstvar(x: &mut [f64], x_off: usize, nrx: usize, c: &[f64], nrc: usize, ncc: usize) {
    if nrx == 0 || ncc == 0 {
        return;
    }
    if nrx == nrc {
        x[x_off..x_off + ncc * nrx].copy_from_slice(&c[..ncc * nrx]);
        return;
    }
    for j in 0..ncc {
        let xj = x_off + j * nrx;
        let cj = j * nrc;
        x[xj..(xj + nrx)].copy_from_slice(&c[cj..(cj + nrx)]);
    }
}

fn addvar(x: &mut [f64], x_off: usize, nrx: usize, ncx: usize, c: &[f64], nrc: usize, ncc: usize) {
    if nrx == 0 || ncx == 0 || ncc == 0 {
        return;
    }
    let block = ncx * nrx;
    let base = &mut x[x_off..x_off + ncc * block];
    for k in (1..ncc).rev() {
        let (src_block, rest) = base.split_at_mut(k * block);
        let dst_block = &mut rest[..block];
        let ccol = &c[k * nrc..k * nrc + nrx];
        for j in 0..ncx {
            let src = &src_block[j * nrx..(j + 1) * nrx];
            let dst = &mut dst_block[j * nrx..(j + 1) * nrx];
            for ((d, &s), &ci) in dst.iter_mut().zip(src).zip(ccol) {
                *d = ci * s;
            }
        }
    }
    let ccol = &c[..nrx];
    for j in 0..ncx {
        let dst = &mut base[j * nrx..(j + 1) * nrx];
        for (d, &ci) in dst.iter_mut().zip(ccol) {
            *d *= ci;
        }
    }
}

#[cold]
fn column_names<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>) -> RResult<Option<Root<'s>>> {
    let Some(dn) = get_attrib(cx, s, x, b"dimnames")? else {
        return Ok(None);
    };
    if xlength(cx, dn)? < 2 {
        return Ok(None);
    }
    let lv = dn.bind(cx).as_vector::<Ref<'_>>().unwrap();
    let c = lv.get(1);
    if c.sexptype() == NILSXP { Ok(None) } else { Ok(Some(s.root(cx, c))) }
}

const BUFSIZE: usize = 4096;

#[cold]
fn append_trunc(cx: &mut Cx, buf: &mut Vec<u8>, s: &[u8]) -> RResult<()> {
    if buf.len() + s.len() < BUFSIZE {
        buf.extend_from_slice(s);
    } else {
        cx.warning("term names will be truncated")?;
    }
    Ok(())
}

// R: stats/src/model.c:modelmatrix
pub fn modelmatrix(
    cx: &mut Cx,
    s: Scope<'_>,
    _call: Root<'_>,
    _op: Root<'_>,
    args: Root<'_>,
    rho: Root<'_>,
) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let items = pairlist_to_vec(cx, s, args);
    let args = if items.is_empty() { &items[..] } else { &items[1..] };

    let terms = args[0];
    let vars = args[1];

    let intrcept_raw = match get_attrib(cx, s, terms, b"intercept")? {
        Some(v) => as_logical(cx, v)?,
        None => 0,
    };
    let intrcept = if intrcept_raw == NA_INTEGER { 0 } else { intrcept_raw };

    let risponse_raw = match get_attrib(cx, s, terms, b"response")? {
        Some(v) => as_logical(cx, v)?,
        None => 0,
    };
    let risponse = if risponse_raw == NA_INTEGER { 0 } else { risponse_raw } as usize;

    let factors_attr = get_attrib(cx, s, terms, b"factors")?.unwrap_or_else(|| s.root(cx, cx.nil()));
    let factors = dup(cx, s, factors_attr)?;
    let (n_var, nterms) = if xlength(cx, factors)? == 0 {
        (1usize, 0usize)
    } else if factors.bind(cx).sexptype() == INTSXP && is_matrix(cx, factors)? {
        (nrows(cx, factors)?, ncols(cx, factors)?)
    } else {
        return Err(cx.error("invalid 'terms' argument"));
    };

    let mut factors_vec = read_int_vec(cx, factors)?;

    let vnames = if xlength(cx, factors)? > 0 {
        let dn = get_attrib(cx, s, factors, b"dimnames")?;
        let vn = dn.and_then(|d| {
            let lv = d.bind(cx).as_vector::<Ref<'_>>()?;
            if lv.is_empty() { None } else { Some(s.root(cx, lv.get(0))) }
        });
        let Some(vn) = vn else {
            return Err(cx.error("invalid 'terms' argument"));
        };
        if (n_var as i32 - intrcept) > 0 && vn.bind(cx).sexptype() != STRSXP {
            return Err(cx.error("invalid 'terms' argument"));
        }
        Some(vn)
    } else {
        None
    };

    if vars.bind(cx).sexptype() != VECSXP || xlength(cx, vars)? < n_var {
        return Err(cx.error("invalid model frame"));
    }
    if xlength(cx, vars)? == 0 {
        return Err(cx.error("do not know how many cases"));
    }

    let first_var = {
        let vv = vars.bind(cx).as_vector::<Ref<'_>>().unwrap();
        s.root(cx, vv.get(0))
    };
    let n = nrows(cx, first_var)?;
    let rnames = get_attrib(cx, s, vars, b"row.names")?.unwrap_or_else(|| s.root(cx, cx.nil()));

    let mut variable: Vec<Root<'_>> = Vec::with_capacity(n_var);
    let mut nlevs = vec![0i32; n_var];
    let mut columns = vec![0usize; n_var];

    for i in 0..n_var {
        let mut var_i = {
            let vv = vars.bind(cx).as_vector::<Ref<'_>>().unwrap();
            s.root(cx, vv.get(i))
        };
        if nrows(cx, var_i)? != n {
            return Err(cx.error(&format!("variable lengths differ (found for variable {i})")));
        }
        if is_ordered_int(cx, var_i)? || is_unordered_int(cx, var_i)? {
            let nl = nlevels(cx, var_i)?;
            if nl < 1 {
                return Err(cx.error(&format!("variable {} has no levels", i + 1)));
            }
            nlevs[i] = nl;
            columns[i] = ncols(cx, var_i)?;
        } else if var_i.bind(cx).sexptype() == LGLSXP {
            nlevs[i] = 2;
            columns[i] = ncols(cx, var_i)?;
        } else if is_numeric(cx, var_i) {
            if var_i.bind(cx).sexptype() != REALSXP {
                var_i = coerce_vec(cx, s, var_i, REALSXP)?;
            }
            nlevs[i] = 0;
            columns[i] = ncols(cx, var_i)?;
        } else {
            nlevs[i] = 0;
            columns[i] = ncols(cx, var_i)?;
        }
        variable.push(var_i);
    }

    if intrcept == 0 {
        'no_int: for j in 0..nterms {
            for i in risponse..n_var {
                if nlevs[i] > 1 && factors_vec[i + j * n_var] > 0 {
                    factors_vec[i + j * n_var] = 2;
                    break 'no_int;
                }
            }
        }
    }

    let contr_sym = install(cx, s, b"contrasts")?;
    let mut contr1: Vec<Option<Root<'_>>> = vec![None; n_var];
    let mut contr2: Vec<Option<Root<'_>>> = vec![None; n_var];
    for i in 0..n_var {
        if nlevs[i] != 0 {
            let mut k = 0u32;
            for j in 0..nterms {
                match factors_vec[i + j * n_var] {
                    1 => k |= 1,
                    2 => k |= 2,
                    _ => {}
                }
            }
            if (k & 1) != 0 {
                let t = scalar_lgl(cx, s, 1)?;
                let c = make_call(cx, s, contr_sym, &[variable[i], t])?;
                contr1[i] = Some(eval_in(cx, s, c, rho)?);
            }
            if (k & 2) != 0 {
                let f = scalar_lgl(cx, s, 0)?;
                let c = make_call(cx, s, contr_sym, &[variable[i], f])?;
                contr2[i] = Some(eval_in(cx, s, c, rho)?);
            }
        }
    }

    let mut rhs_response: Option<usize> = None;
    if risponse > 0 {
        for j in 0..nterms {
            if factors_vec[(risponse - 1) + j * n_var] != 0 {
                let mut k = 0usize;
                for i in 0..n_var {
                    if factors_vec[i + j * n_var] > 0 {
                        k += 1;
                    }
                }
                if k == 1 {
                    rhs_response = Some(j);
                    break;
                }
            }
        }
    }

    let mut count = vec![0usize; nterms];
    let mut dnc = if intrcept != 0 { 1.0f64 } else { 0.0f64 };
    for j in 0..nterms {
        if rhs_response == Some(j) {
            cx.warning("the response appeared on the right-hand side and was dropped")?;
            count[j] = 0;
            continue;
        }
        let mut dk = 1.0f64;
        for i in 0..n_var {
            let f = factors_vec[i + j * n_var];
            if f != 0 {
                if nlevs[i] != 0 {
                    match f {
                        1 => dk *= ncols(cx, contr1[i].unwrap())? as f64,
                        2 => dk *= ncols(cx, contr2[i].unwrap())? as f64,
                        _ => {}
                    }
                } else {
                    dk *= columns[i] as f64;
                }
            }
        }
        if dk > i32::MAX as f64 {
            return Err(cx.error(&format!("term {} would require {:.0} columns", j + 1, dk)));
        }
        count[j] = dk as usize;
        dnc += dk;
    }
    if dnc > i32::MAX as f64 {
        return Err(cx.error(&format!("matrix would require {:.0} columns", dnc)));
    }
    let nc = dnc as usize;

    let mut assign_v = Vec::with_capacity(nc);
    if intrcept != 0 {
        assign_v.push(0i32);
    }
    for j in 0..nterms {
        if count[j] == 0 {
            cx.warning(&format!("problem with term {} in model.matrix: no columns are assigned", j + 1))?;
        }
        for _ in 0..count[j] {
            assign_v.push((j + 1) as i32);
        }
    }

    let xnames = alloc_str(cx, s, nc)?;
    let mut k = 0usize;
    if intrcept != 0 {
        set_str_elt(cx, xnames, k, b"(Intercept)")?;
        k += 1;
    }
    for j in 0..nterms {
        if rhs_response == Some(j) {
            continue;
        }
        for kk in 0..count[j] {
            let mut first = true;
            let mut indx = kk;
            let mut buf = Vec::with_capacity(64);
            for i in 0..n_var {
                let mut ll = factors_vec[i + j * n_var];
                if ll != 0 {
                    let var_i = variable[i];
                    if !first {
                        buf.push(b':');
                    }
                    first = false;
                    if is_factor(cx, var_i)? || var_i.bind(cx).sexptype() == LGLSXP {
                        let cm = if ll == 1 { contr1[i].unwrap() } else { contr2[i].unwrap() };
                        let cn = column_names(cx, s, cm)?;
                        ll = ncols(cx, cm)? as i32;
                        let vnm = translate_elt(cx, vnames.unwrap(), i)?;
                        append_trunc(cx, &mut buf, &vnm)?;
                        let llu = ll as usize;
                        if let Some(cn) = cn {
                            let cnm = translate_elt(cx, cn, indx % llu)?;
                            append_trunc(cx, &mut buf, &cnm)?;
                        } else {
                            let num = format!("{}", (indx % llu) + 1);
                            if buf.len() + 10 < BUFSIZE {
                                buf.extend_from_slice(num.as_bytes());
                            } else {
                                cx.warning("term names will be truncated")?;
                            }
                        }
                    } else if var_i.bind(cx).sexptype() == CPLXSXP {
                        return Err(cx.error("complex variables are not currently allowed in model matrices"));
                    } else if is_numeric(cx, var_i) {
                        let cn = column_names(cx, s, var_i)?;
                        ll = ncols(cx, var_i)? as i32;
                        let vnm = translate_elt(cx, vnames.unwrap(), i)?;
                        append_trunc(cx, &mut buf, &vnm)?;
                        let llu = ll as usize;
                        if llu > 1 {
                            if let Some(cn) = cn {
                                let cnm = translate_elt(cx, cn, indx % llu)?;
                                append_trunc(cx, &mut buf, &cnm)?;
                            } else {
                                let num = format!("{}", (indx % llu) + 1);
                                if buf.len() + 10 < BUFSIZE {
                                    buf.extend_from_slice(num.as_bytes());
                                } else {
                                    cx.warning("term names will be truncated")?;
                                }
                            }
                        }
                    } else {
                        return Err(cx.error(&format!(
                            "variables of type '{}' are not allowed in model matrices",
                            type_name_model(var_i.bind(cx).sexptype())
                        )));
                    }
                    indx /= ll as usize;
                }
            }
            set_str_elt(cx, xnames, k, &buf)?;
            k += 1;
        }
    }

    // Pre-coerce contrast matrices and prepare fallbacks only for non-contiguous (ALTREP) columns.
    struct PreparedContr<'s> {
        root: Root<'s>,
        fb: Option<Vec<f64>>,
        nrc: usize,
        ncc: usize,
    }
    let mut prep_c1: Vec<Option<PreparedContr<'_>>> = (0..n_var).map(|_| None).collect();
    let mut prep_c2: Vec<Option<PreparedContr<'_>>> = (0..n_var).map(|_| None).collect();
    let mut var_real_fb: Vec<Option<Vec<f64>>> = vec![None; n_var];
    let mut var_int_fb: Vec<Option<Vec<i32>>> = vec![None; n_var];
    let mut var_is_lgl = vec![false; n_var];

    for k in 0..nterms {
        if rhs_response == Some(k) {
            continue;
        }
        for i in 0..n_var {
            if columns[i] == 0 {
                continue;
            }
            let fik = factors_vec[i + k * n_var];
            if fik == 0 {
                continue;
            }
            if nlevs[i] > 0 {
                if fik == 1 && prep_c1[i].is_none() {
                    let raw_c = contr1[i].unwrap();
                    let contrast =
                        if raw_c.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, raw_c, REALSXP)? } else { raw_c };
                    let fb = fallback_real_vec(cx, contrast)?;
                    let nrc = nrows(cx, contrast)?;
                    let ncc = ncols(cx, contrast)?;
                    prep_c1[i] = Some(PreparedContr { root: contrast, fb, nrc, ncc });
                } else if fik != 1 && prep_c2[i].is_none() {
                    let raw_c = contr2[i].unwrap();
                    let contrast =
                        if raw_c.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, raw_c, REALSXP)? } else { raw_c };
                    let fb = fallback_real_vec(cx, contrast)?;
                    let nrc = nrows(cx, contrast)?;
                    let ncc = ncols(cx, contrast)?;
                    prep_c2[i] = Some(PreparedContr { root: contrast, fb, nrc, ncc });
                }
                let var_i = variable[i];
                let is_lgl = var_i.bind(cx).sexptype() == LGLSXP;
                var_is_lgl[i] = is_lgl;
                if var_int_fb[i].is_none() {
                    if is_lgl {
                        if !matches!(var_i.bind(cx).view(), View::Lgl(v) if v.dataptr_or_null().is_some()) {
                            var_int_fb[i] = Some(read_lgl_vec(cx, var_i)?);
                        }
                    } else if !matches!(var_i.bind(cx).view(), View::Int(v) if v.dataptr_or_null().is_some()) {
                        var_int_fb[i] = Some(read_int_vec(cx, var_i)?);
                    }
                }
            } else if var_real_fb[i].is_none() {
                var_real_fb[i] = fallback_real_vec(cx, variable[i])?;
            }
        }
    }

    let total = n.checked_mul(nc).ok_or_else(|| cx.error("allocMatrix: too many elements specified"))?;
    let x_out = s.out(cx);
    let x = x_out.root();
    {
        let mut r = cx.alloc_rooted::<f64>(total)?;
        let rcx = r.cx();
        let rx = r.as_mut_slice();
        let mut jstart = if intrcept != 0 { 1usize } else { 0usize };
        let mut jnext = jstart;
        if intrcept != 0 {
            rx[..n].fill(1.0);
        }

        for k in 0..nterms {
            if rhs_response == Some(k) {
                continue;
            }
            for i in 0..n_var {
                if columns[i] == 0 {
                    continue;
                }
                let var_i = variable[i];
                let fik = factors_vec[i + k * n_var];
                if fik != 0 {
                    if nlevs[i] > 0 {
                        let pc = if fik == 1 { prep_c1[i].as_ref().unwrap() } else { prep_c2[i].as_ref().unwrap() };
                        let c_slice = borrow_real_slice(rcx, pc.root, pc.fb.as_deref());
                        let (nrc, ncc) = (pc.nrc, pc.ncc);
                        let adj = i32::from(var_is_lgl[i]);
                        if let Some(vi) = var_int_fb[i].as_deref() {
                            if jnext == jstart {
                                firstfactor_slice(rx, jstart * n, n, c_slice, nrc, ncc, vi, adj, |x| x);
                                jnext += ncc;
                            } else {
                                let cur_nc = jnext - jstart;
                                addfactor_slice(rx, jstart * n, n, cur_nc, c_slice, nrc, ncc, vi, adj, |x| x);
                                jnext += cur_nc * (ncc - 1);
                            }
                        } else if var_is_lgl[i] {
                            let vl = var_i.bind(rcx).as_vector::<Lgl>().unwrap().dataptr_or_null().unwrap();
                            if jnext == jstart {
                                firstfactor_slice(rx, jstart * n, n, c_slice, nrc, ncc, vl, adj, |x| x.0);
                                jnext += ncc;
                            } else {
                                let cur_nc = jnext - jstart;
                                addfactor_slice(rx, jstart * n, n, cur_nc, c_slice, nrc, ncc, vl, adj, |x| x.0);
                                jnext += cur_nc * (ncc - 1);
                            }
                        } else {
                            let vi = var_i.bind(rcx).as_vector::<i32>().unwrap().dataptr_or_null().unwrap();
                            if jnext == jstart {
                                firstfactor_slice(rx, jstart * n, n, c_slice, nrc, ncc, vi, adj, |x| x);
                                jnext += ncc;
                            } else {
                                let cur_nc = jnext - jstart;
                                addfactor_slice(rx, jstart * n, n, cur_nc, c_slice, nrc, ncc, vi, adj, |x| x);
                                jnext += cur_nc * (ncc - 1);
                            }
                        }
                    } else {
                        let v_slice = borrow_real_slice(rcx, var_i, var_real_fb[i].as_deref());
                        let ncc = columns[i];
                        if jnext == jstart {
                            firstvar(rx, jstart * n, n, v_slice, n, ncc);
                            jnext += ncc;
                        } else {
                            let cur_nc = jnext - jstart;
                            addvar(rx, jstart * n, n, cur_nc, v_slice, n, ncc);
                            jnext += cur_nc * (ncc - 1);
                        }
                    }
                }
            }
            jstart = jnext;
        }
        x_out.set(rcx, r.finish());
    }

    let dim = alloc_int_copy(cx, s, &[n as i32, nc as i32])?;
    set_attrib(cx, x, b"dim", dim)?;
    let tnames = alloc_list(cx, s, 2)?;
    set_vec_elt(cx, tnames, 0, rnames)?;
    set_vec_elt(cx, tnames, 1, xnames)?;
    set_attrib(cx, x, b"dimnames", tnames)?;
    let assign_s = alloc_int_copy(cx, s, &assign_v)?;
    set_attrib(cx, x, b"assign", assign_s)?;
    Ok(sexp(cx, x))
}

#[derive(Clone, Copy)]
struct FormulaSyms<'s> {
    tilde: Root<'s>,
    plus: Root<'s>,
    minus: Root<'s>,
    times: Root<'s>,
    slash: Root<'s>,
    colon: Root<'s>,
    power: Root<'s>,
    dot: Root<'s>,
    paren: Root<'s>,
    in_sym: Root<'s>,
}

impl<'s> FormulaSyms<'s> {
    #[cold]
    fn new(cx: &mut Cx, s: Scope<'s>) -> RResult<Self> {
        Ok(Self {
            tilde: install(cx, s, b"~")?,
            plus: install(cx, s, b"+")?,
            minus: install(cx, s, b"-")?,
            times: install(cx, s, b"*")?,
            slash: install(cx, s, b"/")?,
            colon: install(cx, s, b":")?,
            power: install(cx, s, b"^")?,
            dot: install(cx, s, b".")?,
            paren: install(cx, s, b"(")?,
            in_sym: install(cx, s, b"%in%")?,
        })
    }
}

#[cold]
fn expand_dots<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    syms: &FormulaSyms<'s>,
    object: Root<'s>,
    value: Root<'s>,
) -> RResult<Root<'s>> {
    let ty = object.bind(cx).sexptype();
    if ty == SYMSXP {
        return if same(cx, object, syms.dot) { dup(cx, s, value) } else { Ok(object) };
    }
    if ty != LANGSXP {
        return Ok(object);
    }
    let val_op_sexp =
        if value.bind(cx).sexptype() == LANGSXP { Some(node_car(cx, value.bind(cx)).sexp()) } else { None };
    let head = car(cx, s, object);
    let len = xlength(cx, object)?;
    let is_op = |cx: &Cx, sym: Root<'s>| val_op_sexp.is_some_and(|o| o == sym.bind(cx).sexp());
    let cell1 = cdr(cx, s, object);

    if same(cx, head, syms.plus) {
        if len == 2 {
            let a1 = expand_dots(cx, s, syms, cadr(cx, s, object), value)?;
            cx.set_car(cell1, a1);
        } else if len == 3 {
            let a1 = expand_dots(cx, s, syms, cadr(cx, s, object), value)?;
            cx.set_car(cell1, a1);
            let cell2 = cdr(cx, s, cell1);
            let a2 = expand_dots(cx, s, syms, caddr(cx, s, object), value)?;
            cx.set_car(cell2, a2);
        } else {
            return Err(cx.error("invalid formula in 'update'"));
        }
    } else if same(cx, head, syms.minus) {
        if len == 2 {
            let orig1 = cadr(cx, s, object);
            let a1 = expand_dots(cx, s, syms, orig1, value)?;
            let wrapped = if same(cx, orig1, syms.dot) && (is_op(cx, syms.plus) || is_op(cx, syms.minus)) {
                make_call(cx, s, syms.paren, &[a1])?
            } else {
                a1
            };
            cx.set_car(cell1, wrapped);
        } else if len == 3 {
            let orig1 = cadr(cx, s, object);
            let a1 = expand_dots(cx, s, syms, orig1, value)?;
            let w1 = if same(cx, orig1, syms.dot) && (is_op(cx, syms.plus) || is_op(cx, syms.minus)) {
                make_call(cx, s, syms.paren, &[a1])?
            } else {
                a1
            };
            cx.set_car(cell1, w1);
            let cell2 = cdr(cx, s, cell1);
            let orig2 = caddr(cx, s, object);
            let a2 = expand_dots(cx, s, syms, orig2, value)?;
            let w2 = if same(cx, orig2, syms.dot) && (is_op(cx, syms.plus) || is_op(cx, syms.minus)) {
                make_call(cx, s, syms.paren, &[a2])?
            } else {
                a2
            };
            cx.set_car(cell2, w2);
        } else {
            return Err(cx.error("invalid formula in 'update'"));
        }
    } else if same(cx, head, syms.times) || same(cx, head, syms.slash) {
        if len != 3 {
            return Err(cx.error("invalid formula in 'update'"));
        }
        let orig1 = cadr(cx, s, object);
        let a1 = expand_dots(cx, s, syms, orig1, value)?;
        let w1 = if same(cx, orig1, syms.dot) && (is_op(cx, syms.plus) || is_op(cx, syms.minus)) {
            make_call(cx, s, syms.paren, &[a1])?
        } else {
            a1
        };
        cx.set_car(cell1, w1);
        let cell2 = cdr(cx, s, cell1);
        let orig2 = caddr(cx, s, object);
        let a2 = expand_dots(cx, s, syms, orig2, value)?;
        let w2 = if same(cx, orig2, syms.dot) && (is_op(cx, syms.plus) || is_op(cx, syms.minus)) {
            make_call(cx, s, syms.paren, &[a2])?
        } else {
            a2
        };
        cx.set_car(cell2, w2);
    } else if same(cx, head, syms.colon) {
        if len != 3 {
            return Err(cx.error("invalid formula in 'update'"));
        }
        let orig1 = cadr(cx, s, object);
        let a1 = expand_dots(cx, s, syms, orig1, value)?;
        let w1 = if same(cx, orig1, syms.dot)
            && (is_op(cx, syms.plus) || is_op(cx, syms.minus) || is_op(cx, syms.times) || is_op(cx, syms.slash))
        {
            make_call(cx, s, syms.paren, &[a1])?
        } else {
            a1
        };
        cx.set_car(cell1, w1);
        let cell2 = cdr(cx, s, cell1);
        let orig2 = caddr(cx, s, object);
        let a2 = expand_dots(cx, s, syms, orig2, value)?;
        let w2 = if same(cx, orig2, syms.dot) && (is_op(cx, syms.plus) || is_op(cx, syms.minus)) {
            make_call(cx, s, syms.paren, &[a2])?
        } else {
            a2
        };
        cx.set_car(cell2, w2);
    } else if same(cx, head, syms.power) {
        if len != 3 {
            return Err(cx.error("invalid formula in 'update'"));
        }
        let orig1 = cadr(cx, s, object);
        let a1 = expand_dots(cx, s, syms, orig1, value)?;
        let w1 = if same(cx, orig1, syms.dot)
            && (is_op(cx, syms.plus)
                || is_op(cx, syms.minus)
                || is_op(cx, syms.times)
                || is_op(cx, syms.slash)
                || is_op(cx, syms.colon))
        {
            make_call(cx, s, syms.paren, &[a1])?
        } else {
            a1
        };
        cx.set_car(cell1, w1);
        let cell2 = cdr(cx, s, cell1);
        let orig2 = caddr(cx, s, object);
        let a2 = expand_dots(cx, s, syms, orig2, value)?;
        let w2 = if same(cx, orig2, syms.dot) && (is_op(cx, syms.plus) || is_op(cx, syms.minus)) {
            make_call(cx, s, syms.paren, &[a2])?
        } else {
            a2
        };
        cx.set_car(cell2, w2);
    } else {
        let mut op = object;
        while op.bind(cx).sexptype() != NILSXP {
            let c = expand_dots(cx, s, syms, car(cx, s, op), value)?;
            cx.set_car(op, c);
            op = cdr(cx, s, op);
        }
    }
    Ok(object)
}

// R: stats/src/model.c:updateform
#[cold]
pub fn updateform(cx: &mut Cx, s: Scope<'_>, old: Root<'_>, new: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let syms = FormulaSyms::new(cx, s)?;
    let new_dup = dup(cx, s, new)?;
    if old.bind(cx).sexptype() != LANGSXP
        || (new_dup.bind(cx).sexptype() != LANGSXP && !same(cx, car(cx, s, old), syms.tilde))
        || new_dup.bind(cx).sexptype() != LANGSXP
        || !same(cx, car(cx, s, new_dup), syms.tilde)
    {
        return Err(cx.error("formula expected"));
    }

    if xlength(cx, old)? == 3 {
        let lhs = cadr(cx, s, old);
        let rhs = caddr(cx, s, old);
        if xlength(cx, new_dup)? == 2 {
            let old_cdr = cdr(cx, s, new_dup);
            let cell_r = build_root(cx, s, |cx| cx.cons(lhs.bind(cx), old_cdr.bind(cx)))?;
            cx.set_cdr(new_dup, cell_r);
        }
        let c1 = cdr(cx, s, new_dup);
        let e1 = expand_dots(cx, s, &syms, car(cx, s, c1), lhs)?;
        cx.set_car(c1, e1);
        let c2 = cdr(cx, s, c1);
        let e2 = expand_dots(cx, s, &syms, car(cx, s, c2), rhs)?;
        cx.set_car(c2, e2);
    } else {
        let rhs = cadr(cx, s, old);
        if xlength(cx, new_dup)? == 3 {
            let c2 = cdr(cx, s, cdr(cx, s, new_dup));
            let e2 = expand_dots(cx, s, &syms, car(cx, s, c2), rhs)?;
            cx.set_car(c2, e2);
        } else {
            let c1 = cdr(cx, s, new_dup);
            let e1 = expand_dots(cx, s, &syms, car(cx, s, c1), rhs)?;
            cx.set_car(c1, e1);
        }
    }

    let nil = s.root(cx, cx.nil());
    cx.set_attrib_list(new_dup, nil);
    cx.set_object_bit(new_dup, false);
    if let Some(env_attr) = get_attrib(cx, s, old, b".Environment")? {
        set_attrib(cx, new_dup, b".Environment", env_attr)?;
    }
    Ok(sexp(cx, new_dup))
}

const WORDSIZE: usize = 32;

struct TermsState<'s> {
    syms: FormulaSyms<'s>,
    intercept: bool,
    parity: bool,
    response: bool,
    nwords: usize,
    vars: Vec<Root<'s>>,
    framenames: Option<Vec<Vec<u8>>>,
    have_dot: bool,
}

#[cold]
fn is_zero_one(cx: &mut Cx, x: Root<'_>) -> bool {
    if !is_numeric(cx, x) {
        return false;
    }
    as_real(cx, x).is_ok_and(|v| v == 0.0 || v == 1.0)
}

#[cold]
fn is_zero_f(cx: &mut Cx, x: Root<'_>) -> bool {
    is_numeric(cx, x) && as_real(cx, x).is_ok_and(|v| v == 0.0)
}

#[cold]
fn is_one_f(cx: &mut Cx, x: Root<'_>) -> bool {
    is_numeric(cx, x) && as_real(cx, x).is_ok_and(|v| v == 1.0)
}

#[cold]
fn match_var(cx: &mut Cx, s: Scope<'_>, var1: Root<'_>, var2: Root<'_>) -> bool {
    if same(cx, var1, var2) {
        return true;
    }
    let t1 = var1.bind(cx).sexptype();
    let t2 = var2.bind(cx).sexptype();
    if t1 == NILSXP && t2 == NILSXP {
        return true;
    }
    if t1 == NILSXP || t2 == NILSXP {
        return false;
    }
    if matches!(t1, LISTSXP | LANGSXP) && matches!(t2, LISTSXP | LANGSXP) {
        let (c1, d1, g1) = (car(cx, s, var1), cdr(cx, s, var1), s.root(cx, node_tag(cx, var1.bind(cx))));
        let (c2, d2, g2) = (car(cx, s, var2), cdr(cx, s, var2), s.root(cx, node_tag(cx, var2.bind(cx))));
        return match_var(cx, s, c1, c2) && match_var(cx, s, d1, d2) && match_var(cx, s, g1, g2);
    }
    if t1 == SYMSXP && t2 == SYMSXP {
        return same(cx, var1, var2);
    }
    if is_numeric(cx, var1) && is_numeric(cx, var2) {
        let a = as_real(cx, var1).unwrap_or(f64::NAN);
        let b = as_real(cx, var2).unwrap_or(f64::NAN);
        return if a.is_nan() { b.is_nan() } else { a == b };
    }
    if t1 == STRSXP && t2 == STRSXP {
        let s1 = var1.bind(cx).as_vector::<Char<'_>>().and_then(|v| (!v.is_empty()).then(|| v.get(0).bytes().to_vec()));
        let s2 = var2.bind(cx).as_vector::<Char<'_>>().and_then(|v| (!v.is_empty()).then(|| v.get(0).bytes().to_vec()));
        return s1 == s2;
    }
    false
}

impl<'s> TermsState<'s> {
    #[cold]
    fn install_var(&mut self, cx: &mut Cx, s: Scope<'s>, var: Root<'s>) -> RResult<usize> {
        let ty = var.bind(cx).sexptype();
        // R: model.c:InstallVar — `isLanguage(s)` is true for `R_NilValue` as well as `LANGSXP`.
        if ty != SYMSXP && ty != LANGSXP && ty != NILSXP && !is_zero_one(cx, var) {
            return Err(cx.error("invalid term in model formula"));
        }
        for (i, &existing) in self.vars.iter().enumerate() {
            if match_var(cx, s, var, existing) {
                return Ok(i + 1);
            }
        }
        self.vars.push(var);
        Ok(self.vars.len())
    }

    #[cold]
    fn check_rhs(&mut self, cx: &mut Cx, s: Scope<'s>, mut v: Root<'s>) -> RResult<()> {
        while matches!(v.bind(cx).sexptype(), LISTSXP | LANGSXP) {
            let c = car(cx, s, v);
            self.check_rhs(cx, s, c)?;
            v = cdr(cx, s, v);
        }
        if v.bind(cx).sexptype() == SYMSXP
            && let Some(ref mut fns) = self.framenames
        {
            let mut i = 0;
            while i < fns.len() {
                let sym = install(cx, s, &fns[i])?;
                if same(cx, v, sym) {
                    fns.remove(i);
                } else {
                    i += 1;
                }
            }
        }
        Ok(())
    }

    #[cold]
    fn extract_vars(&mut self, cx: &mut Cx, s: Scope<'s>, formula: Root<'s>) -> RResult<()> {
        if formula.bind(cx).sexptype() == NILSXP || is_zero_one(cx, formula) {
            return Ok(());
        }
        if formula.bind(cx).sexptype() == SYMSXP {
            if same(cx, formula, self.syms.dot) {
                self.have_dot = true;
            }
            if self.have_dot
                && let Some(fns) = self.framenames.clone()
            {
                let first_var = self.vars.first().copied();
                for nm in fns {
                    let v = install(cx, s, &nm)?;
                    let skip = first_var.is_some_and(|fv| match_var(cx, s, v, fv));
                    if !skip {
                        self.install_var(cx, s, v)?;
                    }
                }
            } else {
                self.install_var(cx, s, formula)?;
            }
            return Ok(());
        }
        if formula.bind(cx).sexptype() == LANGSXP {
            let head = car(cx, s, formula);
            if same(cx, head, self.syms.tilde) {
                if self.response {
                    return Err(cx.error("invalid model formula"));
                }
                let len = xlength(cx, formula)?;
                if len == 2 {
                    self.response = false;
                    let rhs = cadr(cx, s, formula);
                    self.extract_vars(cx, s, rhs)?;
                } else {
                    self.response = true;
                    let lhs = cadr(cx, s, formula);
                    self.install_var(cx, s, lhs)?;
                    let rhs = caddr(cx, s, formula);
                    self.extract_vars(cx, s, rhs)?;
                }
                return Ok(());
            }
            if same(cx, head, self.syms.plus) {
                let len = xlength(cx, formula)?;
                if len > 1 {
                    let a1 = cadr(cx, s, formula);
                    self.extract_vars(cx, s, a1)?;
                }
                if len > 2 {
                    let a2 = caddr(cx, s, formula);
                    self.extract_vars(cx, s, a2)?;
                }
                return Ok(());
            }
            if same(cx, head, self.syms.colon)
                || same(cx, head, self.syms.times)
                || same(cx, head, self.syms.in_sym)
                || same(cx, head, self.syms.slash)
            {
                let a1 = cadr(cx, s, formula);
                let a2 = caddr(cx, s, formula);
                self.extract_vars(cx, s, a1)?;
                self.extract_vars(cx, s, a2)?;
                return Ok(());
            }
            if same(cx, head, self.syms.power) {
                let a2 = caddr(cx, s, formula);
                if !is_numeric(cx, a2) {
                    return Err(cx.error("invalid power in formula"));
                }
                let a1 = cadr(cx, s, formula);
                self.extract_vars(cx, s, a1)?;
                return Ok(());
            }
            if same(cx, head, self.syms.minus) {
                let len = xlength(cx, formula)?;
                let a1 = cadr(cx, s, formula);
                self.extract_vars(cx, s, a1)?;
                if len != 2 {
                    let a2 = caddr(cx, s, formula);
                    self.extract_vars(cx, s, a2)?;
                }
                return Ok(());
            }
            if same(cx, head, self.syms.paren) {
                let a1 = cadr(cx, s, formula);
                self.extract_vars(cx, s, a1)?;
                return Ok(());
            }
            self.install_var(cx, s, formula)?;
            return Ok(());
        }
        Err(cx.error("invalid model formula in ExtractVars"))
    }

    #[inline]
    fn alloc_term(&self) -> Vec<u32> {
        vec![0u32; self.nwords]
    }

    #[inline]
    fn set_bit(term: &mut [u32], which_bit: usize, val: bool) {
        let word = (which_bit - 1) / WORDSIZE;
        let offset = (which_bit - 1) % WORDSIZE;
        if val {
            term[word] |= 1u32 << offset;
        } else {
            term[word] &= !(1u32 << offset);
        }
    }

    #[inline]
    fn get_bit(term: &[u32], which_bit: usize) -> bool {
        let word = (which_bit - 1) / WORDSIZE;
        let offset = (which_bit - 1) % WORDSIZE;
        ((term[word] >> offset) & 1) != 0
    }

    #[inline]
    fn or_bits(a: &[u32], b: &[u32]) -> Vec<u32> {
        a.iter().zip(b.iter()).map(|(&x, &y)| x | y).collect()
    }

    #[inline]
    fn term_zero(t: &[u32]) -> bool {
        t.iter().all(|&w| w == 0)
    }

    #[cold]
    fn alloc_term_set_bit1(&mut self, cx: &mut Cx, s: Scope<'s>, var: Root<'s>) -> RResult<Vec<u32>> {
        let which_bit = self.install_var(cx, s, var)?;
        if self.nwords < (which_bit - 1) / WORDSIZE + 1 {
            return Err(cx.error("AllocTermSetBit1: nwords overflow"));
        }
        let mut t = self.alloc_term();
        Self::set_bit(&mut t, which_bit, true);
        Ok(t)
    }

    #[cold]
    fn trim_repeats(terms: Vec<Vec<u32>>) -> Vec<Vec<u32>> {
        let mut seen = HashSet::with_capacity(terms.len());
        let mut out = Vec::with_capacity(terms.len());
        for t in terms {
            if !Self::term_zero(&t) && seen.insert(t.clone()) {
                out.push(t);
            }
        }
        out
    }

    #[cold]
    fn strip_term(&mut self, term: &[u32], list: Vec<Vec<u32>>) -> Vec<Vec<u32>> {
        if Self::term_zero(term) {
            self.intercept = false;
        }
        list.into_iter().filter(|t| t.as_slice() != term).collect()
    }

    #[cold]
    fn encode_vars(&mut self, cx: &mut Cx, s: Scope<'s>, formula: Root<'s>) -> RResult<Vec<Vec<u32>>> {
        if formula.bind(cx).sexptype() == NILSXP {
            return Ok(Vec::new());
        }
        if is_one_f(cx, formula) {
            self.intercept = self.parity;
            return Ok(Vec::new());
        }
        if is_zero_f(cx, formula) {
            self.intercept = !self.parity;
            return Ok(Vec::new());
        }
        if formula.bind(cx).sexptype() == SYMSXP {
            if same(cx, formula, self.syms.dot)
                && let Some(fns) = self.framenames.clone()
            {
                let mut res = Vec::with_capacity(fns.len());
                for i in 0..fns.len() {
                    for j in 0..i {
                        if fns[i] == fns[j] {
                            return Err(cx.error(&format!(
                                "duplicated name '{}' in data frame using '.'",
                                String::from_utf8_lossy(&fns[i])
                            )));
                        }
                    }
                    let sym = install(cx, s, &fns[i])?;
                    res.push(self.alloc_term_set_bit1(cx, s, sym)?);
                }
                return Ok(res);
            }
            return Ok(vec![self.alloc_term_set_bit1(cx, s, formula)?]);
        }
        if formula.bind(cx).sexptype() == LANGSXP {
            let head = car(cx, s, formula);
            if same(cx, head, self.syms.tilde) {
                let target = if xlength(cx, formula)? == 2 { cadr(cx, s, formula) } else { caddr(cx, s, formula) };
                return self.encode_vars(cx, s, target);
            }
            if same(cx, head, self.syms.plus) {
                let a1 = cadr(cx, s, formula);
                if xlength(cx, formula)? == 2 {
                    return self.encode_vars(cx, s, a1);
                }
                let a2 = caddr(cx, s, formula);
                let mut l = self.encode_vars(cx, s, a1)?;
                let r = self.encode_vars(cx, s, a2)?;
                l.extend(r);
                return Ok(Self::trim_repeats(l));
            }
            if same(cx, head, self.syms.colon) {
                let a1 = cadr(cx, s, formula);
                let a2 = caddr(cx, s, formula);
                let l = self.encode_vars(cx, s, a1)?;
                let r = self.encode_vars(cx, s, a2)?;
                let mut out = Vec::with_capacity(l.len() * r.len());
                for lt in &l {
                    for rt in &r {
                        out.push(Self::or_bits(lt, rt));
                    }
                }
                return Ok(Self::trim_repeats(out));
            }
            if same(cx, head, self.syms.times) {
                let a1 = cadr(cx, s, formula);
                let a2 = caddr(cx, s, formula);
                let l = self.encode_vars(cx, s, a1)?;
                let r = self.encode_vars(cx, s, a2)?;
                let mut cross = Vec::with_capacity(l.len() * r.len());
                for lt in &l {
                    for rt in &r {
                        cross.push(Self::or_bits(lt, rt));
                    }
                }
                let mut out = l;
                out.extend(r);
                out.extend(cross);
                return Ok(Self::trim_repeats(out));
            }
            if same(cx, head, self.syms.in_sym) {
                let a1 = cadr(cx, s, formula);
                let a2 = caddr(cx, s, formula);
                let mut l = self.encode_vars(cx, s, a1)?;
                let r = self.encode_vars(cx, s, a2)?;
                let mut mask = self.alloc_term();
                for rt in &r {
                    for (m, &rw) in mask.iter_mut().zip(rt.iter()) {
                        *m |= rw;
                    }
                }
                for lt in &mut l {
                    for (lw, &mw) in lt.iter_mut().zip(mask.iter()) {
                        *lw |= mw;
                    }
                }
                return Ok(Self::trim_repeats(l));
            }
            if same(cx, head, self.syms.slash) {
                let a1 = cadr(cx, s, formula);
                let a2 = caddr(cx, s, formula);
                let mut l = self.encode_vars(cx, s, a1)?;
                let mut r = self.encode_vars(cx, s, a2)?;
                let mut mask = self.alloc_term();
                for lt in &l {
                    for (m, &lw) in mask.iter_mut().zip(lt.iter()) {
                        *m |= lw;
                    }
                }
                for rt in &mut r {
                    for (rw, &mw) in rt.iter_mut().zip(mask.iter()) {
                        *rw |= mw;
                    }
                }
                l.extend(r);
                return Ok(Self::trim_repeats(l));
            }
            if same(cx, head, self.syms.power) {
                let a1 = cadr(cx, s, formula);
                let a2 = caddr(cx, s, formula);
                let ip = as_integer(cx, a2)?;
                if ip == NA_INTEGER || ip <= 1 {
                    return Err(cx.error("invalid power in formula"));
                }
                let l = self.encode_vars(cx, s, a1)?;
                let mut right = l.clone();
                for _ in 1..ip {
                    let mut term = Vec::with_capacity(l.len() * right.len());
                    for lt in &l {
                        for rt in &right {
                            term.push(Self::or_bits(lt, rt));
                        }
                    }
                    right = Self::trim_repeats(term);
                }
                return Ok(right);
            }
            if same(cx, head, self.syms.minus) {
                let len = xlength(cx, formula)?;
                let (mut l, r) = if len == 2 {
                    let a1 = cadr(cx, s, formula);
                    self.parity = !self.parity;
                    let r = self.encode_vars(cx, s, a1)?;
                    self.parity = !self.parity;
                    (Vec::new(), r)
                } else {
                    let a1 = cadr(cx, s, formula);
                    let a2 = caddr(cx, s, formula);
                    let l = self.encode_vars(cx, s, a1)?;
                    self.parity = !self.parity;
                    let r = self.encode_vars(cx, s, a2)?;
                    self.parity = !self.parity;
                    (l, r)
                };
                for rt in &r {
                    l = self.strip_term(rt, l);
                }
                return Ok(l);
            }
            if same(cx, head, self.syms.paren) {
                let a1 = cadr(cx, s, formula);
                return self.encode_vars(cx, s, a1);
            }
            return Ok(vec![self.alloc_term_set_bit1(cx, s, formula)?]);
        }
        Err(cx.error("invalid model formula in EncodeVars"))
    }
}

#[cold]
fn term_code(terms: &[Vec<u32>], idx: usize, which_bit: usize) -> i32 {
    let mut t = terms[idx].clone();
    TermsState::set_bit(&mut t, which_bit, false);
    if TermsState::term_zero(&t) {
        return 1;
    }
    for prev in &terms[..idx] {
        if t.iter().zip(prev.iter()).all(|(&tw, &pw)| (tw & !pw) == 0) {
            return 1;
        }
    }
    2
}

// R: stats/src/model.c:termsform
#[cold]
pub fn termsform(cx: &mut Cx, s: Scope<'_>, args: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let items = pairlist_to_vec(cx, s, args);
    let args = if items.is_empty() { &items[..] } else { &items[1..] };

    let syms = FormulaSyms::new(cx, s)?;
    let orig_form = args[0];
    if orig_form.bind(cx).sexptype() != LANGSXP
        || !same(cx, car(cx, s, orig_form), syms.tilde)
        || !matches!(xlength(cx, orig_form)?, 2 | 3)
    {
        return Err(cx.error("argument is not a valid model"));
    }

    let ans = dup(cx, s, orig_form)?;
    let specials = args[1];
    if xlength(cx, specials)? > 0 && specials.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("'specials' must be NULL or a character vector"));
    }
    let data = args[2];
    let framenames = if data.bind(cx).sexptype() == NILSXP || data.bind(cx).sexptype() == ENVSXP {
        None
    } else if is_data_frame(cx, data)? {
        if let Some(nm) = get_attrib(cx, s, data, b"names")? {
            let n = xlength(cx, nm)?;
            let mut v = Vec::with_capacity(n);
            for i in 0..n {
                v.push(translate_elt(cx, nm, i)?);
            }
            Some(v)
        } else {
            None
        }
    } else {
        return Err(cx.error("'data' argument is of the wrong type"));
    };

    let had_frame_names = framenames.as_ref().is_some_and(|f| !f.is_empty());

    let keep_order = {
        let l = as_logical(cx, args[3])?;
        l != NA_LOGICAL && l != 0
    };
    let allow_dot = {
        let l = as_logical(cx, args[4])?;
        l != NA_LOGICAL && l != 0
    };

    let mut state = TermsState {
        syms,
        intercept: true,
        parity: true,
        response: false,
        nwords: 1,
        vars: Vec::new(),
        framenames,
        have_dot: false,
    };

    if state.framenames.is_some() && xlength(cx, orig_form)? == 3 {
        let lhs = cadr(cx, s, orig_form);
        state.check_rhs(cx, s, lhs)?;
    }

    // Step 1: ExtractVars
    state.extract_vars(cx, s, orig_form)?;
    let mut nvar = state.vars.len();
    state.nwords = nvar / WORDSIZE + 1;

    // Step 2: EncodeVars
    let mut terms = state.encode_vars(cx, s, orig_form)?;
    if state.vars.len() != nvar {
        cx.warning(&format!(
            "'varlist' has changed (from nvar={}) to new {} after EncodeVars() -- should no longer happen!",
            nvar,
            state.vars.len()
        ))?;
        nvar = state.vars.len();
    }

    // Build `variables` attribute: list(v1, v2, ...)
    let list_sym = install(cx, s, b"list")?;
    let varlist = make_call(cx, s, list_sym, &state.vars)?;

    // Step 2a: varnames via deparse1line
    let varnames_s = alloc_str(cx, s, nvar)?;
    let mut varnames_bytes: Vec<Vec<u8>> = Vec::with_capacity(nvar);
    for (i, &v) in state.vars.iter().enumerate() {
        let dep = cx.deparse1line(v.bind(cx), 0).unwrap_or_default();
        set_str_elt(cx, varnames_s, i, &dep)?;
        varnames_bytes.push(dep);
    }

    // Step 2b: offsets
    let resp_off = usize::from(state.response);
    let mut offset_indices: Vec<i32> = Vec::new();
    for (l, nm) in varnames_bytes.iter().enumerate().skip(resp_off) {
        if nm.starts_with(b"offset(") {
            offset_indices.push((l + 1) as i32);
        }
    }
    if !offset_indices.is_empty() {
        terms.retain(|t| {
            for (i, nm) in varnames_bytes.iter().enumerate() {
                if TermsState::get_bit(t, i + 1) && nm.starts_with(b"offset(") {
                    return false;
                }
            }
            true
        });
    }

    let nterm = terms.len();

    // Step 3: reorder by BitCount
    let counts: Vec<i32> =
        terms.iter().map(|t| (1..=nvar).filter(|&i| TermsState::get_bit(t, i)).count() as i32).collect();
    let bitmax = counts.iter().copied().max().unwrap_or(0);
    let ord_v: Vec<i32>;
    if keep_order {
        ord_v = counts;
    } else {
        let mut new_terms = Vec::with_capacity(nterm);
        let mut new_ord = Vec::with_capacity(nterm);
        for level in 0..=bitmax {
            for (idx, &c) in counts.iter().enumerate() {
                if c == level {
                    new_terms.push(terms[idx].clone());
                    new_ord.push(level);
                }
            }
        }
        terms = new_terms;
        ord_v = new_ord;
    }

    // Step 4: factors matrix
    let factors_s = if nterm > 0 {
        let mut pattn = vec![0i32; nvar * nterm];
        for (col, t) in terms.iter().enumerate() {
            for i in 1..=nvar {
                if TermsState::get_bit(t, i) {
                    pattn[(i - 1) + col * nvar] = term_code(&terms, col, i);
                }
            }
        }
        let m = alloc_matrix_int(cx, s, nvar, nterm)?;
        write_int_vec(cx, m, &pattn);
        m
    } else {
        alloc_int(cx, s, 0)?
    };

    // Step 5: term.labels
    let termlabs_s = alloc_str(cx, s, nterm)?;
    for (col, t) in terms.iter().enumerate() {
        let mut buf = Vec::new();
        for (i, nm) in varnames_bytes.iter().enumerate() {
            if TermsState::get_bit(t, i + 1) {
                if !buf.is_empty() {
                    buf.push(b':');
                }
                buf.extend_from_slice(nm);
            }
        }
        set_str_elt(cx, termlabs_s, col, &buf)?;
    }

    if nterm > 0 {
        let dn = alloc_list(cx, s, 2)?;
        set_vec_elt(cx, dn, 0, varnames_s)?;
        set_vec_elt(cx, dn, 1, termlabs_s)?;
        set_attrib(cx, factors_s, b"dimnames", dn)?;
    }

    // Specials attribute (pairlist if specials != NULL)
    let specials_attr = if specials.bind(cx).sexptype() != NILSXP {
        let ns = xlength(cx, specials)?;
        let mut tail = s.root(cx, cx.nil());
        for j in (0..ns).rev() {
            let ss = translate_elt(cx, specials, j)?;
            let mut hits = Vec::new();
            for (l, &v) in state.vars.iter().enumerate() {
                if v.bind(cx).sexptype() == LANGSXP {
                    let h = node_car(cx, v.bind(cx));
                    if h.sexptype() == SYMSXP && h.as_sym().unwrap().name(cx).bytes() == ss.as_slice() {
                        hits.push((l + 1) as i32);
                    }
                }
            }
            let val = if hits.is_empty() { s.root(cx, cx.nil()) } else { alloc_int_copy(cx, s, &hits)? };
            let cell_r = build_root(cx, s, |cx| cx.cons(val.bind(cx), tail.bind(cx)))?;
            let tag_sym = install(cx, s, &ss)?;
            cx.set_tag(cell_r, tag_sym);
            tail = cell_r;
        }
        Some(tail)
    } else {
        None
    };

    // Step 6: Substitute `.` in returned formula
    if state.have_dot {
        if let Some(ref fns) = state.framenames
            && !fns.is_empty()
        {
            let mut rhs = install(cx, s, &fns[0])?;
            for nm in &fns[1..] {
                let sym = install(cx, s, nm)?;
                rhs = make_call(cx, s, syms.plus, &[rhs, sym])?;
            }
            if xlength(cx, ans)? == 3 {
                let c2 = cdr(cx, s, cdr(cx, s, ans));
                let e2 = expand_dots(cx, s, &syms, car(cx, s, c2), rhs)?;
                cx.set_car(c2, e2);
            } else {
                let c1 = cdr(cx, s, ans);
                let e1 = expand_dots(cx, s, &syms, car(cx, s, c1), rhs)?;
                cx.set_car(c1, e1);
            }
        } else if !allow_dot && !had_frame_names {
            return Err(cx.error("'.' in formula and no 'data' argument"));
        }
    }

    // Attach attributes in exact GNU R order:
    // variables, [offset], factors, term.labels, [specials], order, intercept, response, class
    let nil = s.root(cx, cx.nil());
    cx.set_attrib_list(ans, nil);
    set_attrib(cx, ans, b"variables", varlist)?;
    if !offset_indices.is_empty() {
        let off_s = alloc_int_copy(cx, s, &offset_indices)?;
        set_attrib(cx, ans, b"offset", off_s)?;
    }
    set_attrib(cx, ans, b"factors", factors_s)?;
    set_attrib(cx, ans, b"term.labels", termlabs_s)?;
    if let Some(sp) = specials_attr {
        set_attrib(cx, ans, b"specials", sp)?;
    }
    let ord_s = alloc_int_copy(cx, s, &ord_v)?;
    set_attrib(cx, ans, b"order", ord_s)?;
    let int_s = scalar_int(cx, s, i32::from(state.intercept))?;
    set_attrib(cx, ans, b"intercept", int_s)?;
    let resp_s = scalar_int(cx, s, i32::from(state.response))?;
    set_attrib(cx, ans, b"response", resp_s)?;
    let cls_s = scalar_str(cx, s, b"terms")?;
    set_attrib(cx, ans, b"class", cls_s)?;
    cx.set_object_bit(ans, true);

    Ok(sexp(cx, ans))
}
