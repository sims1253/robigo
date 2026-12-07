//! Pure-Rust port of GNU R 4.6.2's LOESS, smoothing spline (`sbart`), and PORT
//! optimizer (`port.c`) C routines, backed by `crate::stats_kernels::*`:
//! - `loessc.c` (`loess_raw`, `loess_dfit`, `loess_dfitse`, `loess_ifit`, `loess_ise`)
//! - `sbart.c` (`sbart` — delegated directly to `crate::stats_kernels::splines::sbart` / `rbart`)
//! - `port.c` (`port_ivset`, `port_nlminb`, `port_nlsb`)

use super::helpers::{
    alloc_real_root, as_int, as_real, coerce_real_vec, get_list_element, install_root, read_int_vec, read_real_vec,
};
use crate::stats_kernels::loess::{
    LoessCallbacks, ehg169, ehg196, loesswarn_message, lowesa, lowesb, lowesc, lowesd, lowese, lowesf, lowesl,
};
use crate::stats_kernels::port::{PortCallbacks, divset, nlminb_iterate, nlsb_iterate};
use robigo_rtcore::types::{BUILTINSXP, CLOSXP, ENVSXP, INTSXP, LGLSXP, NILSXP, REALSXP, SPECIALSXP, VECSXP};
use robigo_rtcore::{Cx, RError, RResult, Root, Scope, Sexp};
use std::ffi::c_int;

// =========================================================================
// loessc.c: LoessWs + loess_raw, loess_dfit, loess_dfitse, loess_ifit, loess_ise
// =========================================================================

const GAUSSIAN: i32 = 1;
const SYMMETRIC: i32 = 0;

struct CxLoessCallbacks<'a> {
    cx: &'a mut Cx,
    err: Option<RError>,
}

impl CxLoessCallbacks<'_> {
    fn warn(&mut self, msg: &str) {
        if self.err.is_none()
            && let Err(e) = self.cx.warning(msg)
        {
            self.err = Some(e);
        }
    }
}

impl LoessCallbacks for CxLoessCallbacks<'_> {
    fn warn_code(&mut self, code: i32) {
        let msg = loesswarn_message(code);
        if msg.is_empty() {
            self.warn(&format!("Assert failed; error code {code}\n"));
        } else {
            self.warn(msg);
        }
    }

    fn warn_ints(&mut self, prefix: &str, vals: &[i32]) {
        let mut msg = String::from(prefix);
        for &v in vals {
            msg.push_str(&format!(" {v}"));
        }
        msg.push('\n');
        self.warn(&msg);
    }

    fn warn_reals(&mut self, prefix: &str, vals: &[f64]) {
        let mut msg = String::from(prefix);
        for &v in vals {
            msg.push(' ');
            msg.push_str(&format_g5(v));
        }
        msg.push('\n');
        self.warn(&msg);
    }
}

/// Format `v` identically to C `snprintf(..., "%.5g", v)` (used by `loessc.c:ehg184a`).
fn format_g5(v: f64) -> String {
    if v.is_nan() {
        return String::from(if v.is_sign_negative() { "-nan" } else { "nan" });
    }
    if v.is_infinite() {
        return String::from(if v.is_sign_negative() { "-inf" } else { "inf" });
    }
    if v == 0.0 {
        return String::from(if v.is_sign_negative() { "-0" } else { "0" });
    }
    let sci = format!("{v:.4e}");
    let (mant, exp_str) = sci.split_once('e').unwrap();
    let exp: i32 = exp_str.parse().unwrap();
    let (sign, unsigned_mant) = match mant.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mant),
    };
    let digits: String = unsigned_mant.chars().filter(|&c| c != '.').collect();
    if (-4..5).contains(&exp) {
        if exp < 0 {
            let zeros = (-exp - 1) as usize;
            let frac = format!("{}{digits}", "0".repeat(zeros));
            let frac = frac.trim_end_matches('0');
            format!("{sign}0.{frac}")
        } else {
            let int_len = (exp + 1) as usize;
            let int_part = &digits[..int_len];
            let frac_part = digits[int_len..].trim_end_matches('0');
            if frac_part.is_empty() { format!("{sign}{int_part}") } else { format!("{sign}{int_part}.{frac_part}") }
        }
    } else {
        let frac = digits[1..].trim_end_matches('0');
        let exp_sign = if exp < 0 { '-' } else { '+' };
        let exp_abs = exp.unsigned_abs();
        if frac.is_empty() {
            format!("{sign}{}e{exp_sign}{exp_abs:02}", &digits[..1])
        } else {
            format!("{sign}{}.{frac}e{exp_sign}{exp_abs:02}", &digits[..1])
        }
    }
}

/// Replaces `loessc.c`'s globals (`iv`, `liv`, `lv`, `tau`, `v`) with a stack-owned struct.
struct LoessWs {
    iv: Vec<i32>,
    v: Vec<f64>,
    tau: usize,
}

impl LoessWs {
    // R: stats/src/loessc.c:loess_workspace
    #[allow(clippy::too_many_arguments)]
    fn new(
        cx: &mut Cx,
        d: usize,
        n: usize,
        span: f64,
        degree: i32,
        nonparametric: i32,
        drop_square: &[i32],
        sum_drop_sqr: i32,
        set_lf: bool,
    ) -> RResult<Self> {
        let nvmax = 200usize.max(n);
        let nf_i = (n as f64 * span + 1e-5).floor() as i32;
        let nf = (n as i32).min(nf_i);
        if nf <= 0 {
            return Err(cx.error("span is too small"));
        }
        let nf = nf as usize;
        let tau0 = if degree > 1 { (d + 2) * (d + 1) / 2 } else { d + 1 };
        let tau = (tau0 as i32 - sum_drop_sqr).max(0) as usize;
        let mut dlv = 50.0 + (3 * d + 3) as f64 * nvmax as f64 + n as f64 + (tau0 as f64 + 2.0) * nf as f64;
        let mut dliv = 50.0 + (robigo_numerics::r_pow_di(2.0, d as i32) + 4.0) * nvmax as f64 + 2.0 * n as f64;
        if set_lf {
            dlv += (d + 1) as f64 * nf as f64 * nvmax as f64;
            dliv += nf as f64 * nvmax as f64;
        }
        if dlv >= i32::MAX as f64 || dliv >= i32::MAX as f64 {
            let suffix = if set_lf { " probably because of setting 'se = TRUE'" } else { "" };
            return Err(cx.error(&format!("workspace required ({:.0}) is too large{suffix}.", dlv.max(dliv))));
        }
        let lv = dlv as usize;
        let liv = dliv as usize;
        let mut iv = vec![0i32; liv];
        let mut v = vec![0.0f64; lv];

        let mut cb = CxLoessCallbacks { cx, err: None };
        lowesd(&mut iv, liv, lv, &mut v, d, n, span, degree, nf, nvmax, set_lf, &mut cb);
        if let Some(e) = cb.err {
            return Err(e);
        }
        iv[32] = nonparametric;
        iv[40..(d + 40)].copy_from_slice(&drop_square[..d]);
        Ok(Self { iv, v, tau })
    }

    // R: stats/src/loessc.c:loess_prune
    fn prune(&self, parameter: &mut [i32], a: &mut [i32], xi: &mut [f64], vert: &mut [f64], vval: &mut [f64]) {
        let d = self.iv[1] as usize;
        let vc = (self.iv[3] - 1) as usize;
        let nc = self.iv[4] as usize;
        let nv = self.iv[5] as usize;
        let a1 = (self.iv[6] - 1) as usize;
        let v1 = (self.iv[10] - 1) as usize;
        let xi1 = (self.iv[11] - 1) as usize;
        let vv1 = (self.iv[12] - 1) as usize;
        let nvmax = self.iv[13] as usize;

        parameter[..5].copy_from_slice(&self.iv[1..6]);
        parameter[5] = self.iv[21] - 1;
        parameter[6] = self.iv[14] - 1;

        for i in 0..d {
            let k = nvmax * i;
            vert[i] = self.v[v1 + k];
            vert[i + d] = self.v[v1 + vc + k];
        }
        xi[..nc].copy_from_slice(&self.v[xi1..xi1 + nc]);
        a[..nc].copy_from_slice(&self.iv[a1..a1 + nc]);
        let k = (d + 1) * nv;
        vval[..k].copy_from_slice(&self.v[vv1..vv1 + k]);
    }

    // R: stats/src/loessc.c:loess_grow
    fn grow(cx: &mut Cx, parameter: &[i32], a: &[i32], xi: &[f64], vert: &[f64], vval: &[f64]) -> RResult<Self> {
        let d = parameter[0] as usize;
        let vc = parameter[2] as usize;
        let nc = parameter[3] as usize;
        let nv = parameter[4] as usize;
        let liv = parameter[5] as usize;
        let lv = parameter[6] as usize;
        let mut iv = vec![0i32; liv];
        let mut v = vec![0.0f64; lv];

        iv[1] = d as i32;
        iv[2] = parameter[1];
        iv[3] = vc as i32;
        iv[5] = nv as i32;
        iv[13] = nv as i32;
        iv[4] = nc as i32;
        iv[16] = nc as i32;
        iv[6] = 50;
        iv[7] = iv[6] + nc as i32;
        iv[8] = iv[7] + (vc * nc) as i32;
        iv[9] = iv[8] + nc as i32;
        iv[10] = 50;
        iv[12] = iv[10] + (nv * d) as i32;
        iv[11] = iv[12] + ((d + 1) * nv) as i32;
        iv[27] = 173;

        let v1 = (iv[10] - 1) as usize;
        let xi1 = (iv[11] - 1) as usize;
        let a1 = (iv[6] - 1) as usize;
        let vv1 = (iv[12] - 1) as usize;

        for i in 0..d {
            let k = nv * i;
            v[v1 + k] = vert[i];
            v[v1 + vc - 1 + k] = vert[i + d];
        }
        v[xi1..xi1 + nc].copy_from_slice(&xi[..nc]);
        iv[a1..a1 + nc].copy_from_slice(&a[..nc]);
        let k = (d + 1) * nv;
        v[vv1..vv1 + k].copy_from_slice(&vval[..k]);

        let c_off = (iv[7] - 1) as usize;
        let hi_off = (iv[8] - 1) as usize;
        let lo_off = (iv[9] - 1) as usize;
        let (v_pre, v_rest) = v.split_at_mut(xi1);
        let (iv_pre, iv_rest1) = iv.split_at_mut(c_off);
        let (c_sl, iv_rest2) = iv_rest1.split_at_mut(hi_off - c_off);
        let (hi_sl, lo_sl) = iv_rest2.split_at_mut(lo_off - hi_off);

        let mut cb = CxLoessCallbacks { cx, err: None };
        ehg169(d, vc, nc, nc, nv, nv, &mut v_pre[v1..], &iv_pre[a1..], v_rest, c_sl, hi_sl, lo_sl, &mut cb);
        if let Some(e) = cb.err {
            return Err(e);
        }

        Ok(Self { iv, v, tau: 0 })
    }
}

// R: stats/src/loessc.c:loess_raw
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn loess_raw_impl(
    cx: &mut Cx,
    y: &[f64],
    x: &[f64],
    weights: &[f64],
    robust: &[f64],
    d: usize,
    n: usize,
    span: f64,
    degree: i32,
    nonparametric: i32,
    drop_square: &[i32],
    sum_drop_sqr: i32,
    cell: f64,
    surf_stat: &[u8],
    surface: &mut [f64],
    parameter: &mut [i32],
    a: &mut [i32],
    xi: &mut [f64],
    vert: &mut [f64],
    vval: &mut [f64],
    diagonal: &mut [f64],
    tr_l: &mut f64,
    one_delta: &mut f64,
    two_delta: &mut f64,
    set_lf: bool,
) -> RResult<()> {
    *tr_l = 0.0;
    let mut ws = LoessWs::new(cx, d, n, span, degree, nonparametric, drop_square, sum_drop_sqr, set_lf)?;
    ws.v[1] = cell;
    let mut dummy = [0.0f64; 1];
    let mut cb = CxLoessCallbacks { cx, err: None };

    match surf_stat {
        b"interpolate/none" => {
            lowesb(x, y, robust, &mut dummy, false, &mut ws.iv, &mut ws.v, &mut cb);
            lowese(&ws.iv, &ws.v, n, x, surface, &mut cb);
            ws.prune(parameter, a, xi, vert, vval);
        }
        b"direct/none" => {
            lowesf(x, y, robust, &mut ws.iv, &mut ws.v, n, x, &mut dummy, 0, surface, &mut cb);
        }
        b"interpolate/1.approx" => {
            lowesb(x, y, weights, diagonal, true, &mut ws.iv, &mut ws.v, &mut cb);
            lowese(&ws.iv, &ws.v, n, x, surface, &mut cb);
            let nsing = ws.iv[29];
            *tr_l = diagonal[..n].iter().sum();
            lowesa(*tr_l, n, d, ws.tau, nsing, one_delta, two_delta, &mut cb);
            ws.prune(parameter, a, xi, vert, vval);
        }
        b"interpolate/2.approx" => {
            lowesb(x, y, weights, &mut dummy, false, &mut ws.iv, &mut ws.v, &mut cb);
            lowese(&ws.iv, &ws.v, n, x, surface, &mut cb);
            let nsing = ws.iv[29];
            ehg196(ws.tau, d, span, tr_l);
            lowesa(*tr_l, n, d, ws.tau, nsing, one_delta, two_delta, &mut cb);
            ws.prune(parameter, a, xi, vert, vval);
        }
        b"direct/approximate" => {
            lowesf(x, y, weights, &mut ws.iv, &mut ws.v, n, x, diagonal, 1, surface, &mut cb);
            let nsing = ws.iv[29];
            *tr_l = diagonal[..n].iter().sum();
            lowesa(*tr_l, n, d, ws.tau, nsing, one_delta, two_delta, &mut cb);
        }
        b"interpolate/exact" => {
            let mut hat_matrix = vec![0.0f64; n * n];
            let mut ll = vec![0.0f64; n * n];
            lowesb(x, y, weights, diagonal, true, &mut ws.iv, &mut ws.v, &mut cb);
            lowesl(&mut ws.iv, &mut ws.v, n, x, &mut hat_matrix, &mut cb);
            lowesc(n, &mut hat_matrix, &mut ll, tr_l, one_delta, two_delta);
            lowese(&ws.iv, &ws.v, n, x, surface, &mut cb);
            ws.prune(parameter, a, xi, vert, vval);
        }
        b"direct/exact" => {
            let mut hat_matrix = vec![0.0f64; n * n];
            let mut ll = vec![0.0f64; n * n];
            lowesf(x, y, weights, &mut ws.iv, &mut ws.v, n, x, &mut hat_matrix, 2, surface, &mut cb);
            lowesc(n, &mut hat_matrix, &mut ll, tr_l, one_delta, two_delta);
            let k = n + 1;
            for i in 0..n {
                diagonal[i] = hat_matrix[i * k];
            }
        }
        _ => {}
    }
    if let Some(e) = cb.err {
        return Err(e);
    }
    Ok(())
}

// R: stats/src/loessc.c:loess_dfit
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn loess_dfit_impl(
    cx: &mut Cx,
    y: &[f64],
    x: &[f64],
    x_evaluate: &[f64],
    weights: &[f64],
    span: f64,
    degree: i32,
    nonparametric: i32,
    drop_square: &[i32],
    sum_drop_sqr: i32,
    d: usize,
    n: usize,
    m: usize,
    fit: &mut [f64],
) -> RResult<()> {
    let mut ws = LoessWs::new(cx, d, n, span, degree, nonparametric, drop_square, sum_drop_sqr, false)?;
    let mut dummy = [0.0f64; 1];
    let mut cb = CxLoessCallbacks { cx, err: None };
    lowesf(x, y, weights, &mut ws.iv, &mut ws.v, m, x_evaluate, &mut dummy, 0, fit, &mut cb);
    if let Some(e) = cb.err {
        return Err(e);
    }
    Ok(())
}

// R: stats/src/loessc.c:loess_dfitse
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn loess_dfitse_impl(
    cx: &mut Cx,
    y: &[f64],
    x: &[f64],
    x_evaluate: &[f64],
    weights: &[f64],
    robust: &[f64],
    family: i32,
    span: f64,
    degree: i32,
    nonparametric: i32,
    drop_square: &[i32],
    sum_drop_sqr: i32,
    d: usize,
    n: usize,
    m: usize,
    fit: &mut [f64],
    l_mat: &mut [f64],
) -> RResult<()> {
    let mut ws = LoessWs::new(cx, d, n, span, degree, nonparametric, drop_square, sum_drop_sqr, false)?;
    let mut cb = CxLoessCallbacks { cx, err: None };
    if family == GAUSSIAN {
        lowesf(x, y, weights, &mut ws.iv, &mut ws.v, m, x_evaluate, l_mat, 2, fit, &mut cb);
    } else if family == SYMMETRIC {
        let mut dummy = [0.0f64; 1];
        lowesf(x, y, weights, &mut ws.iv, &mut ws.v, m, x_evaluate, l_mat, 2, fit, &mut cb);
        if let Some(e) = cb.err {
            return Err(e);
        }
        lowesf(x, y, robust, &mut ws.iv, &mut ws.v, m, x_evaluate, &mut dummy, 0, fit, &mut cb);
    }
    if let Some(e) = cb.err {
        return Err(e);
    }
    Ok(())
}

// R: stats/src/loessc.c:loess_ifit
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn loess_ifit_impl(
    cx: &mut Cx,
    parameter: &[i32],
    a: &[i32],
    xi: &[f64],
    vert: &[f64],
    vval: &[f64],
    m: usize,
    x_evaluate: &[f64],
    fit: &mut [f64],
) -> RResult<()> {
    let ws = LoessWs::grow(cx, parameter, a, xi, vert, vval)?;
    let mut cb = CxLoessCallbacks { cx, err: None };
    lowese(&ws.iv, &ws.v, m, x_evaluate, fit, &mut cb);
    if let Some(e) = cb.err {
        return Err(e);
    }
    Ok(())
}

// R: stats/src/loessc.c:loess_ise
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn loess_ise_impl(
    cx: &mut Cx,
    y: &[f64],
    x: &[f64],
    x_evaluate: &[f64],
    weights: &[f64],
    span: f64,
    degree: i32,
    nonparametric: i32,
    drop_square: &[i32],
    sum_drop_sqr: i32,
    cell: f64,
    d: usize,
    n: usize,
    m: usize,
    l_mat: &mut [f64],
) -> RResult<()> {
    let mut ws = LoessWs::new(cx, d, n, span, degree, nonparametric, drop_square, sum_drop_sqr, true)?;
    ws.v[1] = cell;
    let mut dummy = [0.0f64; 1];
    let mut cb = CxLoessCallbacks { cx, err: None };
    lowesb(x, y, weights, &mut dummy, false, &mut ws.iv, &mut ws.v, &mut cb);
    if let Some(e) = cb.err {
        return Err(e);
    }
    lowesl(&mut ws.iv, &mut ws.v, m, x_evaluate, l_mat, &mut cb);
    if let Some(e) = cb.err {
        return Err(e);
    }
    Ok(())
}

// =========================================================================
// port.c: port_ivset, port_nlminb, port_nlsb
// =========================================================================

/// Format PORT iteration trace line matching GNU R's `port.c:ditsum`
/// (`"%3d:%#14.8g:"` and `" %#8g"` per parameter).
// R: stats/src/port.c:ditsum
fn format_ditsum(iv: &[i32], v: &[f64], x: &[f64]) -> Option<Vec<u8>> {
    // 1-based indices: OUTLEV = 19, NITER = 31, F = 10
    let outlev = iv[18];
    if outlev == 0 {
        return None;
    }
    let niter = iv[30];
    if niter % outlev != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(32 + x.len() * 12);
    let mut buf = [0u8; 64];
    // SAFETY: NUL-terminated format string with matching `c_int`, `f64` varargs.
    let n = unsafe { libc::snprintf(buf.as_mut_ptr().cast(), buf.len(), c"%3d:%#14.8g:".as_ptr(), niter, v[9]) };
    if n > 0 {
        let len = (n as usize).min(buf.len() - 1);
        out.extend_from_slice(&buf[..len]);
    }
    for &xi in x {
        // SAFETY: NUL-terminated format string with matching `f64` vararg.
        let n = unsafe { libc::snprintf(buf.as_mut_ptr().cast(), buf.len(), c" %#8g".as_ptr(), xi) };
        if n > 0 {
            let len = (n as usize).min(buf.len() - 1);
            out.extend_from_slice(&buf[..len]);
        }
    }
    out.push(b'\n');
    Some(out)
}

struct CxPortCallbacks<'a> {
    cx: &'a Cx,
}

impl PortCallbacks for CxPortCallbacks<'_> {
    fn ditsum(&mut self, _d: &[f64], _g: &[f64], iv: &mut [i32], v: &mut [f64], x: &[f64]) {
        if let Some(line) = format_ditsum(iv, v, x) {
            self.cx.rprintf(&line);
        }
    }
}

/// `.Call(C_port_ivset, kind, iv, v)`
// R: stats/src/port.c:port_ivset
#[cold]
pub(crate) fn port_ivset(cx: &mut Cx, _s: Scope<'_>, kind: Root<'_>, iv: Root<'_>, v: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let alg = as_int(cx, kind)?;
    let mut iv_vec = read_int_vec(cx, iv)?;
    let mut v_vec = read_real_vec(cx, v)?;
    let liv = iv_vec.len();
    let lv = v_vec.len();
    if !(1..=4).contains(&alg) {
        return Err(cx.error(&format!("Rf_divset: alg = {alg} must be 1, 2, 3, or 4")));
    }
    if let Err(msg) = divset(alg, &mut iv_vec, liv, lv, &mut v_vec) {
        return Err(cx.error(msg));
    }
    for (i, &val) in iv_vec.iter().enumerate() {
        cx.set_plain_shared::<i32>(iv, i, val)?;
    }
    for (i, &val) in v_vec.iter().enumerate() {
        cx.set_plain_shared::<f64>(v, i, val)?;
    }
    Ok(cx.nil().sexp())
}

// R: stats/src/port.c:check_gv
fn check_gv(
    cx: &mut Cx,
    s: Scope<'_>,
    gr: Root<'_>,
    hs: Option<Root<'_>>,
    rho: Root<'_>,
    n: usize,
    gv: &mut [f64],
    hv: Option<&mut [f64]>,
) -> RResult<()> {
    let g_o = s.out(cx);
    let g_r = g_o.root();
    robigo_rt::eval(cx, gr, rho, g_o)?;
    let g_vec = coerce_real_vec(cx, s, g_r)?;
    if g_vec.len() != n {
        return Err(cx.error(&format!("gradient function must return a numeric vector of length {n}")));
    }
    for (i, &val) in g_vec.iter().enumerate() {
        if val.is_nan() {
            return Err(cx.error("NA/NaN gradient evaluation"));
        }
        gv[i] = val;
    }
    if let (Some(hs_expr), Some(hv_out)) = (hs, hv) {
        let h_o = s.out(cx);
        let h_root = h_o.root();
        robigo_rt::eval(cx, hs_expr, rho, h_o)?;
        let valid_dim = {
            let hr = h_root.bind(cx);
            hr.sexptype() == REALSXP
                && robigo_rtbuiltins::attrib::get_value(hr, b"dim")
                    .and_then(|d| d.as_vector::<i32>())
                    .is_some_and(|iv| iv.len() == 2 && iv.get(0) == n as i32 && iv.get(1) == n as i32)
        };
        if !valid_dim {
            return Err(cx.error(&format!("Hessian function must return a square numeric matrix of order {n}")));
        }
        let h_vec = read_real_vec(cx, h_root)?;
        let mut pos = 0usize;
        for i in 0..n {
            for j in 0..=i {
                let val = h_vec[i + j * n];
                if val.is_nan() {
                    return Err(cx.error("NA/NaN Hessian evaluation"));
                }
                hv_out[pos] = val;
                pos += 1;
            }
        }
    }
    Ok(())
}

/// `.Call(C_port_nlminb, fn, gr, hs, rho, lowerb, upperb, d, iv, v)`
// R: stats/src/port.c:port_nlminb
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn port_nlminb(
    cx: &mut Cx,
    s: Scope<'_>,
    r_fn: Root<'_>,
    r_gr: Root<'_>,
    r_hs: Root<'_>,
    rho: Root<'_>,
    lowerb: Root<'_>,
    upperb: Root<'_>,
    d: Root<'_>,
    iv: Root<'_>,
    v: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let rho_ty = rho.bind(cx).sexptype();
    if rho_ty == NILSXP {
        return Err(cx.error("use of NULL environment is defunct"));
    }
    if rho_ty != ENVSXP {
        return Err(cx.error("'rho' must be an environment"));
    }
    let n = d.bind(cx).len().unwrap_or(0);
    if d.bind(cx).sexptype() != REALSXP || n < 1 {
        return Err(cx.error("'d' must be a nonempty numeric (double) vector"));
    }
    let has_gr = r_gr.bind(cx).sexptype() != NILSXP;
    let has_hs = r_hs.bind(cx).sexptype() != NILSXP;
    if has_hs && !has_gr {
        return Err(cx.error("When Hessian defined must also have gradient defined"));
    }

    let dot_par_root = install_root(cx, s, b".par")?;
    let xpt_o = s.out(cx);
    let xpt_check = xpt_o.root();
    cx.find_var_in_frame3(rho, dot_par_root, true, xpt_o)?;
    if xpt_check.bind(cx).sexptype() != REALSXP || xpt_check.bind(cx).len().unwrap_or(0) != n {
        return Err(cx.error(&format!("environment 'rho' must contain a numeric (double) vector '.par' of length {n}")));
    }

    // Duplicate .par and rebind in rho
    let mut x_vec = read_real_vec(cx, xpt_check)?;
    let dup_x = alloc_real_root(cx, s, &x_vec)?;
    cx.define_var(dot_par_root, dup_x, rho)?;

    let b_vec = if lowerb.bind(cx).len().unwrap_or(0) == n && upperb.bind(cx).len().unwrap_or(0) == n {
        if lowerb.bind(cx).sexptype() == REALSXP && upperb.bind(cx).sexptype() == REALSXP {
            let rl = read_real_vec(cx, lowerb)?;
            let ru = read_real_vec(cx, upperb)?;
            let mut b = vec![0.0f64; 2 * n];
            for i in 0..n {
                b[2 * i] = rl[i];
                b[2 * i + 1] = ru[i];
            }
            Some(b)
        } else {
            return Err(cx.error("'lower' and 'upper' must be numeric (double) vectors"));
        }
    } else {
        None
    };

    let mut d_vec = read_real_vec(cx, d)?;
    let mut iv_vec = read_int_vec(cx, iv)?;
    let mut v_vec = read_real_vec(cx, v)?;
    let liv = iv_vec.len();
    let lv = v_vec.len();

    let mut g_vec = if has_gr { Some(vec![0.0f64; n]) } else { None };
    let mut h_vec = if has_hs { Some(vec![0.0f64; n * (n + 1) / 2]) } else { None };
    let mut fx = f64::INFINITY;

    loop {
        {
            let mut cb = CxPortCallbacks { cx };
            nlminb_iterate(
                b_vec.as_deref(),
                &mut d_vec,
                &mut fx,
                g_vec.as_deref(),
                h_vec.as_deref_mut(),
                &mut iv_vec,
                liv,
                lv,
                n,
                &mut v_vec,
                &mut x_vec,
                &mut cb,
            );
        }

        cx.scope(|cx, iter_s| -> RResult<()> {
            // Write updated .par into a fresh vector in rho before evaluating callbacks
            let fresh_par = alloc_real_root(cx, iter_s, &x_vec)?;
            cx.define_var(dot_par_root, fresh_par, rho)?;

            if iv_vec[0] == 2
                && let Some(gv) = g_vec.as_deref_mut()
            {
                check_gv(cx, iter_s, r_gr, if has_hs { Some(r_hs) } else { None }, rho, n, gv, h_vec.as_deref_mut())?;
            } else {
                let f_o = iter_s.out(cx);
                let f_r = f_o.root();
                robigo_rt::eval(cx, r_fn, rho, f_o)?;
                fx = as_real(cx, f_r)?;
                if fx.is_nan() {
                    cx.warning("NA/NaN function evaluation")?;
                    fx = f64::INFINITY;
                }
            }

            // Duplicate .par again in case callback stored it
            let fresh_par2 = alloc_real_root(cx, iter_s, &x_vec)?;
            cx.define_var(dot_par_root, fresh_par2, rho)?;
            Ok(())
        })?;

        if iv_vec[0] >= 3 {
            break;
        }
    }

    // Write back iv, v, d
    for (i, &val) in iv_vec.iter().enumerate() {
        cx.set_plain_shared::<i32>(iv, i, val)?;
    }
    for (i, &val) in v_vec.iter().enumerate() {
        cx.set_plain_shared::<f64>(v, i, val)?;
    }
    for (i, &val) in d_vec.iter().enumerate() {
        cx.set_plain_shared::<f64>(d, i, val)?;
    }
    Ok(cx.nil().sexp())
}

fn get_func<'s>(cx: &mut Cx, s: Scope<'s>, list: Root<'_>, enm: &[u8], lnm: &str) -> RResult<Root<'s>> {
    let r = list.bind(cx);
    if r.sexptype() != VECSXP {
        return Err(cx.error("'getElement' applies only to named lists"));
    }
    let names = robigo_rtbuiltins::attrib::get_value(r, b"names");
    if names.and_then(|n| n.len()) != r.len() {
        return Err(cx.error("'getElement' applies only to named lists"));
    }
    let elem = get_list_element(cx, s, list, enm);
    let is_fn = elem.is_some_and(|e| matches!(e.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP));
    if !is_fn {
        let enm_str = String::from_utf8_lossy(enm);
        return Err(cx.error(&format!("{lnm}${enm_str}() not found")));
    }
    Ok(elem.unwrap())
}

fn eval_check_store_real(cx: &mut Cx, fcn: Root<'_>, rho: Root<'_>, target: &mut [f64]) -> RResult<()> {
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let vr = o.root();
        robigo_rt::eval(cx, fcn, rho, o)?;
        let vt = vr.bind(cx).sexptype();
        let vlen = vr.bind(cx).len().unwrap_or(0);
        if vt != REALSXP || vlen != target.len() {
            return Err(cx.error(&format!(
                "fcn produced mode {}, length {vlen} - wanted mode {}, length {}",
                vt,
                REALSXP,
                target.len()
            )));
        }
        let vec = read_real_vec(cx, vr)?;
        target.copy_from_slice(&vec);
        Ok(())
    })
}

fn neggrad_real(
    cx: &mut Cx,
    gf: Root<'_>,
    rho: Root<'_>,
    gdim0: usize,
    gdim1: usize,
    gg_out: &mut [f64],
) -> RResult<()> {
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let vr = o.root();
        robigo_rt::eval(cx, gf, rho, o)?;
        let ok = {
            let r = vr.bind(cx);
            r.sexptype() == REALSXP
                && robigo_rtbuiltins::attrib::get_value(r, b"dim")
                    .and_then(|d| d.as_vector::<i32>())
                    .is_some_and(|iv| iv.len() == 2 && iv.get(0) == gdim0 as i32 && iv.get(1) == gdim1 as i32)
        };
        if !ok {
            return Err(cx.error(&format!("'gradient' must be a numeric matrix of dimension ({gdim0},{gdim1})")));
        }
        let vec = read_real_vec(cx, vr)?;
        for (dst, &src) in gg_out.iter_mut().zip(vec.iter()) {
            *dst = -src;
        }
        Ok(())
    })
}

fn make_lang1<'s>(cx: &mut Cx, s: Scope<'s>, f: Root<'_>) -> RResult<Root<'s>> {
    let sp = crate::memory::build(cx, s, |cx| cx.lcons(f.bind(cx), cx.nil()))?;
    // SAFETY: `sp` was just allocated by `build` in this isolate.
    Ok(s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(sp, cx) }))
}

fn make_lang2<'s>(cx: &mut Cx, s: Scope<'s>, f: Root<'_>, arg: Root<'_>) -> RResult<Root<'s>> {
    let sp = crate::memory::build(cx, s, |cx| {
        let c2 = cx.cons(arg.bind(cx), cx.nil())?;
        cx.lcons(f.bind(cx), c2)
    })?;
    // SAFETY: `sp` was just allocated by `build` in this isolate.
    Ok(s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(sp, cx) }))
}

/// `.Call(C_port_nlsb, m, d, gg, iv, v, lowerb, upperb)`
// R: stats/src/port.c:port_nlsb
#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) fn port_nlsb(
    cx: &mut Cx,
    s: Scope<'_>,
    m: Root<'_>,
    d: Root<'_>,
    gg: Root<'_>,
    iv: Root<'_>,
    v: Root<'_>,
    lowerb: Root<'_>,
    upperb: Root<'_>,
) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let _ = (INTSXP, LGLSXP);
    let n = d.bind(cx).len().unwrap_or(0);
    if d.bind(cx).sexptype() != REALSXP || n < 1 {
        return Err(cx.error("'d' must be a nonempty numeric (double) vector"));
    }
    if m.bind(cx).sexptype() != VECSXP {
        return Err(cx.error("m must be a list"));
    }
    let (gdim0, gdim1) = {
        let r = gg.bind(cx);
        let d_attr = robigo_rtbuiltins::attrib::get_value(r, b"dim")
            .and_then(|dim| dim.as_vector::<i32>())
            .filter(|iv| iv.len() == 2);
        match d_attr {
            Some(iv) => (iv.get(0).max(0) as usize, iv.get(1).max(0) as usize),
            None => return Err(cx.error("'gg' must be a matrix")),
        }
    };
    let nd = gdim0;
    let p = n;

    let global_env = s.root(cx, cx.global_env());
    let f_get_pars = get_func(cx, s, m, b"getPars", "m")?;
    let f_set_pars = get_func(cx, s, m, b"setPars", "m")?;
    let f_resid = get_func(cx, s, m, b"resid", "m")?;
    let f_grad = get_func(cx, s, m, b"gradient", "m")?;

    let get_pars_call = make_lang1(cx, s, f_get_pars)?;
    let resid_call = make_lang1(cx, s, f_resid)?;
    let grad_call = make_lang1(cx, s, f_grad)?;

    let mut x_vec = vec![0.0f64; n];
    let mut rr_vec = vec![0.0f64; nd];
    let mut gg_vec = read_real_vec(cx, gg)?;
    let mut rd_vec = vec![0.0f64; nd];

    eval_check_store_real(cx, get_pars_call, global_env, &mut x_vec)?;
    let x_root = alloc_real_root(cx, s, &x_vec)?;
    let set_pars_call = make_lang2(cx, s, f_set_pars, x_root)?;

    eval_check_store_real(cx, resid_call, global_env, &mut rr_vec)?;
    neggrad_real(cx, grad_call, global_env, gdim0, gdim1, &mut gg_vec)?;

    let b_vec = if lowerb.bind(cx).len().unwrap_or(0) == n && upperb.bind(cx).len().unwrap_or(0) == n {
        if lowerb.bind(cx).sexptype() == REALSXP && upperb.bind(cx).sexptype() == REALSXP {
            let rl = read_real_vec(cx, lowerb)?;
            let ru = read_real_vec(cx, upperb)?;
            let mut b = vec![0.0f64; 2 * n];
            for i in 0..n {
                b[2 * i] = rl[i];
                b[2 * i + 1] = ru[i];
            }
            Some(b)
        } else {
            return Err(cx.error("'lowerb' and 'upperb' must be numeric vectors"));
        }
    } else {
        None
    };

    let mut d_vec = read_real_vec(cx, d)?;
    let mut iv_vec = read_int_vec(cx, iv)?;
    let mut v_vec = read_real_vec(cx, v)?;
    let liv = iv_vec.len();
    let lv = v_vec.len();

    let eval_set_pars = |cx: &mut Cx, x_root: Root<'_>, x_vec: &[f64]| -> RResult<()> {
        for (i, &val) in x_vec.iter().enumerate() {
            cx.set_plain_shared::<f64>(x_root, i, val)?;
        }
        cx.scope(|cx, s| {
            let o = s.out(cx);
            robigo_rt::eval(cx, set_pars_call, global_env, o)
        })
    };

    loop {
        {
            let mut cb = CxPortCallbacks { cx };
            nlsb_iterate(
                b_vec.as_deref(),
                &mut d_vec,
                &mut gg_vec,
                &mut iv_vec,
                liv,
                lv,
                n,
                nd,
                p,
                &mut rr_vec,
                &mut rd_vec,
                &mut v_vec,
                &mut x_vec,
                &mut cb,
            );
        }
        match iv_vec[0] {
            -3 | -1 => {
                eval_set_pars(cx, x_root, &x_vec)?;
                eval_check_store_real(cx, resid_call, global_env, &mut rr_vec)?;
                neggrad_real(cx, grad_call, global_env, gdim0, gdim1, &mut gg_vec)?;
            }
            -2 => {
                eval_check_store_real(cx, resid_call, global_env, &mut rr_vec)?;
                neggrad_real(cx, grad_call, global_env, gdim0, gdim1, &mut gg_vec)?;
            }
            0 => {
                cx.rprintf(format!("nlsb_iterate returned {}", iv_vec[0]).as_bytes());
            }
            1 => {
                eval_set_pars(cx, x_root, &x_vec)?;
                eval_check_store_real(cx, resid_call, global_env, &mut rr_vec)?;
            }
            2 => {
                eval_set_pars(cx, x_root, &x_vec)?;
                neggrad_real(cx, grad_call, global_env, gdim0, gdim1, &mut gg_vec)?;
            }
            _ => {}
        }
        if iv_vec[0] >= 3 {
            break;
        }
    }

    for (i, &val) in gg_vec.iter().enumerate() {
        cx.set_plain_shared::<f64>(gg, i, val)?;
    }
    for (i, &val) in iv_vec.iter().enumerate() {
        cx.set_plain_shared::<i32>(iv, i, val)?;
    }
    for (i, &val) in v_vec.iter().enumerate() {
        cx.set_plain_shared::<f64>(v, i, val)?;
    }
    for (i, &val) in d_vec.iter().enumerate() {
        cx.set_plain_shared::<f64>(d, i, val)?;
    }
    Ok(cx.nil().sexp())
}

// =========================================================================
// C-callable exports registered by `R_init_stats` (`R_RegisterCCallable`)
// =========================================================================

struct LeafPortCallbacks;

impl PortCallbacks for LeafPortCallbacks {
    fn ditsum(&mut self, _d: &[f64], _g: &[f64], iv: &mut [i32], v: &mut [f64], x: &[f64]) {
        if let Some(line) = format_ditsum(iv, v, x) {
            // SAFETY: called on the isolate thread from a C callable (`nlminb_iterate`/`nlsb_iterate`).
            unsafe {
                robigo_rtcore::enter_leaf(|cx| cx.rprintf(&line));
            }
        }
    }
}

/// `Rf_divset(int alg, int iv[], int liv, int lv, double v[])` body.
// R: stats/src/port.c:Rf_divset
#[cold]
pub(crate) unsafe fn rf_divset_impl(
    cx: &mut Cx,
    alg: c_int,
    iv: *mut c_int,
    liv: c_int,
    lv: c_int,
    v: *mut f64,
) -> RResult<()> {
    let liv_u = liv.max(0) as usize;
    let lv_u = lv.max(0) as usize;
    // SAFETY: C callable contract guarantees `iv[..liv]` and `v[..lv]` are writable.
    let iv_sl = if liv_u == 0 || iv.is_null() { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(iv, liv_u) } };
    // SAFETY: as above.
    let v_sl = if lv_u == 0 || v.is_null() { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(v, lv_u) } };
    if !(1..=4).contains(&alg) {
        // R: port.c:130-133 updates PRUNIT/ALGSAV before raising
        if 21 <= liv_u {
            iv_sl[20] = 0;
        }
        if 51 <= liv_u {
            iv_sl[50] = alg;
        }
        return Err(cx.error(&format!("Rf_divset: alg = {alg} must be 1, 2, 3, or 4")));
    }
    if let Err(msg) = divset(alg, iv_sl, liv_u, lv_u, v_sl) {
        return Err(cx.error(msg));
    }
    Ok(())
}

/// C-callable `nlminb_iterate` registered by `R_init_stats`.
///
/// # Safety
/// Caller must uphold GNU R's `stats/src/port.c:nlminb_iterate` pointer/length contract.
// R: stats/src/port.c:nlminb_iterate
#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn c_nlminb_iterate(
    b: *const f64,
    d: *mut f64,
    mut fx: f64,
    g: *const f64,
    h: *mut f64,
    iv: *mut c_int,
    liv: c_int,
    lv: c_int,
    n: c_int,
    v: *mut f64,
    x: *mut f64,
) {
    let n_u = n.max(0) as usize;
    let liv_u = liv.max(0) as usize;
    let lv_u = lv.max(0) as usize;
    let lh = n_u.saturating_mul(n_u.saturating_add(1)) / 2;
    // SAFETY: caller upholds `port.c:nlminb_iterate` array length contracts.
    unsafe {
        let b_sl = if b.is_null() { None } else { Some(std::slice::from_raw_parts(b, 2 * n_u)) };
        let d_sl = if d.is_null() || n_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(d, n_u) };
        let g_sl = if g.is_null() { None } else { Some(std::slice::from_raw_parts(g, n_u)) };
        let h_sl = if h.is_null() { None } else { Some(std::slice::from_raw_parts_mut(h, lh)) };
        let iv_sl = if iv.is_null() || liv_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(iv, liv_u) };
        let v_sl = if v.is_null() || lv_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(v, lv_u) };
        let x_sl = if x.is_null() || n_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(x, n_u) };
        let mut cb = LeafPortCallbacks;
        nlminb_iterate(b_sl, d_sl, &mut fx, g_sl, h_sl, iv_sl, liv_u, lv_u, n_u, v_sl, x_sl, &mut cb);
    }
}

/// C-callable `nlsb_iterate` registered by `R_init_stats`.
///
/// # Safety
/// Caller must uphold GNU R's `stats/src/port.c:nlsb_iterate` pointer/length contract.
// R: stats/src/port.c:nlsb_iterate
#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn c_nlsb_iterate(
    b: *const f64,
    d: *mut f64,
    dr: *mut f64,
    iv: *mut c_int,
    liv: c_int,
    lv: c_int,
    n: c_int,
    nd: c_int,
    p: c_int,
    r: *mut f64,
    rd: *mut f64,
    v: *mut f64,
    x: *mut f64,
) {
    let n_u = n.max(0) as usize;
    let nd_u = nd.max(0) as usize;
    let p_u = p.max(0) as usize;
    let liv_u = liv.max(0) as usize;
    let lv_u = lv.max(0) as usize;
    // SAFETY: caller upholds `port.c:nlsb_iterate` array length contracts.
    unsafe {
        let b_sl = if b.is_null() { None } else { Some(std::slice::from_raw_parts(b, 2 * p_u)) };
        let d_sl = if d.is_null() || p_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(d, p_u) };
        let dr_sl = if dr.is_null() || nd_u == 0 || p_u == 0 {
            &mut []
        } else {
            std::slice::from_raw_parts_mut(dr, nd_u * p_u)
        };
        let iv_sl = if iv.is_null() || liv_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(iv, liv_u) };
        let r_sl = if r.is_null() || nd_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(r, nd_u) };
        let rd_sl = if rd.is_null() || nd_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(rd, nd_u) };
        let v_sl = if v.is_null() || lv_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(v, lv_u) };
        let x_sl = if x.is_null() || p_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(x, p_u) };
        let mut cb = LeafPortCallbacks;
        nlsb_iterate(b_sl, d_sl, dr_sl, iv_sl, liv_u, lv_u, n_u, nd_u, p_u, r_sl, rd_sl, v_sl, x_sl, &mut cb);
    }
}
