//! Pure-Rust port of GNU R 4.6.2 `src/appl/optim.c`:
//! `vmmin`, `nmmin`, `cgmin`, `lbfgsb`, `samin`.

use super::{
    GetRNGstate, LENGTH, OptimFn, OptimGr, PutRNGstate, R_ProtectWithIndex, R_Reprotect, R_alloc, REAL, Rf_allocVector,
    Rf_coerceVector, Rf_error, Rf_eval, Rf_isNull, Rf_protect, Rf_unprotect, Rprintf, SETCADR, norm_rand, r_alloc_f64,
    r_alloc_i32, r_error, s_alloc_f64, unif_rand,
};
use robigo_rtcore::Sexp;
use robigo_rtcore::types::REALSXP;
use std::ffi::{CStr, c_char, c_int, c_void};

const STEPREDN: f64 = 0.2;
const ACCTOL: f64 = 0.0001;
const RELTEST: f64 = 10.0;
const BIG: f64 = 1.0e+35;
const E1: f64 = 1.7182818;

/// Shared `optim()`/`optimhess()` callback state passed as `ex` to `nmmin`,
/// `vmmin`, `cgmin`, `lbfgsb`, `samin`, and `fdhess` (`stats/src/optim.c:OptStruct`).
#[repr(C)]
pub(crate) struct OptStruct {
    pub(crate) r_fcall: Sexp,
    pub(crate) r_gcall: Sexp,
    pub(crate) r_env: Sexp,
    pub(crate) ndeps: *mut f64,
    pub(crate) fnscale: f64,
    pub(crate) parscale: *mut f64,
    pub(crate) usebounds: c_int,
    pub(crate) lower: *mut f64,
    pub(crate) upper: *mut f64,
    pub(crate) names: Sexp,
}

// R: appl/optim.c:genptry
unsafe fn genptry(n: c_int, p: *mut f64, ptry: *mut f64, scale: f64, ex: *mut c_void) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let os = ex.cast::<OptStruct>();
        if !os.is_null() && Rf_isNull((*os).r_gcall) == 0 {
            let x = Rf_protect(Rf_allocVector(REALSXP as c_int, n as isize));
            let xp = REAL(x);
            for i in 0..n as usize {
                let pi = *p.add(i);
                if !pi.is_finite() {
                    r_error(c"non-finite value supplied by 'optim'");
                }
                *xp.add(i) = pi * *(*os).parscale.add(i);
            }
            SETCADR((*os).r_gcall, x);
            let mut ipx: c_int = 0;
            let mut s = Rf_eval((*os).r_gcall, (*os).r_env);
            R_ProtectWithIndex(s, &mut ipx);
            s = Rf_coerceVector(s, REALSXP as c_int);
            R_Reprotect(s, ipx);
            let slen = LENGTH(s);
            if slen != n {
                Rf_error(c"candidate point in 'optim' evaluated to length %d not %d".as_ptr(), slen, n);
            }
            let sp = REAL(s);
            for i in 0..n as usize {
                *ptry.add(i) = *sp.add(i) / *(*os).parscale.add(i);
            }
            Rf_unprotect(2);
        } else {
            for i in 0..n as usize {
                *ptry.add(i) = *p.add(i) + scale * norm_rand();
            }
        }
    }
}

unsafe fn alloc_matrix(nrh: usize, nch: usize) -> *mut *mut f64 {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let m = R_alloc(nrh + 1, std::mem::size_of::<*mut f64>() as c_int).cast::<*mut f64>();
        for i in 0..=nrh {
            *m.add(i) = r_alloc_f64(nch + 1);
        }
        m
    }
}

unsafe fn alloc_lmatrix(n: usize) -> *mut *mut f64 {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let m = R_alloc(n, std::mem::size_of::<*mut f64>() as c_int).cast::<*mut f64>();
        for i in 0..n {
            *m.add(i) = r_alloc_f64(i + 1);
        }
        m
    }
}

/// `vmmin`: BFGS variable-metric minimizer (`src/appl/optim.c`).
// R: appl/optim.c:vmmin
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vmmin(
    n0: c_int,
    b: *mut f64,
    fmin: *mut f64,
    fminfn: OptimFn,
    fmingr: OptimGr,
    maxit: c_int,
    trace: c_int,
    mask: *mut c_int,
    abstol: f64,
    reltol: f64,
    nreport: c_int,
    ex: *mut c_void,
    fncount: *mut c_int,
    grcount: *mut c_int,
    fail: *mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if maxit <= 0 {
            *fail = 0;
            *fmin = fminfn(n0, b, ex);
            *fncount = 0;
            *grcount = 0;
            return;
        }
        if nreport <= 0 {
            r_error(c"REPORT must be > 0 (method = \"BFGS\")");
        }
        let n0u = n0.max(0) as usize;
        let l = r_alloc_i32(n0u);
        let mut n: usize = 0;
        for i in 0..n0u {
            if *mask.add(i) != 0 {
                *l.add(n) = i as c_int;
                n += 1;
            }
        }
        let g = r_alloc_f64(n0u);
        let t = r_alloc_f64(n);
        let x = r_alloc_f64(n);
        let c = r_alloc_f64(n);
        let bmat = alloc_lmatrix(n);
        let mut f = fminfn(n0, b, ex);
        if !f.is_finite() {
            r_error(c"initial value in 'vmmin' is not finite");
        }
        if trace != 0 {
            Rprintf(c"initial  value %f \n".as_ptr(), f);
        }
        *fmin = f;
        let mut funcount: c_int = 1;
        let mut gradcount: c_int = 1;
        fmingr(n0, b, g, ex);
        let mut iter: c_int = 1;
        let mut ilast: c_int = gradcount;

        let mut count: usize;
        loop {
            if ilast == gradcount {
                for i in 0..n {
                    let row = *bmat.add(i);
                    for j in 0..i {
                        *row.add(j) = 0.0;
                    }
                    *row.add(i) = 1.0;
                }
            }
            for i in 0..n {
                let li = *l.add(i) as usize;
                *x.add(i) = *b.add(li);
                *c.add(i) = *g.add(li);
            }
            let mut gradproj = 0.0;
            for i in 0..n {
                let mut s = 0.0;
                let row_i = *bmat.add(i);
                for j in 0..=i {
                    s -= *row_i.add(j) * *g.add(*l.add(j) as usize);
                }
                for j in (i + 1)..n {
                    s -= *(*bmat.add(j)).add(i) * *g.add(*l.add(j) as usize);
                }
                *t.add(i) = s;
                gradproj += s * *g.add(*l.add(i) as usize);
            }

            if gradproj < 0.0 {
                let mut steplength = 1.0;
                let mut accpoint = false;
                loop {
                    count = 0;
                    for i in 0..n {
                        let li = *l.add(i) as usize;
                        *b.add(li) = *x.add(i) + steplength * *t.add(i);
                        if RELTEST + *x.add(i) == RELTEST + *b.add(li) {
                            count += 1;
                        }
                    }
                    if count < n {
                        f = fminfn(n0, b, ex);
                        funcount += 1;
                        accpoint = f.is_finite() && (f <= *fmin + gradproj * steplength * ACCTOL);
                        if !accpoint {
                            steplength *= STEPREDN;
                        }
                    }
                    if count == n || accpoint {
                        break;
                    }
                }
                let enough = (f > abstol) && (f - *fmin).abs() > reltol * ((*fmin).abs() + reltol);
                if !enough {
                    count = n;
                    *fmin = f;
                }
                if count < n {
                    *fmin = f;
                    fmingr(n0, b, g, ex);
                    gradcount += 1;
                    iter += 1;
                    let mut d1 = 0.0;
                    for i in 0..n {
                        *t.add(i) *= steplength;
                        *c.add(i) = *g.add(*l.add(i) as usize) - *c.add(i);
                        d1 += *t.add(i) * *c.add(i);
                    }
                    if d1 > 0.0 {
                        let mut d2 = 0.0;
                        for i in 0..n {
                            let mut s = 0.0;
                            let row_i = *bmat.add(i);
                            for j in 0..=i {
                                s += *row_i.add(j) * *c.add(j);
                            }
                            for j in (i + 1)..n {
                                s += *(*bmat.add(j)).add(i) * *c.add(j);
                            }
                            *x.add(i) = s;
                            d2 += s * *c.add(i);
                        }
                        d2 = 1.0 + d2 / d1;
                        for i in 0..n {
                            let row_i = *bmat.add(i);
                            for j in 0..=i {
                                *row_i.add(j) +=
                                    (d2 * *t.add(i) * *t.add(j) - *x.add(i) * *t.add(j) - *t.add(i) * *x.add(j)) / d1;
                            }
                        }
                    } else {
                        ilast = gradcount;
                    }
                } else if ilast < gradcount {
                    count = 0;
                    ilast = gradcount;
                }
            } else {
                count = 0;
                if ilast == gradcount {
                    count = n;
                } else {
                    ilast = gradcount;
                }
            }

            if trace != 0 && (iter % nreport == 0) {
                Rprintf(c"iter%4d value %f\n".as_ptr(), iter, f);
            }
            if iter >= maxit {
                break;
            }
            if gradcount - ilast > 2 * (n as c_int) {
                ilast = gradcount;
            }
            if count == n && ilast == gradcount {
                break;
            }
        }
        if trace != 0 {
            Rprintf(c"final  value %f \n".as_ptr(), *fmin);
            if iter < maxit {
                Rprintf(c"converged\n".as_ptr());
            } else {
                Rprintf(c"stopped after %i iterations\n".as_ptr(), iter);
            }
        }
        *fail = if iter < maxit { 0 } else { 1 };
        *fncount = funcount;
        *grcount = gradcount;
    }
}

/// `nmmin`: Nelder-Mead simplex minimizer (`src/appl/optim.c`).
// R: appl/optim.c:nmmin
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nmmin(
    n: c_int,
    bvec: *mut f64,
    x: *mut f64,
    fmin: *mut f64,
    fminfn: OptimFn,
    fail: *mut c_int,
    abstol: f64,
    intol: f64,
    ex: *mut c_void,
    alpha: f64,
    bet: f64,
    gamm: f64,
    trace: c_int,
    fncount: *mut c_int,
    maxit: c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if maxit <= 0 {
            *fmin = fminfn(n, bvec, ex);
            *fncount = 0;
            *fail = 0;
            return;
        }
        if trace != 0 {
            Rprintf(c"  Nelder-Mead direct search function minimizer\n".as_ptr());
        }
        let nu = n.max(0) as usize;
        let p = alloc_matrix(nu, nu + 1);
        *fail = 0;
        let mut f = fminfn(n, bvec, ex);
        if !f.is_finite() {
            r_error(c"function cannot be evaluated at initial parameters");
        }
        if trace != 0 {
            Rprintf(c"function value for initial parameters = %f\n".as_ptr(), f);
        }
        let mut funcount: c_int = 1;
        let convtol = intol * (f.abs() + intol);
        if trace != 0 {
            Rprintf(c"  Scaled convergence tolerance is %g\n".as_ptr(), convtol);
        }
        let n1 = nu + 1;
        let c_idx = nu + 2;
        *(*p.add(n1 - 1)).add(0) = f;
        for i in 0..nu {
            *(*p.add(i)).add(0) = *bvec.add(i);
        }
        let mut l_idx: usize = 1;
        let mut size = 0.0;
        let mut step = 0.0;
        for i in 0..nu {
            if 0.1 * (*bvec.add(i)).abs() > step {
                step = 0.1 * (*bvec.add(i)).abs();
            }
        }
        if step == 0.0 {
            step = 0.1;
        }
        if trace != 0 {
            Rprintf(c"Stepsize computed as %f\n".as_ptr(), step);
        }
        let mut action: &CStr = c"BUILD          ";
        for j in 2..=n1 {
            action = c"BUILD          ";
            for i in 0..nu {
                *(*p.add(i)).add(j - 1) = *bvec.add(i);
            }
            let mut trystep = step;
            while *(*p.add(j - 2)).add(j - 1) == *bvec.add(j - 2) {
                *(*p.add(j - 2)).add(j - 1) = *bvec.add(j - 2) + trystep;
                trystep *= 10.0;
            }
            size += trystep;
        }
        let mut oldsize = size;
        let mut calcvert = true;
        loop {
            if calcvert {
                for j in 0..n1 {
                    if j + 1 != l_idx {
                        for i in 0..nu {
                            *bvec.add(i) = *(*p.add(i)).add(j);
                        }
                        f = fminfn(n, bvec, ex);
                        if !f.is_finite() {
                            f = BIG;
                        }
                        funcount += 1;
                        *(*p.add(n1 - 1)).add(j) = f;
                    }
                }
                calcvert = false;
            }
            let mut vl = *(*p.add(n1 - 1)).add(l_idx - 1);
            let mut vh = vl;
            let mut h_idx = l_idx;
            for j in 1..=n1 {
                if j != l_idx {
                    f = *(*p.add(n1 - 1)).add(j - 1);
                    if f < vl {
                        l_idx = j;
                        vl = f;
                    }
                    if f > vh {
                        h_idx = j;
                        vh = f;
                    }
                }
            }
            if vh <= vl + convtol || vl <= abstol {
                break;
            }
            if trace != 0 {
                Rprintf(c"%s%5d %f %f\n".as_ptr(), action.as_ptr(), funcount, vh, vl);
            }
            for i in 0..nu {
                let row = *p.add(i);
                let mut temp = -*row.add(h_idx - 1);
                for j in 0..n1 {
                    temp += *row.add(j);
                }
                *row.add(c_idx - 1) = temp / (n as f64);
            }
            for i in 0..nu {
                let row = *p.add(i);
                *bvec.add(i) = (1.0 + alpha) * *row.add(c_idx - 1) - alpha * *row.add(h_idx - 1);
            }
            f = fminfn(n, bvec, ex);
            if !f.is_finite() {
                f = BIG;
            }
            funcount += 1;
            action = c"REFLECTION     ";
            let vr = f;
            if vr < vl {
                *(*p.add(n1 - 1)).add(c_idx - 1) = f;
                for i in 0..nu {
                    let row = *p.add(i);
                    let nv = gamm * *bvec.add(i) + (1.0 - gamm) * *row.add(c_idx - 1);
                    *row.add(c_idx - 1) = *bvec.add(i);
                    *bvec.add(i) = nv;
                }
                f = fminfn(n, bvec, ex);
                if !f.is_finite() {
                    f = BIG;
                }
                funcount += 1;
                if f < vr {
                    for i in 0..nu {
                        *(*p.add(i)).add(h_idx - 1) = *bvec.add(i);
                    }
                    *(*p.add(n1 - 1)).add(h_idx - 1) = f;
                    action = c"EXTENSION      ";
                } else {
                    for i in 0..nu {
                        let row = *p.add(i);
                        *row.add(h_idx - 1) = *row.add(c_idx - 1);
                    }
                    *(*p.add(n1 - 1)).add(h_idx - 1) = vr;
                }
            } else {
                action = c"HI-REDUCTION   ";
                if vr < vh {
                    for i in 0..nu {
                        *(*p.add(i)).add(h_idx - 1) = *bvec.add(i);
                    }
                    *(*p.add(n1 - 1)).add(h_idx - 1) = vr;
                    action = c"LO-REDUCTION   ";
                }
                for i in 0..nu {
                    let row = *p.add(i);
                    *bvec.add(i) = (1.0 - bet) * *row.add(h_idx - 1) + bet * *row.add(c_idx - 1);
                }
                f = fminfn(n, bvec, ex);
                if !f.is_finite() {
                    f = BIG;
                }
                funcount += 1;
                if f < *(*p.add(n1 - 1)).add(h_idx - 1) {
                    for i in 0..nu {
                        *(*p.add(i)).add(h_idx - 1) = *bvec.add(i);
                    }
                    *(*p.add(n1 - 1)).add(h_idx - 1) = f;
                } else if vr >= vh {
                    action = c"SHRINK         ";
                    calcvert = true;
                    size = 0.0;
                    for j in 0..n1 {
                        if j + 1 != l_idx {
                            for i in 0..nu {
                                let row = *p.add(i);
                                let pl = *row.add(l_idx - 1);
                                *row.add(j) = bet * (*row.add(j) - pl) + pl;
                                size += (*row.add(j) - pl).abs();
                            }
                        }
                    }
                    if size < oldsize {
                        oldsize = size;
                    } else {
                        if trace != 0 {
                            Rprintf(c"Polytope size measure not decreased in shrink\n".as_ptr());
                        }
                        *fail = 10;
                        break;
                    }
                }
            }
            if funcount > maxit {
                break;
            }
        }
        if trace != 0 {
            Rprintf(c"Exiting from Nelder Mead minimizer\n".as_ptr());
            Rprintf(c"    %d function evaluations used\n".as_ptr(), funcount);
        }
        *fmin = *(*p.add(n1 - 1)).add(l_idx - 1);
        for i in 0..nu {
            *x.add(i) = *(*p.add(i)).add(l_idx - 1);
        }
        if funcount > maxit {
            *fail = 1;
        }
        *fncount = funcount;
    }
}

/// `cgmin`: Conjugate gradients minimizer (`src/appl/optim.c`).
// R: appl/optim.c:cgmin
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn cgmin(
    n: c_int,
    bvec: *mut f64,
    x: *mut f64,
    fmin: *mut f64,
    fminfn: OptimFn,
    fmingr: OptimGr,
    fail: *mut c_int,
    abstol: f64,
    intol: f64,
    ex: *mut c_void,
    ty: c_int,
    trace: c_int,
    fncount: *mut c_int,
    grcount: *mut c_int,
    maxit: c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if maxit <= 0 {
            *fmin = fminfn(n, bvec, ex);
            *fncount = 0;
            *grcount = 0;
            *fail = 0;
            return;
        }
        if trace != 0 {
            Rprintf(c"  Conjugate gradients function minimizer\n".as_ptr());
            match ty {
                1 => Rprintf(c"Method: Fletcher Reeves\n".as_ptr()),
                2 => Rprintf(c"Method: Polak Ribiere\n".as_ptr()),
                3 => Rprintf(c"Method: Beale Sorenson\n".as_ptr()),
                _ => r_error(c"unknown type in \"CG\" method of 'optim'"),
            }
        }
        let nu = n.max(0) as usize;
        let c = r_alloc_f64(nu);
        let g = r_alloc_f64(nu);
        let t = r_alloc_f64(nu);
        let setstep = 1.7;
        *fail = 0;
        let cyclimit = n;
        let tol = intol * (n as f64) * intol.sqrt();
        if trace != 0 {
            Rprintf(c"tolerance used in gradient test=%g\n".as_ptr(), tol);
        }
        let mut f = fminfn(n, bvec, ex);
        if !f.is_finite() {
            r_error(c"function cannot be evaluated at initial parameters");
        }
        *fmin = f;
        let mut funcount: c_int = 1;
        let mut gradcount: c_int = 0;
        let mut steplength = 1.0;

        loop {
            for i in 0..nu {
                *t.add(i) = 0.0;
                *c.add(i) = 0.0;
            }
            let mut cycle: c_int = 0;
            let mut oldstep = 1.0;
            let mut count: usize = 0;
            let mut g1: f64;
            loop {
                cycle += 1;
                if trace != 0 {
                    Rprintf(c"%d %d %f\n".as_ptr(), gradcount, funcount, *fmin);
                    Rprintf(c"parameters ".as_ptr());
                    for i in 1..=nu {
                        Rprintf(c"%10.5f ".as_ptr(), *bvec.add(i - 1));
                        if (i / 7) * 7 == i && i < nu {
                            Rprintf(c"\n".as_ptr());
                        }
                    }
                    Rprintf(c"\n".as_ptr());
                }
                gradcount += 1;
                if gradcount > maxit {
                    *fncount = funcount;
                    *grcount = gradcount;
                    *fail = 1;
                    return;
                }
                fmingr(n, bvec, g, ex);
                g1 = 0.0;
                let mut g2 = 0.0;
                for i in 0..nu {
                    *x.add(i) = *bvec.add(i);
                    let gi = *g.add(i);
                    let ci = *c.add(i);
                    match ty {
                        1 => {
                            g1 += gi * gi;
                            g2 += ci * ci;
                        }
                        2 => {
                            g1 += gi * (gi - ci);
                            g2 += ci * ci;
                        }
                        3 => {
                            g1 += gi * (gi - ci);
                            g2 += *t.add(i) * (gi - ci);
                        }
                        _ => r_error(c"unknown type in \"CG\" method of 'optim'"),
                    }
                    *c.add(i) = gi;
                }
                if g1 > tol {
                    let g3 = if g2 > 0.0 { g1 / g2 } else { 1.0 };
                    let mut gradproj = 0.0;
                    for i in 0..nu {
                        *t.add(i) = *t.add(i) * g3 - *g.add(i);
                        gradproj += *t.add(i) * *g.add(i);
                    }
                    steplength = oldstep;
                    let mut accpoint = false;
                    loop {
                        count = 0;
                        for i in 0..nu {
                            *bvec.add(i) = *x.add(i) + steplength * *t.add(i);
                            if RELTEST + *x.add(i) == RELTEST + *bvec.add(i) {
                                count += 1;
                            }
                        }
                        if count < nu {
                            f = fminfn(n, bvec, ex);
                            funcount += 1;
                            accpoint = f.is_finite() && (f <= *fmin + gradproj * steplength * ACCTOL);
                            if !accpoint {
                                steplength *= STEPREDN;
                                if trace != 0 {
                                    Rprintf(c"*".as_ptr());
                                }
                            } else {
                                *fmin = f;
                            }
                        }
                        if count == nu || accpoint {
                            break;
                        }
                    }
                    if count < nu {
                        let newstep = 2.0 * (f - *fmin - gradproj * steplength);
                        if newstep > 0.0 {
                            let newstep = -(gradproj * steplength * steplength / newstep);
                            for i in 0..nu {
                                *bvec.add(i) = *x.add(i) + newstep * *t.add(i);
                            }
                            *fmin = f;
                            f = fminfn(n, bvec, ex);
                            funcount += 1;
                            if f < *fmin {
                                *fmin = f;
                                if trace != 0 {
                                    Rprintf(c" i< ".as_ptr());
                                }
                            } else {
                                if trace != 0 {
                                    Rprintf(c" i> ".as_ptr());
                                }
                                for i in 0..nu {
                                    *bvec.add(i) = *x.add(i) + steplength * *t.add(i);
                                }
                            }
                        }
                    }
                }
                oldstep = (setstep * steplength).min(1.0);
                if !(count != nu && g1 > tol && cycle != cyclimit) {
                    break;
                }
            }
            if !(cycle != 1 || (count != nu && g1 > tol && *fmin > abstol)) {
                break;
            }
        }
        if trace != 0 {
            Rprintf(c"Exiting from conjugate gradients minimizer\n".as_ptr());
            Rprintf(c"    %d function evaluations used\n".as_ptr(), funcount);
            Rprintf(c"    %d gradient evaluations used\n".as_ptr(), gradcount);
        }
        *fncount = funcount;
        *grcount = gradcount;
    }
}

/// `lbfgsb`: limited-memory BFGS with box constraints (`src/appl/optim.c`).
// R: appl/optim.c:lbfgsb
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn lbfgsb(
    n: c_int,
    m: c_int,
    x: *mut f64,
    l: *mut f64,
    u: *mut f64,
    nbd: *mut c_int,
    fmin: *mut f64,
    fminfn: OptimFn,
    fmingr: OptimGr,
    fail: *mut c_int,
    ex: *mut c_void,
    factr: f64,
    mut pgtol: f64,
    fncount: *mut c_int,
    grcount: *mut c_int,
    maxit: c_int,
    msg: *mut c_char,
    trace: c_int,
    nreport: c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if n == 0 {
            *fncount = 1;
            *grcount = 0;
            *fmin = fminfn(n, u, ex);
            let s = b"NOTHING TO DO\0";
            std::ptr::copy_nonoverlapping(s.as_ptr().cast::<c_char>(), msg, s.len());
            *fail = 0;
            return;
        }
        if nreport <= 0 {
            r_error(c"REPORT must be > 0 (method = \"L-BFGS-B\")");
        }
        let tr = match trace {
            2 => 0,
            3 => nreport,
            4 => 99,
            5 => 100,
            6 => 101,
            _ => -1,
        };
        *fail = 0;
        let nu = n as usize;
        let mu = m as usize;
        let g = r_alloc_f64(nu);
        let wa = s_alloc_f64(2 * mu * nu + 4 * nu + 11 * mu * mu + 8 * mu);
        let iwa = r_alloc_i32(3 * nu);
        let mut task = [0u8; 60];
        task[..5].copy_from_slice(b"START");
        let mut f = 0.0;
        let mut iter: c_int = 0;
        let mut isave = [0 as c_int; 21];
        let mut lb_state = super::lbfgsb::LbfgsbState::default();

        loop {
            super::lbfgsb::setulb(
                &mut lb_state,
                n,
                m,
                x,
                l,
                u,
                nbd,
                &mut f,
                g,
                factr,
                &mut pgtol,
                wa,
                iwa,
                &mut task,
                tr,
                &mut isave,
            );
            if &task[..2] == b"FG" {
                f = fminfn(n, x, ex);
                if !f.is_finite() {
                    r_error(c"L-BFGS-B needs finite values of 'fn'");
                }
                fmingr(n, x, g, ex);
            } else if &task[..5] == b"NEW_X" {
                iter += 1;
                if trace == 1 && (iter % nreport == 0) {
                    Rprintf(c"iter %4d value %f\n".as_ptr(), iter, f);
                }
                if iter > maxit {
                    *fail = 1;
                    break;
                }
            } else if &task[..4] == b"WARN" {
                *fail = 51;
                break;
            } else if &task[..4] == b"CONV" {
                break;
            } else if &task[..5] == b"ERROR" {
                *fail = 52;
                break;
            } else {
                *fail = 52;
                break;
            }
        }
        *fmin = f;
        *fncount = isave[12];
        *grcount = isave[12];
        if trace != 0 {
            Rprintf(c"final  value %f \n".as_ptr(), *fmin);
            if iter < maxit && *fail == 0 {
                Rprintf(c"converged\n".as_ptr());
            } else {
                Rprintf(c"stopped after %i iterations\n".as_ptr(), iter);
            }
        }
        let len = task.iter().position(|&b| b == 0).unwrap_or(59);
        std::ptr::copy_nonoverlapping(task.as_ptr().cast::<c_char>(), msg, len);
        *msg.add(len) = 0;
    }
}

/// `samin`: simulated annealing minimizer (`src/appl/optim.c`).
// R: appl/optim.c:samin
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn samin(
    n: c_int,
    pb: *mut f64,
    yb: *mut f64,
    fminfn: OptimFn,
    maxit: c_int,
    tmax: c_int,
    ti: f64,
    trace: c_int,
    ex: *mut c_void,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if trace < 0 {
            r_error(c"trace, REPORT must be >= 0 (method = \"SANN\")");
        }
        if n == 0 {
            *yb = fminfn(n, pb, ex);
            return;
        }
        let nu = n as usize;
        let p = r_alloc_f64(nu);
        let ptry = r_alloc_f64(nu);
        GetRNGstate();
        *yb = fminfn(n, pb, ex);
        if !(*yb).is_finite() {
            *yb = BIG;
        }
        for j in 0..nu {
            *p.add(j) = *pb.add(j);
        }
        let mut y = *yb;
        if trace != 0 {
            Rprintf(c"sann objective function values\n".as_ptr());
            Rprintf(c"initial       value %f\n".as_ptr(), *yb);
        }
        let scale = 1.0 / ti;
        let mut its: c_int = 1;
        let mut itdoc: c_int = 1;
        while its < maxit {
            let t = ti / ((its as f64) + E1).ln();
            let mut k: c_int = 1;
            while k <= tmax && its < maxit {
                genptry(n, p, ptry, scale * t, ex);
                let mut ytry = fminfn(n, ptry, ex);
                if !ytry.is_finite() {
                    ytry = BIG;
                }
                let dy = ytry - y;
                if dy <= 0.0 || unif_rand() < (-dy / t).exp() {
                    for j in 0..nu {
                        *p.add(j) = *ptry.add(j);
                    }
                    y = ytry;
                    if y <= *yb {
                        for j in 0..nu {
                            *pb.add(j) = *p.add(j);
                        }
                        *yb = y;
                    }
                }
                its += 1;
                k += 1;
            }
            if trace != 0 && (itdoc % trace == 0) {
                Rprintf(c"iter %8d value %f\n".as_ptr(), its - 1, *yb);
            }
            itdoc += 1;
        }
        if trace != 0 {
            Rprintf(c"final         value %f\n".as_ptr(), *yb);
            Rprintf(c"sann stopped after %d iterations\n".as_ptr(), its - 1);
        }
        PutRNGstate();
    }
}
