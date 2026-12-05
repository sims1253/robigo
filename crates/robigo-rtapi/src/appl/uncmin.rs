//! Pure-Rust port of GNU R 4.6.2 `src/appl/uncmin.c`:
//! `fdhess`, `optif9` (Dennis & Schnabel unconstrained minimizer, used by `nlm()`).

use super::Rprintf;
use crate::linpack::dtrsl_;
use std::ffi::{c_int, c_void};

pub type FcnP = unsafe extern "C" fn(c_int, *mut f64, *mut f64, *mut c_void);
pub type D2FcnP = unsafe extern "C" fn(c_int, c_int, *mut f64, *mut f64, *mut c_void);

#[inline]
fn fmax2(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        x + y
    } else if x < y {
        y
    } else {
        x
    }
}

#[inline]
fn fmin2(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        x + y
    } else if x < y {
        x
    } else {
        y
    }
}

#[inline]
unsafe fn ddot1(n: usize, x: *const f64, y: *const f64) -> f64 {
    let mut s = 0.0;
    for i in 0..n {
        // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
        unsafe { s += *x.add(i) * *y.add(i) };
    }
    s
}

#[inline]
unsafe fn dnrm2_1(n: usize, x: *const f64) -> f64 {
    let mut s = 0.0;
    for i in 0..n {
        // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
        let v = unsafe { *x.add(i) };
        s += v * v;
    }
    s.sqrt()
}

#[inline]
unsafe fn dscal1(n: usize, a: f64, x: *mut f64) {
    for i in 0..n {
        // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
        unsafe { *x.add(i) *= a };
    }
}

/// `fdhess`: numerical approximation to the upper triangular Hessian (`src/appl/uncmin.c`).
// R: appl/uncmin.c:fdhess
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn fdhess(
    n: c_int,
    x: *mut f64,
    fval: f64,
    fun: FcnP,
    state: *mut c_void,
    h: *mut f64,
    nfd: c_int,
    step: *mut f64,
    f: *mut f64,
    ndigit: c_int,
    typx: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n.max(0) as usize;
        let nfdu = nfd.max(0) as usize;
        let eta = 10.0f64.powf(-(ndigit as f64) / 3.0);
        for i in 0..nu {
            let mut si = eta * fmax2(*x.add(i), *typx.add(i));
            if *typx.add(i) < 0.0 {
                si = -si;
            }
            let tempi = *x.add(i);
            *x.add(i) += si;
            *step.add(i) = *x.add(i) - tempi;
            fun(n, x, f.add(i), state);
            *x.add(i) = tempi;
        }
        for i in 0..nu {
            let tempi = *x.add(i);
            let si = *step.add(i);
            *x.add(i) += si * 2.0;
            let mut fii = 0.0;
            fun(n, x, &mut fii, state);
            *h.add(i + i * nfdu) = (fval - *f.add(i) + (fii - *f.add(i))) / (si * si);
            *x.add(i) = tempi + si;
            for j in (i + 1)..nu {
                let tempj = *x.add(j);
                let sj = *step.add(j);
                *x.add(j) += sj;
                let mut fij = 0.0;
                fun(n, x, &mut fij, state);
                *h.add(i + j * nfdu) = (fval - *f.add(i) + (fij - *f.add(j))) / (si * sj);
                *x.add(j) = tempj;
            }
            *x.add(i) = tempi;
        }
    }
}

unsafe fn mvmltl(nr: usize, n: usize, a: *const f64, x: *const f64, y: *mut f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        for i in 0..n {
            let mut sum = 0.0;
            for j in 0..=i {
                sum += *a.add(i + j * nr) * *x.add(j);
            }
            *y.add(i) = sum;
        }
    }
}

unsafe fn mvmltu(nr: usize, n: usize, a: *const f64, x: *const f64, y: *mut f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        for i in 0..n {
            *y.add(i) = ddot1(n - i, a.add(i + i * nr), x.add(i));
        }
    }
}

unsafe fn mvmlts(nr: usize, n: usize, a: *const f64, x: *const f64, y: *mut f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        for i in 0..n {
            let mut sum = 0.0;
            for j in 0..=i {
                sum += *a.add(i + j * nr) * *x.add(j);
            }
            for j in (i + 1)..n {
                sum += *a.add(j + i * nr) * *x.add(j);
            }
            *y.add(i) = sum;
        }
    }
}

unsafe fn lltslv(nr: c_int, n: c_int, a: *mut f64, x: *mut f64, b: *const f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if !std::ptr::eq(x, b) {
            std::ptr::copy_nonoverlapping(b, x, n as usize);
        }
        let mut info: c_int = 0;
        let job0: c_int = 0;
        dtrsl_(a, &nr, &n, x, &job0, &mut info);
        let job10: c_int = 10;
        dtrsl_(a, &nr, &n, x, &job10, &mut info);
    }
}

unsafe fn choldc(nr: usize, n: usize, a: *mut f64, diagmx: f64, tol: f64, addmax: &mut f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        *addmax = 0.0;
        let aminl = (diagmx * tol).sqrt();
        let amnlsq = aminl * aminl;
        for i in 0..n {
            for j in 0..i {
                let mut sum = 0.0;
                for k in 0..j {
                    sum += *a.add(i + k * nr) * *a.add(j + k * nr);
                }
                *a.add(i + j * nr) = (*a.add(i + j * nr) - sum) / *a.add(j + j * nr);
            }
            let mut sum = 0.0;
            for k in 0..i {
                sum += *a.add(i + k * nr) * *a.add(i + k * nr);
            }
            let tmp1 = *a.add(i + i * nr) - sum;
            if tmp1 >= amnlsq {
                *a.add(i + i * nr) = tmp1.sqrt();
            } else {
                let mut offmax = 0.0;
                for j in 0..i {
                    let tmp2 = (*a.add(i + j * nr)).abs();
                    if offmax < tmp2 {
                        offmax = tmp2;
                    }
                }
                if offmax <= amnlsq {
                    offmax = amnlsq;
                }
                *a.add(i + i * nr) = offmax.sqrt();
                let tmp2 = offmax - tmp1;
                if *addmax < tmp2 {
                    *addmax = tmp2;
                }
            }
        }
    }
}

unsafe fn qraux1(nr: usize, n: usize, r: *mut f64, i: usize) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let mut r1 = r.add(i + i * nr);
        let mut r2 = r1.add(1);
        for _ in i..n {
            std::ptr::swap(r1, r2);
            r1 = r1.add(nr);
            r2 = r2.add(nr);
        }
    }
}

unsafe fn qraux2(nr: usize, n: usize, r: *mut f64, i: usize, a: f64, b: f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let den = a.hypot(b);
        let c = a / den;
        let s = b / den;
        let mut r1 = r.add(i + i * nr);
        let mut r2 = r1.add(1);
        for _ in i..n {
            let y = *r1;
            let z = *r2;
            *r1 = c * y - s * z;
            *r2 = s * y + c * z;
            r1 = r1.add(nr);
            r2 = r2.add(nr);
        }
    }
}

unsafe fn qrupdt(nr: usize, n: usize, a: *mut f64, u: *mut f64, v: *const f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let mut k = n.saturating_sub(1);
        while k > 0 && *u.add(k) == 0.0 {
            k -= 1;
        }
        if k > 0 {
            let mut ii = k;
            while ii > 0 {
                let i = ii - 1;
                if *u.add(i) == 0.0 {
                    qraux1(nr, n, a, i);
                    *u.add(i) = *u.add(ii);
                } else {
                    qraux2(nr, n, a, i, *u.add(i), -*u.add(ii));
                    *u.add(i) = (*u.add(i)).hypot(*u.add(ii));
                }
                ii = i;
            }
        }
        for j in 0..n {
            *a.add(j * nr) += *u.add(0) * *v.add(j);
        }
        for i in 0..k {
            if *a.add(i + i * nr) == 0.0 {
                qraux1(nr, n, a, i);
            } else {
                let t1 = *a.add(i + i * nr);
                let t2 = -*a.add(i + 1 + i * nr);
                qraux2(nr, n, a, i, t1, t2);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn tregup(
    nr: usize,
    n: c_int,
    x: *const f64,
    f: f64,
    g: *const f64,
    a: *const f64,
    fcn: FcnP,
    state: *mut c_void,
    sc: *const f64,
    sx: *const f64,
    nwtake: bool,
    stepmx: f64,
    steptl: f64,
    dlt: &mut f64,
    iretcd: &mut c_int,
    xplsp: *mut f64,
    fplsp: &mut f64,
    xpls: *mut f64,
    fpls: &mut f64,
    mxtake: &mut bool,
    method: c_int,
    udiag: *const f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n as usize;
        *mxtake = false;
        for i in 0..nu {
            *xpls.add(i) = *x.add(i) + *sc.add(i);
        }
        fcn(n, xpls, fpls, state);
        let dltf = *fpls - f;
        let slp = ddot1(nu, g, sc);

        if *iretcd == 3 && (*fpls >= *fplsp || dltf > slp * 1e-4) {
            *iretcd = 0;
            for i in 0..nu {
                *xpls.add(i) = *xplsp.add(i);
            }
            *fpls = *fplsp;
            *dlt *= 0.5;
        } else if dltf > slp * 1e-4 {
            let mut rln = 0.0;
            for i in 0..nu {
                let temp1 = (*sc.add(i)).abs() / fmax2((*xpls.add(i)).abs(), 1.0 / *sx.add(i));
                if rln < temp1 {
                    rln = temp1;
                }
            }
            if rln < steptl {
                *iretcd = 1;
            } else {
                *iretcd = 2;
                let dltmp = -slp * *dlt / ((dltf - slp) * 2.0);
                if dltmp < *dlt * 0.1 {
                    *dlt *= 0.1;
                } else {
                    *dlt = dltmp;
                }
            }
        } else {
            let mut dltfp = 0.0;
            if method == 2 {
                for i in 0..nu {
                    let mut temp1 = 0.0;
                    for j in i..nu {
                        temp1 += *a.add(j + i * nr) * *sc.add(j);
                    }
                    dltfp += temp1 * temp1;
                }
            } else {
                for i in 0..nu {
                    dltfp += *udiag.add(i) * *sc.add(i) * *sc.add(i);
                    let mut temp1 = 0.0;
                    for j in (i + 1)..nu {
                        temp1 += *a.add(i + j * nr) * *sc.add(i) * *sc.add(j);
                    }
                    dltfp += temp1 * 2.0;
                }
            }
            dltfp = slp + dltfp / 2.0;
            if *iretcd != 2 && (dltfp - dltf).abs() <= dltf.abs() * 0.1 && nwtake && *dlt <= stepmx * 0.99 {
                *iretcd = 3;
                for i in 0..nu {
                    *xplsp.add(i) = *xpls.add(i);
                }
                *fplsp = *fpls;
                *dlt = fmin2(*dlt * 2.0, stepmx);
            } else {
                *iretcd = 0;
                if *dlt > stepmx * 0.99 {
                    *mxtake = true;
                }
                if dltf >= dltfp * 0.1 {
                    *dlt *= 0.5;
                } else if dltf <= dltfp * 0.75 {
                    *dlt = fmin2(*dlt * 2.0, stepmx);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn lnsrch(
    n: c_int,
    x: *const f64,
    f: f64,
    g: *const f64,
    p: *mut f64,
    xpls: *mut f64,
    fpls: &mut f64,
    fcn: FcnP,
    state: *mut c_void,
    mxtake: &mut bool,
    iretcd: &mut c_int,
    stepmx: f64,
    steptl: f64,
    sx: *const f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n as usize;
        let mut firstback = true;
        let mut pfpls = 0.0;
        let mut plmbda = 0.0;
        let mut temp1 = 0.0;
        for i in 0..nu {
            temp1 += *sx.add(i) * *sx.add(i) * *p.add(i) * *p.add(i);
        }
        let mut sln = temp1.sqrt();
        if sln > stepmx {
            let scl = stepmx / sln;
            dscal1(nu, scl, p);
            sln = stepmx;
        }
        let slp = ddot1(nu, g, p);
        let mut rln = 0.0;
        for i in 0..nu {
            let t = (*p.add(i)).abs() / fmax2((*x.add(i)).abs(), 1.0 / *sx.add(i));
            if rln < t {
                rln = t;
            }
        }
        let rmnlmb = steptl / rln;
        let mut lambda = 1.0;
        *mxtake = false;
        *iretcd = 2;
        while *iretcd > 1 {
            for i in 0..nu {
                *xpls.add(i) = *x.add(i) + lambda * *p.add(i);
            }
            fcn(n, xpls, fpls, state);
            if *fpls <= f + slp * 1e-4 * lambda {
                *iretcd = 0;
                if lambda == 1.0 && sln > stepmx * 0.99 {
                    *mxtake = true;
                }
                return;
            }
            if lambda < rmnlmb {
                *iretcd = 1;
                return;
            }
            if *fpls >= f64::MAX {
                lambda *= 0.1;
                firstback = true;
            } else {
                let mut tlmbda;
                if firstback {
                    tlmbda = -lambda * slp / ((*fpls - f - slp) * 2.0);
                    firstback = false;
                } else {
                    let t1 = *fpls - f - lambda * slp;
                    let t2 = pfpls - f - plmbda * slp;
                    let t3 = 1.0 / (lambda - plmbda);
                    let a3 = 3.0 * t3 * (t1 / (lambda * lambda) - t2 / (plmbda * plmbda));
                    let b = t3 * (t2 * lambda / (plmbda * plmbda) - t1 * plmbda / (lambda * lambda));
                    let disc = b * b - a3 * slp;
                    if disc > b * b {
                        tlmbda = (-b + if a3 < 0.0 { -disc.sqrt() } else { disc.sqrt() }) / a3;
                    } else {
                        tlmbda = (-b + if a3 < 0.0 { disc.sqrt() } else { -disc.sqrt() }) / a3;
                    }
                    if tlmbda > lambda * 0.5 {
                        tlmbda = lambda * 0.5;
                    }
                }
                plmbda = lambda;
                pfpls = *fpls;
                if tlmbda < lambda * 0.1 {
                    lambda *= 0.1;
                } else {
                    lambda = tlmbda;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn dog_1step(
    nr: usize,
    n: usize,
    g: *const f64,
    a: *const f64,
    p: *const f64,
    sx: *const f64,
    rnwtln: f64,
    dlt: &mut f64,
    nwtake: &mut bool,
    fstdog: &mut bool,
    ssd: *mut f64,
    v: *mut f64,
    cln: &mut f64,
    eta: &mut f64,
    sc: *mut f64,
    stepmx: f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        *nwtake = rnwtln <= *dlt;
        if *nwtake {
            for i in 0..n {
                *sc.add(i) = *p.add(i);
            }
            *dlt = rnwtln;
            return;
        }
        if *fstdog {
            *fstdog = false;
            let mut alpha = 0.0;
            for i in 0..n {
                alpha += *g.add(i) * *g.add(i) / (*sx.add(i) * *sx.add(i));
            }
            let mut bet = 0.0;
            for i in 0..n {
                let mut tmp = 0.0;
                for j in i..n {
                    tmp += *a.add(j + i * nr) * *g.add(j) / (*sx.add(j) * *sx.add(j));
                }
                bet += tmp * tmp;
            }
            for i in 0..n {
                *ssd.add(i) = -(alpha / bet) * *g.add(i) / *sx.add(i);
            }
            *cln = alpha * alpha.sqrt() / bet;
            *eta = (0.8 * alpha * alpha / (-bet * ddot1(n, g, p))) + 0.2;
            for i in 0..n {
                *v.add(i) = *eta * *sx.add(i) * *p.add(i) - *ssd.add(i);
            }
            if *dlt == -1.0 {
                *dlt = fmin2(*cln, stepmx);
            }
        }
        if *eta * rnwtln <= *dlt {
            for i in 0..n {
                *sc.add(i) = *dlt / rnwtln * *p.add(i);
            }
        } else if *cln >= *dlt {
            for i in 0..n {
                *sc.add(i) = *dlt / *cln * *ssd.add(i) / *sx.add(i);
            }
        } else {
            let dot1 = ddot1(n, v, ssd);
            let dot2 = ddot1(n, v, v);
            let alam = (-dot1 + (dot1 * dot1 - dot2 * (*cln * *cln - *dlt * *dlt)).sqrt()) / dot2;
            for i in 0..n {
                *sc.add(i) = (*ssd.add(i) + alam * *v.add(i)) / *sx.add(i);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn dogdrv(
    nr: usize,
    n: c_int,
    x: *const f64,
    f: f64,
    g: *const f64,
    a: *const f64,
    p: *const f64,
    xpls: *mut f64,
    fpls: &mut f64,
    fcn: FcnP,
    state: *mut c_void,
    sx: *const f64,
    stepmx: f64,
    steptl: f64,
    dlt: &mut f64,
    iretcd: &mut c_int,
    mxtake: &mut bool,
    sc: *mut f64,
    wrk1: *mut f64,
    wrk2: *mut f64,
    wrk3: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n as usize;
        let mut tmp = 0.0;
        for i in 0..nu {
            tmp += *sx.add(i) * *sx.add(i) * *p.add(i) * *p.add(i);
        }
        let rnwtln = tmp.sqrt();
        *iretcd = 4;
        let mut fstdog = true;
        let mut nwtake = false;
        let mut fplsp = 0.0;
        let mut eta = 0.0;
        let mut cln = 0.0;
        while *iretcd > 1 {
            dog_1step(
                nr,
                nu,
                g,
                a,
                p,
                sx,
                rnwtln,
                dlt,
                &mut nwtake,
                &mut fstdog,
                wrk1,
                wrk2,
                &mut cln,
                &mut eta,
                sc,
                stepmx,
            );
            tregup(
                nr, n, x, f, g, a, fcn, state, sc, sx, nwtake, stepmx, steptl, dlt, iretcd, wrk3, &mut fplsp, xpls,
                fpls, mxtake, 2, wrk1,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn hook_1step(
    nr: c_int,
    n: c_int,
    g: *const f64,
    a: *mut f64,
    udiag: *const f64,
    p: *const f64,
    sx: *const f64,
    rnwtln: f64,
    dlt: &mut f64,
    amu: &mut f64,
    dltp: f64,
    phi: &mut f64,
    phip0: &mut f64,
    fstime: &mut bool,
    sc: *mut f64,
    nwtake: &mut bool,
    wrk0: *mut f64,
    epsm: f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nru = nr as usize;
        let nu = n as usize;
        let job: c_int = 0;
        let mut info: c_int = 0;
        const HI: f64 = 1.5;
        const ALO: f64 = 0.75;

        *nwtake = rnwtln <= HI * *dlt;
        if *nwtake {
            for i in 0..nu {
                *sc.add(i) = *p.add(i);
            }
            *dlt = fmin2(*dlt, rnwtln);
            *amu = 0.0;
            return;
        }
        if *amu > 0.0 {
            *amu -= (*phi + dltp) * (dltp - *dlt + *phi) / (*dlt * *phip0);
        }
        *phi = rnwtln - *dlt;
        if *fstime {
            for i in 0..nu {
                *wrk0.add(i) = *sx.add(i) * *sx.add(i) * *p.add(i);
            }
            dtrsl_(a, &nr, &n, wrk0, &job, &mut info);
            let temp1 = dnrm2_1(nu, wrk0);
            *phip0 = -(temp1 * temp1) / rnwtln;
            *fstime = false;
        }
        let mut phip = *phip0;
        let mut amulo = -(*phi) / phip;
        let mut amuup = 0.0;
        for i in 0..nu {
            amuup += *g.add(i) * *g.add(i) / (*sx.add(i) * *sx.add(i));
        }
        amuup = amuup.sqrt() / *dlt;

        loop {
            if *amu < amulo || *amu > amuup {
                *amu = fmax2((amulo * amuup).sqrt(), amuup * 0.001);
            }
            for i in 0..nu {
                *a.add(i + i * nru) = *udiag.add(i) + *amu * *sx.add(i) * *sx.add(i);
                for j in 0..i {
                    *a.add(i + j * nru) = *a.add(j + i * nru);
                }
            }
            let mut addmax = 0.0;
            choldc(nru, nu, a, 0.0, epsm.sqrt(), &mut addmax);
            for i in 0..nu {
                *wrk0.add(i) = -*g.add(i);
            }
            lltslv(nr, n, a, sc, wrk0);
            let mut stepln = 0.0;
            for i in 0..nu {
                stepln += *sx.add(i) * *sx.add(i) * *sc.add(i) * *sc.add(i);
            }
            stepln = stepln.sqrt();
            *phi = stepln - *dlt;
            for i in 0..nu {
                *wrk0.add(i) = *sx.add(i) * *sx.add(i) * *sc.add(i);
            }
            dtrsl_(a, &nr, &n, wrk0, &job, &mut info);
            let temp1 = dnrm2_1(nu, wrk0);
            phip = -(temp1 * temp1) / stepln;
            if (ALO * *dlt <= stepln && stepln <= HI * *dlt) || (amuup - amulo > 0.0) {
                break;
            }
            let t = (*amu - *phi) / phip;
            amulo = fmax2(amulo, t);
            if *phi < 0.0 {
                amuup = fmin2(amuup, *amu);
            }
            *amu -= stepln * *phi / (*dlt * phip);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn hookdrv(
    nr: c_int,
    n: c_int,
    x: *const f64,
    f: f64,
    g: *const f64,
    a: *mut f64,
    udiag: *const f64,
    p: *const f64,
    xpls: *mut f64,
    fpls: &mut f64,
    fcn: FcnP,
    state: *mut c_void,
    sx: *const f64,
    stepmx: f64,
    steptl: f64,
    dlt: &mut f64,
    iretcd: &mut c_int,
    mxtake: &mut bool,
    amu: &mut f64,
    dltp: &mut f64,
    phi: &mut f64,
    phip0: &mut f64,
    sc: *mut f64,
    xplsp: *mut f64,
    wrk0: *mut f64,
    epsm: f64,
    itncnt: c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nru = nr as usize;
        let nu = n as usize;
        let mut tmp = 0.0;
        for i in 0..nu {
            tmp += *sx.add(i) * *sx.add(i) * *p.add(i) * *p.add(i);
        }
        let rnwtln = tmp.sqrt();
        if itncnt == 1 {
            *amu = 0.0;
            if *dlt == -1.0 {
                let mut alpha = 0.0;
                for i in 0..nu {
                    alpha += *g.add(i) * *g.add(i) / (*sx.add(i) * *sx.add(i));
                }
                let mut bet = 0.0;
                for i in 0..nu {
                    let mut t = 0.0;
                    for j in i..nu {
                        t += *a.add(j + i * nru) * *g.add(j) / (*sx.add(j) * *sx.add(j));
                    }
                    bet += t * t;
                }
                *dlt = (alpha * alpha.sqrt() / bet).min(stepmx);
            }
        }
        *iretcd = 4;
        let mut fstime = true;
        let mut nwtake = false;
        let mut fplsp = 0.0;
        while *iretcd > 1 {
            hook_1step(
                nr,
                n,
                g,
                a,
                udiag,
                p,
                sx,
                rnwtln,
                dlt,
                amu,
                *dltp,
                phi,
                phip0,
                &mut fstime,
                sc,
                &mut nwtake,
                wrk0,
                epsm,
            );
            *dltp = *dlt;
            tregup(
                nru, n, x, f, g, a, fcn, state, sc, sx, nwtake, stepmx, steptl, dlt, iretcd, xplsp, &mut fplsp, xpls,
                fpls, mxtake, 3, udiag,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn secunf(
    nr: usize,
    n: usize,
    x: *const f64,
    g: *const f64,
    a: *mut f64,
    udiag: *const f64,
    xpls: *const f64,
    gpls: *const f64,
    epsm: f64,
    itncnt: c_int,
    rnf: f64,
    iagflg: c_int,
    noupdt: &mut bool,
    s: *mut f64,
    y: *mut f64,
    t: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        for i in 0..n {
            *a.add(i + i * nr) = *udiag.add(i);
            for j in 0..i {
                *a.add(i + j * nr) = *a.add(j + i * nr);
            }
        }
        *noupdt = itncnt == 1;
        for i in 0..n {
            *s.add(i) = *xpls.add(i) - *x.add(i);
            *y.add(i) = *gpls.add(i) - *g.add(i);
        }
        let den1 = ddot1(n, s, y);
        let snorm2 = dnrm2_1(n, s);
        let ynrm2 = dnrm2_1(n, y);
        if den1 < epsm.sqrt() * snorm2 * ynrm2 {
            return;
        }
        mvmlts(nr, n, a, s, t);
        let mut den2 = ddot1(n, s, t);
        if *noupdt {
            let gam = den1 / den2;
            den2 *= gam;
            for j in 0..n {
                *t.add(j) *= gam;
                for i in j..n {
                    *a.add(i + j * nr) *= gam;
                }
            }
            *noupdt = false;
        }
        let mut skpupd = true;
        for i in 0..n {
            let mut tol = rnf * fmax2((*g.add(i)).abs(), (*gpls.add(i)).abs());
            if iagflg == 0 {
                tol /= rnf.sqrt();
            }
            if (*y.add(i) - *t.add(i)).abs() >= tol {
                skpupd = false;
                break;
            }
        }
        if skpupd {
            return;
        }
        for j in 0..n {
            for i in j..n {
                *a.add(i + j * nr) += *y.add(i) * *y.add(j) / den1 - *t.add(i) * *t.add(j) / den2;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn secfac(
    nr: usize,
    n: usize,
    x: *const f64,
    g: *const f64,
    a: *mut f64,
    xpls: *const f64,
    gpls: *const f64,
    epsm: f64,
    itncnt: c_int,
    rnf: f64,
    iagflg: c_int,
    noupdt: &mut bool,
    s: *mut f64,
    y: *mut f64,
    u: *mut f64,
    w: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        *noupdt = itncnt == 1;
        for i in 0..n {
            *s.add(i) = *xpls.add(i) - *x.add(i);
            *y.add(i) = *gpls.add(i) - *g.add(i);
        }
        let den1 = ddot1(n, s, y);
        let snorm2 = dnrm2_1(n, s);
        let ynrm2 = dnrm2_1(n, y);
        if den1 < epsm.sqrt() * snorm2 * ynrm2 {
            return;
        }
        mvmltu(nr, n, a, s, u);
        let mut den2 = ddot1(n, u, u);
        let mut alp = (den1 / den2).sqrt();
        if *noupdt {
            for j in 0..n {
                *u.add(j) *= alp;
                for i in j..n {
                    *a.add(i + j * nr) *= alp;
                }
            }
            *noupdt = false;
            den2 = den1;
            alp = 1.0;
        }
        mvmltl(nr, n, a, u, w);
        let reltol = if iagflg == 0 { rnf.sqrt() } else { rnf };
        let mut skpupd = true;
        for i in 0..n {
            if (*y.add(i) - *w.add(i)).abs() >= reltol * fmax2((*g.add(i)).abs(), (*gpls.add(i)).abs()) {
                skpupd = false;
                break;
            }
        }
        if skpupd {
            return;
        }
        for i in 0..n {
            *w.add(i) = *y.add(i) - alp * *w.add(i);
        }
        let _ = den2;
        alp /= den1;
        for i in 0..n {
            *u.add(i) *= alp;
        }
        for i in 1..n {
            for j in 0..i {
                *a.add(j + i * nr) = *a.add(i + j * nr);
                *a.add(i + j * nr) = 0.0;
            }
        }
        qrupdt(nr, n, a, u, w);
        for i in 1..n {
            for j in 0..i {
                *a.add(i + j * nr) = *a.add(j + i * nr);
            }
        }
    }
}

unsafe fn chlhsn(nr: usize, n: usize, a: *mut f64, epsm: f64, sx: *const f64, udiag: *mut f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        for j in 0..n {
            for i in j..n {
                *a.add(i + j * nr) /= *sx.add(i) * *sx.add(j);
            }
        }
        let tol = epsm.sqrt();
        let mut diagmx = *a.add(0);
        let mut diagmn = *a.add(0);
        for i in 1..n {
            let tmp = *a.add(i + i * nr);
            if diagmn > tmp {
                diagmn = tmp;
            }
            if diagmx < tmp {
                diagmx = tmp;
            }
        }
        let posmax = fmax2(diagmx, 0.0);
        if diagmn <= posmax * tol {
            let mut amu = tol * (posmax - diagmn) - diagmn;
            if amu == 0.0 {
                let mut offmax = 0.0;
                for i in 1..n {
                    for j in 0..i {
                        let tmp = (*a.add(i + j * nr)).abs();
                        if offmax < tmp {
                            offmax = tmp;
                        }
                    }
                }
                amu = if offmax == 0.0 { 1.0 } else { offmax * (tol + 1.0) };
            }
            for i in 0..n {
                *a.add(i + i * nr) += amu;
            }
            diagmx += amu;
        }
        for i in 0..n {
            *udiag.add(i) = *a.add(i + i * nr);
            for j in 0..i {
                *a.add(j + i * nr) = *a.add(i + j * nr);
            }
        }
        let mut addmax = 0.0;
        choldc(nr, n, a, diagmx, tol, &mut addmax);
        if addmax > 0.0 {
            for i in 0..n {
                *a.add(i + i * nr) = *udiag.add(i);
                for j in 0..i {
                    *a.add(i + j * nr) = *a.add(j + i * nr);
                }
            }
            let mut evmin = 0.0;
            let mut evmax = *a.add(0);
            for i in 0..n {
                let mut offrow = 0.0;
                for j in 0..i {
                    offrow += (*a.add(i + j * nr)).abs();
                }
                for j in (i + 1)..n {
                    offrow += (*a.add(j + i * nr)).abs();
                }
                let t1 = *a.add(i + i * nr) - offrow;
                if evmin > t1 {
                    evmin = t1;
                }
                let t2 = *a.add(i + i * nr) + offrow;
                if evmax < t2 {
                    evmax = t2;
                }
            }
            let sdd = tol * (evmax - evmin) - evmin;
            let amu = fmin2(sdd, addmax);
            for i in 0..n {
                *a.add(i + i * nr) += amu;
                *udiag.add(i) = *a.add(i + i * nr);
            }
            choldc(nr, n, a, 0.0, tol, &mut addmax);
        }
        for j in 0..n {
            for i in j..n {
                *a.add(i + j * nr) *= *sx.add(i);
            }
            for i in 0..j {
                *a.add(i + j * nr) *= *sx.add(i) * *sx.add(j);
            }
            *udiag.add(j) *= *sx.add(j) * *sx.add(j);
        }
    }
}

unsafe fn hsnint(nr: usize, n: usize, a: *mut f64, sx: *const f64, method: c_int) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        for i in 0..n {
            *a.add(i + i * nr) = if method == 3 { *sx.add(i) * *sx.add(i) } else { *sx.add(i) };
            for j in 0..i {
                *a.add(i + j * nr) = 0.0;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn fstofd(
    nr: usize,
    m: usize,
    n: c_int,
    xpls: *mut f64,
    fcn: FcnP,
    state: *mut c_void,
    fpls: *const f64,
    a: *mut f64,
    sx: *const f64,
    rnoise: f64,
    fhat: *mut f64,
    icase: c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n as usize;
        for j in 0..nu {
            let stepsz = rnoise.sqrt() * fmax2((*xpls.add(j)).abs(), 1.0 / *sx.add(j));
            let xtmpj = *xpls.add(j);
            *xpls.add(j) = xtmpj + stepsz;
            fcn(n, xpls, fhat, state);
            *xpls.add(j) = xtmpj;
            for i in 0..m {
                *a.add(i + j * nr) = (*fhat.add(i) - *fpls.add(i)) / stepsz;
            }
        }
        if icase == 3 && nu > 1 {
            for i in 1..m {
                for j in 0..i {
                    *a.add(i + j * nr) = (*a.add(i + j * nr) + *a.add(j + i * nr)) / 2.0;
                }
            }
        }
    }
}

unsafe fn fstocd(n: c_int, x: *mut f64, fcn: FcnP, state: *mut c_void, sx: *const f64, rnoise: f64, g: *mut f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n as usize;
        for i in 0..nu {
            let xtempi = *x.add(i);
            let stepi = rnoise.powf(1.0 / 3.0) * fmax2(xtempi.abs(), 1.0 / *sx.add(i));
            *x.add(i) = xtempi + stepi;
            let mut fplus = 0.0;
            fcn(n, x, &mut fplus, state);
            *x.add(i) = xtempi - stepi;
            let mut fminus = 0.0;
            fcn(n, x, &mut fminus, state);
            *x.add(i) = xtempi;
            *g.add(i) = (fplus - fminus) / (stepi * 2.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn sndofd(
    nr: usize,
    n: c_int,
    xpls: *mut f64,
    fcn: FcnP,
    state: *mut c_void,
    fpls: f64,
    a: *mut f64,
    sx: *const f64,
    rnoise: f64,
    stepsz: *mut f64,
    anbr: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n as usize;
        for i in 0..nu {
            let xtmpi = *xpls.add(i);
            *stepsz.add(i) = rnoise.powf(1.0 / 3.0) * fmax2(xtmpi.abs(), 1.0 / *sx.add(i));
            *xpls.add(i) = xtmpi + *stepsz.add(i);
            fcn(n, xpls, anbr.add(i), state);
            *xpls.add(i) = xtmpi;
        }
        for i in 0..nu {
            let xtmpi = *xpls.add(i);
            let si = *stepsz.add(i);
            *xpls.add(i) = xtmpi + si * 2.0;
            let mut fhat = 0.0;
            fcn(n, xpls, &mut fhat, state);
            *a.add(i + i * nr) = ((fpls - *anbr.add(i)) + (fhat - *anbr.add(i))) / (si * si);
            if i == 0 {
                *xpls.add(i) = xtmpi;
                continue;
            }
            *xpls.add(i) = xtmpi + si;
            for j in 0..i {
                let xtmpj = *xpls.add(j);
                *xpls.add(j) = xtmpj + *stepsz.add(j);
                fcn(n, xpls, &mut fhat, state);
                *a.add(i + j * nr) = ((fpls - *anbr.add(i)) + (fhat - *anbr.add(j))) / (si * *stepsz.add(j));
                *xpls.add(j) = xtmpj;
            }
            *xpls.add(i) = xtmpi;
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn grdchk(
    n: c_int,
    x: *mut f64,
    fcn: FcnP,
    state: *mut c_void,
    f: f64,
    g: *const f64,
    typsiz: *const f64,
    sx: *const f64,
    fscale: f64,
    rnf: f64,
    analtl: f64,
    wrk1: *mut f64,
    msg: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let mut wrk = 0.0;
        fstofd(1, 1, n, x, fcn, state, &f, wrk1, sx, rnf, &mut wrk, 1);
        for i in 0..n as usize {
            let gs = fmax2(f.abs(), fscale) / fmax2((*x.add(i)).abs(), *typsiz.add(i));
            if (*g.add(i) - *wrk1.add(i)).abs() > fmax2((*g.add(i)).abs(), gs) * analtl {
                *msg = -21;
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn heschk(
    nr: c_int,
    n: c_int,
    x: *mut f64,
    fcn: FcnP,
    d1fcn: FcnP,
    d2fcn: D2FcnP,
    state: *mut c_void,
    f: f64,
    g: *const f64,
    a: *mut f64,
    typsiz: *const f64,
    sx: *const f64,
    rnf: f64,
    analtl: f64,
    iagflg: c_int,
    udiag: *mut f64,
    wrk1: *mut f64,
    wrk2: *mut f64,
    msg: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nru = nr as usize;
        let nu = n as usize;
        if iagflg != 0 {
            fstofd(nru, nu, n, x, d1fcn, state, g, a, sx, rnf, wrk1, 3);
        } else {
            sndofd(nru, n, x, fcn, state, f, a, sx, rnf, wrk1, wrk2);
        }
        for j in 0..nu {
            *udiag.add(j) = *a.add(j + j * nru);
            for i in (j + 1)..nu {
                *a.add(j + i * nru) = *a.add(i + j * nru);
            }
        }
        d2fcn(nr, n, x, a, state);
        for j in 0..nu {
            let hs = fmax2((*g.add(j)).abs(), 1.0) / fmax2((*x.add(j)).abs(), *typsiz.add(j));
            if (*a.add(j + j * nru) - *udiag.add(j)).abs() > fmax2((*udiag.add(j)).abs(), hs) * analtl {
                *msg = -22;
                return;
            }
            for i in (j + 1)..nu {
                let temp1 = *a.add(i + j * nru);
                let temp2 = (temp1 - *a.add(j + i * nru)).abs();
                if temp2 > fmax2(temp1.abs(), hs) * analtl {
                    *msg = -22;
                    return;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn opt_stop(
    n: usize,
    xpls: *const f64,
    fpls: f64,
    gpls: *const f64,
    x: *const f64,
    itncnt: c_int,
    icscmx: &mut c_int,
    gradtl: f64,
    steptl: f64,
    sx: *const f64,
    fscale: f64,
    itnlim: c_int,
    iretcd: c_int,
    mxtake: bool,
) -> c_int {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if iretcd == 1 {
            return 3;
        }
        let d = fmax2(fpls.abs(), fscale);
        let mut rgx = 0.0;
        for i in 0..n {
            let relgrd = (*gpls.add(i)).abs() * fmax2((*xpls.add(i)).abs(), 1.0 / *sx.add(i)) / d;
            if rgx < relgrd {
                rgx = relgrd;
            }
        }
        let mut jtrmcd = 1;
        if rgx > gradtl {
            if itncnt == 0 {
                return 0;
            }
            let mut rsx = 0.0;
            for i in 0..n {
                let relstp = (*xpls.add(i) - *x.add(i)).abs() / fmax2((*xpls.add(i)).abs(), 1.0 / *sx.add(i));
                if rsx < relstp {
                    rsx = relstp;
                }
            }
            jtrmcd = 2;
            if rsx > steptl {
                jtrmcd = 4;
                if itncnt < itnlim {
                    if !mxtake {
                        *icscmx = 0;
                        return 0;
                    } else {
                        *icscmx += 1;
                        if *icscmx < 5 {
                            return 0;
                        }
                        jtrmcd = 5;
                    }
                }
            }
        }
        jtrmcd
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn optchk(
    n: c_int,
    x: *const f64,
    typsiz: *mut f64,
    sx: *mut f64,
    fscale: &mut f64,
    gradtl: f64,
    itnlim: &mut c_int,
    ndigit: &mut c_int,
    epsm: f64,
    dlt: &mut f64,
    method: &mut c_int,
    iexp: &mut c_int,
    iagflg: &mut c_int,
    iahflg: &mut c_int,
    stepmx: &mut f64,
    msg: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if *method < 1 || *method > 3 {
            *method = 1;
        }
        if *iagflg != 1 {
            *iagflg = 0;
        }
        if *iahflg != 1 {
            *iahflg = 0;
        }
        if *iexp != 0 {
            *iexp = 1;
        }
        if (*msg / 2) % 2 == 1 && *iagflg == 0 {
            *msg = -6;
            return;
        }
        if (*msg / 4) % 2 == 1 && *iahflg == 0 {
            *msg = -7;
            return;
        }
        if n <= 0 {
            *msg = -1;
            return;
        }
        if n == 1 && *msg % 2 == 0 {
            *msg = -2;
            return;
        }
        let nu = n as usize;
        for i in 0..nu {
            if *typsiz.add(i) == 0.0 {
                *typsiz.add(i) = 1.0;
            } else if *typsiz.add(i) < 0.0 {
                *typsiz.add(i) = -*typsiz.add(i);
            }
            *sx.add(i) = 1.0 / *typsiz.add(i);
        }
        if *stepmx <= 0.0 {
            let mut stpsiz = 0.0;
            for i in 0..nu {
                stpsiz += *x.add(i) * *x.add(i) * *sx.add(i) * *sx.add(i);
            }
            *stepmx = 1000.0 * fmax2(stpsiz.sqrt(), 1.0);
        }
        if *fscale == 0.0 {
            *fscale = 1.0;
        } else if *fscale < 0.0 {
            *fscale = -*fscale;
        }
        if gradtl < 0.0 {
            *msg = -3;
            return;
        }
        if *itnlim <= 0 {
            *msg = -4;
            return;
        }
        if *ndigit == 0 {
            *msg = -5;
            return;
        } else if *ndigit < 0 {
            *ndigit = (-epsm.log10()) as c_int;
        }
        if *dlt <= 0.0 {
            *dlt = -1.0;
        } else if *dlt > *stepmx {
            *dlt = *stepmx;
        }
    }
}

unsafe fn print_reals_vec(x: *const f64, n: c_int) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let zero: c_int = 0;
        crate::linpack::dblepr_(c"".as_ptr(), &zero, x, &n, 0);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn prt_result(n: c_int, x: *const f64, f: f64, g: *const f64, p: *const f64, itncnt: c_int, iflg: c_int) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        Rprintf(c"iteration = %d\n".as_ptr(), itncnt);
        if iflg != 0 {
            Rprintf(c"Step:\n".as_ptr());
            print_reals_vec(p, n);
        }
        Rprintf(c"Parameter:\n".as_ptr());
        print_reals_vec(x, n);
        Rprintf(c"Function Value\n".as_ptr());
        print_reals_vec(&f, 1);
        Rprintf(c"Gradient:\n".as_ptr());
        print_reals_vec(g, n);
        Rprintf(c"\n".as_ptr());
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn optdrv_end(
    n: c_int,
    xpls: *mut f64,
    x: *const f64,
    gpls: *mut f64,
    g: *const f64,
    fpls: &mut f64,
    f: f64,
    p: *const f64,
    itncnt: c_int,
    itrmcd: c_int,
    msg: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if itrmcd == 3 {
            *fpls = f;
            for i in 0..n as usize {
                *xpls.add(i) = *x.add(i);
                *gpls.add(i) = *g.add(i);
            }
        }
        if (*msg / 8) % 2 == 0 {
            prt_result(n, xpls, *fpls, gpls, p, itncnt, 0);
        }
        *msg = 0;
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn optdrv(
    nr: c_int,
    n: c_int,
    x: *mut f64,
    fcn: FcnP,
    d1fcn: FcnP,
    d2fcn: D2FcnP,
    state: *mut c_void,
    typsiz: *mut f64,
    mut fscale: f64,
    mut method: c_int,
    mut iexp: c_int,
    msg: &mut c_int,
    mut ndigit: c_int,
    mut itnlim: c_int,
    mut iagflg: c_int,
    mut iahflg: c_int,
    mut dlt: f64,
    gradtl: f64,
    mut stepmx: f64,
    steptl: f64,
    xpls: *mut f64,
    fpls: &mut f64,
    gpls: *mut f64,
    itrmcd: &mut c_int,
    a: *mut f64,
    udiag: *mut f64,
    g: *mut f64,
    p: *mut f64,
    sx: *mut f64,
    wrk0: *mut f64,
    wrk1: *mut f64,
    wrk2: *mut f64,
    wrk3: *mut f64,
    itncnt: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nru = nr as usize;
        let nu = n.max(0) as usize;
        let mut mxtake = false;
        let mut noupdt = false;
        let mut iretcd: c_int;
        let mut icscmx: c_int = 0;
        let mut dltp = 0.0;
        let epsm = f64::EPSILON;
        let mut phip0 = 0.0;
        let mut f = 0.0;
        let mut dlpsav = 0.0;
        let mut phisav = 0.0;
        let mut dltsav = 0.0;
        let mut amusav = 0.0;
        let mut phpsav = 0.0;
        let mut phi = 0.0;
        let mut amu = 0.0;
        let mut wrk = 0.0;

        *itncnt = 0;
        optchk(
            n,
            x,
            typsiz,
            sx,
            &mut fscale,
            gradtl,
            &mut itnlim,
            &mut ndigit,
            epsm,
            &mut dlt,
            &mut method,
            &mut iexp,
            &mut iagflg,
            &mut iahflg,
            &mut stepmx,
            msg,
        );
        if *msg < 0 {
            return;
        }
        for i in 0..nu {
            *p.add(i) = 0.0;
        }
        let rnf = fmax2(10.0f64.powf(-(ndigit as f64)), epsm);
        let analtl = fmax2(0.1, rnf.sqrt());

        fcn(n, x, &mut f, state);
        if iagflg == 0 {
            fstofd(1, 1, n, x, fcn, state, &f, g, sx, rnf, &mut wrk, 1);
        } else {
            d1fcn(n, x, g, state);
            if (*msg / 2) % 2 == 0 {
                grdchk(n, x, fcn, state, f, g, typsiz, sx, fscale, rnf, analtl, wrk1, msg);
                if *msg < 0 {
                    return;
                }
            }
        }
        iretcd = -1;
        *itrmcd = opt_stop(nu, x, f, g, wrk1, *itncnt, &mut icscmx, gradtl, steptl, sx, fscale, itnlim, iretcd, false);
        if *itrmcd != 0 {
            optdrv_end(n, xpls, x, gpls, g, fpls, f, p, *itncnt, 3, msg);
            return;
        }
        if iexp != 0 {
            hsnint(nru, nu, a, sx, method);
        } else if iahflg == 0 {
            if iagflg != 0 {
                fstofd(nru, nu, n, x, d1fcn, state, g, a, sx, rnf, wrk1, 3);
            } else {
                sndofd(nru, n, x, fcn, state, f, a, sx, rnf, wrk1, wrk2);
            }
        } else if (*msg / 4) % 2 == 1 {
            d2fcn(nr, n, x, a, state);
        } else {
            heschk(
                nr, n, x, fcn, d1fcn, d2fcn, state, f, g, a, typsiz, sx, rnf, analtl, iagflg, udiag, wrk1, wrk2, msg,
            );
            if *msg < 0 {
                return;
            }
        }
        if (*msg / 8) % 2 == 0 {
            prt_result(n, x, f, g, p, *itncnt, 1);
        }

        loop {
            *itncnt += 1;
            let mut need_chlhsn = !(iexp != 0 && method != 3);
            loop {
                if need_chlhsn {
                    chlhsn(nru, nu, a, epsm, sx, udiag);
                }
                for i in 0..nu {
                    *wrk1.add(i) = -*g.add(i);
                }
                lltslv(nr, n, a, p, wrk1);
                if iagflg == 0 && method != 1 {
                    dltsav = dlt;
                    if method != 2 {
                        amusav = amu;
                        dlpsav = dltp;
                        phisav = phi;
                        phpsav = phip0;
                    }
                }
                match method {
                    1 => lnsrch(n, x, f, g, p, xpls, fpls, fcn, state, &mut mxtake, &mut iretcd, stepmx, steptl, sx),
                    2 => dogdrv(
                        nru,
                        n,
                        x,
                        f,
                        g,
                        a,
                        p,
                        xpls,
                        fpls,
                        fcn,
                        state,
                        sx,
                        stepmx,
                        steptl,
                        &mut dlt,
                        &mut iretcd,
                        &mut mxtake,
                        wrk0,
                        wrk1,
                        wrk2,
                        wrk3,
                    ),
                    3 => hookdrv(
                        nr,
                        n,
                        x,
                        f,
                        g,
                        a,
                        udiag,
                        p,
                        xpls,
                        fpls,
                        fcn,
                        state,
                        sx,
                        stepmx,
                        steptl,
                        &mut dlt,
                        &mut iretcd,
                        &mut mxtake,
                        &mut amu,
                        &mut dltp,
                        &mut phi,
                        &mut phip0,
                        wrk0,
                        wrk1,
                        wrk2,
                        epsm,
                        *itncnt,
                    ),
                    _ => {}
                }
                if iretcd == 1 && iagflg == 0 {
                    iagflg = -1;
                    fstocd(n, x, fcn, state, sx, rnf, g);
                    if method == 1 {
                        need_chlhsn = false;
                        continue;
                    }
                    dlt = dltsav;
                    if method == 2 {
                        need_chlhsn = false;
                        continue;
                    }
                    amu = amusav;
                    dltp = dlpsav;
                    phi = phisav;
                    phip0 = phpsav;
                    need_chlhsn = true;
                    continue;
                }
                break;
            }
            for i in 0..nu {
                *p.add(i) = *xpls.add(i) - *x.add(i);
            }
            match iagflg {
                -1 => fstocd(n, xpls, fcn, state, sx, rnf, gpls),
                0 => fstofd(1, 1, n, xpls, fcn, state, fpls, gpls, sx, rnf, &mut wrk, 1),
                _ => d1fcn(n, xpls, gpls, state),
            }
            *itrmcd = opt_stop(
                nu,
                xpls,
                *fpls,
                gpls,
                x,
                *itncnt,
                &mut icscmx,
                gradtl,
                steptl,
                sx,
                fscale,
                itnlim,
                iretcd,
                mxtake,
            );
            if *itrmcd != 0 {
                break;
            }
            if iexp != 0 {
                if method == 3 {
                    secunf(
                        nru,
                        nu,
                        x,
                        g,
                        a,
                        udiag,
                        xpls,
                        gpls,
                        epsm,
                        *itncnt,
                        rnf,
                        iagflg,
                        &mut noupdt,
                        wrk1,
                        wrk2,
                        wrk3,
                    );
                } else {
                    secfac(
                        nru,
                        nu,
                        x,
                        g,
                        a,
                        xpls,
                        gpls,
                        epsm,
                        *itncnt,
                        rnf,
                        iagflg,
                        &mut noupdt,
                        wrk0,
                        wrk1,
                        wrk2,
                        wrk3,
                    );
                }
            } else if iahflg == 0 {
                if iagflg != 0 {
                    fstofd(nru, nu, n, xpls, d1fcn, state, gpls, a, sx, rnf, wrk1, 3);
                } else {
                    sndofd(nru, n, xpls, fcn, state, *fpls, a, sx, rnf, wrk1, wrk2);
                }
            } else {
                d2fcn(nr, n, xpls, a, state);
            }
            if (*msg / 16) % 2 == 1 {
                prt_result(n, xpls, *fpls, gpls, p, *itncnt, 1);
            }
            f = *fpls;
            for i in 0..nu {
                *x.add(i) = *xpls.add(i);
                *g.add(i) = *gpls.add(i);
            }
        }
        optdrv_end(n, xpls, x, gpls, g, fpls, f, p, *itncnt, *itrmcd, msg);
    }
}

/// `optif9`: Dennis & Schnabel unconstrained minimizer (`src/appl/uncmin.c`).
// R: appl/uncmin.c:optif9
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn optif9(
    nr: c_int,
    n: c_int,
    x: *mut f64,
    fcn: FcnP,
    d1fcn: FcnP,
    d2fcn: D2FcnP,
    state: *mut c_void,
    typsiz: *mut f64,
    fscale: f64,
    method: c_int,
    iexp: c_int,
    msg: *mut c_int,
    ndigit: c_int,
    itnlim: c_int,
    iagflg: c_int,
    iahflg: c_int,
    dlt: f64,
    gradtl: f64,
    stepmx: f64,
    steptl: f64,
    xpls: *mut f64,
    fpls: *mut f64,
    gpls: *mut f64,
    itrmcd: *mut c_int,
    a: *mut f64,
    wrk: *mut f64,
    itncnt: *mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nru = nr as usize;
        optdrv(
            nr,
            n,
            x,
            fcn,
            d1fcn,
            d2fcn,
            state,
            typsiz,
            fscale,
            method,
            iexp,
            &mut *msg,
            ndigit,
            itnlim,
            iagflg,
            iahflg,
            dlt,
            gradtl,
            stepmx,
            steptl,
            xpls,
            &mut *fpls,
            gpls,
            &mut *itrmcd,
            a,
            wrk,
            wrk.add(nru),
            wrk.add(nru * 2),
            wrk.add(nru * 3),
            wrk.add(nru * 4),
            wrk.add(nru * 5),
            wrk.add(nru * 6),
            wrk.add(nru * 7),
            &mut *itncnt,
        );
    }
}
