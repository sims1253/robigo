//! Pure-Rust port of GNU R 4.6.2's `stats/src/family.c`:
//! `logit_link`, `logit_linkinv`, `logit_mu_eta`, `binomial_dev_resids`.

use super::common::*;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

const THRESH: f64 = 30.0;
const MTHRESH: f64 = -30.0;
const INVEPS: f64 = 1.0 / f64::EPSILON;

#[inline]
fn x_d_omx(cx: &mut Cx, x: f64) -> RResult<f64> {
    if !(0.0..=1.0).contains(&x) && !x.is_nan() {
        return Err(cx.error(&format!("Value {} out of range (0, 1)", robigo_numerics::fmt_g(x))));
    }
    Ok(x / (1.0 - x))
}

#[inline]
fn x_d_opx(x: f64) -> f64 {
    x / (1.0 + x)
}

#[inline]
fn y_log_y(y: f64, mu: f64) -> f64 {
    if y != 0.0 { y * (y / mu).ln() } else { 0.0 }
}

/// `.Call(C_logit_link, mu)`
// R: stats/src/family.c:logit_link
#[cold]
pub(super) fn logit_link(cx: &mut Cx, s: Scope<'_>, mu: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let n = xlength(cx, mu)?;
    if n == 0 || mu.bind(cx).sexptype() != REALSXP {
        return Err(cx.error("Argument mu must be a nonempty numeric vector"));
    }
    let rmu = read_real_vec(cx, mu)?;
    let mut rans = vec![0.0; n];
    for i in 0..n {
        rans[i] = x_d_omx(cx, rmu[i])?.ln();
    }
    let o = s.out(cx);
    let ans = o.root();
    cx.shallow_duplicate(mu, o)?;
    write_real_vec(cx, ans, &rans);
    Ok(sexp(cx, ans))
}

/// `.Call(C_logit_linkinv, eta)`
// R: stats/src/family.c:logit_linkinv
#[cold]
pub(super) fn logit_linkinv(cx: &mut Cx, s: Scope<'_>, eta: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let n = xlength(cx, eta)?;
    if n == 0 || !is_numeric(cx, eta) {
        return Err(cx.error("Argument eta must be a nonempty numeric vector"));
    }
    let eta = if eta.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, eta, REALSXP)? } else { eta };
    let reta = read_real_vec(cx, eta)?;
    let mut rans = vec![0.0; n];
    for i in 0..n {
        let etai = reta[i];
        let tmp = if etai < MTHRESH {
            f64::EPSILON
        } else if etai > THRESH {
            INVEPS
        } else {
            etai.exp()
        };
        rans[i] = x_d_opx(tmp);
    }
    let o = s.out(cx);
    let ans = o.root();
    cx.shallow_duplicate(eta, o)?;
    write_real_vec(cx, ans, &rans);
    Ok(sexp(cx, ans))
}

/// `.Call(C_logit_mu_eta, eta)`
// R: stats/src/family.c:logit_mu_eta
#[cold]
pub(super) fn logit_mu_eta(cx: &mut Cx, s: Scope<'_>, eta: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let n = xlength(cx, eta)?;
    if n == 0 || !is_numeric(cx, eta) {
        return Err(cx.error("Argument eta must be a nonempty numeric vector"));
    }
    let eta = if eta.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, eta, REALSXP)? } else { eta };
    let reta = read_real_vec(cx, eta)?;
    let mut rans = vec![0.0; n];
    for i in 0..n {
        let etai = reta[i];
        let exp_e = etai.exp();
        let opexp = 1.0 + exp_e;
        rans[i] = if etai > THRESH || etai < MTHRESH { f64::EPSILON } else { exp_e / (opexp * opexp) };
    }
    let o = s.out(cx);
    let ans = o.root();
    cx.shallow_duplicate(eta, o)?;
    write_real_vec(cx, ans, &rans);
    Ok(sexp(cx, ans))
}

/// `.Call(C_binomial_dev_resids, y, mu, wt)`
// R: stats/src/family.c:binomial_dev_resids
#[cold]
pub(super) fn binomial_dev_resids(cx: &mut Cx, s: Scope<'_>, y: Root<'_>, mu: Root<'_>, wt: Root<'_>) -> RResult<Sexp> {
    crate::memory::safepoint(cx)?;
    let n = xlength(cx, y)?;
    let lmu = xlength(cx, mu)?;
    let lwt = xlength(cx, wt)?;
    let y = if y.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, y, REALSXP)? } else { y };
    let mu = if mu.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, mu, REALSXP)? } else { mu };
    let wt = if wt.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, wt, REALSXP)? } else { wt };
    if lmu != n && lmu != 1 {
        return Err(cx.error(&format!("argument mu must be a numeric vector of length 1 or length {n}")));
    }
    if lwt != n && lwt != 1 {
        return Err(cx.error(&format!("argument wt must be a numeric vector of length 1 or length {n}")));
    }
    let ry = read_real_vec(cx, y)?;
    let rmu = read_real_vec(cx, mu)?;
    let rwt = read_real_vec(cx, wt)?;
    let mut rans = vec![0.0; n];
    if lmu > 1 {
        for i in 0..n {
            let mui = rmu[i];
            let yi = ry[i];
            let wi = rwt[if lwt > 1 { i } else { 0 }];
            rans[i] = 2.0 * wi * (y_log_y(yi, mui) + y_log_y(1.0 - yi, 1.0 - mui));
        }
    } else if n > 0 {
        let mui = rmu[0];
        for i in 0..n {
            let yi = ry[i];
            let wi = rwt[if lwt > 1 { i } else { 0 }];
            rans[i] = 2.0 * wi * (y_log_y(yi, mui) + y_log_y(1.0 - yi, 1.0 - mui));
        }
    }
    let o = s.out(cx);
    let ans = o.root();
    cx.shallow_duplicate(y, o)?;
    write_real_vec(cx, ans, &rans);
    Ok(sexp(cx, ans))
}
