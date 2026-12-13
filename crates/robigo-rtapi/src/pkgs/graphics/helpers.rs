//! Shared helpers for pure-Rust `graphics` routines:
//! - Safe C-ABI trampolines (`call_c_with`) for calling C `DevDesc` / `GE*` hooks
//! - Pairlist traversal, SEXP coercion & extraction, vector builders
//! - `isNAcol`, `FixupCol`, `FixupLty`, `FixupLwd`, `FixupVFont`, `labelformat`

use crate::graphics::abi::{LTY_BLANK, R_TRANWHITE, r_transparent};
use crate::graphics::colors_patterns::{call_col2name, call_rgb_par3, call_str2col};
use crate::graphics::engine::ge_lty_par_impl;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cons, Cx, Encoding, Lgl, RResult, Ref, Ret6, Root, Sexp, View};
use std::ffi::{CStr, CString, c_int, c_uint, c_void};

/// Call a C-ABI trampoline `f(&payload, &mut out)` through `cx.call_native6`,
/// keeping C's scan segment open and catching any `Rf_error` `longjmp`.
///
/// # Safety
/// `f` must not unwind (except via R's `longjmp`), must hold nothing to drop
/// across any C call that may `longjmp`, and must write `out` before returning.
pub(crate) unsafe fn call_c_with<P: Copy, R: Copy>(
    cx: &mut Cx,
    payload: P,
    f: unsafe extern "C" fn(*const P, *mut R),
) -> RResult<R> {
    let mut out = std::mem::MaybeUninit::<R>::uninit();
    // SAFETY: `payload` and `out` are stack-allocated and live across the call.
    unsafe {
        cx.call_native6(
            f as *const c_void,
            [&payload as *const P as usize, out.as_mut_ptr() as usize, 0, 0, 0, 0],
            0,
            Ret6::Word,
        )?;
        Ok(out.assume_init())
    }
}

#[inline]
pub(crate) fn sexp_type(r: Ref<'_>) -> u8 {
    // SAFETY: `r` is a live `Ref` of this isolate.
    unsafe { r.sexp().typ() }
}

#[inline]
pub(crate) fn is_nil(r: Ref<'_>) -> bool {
    sexp_type(r) == NILSXP
}

#[inline]
pub(crate) fn as_real(cx: &mut Cx, r: Root<'_>) -> RResult<f64> {
    Ok(robigo_rtbuiltins::coerce::vector::as_real(cx, r.bind(cx)).map_err(|m| cx.error_bytes(&m))?.0)
}

#[inline]
pub(crate) fn as_integer(cx: &mut Cx, r: Root<'_>) -> RResult<i32> {
    Ok(robigo_rtbuiltins::coerce::vector::as_integer(cx, r.bind(cx)).map_err(|m| cx.error_bytes(&m))?.0)
}

#[inline]
pub(crate) fn as_logical(cx: &Cx, r: Ref<'_>) -> i32 {
    robigo_rtbuiltins::coerce::vector::as_logical(cx, r)
}

#[inline]
pub(crate) fn warn(cx: &mut Cx, msg: &str) -> RResult<()> {
    robigo_rt::conditions::warning_hook(cx, None, msg.as_bytes())
}

#[inline]
pub(crate) fn sym_bytes<'g>(cx: &'g Cx, r: Ref<'g>) -> Option<&'g [u8]> {
    match r.view() {
        View::Sym(s) => Some(s.name(cx).bytes()),
        _ => None,
    }
}

pub(crate) fn read_opt_strings(cx: &Cx, x: Root<'_>) -> Vec<Option<String>> {
    let Some(sv) = x.bind(cx).as_vector::<Char<'_>>() else {
        return Vec::new();
    };
    (0..sv.len())
        .map(|i| {
            let ch = sv.get(i);
            (ch != cx.na_string()).then(|| String::from_utf8_lossy(ch.bytes()).into_owned())
        })
        .collect()
}

pub(crate) fn as_cons(r: Ref<'_>) -> Option<Cons<'_>> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => Some(c),
        _ => None,
    }
}

/// Skip the first element of a pairlist and return the cdr as a `Root`.
pub(crate) fn cdr_root<'s>(cx: &Cx, s: robigo_rtcore::Scope<'s>, args: Root<'_>) -> Root<'s> {
    let next = as_cons(args.bind(cx)).map_or_else(|| cx.nil(), |c| c.cdr());
    s.root(cx, next)
}

pub(crate) fn car_root<'s>(cx: &Cx, s: robigo_rtcore::Scope<'s>, list: Root<'_>) -> Root<'s> {
    let v = as_cons(list.bind(cx)).map_or_else(|| cx.nil(), |c| c.car());
    s.root(cx, v)
}

pub(crate) fn list_len(cx: &Cx, list: Root<'_>) -> usize {
    let mut n = 0usize;
    let mut cur = list.bind(cx);
    while let Some(c) = as_cons(cur) {
        n += 1;
        cur = c.cdr();
    }
    n
}

pub(crate) fn coerce_to_real<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, x, REALSXP, o))
}

pub(crate) fn coerce_to_int<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, x, INTSXP, o))
}

pub(crate) fn coerce_to_str<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, x, STRSXP, o))
}

pub(crate) fn coerce_to_lgl<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, x, LGLSXP, o))
}

pub(crate) fn read_f64_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<f64>> {
    cx.scope(|cx, s| {
        let r = coerce_to_real(cx, s, x)?;
        let rv = r.bind(cx).as_vector::<f64>().expect("real");
        Ok((0..rv.len()).map(|i| rv.get(i)).collect())
    })
}

pub(crate) fn read_i32_vec(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<i32>> {
    cx.scope(|cx, s| {
        let r = coerce_to_int(cx, s, x)?;
        let iv = r.bind(cx).as_vector::<i32>().expect("int");
        Ok((0..iv.len()).map(|i| iv.get(i)).collect())
    })
}

pub(crate) fn mk_real_root<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, vals: &[f64]) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(vals)?.finish().into())))
}

pub(crate) fn mk_int_root<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, vals: &[i32]) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(vals)?.finish().into())))
}

pub(crate) fn mk_lgl_root<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, vals: &[Lgl]) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(vals)?.finish().into())))
}

pub(crate) fn mk_raw_root<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, bytes: &[u8]) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(bytes)?.finish().into())))
}

pub(crate) fn mk_real_vec(cx: &mut Cx, vals: &[f64]) -> RResult<Sexp> {
    cx.scope(|cx, s| Ok(mk_real_root(cx, s, vals)?.bind(cx).sexp()))
}

pub(crate) fn mk_int_vec(cx: &mut Cx, vals: &[i32]) -> RResult<Sexp> {
    cx.scope(|cx, s| Ok(mk_int_root(cx, s, vals)?.bind(cx).sexp()))
}

pub(crate) fn mk_lgl_vec(cx: &mut Cx, vals: &[Lgl]) -> RResult<Sexp> {
    cx.scope(|cx, s| Ok(mk_lgl_root(cx, s, vals)?.bind(cx).sexp()))
}

pub(crate) fn mk_lgl_scalar(cx: &mut Cx, val: i32) -> RResult<Sexp> {
    mk_lgl_vec(cx, &[Lgl(val)])
}

pub(crate) fn mk_string(cx: &mut Cx, s_bytes: &[u8]) -> RResult<Sexp> {
    cx.scope(|cx, s| {
        let r = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(s_bytes, Encoding::Native)))?;
        Ok(r.bind(cx).sexp())
    })
}

pub(crate) fn mk_str_vec<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, items: &[Option<&[u8]>]) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let mut sv = cx.alloc_vector::<Char<'_>>(items.len())?;
            for (i, item) in items.iter().enumerate() {
                let ch = match item {
                    Some(b) => cx.mk_char(b, Encoding::Native)?,
                    None => cx.na_string(),
                };
                sv.set(i, ch);
            }
            Ok(sv.finish().into())
        })
    })
}

pub(crate) fn mk_pairlist<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, items: &[Root<'_>]) -> RResult<Root<'s>> {
    let mut list = s.root(cx, cx.nil());
    for item in items.iter().rev() {
        list = s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(item.bind(cx), list.bind(cx))))?;
    }
    Ok(list)
}

pub(crate) fn mk_named_list<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    items: &[(&[u8], Root<'_>)],
) -> RResult<Root<'s>> {
    let list = s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let mut lv = cx.alloc_vector::<Ref<'_>>(items.len())?;
            for (i, (_, val)) in items.iter().enumerate() {
                lv.set(i, val.bind(cx));
            }
            Ok(lv.finish().into())
        })
    })?;
    let name_opts: Vec<Option<&[u8]>> = items.iter().map(|(n, _)| Some(*n)).collect();
    let nms = mk_str_vec(cx, s, &name_opts)?;
    robigo_rtbuiltins::attrib::set::set_attrib(cx, list, b"names", nms)?;
    Ok(list)
}

pub(crate) fn col2name_string(cx: &mut Cx, col: c_uint) -> RResult<String> {
    let p = call_col2name(cx, col)?;
    if p.is_null() {
        return Ok(String::new());
    }
    // SAFETY: `col2name` returns a NUL-terminated C string.
    Ok(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

#[allow(dead_code)]
pub(crate) fn str2col_bytes(cx: &mut Cx, bytes: &[u8]) -> RResult<c_uint> {
    let cs = CString::new(bytes).map_err(|_| cx.error("embedded nul in color string"))?;
    call_str2col(cx, cs.as_ptr())
}

pub(crate) fn rgb_par3(cx: &mut Cx, x: Root<'_>, idx: c_int, bg: c_uint) -> RResult<c_uint> {
    let xs = x.bind(cx).sexp();
    call_rgb_par3(cx, xs, idx, bg)
}

/// `par.c:isNAcol(SEXP col, int index, int ncol)`.
// R: par.c:isNAcol
pub(crate) fn is_na_col(cx: &Cx, col: Root<'_>, index: usize, ncol: usize) -> bool {
    if ncol == 0 {
        return true;
    }
    let idx = index % ncol;
    let r = col.bind(cx);
    if is_nil(r) {
        return true;
    }
    if let Some(iv) = r.as_vector::<i32>() {
        return iv.get(idx) == robigo_heap::NA_INTEGER;
    }
    if let Some(rv) = r.as_vector::<f64>() {
        return !rv.get(idx).is_finite();
    }
    if let Some(lv) = r.as_vector::<Lgl>() {
        return lv.get(idx).0 == robigo_heap::NA_INTEGER;
    }
    if let Some(sv) = r.as_vector::<Char<'_>>() {
        let ch = sv.get(idx);
        return ch == cx.na_string() || ch.bytes() == b"NA";
    }
    false
}

/// `plot.c:FixupCol(SEXP param, unsigned int dflt)`.
// R: plot.c:FixupCol
pub(crate) fn fixup_col(cx: &mut Cx, param: Root<'_>, dflt: c_uint) -> RResult<Vec<c_uint>> {
    let r = param.bind(cx);
    if is_nil(r) {
        return Ok(vec![dflt]);
    }
    let n = r.len().unwrap_or(0);
    if n == 0 {
        return Ok(vec![dflt]);
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        if is_na_col(cx, param, i, n) {
            out.push(R_TRANWHITE);
        } else {
            out.push(rgb_par3(cx, param, i as c_int, R_TRANWHITE)?);
        }
    }
    Ok(out)
}

/// `plot.c:FixupLty(SEXP param, int dflt)`.
// R: plot.c:FixupLty
pub(crate) fn fixup_lty(cx: &mut Cx, param: Root<'_>, dflt: c_int) -> RResult<Vec<c_int>> {
    let (is_null_r, n, ty) = {
        let r = param.bind(cx);
        (is_nil(r), r.len().unwrap_or(0), sexp_type(r))
    };
    if is_null_r || n == 0 {
        return Ok(vec![dflt]);
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let is_na = {
            let r = param.bind(cx);
            match ty {
                INTSXP => r.as_vector::<i32>().is_some_and(|v| v.get(i) == robigo_heap::NA_INTEGER),
                REALSXP => r.as_vector::<f64>().is_some_and(|v| !v.get(i).is_finite()),
                LGLSXP => r.as_vector::<Lgl>().is_some_and(|v| v.get(i).0 == robigo_heap::NA_INTEGER),
                STRSXP => r.as_vector::<Char<'_>>().is_some_and(|v| v.get(i) == cx.na_string()),
                _ => false,
            }
        };
        if is_na {
            out.push(LTY_BLANK);
        } else {
            out.push(ge_lty_par_impl(cx, param, i as c_int)?);
        }
    }
    Ok(out)
}

/// `plot.c:FixupLwd(SEXP param, double dflt)`.
// R: plot.c:FixupLwd
pub(crate) fn fixup_lwd(cx: &mut Cx, param: Root<'_>, dflt: f64) -> RResult<Vec<f64>> {
    let r = param.bind(cx);
    if is_nil(r) {
        return Ok(vec![dflt]);
    }
    let n = r.len().unwrap_or(0);
    if n == 0 {
        return Ok(vec![dflt]);
    }
    let vals = read_f64_vec(cx, param)?;
    Ok(vals.into_iter().map(|w| if w.is_finite() && w >= 0.0 { w } else { dflt }).collect())
}

/// `plot.c:FixupPch(SEXP param, int dflt)`.
// R: plot.c:FixupPch
pub(crate) fn fixup_pch(cx: &mut Cx, param: Root<'_>, dflt: c_int) -> RResult<Vec<c_int>> {
    let r = param.bind(cx);
    if is_nil(r) {
        return Ok(vec![dflt]);
    }
    let n = r.len().unwrap_or(0);
    if n == 0 {
        return Ok(vec![dflt]);
    }
    if sexp_type(r) == LGLSXP {
        let mut out = Vec::with_capacity(n);
        let lv = r.as_vector::<Lgl>().unwrap();
        for i in 0..n {
            if lv.get(i).0 == robigo_heap::NA_INTEGER {
                out.push(robigo_heap::NA_INTEGER);
            } else {
                return Err(cx.error("only NA allowed in logical plotting symbol"));
            }
        }
        return Ok(out);
    }
    if sexp_type(r) == STRSXP {
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let ch_sexp = r.as_vector::<Char<'_>>().unwrap().get(i);
            if ch_sexp == cx.na_string() {
                out.push(robigo_heap::NA_INTEGER);
            } else {
                let bytes = ch_sexp.bytes();
                if bytes.is_empty() {
                    out.push(robigo_heap::NA_INTEGER);
                } else if bytes[0] < 128 {
                    out.push(bytes[0] as c_int);
                } else if let Ok(st) = std::str::from_utf8(bytes)
                    && let Some(c) = st.chars().next()
                {
                    out.push(-(c as c_int));
                } else {
                    return Err(cx.error("invalid multibyte char in pch=\"c\""));
                }
            }
        }
        return Ok(out);
    }
    if sexp_type(r) == VECSXP {
        let mut out = Vec::with_capacity(n);
        let lv = r.as_vector::<Ref<'_>>().unwrap();
        for i in 0..n {
            let elt = lv.get(i);
            if sexp_type(elt) == STRSXP {
                if let Some(sv) = elt.as_vector::<Char<'_>>()
                    && !sv.is_empty()
                    && sv.get(0) != cx.na_string()
                {
                    let b = sv.get(0).bytes();
                    if b.is_empty() {
                        out.push(robigo_heap::NA_INTEGER);
                    } else if b[0] < 128 {
                        out.push(b[0] as c_int);
                    } else if let Ok(st) = std::str::from_utf8(b)
                        && let Some(c) = st.chars().next()
                    {
                        out.push(-(c as c_int));
                    } else {
                        out.push(robigo_heap::NA_INTEGER);
                    }
                } else {
                    out.push(robigo_heap::NA_INTEGER);
                }
            } else {
                match robigo_rtbuiltins::coerce::vector::as_integer(cx, elt) {
                    Ok((v, _)) => out.push(v),
                    Err(m) => return Err(cx.error_bytes(&m)),
                }
            }
        }
        return Ok(out);
    }
    read_i32_vec(cx, param)
}

/// `plot.c:FixupCex(SEXP param, double dflt)`.
// R: plot.c:FixupCex
pub(crate) fn fixup_cex(cx: &mut Cx, param: Root<'_>, dflt: f64) -> RResult<Vec<f64>> {
    let r = param.bind(cx);
    if is_nil(r) {
        return Ok(vec![dflt]);
    }
    let n = r.len().unwrap_or(0);
    if n == 0 {
        return Ok(vec![dflt]);
    }
    let vals = read_f64_vec(cx, param)?;
    Ok(vals.into_iter().map(|v| if v.is_finite() && v > 0.0 { v } else { f64::NAN }).collect())
}

/// `plot.c:FixupFont(SEXP param, int dflt)`.
// R: plot.c:FixupFont
pub(crate) fn fixup_font(cx: &mut Cx, param: Root<'_>, dflt: c_int) -> RResult<Vec<c_int>> {
    let r = param.bind(cx);
    if is_nil(r) {
        return Ok(vec![dflt]);
    }
    let n = r.len().unwrap_or(0);
    if n == 0 {
        return Ok(vec![dflt]);
    }
    let vals = read_i32_vec(cx, param)?;
    Ok(vals.into_iter().map(|f| if f == robigo_heap::NA_INTEGER || !(1..=5).contains(&f) { dflt } else { f }).collect())
}

/// `plot.c:FixupVFont(SEXP vfont)` -> `Option<(i32, i32)>` (`typeface`, `fontindex`).
// R: plot.c:FixupVFont
pub(crate) fn fixup_vfont(cx: &mut Cx, vfont: Root<'_>) -> RResult<Option<(c_int, c_int)>> {
    let r = vfont.bind(cx);
    if is_nil(r) {
        return Ok(None);
    }
    let vals = read_i32_vec(cx, vfont)?;
    if vals.len() != 2 {
        return Err(cx.error("invalid 'vfont' value"));
    }
    let tf = vals[0];
    let fi = vals[1];
    if tf == robigo_heap::NA_INTEGER || fi == robigo_heap::NA_INTEGER || tf < 0 || fi < 1 {
        return Err(cx.error("invalid 'vfont' value"));
    }
    Ok(Some((tf, fi)))
}

/// `plot.c:labelformat(SEXP labels)`.
// R: plot.c:labelformat
pub(crate) fn label_format<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, labels: Root<'_>) -> RResult<Root<'s>> {
    let r = labels.bind(cx);
    if matches!(sexp_type(r), STRSXP | EXPRSXP | LANGSXP | SYMSXP) {
        return Ok(s.root(cx, r));
    }
    if let Some(rv) = r.as_vector::<f64>() {
        let n = rv.len();
        let vals: Vec<f64> = (0..n).map(|i| rv.get(i)).collect();
        let owned: Vec<Option<String>> = vals
            .iter()
            .map(|&v| {
                if v.is_nan() {
                    None
                } else if !v.is_finite() {
                    Some(if v.is_sign_positive() { "Inf".into() } else { "-Inf".into() })
                } else {
                    Some(format_axis_real(v))
                }
            })
            .collect();
        let slices: Vec<Option<&[u8]>> = owned.iter().map(|o| o.as_deref().map(|st| st.as_bytes())).collect();
        return mk_str_vec(cx, s, &slices);
    }
    coerce_to_str(cx, s, labels)
}

fn format_axis_real(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let abs = v.abs();
    if !(1e-4..1e5).contains(&abs) {
        let s = format!("{v:.6e}");
        if let Some((mant, exp)) = s.split_once('e') {
            let mant = mant.trim_end_matches('0').trim_end_matches('.');
            let exp_i: i32 = exp.parse().unwrap_or(0);
            return format!("{mant}e{exp_i:+03}");
        }
        return s;
    }
    let s = format!("{v:.7}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

#[allow(dead_code)]
#[inline]
pub(crate) fn is_transparent_col(col: c_uint) -> bool {
    r_transparent(col as c_int)
}
