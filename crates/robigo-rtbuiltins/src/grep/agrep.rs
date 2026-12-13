//! agrep.c (`agrep`, `agrepl`, `adist`, `aregexec`) and grep.c (`grepRaw`,
//! `pcre_config`).

use super::{Fail, Report, ctype, exec_fail, tre_comp_native};
use crate::attrib::{self, Attr, Attrs};
use robigo_rtcore::{Args, Char, Cx, Encoding, Lgl, Locale, Out, RResult, RSym, Ref, Root, View};
use robigo_text::tre::{self, AMatch, AParams, Match, Regex};

/// `asLogical(x)` with a default for `NA_LOGICAL` (`agrep.c`).
fn amatch_flag(cx: &Cx, x: Ref<'_>, na_default: bool) -> bool {
    match crate::util::as_logical(cx, x) {
        i32::MIN => na_default,
        v => v != 0,
    }
}

/// R: coerce.c:IntegerFromReal
fn integer_from_real(x: f64, warn: &mut bool) -> i32 {
    if x.is_nan() {
        i32::MIN
    } else if x >= i32::MAX as f64 + 1.0 || x <= i32::MIN as f64 {
        *warn = true;
        i32::MIN
    } else {
        x as i32
    }
}

/// Build TRE `AParams` from R's bounds (`[cost, del, ins, sub, all]`) and
/// integer costs (`[ins, del, sub]`).
// R: agrep.c:amatch_regaparams
fn amatch_regaparams(cx: &mut Cx, patlen: i32, bounds: &[f64; 5], costs: &[i32; 3]) -> RResult<AParams> {
    let max_cost = costs[0].max(costs[1]).max(costs[2]);
    let scale = [patlen as i64 * max_cost as i64, patlen as i64, patlen as i64, patlen as i64, patlen as i64];
    let mut out = [i32::MAX; 5];
    let mut warn = false;
    for k in 0..5 {
        let b = bounds[k];
        if b.is_nan() {
            continue;
        }
        let b = if b < 1.0 { b * scale[k] as f64 } else { b };
        out[k] = integer_from_real(b.ceil(), &mut warn);
        if warn {
            cx.warning("NAs introduced by coercion to integer range")?;
        }
    }
    Ok(AParams {
        cost_ins: costs[0],
        cost_del: costs[1],
        cost_subst: costs[2],
        max_cost: out[0],
        max_del: out[1],
        max_ins: out[2],
        max_subst: out[3],
        max_err: out[4],
    })
}

fn amatch_costs(cx: &mut Cx, r: Root<'_>, what: &str) -> RResult<[i32; 3]> {
    let rv = r.bind(cx);
    match rv.view() {
        View::Int(v) if v.len() >= 3 => Ok([v.get(0), v.get(1), v.get(2)]),
        _ => {
            let t = crate::util::type2char(rv.sexptype());
            let l = crate::coerce::xlength(rv);
            Err(cx.error(&format!("robigo: '{what}' needs three integer costs, not '{t}' of length {l}")))
        }
    }
}

fn amatch_bounds(cx: &mut Cx, r: Root<'_>, what: &str) -> RResult<[f64; 5]> {
    let rv = r.bind(cx);
    match rv.view() {
        View::Real(v) if v.len() >= 5 => Ok([v.get(0), v.get(1), v.get(2), v.get(3), v.get(4)]),
        _ => {
            let t = crate::util::type2char(rv.sexptype());
            let l = crate::coerce::xlength(rv);
            Err(cx.error(&format!("robigo: '{what}' needs five double bounds, not '{t}' of length {l}")))
        }
    }
}

/// Determine `(use_bytes, use_wide)` for approximate matching, matching
/// `agrep.c`'s `useBytes` / `useWC` selection. When `first_pat_only` is true,
/// only element 0 of `vecs[0]` is inspected (as `do_agrep` and `do_aregexec` do).
fn amatch_mode(cx: &Cx, use_bytes: bool, vecs: &[Root<'_>], first_pat_only: bool) -> (bool, bool) {
    let na = cx.na_string();
    let mut bytes = use_bytes;
    let mut non_ascii = false;
    for (vi, &r) in vecs.iter().enumerate() {
        if let Some(v) = r.bind(cx).as_vector::<Char<'_>>() {
            let limit = if first_pat_only && vi == 0 { v.len().min(1) } else { v.len() };
            for i in 0..limit {
                let c = v.get(i);
                if c == na {
                    continue;
                }
                if c.enc() == Encoding::Bytes {
                    bytes = true;
                } else if !c.bytes().is_ascii() {
                    non_ascii = true;
                }
            }
        }
    }
    if bytes { (true, false) } else { (false, non_ascii || cx.locale().utf8) }
}

/// Validate `pat` elements against `"chars"` mode when `!use_bytes`, matching
/// `agrep.c`'s `do_nchar(pat, ...)` call.
fn validate_pat_chars(cx: &mut Cx, pat: Root<'_>, use_bytes: bool) -> RResult<()> {
    if use_bytes {
        return Ok(());
    }
    enum Bad {
        Bytes(usize),
        InvalidUtf8(usize),
    }
    let loc = cx.locale();
    let bad = {
        let na = cx.na_string();
        let pv = pat.bind(cx).as_vector::<Char<'_>>().unwrap();
        let mut found = None;
        for i in 0..pv.len() {
            let c = pv.get(i);
            if c == na {
                continue;
            }
            let enc = c.enc();
            if enc == Encoding::Bytes {
                found = Some(Bad::Bytes(i));
                break;
            }
            if enc == Encoding::Utf8 {
                if !crate::raw::utf8_valid(c.bytes()) {
                    found = Some(Bad::InvalidUtf8(i));
                    break;
                }
            } else if enc == Encoding::Native && loc.utf8 {
                // Native UTF-8 uses mbstowcs (mbrtowc_utf8), which accepts 4-6 byte forms.
                let b = c.bytes();
                let mut p = 0;
                while p < b.len() {
                    let (nb, _) = robigo_text::mbrtowc_utf8(b, p);
                    if nb < 0 {
                        found = Some(Bad::InvalidUtf8(i));
                        break;
                    }
                    if nb == 0 {
                        break;
                    }
                    p += nb as usize;
                }
                if found.is_some() {
                    break;
                }
            }
        }
        found
    };
    match bad {
        Some(Bad::Bytes(i)) => {
            Err(cx.error(&format!("number of characters is not computable in \"bytes\" encoding, element {}", i + 1)))
        }
        Some(Bad::InvalidUtf8(i)) => Err(cx.error(&format!("invalid multibyte string, element {}", i + 1))),
        None => Ok(()),
    }
}

fn char_to_wide(c: Char<'_>, loc: Locale) -> Vec<i32> {
    let u = crate::text::to_utf8(crate::coerce::text(c), loc);
    let bytes: &[u8] = match &u {
        Ok(b) => b.as_ref(),
        Err(_) => c.bytes(),
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut p = 0;
    while p < bytes.len() {
        let (nb, wc) = robigo_text::mbrtowc_utf8(bytes, p);
        if nb == 0 {
            break;
        }
        if nb < 0 {
            for eb in format!("<{:02x}>", bytes[p]).bytes() {
                out.push(eb as i32);
            }
            p += 1;
        } else {
            out.push(wc);
            p += nb as usize;
        }
    }
    out
}

fn amatch_compile(
    pat_bytes: &[u8],
    pat_wide: Option<&[i32]>,
    cflags: i32,
    loc: Locale,
    sep: &str,
) -> Result<Regex, Fail> {
    let map_err = |e: tre::Error| match e {
        tre::Error::Status(s) => Fail::Error(format!("regcomp error:{sep}'{}'", s.message())),
        other => exec_fail(other),
    };
    if let Some(w) = pat_wide {
        Regex::new(w, cflags, ctype(loc)).map_err(map_err)
    } else {
        Regex::new_bytes(pat_bytes, cflags, ctype(loc)).map_err(map_err)
    }
}

/// `.Internal(agrep(pattern, x, ignore.case, value, costs, bounds, useBytes, fixed))`
/// and `.Internal(agrepl(...))`.
// R: agrep.c:do_agrep
pub fn do_agrep<const GREPL: bool>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = if GREPL { crate::row!("agrepl", true) } else { crate::row!("agrep", true) };
    row.check_arity(cx, call, args)?;
    let icase = amatch_flag(cx, args.get(cx, 2), false);
    let value = amatch_flag(cx, args.get(cx, 3), false);
    let use_bytes_opt = amatch_flag(cx, args.get(cx, 6), false);
    let fixed = amatch_flag(cx, args.get(cx, 7), true);

    let pat = args.root(0);
    let pat_len_vec = match pat.bind(cx).view() {
        View::Str(v) if !v.is_empty() => v.len(),
        _ => return Err(cx.error("invalid 'pattern' argument")),
    };
    if pat_len_vec > 1 {
        cx.warning("argument 'pattern' has length > 1 and only the first element will be used")?;
    }

    let x_root = args.root(1);
    let n = match x_root.bind(cx).view() {
        View::Str(v) => v.len(),
        _ => return Err(cx.error("invalid 'x' argument")),
    };

    let (use_bytes, use_wide) = amatch_mode(cx, use_bytes_opt, &[pat, x_root], true);
    let p0_na = pat.bind(cx).as_vector::<Char<'_>>().unwrap().get(0) == cx.na_string();
    if p0_na {
        if value {
            return cx.build(out, |cx| {
                let mut ans = cx.alloc_vector::<Char<'_>>(n)?;
                for i in 0..n {
                    ans.set(i, cx.na_string());
                }
                if let Some(nms) = attrib::get_attrib(cx, x_root.bind(cx), b"names")? {
                    let mut a = Attrs::new();
                    a.install(Attr { tag: cx.sym(RSym::Names), value: nms });
                    a.apply(cx, &mut ans)?;
                }
                Ok(ans.finish().into())
            });
        }
        let mut dst = cx.alloc_rooted::<i32>(n)?;
        dst.as_mut_slice().fill(i32::MIN);
        let c = dst.cx();
        out.set(c, dst.finish());
        return Ok(());
    }
    validate_pat_chars(cx, pat, use_bytes)?;

    let loc = cx.locale();
    let (p0_bytes, p0_wide, patlen) = {
        let p0 = pat.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
        if use_wide {
            let w = char_to_wide(p0, loc);
            let l = w.len() as i32;
            (Vec::new(), Some(w), l)
        } else {
            let b = p0.bytes().to_vec();
            let l = b.len() as i32;
            (b, None, l)
        }
    };
    if patlen == 0 {
        return Err(cx.error("'pattern' must be a non-empty character string"));
    }

    let mut cflags = tre::REG_EXTENDED | tre::REG_NOSUB;
    if icase {
        cflags |= tre::REG_ICASE;
    }
    if fixed {
        cflags |= tre::REG_LITERAL;
    }
    let rep = Report::default();
    let re = rep.finish(cx, call, amatch_compile(&p0_bytes, p0_wide.as_deref(), cflags, loc, "  "))?;

    let bounds = amatch_bounds(cx, args.root(5), "agrep")?;
    let costs = amatch_costs(cx, args.root(4), "agrep")?;
    let params = amatch_regaparams(cx, patlen, &bounds, &costs)?;

    let mut ind = Vec::with_capacity(n);
    {
        let na = cx.na_string();
        let xv = x_root.bind(cx).as_vector::<Char<'_>>().unwrap();
        for i in 0..n {
            let c = xv.get(i);
            if c == na {
                ind.push(false);
                continue;
            }
            let res = if use_wide {
                let w = char_to_wide(c, loc);
                re.aexec_wide(&w, &mut [], &params, 0)
            } else {
                re.aexec_bytes(c.bytes(), &mut [], &params, 0)
            };
            match res {
                Ok(m) => ind.push(m.is_some()),
                Err(e) => return Err(Report::default().finish::<()>(cx, call, Err(exec_fail(e))).unwrap_err()),
            }
        }
    }

    if GREPL {
        let mut dst = cx.alloc_rooted::<Lgl>(n)?;
        for (i, slot) in dst.as_mut_slice().iter_mut().enumerate() {
            *slot = Lgl(i32::from(ind[i]));
        }
        let c = dst.cx();
        out.set(c, dst.finish());
        return Ok(());
    }

    let sel: Vec<usize> = (0..n).filter(|&i| ind[i]).collect();
    if value {
        cx.build(out, |cx| {
            let xv = x_root.bind(cx).as_vector::<Char<'_>>().unwrap();
            let mut ans = cx.alloc_vector::<Char<'_>>(sel.len())?;
            for (k, &idx) in sel.iter().enumerate() {
                ans.set(k, xv.get(idx));
            }
            if let Some(nms) = attrib::get_attrib(cx, x_root.bind(cx), b"names")?
                && let Some(nv) = nms.as_vector::<Char<'_>>()
            {
                let mut out_nms = cx.alloc_vector::<Char<'_>>(sel.len())?;
                for (k, &idx) in sel.iter().enumerate() {
                    out_nms.set(k, nv.get(idx));
                }
                let mut a = Attrs::new();
                a.install(Attr { tag: cx.sym(RSym::Names), value: out_nms.finish().into() });
                a.apply(cx, &mut ans)?;
            }
            Ok(ans.finish().into())
        })
    } else {
        let mut dst = cx.alloc_rooted::<i32>(sel.len())?;
        for (k, &idx) in sel.iter().enumerate() {
            dst.as_mut_slice()[k] = (idx + 1) as i32;
        }
        let c = dst.cx();
        out.set(c, dst.finish());
        Ok(())
    }
}

/// Extract element `i` of a list as an integer code vector (`adist_full`).
fn adist_elt(cx: &mut Cx, r: Root<'_>, i: usize) -> RResult<Vec<i32>> {
    let rv = r.bind(cx);
    let elt = match rv.view() {
        View::List(v) => v.get(i),
        View::Expr(v) => v.get(i),
        _ => {
            let t = crate::util::type2char(rv.sexptype());
            return Err(cx.error(&format!("VECTOR_ELT() can only be applied to a 'list', not a '{t}'")));
        }
    };
    match elt.view() {
        View::Int(v) => Ok((0..v.len()).map(|k| v.get(k)).collect()),
        View::Lgl(v) => Ok((0..v.len()).map(|k| v.get(k).0).collect()),
        _ => {
            let t = crate::util::type2char(elt.sexptype());
            Err(cx.error(&format!("robigo: 'adist' needs integer code vectors (utf8ToInt), not '{t}'")))
        }
    }
}

/// Set `dim` and optional `dimnames` on a 2D matrix, plus `counts`/`trafos` or `offsets`.
#[allow(clippy::too_many_arguments)]
fn adist_attach_matrix(cx: &mut Cx, ans: Root<'_>, x: Root<'_>, y: Root<'_>, nx: usize, ny: usize) -> RResult<()> {
    cx.scope(|cx, s| {
        let dim =
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[nx as i32, ny as i32])?.finish().into())))?;
        attrib::set::set_attrib(cx, ans, b"dim", dim)?;
        let has_names = {
            let xn = attrib::get_attrib(cx, x.bind(cx), b"names").ok().flatten();
            let yn = attrib::get_attrib(cx, y.bind(cx), b"names").ok().flatten();
            xn.is_some() || yn.is_some()
        };
        if has_names {
            let dn = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut dn = cx.alloc_vector::<Ref<'_>>(2)?;
                    let xn = attrib::get_attrib(cx, x.bind(cx), b"names")?
                        .filter(|v| crate::coerce::xlength(*v) > 0)
                        .unwrap_or_else(|| cx.nil());
                    let yn = attrib::get_attrib(cx, y.bind(cx), b"names")?
                        .filter(|v| crate::coerce::xlength(*v) > 0)
                        .unwrap_or_else(|| cx.nil());
                    dn.set(0, xn);
                    dn.set(1, yn);
                    Ok(dn.finish().into())
                })
            })?;
            attrib::set::set_attrib(cx, ans, b"dimnames", dn)?;
        }
        Ok(())
    })
}

fn adist_make_layers(
    cx: &mut Cx,
    data: &[i32],
    nx: usize,
    ny: usize,
    x: Root<'_>,
    y: Root<'_>,
    labels: &[&[u8]],
    out: Out<'_>,
) -> RResult<()> {
    let ans = out.root();
    let mut dst = cx.alloc_rooted::<i32>(data.len())?;
    dst.as_mut_slice().copy_from_slice(data);
    let c = dst.cx();
    out.set(c, dst.finish());
    cx.scope(|cx, s| {
        let dim = s.capture(cx, |cx, o| {
            cx.build(o, |cx| Ok(cx.alloc_copy(&[nx as i32, ny as i32, labels.len() as i32])?.finish().into()))
        })?;
        attrib::set::set_attrib(cx, ans, b"dim", dim)?;
        let dn = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut dn = cx.alloc_vector::<Ref<'_>>(3)?;
                let xn = attrib::get_attrib(cx, x.bind(cx), b"names")?
                    .filter(|v| crate::coerce::xlength(*v) > 0)
                    .unwrap_or_else(|| cx.nil());
                let yn = attrib::get_attrib(cx, y.bind(cx), b"names")?
                    .filter(|v| crate::coerce::xlength(*v) > 0)
                    .unwrap_or_else(|| cx.nil());
                let mut lv = cx.alloc_vector::<Char<'_>>(labels.len())?;
                for (i, l) in labels.iter().enumerate() {
                    lv.set(i, cx.mk_char(l, Encoding::Native)?);
                }
                dn.set(0, xn);
                dn.set(1, yn);
                dn.set(2, lv.finish().into());
                Ok(dn.finish().into())
            })
        })?;
        attrib::set::set_attrib(cx, ans, b"dimnames", dn)?;
        Ok(())
    })
}

// R: agrep.c:adist_full
fn adist_full(cx: &mut Cx, x: Root<'_>, y: Root<'_>, costs: Root<'_>, opt_counts: bool, out: Out<'_>) -> RResult<()> {
    let nx = crate::coerce::xlength(x.bind(cx));
    let ny = crate::coerce::xlength(y.bind(cx));
    let nxy = nx.checked_mul(ny).ok_or_else(|| cx.error("vector is too large"))?;
    let mut checked: Option<[f64; 3]> = None;

    let mut ans_vals = vec![0.0f64; nxy];
    let mut counts: Vec<i32> = if opt_counts { vec![0; nxy * 3] } else { Vec::new() };
    let mut trafos: Vec<Option<Vec<u8>>> = if opt_counts { vec![Some(Vec::new()); nxy] } else { Vec::new() };

    for i in 0..nx {
        let xi = adist_elt(cx, x, i)?;
        let nxi = xi.len();
        if nxi > 0 && xi[0] == i32::MIN {
            for j in 0..ny {
                ans_vals[i + j * nx] = robigo_text::NA_REAL;
                if opt_counts {
                    for m in 0..3 {
                        counts[i + j * nx + m * nxy] = i32::MIN;
                    }
                }
            }
            continue;
        }
        for j in 0..ny {
            let yj = adist_elt(cx, y, j)?;
            let nyj = yj.len();
            if nyj > 0 && yj[0] == i32::MIN {
                ans_vals[i + j * nx] = robigo_text::NA_REAL;
                if opt_counts {
                    for m in 0..3 {
                        counts[i + j * nx + m * nxy] = i32::MIN;
                    }
                }
                continue;
            }
            let [cost_ins, cost_del, cost_sub] = match checked {
                Some(c) => c,
                None => {
                    let cr = costs.bind(cx);
                    let c = match cr.view() {
                        View::Real(v) if v.len() >= 3 => [v.get(0), v.get(1), v.get(2)],
                        _ => {
                            let t = crate::util::type2char(cr.sexptype());
                            let l = crate::coerce::xlength(cr);
                            return Err(
                                cx.error(&format!("robigo: 'adist' needs three double costs, not '{t}' of length {l}"))
                            );
                        }
                    };
                    checked = Some(c);
                    c
                }
            };
            let (nr, nc) = (nxi + 1, nyj + 1);
            let mut dists = vec![0.0f64; nr * nc];
            let mut paths: Vec<u8> = if opt_counts { vec![0; nr * nc] } else { Vec::new() };
            for k in 1..nr {
                dists[k] = k as f64 * cost_del;
                if opt_counts {
                    paths[k] = b'D';
                }
            }
            for l in 1..nc {
                dists[l * nr] = l as f64 * cost_ins;
                if opt_counts {
                    paths[l * nr] = b'I';
                }
            }
            for k in 1..nr {
                for l in 1..nc {
                    let idx = k + l * nr;
                    if xi[k - 1] == yj[l - 1] {
                        dists[idx] = dists[idx - nr - 1];
                        if opt_counts {
                            paths[idx] = b'M';
                        }
                    } else {
                        let d_ins = dists[idx - nr] + cost_ins;
                        let d_del = dists[idx - 1] + cost_del;
                        let d_sub = dists[idx - nr - 1] + cost_sub;
                        let (d, p) = if opt_counts {
                            let (mut d, mut p) = if d_ins <= d_del { (d_ins, b'I') } else { (d_del, b'D') };
                            if d_sub < d {
                                d = d_sub;
                                p = b'S';
                            }
                            (d, p)
                        } else {
                            (d_ins.min(d_del).min(d_sub), 0)
                        };
                        dists[idx] = d;
                        if opt_counts {
                            paths[idx] = p;
                        }
                    }
                }
            }
            let v = dists[nr * nc - 1];
            ans_vals[i + j * nx] = v;
            if opt_counts {
                if !v.is_finite() {
                    for m in 0..3 {
                        counts[i + j * nx + m * nxy] = i32::MIN;
                    }
                    trafos[i + j * nx] = None;
                } else {
                    let (mut nins, mut ndel, mut nsub) = (0usize, 0usize, 0usize);
                    let (mut k, mut l) = (nxi, nyj);
                    let mut t = Vec::new();
                    while k > 0 || l > 0 {
                        let p = paths[k + l * nr];
                        match p {
                            b'I' => {
                                nins += 1;
                                l -= 1;
                            }
                            b'D' => {
                                ndel += 1;
                                k -= 1;
                            }
                            _ => {
                                if p == b'S' {
                                    nsub += 1;
                                }
                                k -= 1;
                                l -= 1;
                            }
                        }
                        t.push(p);
                    }
                    t.reverse();
                    counts[i + j * nx] = nins as i32;
                    counts[i + j * nx + nxy] = ndel as i32;
                    counts[i + j * nx + 2 * nxy] = nsub as i32;
                    trafos[i + j * nx] = Some(t);
                }
            }
        }
    }

    let ans = out.root();
    let mut dst = cx.alloc_rooted::<f64>(nxy)?;
    dst.as_mut_slice().copy_from_slice(&ans_vals);
    let c = dst.cx();
    out.set(c, dst.finish());
    adist_attach_matrix(cx, ans, x, y, nx, ny)?;

    if opt_counts {
        cx.scope(|cx, s| {
            let cnt =
                s.capture(cx, |cx, o| adist_make_layers(cx, &counts, nx, ny, x, y, &[b"ins", b"del", b"sub"], o))?;
            attrib::set::set_attrib(cx, ans, b"counts", cnt)?;
            let tr = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut v = cx.alloc_vector::<Char<'_>>(nxy)?;
                    for (idx, t) in trafos.iter().enumerate() {
                        v.set(
                            idx,
                            match t {
                                Some(b) => cx.mk_char(b, Encoding::Native)?,
                                None => cx.na_string(),
                            },
                        );
                    }
                    Ok(v.finish().into())
                })
            })?;
            adist_attach_matrix(cx, tr, x, y, nx, ny)?;
            attrib::set::set_attrib(cx, ans, b"trafos", tr)?;
            Ok(())
        })?;
    }
    Ok(())
}

/// `.Internal(adist(x, y, costs, counts, fixed, partial, ignore.case, useBytes))`.
// R: agrep.c:do_adist
pub fn do_adist(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("adist", true).check_arity(cx, call, args)?;
    let opt_counts = crate::util::as_bool2(cx, call, args.root(3))?;
    let opt_fixed = crate::util::as_bool2(cx, call, args.root(4))?;
    let opt_partial = crate::util::as_bool2(cx, call, args.root(5))?;
    let opt_icase = crate::util::as_bool2(cx, call, args.root(6))?;
    let use_bytes_opt = crate::util::as_bool2(cx, call, args.root(7))?;
    if !opt_fixed && !opt_partial {
        cx.warning("argument 'partial = FALSE' will be ignored")?;
    }
    if !opt_partial {
        return adist_full(cx, args.root(0), args.root(1), args.root(2), opt_counts, out);
    }

    let x = args.root(0);
    let y = args.root(1);
    let (nx, ny) = match (x.bind(cx).view(), y.bind(cx).view()) {
        (View::Str(xv), View::Str(yv)) => (xv.len(), yv.len()),
        _ => return Err(cx.error("robigo: 'adist' with 'partial = TRUE' needs character vectors")),
    };
    let nxy = nx.checked_mul(ny).ok_or_else(|| cx.error("vector is too large"))?;
    let (_, use_wide) = amatch_mode(cx, use_bytes_opt, &[x, y], false);
    let costs = amatch_costs(cx, args.root(2), "adist")?;
    let params = AParams {
        cost_ins: costs[0],
        cost_del: costs[1],
        cost_subst: costs[2],
        max_cost: i32::MAX,
        ..AParams::default()
    };
    let mut cflags = tre::REG_EXTENDED;
    if opt_icase {
        cflags |= tre::REG_ICASE;
    }
    if opt_fixed {
        cflags |= tre::REG_LITERAL;
    }
    if !opt_counts {
        cflags |= tre::REG_NOSUB;
    }

    let mut ans_vals = vec![0.0f64; nxy];
    let mut counts: Vec<i32> = if opt_counts { vec![0; nxy * 3] } else { Vec::new() };
    let mut offsets: Vec<i32> = if opt_counts { vec![0; nxy * 2] } else { Vec::new() };
    let loc = cx.locale();

    let mut set = |k: usize, d: f64, m: Option<(&AMatch, Match)>| {
        ans_vals[k] = d;
        if !opt_counts {
            return;
        }
        match m {
            Some((am, pm0)) => {
                counts[k] = am.num_ins;
                counts[k + nxy] = am.num_del;
                counts[k + 2 * nxy] = am.num_subst;
                offsets[k] = pm0.so + 1;
                offsets[k + nxy] = pm0.eo;
            }
            None => {
                for l in 0..3 {
                    counts[k + l * nxy] = i32::MIN;
                }
                offsets[k] = -1;
                offsets[k + nxy] = -1;
            }
        }
    };

    for i in 0..nx {
        let (x_na, x_bytes, x_wide) = {
            let c = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
            if c == cx.na_string() {
                (true, Vec::new(), None)
            } else if use_wide {
                (false, Vec::new(), Some(char_to_wide(c, loc)))
            } else {
                (false, c.bytes().to_vec(), None)
            }
        };
        if x_na {
            for j in 0..ny {
                set(i + j * nx, robigo_text::NA_REAL, None);
            }
            continue;
        }
        let re = Report::default().finish(cx, call, amatch_compile(&x_bytes, x_wide.as_deref(), cflags, loc, "  "))?;
        let nmatch = if opt_counts { re.re_nsub() + 1 } else { 0 };
        let mut pm = vec![Match::UNSET; nmatch];
        for j in 0..ny {
            let k = i + j * nx;
            let (y_na, y_bytes, y_wide) = {
                let c = y.bind(cx).as_vector::<Char<'_>>().unwrap().get(j);
                if c == cx.na_string() {
                    (true, Vec::new(), None)
                } else if use_wide {
                    (false, Vec::new(), Some(char_to_wide(c, loc)))
                } else {
                    (false, c.bytes().to_vec(), None)
                }
            };
            if y_na {
                set(k, robigo_text::NA_REAL, None);
                continue;
            }
            pm.fill(Match::UNSET);
            let res = if let Some(ref w) = y_wide {
                re.aexec_wide(w, &mut pm, &params, 0)
            } else {
                re.aexec_bytes(&y_bytes, &mut pm, &params, 0)
            };
            match res {
                Ok(Some(am)) => {
                    let pm0 = pm.first().copied().unwrap_or(Match::UNSET);
                    set(k, am.cost as f64, Some((&am, pm0)));
                }
                Ok(None) => set(k, f64::INFINITY, None),
                Err(e) => return Err(Report::default().finish::<()>(cx, call, Err(exec_fail(e))).unwrap_err()),
            }
        }
    }

    let ans = out.root();
    let mut dst = cx.alloc_rooted::<f64>(nxy)?;
    dst.as_mut_slice().copy_from_slice(&ans_vals);
    let c = dst.cx();
    out.set(c, dst.finish());
    adist_attach_matrix(cx, ans, x, y, nx, ny)?;

    if opt_counts {
        cx.scope(|cx, s| {
            let cnt =
                s.capture(cx, |cx, o| adist_make_layers(cx, &counts, nx, ny, x, y, &[b"ins", b"del", b"sub"], o))?;
            attrib::set::set_attrib(cx, ans, b"counts", cnt)?;
            let off = s.capture(cx, |cx, o| adist_make_layers(cx, &offsets, nx, ny, x, y, &[b"first", b"last"], o))?;
            attrib::set::set_attrib(cx, ans, b"offsets", off)?;
            Ok(())
        })?;
    }
    Ok(())
}

/// `.Internal(aregexec(pattern, text, bounds, costs, ignore.case, fixed, useBytes))`.
// R: agrep.c:do_aregexec
pub fn do_aregexec(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("aregexec", true).check_arity(cx, call, args)?;
    let mut icase = amatch_flag(cx, args.get(cx, 4), false);
    let fixed = amatch_flag(cx, args.get(cx, 5), false);
    let use_bytes_opt = amatch_flag(cx, args.get(cx, 6), false);
    if fixed && icase {
        cx.warning("argument 'ignore.case = TRUE' will be ignored")?;
        icase = false;
    }

    let pat = args.root(0);
    let pat_len_vec = match pat.bind(cx).view() {
        View::Str(v) if !v.is_empty() && v.get(0) != cx.na_string() => v.len(),
        _ => return Err(cx.error("invalid 'pattern' argument")),
    };
    if pat_len_vec > 1 {
        cx.warning("argument 'pattern' has length > 1 and only the first element will be used")?;
    }

    let text = args.root(1);
    let n = match text.bind(cx).view() {
        View::Str(v) => v.len(),
        _ => return Err(cx.error("invalid 'text' argument")),
    };

    let (use_bytes, use_wide) = amatch_mode(cx, use_bytes_opt, &[pat, text], true);
    validate_pat_chars(cx, pat, use_bytes)?;
    let loc = cx.locale();
    let (p0_bytes, p0_wide, patlen) = {
        let p0 = pat.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
        if use_wide {
            let w = char_to_wide(p0, loc);
            let l = w.len() as i32;
            (Vec::new(), Some(w), l)
        } else {
            let b = p0.bytes().to_vec();
            let l = b.len() as i32;
            (b, None, l)
        }
    };
    if patlen == 0 {
        return Err(cx.error("'pattern' must be a non-empty character string"));
    }

    let mut cflags = tre::REG_EXTENDED;
    if icase {
        cflags |= tre::REG_ICASE;
    }
    if fixed {
        cflags |= tre::REG_LITERAL;
    }
    let re = Report::default().finish(cx, call, amatch_compile(&p0_bytes, p0_wide.as_deref(), cflags, loc, " "))?;
    let nmatch = re.re_nsub() + 1;
    let bounds = amatch_bounds(cx, args.root(2), "aregexec")?;
    let costs = amatch_costs(cx, args.root(3), "aregexec")?;
    let params = amatch_regaparams(cx, patlen, &bounds, &costs)?;

    enum Entry {
        Na,
        NoMatch,
        Matched(Vec<i32>, Vec<i32>),
    }

    let mut entries = Vec::with_capacity(n);
    let mut pm = vec![Match::UNSET; nmatch];
    for i in 0..n {
        let (is_na, s_bytes, s_wide) = {
            let c = text.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
            if c == cx.na_string() {
                (true, Vec::new(), None)
            } else if use_wide {
                (false, Vec::new(), Some(char_to_wide(c, loc)))
            } else {
                (false, c.bytes().to_vec(), None)
            }
        };
        if is_na {
            entries.push(Entry::Na);
            continue;
        }
        pm.fill(Match::UNSET);
        let res = if let Some(ref w) = s_wide {
            re.aexec_wide(w, &mut pm, &params, 0)
        } else {
            re.aexec_bytes(&s_bytes, &mut pm, &params, 0)
        };
        match res {
            Ok(Some(_)) => {
                let starts: Vec<i32> = pm.iter().map(|m| m.so + 1).collect();
                let lens: Vec<i32> = pm.iter().map(|m| m.eo - m.so).collect();
                entries.push(Entry::Matched(starts, lens));
            }
            Ok(None) => entries.push(Entry::NoMatch),
            Err(e) => return Err(Report::default().finish::<()>(cx, call, Err(exec_fail(e))).unwrap_err()),
        }
    }

    cx.build(out, |cx| {
        let ml_sym = cx.install(b"match.length")?;
        let ub_sym = cx.install(b"useBytes")?;
        let mut ans = cx.alloc_vector::<Ref<'_>>(n)?;
        for (i, e) in entries.iter().enumerate() {
            let elt = match e {
                Entry::Na => {
                    let mut v = cx.alloc_copy(&[i32::MIN])?;
                    let ml = cx.alloc_copy(&[i32::MIN])?;
                    let mut a = Attrs::new();
                    a.install(Attr { tag: ml_sym, value: ml.finish().into() });
                    a.apply(cx, &mut v)?;
                    v.finish().into()
                }
                Entry::NoMatch => {
                    let mut v = cx.alloc_copy(&[-1i32])?;
                    let ml = cx.alloc_copy(&[-1i32])?;
                    let mut a = Attrs::new();
                    a.install(Attr { tag: ml_sym, value: ml.finish().into() });
                    a.apply(cx, &mut v)?;
                    v.finish().into()
                }
                Entry::Matched(starts, lens) => {
                    let mut v = cx.alloc_copy(starts)?;
                    let ml = cx.alloc_copy(lens)?;
                    let mut a = Attrs::new();
                    a.install(Attr { tag: ml_sym, value: ml.finish().into() });
                    if use_bytes {
                        let ub = cx.alloc_copy(&[Lgl(1)])?;
                        a.install(Attr { tag: ub_sym, value: ub.finish().into() });
                    }
                    a.apply(cx, &mut v)?;
                    v.finish().into()
                }
            };
            ans.set(i, elt);
        }
        Ok(ans.finish().into())
    })
}

/// Fixed binary search in `text[offset..]`; `None` = no match.
// R: grep.c:fgrepraw1
fn fgrepraw1(pat: &[u8], text: &[u8], offset: usize) -> Option<usize> {
    let n = text.len();
    let nc = pat.len();
    if n < nc || offset > n - nc {
        return None;
    }
    (offset..=n - nc).find(|&i| &text[i..i + nc] == pat)
}

/// `.Internal(grepRaw(pattern, x, offset, ignore.case, fixed, value, all, invert))`.
// R: grep.c:do_grepraw
pub fn do_grepraw(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("grepRaw", true).check_arity(cx, call, args)?;
    let (offset_i, w) = crate::coerce::vector::as_integer(cx, args.get(cx, 2)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    let igcase = crate::util::as_bool2(cx, call, args.root(3))?;
    let fixed = crate::util::as_bool2(cx, call, args.root(4))?;
    let value = crate::util::as_bool2(cx, call, args.root(5))?;
    let all = crate::util::as_bool2(cx, call, args.root(6))?;
    let mut invert = crate::util::as_bool2(cx, call, args.root(7))?;

    if fixed && igcase {
        cx.warning("argument 'ignore.case = TRUE' will be ignored")?;
    }
    if invert && !value {
        cx.warning("argument 'invert = TRUE' will be ignored")?;
        invert = false;
    }
    if offset_i < 1 {
        return Err(cx.error("invalid 'offset' argument"));
    }
    let pat_root = args.root(0);
    let text_root = args.root(1);
    let pat: Vec<u8> = match pat_root.bind(cx).view() {
        View::Raw(v) => (0..v.len()).map(|i| v.get(i)).collect(),
        _ => return Err(cx.error("invalid 'pattern' argument")),
    };
    let text: Vec<u8> = match text_root.bind(cx).view() {
        View::Raw(v) => (0..v.len()).map(|i| v.get(i)).collect(),
        _ => return Err(cx.error("invalid 'text' argument")),
    };
    let mut offset = offset_i as usize;
    if offset > text.len() {
        return cx.build(out, |cx| Ok(cx.alloc_vector::<i32>(0)?.finish().into()));
    }
    offset -= 1;

    if fixed {
        if pat.is_empty() {
            return cx.build(out, |cx| {
                if value {
                    if all {
                        Ok(cx.alloc_vector::<Ref<'_>>(0)?.finish().into())
                    } else {
                        Ok(cx.alloc_vector::<u8>(0)?.finish().into())
                    }
                } else {
                    Ok(cx.alloc_vector::<i32>(0)?.finish().into())
                }
            });
        }
        if !all {
            let res = fgrepraw1(&pat, &text, offset);
            if invert {
                let Some(pos) = res else {
                    if value {
                        out.set(cx, text_root.bind(cx));
                        return Ok(());
                    }
                    return cx.build_scalar(out, 1i32);
                };
                if !value {
                    return cx.build_scalar(out, (if pos == 0 { pat.len() } else { 0 } + 1) as i32);
                }
                let mut piece = Vec::with_capacity(text.len() - pat.len());
                piece.extend_from_slice(&text[..pos]);
                piece.extend_from_slice(&text[pos + pat.len()..]);
                return cx.build(out, |cx| Ok(cx.alloc_copy(&piece)?.finish().into()));
            }
            let Some(pos) = res else {
                return cx.build(out, |cx| {
                    if value {
                        Ok(cx.alloc_vector::<u8>(0)?.finish().into())
                    } else {
                        Ok(cx.alloc_vector::<i32>(0)?.finish().into())
                    }
                });
            };
            if !value {
                return cx.build_scalar(out, (pos + 1) as i32);
            }
            out.set(cx, pat_root.bind(cx));
            return Ok(());
        } else {
            let mut matches = Vec::new();
            while offset < text.len() {
                let Some(pos) = fgrepraw1(&pat, &text, offset) else {
                    break;
                };
                matches.push(pos);
                offset = pos + pat.len();
            }
            if value {
                if invert {
                    if matches.is_empty() {
                        out.set(cx, text_root.bind(cx));
                        return Ok(());
                    }
                    let mut pieces: Vec<&[u8]> = Vec::with_capacity(matches.len() + 1);
                    let mut pos = 0usize;
                    for &m in &matches {
                        pieces.push(&text[pos..m]);
                        pos = m + pat.len();
                    }
                    pieces.push(&text[pos..]);
                    return cx.build(out, |cx| {
                        let mut ans = cx.alloc_vector::<Ref<'_>>(pieces.len())?;
                        for (i, p) in pieces.iter().enumerate() {
                            ans.set(i, cx.alloc_copy(p)?.finish().into());
                        }
                        Ok(ans.finish().into())
                    });
                }
                return cx.build(out, |cx| {
                    let mut ans = cx.alloc_vector::<Ref<'_>>(matches.len())?;
                    for i in 0..matches.len() {
                        ans.set(i, pat_root.bind(cx));
                    }
                    Ok(ans.finish().into())
                });
            }
            let mut dst = cx.alloc_rooted::<i32>(matches.len())?;
            for (i, &m) in matches.iter().enumerate() {
                dst.as_mut_slice()[i] = (m + 1) as i32;
            }
            let c = dst.cx();
            out.set(c, dst.finish());
            return Ok(());
        }
    }

    // Regex mode via TRE bytes (`tre_regncompb` + `tre_regnexecb`).
    let mut cflags = tre::REG_EXTENDED;
    if igcase {
        cflags |= tre::REG_ICASE;
    }
    let re = match Regex::new_bytes(&pat, cflags, ctype(cx.locale())) {
        Ok(r) => r,
        Err(tre::Error::Status(s)) => {
            return Err(cx.error(&format!("invalid regular expression, reason '{}'", s.message())));
        }
        Err(e) => return Err(Report::default().finish::<()>(cx, call, Err(exec_fail(e))).unwrap_err()),
    };
    let _ = tre_comp_native; // keep import tidy if needed

    if !all {
        let mut pm = [Match::UNSET];
        let matched = match re.exec_bytes_n(&text[offset..], &mut pm, 0) {
            Ok(b) => b,
            Err(e) => return Err(Report::default().finish::<()>(cx, call, Err(exec_fail(e))).unwrap_err()),
        };
        if value {
            if !matched || pm[0].eo == pm[0].so {
                if invert {
                    out.set(cx, text_root.bind(cx));
                    return Ok(());
                }
                return cx.build(out, |cx| Ok(cx.alloc_vector::<u8>(0)?.finish().into()));
            }
            let so = pm[0].so as usize;
            let eo = pm[0].eo as usize;
            let piece = if invert {
                let mut v = Vec::with_capacity(text.len() - (eo - so));
                v.extend_from_slice(&text[..so]);
                if eo < text.len() {
                    v.extend_from_slice(&text[eo..]);
                }
                v
            } else {
                text[offset + so..offset + eo].to_vec()
            };
            return cx.build(out, |cx| Ok(cx.alloc_copy(&piece)?.finish().into()));
        }
        if matched {
            return cx.build_scalar(out, (pm[0].so as usize + 1 + offset) as i32);
        }
        return cx.build(out, |cx| Ok(cx.alloc_vector::<i32>(0)?.finish().into()));
    }

    // all = TRUE
    let mut matches: Vec<(usize, usize)> = Vec::new();
    let mut eflags = 0i32;
    loop {
        let mut pm = [Match::UNSET];
        let matched = match re.exec_bytes_n(&text[offset..], &mut pm, eflags) {
            Ok(b) => b,
            Err(e) => return Err(Report::default().finish::<()>(cx, call, Err(exec_fail(e))).unwrap_err()),
        };
        if !matched {
            break;
        }
        if matches.is_empty() {
            eflags |= tre::REG_NOTBOL;
        }
        let so = pm[0].so as usize;
        let eo = pm[0].eo as usize;
        matches.push((offset + so, eo - so));
        offset += eo;
        if eo == 0 {
            let mut infinite_match = true;
            if matches.len() == 1 {
                let mut pm2 = [Match::UNSET];
                if let Ok(m2) = re.exec_bytes_n(&text[offset..], &mut pm2, eflags)
                    && (!m2 || pm2[0].eo != 0)
                {
                    infinite_match = false;
                }
            }
            if infinite_match {
                cx.warning("pattern matches an empty string infinitely, returning first match only")?;
            }
            break;
        }
        if offset >= text.len() {
            break;
        }
    }

    if value {
        if invert {
            let mut pieces: Vec<&[u8]> = Vec::with_capacity(matches.len() + 1);
            let mut inv_start = 0usize;
            for &(m_start, m_len) in &matches {
                pieces.push(&text[inv_start..m_start]);
                inv_start = m_start + m_len;
            }
            pieces.push(&text[inv_start..]);
            return cx.build(out, |cx| {
                let mut ans = cx.alloc_vector::<Ref<'_>>(pieces.len())?;
                for (i, p) in pieces.iter().enumerate() {
                    ans.set(i, cx.alloc_copy(p)?.finish().into());
                }
                Ok(ans.finish().into())
            });
        }
        return cx.build(out, |cx| {
            let mut ans = cx.alloc_vector::<Ref<'_>>(matches.len())?;
            for (i, &(m_start, m_len)) in matches.iter().enumerate() {
                ans.set(i, cx.alloc_copy(&text[m_start..m_start + m_len])?.finish().into());
            }
            Ok(ans.finish().into())
        });
    }

    let mut dst = cx.alloc_rooted::<i32>(matches.len())?;
    for (i, &(m_start, _)) in matches.iter().enumerate() {
        dst.as_mut_slice()[i] = (m_start + 1) as i32;
    }
    let c = dst.cx();
    out.set(c, dst.finish());
    Ok(())
}

/// `.Internal(pcre_config())`: PCRE2 capabilities.
// R: grep.c:do_pcre_config
pub fn do_pcre_config(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("pcre_config", true).check_arity(cx, call, args)?;
    let jit = i32::from(pcre2::is_jit_available());
    let vals = [Lgl(1), Lgl(1), Lgl(jit), Lgl(0)];
    const NAMES: [&[u8]; 4] = [b"UTF-8", b"Unicode properties", b"JIT", b"stack"];
    cx.build(out, |cx| {
        let mut ans = cx.alloc_copy(&vals)?;
        let mut nm = cx.alloc_vector::<Char<'_>>(4)?;
        for (i, n) in NAMES.iter().enumerate() {
            nm.set(i, cx.mk_char(n, Encoding::Native)?);
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}
