//! PORT optimizer trust-region step solvers:
//! double-dogleg (`dd7dog`, `dd7dgb`), More-Hebden / More-Sorensen
//! (`dg7qts`, `dg7qsb`, `dl7mst`, `dl7msb`), and bounded Newton projection
//! (`ds7bqn`).

use super::linalg::{
    dd7mlp, dl7itv, dl7itv_inplace, dl7ivm, dl7ivm_inplace, dl7srt, dl7svn, dl7svn_inplace, dl7tvm, dl7tvm_inplace,
    dl7vml_inplace, dq7rsh, ds7ipr,
};
use super::util::{
    dd7tpr, dr7mdc, dv2axy, dv2axy_inplace_y, dv2nrm, dv7cpy, dv7ipr, dv7scp, dv7shf, dv7vmp, dv7vmp_inplace_y, i7shft,
};

/// Compute double-dogleg step (`portsrc.f:DD7DOG`).
// R: portsrc.f:DD7DOG
pub fn dd7dog(dig: &[f64], _lv: usize, n: usize, nwtstp: &[f64], step: &mut [f64], v: &mut [f64]) {
    const BIAS: usize = 43;
    const DGNORM: usize = 1;
    const DSTNRM: usize = 2;
    const DST0: usize = 3;
    const GRDFAC: usize = 45;
    const GTHG: usize = 44;
    const GTSTEP: usize = 4;
    const NREDUC: usize = 6;
    const NWTFAC: usize = 46;
    const PREDUC: usize = 7;
    const RADIUS: usize = 8;
    const STPPAR: usize = 5;

    let nwtnrm = v[DST0 - 1];
    let rlambd = if nwtnrm > 0.0 { v[RADIUS - 1] / nwtnrm } else { 1.0 };
    let gnorm = v[DGNORM - 1];
    let ghinvg = 2.0 * v[NREDUC - 1];
    v[GRDFAC - 1] = 0.0;
    v[NWTFAC - 1] = 0.0;

    if rlambd >= 1.0 {
        v[STPPAR - 1] = 0.0;
        v[DSTNRM - 1] = nwtnrm;
        v[GTSTEP - 1] = -ghinvg;
        v[PREDUC - 1] = v[NREDUC - 1];
        v[NWTFAC - 1] = -1.0;
        for i in 0..n {
            step[i] = -nwtstp[i];
        }
        return;
    }

    v[DSTNRM - 1] = v[RADIUS - 1];
    let cfact = (gnorm / v[GTHG - 1]) * (gnorm / v[GTHG - 1]);
    let cnorm = gnorm * cfact;
    let relax = 1.0 - v[BIAS - 1] * (1.0 - gnorm * cnorm / ghinvg);
    if rlambd >= relax {
        v[STPPAR - 1] = 1.0 - (rlambd - relax) / (1.0 - relax);
        let t = -rlambd;
        v[GTSTEP - 1] = t * ghinvg;
        v[PREDUC - 1] = rlambd * (1.0 - 0.5 * rlambd) * ghinvg;
        v[NWTFAC - 1] = t;
        for i in 0..n {
            step[i] = t * nwtstp[i];
        }
        return;
    }

    if cnorm >= v[RADIUS - 1] {
        let t = -v[RADIUS - 1] / gnorm;
        v[GRDFAC - 1] = t;
        v[STPPAR - 1] = 1.0 + cnorm / v[RADIUS - 1];
        v[GTSTEP - 1] = -v[RADIUS - 1] * gnorm;
        let gthg_over_g = v[GTHG - 1] / gnorm;
        v[PREDUC - 1] = v[RADIUS - 1] * (gnorm - 0.5 * v[RADIUS - 1] * gthg_over_g * gthg_over_g);
        for i in 0..n {
            step[i] = t * dig[i];
        }
        return;
    }

    let ctrnwt = cfact * relax * ghinvg / gnorm;
    let t1 = ctrnwt - gnorm * cfact * cfact;
    let t2 = v[RADIUS - 1] * (v[RADIUS - 1] / gnorm) - gnorm * cfact * cfact;
    let t_r = relax * nwtnrm;
    let femnsq = (t_r / gnorm) * t_r - ctrnwt - t1;
    let t = t2 / (t1 + (t1 * t1 + femnsq * t2).sqrt());
    let grdfac = (t - 1.0) * cfact;
    v[GRDFAC - 1] = grdfac;
    let nwtfac = -t * relax;
    v[NWTFAC - 1] = nwtfac;
    v[STPPAR - 1] = 2.0 - t;
    v[GTSTEP - 1] = grdfac * gnorm * gnorm + nwtfac * ghinvg;
    v[PREDUC - 1] = -grdfac * gnorm * ((nwtfac + 1.0) * gnorm)
        - nwtfac * (1.0 + 0.5 * nwtfac) * ghinvg
        - 0.5 * (v[GTHG - 1] * grdfac) * (v[GTHG - 1] * grdfac);
    for i in 0..n {
        step[i] = grdfac * dig[i] + nwtfac * nwtstp[i];
    }
}

/// Compute double-dogleg step subject to simple box bounds (`portsrc.f:DD7DGB`).
// R: portsrc.f:DD7DGB
#[allow(clippy::too_many_arguments)]
pub fn dd7dgb(
    b: &[f64],
    d: &[f64],
    dig: &mut [f64],
    dst: &mut [f64],
    g: &[f64],
    ipiv: &mut [i32],
    ka: &mut i32,
    l: &mut [f64],
    lv: usize,
    p: usize,
    pc: usize,
    nwtst: &mut [f64],
    step: &mut [f64],
    td: &mut [f64],
    tg: &mut [f64],
    v: &mut [f64],
    w: &mut [f64],
    x0: &[f64],
) {
    const DGNORM: usize = 1;
    const DST0: usize = 3;
    const DSTNRM: usize = 2;
    const GRDFAC: usize = 45;
    const GTHG: usize = 44;
    const GTSTEP: usize = 4;
    const NREDUC: usize = 6;
    const NWTFAC: usize = 46;
    const PREDUC: usize = 7;
    const RADIUS: usize = 8;
    const STPPAR: usize = 5;

    let meps2 = 2.0 * dr7mdc(3);
    let gnorm0 = v[DGNORM - 1];
    v[DSTNRM - 1] = 0.0;
    let mut dnwtst = if *ka >= 0 { v[DST0 - 1] } else { 0.0 };
    let mut nred = if *ka >= 0 { v[NREDUC - 1] } else { 0.0 };
    let mut pred = 0.0;
    v[STPPAR - 1] = 0.0;
    let rad = v[RADIUS - 1];

    if pc == 0 {
        dnwtst = 0.0;
        dv7scp(p, step, 0.0);
        v[DGNORM - 1] = gnorm0;
        v[NREDUC - 1] = nred;
        v[PREDUC - 1] = pred;
        v[RADIUS - 1] = rad;
        v[DST0 - 1] = dnwtst;
        v[GTSTEP - 1] = dd7tpr(p, step, g);
        return;
    }

    let mut p1 = pc;
    dv7cpy(p, td, d);
    dv7ipr(p, ipiv, td);
    dv7scp(pc, dst, 0.0);
    dv7cpy(p, tg, g);
    dv7ipr(p, ipiv, tg);

    while p1 > 0 {
        dl7ivm(p1, nwtst, l, tg);
        let ghinvg = dd7tpr(p1, nwtst, nwtst);
        v[NREDUC - 1] = 0.5 * ghinvg;
        dl7itv_inplace(p1, nwtst, l);
        dv7vmp(p1, step, nwtst, td, 1);
        v[DST0 - 1] = dv2nrm(pc, step);
        if *ka < 0 {
            *ka = 0;
            dnwtst = v[DST0 - 1];
            nred = v[NREDUC - 1];
        }
        v[RADIUS - 1] = rad - v[DSTNRM - 1];
        if v[RADIUS - 1] <= 0.0 {
            break;
        }
        dv7vmp(p1, dig, tg, td, -1);
        let gnorm = dv2nrm(p1, dig);
        if gnorm <= 0.0 {
            break;
        }
        v[DGNORM - 1] = gnorm;
        dv7vmp_inplace_y(p1, dig, td, -1);
        dl7tvm(p1, w, l, dig);
        v[GTHG - 1] = dv2nrm(p1, w);
        *ka += 1;
        dd7dog(dig, lv, p1, nwtst, step, v);

        let mut t = 1.0;
        let mut k: i32 = 0;
        for i in 1..=p1 {
            let j = ipiv[i - 1] as usize;
            let x0i = x0[j - 1] + dst[i - 1] / td[i - 1];
            let xi = x0i + step[i - 1];
            let b1 = b[2 * (j - 1)];
            let b2 = b[2 * (j - 1) + 1];
            if xi < b1 {
                let ti = (b1 - x0i) / step[i - 1];
                if t > ti {
                    k = -(i as i32);
                    t = ti;
                }
            } else if xi > b2 {
                let ti = (b2 - x0i) / step[i - 1];
                if t > ti {
                    k = i as i32;
                    t = ti;
                }
            }
        }

        dv7vmp_inplace_y(p1, step, td, 1);
        dv2axy_inplace_y(p1, t, step, dst);
        v[DSTNRM - 1] = dv2nrm(pc, dst);
        let t1 = t * v[GRDFAC - 1];
        let t2 = t * v[NWTFAC - 1];
        pred = pred
            - t1 * gnorm * ((t2 + 1.0) * gnorm)
            - t2 * (1.0 + 0.5 * t2) * ghinvg
            - 0.5 * (v[GTHG - 1] * t1) * (v[GTHG - 1] * t1);
        if k == 0 {
            break;
        }
        dl7vml_inplace(p1, w, l);
        let one_minus_t2 = 1.0 - t2;
        for i in 0..p1 {
            tg[i] = one_minus_t2 * tg[i] - t1 * w[i];
        }

        let j = k.unsigned_abs() as usize;
        if j != p1 {
            dq7rsh(j, p1, false, tg, l, w);
            i7shft(p1, j as i32, ipiv);
            dv7shf(p1, j, tg);
            dv7shf(p1, j, td);
            dv7shf(p1, j, dst);
        }
        if k < 0 {
            ipiv[p1 - 1] = -ipiv[p1 - 1];
        }
        p1 -= 1;
    }

    dv7scp(p, step, 0.0);
    for i in 0..pc {
        let j = ipiv[i].unsigned_abs() as usize;
        step[j - 1] = dst[i] / td[i];
    }

    if p1 < pc {
        dv2axy(p, td, 1.0, step, x0);
        for i in p1..pc {
            let mut j = ipiv[i];
            let mut t = meps2;
            if j <= 0 {
                t = -t;
                j = -j;
                ipiv[i] = j;
            }
            let ju = j as usize;
            t *= td[ju - 1].abs().max(x0[ju - 1].abs());
            step[ju - 1] += t;
        }
    }

    v[DGNORM - 1] = gnorm0;
    v[NREDUC - 1] = nred;
    v[PREDUC - 1] = pred;
    v[RADIUS - 1] = rad;
    v[DST0 - 1] = dnwtst;
    v[GTSTEP - 1] = dd7tpr(p, step, g);
}

/// Compute bounded modified Newton step (`portsrc.f:DS7BQN`).
// R: portsrc.f:DS7BQN
#[allow(clippy::too_many_arguments)]
pub fn ds7bqn(
    b: &[f64],
    d: &[f64],
    dst: &mut [f64],
    ipiv: &mut [i32],
    ipiv1: &mut [i32],
    ipiv2: &mut [i32],
    kb: &mut i32,
    l: &mut [f64],
    _lv: usize,
    ns: &mut usize,
    p: usize,
    p1: &mut usize,
    step: &mut [f64],
    td: &mut [f64],
    tg: &mut [f64],
    v: &mut [f64],
    w: &mut [f64],
    x: &mut [f64],
    x0: &[f64],
) {
    const DSTNRM: usize = 2;
    const GTSTEP: usize = 4;
    const PHMNFC: usize = 20;
    const PHMXFC: usize = 21;
    const PREDUC: usize = 7;
    const RADIUS: usize = 8;
    const STPPAR: usize = 5;
    const FUDGE: f64 = 1.0001;

    let dstmax = FUDGE * (1.0 + v[PHMXFC - 1]) * v[RADIUS - 1];
    let dstmin = (1.0 + v[PHMNFC - 1]) * v[RADIUS - 1];
    let mut dst1 = 0.0;
    let meps2 = 2.0 * dr7mdc(3);
    let p0 = *p1;
    *ns = 0;
    for i in 0..p {
        ipiv1[i] = (i + 1) as i32;
        ipiv2[i] = (i + 1) as i32;
    }
    for i in 0..*p1 {
        w[i] = -step[i] * td[i];
    }
    let alpha = v[STPPAR - 1].abs();
    v[PREDUC - 1] = 0.0;
    let mut gts = -v[GTSTEP - 1];
    if *kb < 0 {
        dv7scp(p, dst, 0.0);
    }
    *kb = 1;

    loop {
        let mut t = 1.0;
        let mut k: i32 = 0;
        for i in 1..=*p1 {
            let j = ipiv[i - 1] as usize;
            let dx = w[i - 1] / d[j - 1];
            let xi = x[j - 1] - dx;
            let b1 = b[2 * (j - 1)];
            let b2 = b[2 * (j - 1) + 1];
            if xi < b1 {
                let ti = (x[j - 1] - b1) / dx;
                k = -(i as i32);
                if t > ti {
                    t = ti;
                }
            } else if xi > b2 {
                let ti = (x[j - 1] - b2) / dx;
                k = i as i32;
                if t > ti {
                    t = ti;
                }
            }
        }

        if p > *p1 {
            dv7cpy(p - *p1, &mut step[*p1..], &dst[*p1..]);
        }
        dv2axy(*p1, step, -t, w, dst);
        let dst0 = dst1;
        dst1 = dv2nrm(p, step);

        if dst1 > dstmax {
            if *p1 < p0 {
                if dst0 < dstmin {
                    *kb = 0;
                }
                break;
            }
            k = 0;
        }

        v[DSTNRM - 1] = dst1;
        dv7cpy(*p1, dst, step);
        let t1 = 1.0 - t;
        for tgi in tg.iter_mut().take(*p1) {
            *tgi *= t1;
        }
        if alpha > 0.0 {
            dv2axy_inplace_y(*p1, t * alpha, w, tg);
        }
        v[PREDUC - 1] += t * ((1.0 - 0.5 * t) * gts + 0.5 * alpha * t * dd7tpr(*p1, w, w));
        if k == 0 {
            break;
        }

        let j = k.unsigned_abs() as usize;
        if j != *p1 {
            *ns += 1;
            ipiv2[*p1 - 1] = j as i32;
            dq7rsh(j, *p1, false, tg, l, w);
            i7shft(*p1, j as i32, ipiv);
            i7shft(*p1, j as i32, ipiv1);
            dv7shf(*p1, j, tg);
            dv7shf(*p1, j, dst);
        }
        if k < 0 {
            ipiv[*p1 - 1] = -ipiv[*p1 - 1];
        }
        *p1 -= 1;
        if *p1 == 0 {
            break;
        }
        dl7ivm(*p1, w, l, tg);
        gts = dd7tpr(*p1, w, w);
        dl7itv_inplace(*p1, w, l);
    }

    for i in 0..p {
        let j = ipiv[i].unsigned_abs() as usize;
        step[j - 1] = dst[i] / d[j - 1];
    }

    if *p1 < p0 {
        for i in *p1..p0 {
            let mut j = ipiv[i];
            let mut t = meps2;
            if j <= 0 {
                t = -t;
                j = -j;
                ipiv[i] = j;
            }
            let ju = j as usize;
            t *= x[ju - 1].abs().max(x0[ju - 1].abs());
            step[ju - 1] += t;
        }
    }

    dv2axy(p, x, 1.0, step, x0);
    if *ns > 0 {
        dv7ipr(p0, ipiv1, td);
    }
}

/// Goldfeld-Quandt-Trotter trust-region step via More-Sorensen (`portsrc.f:DG7QTS`).
// R: portsrc.f:DG7QTS
#[allow(clippy::too_many_arguments)]
pub fn dg7qts(
    d: &[f64],
    dig: &[f64],
    dihdi: &mut [f64],
    ka: &mut i32,
    l: &mut [f64],
    p: usize,
    step: &mut [f64],
    v: &mut [f64],
    w: &mut [f64],
) {
    const DGNORM: usize = 1;
    const DSTNRM: usize = 2;
    const DST0: usize = 3;
    const EPSLON: usize = 19;
    const GTSTEP: usize = 4;
    const NREDUC: usize = 6;
    const PHMNFC: usize = 20;
    const PHMXFC: usize = 21;
    const PREDUC: usize = 7;
    const RADIUS: usize = 8;
    const RAD0: usize = 9;
    const STPPAR: usize = 5;

    const EPSFAC: f64 = 50.0;
    const KAPPA: f64 = 2.0;
    const P001: f64 = 1.0e-3;

    let big = dr7mdc(6);
    let dgxfac = EPSFAC * dr7mdc(3);

    // 0-based indices into w:
    let dggdmx = p; // P + 1
    let emax = dggdmx + 1;
    let emin = emax + 1;
    let lk0 = emin + 1;
    let phipin = lk0 + 1;
    let uk0 = phipin + 1;
    let dstsav = uk0 + 1;
    let diag = dstsav + 1; // DIAG0 + 1 (0-based)
    let q = diag + p; // Q0 + 1 (0-based)
    let x_off = q + p; // X (0-based)

    let rad = v[RADIUS - 1];
    let radsq = rad * rad;
    let phimax = v[PHMXFC - 1] * rad;
    let phimin = v[PHMNFC - 1] * rad;
    let mut psifac = big;
    let t1_psi = 2.0 * v[EPSLON - 1] / (3.0 * (4.0 * (v[PHMNFC - 1] + 1.0) * (KAPPA + 1.0) + KAPPA + 2.0) * rad);
    if t1_psi < big * rad.min(1.0) {
        psifac = t1_psi / rad;
    }
    let mut oldphi = 0.0;
    let eps = v[EPSLON - 1];
    let mut irc = 0i32;
    let mut restrt = false;
    let mut kalim = *ka + 50;

    let mut alphak = 0.0;
    let mut dst = 0.0;
    let mut gtsta = 0.0;
    let mut lk = 0.0;
    let mut uk = -1.0;
    let mut phi = 0.0;
    let mut kamin = 3i32;

    #[derive(Clone, Copy)]
    enum L {
        L30,
        L50,
        L70,
        L210,
        L240,
        L250,
        L260,
        L270,
        L290,
        L330,
        L340,
        L370,
        L410,
    }

    let mut lbl = if *ka >= 0 {
        L::L290
    } else {
        *ka = 0;
        kalim = 50;
        v[DGNORM - 1] = dv2nrm(p, dig);
        v[NREDUC - 1] = 0.0;
        v[DST0 - 1] = 0.0;
        kamin = if v[DGNORM - 1] == 0.0 { 0 } else { 3 };
        let mut j = 0usize;
        for i in 1..=p {
            j += i;
            w[diag + i - 1] = dihdi[j - 1];
        }
        let mut t1 = 0.0_f64;
        let n_tri = p * (p + 1) / 2;
        for &val in dihdi.iter().take(n_tri) {
            t1 = t1.max(val.abs());
        }
        w[dggdmx] = t1;
        L::L30
    };

    loop {
        match lbl {
            L::L30 => {
                irc = dl7srt(1, p, l, dihdi);
                if irc == 0 {
                    lbl = L::L50;
                } else {
                    let irc_u = irc as usize;
                    let j = irc_u * (irc_u + 1) / 2;
                    let t = l[j - 1];
                    l[j - 1] = 1.0;
                    w[..irc_u].fill(0.0);
                    w[irc_u - 1] = 1.0;
                    dl7itv_inplace(irc_u, w, l);
                    let t1 = dv2nrm(irc_u, w);
                    lk = -t / t1 / t1;
                    v[DST0 - 1] = -lk;
                    lbl = if restrt { L::L210 } else { L::L70 };
                }
            }
            L::L50 => {
                lk = 0.0;
                let t = dl7svn_inplace(p, l, &mut w[q..q + p]);
                if t < 1.0 && v[DGNORM - 1] >= t * t * big {
                    lbl = L::L70;
                } else {
                    dl7ivm(p, &mut w[q..q + p], l, dig);
                    gtsta = dd7tpr(p, &w[q..q + p], &w[q..q + p]);
                    v[NREDUC - 1] = 0.5 * gtsta;
                    dl7itv_inplace(p, &mut w[q..q + p], l);
                    dst = dv2nrm(p, &w[q..q + p]);
                    v[DST0 - 1] = dst;
                    phi = dst - rad;
                    if phi <= phimax {
                        lbl = L::L260;
                    } else if restrt {
                        lbl = L::L210;
                    } else {
                        lbl = L::L70;
                    }
                }
            }
            L::L70 => {
                let mut k = 0usize;
                for i in 1..=p {
                    let mut wi = 0.0;
                    for j in 1..i {
                        k += 1;
                        let t = dihdi[k - 1].abs();
                        wi += t;
                        w[j - 1] += t;
                    }
                    w[i - 1] = wi;
                    k += 1;
                }

                // Smallest eigenvalue underestimate
                let mut k_min = 1usize;
                let mut t1 = w[diag] - w[0];
                for i in 2..=p {
                    let t = w[diag + i - 1] - w[i - 1];
                    if t < t1 {
                        t1 = t;
                        k_min = i;
                    }
                }
                let sk = w[k_min - 1];
                let akk = w[diag + k_min - 1];
                let mut k1 = k_min * (k_min - 1) / 2 + 1;
                let mut inc = 1usize;
                let mut t_e = 0.0;
                for i in 1..=p {
                    if i == k_min {
                        inc = i;
                    } else {
                        let aki = dihdi[k1 - 1].abs();
                        let si = w[i - 1];
                        let mut tt = 0.5 * (akk - w[diag + i - 1] + si - aki);
                        tt += (tt * tt + sk * aki).sqrt();
                        if t_e < tt {
                            t_e = tt;
                        }
                        if i >= k_min {
                            inc = i;
                        }
                    }
                    k1 += inc;
                }
                w[emin] = akk - t_e;
                uk = v[DGNORM - 1] / rad - w[emin];
                if v[DGNORM - 1] == 0.0 {
                    uk = uk + P001 + P001 * uk;
                }
                if uk <= 0.0 {
                    uk = P001;
                }

                // Largest eigenvalue overestimate
                let mut k_max = 1usize;
                let mut t1_max = w[diag] + w[0];
                for i in 2..=p {
                    let t = w[diag + i - 1] + w[i - 1];
                    if t > t1_max {
                        t1_max = t;
                        k_max = i;
                    }
                }
                let sk2 = w[k_max - 1];
                let akk2 = w[diag + k_max - 1];
                let mut k1_2 = k_max * (k_max - 1) / 2 + 1;
                let mut inc2 = 1usize;
                let mut t_e2 = 0.0;
                for i in 1..=p {
                    if i == k_max {
                        inc2 = i;
                    } else {
                        let aki = dihdi[k1_2 - 1].abs();
                        let si = w[i - 1];
                        let mut tt = 0.5 * (w[diag + i - 1] + si - aki - akk2);
                        tt += (tt * tt + sk2 * aki).sqrt();
                        if t_e2 < tt {
                            t_e2 = tt;
                        }
                        if i >= k_max {
                            inc2 = i;
                        }
                    }
                    k1_2 += inc2;
                }
                w[emax] = akk2 + t_e2;
                lk = lk.max(v[DGNORM - 1] / rad - w[emax]);

                alphak = v[STPPAR - 1].abs() * v[RAD0 - 1] / rad;
                alphak = uk.min(alphak.max(lk));

                if irc == 0 {
                    let (w_lo, w_hi) = w.split_at_mut(q);
                    dl7ivm(p, w_lo, l, &w_hi[..p]);
                    let t = dv2nrm(p, w_lo);
                    w[phipin] = rad / t / t;
                    lk = lk.max(phi * w[phipin]);
                }
                lbl = L::L210;
            }
            L::L210 => {
                *ka += 1;
                if -v[DST0 - 1] >= alphak || alphak < lk || alphak >= uk {
                    alphak = uk * P001.max((lk / uk).sqrt());
                }
                if alphak <= 0.0 {
                    alphak = 0.5 * uk;
                }
                if alphak <= 0.0 {
                    alphak = uk;
                }
                let mut k = 0usize;
                for i in 1..=p {
                    k += i;
                    dihdi[k - 1] = w[diag + i - 1] + alphak;
                }
                irc = dl7srt(1, p, l, dihdi);
                if irc == 0 {
                    lbl = L::L240;
                } else {
                    let irc_u = irc as usize;
                    let j = irc_u * (irc_u + 1) / 2;
                    let t = l[j - 1];
                    l[j - 1] = 1.0;
                    w[..irc_u].fill(0.0);
                    w[irc_u - 1] = 1.0;
                    dl7itv_inplace(irc_u, w, l);
                    let t1 = dv2nrm(irc_u, w);
                    lk = alphak - t / t1 / t1;
                    v[DST0 - 1] = -lk;
                    if uk < lk {
                        uk = lk;
                    }
                    if alphak >= lk {
                        let mut tf = P001 * alphak;
                        if tf <= 0.0 {
                            tf = P001;
                        }
                        lk = alphak + tf;
                        if uk <= lk {
                            uk = lk + tf;
                        }
                    }
                    lbl = L::L210;
                }
            }
            L::L240 => {
                dl7ivm(p, &mut w[q..q + p], l, dig);
                gtsta = dd7tpr(p, &w[q..q + p], &w[q..q + p]);
                dl7itv_inplace(p, &mut w[q..q + p], l);
                dst = dv2nrm(p, &w[q..q + p]);
                phi = dst - rad;
                if (phi <= phimax && phi >= phimin) || phi == oldphi {
                    lbl = L::L270;
                } else {
                    oldphi = phi;
                    lbl = if phi < 0.0 { L::L330 } else { L::L250 };
                }
            }
            L::L250 => {
                if *ka >= kalim {
                    lbl = L::L270;
                } else {
                    if phi < 0.0 {
                        uk = uk.min(alphak);
                    }
                    if kamin == 0 {
                        lbl = L::L210;
                    } else {
                        let (w_lo, w_hi) = w.split_at_mut(q);
                        dl7ivm(p, w_lo, l, &w_hi[..p]);
                        let t1 = dv2nrm(p, w_lo);
                        alphak += (phi / t1) * (dst / t1) * (dst / rad);
                        lk = lk.max(alphak);
                        alphak = lk;
                        lbl = L::L210;
                    }
                }
            }
            L::L260 => {
                alphak = 0.0;
                lbl = L::L270;
            }
            L::L270 => {
                for i in 0..p {
                    step[i] = -w[q + i] / d[i];
                }
                v[GTSTEP - 1] = -gtsta;
                v[PREDUC - 1] = 0.5 * (alphak.abs() * dst * dst + gtsta);
                lbl = L::L410;
            }
            L::L290 => {
                if v[DST0 - 1] > 0.0 && v[DST0 - 1] - rad <= phimax {
                    restrt = true;
                    *ka += 1;
                    let mut k = 0usize;
                    for i in 1..=p {
                        k += i;
                        dihdi[k - 1] = w[diag + i - 1];
                    }
                    uk = -1.0;
                    lbl = L::L30;
                } else {
                    kamin = *ka + 3;
                    if v[DGNORM - 1] == 0.0 {
                        kamin = 0;
                    }
                    if *ka == 0 {
                        lbl = L::L50;
                    } else {
                        dst = w[dstsav];
                        alphak = v[STPPAR - 1].abs();
                        phi = dst - rad;
                        let t = v[DGNORM - 1] / rad;
                        uk = t - w[emin];
                        if v[DGNORM - 1] == 0.0 {
                            uk = uk + P001 + P001 * uk;
                        }
                        if uk <= 0.0 {
                            uk = P001;
                        }
                        if rad <= v[RAD0 - 1] {
                            lk = if alphak > 0.0 { w[lk0] } else { 0.0 };
                            lk = lk.max(t - w[emax]);
                            if v[DST0 - 1] > 0.0 {
                                lk = lk.max((v[DST0 - 1] - rad) * w[phipin]);
                            }
                        } else {
                            if alphak > 0.0 {
                                uk = uk.min(w[uk0]);
                            }
                            lk = 0.0_f64.max(-v[DST0 - 1]).max(t - w[emax]);
                            if v[DST0 - 1] > 0.0 {
                                lk = lk.max((v[DST0 - 1] - rad) * w[phipin]);
                            }
                        }
                        lbl = L::L250;
                    }
                }
            }
            L::L330 => {
                let delta = alphak + 0.0_f64.min(v[DST0 - 1]);
                let twopsi = alphak * dst * dst + gtsta;
                if *ka >= kamin || psifac >= big || delta < psifac * twopsi {
                    lbl = L::L340;
                } else {
                    lbl = L::L370;
                }
            }
            L::L340 => {
                let mut t = {
                    let (w_lo, w_hi) = w.split_at_mut(x_off);
                    dl7svn(p, l, &mut w_hi[..p], &mut w_lo[..p])
                };
                for wi in w.iter_mut().take(p) {
                    *wi *= t;
                }
                dl7itv_inplace(p, w, l);
                let t2 = 1.0 / dv2nrm(p, w);
                for wi in w.iter_mut().take(p) {
                    *wi *= t2;
                }
                t *= t2;

                let sw = dd7tpr(p, &w[q..q + p], &w[..p]);
                let t1 = (rad + dst) * (rad - dst);
                let mut root = (sw * sw + t1).sqrt();
                if sw < 0.0 {
                    root = -root;
                }
                let si = t1 / (sw + root);

                if (t2 * si) * (t2 * si) <= eps * (dst * dst + alphak * radsq) {
                    let twopsi = alphak * dst * dst + gtsta;
                    alphak = -alphak;
                    v[PREDUC - 1] = 0.5 * twopsi;
                    let mut t1_s = 0.0;
                    let t_red = si * (alphak * sw - 0.5 * si * (alphak + t * dd7tpr(p, &w[x_off..], w)));
                    if t_red >= eps * twopsi / 6.0 {
                        v[PREDUC - 1] += t_red;
                        dst = rad;
                        t1_s = -si;
                    }
                    for i in 0..p {
                        w[q + i] = t1_s * w[i] - w[q + i];
                        step[i] = w[q + i] / d[i];
                    }
                    v[GTSTEP - 1] = dd7tpr(p, dig, &w[q..q + p]);
                    lbl = L::L410;
                } else {
                    if v[DST0 - 1] <= 0.0 {
                        v[DST0 - 1] = v[DST0 - 1].min(t2 * t2 - alphak);
                    }
                    lk = lk.max(-v[DST0 - 1]);
                    lbl = L::L370;
                }
            }
            L::L370 => {
                let delta = alphak + 0.0_f64.min(v[DST0 - 1]);
                lbl = if delta > dgxfac * w[dggdmx] { L::L250 } else { L::L270 };
            }
            L::L410 => {
                v[DSTNRM - 1] = dst;
                v[STPPAR - 1] = alphak;
                w[lk0] = lk;
                w[uk0] = uk;
                v[RAD0 - 1] = rad;
                w[dstsav] = dst;
                let mut j = 0usize;
                for i in 1..=p {
                    j += i;
                    dihdi[j - 1] = w[diag + i - 1];
                }
                return;
            }
        }
    }
}

/// Heuristic bounded Newton step via [`dg7qts`] + [`ds7bqn`] (`portsrc.f:DG7QSB`).
// R: portsrc.f:DG7QSB
#[allow(clippy::too_many_arguments)]
pub fn dg7qsb(
    b: &[f64],
    d: &[f64],
    dihdi: &mut [f64],
    g: &[f64],
    ipiv: &mut [i32],
    ipiv1: &mut [i32],
    ipiv2: &mut [i32],
    ka: &mut i32,
    l: &mut [f64],
    lv: usize,
    p: usize,
    p0: &mut usize,
    pc: usize,
    step: &mut [f64],
    td: &mut [f64],
    tg: &mut [f64],
    v: &mut [f64],
    w: &mut [f64],
    x: &mut [f64],
    x0: &[f64],
) {
    const DST0: usize = 3;
    const DSTNRM: usize = 2;
    const GTSTEP: usize = 4;
    const NREDUC: usize = 6;
    const PREDUC: usize = 7;
    const RADIUS: usize = 8;

    let mut p1 = pc;
    let (mut nred, mut ds0) = if *ka >= 0 {
        (v[NREDUC - 1], v[DST0 - 1])
    } else {
        *p0 = 0;
        *ka = -1;
        (0.0, 0.0)
    };
    let mut kinit = if *p0 == p1 { *ka } else { -1 };
    dv7cpy(p, x, x0);
    let mut pred = 0.0;
    let rad = v[RADIUS - 1];
    let mut kb = -1i32;
    v[DSTNRM - 1] = 0.0;

    if p1 == 0 {
        nred = 0.0;
        ds0 = 0.0;
        dv7scp(p, step, 0.0);
    } else {
        dv7cpy(p, td, d);
        dv7ipr(p, ipiv, td);
        dv7vmp(p, tg, g, d, -1);
        dv7ipr(p, ipiv, tg);
        let (step1, step2) = step.split_at_mut(p);
        loop {
            let mut k = kinit;
            kinit = -1;
            v[RADIUS - 1] = rad - v[DSTNRM - 1];
            dg7qts(td, tg, dihdi, &mut k, l, p1, step1, v, w);
            *p0 = p1;
            if *ka < 0 {
                nred = v[NREDUC - 1];
                ds0 = v[DST0 - 1];
            }
            *ka = k;
            v[RADIUS - 1] = rad;
            let p10 = p1;
            let mut ns = 0usize;
            ds7bqn(b, d, step2, ipiv, ipiv1, ipiv2, &mut kb, l, lv, &mut ns, p, &mut p1, step1, td, tg, v, w, x, x0);
            if ns > 0 {
                ds7ipr(p10, ipiv1, dihdi);
            }
            pred += v[PREDUC - 1];
            if ns != 0 {
                *p0 = 0;
            }
            if kb > 0 {
                break;
            }
        }
    }

    v[DST0 - 1] = ds0;
    v[NREDUC - 1] = nred;
    v[PREDUC - 1] = pred;
    v[GTSTEP - 1] = dd7tpr(p, g, step);
}

/// Levenberg-Marquardt trust-region step using More-Hebden (`portsrc.f:DL7MST`).
// R: portsrc.f:DL7MST
#[allow(clippy::too_many_arguments)]
pub fn dl7mst(
    d: &[f64],
    g: &[f64],
    ierr: i32,
    ipivot: &[i32],
    ka: &mut i32,
    p: usize,
    qtr: &[f64],
    r: &[f64],
    step: &mut [f64],
    v: &mut [f64],
    w: &mut [f64],
) {
    const DGNORM: usize = 1;
    const DSTNRM: usize = 2;
    const DST0: usize = 3;
    const EPSLON: usize = 19;
    const GTSTEP: usize = 4;
    const NREDUC: usize = 6;
    const PHMNFC: usize = 20;
    const PHMXFC: usize = 21;
    const PREDUC: usize = 7;
    const RADIUS: usize = 8;
    const RAD0: usize = 9;
    const STPPAR: usize = 5;

    const DFAC: f64 = 256.0;
    const P001: f64 = 1.0e-3;
    const TTOL: f64 = 2.5;

    let big = dr7mdc(6);
    // 0-based indices into w:
    let lk0 = p; // P + 1
    let phipin = lk0 + 1;
    let uk0 = phipin + 1;
    let dstsav = uk0 + 1;
    let rmat0 = dstsav; // 0-based base so rmat0 + k (1-based) = rmat + k - 1
    let rmat = rmat0 + 1;
    let pp1o2 = p * (p + 1) / 2;
    let res0 = pp1o2 + rmat0;
    let res = res0 + 1;

    let rad = v[RADIUS - 1];
    let psifac = if rad > 0.0 { v[EPSLON - 1] / ((8.0 * (v[PHMNFC - 1] + 1.0) + 3.0) * rad * rad) } else { 0.0 };
    let phimax = v[PHMXFC - 1] * rad;
    let phimin = v[PHMNFC - 1] * rad;
    let dtol = 1.0 / DFAC;
    let dfacsq = DFAC * DFAC;
    let mut oldphi = 0.0;
    let mut lk = 0.0;
    let mut uk = 0.0;
    let mut kalim = *ka + 12;
    let mut alphak = 0.0;
    let mut dst = 0.0;
    let mut phi = 0.0;

    #[derive(Clone, Copy)]
    enum L {
        L20,
        L90,
        L110,
        L300,
        L310,
        L320,
        L370,
        L390,
        L410,
        L430,
        L440,
        L450,
    }

    let mut lbl = if *ka == 0 {
        L::L20
    } else if *ka > 0 {
        L::L370
    } else {
        *ka = 0;
        kalim = 12;
        let k = if ierr != 0 { (ierr.unsigned_abs() as usize).saturating_sub(1) } else { p };
        v[NREDUC - 1] = 0.5 * dd7tpr(k, qtr, qtr);
        L::L20
    };

    loop {
        match lbl {
            L::L20 => {
                v[DST0 - 1] = -1.0;
                if ierr != 0 {
                    lbl = L::L90;
                } else {
                    let t = dl7svn(p, r, step, &mut w[res..res + p]);
                    if t < 1.0 && dv2nrm(p, qtr) >= big * t {
                        lbl = L::L90;
                    } else {
                        dl7itv(p, w, r, qtr);
                        for i in 0..p {
                            let j1 = ipivot[i] as usize;
                            step[i] = d[j1 - 1] * w[i];
                        }
                        dst = dv2nrm(p, step);
                        v[DST0 - 1] = dst;
                        phi = dst - rad;
                        if phi <= phimax {
                            lbl = L::L410;
                        } else if *ka > 0 {
                            lbl = L::L110;
                        } else {
                            for i in 0..p {
                                let j1 = ipivot[i] as usize;
                                step[i] = d[j1 - 1] * (step[i] / dst);
                            }
                            dl7ivm_inplace(p, step, r);
                            let t2 = 1.0 / dv2nrm(p, step);
                            w[phipin] = (t2 / rad) * t2;
                            lk = phi * w[phipin];
                            lbl = L::L90;
                        }
                    }
                }
            }
            L::L90 => {
                for i in 0..p {
                    w[i] = g[i] / d[i];
                }
                v[DGNORM - 1] = dv2nrm(p, w);
                uk = v[DGNORM - 1] / rad;
                if uk <= 0.0 {
                    lbl = L::L390;
                } else {
                    alphak = v[STPPAR - 1].abs() * v[RAD0 - 1] / rad;
                    alphak = uk.min(alphak.max(lk));
                    lbl = L::L110;
                }
            }
            L::L110 => {
                *ka += 1;
                dv7cpy(pp1o2, &mut w[rmat..], r);
                dv7cpy(p, &mut w[res..], qtr);
                if alphak <= 0.0 || alphak < lk || alphak >= uk {
                    alphak = uk * P001.max((lk / uk).sqrt());
                }
                if alphak <= 0.0 {
                    alphak = 0.5 * uk;
                }
                let sqrtak = alphak.sqrt();
                w[..p].fill(1.0);

                // Fast Givens QR update for adding sqrt(alphak) * D
                for i in 1..=p {
                    let mut l_idx = i * (i + 1) / 2 + rmat0; // 0-based index into w
                    let wl = w[l_idx];
                    let mut d2 = 1.0;
                    let d1 = w[i - 1];
                    let j1_p = ipivot[i - 1] as usize;
                    let adi = sqrtak * d[j1_p - 1];

                    let mut use_150 = adi >= wl.abs();
                    loop {
                        if !use_150 {
                            let a = adi / wl;
                            let b_g = d2 * a / d1;
                            let t = a * b_g + 1.0;
                            if t > TTOL {
                                use_150 = true;
                                continue;
                            }
                            w[i - 1] = d1 / t;
                            d2 /= t;
                            w[l_idx] = t * wl;
                            let neg_a = -a;
                            for j1 in i..=p {
                                l_idx += j1;
                                step[j1 - 1] = neg_a * w[l_idx];
                            }
                            break;
                        } else {
                            let b_g = wl / adi;
                            let a = d1 * b_g / d2;
                            let t = a * b_g + 1.0;
                            if t > TTOL {
                                use_150 = false;
                                continue;
                            }
                            w[i - 1] = d2 / t;
                            d2 = d1 / t;
                            w[l_idx] = t * adi;
                            for j1 in i..=p {
                                l_idx += j1;
                                let wlv = w[l_idx];
                                step[j1 - 1] = -wlv;
                                w[l_idx] = a * wlv;
                            }
                            break;
                        }
                    }

                    if i == p {
                        break;
                    }
                    for i1 in (i + 1)..=p {
                        let si = step[i1 - 2];
                        if si == 0.0 {
                            continue;
                        }
                        let mut l_i1 = i1 * (i1 + 1) / 2 + rmat0;
                        let mut wl_i1 = w[l_i1];
                        let mut d1_i1 = w[i1 - 1];
                        if d1_i1 < dtol {
                            d1_i1 *= dfacsq;
                            wl_i1 /= DFAC;
                            let mut k_idx = l_i1;
                            for j1 in i1..=p {
                                k_idx += j1;
                                w[k_idx] /= DFAC;
                            }
                        }
                        let mut use_220 = si.abs() > wl_i1.abs();
                        loop {
                            if !use_220 {
                                let a = si / wl_i1;
                                let b_g = d2 * a / d1_i1;
                                let t = a * b_g + 1.0;
                                if t > TTOL {
                                    use_220 = true;
                                    continue;
                                }
                                w[l_i1] = t * wl_i1;
                                w[i1 - 1] = d1_i1 / t;
                                d2 /= t;
                                for j1 in i1..=p {
                                    l_i1 += j1;
                                    let wlv = w[l_i1];
                                    let sj = step[j1 - 1];
                                    w[l_i1] = wlv + b_g * sj;
                                    step[j1 - 1] = sj - a * wlv;
                                }
                                break;
                            } else {
                                let b_g = wl_i1 / si;
                                let a = d1_i1 * b_g / d2;
                                let t = a * b_g + 1.0;
                                if t > TTOL {
                                    use_220 = false;
                                    continue;
                                }
                                w[i1 - 1] = d2 / t;
                                d2 = d1_i1 / t;
                                w[l_i1] = t * si;
                                for j1 in i1..=p {
                                    l_i1 += j1;
                                    let wlv = w[l_i1];
                                    let sj = step[j1 - 1];
                                    w[l_i1] = a * wlv + sj;
                                    step[j1 - 1] = b_g * sj - wlv;
                                }
                                break;
                            }
                        }
                        if d2 < dtol {
                            d2 *= dfacsq;
                            for k_idx in i1..=p {
                                step[k_idx - 1] /= DFAC;
                            }
                        }
                    }
                }

                // Compute step
                {
                    let (w_lo, w_hi) = w.split_at_mut(res);
                    dl7itv_inplace(p, &mut w_hi[..p], &w_lo[rmat..]);
                }
                for i in 0..p {
                    let j1 = ipivot[i] as usize;
                    let t = w[res + i];
                    step[j1 - 1] = -t;
                    w[res + i] = t * d[j1 - 1];
                }
                dst = dv2nrm(p, &w[res..res + p]);
                phi = dst - rad;
                if (phi <= phimax && phi >= phimin) || oldphi == phi {
                    lbl = L::L430;
                } else {
                    oldphi = phi;
                    if phi > 0.0 {
                        lbl = L::L310;
                    } else if *ka >= kalim {
                        lbl = L::L430;
                    } else {
                        let twopsi = alphak * dst * dst - dd7tpr(p, step, g);
                        if alphak < twopsi * psifac {
                            v[STPPAR - 1] = -alphak;
                            lbl = L::L440;
                        } else {
                            lbl = L::L310;
                        }
                    }
                }
            }
            L::L300 => {
                if phi < 0.0 {
                    uk = uk.min(alphak);
                }
                lbl = L::L320;
            }
            L::L310 => {
                if phi < 0.0 {
                    uk = alphak;
                }
                lbl = L::L320;
            }
            L::L320 => {
                for i in 0..p {
                    let j1 = ipivot[i] as usize;
                    step[i] = d[j1 - 1] * (w[res + i] / dst);
                }
                dl7ivm_inplace(p, step, &w[rmat..]);
                for i in 0..p {
                    step[i] /= w[i].sqrt();
                }
                let t = 1.0 / dv2nrm(p, step);
                alphak += t * phi * t / rad;
                lk = lk.max(alphak);
                alphak = lk;
                lbl = L::L110;
            }
            L::L370 => {
                lk = w[lk0];
                uk = w[uk0];
                if v[DST0 - 1] > 0.0 && v[DST0 - 1] - rad <= phimax {
                    lbl = L::L20;
                } else {
                    alphak = v[STPPAR - 1].abs();
                    dst = w[dstsav];
                    phi = dst - rad;
                    let t = v[DGNORM - 1] / rad;
                    if rad <= v[RAD0 - 1] {
                        uk = t;
                        if alphak <= 0.0 {
                            lk = 0.0;
                        }
                        if v[DST0 - 1] > 0.0 {
                            lk = lk.max((v[DST0 - 1] - rad) * w[phipin]);
                        }
                    } else {
                        if alphak <= 0.0 || uk > t {
                            uk = t;
                        }
                        lk = 0.0;
                        if v[DST0 - 1] > 0.0 {
                            lk = lk.max((v[DST0 - 1] - rad) * w[phipin]);
                        }
                    }
                    lbl = L::L300;
                }
            }
            L::L390 => {
                v[STPPAR - 1] = 0.0;
                dst = 0.0;
                lk = 0.0;
                uk = 0.0;
                v[GTSTEP - 1] = 0.0;
                v[PREDUC - 1] = 0.0;
                step[..p].fill(0.0);
                lbl = L::L450;
            }
            L::L410 => {
                alphak = 0.0;
                for i in 0..p {
                    let j1 = ipivot[i] as usize;
                    step[j1 - 1] = -w[i];
                }
                lbl = L::L430;
            }
            L::L430 => {
                v[STPPAR - 1] = alphak;
                lbl = L::L440;
            }
            L::L440 => {
                v[GTSTEP - 1] = dd7tpr(p, step, g).min(0.0);
                v[PREDUC - 1] = 0.5 * (alphak * dst * dst - v[GTSTEP - 1]);
                lbl = L::L450;
            }
            L::L450 => {
                v[DSTNRM - 1] = dst;
                w[dstsav] = dst;
                w[lk0] = lk;
                w[uk0] = uk;
                v[RAD0 - 1] = rad;
                return;
            }
        }
    }
}

/// Heuristic bounded Levenberg-Marquardt step (`portsrc.f:DL7MSB`).
// R: portsrc.f:DL7MSB
#[allow(clippy::too_many_arguments)]
pub fn dl7msb(
    b: &[f64],
    d: &[f64],
    g: &[f64],
    ierr: i32,
    ipiv: &mut [i32],
    ipiv1: &mut [i32],
    ipiv2: &mut [i32],
    ka: &mut i32,
    lmat: &mut [f64],
    lv: usize,
    p: usize,
    p0: &mut usize,
    pc: usize,
    qtr: &mut [f64],
    rmat: &mut [f64],
    step: &mut [f64],
    td: &mut [f64],
    tg: &mut [f64],
    v: &mut [f64],
    w: &mut [f64],
    wlm: &mut [f64],
    x: &mut [f64],
    x0: &[f64],
) {
    const DST0: usize = 3;
    const DSTNRM: usize = 2;
    const GTSTEP: usize = 4;
    const NREDUC: usize = 6;
    const PREDUC: usize = 7;
    const RADIUS: usize = 8;

    let mut p1 = pc;
    let (mut nred, mut ds0) = if *ka >= 0 {
        (v[NREDUC - 1], v[DST0 - 1])
    } else {
        *p0 = 0;
        *ka = -1;
        (0.0, 0.0)
    };
    let mut kinit = if *p0 == p1 { *ka } else { -1 };
    dv7cpy(p, x, x0);
    dv7cpy(p, td, d);
    // step has 3 columns of length p: step1, step2, step3
    let (step1, step_rest) = step.split_at_mut(p);
    let (step2, step3) = step_rest.split_at_mut(p);
    dv7cpy(p, step3, qtr);
    dv7ipr(p, ipiv, td);
    let mut pred = 0.0;
    let rad = v[RADIUS - 1];
    let mut kb = -1i32;
    v[DSTNRM - 1] = 0.0;

    if p1 == 0 {
        nred = 0.0;
        ds0 = 0.0;
        dv7scp(p, step1, 0.0);
    } else {
        dv7vmp(p, tg, g, d, -1);
        dv7ipr(p, ipiv, tg);
        let p10 = p1;
        loop {
            let mut k = kinit;
            kinit = -1;
            v[RADIUS - 1] = rad - v[DSTNRM - 1];
            dv7vmp_inplace_y(p1, tg, td, 1);
            for i in 0..p1 {
                ipiv1[i] = (i + 1) as i32;
            }
            let k0 = k.max(0);
            dl7mst(td, tg, ierr, ipiv1, &mut k, p1, step3, rmat, step1, v, wlm);
            dv7vmp_inplace_y(p1, tg, td, -1);
            *p0 = p1;
            if *ka < 0 {
                nred = v[NREDUC - 1];
                ds0 = v[DST0 - 1];
            }
            *ka = k;
            v[RADIUS - 1] = rad;
            let l_off = p1 + 4; // 0-based for L = P1 + 5
            if k <= k0 {
                dd7mlp(p1, lmat, td, rmat, -1);
            } else {
                dd7mlp(p1, lmat, td, &wlm[l_off..], -1);
            }
            let mut ns = 0usize;
            ds7bqn(b, d, step2, ipiv, ipiv1, ipiv2, &mut kb, lmat, lv, &mut ns, p, &mut p1, step1, td, tg, v, w, x, x0);
            pred += v[PREDUC - 1];
            if ns != 0 {
                *p0 = 0;
                let p11 = p1 + 1;
                let l_sum = p10 + p11;
                for kk in p11..=p10 {
                    let j = l_sum - kk;
                    let i = ipiv2[j - 1] as usize;
                    if i < j {
                        dq7rsh(i, j, true, qtr, rmat, w);
                    }
                }
            }
            if kb > 0 {
                break;
            }
            dv7vmp(p10, w, step2, td, -1);
            dl7tvm_inplace(p10, w, lmat);
            dv2axy(p10, step3, 1.0, w, qtr);
        }
    }

    v[DST0 - 1] = ds0;
    v[NREDUC - 1] = nred;
    v[PREDUC - 1] = pred;
    v[GTSTEP - 1] = dd7tpr(p, g, step1);
}
