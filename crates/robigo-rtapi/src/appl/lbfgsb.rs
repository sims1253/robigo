//! Pure-Rust port of GNU R 4.6.2 `src/appl/lbfgsb.c` (L-BFGS-B v2.3).
//!
//! All state that GNU R kept in function-local `static` variables (`setulb`,
//! `mainlb`, `dcsrch`) is stored in [`LbfgsbState`] on the caller's stack,
//! keeping L-BFGS-B 100% isolate-safe (L6) and re-entrant.

use super::Rprintf;
use crate::linpack::{dpofa_, dtrsl_};
use std::ffi::c_int;

#[derive(Default)]
pub(super) struct LbfgsbState {
    // setulb offsets (0-based)
    lws: usize,
    lwy: usize,
    lsy: usize,
    lss: usize,
    lwt: usize,
    lwn: usize,
    lsnd: usize,
    lz: usize,
    lr: usize,
    ld: usize,
    lt: usize,
    lwa: usize,
    // mainlb state
    prjctd: bool,
    cnstnd: bool,
    boxed: bool,
    updatd: bool,
    nintol: c_int,
    iback: c_int,
    nskip: c_int,
    head: c_int,
    col: c_int,
    itail: c_int,
    iter: c_int,
    iupdat: c_int,
    nint: c_int,
    nfgv: c_int,
    info: c_int,
    ifun: c_int,
    iword: c_int,
    nfree: c_int,
    nact: c_int,
    ileave: c_int,
    nenter: c_int,
    theta: f64,
    fold: f64,
    tol: f64,
    dnorm: f64,
    epsmch: f64,
    gd: f64,
    stpmx: f64,
    sbgnrm: f64,
    stp: f64,
    gdold: f64,
    dtd: f64,
    // dcsrch state
    dc_stage: c_int,
    dc_brackt: bool,
    dc_ginit: f64,
    dc_gtest: f64,
    dc_gx: f64,
    dc_gy: f64,
    dc_finit: f64,
    dc_fx: f64,
    dc_fy: f64,
    dc_stx: f64,
    dc_sty: f64,
    dc_stmin: f64,
    dc_stmax: f64,
    dc_width: f64,
    dc_width1: f64,
}

#[inline]
fn set_task(task: &mut [u8; 60], s: &[u8]) {
    let n = s.len().min(59);
    task[..n].copy_from_slice(&s[..n]);
    task[n] = 0;
}

#[inline]
unsafe fn ddot1(n: c_int, x: *const f64, y: *const f64) -> f64 {
    let mut s = 0.0;
    for i in 0..n.max(0) as usize {
        // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
        unsafe { s += *x.add(i) * *y.add(i) };
    }
    s
}

#[inline]
unsafe fn dcopy1(n: c_int, x: *const f64, y: *mut f64) {
    let nu = n.max(0) as usize;
    if nu > 0 {
        // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
        unsafe { std::ptr::copy(x, y, nu) };
    }
}

#[inline]
unsafe fn dscal1(n: c_int, a: f64, x: *mut f64) {
    for i in 0..n.max(0) as usize {
        // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
        unsafe { *x.add(i) *= a };
    }
}

#[inline]
unsafe fn daxpy1(n: c_int, a: f64, x: *const f64, y: *mut f64) {
    if a == 0.0 {
        return;
    }
    for i in 0..n.max(0) as usize {
        // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
        unsafe { *y.add(i) += a * *x.add(i) };
    }
}

/// `setulb` (`src/appl/lbfgsb.c`).
// R: appl/lbfgsb.c:setulb
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn setulb(
    st: &mut LbfgsbState,
    n: c_int,
    m: c_int,
    x: *mut f64,
    l: *mut f64,
    u: *mut f64,
    nbd: *mut c_int,
    f: &mut f64,
    g: *mut f64,
    factr: f64,
    pgtol: &mut f64,
    wa: *mut f64,
    iwa: *mut c_int,
    task: &mut [u8; 60],
    iprint: c_int,
    isave: &mut [c_int; 21],
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let mut csave = [0u8; 60];
        if &task[..5] == b"START" {
            let nu = n as usize;
            let mu = m as usize;
            st.lws = 0;
            st.lwy = st.lws + mu * nu;
            st.lsy = st.lwy + mu * nu;
            st.lss = st.lsy + mu * mu;
            st.lwt = st.lss + mu * mu;
            st.lwn = st.lwt + mu * mu;
            st.lsnd = st.lwn + ((mu * mu) << 2);
            st.lz = st.lsnd + ((mu * mu) << 2);
            st.lr = st.lz + nu;
            st.ld = st.lr + nu;
            st.lt = st.ld + nu;
            st.lwa = st.lt + nu;
        }
        let nu = n as usize;
        mainlb(
            st,
            n,
            m,
            x,
            l,
            u,
            nbd,
            f,
            g,
            factr,
            pgtol,
            wa.add(st.lws),
            wa.add(st.lwy),
            wa.add(st.lsy),
            wa.add(st.lss),
            wa.add(st.lwt),
            wa.add(st.lwn),
            wa.add(st.lsnd),
            wa.add(st.lz),
            wa.add(st.lr),
            wa.add(st.ld),
            wa.add(st.lt),
            wa.add(st.lwa),
            iwa,
            iwa.add(nu),
            iwa.add(nu << 1),
            task,
            iprint,
            &mut csave,
            isave,
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MainLbPc {
    L111,
    L222,
    L333,
    L555,
    L666,
    L777,
    Done,
}

// R: appl/lbfgsb.c:mainlb
#[allow(clippy::too_many_arguments)]
unsafe fn mainlb(
    st: &mut LbfgsbState,
    n: c_int,
    m: c_int,
    x: *mut f64,
    l: *mut f64,
    u: *mut f64,
    nbd: *mut c_int,
    f: &mut f64,
    g: *mut f64,
    factr: f64,
    pgtol: &mut f64,
    ws: *mut f64,
    wy: *mut f64,
    sy: *mut f64,
    ss: *mut f64,
    wt: *mut f64,
    wn: *mut f64,
    snd: *mut f64,
    z: *mut f64,
    r: *mut f64,
    d: *mut f64,
    t: *mut f64,
    wa: *mut f64,
    indx: *mut c_int,
    iwhere: *mut c_int,
    indx2: *mut c_int,
    task: &mut [u8; 60],
    iprint: c_int,
    csave: &mut [u8; 60],
    isave: &mut [c_int; 21],
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let mut k: c_int = 0;
        let mut xstep = 0.0;
        let mut wrk = false;
        let mut pc;

        if &task[..5] == b"START" {
            st.epsmch = f64::EPSILON;
            st.fold = 0.0;
            st.dnorm = 0.0;
            st.gd = 0.0;
            st.sbgnrm = 0.0;
            st.stp = 0.0;
            st.stpmx = 0.0;
            st.gdold = 0.0;
            st.dtd = 0.0;
            st.col = 0;
            st.head = 1;
            st.theta = 1.0;
            st.iupdat = 0;
            st.updatd = false;
            st.iback = 0;
            st.itail = 0;
            st.ifun = 0;
            st.iword = 0;
            st.nact = 0;
            st.ileave = 0;
            st.nenter = 0;
            st.iter = 0;
            st.nfgv = 0;
            st.nint = 0;
            st.nintol = 0;
            st.nskip = 0;
            st.nfree = n;
            st.tol = factr * st.epsmch;
            st.info = 0;
            errclb(n, m, factr, l, u, nbd, task, &mut st.info, &mut k);
            if &task[..5] == b"ERROR" {
                prn3lb(n, x, *f, task, iprint, st.info, st.iter, st.nfgv, st.nintol, st.nskip, st.nact, st.sbgnrm, k);
                return;
            }
            prn1lb(n, m, l, u, x, iprint, st.epsmch);
            active(n, l, u, nbd, x, iwhere, iprint, &mut st.prjctd, &mut st.cnstnd, &mut st.boxed);
            set_task(task, b"FG_START");
            pc = MainLbPc::Done;
        } else if &task[..5] == b"FG_LN" {
            pc = MainLbPc::L666;
        } else if &task[..5] == b"NEW_X" {
            pc = MainLbPc::L777;
        } else if &task[..5] == b"FG_ST" {
            pc = MainLbPc::L111;
        } else if &task[..4] == b"STOP" {
            if &task[6..9] == b"CPU" {
                dcopy1(n, t, x);
                dcopy1(n, r, g);
                *f = st.fold;
            }
            pc = MainLbPc::Done;
        } else {
            set_task(task, b"FG_START");
            pc = MainLbPc::Done;
        }

        let mu = m as usize;
        while pc != MainLbPc::Done {
            match pc {
                MainLbPc::L111 => {
                    st.nfgv = 1;
                    projgr(n, l, u, nbd, x, g, &mut st.sbgnrm);
                    if iprint >= 1 {
                        Rprintf(c"At iterate %5d  f= %12.5g  |proj g|= %12.5g\n".as_ptr(), st.iter, *f, st.sbgnrm);
                    }
                    if st.sbgnrm <= *pgtol {
                        set_task(task, b"CONVERGENCE: NORM OF PROJECTED GRADIENT <= PGTOL");
                        pc = MainLbPc::Done;
                    } else {
                        pc = MainLbPc::L222;
                    }
                }
                MainLbPc::L222 => {
                    if iprint >= 99 {
                        Rprintf(c"Iteration %5d\n".as_ptr(), st.iter);
                    }
                    st.iword = -1;
                    if !st.cnstnd && st.col > 0 {
                        dcopy1(n, x, z);
                        wrk = st.updatd;
                        st.nint = 0;
                        pc = MainLbPc::L333;
                        continue;
                    }
                    cauchy(
                        n,
                        x,
                        l,
                        u,
                        nbd,
                        g,
                        indx2,
                        iwhere,
                        t,
                        d,
                        z,
                        m,
                        wy,
                        ws,
                        sy,
                        wt,
                        st.theta,
                        st.col,
                        st.head,
                        wa,
                        wa.add(mu << 1),
                        wa.add(mu << 2),
                        wa.add(mu * 6),
                        &mut st.nint,
                        iprint,
                        st.sbgnrm,
                        &mut st.info,
                        st.epsmch,
                    );
                    if st.info != 0 {
                        if iprint >= 1 {
                            Rprintf(
                                c"%s\n%s\n".as_ptr(),
                                c"Singular triangular system detected;".as_ptr(),
                                c"   refresh the lbfgs memory and restart the iteration.".as_ptr(),
                            );
                        }
                        st.info = 0;
                        st.col = 0;
                        st.head = 1;
                        st.theta = 1.0;
                        st.iupdat = 0;
                        st.updatd = false;
                        continue;
                    }
                    st.nintol += st.nint;
                    freev(
                        n,
                        &mut st.nfree,
                        indx,
                        &mut st.nenter,
                        &mut st.ileave,
                        indx2,
                        iwhere,
                        &mut wrk,
                        st.updatd,
                        st.cnstnd,
                        iprint,
                        st.iter,
                    );
                    st.nact = n - st.nfree;
                    pc = MainLbPc::L333;
                }
                MainLbPc::L333 => {
                    if st.nfree == 0 || st.col == 0 {
                        pc = MainLbPc::L555;
                        continue;
                    }
                    if wrk {
                        formk(
                            n,
                            st.nfree,
                            indx,
                            st.nenter,
                            st.ileave,
                            indx2,
                            st.iupdat,
                            st.updatd,
                            wn,
                            snd,
                            m,
                            ws,
                            wy,
                            sy,
                            st.theta,
                            st.col,
                            st.head,
                            &mut st.info,
                        );
                    }
                    if st.info != 0 {
                        if iprint >= 0 {
                            Rprintf(
                                c"%s\n%s\n".as_ptr(),
                                c"Nonpositive definiteness in Cholesky factorization in formk;".as_ptr(),
                                c"   refresh the lbfgs memory and restart the iteration.".as_ptr(),
                            );
                        }
                        st.info = 0;
                        st.col = 0;
                        st.head = 1;
                        st.theta = 1.0;
                        st.iupdat = 0;
                        st.updatd = false;
                        pc = MainLbPc::L222;
                        continue;
                    }
                    cmprlb(
                        n,
                        m,
                        x,
                        g,
                        ws,
                        wy,
                        sy,
                        wt,
                        z,
                        r,
                        wa,
                        indx,
                        st.theta,
                        st.col,
                        st.head,
                        st.nfree,
                        st.cnstnd,
                        &mut st.info,
                    );
                    if st.info == 0 {
                        subsm(
                            n,
                            m,
                            st.nfree,
                            indx,
                            l,
                            u,
                            nbd,
                            z,
                            r,
                            ws,
                            wy,
                            st.theta,
                            st.col,
                            st.head,
                            &mut st.iword,
                            wa,
                            wn,
                            &mut st.info,
                        );
                    }
                    if st.info != 0 {
                        if iprint >= 1 {
                            Rprintf(
                                c"%s\n%s\n".as_ptr(),
                                c"Singular triangular system detected;".as_ptr(),
                                c"   refresh the lbfgs memory and restart the iteration.".as_ptr(),
                            );
                        }
                        st.info = 0;
                        st.col = 0;
                        st.head = 1;
                        st.theta = 1.0;
                        st.iupdat = 0;
                        st.updatd = false;
                        pc = MainLbPc::L222;
                        continue;
                    }
                    pc = MainLbPc::L555;
                }
                MainLbPc::L555 => {
                    for i in 0..n as usize {
                        *d.add(i) = *z.add(i) - *x.add(i);
                    }
                    pc = MainLbPc::L666;
                }
                MainLbPc::L666 => {
                    lnsrlb(st, n, l, u, nbd, x, f, g, d, r, t, z, &mut xstep, task, csave);
                    if st.info != 0 || st.iback >= 20 {
                        dcopy1(n, t, x);
                        dcopy1(n, r, g);
                        *f = st.fold;
                        if st.col == 0 {
                            if st.info == 0 {
                                st.info = -9;
                                st.nfgv -= 1;
                                st.ifun -= 1;
                                st.iback -= 1;
                            }
                            set_task(task, b"ERROR: ABNORMAL_TERMINATION_IN_LNSRCH");
                            st.iter += 1;
                            pc = MainLbPc::Done;
                        } else {
                            if iprint >= 1 {
                                Rprintf(
                                    c"%s\n%s\n".as_ptr(),
                                    c"Bad direction in the line search;".as_ptr(),
                                    c"   refresh the lbfgs memory and restart the iteration.".as_ptr(),
                                );
                            }
                            if st.info == 0 {
                                st.nfgv -= 1;
                            }
                            st.info = 0;
                            st.col = 0;
                            st.head = 1;
                            st.theta = 1.0;
                            st.iupdat = 0;
                            st.updatd = false;
                            set_task(task, b"RESTART_FROM_LNSRCH");
                            pc = MainLbPc::L222;
                        }
                    } else if &task[..5] == b"FG_LN" {
                        pc = MainLbPc::Done;
                    } else {
                        st.iter += 1;
                        projgr(n, l, u, nbd, x, g, &mut st.sbgnrm);
                        prn2lb(n, x, *f, g, iprint, st.iter, st.sbgnrm, st.iback, xstep);
                        pc = MainLbPc::Done;
                    }
                }
                MainLbPc::L777 => {
                    if st.sbgnrm <= *pgtol {
                        set_task(task, b"CONVERGENCE: NORM OF PROJECTED GRADIENT <= PGTOL");
                        pc = MainLbPc::Done;
                        continue;
                    }
                    let ddum = st.fold.abs().max((*f).abs()).max(1.0);
                    if st.fold - *f <= st.tol * ddum {
                        set_task(task, b"CONVERGENCE: REL_REDUCTION_OF_F <= FACTR*EPSMCH");
                        if st.iback >= 10 {
                            st.info = -5;
                        }
                        pc = MainLbPc::Done;
                        continue;
                    }
                    for i in 0..n as usize {
                        *r.add(i) = *g.add(i) - *r.add(i);
                    }
                    let rr = ddot1(n, r, r);
                    let (dr, ddum2);
                    if st.stp == 1.0 {
                        dr = st.gd - st.gdold;
                        ddum2 = -st.gdold;
                    } else {
                        dr = (st.gd - st.gdold) * st.stp;
                        dscal1(n, st.stp, d);
                        ddum2 = -st.gdold * st.stp;
                    }
                    if dr <= st.epsmch * ddum2 {
                        st.nskip += 1;
                        st.updatd = false;
                        if iprint >= 1 {
                            Rprintf(c"ys=%10.3e  -gs=%10.3e, BFGS update SKIPPED\n".as_ptr(), dr, ddum2);
                        }
                        pc = MainLbPc::L222;
                        continue;
                    }
                    st.updatd = true;
                    st.iupdat += 1;
                    matupd(
                        n,
                        m,
                        ws,
                        wy,
                        sy,
                        ss,
                        d,
                        r,
                        &mut st.itail,
                        st.iupdat,
                        &mut st.col,
                        &mut st.head,
                        &mut st.theta,
                        rr,
                        dr,
                        st.stp,
                        st.dtd,
                    );
                    formt(m, wt, sy, ss, st.col, st.theta, &mut st.info);
                    if st.info != 0 {
                        if iprint >= 0 {
                            Rprintf(
                                c"%s\n%s\n".as_ptr(),
                                c"Nonpositive definiteness in Cholesky factorization in formt();".as_ptr(),
                                c"   refresh the lbfgs memory and restart the iteration.".as_ptr(),
                            );
                        }
                        st.info = 0;
                        st.col = 0;
                        st.head = 1;
                        st.theta = 1.0;
                        st.iupdat = 0;
                        st.updatd = false;
                    }
                    pc = MainLbPc::L222;
                }
                MainLbPc::Done => break,
            }
        }

        isave[12] = st.nfgv;
        prn3lb(n, x, *f, task, iprint, st.info, st.iter, st.nfgv, st.nintol, st.nskip, st.nact, st.sbgnrm, k);
    }
}

// R: appl/lbfgsb.c:active
#[allow(clippy::too_many_arguments)]
unsafe fn active(
    n: c_int,
    l: *const f64,
    u: *const f64,
    nbd: *const c_int,
    x: *mut f64,
    iwhere: *mut c_int,
    iprint: c_int,
    prjctd: &mut bool,
    cnstnd: &mut bool,
    boxed: &mut bool,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let mut nbdd: c_int = 0;
        *prjctd = false;
        *cnstnd = false;
        *boxed = true;
        for i in 0..n as usize {
            let nb = *nbd.add(i);
            if nb > 0 {
                if nb <= 2 && *x.add(i) <= *l.add(i) {
                    if *x.add(i) < *l.add(i) {
                        *prjctd = true;
                        *x.add(i) = *l.add(i);
                    }
                    nbdd += 1;
                } else if nb >= 2 && *x.add(i) >= *u.add(i) {
                    if *x.add(i) > *u.add(i) {
                        *prjctd = true;
                        *x.add(i) = *u.add(i);
                    }
                    nbdd += 1;
                }
            }
        }
        for i in 0..n as usize {
            let nb = *nbd.add(i);
            if nb != 2 {
                *boxed = false;
            }
            if nb == 0 {
                *iwhere.add(i) = -1;
            } else {
                *cnstnd = true;
                if nb == 2 && *u.add(i) - *l.add(i) <= 0.0 {
                    *iwhere.add(i) = 3;
                } else {
                    *iwhere.add(i) = 0;
                }
            }
        }
        if iprint >= 0 {
            if *prjctd {
                Rprintf(c"The initial X is infeasible.  Restart with its projection.\n".as_ptr());
            }
            if !*cnstnd {
                Rprintf(c"This problem is unconstrained.\n".as_ptr());
            }
        }
        if iprint > 0 {
            Rprintf(c"At X0, %d variables are exactly at the bounds\n".as_ptr(), nbdd);
        }
    }
}

// R: appl/lbfgsb.c:bmv
unsafe fn bmv(m: c_int, sy: *const f64, wt: *mut f64, col: c_int, v: *const f64, p: *mut f64, info: &mut c_int) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if col == 0 {
            return;
        }
        let mu = m as usize;
        let cu = col as usize;
        let sya = |i: usize, j: usize| *sy.add((i - 1) + (j - 1) * mu);
        *p.add(cu) = *v.add(cu);
        for i in 2..=cu {
            let i2 = cu + i;
            let mut sum = 0.0;
            for k in 1..i {
                sum += sya(i, k) * *v.add(k - 1) / sya(k, k);
            }
            *p.add(i2 - 1) = *v.add(i2 - 1) + sum;
        }
        let job11: c_int = 11;
        dtrsl_(wt, &m, &col, p.add(cu), &job11, info);
        if *info != 0 {
            return;
        }
        for i in 1..=cu {
            *p.add(i - 1) = *v.add(i - 1) / sya(i, i).sqrt();
        }
        let job1: c_int = 1;
        dtrsl_(wt, &m, &col, p.add(cu), &job1, info);
        if *info != 0 {
            return;
        }
        for i in 1..=cu {
            *p.add(i - 1) = -*p.add(i - 1) / sya(i, i).sqrt();
        }
        for i in 1..=cu {
            let mut sum = 0.0;
            for k in (i + 1)..=cu {
                sum += sya(k, i) * *p.add(cu + k - 1) / sya(i, i);
            }
            *p.add(i - 1) += sum;
        }
    }
}

// R: appl/lbfgsb.c:cauchy
#[allow(clippy::too_many_arguments)]
unsafe fn cauchy(
    n: c_int,
    x: *const f64,
    l: *const f64,
    u: *const f64,
    nbd: *const c_int,
    g: *const f64,
    iorder: *mut c_int,
    iwhere: *mut c_int,
    t: *mut f64,
    d: *mut f64,
    xcp: *mut f64,
    m: c_int,
    wy: *const f64,
    ws: *const f64,
    sy: *const f64,
    wt: *mut f64,
    theta: f64,
    col: c_int,
    head: c_int,
    p: *mut f64,
    c: *mut f64,
    wbp: *mut f64,
    v: *mut f64,
    nint: &mut c_int,
    iprint: c_int,
    sbgnrm: f64,
    info: &mut c_int,
    epsmch: f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if sbgnrm <= 0.0 {
            if iprint >= 0 {
                Rprintf(c"Subgnorm = 0.  GCP = X.\n".as_ptr());
            }
            dcopy1(n, x, xcp);
            return;
        }
        let nu = n as usize;
        let cu = col as usize;
        let col2 = col << 1;
        let mut bnded = true;
        let mut nfree = n + 1;
        let mut nbreak: c_int = 0;
        let mut ibkmin: c_int = 0;
        let mut bkmin = 0.0;
        let mut f1 = 0.0;
        if iprint >= 99 {
            Rprintf(c"\n---------------- CAUCHY entered-------------------\n\n".as_ptr());
        }
        for i in 0..col2 as usize {
            *p.add(i) = 0.0;
        }
        let mut tl = 0.0;
        let mut tu = 0.0;
        for i in 1..=n {
            let iu = (i - 1) as usize;
            let neggi = -*g.add(iu);
            if *iwhere.add(iu) != 3 && *iwhere.add(iu) != -1 {
                let nb = *nbd.add(iu);
                if nb <= 2 {
                    tl = *x.add(iu) - *l.add(iu);
                }
                if nb >= 2 {
                    tu = *u.add(iu) - *x.add(iu);
                }
                let xlower = nb <= 2 && tl <= 0.0;
                let xupper = nb >= 2 && tu <= 0.0;
                *iwhere.add(iu) = 0;
                if xlower {
                    if neggi <= 0.0 {
                        *iwhere.add(iu) = 1;
                    }
                } else if xupper {
                    if neggi >= 0.0 {
                        *iwhere.add(iu) = 2;
                    }
                } else if neggi.abs() <= 0.0 {
                    *iwhere.add(iu) = -3;
                }
            }
            let mut pointr = head;
            if *iwhere.add(iu) != 0 && *iwhere.add(iu) != -1 {
                *d.add(iu) = 0.0;
            } else {
                *d.add(iu) = neggi;
                f1 -= neggi * neggi;
                for j in 0..cu {
                    let pu = (pointr - 1) as usize;
                    *p.add(j) += *wy.add(iu + pu * nu) * neggi;
                    *p.add(cu + j) += *ws.add(iu + pu * nu) * neggi;
                    pointr = pointr % m + 1;
                }
                let nb = *nbd.add(iu);
                if nb <= 2 && nb != 0 && neggi < 0.0 {
                    nbreak += 1;
                    let nbu = (nbreak - 1) as usize;
                    *iorder.add(nbu) = i;
                    *t.add(nbu) = tl / (-neggi);
                    if nbreak == 1 || *t.add(nbu) < bkmin {
                        bkmin = *t.add(nbu);
                        ibkmin = nbreak;
                    }
                } else if nb >= 2 && neggi > 0.0 {
                    nbreak += 1;
                    let nbu = (nbreak - 1) as usize;
                    *iorder.add(nbu) = i;
                    *t.add(nbu) = tu / neggi;
                    if nbreak == 1 || *t.add(nbu) < bkmin {
                        bkmin = *t.add(nbu);
                        ibkmin = nbreak;
                    }
                } else {
                    nfree -= 1;
                    *iorder.add((nfree - 1) as usize) = i;
                    if neggi.abs() > 0.0 {
                        bnded = false;
                    }
                }
            }
        }
        if theta != 1.0 {
            dscal1(col, theta, p.add(cu));
        }
        dcopy1(n, x, xcp);
        if nbreak == 0 && nfree == n + 1 {
            if iprint > 100 {
                Rprintf(c"Cauchy X =  ".as_ptr());
                for i in 0..nu {
                    Rprintf(c"%g ".as_ptr(), *xcp.add(i));
                }
                Rprintf(c"\n".as_ptr());
            }
            return;
        }
        for j in 0..col2 as usize {
            *c.add(j) = 0.0;
        }
        let mut f2 = -theta * f1;
        let f2_org = f2;
        if col > 0 {
            bmv(m, sy, wt, col, p, v, info);
            if *info != 0 {
                return;
            }
            f2 -= ddot1(col2, v, p);
        }
        let mut dtm = -f1 / f2;
        let mut tsum = 0.0;
        *nint = 1;
        if iprint >= 99 {
            Rprintf(c"There are %d  breakpoints\n".as_ptr(), nbreak);
        }
        let mut all_fixed = false;
        if nbreak != 0 {
            let mut nleft = nbreak;
            let mut iter: c_int = 1;
            let mut tj = 0.0;
            loop {
                let tj0 = tj;
                let ibp;
                if iter == 1 {
                    tj = bkmin;
                    ibp = *iorder.add((ibkmin - 1) as usize);
                } else {
                    if iter == 2 && ibkmin != nbreak {
                        *t.add((ibkmin - 1) as usize) = *t.add((nbreak - 1) as usize);
                        *iorder.add((ibkmin - 1) as usize) = *iorder.add((nbreak - 1) as usize);
                    }
                    hpsolb(nleft, t, iorder, iter - 2);
                    tj = *t.add((nleft - 1) as usize);
                    ibp = *iorder.add((nleft - 1) as usize);
                }
                let dt = tj - tj0;
                if dt != 0.0 && iprint >= 100 {
                    Rprintf(c"\nPiece    %3i f1, f2 at start point %11.4e %11.4e\n".as_ptr(), *nint, f1, f2);
                    Rprintf(c"Distance to the next break point =  %11.4e\n".as_ptr(), dt);
                    Rprintf(c"Distance to the stationary point =  %11.4e\n".as_ptr(), dtm);
                }
                if dtm < dt {
                    break;
                }
                tsum += dt;
                nleft -= 1;
                iter += 1;
                let ibpu = (ibp - 1) as usize;
                let dibp = *d.add(ibpu);
                *d.add(ibpu) = 0.0;
                let zibp;
                if dibp > 0.0 {
                    zibp = *u.add(ibpu) - *x.add(ibpu);
                    *xcp.add(ibpu) = *u.add(ibpu);
                    *iwhere.add(ibpu) = 2;
                } else {
                    zibp = *l.add(ibpu) - *x.add(ibpu);
                    *xcp.add(ibpu) = *l.add(ibpu);
                    *iwhere.add(ibpu) = 1;
                }
                if iprint >= 100 {
                    Rprintf(c"Variable  %d  is fixed.\n".as_ptr(), ibp);
                }
                if nleft == 0 && nbreak == n {
                    dtm = dt;
                    all_fixed = true;
                    break;
                }
                *nint += 1;
                let dibp2 = dibp * dibp;
                f1 += dt * f2 + dibp2 - theta * dibp * zibp;
                f2 -= theta * dibp2;
                if col > 0 {
                    daxpy1(col2, dt, p, c);
                    let mut pointr = head;
                    for j in 0..cu {
                        let pu = (pointr - 1) as usize;
                        *wbp.add(j) = *wy.add(ibpu + pu * nu);
                        *wbp.add(cu + j) = theta * *ws.add(ibpu + pu * nu);
                        pointr = pointr % m + 1;
                    }
                    bmv(m, sy, wt, col, wbp, v, info);
                    if *info != 0 {
                        return;
                    }
                    let wmc = ddot1(col2, c, v);
                    let wmp = ddot1(col2, p, v);
                    let wmw = ddot1(col2, wbp, v);
                    daxpy1(col2, -dibp, wbp, p);
                    f1 += dibp * wmc;
                    f2 += 2.0 * dibp * wmp - dibp2 * wmw;
                }
                if f2 < epsmch * f2_org {
                    f2 = epsmch * f2_org;
                }
                if nleft > 0 {
                    dtm = -f1 / f2;
                } else if bnded {
                    f1 = 0.0;
                    f2 = 0.0;
                    dtm = 0.0;
                    break;
                } else {
                    dtm = -f1 / f2;
                    break;
                }
            }
        }
        if !all_fixed {
            if iprint >= 99 {
                Rprintf(c"\nGCP found in this segment\n".as_ptr());
                Rprintf(c"Piece    %3i f1, f2 at start point %11.4e %11.4e\n".as_ptr(), *nint, f1, f2);
                Rprintf(c"Distance to the stationary point =  %11.4e\n".as_ptr(), dtm);
            }
            if dtm <= 0.0 {
                dtm = 0.0;
            }
            tsum += dtm;
            daxpy1(n, tsum, d, xcp);
        }
        if col > 0 {
            daxpy1(col2, dtm, p, c);
        }
        if iprint >= 100 {
            Rprintf(c"Cauchy X =  ".as_ptr());
            for i in 0..nu {
                Rprintf(c"%g ".as_ptr(), *xcp.add(i));
            }
            Rprintf(c"\n".as_ptr());
        }
        if iprint >= 99 {
            Rprintf(c"\n---------------- exit CAUCHY----------------------\n\n".as_ptr());
        }
    }
}

// R: appl/lbfgsb.c:cmprlb
#[allow(clippy::too_many_arguments)]
unsafe fn cmprlb(
    n: c_int,
    m: c_int,
    x: *const f64,
    g: *const f64,
    ws: *const f64,
    wy: *const f64,
    sy: *const f64,
    wt: *mut f64,
    z: *const f64,
    r: *mut f64,
    wa: *mut f64,
    indx: *const c_int,
    theta: f64,
    col: c_int,
    head: c_int,
    nfree: c_int,
    cnstnd: bool,
    info: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n as usize;
        let mu = m as usize;
        let cu = col as usize;
        if !cnstnd && col > 0 {
            for i in 0..nu {
                *r.add(i) = -*g.add(i);
            }
        } else {
            let nf = nfree as usize;
            for i in 0..nf {
                let k = (*indx.add(i) - 1) as usize;
                *r.add(i) = -theta * (*z.add(k) - *x.add(k)) - *g.add(k);
            }
            bmv(m, sy, wt, col, wa.add(mu << 1), wa, info);
            if *info != 0 {
                *info = -8;
                return;
            }
            let mut pointr = head;
            for j in 0..cu {
                let a1 = *wa.add(j);
                let a2 = theta * *wa.add(cu + j);
                let pu = (pointr - 1) as usize;
                for i in 0..nf {
                    let k = (*indx.add(i) - 1) as usize;
                    *r.add(i) += *wy.add(k + pu * nu) * a1 + *ws.add(k + pu * nu) * a2;
                }
                pointr = pointr % m + 1;
            }
        }
    }
}

// R: appl/lbfgsb.c:errclb
#[allow(clippy::too_many_arguments)]
unsafe fn errclb(
    n: c_int,
    m: c_int,
    factr: f64,
    l: *const f64,
    u: *const f64,
    nbd: *const c_int,
    task: &mut [u8; 60],
    info: &mut c_int,
    k: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if n <= 0 {
            set_task(task, b"ERROR: N .LE. 0");
        }
        if m <= 0 {
            set_task(task, b"ERROR: M .LE. 0");
        }
        if factr < 0.0 {
            set_task(task, b"ERROR: FACTR .LT. 0");
        }
        for i in 1..=n {
            let iu = (i - 1) as usize;
            let nb = *nbd.add(iu);
            if !(0..=3).contains(&nb) {
                set_task(task, b"ERROR: INVALID NBD");
                *info = -6;
                *k = i;
            }
            if nb == 2 && *l.add(iu) > *u.add(iu) {
                set_task(task, b"ERROR: NO FEASIBLE SOLUTION");
                *info = -7;
                *k = i;
            }
        }
    }
}

// R: appl/lbfgsb.c:formk
#[allow(clippy::too_many_arguments)]
unsafe fn formk(
    n: c_int,
    nsub: c_int,
    ind: *const c_int,
    nenter: c_int,
    ileave: c_int,
    indx2: *const c_int,
    iupdat: c_int,
    updatd: bool,
    wn: *mut f64,
    wn1: *mut f64,
    m: c_int,
    ws: *const f64,
    wy: *const f64,
    sy: *const f64,
    theta: f64,
    col: c_int,
    head: c_int,
    info: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n as usize;
        let mu = m as usize;
        let m2 = m << 1;
        let m2u = m2 as usize;
        let wn1a = |i: c_int, j: c_int| wn1.add((i - 1) as usize + (j - 1) as usize * m2u);
        let wna = |i: c_int, j: c_int| wn.add((i - 1) as usize + (j - 1) as usize * m2u);
        let wsa = |i: c_int, j: c_int| *ws.add((i - 1) as usize + (j - 1) as usize * nu);
        let wya = |i: c_int, j: c_int| *wy.add((i - 1) as usize + (j - 1) as usize * nu);
        let sya = |i: c_int, j: c_int| *sy.add((i - 1) as usize + (j - 1) as usize * mu);

        let upcl = if updatd {
            if iupdat > m {
                for jy in 1..m {
                    let js = m + jy;
                    dcopy1(m - jy, wn1a(jy + 1, jy + 1), wn1a(jy, jy));
                    dcopy1(m - jy, wn1a(js + 1, js + 1), wn1a(js, js));
                    dcopy1(m - 1, wn1a(m + 2, jy + 1), wn1a(m + 1, jy));
                }
            }
            let pbegin = 1;
            let pend = nsub;
            let dbegin = nsub + 1;
            let dend = n;
            let iy = col;
            let is = m + col;
            let mut ipntr = head + col - 1;
            if ipntr > m {
                ipntr -= m;
            }
            let mut jpntr = head;
            for jy in 1..=col {
                let js = m + jy;
                let (mut t1, mut t2, mut t3) = (0.0, 0.0, 0.0);
                for k in pbegin..=pend {
                    let k1 = *ind.add((k - 1) as usize);
                    t1 += wya(k1, ipntr) * wya(k1, jpntr);
                }
                for k in dbegin..=dend {
                    let k1 = *ind.add((k - 1) as usize);
                    t2 += wsa(k1, ipntr) * wsa(k1, jpntr);
                    t3 += wsa(k1, ipntr) * wya(k1, jpntr);
                }
                *wn1a(iy, jy) = t1;
                *wn1a(is, js) = t2;
                *wn1a(is, jy) = t3;
                jpntr = jpntr % m + 1;
            }
            let jy = col;
            let mut jpntr2 = head + col - 1;
            if jpntr2 > m {
                jpntr2 -= m;
            }
            let mut ipntr2 = head;
            for i in 1..=col {
                let is2 = m + i;
                let mut t3 = 0.0;
                for k in pbegin..=pend {
                    let k1 = *ind.add((k - 1) as usize);
                    t3 += wsa(k1, ipntr2) * wya(k1, jpntr2);
                }
                ipntr2 = ipntr2 % m + 1;
                *wn1a(is2, jy) = t3;
            }
            col - 1
        } else {
            col
        };

        let mut ipntr = head;
        for iy in 1..=upcl {
            let is = m + iy;
            let mut jpntr = head;
            for jy in 1..=iy {
                let js = m + jy;
                let (mut t1, mut t2, mut t3, mut t4) = (0.0, 0.0, 0.0, 0.0);
                for k in 1..=nenter {
                    let k1 = *indx2.add((k - 1) as usize);
                    t1 += wya(k1, ipntr) * wya(k1, jpntr);
                    t2 += wsa(k1, ipntr) * wsa(k1, jpntr);
                }
                for k in ileave..=n {
                    let k1 = *indx2.add((k - 1) as usize);
                    t3 += wya(k1, ipntr) * wya(k1, jpntr);
                    t4 += wsa(k1, ipntr) * wsa(k1, jpntr);
                }
                *wn1a(iy, jy) = *wn1a(iy, jy) + t1 - t3;
                *wn1a(is, js) = *wn1a(is, js) - t2 + t4;
                jpntr = jpntr % m + 1;
            }
            ipntr = ipntr % m + 1;
        }

        let mut ipntr = head;
        for is in (m + 1)..=(m + upcl) {
            let mut jpntr = head;
            for jy in 1..=upcl {
                let (mut t1, mut t3) = (0.0, 0.0);
                for k in 1..=nenter {
                    let k1 = *indx2.add((k - 1) as usize);
                    t1 += wsa(k1, ipntr) * wya(k1, jpntr);
                }
                for k in ileave..=n {
                    let k1 = *indx2.add((k - 1) as usize);
                    t3 += wsa(k1, ipntr) * wya(k1, jpntr);
                }
                if is <= jy + m {
                    *wn1a(is, jy) += t1 - t3;
                } else {
                    *wn1a(is, jy) += -t1 + t3;
                }
                jpntr = jpntr % m + 1;
            }
            ipntr = ipntr % m + 1;
        }

        for iy in 1..=col {
            let is = col + iy;
            let is1 = m + iy;
            for jy in 1..=iy {
                let js = col + jy;
                let js1 = m + jy;
                *wna(jy, iy) = *wn1a(iy, jy) / theta;
                *wna(js, is) = *wn1a(is1, js1) * theta;
            }
            for jy in 1..iy {
                *wna(jy, is) = -*wn1a(is1, jy);
            }
            for jy in iy..=col {
                *wna(jy, is) = *wn1a(is1, jy);
            }
            *wna(iy, iy) += sya(iy, iy);
        }

        dpofa_(wn, &m2, &col, info);
        if *info != 0 {
            *info = -1;
            return;
        }
        let col2 = col << 1;
        let job11: c_int = 11;
        for js in (col + 1)..=col2 {
            dtrsl_(wn, &m2, &col, wna(1, js), &job11, info);
        }
        for is in (col + 1)..=col2 {
            for js in is..=col2 {
                *wna(is, js) += ddot1(col, wna(1, is), wna(1, js));
            }
        }
        dpofa_(wna(col + 1, col + 1), &m2, &col, info);
        if *info != 0 {
            *info = -2;
        }
    }
}

// R: appl/lbfgsb.c:formt
unsafe fn formt(m: c_int, wt: *mut f64, sy: *const f64, ss: *const f64, col: c_int, theta: f64, info: &mut c_int) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let mu = m as usize;
        let wta = |i: c_int, j: c_int| wt.add((i - 1) as usize + (j - 1) as usize * mu);
        let sya = |i: c_int, j: c_int| *sy.add((i - 1) as usize + (j - 1) as usize * mu);
        let ssa = |i: c_int, j: c_int| *ss.add((i - 1) as usize + (j - 1) as usize * mu);
        for j in 1..=col {
            *wta(1, j) = theta * ssa(1, j);
        }
        for i in 2..=col {
            for j in i..=col {
                let k1 = i.min(j) - 1;
                let mut ddum = 0.0;
                for k in 1..=k1 {
                    ddum += sya(i, k) * sya(j, k) / sya(k, k);
                }
                *wta(i, j) = ddum + theta * ssa(i, j);
            }
        }
        dpofa_(wt, &m, &col, info);
        if *info != 0 {
            *info = -3;
        }
    }
}

// R: appl/lbfgsb.c:freev
#[allow(clippy::too_many_arguments)]
unsafe fn freev(
    n: c_int,
    nfree: &mut c_int,
    indx: *mut c_int,
    nenter: &mut c_int,
    ileave: &mut c_int,
    indx2: *mut c_int,
    iwhere: *const c_int,
    wrk: &mut bool,
    updatd: bool,
    cnstnd: bool,
    iprint: c_int,
    iter: c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        *nenter = 0;
        *ileave = n + 1;
        if iter > 0 && cnstnd {
            for i in 1..=*nfree {
                let k = *indx.add((i - 1) as usize);
                if *iwhere.add((k - 1) as usize) > 0 {
                    *ileave -= 1;
                    *indx2.add((*ileave - 1) as usize) = k;
                    if iprint >= 100 {
                        Rprintf(c"Variable %d leaves the set of free variables\n".as_ptr(), k);
                    }
                }
            }
            for i in (*nfree + 1)..=n {
                let k = *indx.add((i - 1) as usize);
                if *iwhere.add((k - 1) as usize) <= 0 {
                    *nenter += 1;
                    *indx2.add((*nenter - 1) as usize) = k;
                    if iprint >= 100 {
                        Rprintf(c"Variable %d enters the set of free variables\n".as_ptr(), k);
                    }
                }
                if iprint >= 100 {
                    Rprintf(c"%d variables leave; %d variables enter\n".as_ptr(), n + 1 - *ileave, *nenter);
                }
            }
        }
        *wrk = *ileave < n + 1 || *nenter > 0 || updatd;
        *nfree = 0;
        let mut iact = n + 1;
        for i in 1..=n {
            if *iwhere.add((i - 1) as usize) <= 0 {
                *nfree += 1;
                *indx.add((*nfree - 1) as usize) = i;
            } else {
                iact -= 1;
                *indx.add((iact - 1) as usize) = i;
            }
        }
        if iprint >= 99 {
            Rprintf(c"%d  variables are free at GCP on iteration %d\n".as_ptr(), *nfree, iter + 1);
        }
    }
}

// R: appl/lbfgsb.c:hpsolb
unsafe fn hpsolb(n: c_int, t: *mut f64, iorder: *mut c_int, iheap: c_int) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if iheap == 0 {
            for k in 2..=n {
                let ddum = *t.add((k - 1) as usize);
                let indxin = *iorder.add((k - 1) as usize);
                let mut i = k;
                while i > 1 {
                    let j = i / 2;
                    if ddum < *t.add((j - 1) as usize) {
                        *t.add((i - 1) as usize) = *t.add((j - 1) as usize);
                        *iorder.add((i - 1) as usize) = *iorder.add((j - 1) as usize);
                        i = j;
                    } else {
                        break;
                    }
                }
                *t.add((i - 1) as usize) = ddum;
                *iorder.add((i - 1) as usize) = indxin;
            }
        }
        if n > 1 {
            let mut i = 1;
            let out = *t.add(0);
            let indxou = *iorder.add(0);
            let ddum = *t.add((n - 1) as usize);
            let indxin = *iorder.add((n - 1) as usize);
            loop {
                let mut j = i + i;
                if j < n {
                    if *t.add(j as usize) < *t.add((j - 1) as usize) {
                        j += 1;
                    }
                    if *t.add((j - 1) as usize) < ddum {
                        *t.add((i - 1) as usize) = *t.add((j - 1) as usize);
                        *iorder.add((i - 1) as usize) = *iorder.add((j - 1) as usize);
                        i = j;
                        continue;
                    }
                }
                break;
            }
            *t.add((i - 1) as usize) = ddum;
            *iorder.add((i - 1) as usize) = indxin;
            *t.add((n - 1) as usize) = out;
            *iorder.add((n - 1) as usize) = indxou;
        }
    }
}

// R: appl/lbfgsb.c:lnsrlb
#[allow(clippy::too_many_arguments)]
unsafe fn lnsrlb(
    st: &mut LbfgsbState,
    n: c_int,
    l: *const f64,
    u: *const f64,
    nbd: *const c_int,
    x: *mut f64,
    f: &mut f64,
    g: *const f64,
    d: *const f64,
    r: *mut f64,
    t: *mut f64,
    z: *const f64,
    xstep: &mut f64,
    task: &mut [u8; 60],
    csave: &mut [u8; 60],
) {
    const STPMIN: f64 = 0.0;
    const FTOL: f64 = 0.001;
    const GTOL: f64 = 0.9;
    const XTOL: f64 = 0.1;

    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if &task[..5] != b"FG_LN" {
            st.dtd = ddot1(n, d, d);
            st.dnorm = st.dtd.sqrt();
            st.stpmx = 1e10;
            if st.cnstnd {
                if st.iter == 0 {
                    st.stpmx = 1.0;
                } else {
                    for i in 0..n as usize {
                        let a1 = *d.add(i);
                        let nb = *nbd.add(i);
                        if nb != 0 {
                            if a1 < 0.0 && nb <= 2 {
                                let a2 = *l.add(i) - *x.add(i);
                                if a2 >= 0.0 {
                                    st.stpmx = 0.0;
                                } else if a1 * st.stpmx < a2 {
                                    st.stpmx = a2 / a1;
                                }
                            } else if a1 > 0.0 && nb >= 2 {
                                let a2 = *u.add(i) - *x.add(i);
                                if a2 <= 0.0 {
                                    st.stpmx = 0.0;
                                } else if a1 * st.stpmx > a2 {
                                    st.stpmx = a2 / a1;
                                }
                            }
                        }
                    }
                }
            }
            if st.iter == 0 && !st.boxed {
                st.stp = (1.0 / st.dnorm).min(st.stpmx);
            } else {
                st.stp = 1.0;
            }
            dcopy1(n, x, t);
            dcopy1(n, g, r);
            st.fold = *f;
            st.ifun = 0;
            st.iback = 0;
            set_task(csave, b"START");
        }
        st.gd = ddot1(n, g, d);
        if st.ifun == 0 {
            st.gdold = st.gd;
            if st.gd >= 0.0 {
                st.info = -4;
                return;
            }
        }
        let mut gd_tmp = st.gd;
        let mut stp_tmp = st.stp;
        dcsrch(st, f, &mut gd_tmp, &mut stp_tmp, FTOL, GTOL, XTOL, STPMIN, st.stpmx, csave);
        st.gd = gd_tmp;
        st.stp = stp_tmp;
        *xstep = st.stp * st.dnorm;
        if &csave[..4] != b"CONV" && &csave[..4] != b"WARN" {
            set_task(task, b"FG_LNSRCH");
            st.ifun += 1;
            st.nfgv += 1;
            st.iback = st.ifun - 1;
            if st.stp == 1.0 {
                dcopy1(n, z, x);
            } else {
                for i in 0..n as usize {
                    *x.add(i) = st.stp * *d.add(i) + *t.add(i);
                }
            }
        } else {
            set_task(task, b"NEW_X");
        }
    }
}

// R: appl/lbfgsb.c:matupd
#[allow(clippy::too_many_arguments)]
unsafe fn matupd(
    n: c_int,
    m: c_int,
    ws: *mut f64,
    wy: *mut f64,
    sy: *mut f64,
    ss: *mut f64,
    d: *const f64,
    r: *const f64,
    itail: &mut c_int,
    iupdat: c_int,
    col: &mut c_int,
    head: &mut c_int,
    theta: &mut f64,
    rr: f64,
    dr: f64,
    stp: f64,
    dtd: f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        let nu = n as usize;
        let mu = m as usize;
        if iupdat <= m {
            *col = iupdat;
            *itail = (*head + iupdat - 2) % m + 1;
        } else {
            *itail = *itail % m + 1;
            *head = *head % m + 1;
        }
        let tu = (*itail - 1) as usize;
        dcopy1(n, d, ws.add(tu * nu));
        dcopy1(n, r, wy.add(tu * nu));
        *theta = rr / dr;
        let ssa = |i: c_int, j: c_int| ss.add((i - 1) as usize + (j - 1) as usize * mu);
        let sya = |i: c_int, j: c_int| sy.add((i - 1) as usize + (j - 1) as usize * mu);
        if iupdat > m {
            for j in 1..*col {
                dcopy1(j, ssa(2, j + 1), ssa(1, j));
                dcopy1(*col - j, sya(j + 1, j + 1), sya(j, j));
            }
        }
        let mut pointr = *head;
        for j in 1..*col {
            let pu = (pointr - 1) as usize;
            *sya(*col, j) = ddot1(n, d, wy.add(pu * nu));
            *ssa(j, *col) = ddot1(n, ws.add(pu * nu), d);
            pointr = pointr % m + 1;
        }
        *ssa(*col, *col) = if stp == 1.0 { dtd } else { stp * stp * dtd };
        *sya(*col, *col) = dr;
    }
}

// R: appl/lbfgsb.c:projgr
unsafe fn projgr(
    n: c_int,
    l: *const f64,
    u: *const f64,
    nbd: *const c_int,
    x: *const f64,
    g: *const f64,
    sbgnrm: &mut f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        *sbgnrm = 0.0;
        for i in 0..n as usize {
            let mut gi = *g.add(i);
            let nb = *nbd.add(i);
            if nb != 0 {
                if gi < 0.0 {
                    if nb >= 2 {
                        let d1 = *x.add(i) - *u.add(i);
                        if gi < d1 {
                            gi = d1;
                        }
                    }
                } else if nb <= 2 {
                    let d1 = *x.add(i) - *l.add(i);
                    if gi > d1 {
                        gi = d1;
                    }
                }
            }
            let ag = gi.abs();
            if *sbgnrm < ag {
                *sbgnrm = ag;
            }
        }
    }
}

// R: appl/lbfgsb.c:subsm
#[allow(clippy::too_many_arguments)]
unsafe fn subsm(
    n: c_int,
    m: c_int,
    nsub: c_int,
    ind: *const c_int,
    l: *const f64,
    u: *const f64,
    nbd: *const c_int,
    x: *mut f64,
    d: *mut f64,
    ws: *const f64,
    wy: *const f64,
    theta: f64,
    col: c_int,
    head: c_int,
    iword: &mut c_int,
    wv: *mut f64,
    wn: *mut f64,
    info: &mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if nsub <= 0 {
            return;
        }
        let nu = n as usize;
        let cu = col as usize;
        let nsu = nsub as usize;
        let mut pointr = head;
        for i in 0..cu {
            let mut t1 = 0.0;
            let mut t2 = 0.0;
            let pu = (pointr - 1) as usize;
            for j in 0..nsu {
                let k = (*ind.add(j) - 1) as usize;
                t1 += *wy.add(k + pu * nu) * *d.add(j);
                t2 += *ws.add(k + pu * nu) * *d.add(j);
            }
            *wv.add(i) = t1;
            *wv.add(cu + i) = theta * t2;
            pointr = pointr % m + 1;
        }
        let m2 = m << 1;
        let col2 = col << 1;
        let job11: c_int = 11;
        dtrsl_(wn, &m2, &col2, wv, &job11, info);
        if *info != 0 {
            return;
        }
        for i in 0..cu {
            *wv.add(i) = -*wv.add(i);
        }
        let job1: c_int = 1;
        dtrsl_(wn, &m2, &col2, wv, &job1, info);
        if *info != 0 {
            return;
        }
        let mut pointr = head;
        for jy in 0..cu {
            let js = cu + jy;
            let pu = (pointr - 1) as usize;
            for i in 0..nsu {
                let k = (*ind.add(i) - 1) as usize;
                *d.add(i) += *wy.add(k + pu * nu) * *wv.add(jy) / theta + *ws.add(k + pu * nu) * *wv.add(js);
            }
            pointr = pointr % m + 1;
        }
        for i in 0..nsu {
            *d.add(i) /= theta;
        }
        let mut alpha = 1.0;
        let mut temp1 = alpha;
        let mut ibd: usize = 0;
        for i in 0..nsu {
            let k = (*ind.add(i) - 1) as usize;
            let dk = *d.add(i);
            let nb = *nbd.add(k);
            if nb != 0 {
                if dk < 0.0 && nb <= 2 {
                    let temp2 = *l.add(k) - *x.add(k);
                    if temp2 >= 0.0 {
                        temp1 = 0.0;
                    } else if dk * alpha < temp2 {
                        temp1 = temp2 / dk;
                    }
                } else if dk > 0.0 && nb >= 2 {
                    let temp2 = *u.add(k) - *x.add(k);
                    if temp2 <= 0.0 {
                        temp1 = 0.0;
                    } else if dk * alpha > temp2 {
                        temp1 = temp2 / dk;
                    }
                }
                if temp1 < alpha {
                    alpha = temp1;
                    ibd = i;
                }
            }
        }
        if alpha < 1.0 {
            let dk = *d.add(ibd);
            let k = (*ind.add(ibd) - 1) as usize;
            if dk > 0.0 {
                *x.add(k) = *u.add(k);
                *d.add(ibd) = 0.0;
            } else if dk < 0.0 {
                *x.add(k) = *l.add(k);
                *d.add(ibd) = 0.0;
            }
        }
        for i in 0..nsu {
            let k = (*ind.add(i) - 1) as usize;
            *x.add(k) += alpha * *d.add(i);
        }
        *iword = if alpha < 1.0 { 1 } else { 0 };
    }
}

// R: appl/lbfgsb.c:dcsrch
#[allow(clippy::too_many_arguments)]
fn dcsrch(
    st: &mut LbfgsbState,
    f: &mut f64,
    g: &mut f64,
    stp: &mut f64,
    ftol: f64,
    gtol: f64,
    xtol: f64,
    stpmin: f64,
    stpmax: f64,
    task: &mut [u8; 60],
) {
    if &task[..5] == b"START" {
        if *stp < stpmin {
            set_task(task, b"ERROR: STP .LT. STPMIN");
        }
        if *stp > stpmax {
            set_task(task, b"ERROR: STP .GT. STPMAX");
        }
        if *g >= 0.0 {
            set_task(task, b"ERROR: INITIAL G .GE. ZERO");
        }
        if ftol < 0.0 {
            set_task(task, b"ERROR: FTOL .LT. ZERO");
        }
        if gtol < 0.0 {
            set_task(task, b"ERROR: GTOL .LT. ZERO");
        }
        if xtol < 0.0 {
            set_task(task, b"ERROR: XTOL .LT. ZERO");
        }
        if stpmin < 0.0 {
            set_task(task, b"ERROR: STPMIN .LT. ZERO");
        }
        if stpmax < stpmin {
            set_task(task, b"ERROR: STPMAX .LT. STPMIN");
        }
        if &task[..5] == b"ERROR" {
            return;
        }
        st.dc_brackt = false;
        st.dc_stage = 1;
        st.dc_finit = *f;
        st.dc_ginit = *g;
        st.dc_gtest = ftol * st.dc_ginit;
        st.dc_width = stpmax - stpmin;
        st.dc_width1 = st.dc_width / 0.5;
        st.dc_stx = 0.0;
        st.dc_fx = st.dc_finit;
        st.dc_gx = st.dc_ginit;
        st.dc_sty = 0.0;
        st.dc_fy = st.dc_finit;
        st.dc_gy = st.dc_ginit;
        st.dc_stmin = 0.0;
        st.dc_stmax = *stp + *stp * 4.0;
        set_task(task, b"FG");
        return;
    }
    let ftest = st.dc_finit + *stp * st.dc_gtest;
    if st.dc_stage == 1 && *f <= ftest && *g >= 0.0 {
        st.dc_stage = 2;
    }
    if st.dc_brackt && (*stp <= st.dc_stmin || *stp >= st.dc_stmax) {
        set_task(task, b"WARNING: ROUNDING ERRORS PREVENT PROGRESS");
    }
    if st.dc_brackt && st.dc_stmax - st.dc_stmin <= xtol * st.dc_stmax {
        set_task(task, b"WARNING: XTOL TEST SATISFIED");
    }
    if *stp == stpmax && *f <= ftest && *g <= st.dc_gtest {
        set_task(task, b"WARNING: STP = STPMAX");
    }
    if *stp == stpmin && (*f > ftest || *g >= st.dc_gtest) {
        set_task(task, b"WARNING: STP = STPMIN");
    }
    if *f <= ftest && (*g).abs() <= gtol * (-st.dc_ginit) {
        set_task(task, b"CONVERGENCE");
    }
    if &task[..4] == b"WARN" || &task[..4] == b"CONV" {
        return;
    }
    if st.dc_stage == 1 && *f <= st.dc_fx && *f > ftest {
        let fm = *f - *stp * st.dc_gtest;
        let mut fxm = st.dc_fx - st.dc_stx * st.dc_gtest;
        let mut fym = st.dc_fy - st.dc_sty * st.dc_gtest;
        let gm = *g - st.dc_gtest;
        let mut gxm = st.dc_gx - st.dc_gtest;
        let mut gym = st.dc_gy - st.dc_gtest;
        dcstep(
            &mut st.dc_stx,
            &mut fxm,
            &mut gxm,
            &mut st.dc_sty,
            &mut fym,
            &mut gym,
            stp,
            fm,
            gm,
            &mut st.dc_brackt,
            st.dc_stmin,
            st.dc_stmax,
        );
        st.dc_fx = fxm + st.dc_stx * st.dc_gtest;
        st.dc_fy = fym + st.dc_sty * st.dc_gtest;
        st.dc_gx = gxm + st.dc_gtest;
        st.dc_gy = gym + st.dc_gtest;
    } else {
        dcstep(
            &mut st.dc_stx,
            &mut st.dc_fx,
            &mut st.dc_gx,
            &mut st.dc_sty,
            &mut st.dc_fy,
            &mut st.dc_gy,
            stp,
            *f,
            *g,
            &mut st.dc_brackt,
            st.dc_stmin,
            st.dc_stmax,
        );
    }
    if st.dc_brackt {
        if (st.dc_sty - st.dc_stx).abs() >= st.dc_width1 * 0.66 {
            *stp = st.dc_stx + (st.dc_sty - st.dc_stx) * 0.5;
        }
        st.dc_width1 = st.dc_width;
        st.dc_width = (st.dc_sty - st.dc_stx).abs();
    }
    if st.dc_brackt {
        st.dc_stmin = st.dc_stx.min(st.dc_sty);
        st.dc_stmax = st.dc_stx.max(st.dc_sty);
    } else {
        st.dc_stmin = *stp + (*stp - st.dc_stx) * 1.1;
        st.dc_stmax = *stp + (*stp - st.dc_stx) * 4.0;
    }
    if *stp < stpmin {
        *stp = stpmin;
    }
    if *stp > stpmax {
        *stp = stpmax;
    }
    if (st.dc_brackt && (*stp <= st.dc_stmin || *stp >= st.dc_stmax))
        || (st.dc_brackt && (st.dc_stmax - st.dc_stmin <= xtol * st.dc_stmax))
    {
        *stp = st.dc_stx;
    }
    set_task(task, b"FG");
}

// R: appl/lbfgsb.c:dcstep
#[allow(clippy::too_many_arguments)]
fn dcstep(
    stx: &mut f64,
    fx: &mut f64,
    dx: &mut f64,
    sty: &mut f64,
    fy: &mut f64,
    dy: &mut f64,
    stp: &mut f64,
    fp: f64,
    dp: f64,
    brackt: &mut bool,
    stpmin: f64,
    stpmax: f64,
) {
    let sgnd = dp * (*dx / (*dx).abs());
    let mut stpf;
    if fp > *fx {
        let theta = (*fx - fp) * 3.0 / (*stp - *stx) + *dx + dp;
        let s = theta.abs().max((*dx).abs()).max(dp.abs());
        let d1 = theta / s;
        let mut gamm = s * (d1 * d1 - (*dx / s) * (dp / s)).sqrt();
        if *stp < *stx {
            gamm = -gamm;
        }
        let p = gamm - *dx + theta;
        let q = gamm - *dx + gamm + dp;
        let r = p / q;
        let stpc = *stx + r * (*stp - *stx);
        let stpq = *stx + *dx / ((*fx - fp) / (*stp - *stx) + *dx) / 2.0 * (*stp - *stx);
        stpf = if (stpc - *stx).abs() < (stpq - *stx).abs() { stpc } else { stpc + (stpq - stpc) / 2.0 };
        *brackt = true;
    } else if sgnd < 0.0 {
        let theta = (*fx - fp) * 3.0 / (*stp - *stx) + *dx + dp;
        let s = theta.abs().max((*dx).abs()).max(dp.abs());
        let d1 = theta / s;
        let mut gamm = s * (d1 * d1 - (*dx / s) * (dp / s)).sqrt();
        if *stp > *stx {
            gamm = -gamm;
        }
        let p = gamm - dp + theta;
        let q = gamm - dp + gamm + *dx;
        let r = p / q;
        let stpc = *stp + r * (*stx - *stp);
        let stpq = *stp + dp / (dp - *dx) * (*stx - *stp);
        stpf = if (stpc - *stp).abs() > (stpq - *stp).abs() { stpc } else { stpq };
        *brackt = true;
    } else if dp.abs() < (*dx).abs() {
        let theta = (*fx - fp) * 3.0 / (*stp - *stx) + *dx + dp;
        let s = theta.abs().max((*dx).abs()).max(dp.abs());
        let d1 = theta / s;
        let d2 = d1 * d1 - (*dx / s) * (dp / s);
        let mut gamm = if d2 < 0.0 { 0.0 } else { s * d2.sqrt() };
        if *stp > *stx {
            gamm = -gamm;
        }
        let p = gamm - dp + theta;
        let q = gamm + (*dx - dp) + gamm;
        let r = p / q;
        let stpc = if r < 0.0 && gamm != 0.0 {
            *stp + r * (*stx - *stp)
        } else if *stp > *stx {
            stpmax
        } else {
            stpmin
        };
        let stpq = *stp + dp / (dp - *dx) * (*stx - *stp);
        if *brackt {
            stpf = if (stpc - *stp).abs() < (stpq - *stp).abs() { stpc } else { stpq };
            let bound = *stp + (*sty - *stp) * 0.66;
            stpf = if *stp > *stx { bound.min(stpf) } else { bound.max(stpf) };
        } else {
            stpf = if (stpc - *stp).abs() > (stpq - *stp).abs() { stpc } else { stpq };
            stpf = stpmax.min(stpf).max(stpmin);
        }
    } else if *brackt {
        let theta = (fp - *fy) * 3.0 / (*sty - *stp) + *dy + dp;
        let s = theta.abs().max((*dy).abs()).max(dp.abs());
        let d1 = theta / s;
        let mut gamm = s * (d1 * d1 - (*dy / s) * (dp / s)).sqrt();
        if *stp > *sty {
            gamm = -gamm;
        }
        let p = gamm - dp + theta;
        let q = gamm - dp + gamm + *dy;
        let r = p / q;
        stpf = *stp + r * (*sty - *stp);
    } else if *stp > *stx {
        stpf = stpmax;
    } else {
        stpf = stpmin;
    }
    if fp > *fx {
        *sty = *stp;
        *fy = fp;
        *dy = dp;
    } else {
        if sgnd < 0.0 {
            *sty = *stx;
            *fy = *fx;
            *dy = *dx;
        }
        *stx = *stp;
        *fx = fp;
        *dx = dp;
    }
    *stp = stpf;
}

unsafe fn pvector(title: &std::ffi::CStr, x: *const f64, n: c_int) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        Rprintf(c"%s ".as_ptr(), title.as_ptr());
        for i in 0..n as usize {
            Rprintf(c"%g ".as_ptr(), *x.add(i));
        }
        Rprintf(c"\n".as_ptr());
    }
}

unsafe fn prn1lb(n: c_int, m: c_int, l: *const f64, u: *const f64, x: *const f64, iprint: c_int, epsmch: f64) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if iprint >= 0 {
            Rprintf(c"N = %d, M = %d machine precision = %g\n".as_ptr(), n, m, epsmch);
            if iprint >= 100 {
                pvector(c"L =", l, n);
                pvector(c"X0 =", x, n);
                pvector(c"U =", u, n);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn prn2lb(
    n: c_int,
    x: *const f64,
    f: f64,
    g: *const f64,
    iprint: c_int,
    iter: c_int,
    sbgnrm: f64,
    iback: c_int,
    xstep: f64,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if iprint >= 99 {
            Rprintf(c"LINE SEARCH %d times; norm of step = %g\n".as_ptr(), iback, xstep);
            if iprint > 100 {
                pvector(c"X =", x, n);
                pvector(c"G =", g, n);
            }
        } else if iprint > 0 && iter % iprint == 0 {
            Rprintf(c"At iterate %5d  f = %12.5g  |proj g|=  %12.5g\n".as_ptr(), iter, f, sbgnrm);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn prn3lb(
    n: c_int,
    x: *const f64,
    f: f64,
    task: &[u8; 60],
    iprint: c_int,
    info: c_int,
    iter: c_int,
    nfgv: c_int,
    nintol: c_int,
    nskip: c_int,
    nact: c_int,
    sbgnrm: f64,
    k: c_int,
) {
    // SAFETY: caller guarantees valid pointers and buffer sizes per R_ext/Applic.h.
    unsafe {
        if &task[..4] == b"CONV" {
            if iprint >= 0 {
                Rprintf(
                    c"\niterations %d\nfunction evaluations %d\nsegments explored during Cauchy searches %d\nBFGS updates skipped %d\nactive bounds at final generalized Cauchy point %d\nnorm of the final projected gradient %g\nfinal function value %g\n\n".as_ptr(),
                    iter,
                    nfgv,
                    nintol,
                    nskip,
                    nact,
                    sbgnrm,
                    f,
                );
            }
            if iprint >= 100 {
                pvector(c"X =", x, n);
            }
            if iprint >= 1 {
                Rprintf(c"F = %g\n".as_ptr(), f);
            }
        }
        if iprint >= 0 {
            match info {
                -1 => Rprintf(c"Matrix in 1st Cholesky factorization in formk is not Pos. Def.".as_ptr()),
                -2 => Rprintf(c"Matrix in 2st Cholesky factorization in formk is not Pos. Def.".as_ptr()),
                -3 => Rprintf(c"Matrix in the Cholesky factorization in formt is not Pos. Def.".as_ptr()),
                -4 => Rprintf(c"Derivative >= 0, backtracking line search impossible.".as_ptr()),
                -5 => Rprintf(
                    c"Warning:  more than 10 function and gradient evaluations\n   in the last line search\n".as_ptr(),
                ),
                -6 => Rprintf(c"Input nbd(%d) is invalid".as_ptr(), k),
                -7 => Rprintf(c"l(%d) > u(%d).  No feasible solution".as_ptr(), k, k),
                -8 => Rprintf(c"The triangular system is singular.".as_ptr()),
                -9 => Rprintf(
                    c"%s\n%s\n".as_ptr(),
                    c"Line search cannot locate an adequate point after 20 function".as_ptr(),
                    c"and gradient evaluations".as_ptr(),
                ),
                _ => {}
            }
        }
    }
}
