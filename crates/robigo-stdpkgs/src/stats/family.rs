use super::common::*;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

// R: stats/src/family.c:logit_link
pub fn logit_link(cx: &mut Cx, s: Scope<'_>, mu: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let n = xlength(cx, mu)?;
    if n == 0 || mu.bind(cx).sexptype() != REALSXP {
        return Err(cx.error("Argument mu must be a nonempty numeric vector"));
    }
    let mu_fb = fallback_real_vec(cx, mu)?;
    let out = s.out(cx);
    let ans = out.root();
    let bad_x = {
        let mut r = cx.alloc_rooted::<f64>(n)?;
        let rcx = r.cx();
        let rmu = borrow_real_slice(rcx, mu, mu_fb.as_deref());
        let rans = r.as_mut_slice();
        let mut bad: Option<f64> = None;
        for (dst, &x) in rans.iter_mut().zip(&rmu[..n]) {
            if !(0.0..=1.0).contains(&x) && !x.is_nan() {
                bad = Some(x);
                break;
            }
            *dst = (x / (1.0 - x)).ln();
        }
        if bad.is_none() {
            out.set(rcx, r.finish());
        }
        bad
    };
    if let Some(x) = bad_x {
        return Err(cx.error(&format!("Value {} out of range (0, 1)", robigo_numerics::fmt_g(x))));
    }
    shallow_duplicate_attrib(cx, ans, mu)?;
    Ok(sexp(cx, ans))
}

// R: stats/src/family.c:logit_linkinv
pub fn logit_linkinv(cx: &mut Cx, s: Scope<'_>, eta: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let n = xlength(cx, eta)?;
    if n == 0 || !is_numeric(cx, eta) {
        return Err(cx.error("Argument eta must be a nonempty numeric vector"));
    }
    let eta = if eta.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, eta, REALSXP)? } else { eta };
    let eta_fb = fallback_real_vec(cx, eta)?;
    let mut out = s.out(cx);
    let ans = out.root();
    let mut cancel = cx.interrupt_cancel_flag();
    loop {
        let cancelled = {
            let mut r = cx.alloc_rooted::<f64>(n)?;
            let rcx = r.cx();
            let reta = borrow_real_slice(rcx, eta, eta_fb.as_deref());
            let c = robigo_kernels::elem::logit_linkinv_real(&reta[..n], r.as_mut_slice(), cancel);
            out.set(rcx, r.finish());
            c
        };
        if !cancelled {
            break;
        }
        cx.check_user_interrupt()?;
        out = ans.reset(cx);
        cancel = None;
    }
    shallow_duplicate_attrib(cx, ans, eta)?;
    Ok(sexp(cx, ans))
}

// R: stats/src/family.c:logit_mu_eta
pub fn logit_mu_eta(cx: &mut Cx, s: Scope<'_>, eta: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let n = xlength(cx, eta)?;
    if n == 0 || !is_numeric(cx, eta) {
        return Err(cx.error("Argument eta must be a nonempty numeric vector"));
    }
    let eta = if eta.bind(cx).sexptype() != REALSXP { coerce_vec(cx, s, eta, REALSXP)? } else { eta };
    let eta_fb = fallback_real_vec(cx, eta)?;
    let mut out = s.out(cx);
    let ans = out.root();
    let mut cancel = cx.interrupt_cancel_flag();
    loop {
        let cancelled = {
            let mut r = cx.alloc_rooted::<f64>(n)?;
            let rcx = r.cx();
            let reta = borrow_real_slice(rcx, eta, eta_fb.as_deref());
            let c = robigo_kernels::elem::logit_mu_eta_real(&reta[..n], r.as_mut_slice(), cancel);
            out.set(rcx, r.finish());
            c
        };
        if !cancelled {
            break;
        }
        cx.check_user_interrupt()?;
        out = ans.reset(cx);
        cancel = None;
    }
    shallow_duplicate_attrib(cx, ans, eta)?;
    Ok(sexp(cx, ans))
}

// R: stats/src/family.c:binomial_dev_resids
pub fn binomial_dev_resids(cx: &mut Cx, s: Scope<'_>, y: Root<'_>, mu: Root<'_>, wt: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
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
    let y_fb = fallback_real_vec(cx, y)?;
    let mu_fb = fallback_real_vec(cx, mu)?;
    let wt_fb = fallback_real_vec(cx, wt)?;
    let mut out = s.out(cx);
    let ans = out.root();
    let mut cancel = cx.interrupt_cancel_flag();
    loop {
        let cancelled = {
            let mut r = cx.alloc_rooted::<f64>(n)?;
            let rcx = r.cx();
            let ry = borrow_real_slice(rcx, y, y_fb.as_deref());
            let rmu = borrow_real_slice(rcx, mu, mu_fb.as_deref());
            let rwt = borrow_real_slice(rcx, wt, wt_fb.as_deref());
            let c = robigo_kernels::elem::binomial_dev_resids_real(
                &ry[..n],
                &rmu[..lmu],
                &rwt[..lwt],
                r.as_mut_slice(),
                cancel,
            );
            out.set(rcx, r.finish());
            c
        };
        if !cancelled {
            break;
        }
        cx.check_user_interrupt()?;
        out = ans.reset(cx);
        cancel = None;
    }
    shallow_duplicate_attrib(cx, ans, y)?;
    Ok(sexp(cx, ans))
}
