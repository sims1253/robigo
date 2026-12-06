//! PORT nonlinear least-squares (NL2SOL v2.3) drivers: `dg7lit`, `dg7itb`, `drn2g`, `drn2gb`,
//! and `nlsb_iterate`.
//!
//! Ported from GNU R 4.6.2 `src/library/stats/src/portsrc.f` and `port.c`.

use super::assess::{da7sst, dc7vfn, dd7upd, df7dhb, df7hes, dn2lrd};
use super::linalg::{
    dl7sqr, dl7srt, dl7svn_inplace, dl7svx_inplace, dl7tvm, dl7tvm_inplace, dl7vml, dl7vml_inplace, dq7apl, dq7rad,
    dq7rsh, dr7tvm, ds7dmp_inplace, ds7ipr, ds7lup, ds7lvm,
};
use super::trust::{dg7qsb, dg7qts, dl7msb, dl7mst};
use super::util::{
    PortCallbacks, dd7tpr, divset, dparck, dr7mdc, drldst, dv2axy, dv2axy_inplace_y, dv2nrm, dv7cpy, dv7ipr, dv7scp,
    dv7vmp, i7copy, i7pnvr, i7shft,
};

/// Carry out NL2SOL-like iterations for generalized linear regression problems.
// R: portsrc.f:DG7LIT
#[allow(clippy::too_many_arguments)]
pub fn dg7lit<Cb: PortCallbacks>(
    d: &[f64],
    g: &mut [f64],
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    p: usize,
    ps: usize,
    v: &mut [f64],
    x: &mut [f64],
    y: &mut [f64],
    cb: &mut Cb,
) {
    const CNVCOD: usize = 55;
    const COSMIN: usize = 47;
    const COVMAT: usize = 26;
    const COVREQ: usize = 15;
    const DGNORM: usize = 1;
    const DIG: usize = 37;
    const DSTNRM: usize = 2;
    const F: usize = 10;
    const FDH: usize = 74;
    const FDIF: usize = 11;
    const FUZZ: usize = 45;
    const F0: usize = 13;
    const GTSTEP: usize = 4;
    const H: usize = 56;
    const HC: usize = 71;
    const IERR: usize = 75;
    const INCFAC: usize = 23;
    const INITS: usize = 25;
    const IPIVOT: usize = 76;
    const IRC: usize = 29;
    const KAGQT: usize = 33;
    const KALM: usize = 34;
    const LMAT: usize = 42;
    const LMAX0: usize = 35;
    const LMAXS: usize = 36;
    const MODE: usize = 35;
    const MODEL: usize = 5;
    const MXFCAL: usize = 17;
    const MXITER: usize = 18;
    const NEXTV: usize = 47;
    const NFCALL: usize = 6;
    const NFGCAL: usize = 7;
    const NFCOV: usize = 52;
    const NGCOV: usize = 53;
    const NGCALL: usize = 30;
    const NITER: usize = 31;
    const NVSAVE: usize = 9;
    const PHMXFC: usize = 21;
    const PREDUC: usize = 7;
    const QTR: usize = 77;
    const RADFAC: usize = 16;
    const RADINC: usize = 8;
    const RADIUS: usize = 8;
    const RAD0: usize = 9;
    const RCOND: usize = 53;
    const RDREQ: usize = 57;
    const REGD: usize = 67;
    const RELDX: usize = 17;
    const RESTOR: usize = 9;
    const RMAT: usize = 78;
    const S: usize = 62;
    const SIZE: usize = 55;
    const STEP: usize = 40;
    const STGLIM: usize = 11;
    const STLSTG: usize = 41;
    const STPPAR: usize = 5;
    const SUSED: usize = 64;
    const SWITCH: usize = 12;
    const TOOBIG: usize = 2;
    const TUNER4: usize = 29;
    const TUNER5: usize = 30;
    const VNEED: usize = 4;
    const VSAVE: usize = 60;
    const W: usize = 65;
    const WSCALE: usize = 56;
    const XIRC: usize = 13;
    const X0: usize = 43;

    let mut stpmod = 0i32;
    let mut rstrst = 0i32;
    let mut h1_saved = 0usize;

    let mut label = match iv[0] {
        1 => 40,
        2 => 50,
        i => {
            if i == 12 || i == 13 {
                iv[VNEED - 1] += (p * (3 * p + 19) / 2 + 7) as i32;
            }
            dparck(1, d, iv, liv, lv, p, v);
            let k = iv[0] - 2;
            if k > 12 {
                return;
            }
            match k {
                1..=6 => 290,
                7 | 9 => 170,
                8 => 120,
                10 | 11 => 10,
                12 => 20,
                _ => return,
            }
        }
    };

    loop {
        match label {
            // Storage allocation
            10 => {
                let pp1o2 = (p * (p + 1) / 2) as i32;
                iv[S - 1] = iv[LMAT - 1] + pp1o2;
                iv[X0 - 1] = iv[S - 1] + pp1o2;
                iv[STEP - 1] = iv[X0 - 1] + p as i32;
                iv[STLSTG - 1] = iv[STEP - 1] + p as i32;
                iv[DIG - 1] = iv[STLSTG - 1] + p as i32;
                iv[W - 1] = iv[DIG - 1] + p as i32;
                iv[H - 1] = iv[W - 1] + 4 * p as i32 + 7;
                iv[NEXTV - 1] = iv[H - 1] + pp1o2;
                if iv[0] == 13 {
                    iv[0] = 14;
                    return;
                }
                label = 20;
            }
            // Initialization
            20 => {
                iv[NITER - 1] = 0;
                iv[NFCALL - 1] = 1;
                iv[NGCALL - 1] = 1;
                iv[NFGCAL - 1] = 1;
                iv[MODE - 1] = -1;
                iv[STGLIM - 1] = 2;
                iv[TOOBIG - 1] = 0;
                iv[CNVCOD - 1] = 0;
                iv[COVMAT - 1] = 0;
                iv[NFCOV - 1] = 0;
                iv[NGCOV - 1] = 0;
                iv[RADINC - 1] = 0;
                iv[RESTOR - 1] = 0;
                iv[FDH - 1] = 0;
                v[RAD0 - 1] = 0.0;
                v[STPPAR - 1] = 0.0;
                v[RADIUS - 1] = v[LMAX0 - 1] / (1.0 + v[PHMXFC - 1]);

                iv[MODEL - 1] = 1;
                if iv[S - 1] < 0 {
                    return;
                }
                if iv[INITS - 1] > 1 {
                    iv[MODEL - 1] = 2;
                }
                let s1 = iv[S - 1] as usize;
                if iv[INITS - 1] == 0 || iv[INITS - 1] > 2 {
                    dv7scp(p * (p + 1) / 2, &mut v[s1 - 1..], 0.0);
                }
                iv[0] = 1;
                let j = iv[IPIVOT - 1];
                if j <= 0 {
                    return;
                }
                let jj_base = j as usize;
                for i in 1..=p {
                    iv[jj_base + i - 2] = i as i32;
                }
                return;
            }
            // New function value
            40 => {
                if iv[MODE - 1] == 0 {
                    label = 290;
                } else if iv[MODE - 1] > 0 {
                    label = 520;
                } else {
                    iv[0] = if iv[TOOBIG - 1] == 0 { 2 } else { 63 };
                    return;
                }
            }
            // New gradient
            50 => {
                iv[KALM - 1] = -1;
                iv[KAGQT - 1] = -1;
                iv[FDH - 1] = 0;
                if iv[MODE - 1] > 0 {
                    label = 520;
                    continue;
                }
                if iv[TOOBIG - 1] != 0 {
                    iv[0] = 65;
                    return;
                }
                if iv[HC - 1] <= 0 && iv[RMAT - 1] <= 0 {
                    label = 610;
                    continue;
                }
                let dig1 = iv[DIG - 1] as usize;
                for i in 0..p {
                    v[dig1 - 1 + i] = g[i] / d[i];
                }
                v[DGNORM - 1] = dv2nrm(p, &v[dig1 - 1..]);

                if iv[CNVCOD - 1] != 0 {
                    label = 510;
                    continue;
                }
                if iv[MODE - 1] == 0 {
                    label = 440;
                    continue;
                }
                iv[MODE - 1] = 0;
                v[F0 - 1] = v[F - 1];
                if iv[INITS - 1] <= 2 {
                    label = 100;
                    continue;
                }
                iv[XIRC - 1] = iv[COVREQ - 1];
                iv[COVREQ - 1] = if iv[INITS - 1] > 3 { 1 } else { -1 };
                iv[CNVCOD - 1] = 70;
                label = 530;
            }
            // After computing F.D. Hessian for init S
            80 => {
                iv[CNVCOD - 1] = 0;
                iv[MODE - 1] = 0;
                iv[NFCOV - 1] = 0;
                iv[NGCOV - 1] = 0;
                iv[COVREQ - 1] = iv[XIRC - 1];
                let s1 = iv[S - 1] as usize;
                let pp1o2 = ps * (ps + 1) / 2;
                let hc1 = iv[HC - 1];
                let h_buf = v[h1_saved - 1..h1_saved - 1 + pp1o2].to_vec();
                if hc1 > 0 {
                    let hc_buf = v[hc1 as usize - 1..hc1 as usize - 1 + pp1o2].to_vec();
                    dv2axy(pp1o2, &mut v[s1 - 1..], -1.0, &hc_buf, &h_buf);
                } else {
                    let rmat1 = iv[RMAT - 1] as usize;
                    let rmat_buf = v[rmat1 - 1..rmat1 - 1 + pp1o2].to_vec();
                    let mut s_buf = vec![0.0; pp1o2];
                    dl7sqr(ps, &mut s_buf, &rmat_buf);
                    dv2axy(pp1o2, &mut v[s1 - 1..], -1.0, &s_buf, &h_buf);
                }
                label = 100;
            }
            100 => {
                iv[0] = 2;
                label = 110;
            }
            // Main loop
            110 => {
                cb.ditsum(d, g, iv, v, x);
                label = 120;
            }
            120 => {
                let k = iv[NITER - 1];
                if k >= iv[MXITER - 1] {
                    iv[0] = 10;
                    return;
                }
                iv[NITER - 1] = k + 1;
                if k != 0 {
                    let step1 = iv[STEP - 1] as usize;
                    for i in 0..p {
                        v[step1 - 1 + i] *= d[i];
                    }
                    let t = v[RADFAC - 1] * dv2nrm(p, &v[step1 - 1..]);
                    if v[RADFAC - 1] < 1.0 || t > v[RADIUS - 1] {
                        v[RADIUS - 1] = t;
                    }
                }
                label = 150;
            }
            150 => {
                let x01 = iv[X0 - 1] as usize;
                v[F0 - 1] = v[F - 1];
                iv[IRC - 1] = 4;
                iv[H - 1] = -iv[H - 1].abs();
                iv[SUSED - 1] = iv[MODEL - 1];
                dv7cpy(p, &mut v[x01 - 1..], x);
                label = 160;
            }
            160 => {
                if cb.stopx() {
                    iv[0] = 11;
                    label = 190;
                } else {
                    label = 180;
                }
            }
            170 => {
                if v[F - 1] < v[F0 - 1] {
                    v[RADFAC - 1] = 1.0;
                    // Jump to 130 (increment NITER and update radius)
                    let k = iv[NITER - 1];
                    iv[NITER - 1] = k + 1;
                    if k != 0 {
                        let step1 = iv[STEP - 1] as usize;
                        for i in 0..p {
                            v[step1 - 1 + i] *= d[i];
                        }
                        let t = v[RADFAC - 1] * dv2nrm(p, &v[step1 - 1..]);
                        if v[RADFAC - 1] < 1.0 || t > v[RADIUS - 1] {
                            v[RADIUS - 1] = t;
                        }
                    }
                    label = 150;
                } else {
                    label = 180;
                }
            }
            180 => {
                if iv[NFCALL - 1] >= iv[MXFCAL - 1] + iv[NFCOV - 1] {
                    iv[0] = 9;
                    label = 190;
                } else {
                    label = 200;
                }
            }
            190 => {
                if v[F - 1] >= v[F0 - 1] {
                    return;
                }
                iv[CNVCOD - 1] = iv[0];
                label = 430;
            }
            // Compute candidate step
            200 => {
                let step1 = iv[STEP - 1] as usize;
                let w1 = iv[W - 1] as usize;
                let h1 = iv[H - 1];
                let t1 = if iv[MODEL - 1] == 2 { 1.0 } else { 0.0 };
                if iv[MODEL - 1] != 2 && iv[RMAT - 1] > 0 && iv[QTR - 1] > 0 {
                    let rmat1 = iv[RMAT - 1] as usize;
                    let qtr1 = iv[QTR - 1] as usize;
                    let ipiv1 = iv[IPIVOT - 1] as usize;
                    let pp1o2 = p * (p + 1) / 2;
                    let qtr_buf = v[qtr1 - 1..qtr1 - 1 + p].to_vec();
                    let rmat_buf = v[rmat1 - 1..rmat1 - 1 + pp1o2].to_vec();
                    let mut step_buf = v[step1 - 1..step1 - 1 + p].to_vec();
                    let w_len = 4 * p + 7 + pp1o2;
                    let w_end = (w1 - 1 + w_len).min(v.len());
                    let mut w_buf = v[w1 - 1..w_end].to_vec();
                    if w_buf.len() < w_len {
                        w_buf.resize(w_len, 0.0);
                    }
                    let ipiv_buf = iv[ipiv1 - 1..ipiv1 - 1 + p].to_vec();
                    let ierr = iv[IERR - 1];
                    let mut kalm = iv[KALM - 1];
                    dl7mst(d, g, ierr, &ipiv_buf, &mut kalm, p, &qtr_buf, &rmat_buf, &mut step_buf, v, &mut w_buf);
                    iv[KALM - 1] = kalm;
                    v[step1 - 1..step1 - 1 + p].copy_from_slice(&step_buf);
                    let copy_w = w_end - (w1 - 1);
                    v[w1 - 1..w_end].copy_from_slice(&w_buf[..copy_w]);
                    iv[H - 1] = -h1.abs();
                    iv[KAGQT - 1] = -1;
                    label = 260;
                    continue;
                }

                let mut h1_u = h1;
                if h1_u <= 0 {
                    h1_u = -h1_u;
                    iv[H - 1] = h1_u;
                    iv[FDH - 1] = 0;
                    let h1_idx = h1_u as usize;
                    let pp1o2 = p * (p + 1) / 2;
                    let j_idx = if iv[HC - 1] > 0 {
                        iv[HC - 1] as usize
                    } else {
                        let rmat1 = iv[RMAT - 1] as usize;
                        let rmat_buf = v[rmat1 - 1..rmat1 - 1 + pp1o2].to_vec();
                        dl7sqr(p, &mut v[h1_idx - 1..], &rmat_buf);
                        h1_idx
                    };
                    let mut jj = j_idx;
                    let mut hh = h1_idx;
                    let mut s1 = iv[S - 1] as usize;
                    for i in 1..=p {
                        let t = 1.0 / d[i - 1];
                        for k in 1..=i {
                            v[hh - 1] = t * (v[jj - 1] + t1 * v[s1 - 1]) / d[k - 1];
                            jj += 1;
                            hh += 1;
                            s1 += 1;
                        }
                    }
                    iv[KAGQT - 1] = -1;
                }

                // 250: Goldfeld-Quandt-Trotter step
                let h1_idx = iv[H - 1] as usize;
                let dig1 = iv[DIG - 1] as usize;
                let lmat1 = iv[LMAT - 1] as usize;
                let pp1o2 = p * (p + 1) / 2;
                let dig_buf = v[dig1 - 1..dig1 - 1 + p].to_vec();
                let mut h_buf = v[h1_idx - 1..h1_idx - 1 + pp1o2].to_vec();
                let mut l_buf = v[lmat1 - 1..lmat1 - 1 + pp1o2].to_vec();
                let mut step_buf = v[step1 - 1..step1 - 1 + p].to_vec();
                let mut w_buf = v[w1 - 1..w1 - 1 + 4 * p + 7].to_vec();
                let mut kagqt = iv[KAGQT - 1];
                dg7qts(d, &dig_buf, &mut h_buf, &mut kagqt, &mut l_buf, p, &mut step_buf, v, &mut w_buf);
                iv[KAGQT - 1] = kagqt;
                v[h1_idx - 1..h1_idx - 1 + pp1o2].copy_from_slice(&h_buf);
                v[lmat1 - 1..lmat1 - 1 + pp1o2].copy_from_slice(&l_buf);
                v[step1 - 1..step1 - 1 + p].copy_from_slice(&step_buf);
                v[w1 - 1..w1 - 1 + 4 * p + 7].copy_from_slice(&w_buf);
                if iv[KALM - 1] > 0 {
                    iv[KALM - 1] = 0;
                }
                label = 260;
            }
            260 => {
                if iv[IRC - 1] == 6 {
                    if iv[RESTOR - 1] != 2 {
                        label = 290;
                    } else {
                        rstrst = 2;
                        label = 300;
                    }
                    continue;
                }
                // 270
                iv[TOOBIG - 1] = 0;
                if v[DSTNRM - 1] <= 0.0 {
                    label = 290;
                    continue;
                }
                if iv[IRC - 1] == 5 && v[RADFAC - 1] > 1.0 && v[PREDUC - 1] <= 1.2 * v[FDIF - 1] {
                    let step1 = iv[STEP - 1] as usize;
                    let x01 = iv[X0 - 1] as usize;
                    let x0_buf = v[x01 - 1..x01 - 1 + p].to_vec();
                    dv2axy(p, &mut v[step1 - 1..], -1.0, &x0_buf, x);
                    if iv[RESTOR - 1] != 2 {
                        label = 290;
                    } else {
                        rstrst = 0;
                        label = 300;
                    }
                    continue;
                }
                // 280: compute F(X0 + STEP)
                let x01 = iv[X0 - 1] as usize;
                let step1 = iv[STEP - 1] as usize;
                dv2axy(p, x, 1.0, &v[step1 - 1..], &v[x01 - 1..]);
                iv[NFCALL - 1] += 1;
                iv[0] = 1;
                return;
            }
            // Assess candidate step
            290 => {
                rstrst = 3;
                label = 300;
            }
            300 => {
                let x01 = iv[X0 - 1] as usize;
                v[RELDX - 1] = drldst(p, d, x, &v[x01 - 1..]);
                da7sst(iv, liv, lv, v);
                let step1 = iv[STEP - 1] as usize;
                let lstgst = iv[STLSTG - 1] as usize;
                match iv[RESTOR - 1] + 1 {
                    2 => dv7cpy(p, x, &v[x01 - 1..]),
                    3 => {
                        let s_buf = v[step1 - 1..step1 - 1 + p].to_vec();
                        dv7cpy(p, &mut v[lstgst - 1..], &s_buf);
                    }
                    4 => {
                        let l_buf = v[lstgst - 1..lstgst - 1 + p].to_vec();
                        dv7cpy(p, &mut v[step1 - 1..], &l_buf);
                        dv2axy(p, x, 1.0, &v[step1 - 1..], &v[x01 - 1..]);
                        v[RELDX - 1] = drldst(p, d, x, &v[x01 - 1..]);
                        iv[RESTOR - 1] = rstrst;
                    }
                    _ => {}
                }
                // 340
                if iv[SWITCH - 1] != 0 {
                    iv[H - 1] = -iv[H - 1].abs();
                    iv[SUSED - 1] += 2;
                    let l = iv[VSAVE - 1] as usize;
                    let vs_buf = v[l - 1..l - 1 + NVSAVE].to_vec();
                    dv7cpy(NVSAVE, v, &vs_buf);
                }
                let l = iv[IRC - 1] - 4;
                stpmod = iv[MODEL - 1];
                if l > 0 {
                    match l {
                        1 => {
                            label = 370;
                            continue;
                        }
                        2 => {
                            label = 380;
                            continue;
                        }
                        3..=8 => {
                            label = 390;
                            continue;
                        }
                        9 => {
                            label = 500;
                            continue;
                        }
                        10 => {
                            label = 440;
                            continue;
                        }
                        _ => {}
                    }
                }
                // Decide whether to change models
                let e = v[PREDUC - 1] - v[FDIF - 1];
                let s1 = iv[S - 1] as usize;
                ds7lvm(ps, y, &v[s1 - 1..], &v[step1 - 1..]);
                let mut sttsst = 0.5 * dd7tpr(ps, &v[step1 - 1..], y);
                if iv[MODEL - 1] == 1 {
                    sttsst = -sttsst;
                }
                if (e + sttsst).abs() * v[FUZZ - 1] >= e.abs() {
                    if -3 < l {
                        label = 400;
                    } else {
                        label = 370;
                    }
                } else {
                    iv[MODEL - 1] = 3 - iv[MODEL - 1];
                    if -2 < l {
                        label = 400;
                    } else {
                        iv[H - 1] = -iv[H - 1].abs();
                        iv[SUSED - 1] += 2;
                        let vs = iv[VSAVE - 1] as usize;
                        let v_head = v[..NVSAVE].to_vec();
                        dv7cpy(NVSAVE, &mut v[vs - 1..], &v_head);
                        label = 160;
                    }
                }
            }
            370 => {
                v[RADIUS - 1] = v[RADFAC - 1] * v[DSTNRM - 1];
                label = 160;
            }
            380 => {
                v[RADIUS - 1] = v[LMAXS - 1];
                label = 200;
            }
            390 => {
                let l = iv[IRC - 1] - 4;
                iv[CNVCOD - 1] = l;
                if v[F - 1] >= v[F0 - 1] || iv[XIRC - 1] == 14 {
                    label = 510;
                } else {
                    iv[XIRC - 1] = 14;
                    label = 400;
                }
            }
            // Process acceptable step
            400 => {
                iv[COVMAT - 1] = 0;
                iv[REGD - 1] = 0;
                if iv[IRC - 1] == 3 {
                    let step1 = iv[STEP - 1] as usize;
                    let temp1 = iv[STLSTG - 1] as usize;
                    let temp2 = iv[W - 1] as usize;
                    let step_buf = v[step1 - 1..step1 - 1 + p].to_vec();
                    let hc1 = iv[HC - 1];
                    let mut t1_buf = vec![0.0; p];
                    if hc1 > 0 {
                        ds7lvm(p, &mut t1_buf, &v[hc1 as usize - 1..], &step_buf);
                    } else {
                        let rmat1 = iv[RMAT - 1] as usize;
                        let rmat_buf = v[rmat1 - 1..rmat1 - 1 + p * (p + 1) / 2].to_vec();
                        dl7tvm(p, &mut t1_buf, &rmat_buf, &step_buf);
                        dl7vml_inplace(p, &mut t1_buf, &rmat_buf);
                    }
                    if stpmod != 1 {
                        let s1 = iv[S - 1] as usize;
                        let mut t2_buf = vec![0.0; ps];
                        ds7lvm(ps, &mut t2_buf, &v[s1 - 1..], &step_buf);
                        v[temp2 - 1..temp2 - 1 + ps].copy_from_slice(&t2_buf);
                        dv2axy_inplace_y(ps, 1.0, &t2_buf, &mut t1_buf);
                    }
                    v[temp1 - 1..temp1 - 1 + p].copy_from_slice(&t1_buf);
                }
                label = 430;
            }
            430 => {
                iv[NGCALL - 1] += 1;
                let g01 = iv[W - 1] as usize;
                dv7cpy(p, &mut v[g01 - 1..], g);
                iv[0] = 2;
                iv[TOOBIG - 1] = 0;
                return;
            }
            440 => {
                let g01 = iv[W - 1] as usize;
                let g0_old = v[g01 - 1..g01 - 1 + p].to_vec();
                dv2axy(p, &mut v[g01 - 1..], -1.0, &g0_old, g);
                let step1 = iv[STEP - 1] as usize;
                let temp1 = iv[STLSTG - 1] as usize;
                let temp2 = iv[W - 1] as usize;
                if iv[IRC - 1] == 3 {
                    for i in 0..p {
                        v[temp1 - 1 + i] = (v[temp1 - 1 + i] - v[g01 - 1 + i]) / d[i];
                    }
                    if dv2nrm(p, &v[temp1 - 1..]) <= v[DGNORM - 1] * v[TUNER4 - 1]
                        || dd7tpr(p, g, &v[step1 - 1..]) < v[GTSTEP - 1] * v[TUNER5 - 1]
                    {
                        v[RADFAC - 1] = v[INCFAC - 1];
                    }
                }
                // 470: compute Y needed for updating S
                let y_old = y[..ps].to_vec();
                dv2axy(ps, y, -1.0, &y_old, g);
                let s1 = iv[S - 1] as usize;
                let step_buf = v[step1 - 1..step1 - 1 + p].to_vec();
                let mut t1_buf = vec![0.0; ps];
                ds7lvm(ps, &mut t1_buf, &v[s1 - 1..], &step_buf);
                v[temp1 - 1..temp1 - 1 + ps].copy_from_slice(&t1_buf);

                let t1 = dd7tpr(ps, &step_buf, &t1_buf).abs();
                let t = dd7tpr(ps, &step_buf, y).abs();
                v[SIZE - 1] = if t < t1 { t / t1 } else { 1.0 };

                let hc1 = iv[HC - 1];
                let mut g0_buf = vec![0.0; ps];
                if hc1 > 0 {
                    ds7lvm(ps, &mut g0_buf, &v[hc1 as usize - 1..], &step_buf);
                } else {
                    let rmat1 = iv[RMAT - 1] as usize;
                    let rmat_buf = v[rmat1 - 1..rmat1 - 1 + p * (p + 1) / 2].to_vec();
                    dl7tvm(ps, &mut g0_buf, &rmat_buf, &step_buf);
                    dl7vml_inplace(ps, &mut g0_buf, &rmat_buf);
                }
                dv2axy_inplace_y(ps, 1.0, y, &mut g0_buf);
                v[g01 - 1..g01 - 1 + ps].copy_from_slice(&g0_buf);

                // Update S
                let pp1o2 = ps * (ps + 1) / 2;
                let mut s_buf = v[s1 - 1..s1 - 1 + pp1o2].to_vec();
                let mut t2_buf = v[temp2 - 1..temp2 - 1 + ps].to_vec();
                let mut wscale = v[WSCALE - 1];
                let cosmin = v[COSMIN - 1];
                let size_val = v[SIZE - 1];
                ds7lup(&mut s_buf, cosmin, ps, size_val, &step_buf, &mut t1_buf, &mut t2_buf, &g0_buf, &mut wscale, y);
                v[s1 - 1..s1 - 1 + pp1o2].copy_from_slice(&s_buf);
                v[temp1 - 1..temp1 - 1 + ps].copy_from_slice(&t1_buf);
                v[temp2 - 1..temp2 - 1 + ps].copy_from_slice(&t2_buf);
                v[WSCALE - 1] = wscale;
                iv[0] = 2;
                label = 110;
            }
            500 => {
                iv[0] = 64;
                return;
            }
            510 => {
                if iv[RDREQ - 1] == 0
                    || iv[FDH - 1] != 0
                    || iv[CNVCOD - 1] >= 7
                    || iv[REGD - 1] > 0
                    || iv[COVMAT - 1] > 0
                {
                    label = 600;
                } else if iv[COVREQ - 1].abs() >= 3 {
                    label = 560;
                } else {
                    if iv[RESTOR - 1] == 0 {
                        iv[RESTOR - 1] = 2;
                    }
                    label = 530;
                }
            }
            520 => {
                iv[RESTOR - 1] = 0;
                label = 530;
            }
            530 => {
                let mut irt = 0i32;
                df7hes(d, g, &mut irt, iv, liv, lv, p, v, x);
                match irt {
                    1 => {
                        iv[NFCOV - 1] += 1;
                        iv[NFCALL - 1] += 1;
                        iv[0] = 1;
                        return;
                    }
                    2 => {
                        iv[NGCOV - 1] += 1;
                        iv[NGCALL - 1] += 1;
                        iv[NFGCAL - 1] = iv[NFCALL - 1] + iv[NGCOV - 1];
                        iv[0] = 2;
                        return;
                    }
                    3 => {
                        label = 580;
                    }
                    _ => return,
                }
            }
            560 => {
                let h1 = iv[H - 1].unsigned_abs() as usize;
                h1_saved = h1;
                iv[H - 1] = -(h1 as i32);
                let pp1o2 = p * (p + 1) / 2;
                let rmat1 = iv[RMAT - 1];
                if rmat1 > 0 {
                    let lmat1 = iv[LMAT - 1] as usize;
                    let r_buf = v[rmat1 as usize - 1..rmat1 as usize - 1 + pp1o2].to_vec();
                    dv7cpy(pp1o2, &mut v[lmat1 - 1..], &r_buf);
                    v[RCOND - 1] = 0.0;
                    label = 590;
                } else {
                    let hc1 = iv[HC - 1] as usize;
                    iv[FDH - 1] = h1 as i32;
                    let hc_buf = v[hc1 - 1..hc1 - 1 + pp1o2].to_vec();
                    dv7cpy(pp1o2, &mut v[h1 - 1..], &hc_buf);
                    label = 580;
                }
            }
            580 => {
                let lmat1 = iv[LMAT - 1] as usize;
                let h1 = iv[FDH - 1];
                if h1 <= 0 {
                    label = 600;
                    continue;
                }
                h1_saved = h1 as usize;
                if iv[CNVCOD - 1] == 70 {
                    label = 80;
                    continue;
                }
                let pp1o2 = p * (p + 1) / 2;
                let h_buf = v[h1_saved - 1..h1_saved - 1 + pp1o2].to_vec();
                let i_err = dl7srt(1, p, &mut v[lmat1 - 1..], &h_buf);
                iv[FDH - 1] = -1;
                v[RCOND - 1] = 0.0;
                if i_err != 0 {
                    label = 600;
                } else {
                    label = 590;
                }
            }
            590 => {
                iv[FDH - 1] = -1;
                let lmat1 = iv[LMAT - 1] as usize;
                let step1 = iv[STEP - 1] as usize;
                let pp1o2 = p * (p + 1) / 2;
                let l_buf = v[lmat1 - 1..lmat1 - 1 + pp1o2].to_vec();
                let mut step_buf = v[step1 - 1..step1 - 1 + p].to_vec();
                let mut t = dl7svn_inplace(p, &l_buf, &mut step_buf);
                v[step1 - 1..step1 - 1 + p].copy_from_slice(&step_buf);
                if t <= 0.0 {
                    label = 600;
                    continue;
                }
                t /= dl7svx_inplace(p, &l_buf, &mut step_buf);
                v[step1 - 1..step1 - 1 + p].copy_from_slice(&step_buf);
                if t > dr7mdc(4) {
                    iv[FDH - 1] = h1_saved as i32;
                }
                v[RCOND - 1] = t;
                label = 600;
            }
            600 => {
                iv[MODE - 1] = 0;
                iv[0] = iv[CNVCOD - 1];
                iv[CNVCOD - 1] = 0;
                return;
            }
            610 => {
                iv[0] = 1400;
                return;
            }
            _ => unreachable!(),
        }
    }
}

/// Carry out NL2SOL-like iterations with simple bounds on parameters.
// R: portsrc.f:DG7ITB
#[allow(clippy::too_many_arguments)]
pub fn dg7itb<Cb: PortCallbacks>(
    b: &[f64],
    d: &[f64],
    g: &mut [f64],
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    p: usize,
    ps: usize,
    v: &mut [f64],
    x: &mut [f64],
    y: &mut [f64],
    cb: &mut Cb,
) {
    const CNVCOD: usize = 55;
    const COSMIN: usize = 47;
    const COVMAT: usize = 26;
    const COVREQ: usize = 15;
    const DGNORM: usize = 1;
    const DIG: usize = 37;
    const DSTNRM: usize = 2;
    const F: usize = 10;
    const FDH: usize = 74;
    const FDIF: usize = 11;
    const FUZZ: usize = 45;
    const F0: usize = 13;
    const GTSTEP: usize = 4;
    const H: usize = 56;
    const HC: usize = 71;
    const IERR: usize = 75;
    const INCFAC: usize = 23;
    const INITS: usize = 25;
    const IPIVOT: usize = 76;
    const IRC: usize = 29;
    const IVNEED: usize = 3;
    const KAGQT: usize = 33;
    const KALM: usize = 34;
    const LMAT: usize = 42;
    const LMAX0: usize = 35;
    const LMAXS: usize = 36;
    const MODE: usize = 35;
    const MODEL: usize = 5;
    const MXFCAL: usize = 17;
    const MXITER: usize = 18;
    const NEXTIV: usize = 46;
    const NEXTV: usize = 47;
    const NFCALL: usize = 6;
    const NFGCAL: usize = 7;
    const NFCOV: usize = 52;
    const NGCOV: usize = 53;
    const NGCALL: usize = 30;
    const NITER: usize = 31;
    const NVSAVE: usize = 9;
    const P0: usize = 48;
    const PC: usize = 41;
    const PERM: usize = 58;
    const PHMXFC: usize = 21;
    const PREDUC: usize = 7;
    const QTR: usize = 77;
    const RADFAC: usize = 16;
    const RADINC: usize = 8;
    const RADIUS: usize = 8;
    const RAD0: usize = 9;
    const RDREQ: usize = 57;
    const REGD: usize = 67;
    const RELDX: usize = 17;
    const RESTOR: usize = 9;
    const RMAT: usize = 78;
    const S: usize = 62;
    const SIZE: usize = 55;
    const STEP: usize = 40;
    const STGLIM: usize = 11;
    const STPPAR: usize = 5;
    const SUSED: usize = 64;
    const SWITCH: usize = 12;
    const TOOBIG: usize = 2;
    const TUNER4: usize = 29;
    const TUNER5: usize = 30;
    const VNEED: usize = 4;
    const VSAVE: usize = 60;
    const W: usize = 65;
    const WSCALE: usize = 56;
    const XIRC: usize = 13;
    const X0: usize = 43;

    let mut stpmod = 0i32;
    let mut rstrst = 0i32;

    let mut label = match iv[0] {
        1 => 50,
        2 => 60,
        i => {
            if i == 12 || i == 13 {
                iv[VNEED - 1] += (p * (3 * p + 25) / 2 + 7) as i32;
                iv[IVNEED - 1] += 4 * p as i32;
            }
            dparck(1, d, iv, liv, lv, p, v);
            let k = iv[0] - 2;
            if k > 12 {
                return;
            }
            match k {
                1..=6 => 360,
                7 | 9 => 240,
                8 => 190,
                10 | 11 => 20,
                12 => 30,
                _ => return,
            }
        }
    };

    loop {
        match label {
            // Storage allocation
            20 => {
                let pp1o2 = (p * (p + 1) / 2) as i32;
                iv[S - 1] = iv[LMAT - 1] + pp1o2;
                iv[X0 - 1] = iv[S - 1] + pp1o2;
                iv[STEP - 1] = iv[X0 - 1] + 2 * p as i32;
                iv[DIG - 1] = iv[STEP - 1] + 3 * p as i32;
                iv[W - 1] = iv[DIG - 1] + 2 * p as i32;
                iv[H - 1] = iv[W - 1] + 4 * p as i32 + 7;
                iv[NEXTV - 1] = iv[H - 1] + pp1o2;
                iv[IPIVOT - 1] = iv[PERM - 1] + 3 * p as i32;
                iv[NEXTIV - 1] = iv[IPIVOT - 1] + p as i32;
                if iv[0] == 13 {
                    iv[0] = 14;
                    return;
                }
                label = 30;
            }
            // Initialization
            30 => {
                iv[NITER - 1] = 0;
                iv[NFCALL - 1] = 1;
                iv[NGCALL - 1] = 1;
                iv[NFGCAL - 1] = 1;
                iv[MODE - 1] = -1;
                iv[STGLIM - 1] = 2;
                iv[TOOBIG - 1] = 0;
                iv[CNVCOD - 1] = 0;
                iv[COVMAT - 1] = 0;
                iv[NFCOV - 1] = 0;
                iv[NGCOV - 1] = 0;
                iv[RADINC - 1] = 0;
                iv[PC - 1] = p as i32;
                v[RAD0 - 1] = 0.0;
                v[STPPAR - 1] = 0.0;
                v[RADIUS - 1] = v[LMAX0 - 1] / (1.0 + v[PHMXFC - 1]);

                let ipi_base = iv[IPIVOT - 1] as usize;
                for i in 1..=p {
                    iv[ipi_base + i - 2] = i as i32;
                    if b[2 * (i - 1)] > b[2 * (i - 1) + 1] {
                        label = 680;
                        break;
                    }
                }
                if label == 680 {
                    continue;
                }
                iv[MODEL - 1] = 1;
                iv[0] = 1;
                if iv[S - 1] >= 0 {
                    if iv[INITS - 1] > 1 {
                        iv[MODEL - 1] = 2;
                    }
                    let s1 = iv[S - 1] as usize;
                    if iv[INITS - 1] == 0 || iv[INITS - 1] > 2 {
                        dv7scp(p * (p + 1) / 2, &mut v[s1 - 1..], 0.0);
                    }
                }
                label = 710;
            }
            // New function value
            50 => {
                if iv[MODE - 1] == 0 {
                    label = 360;
                } else if iv[MODE - 1] > 0 {
                    label = 590;
                } else if iv[TOOBIG - 1] == 0 {
                    label = 690;
                } else {
                    iv[0] = 63;
                    return;
                }
            }
            // New gradient
            60 => {
                if iv[TOOBIG - 1] != 0 {
                    iv[0] = 65;
                    return;
                }
                iv[KALM - 1] = -1;
                iv[KAGQT - 1] = -1;
                iv[FDH - 1] = 0;
                if iv[MODE - 1] > 0 {
                    label = 590;
                    continue;
                }
                if iv[HC - 1] <= 0 && iv[RMAT - 1] <= 0 {
                    label = 670;
                    continue;
                }

                // Choose initial permutation
                let ipi = iv[IPIVOT - 1] as usize;
                let mut ipn = ipi + p - 1;
                let ipiv2 = iv[PERM - 1] as usize - 1;
                let k = iv[PC - 1];
                let mut p1 = p;
                let pp1 = p + 1;
                let rmat1 = iv[RMAT - 1];
                let havrm = rmat1 > 0;
                let mut qtr1 = iv[QTR - 1];
                let havqtr = qtr1 > 0;
                let w1 = iv[W - 1] as usize;
                if !havqtr {
                    qtr1 = (w1 + p) as i32;
                }

                for i in 1..=p {
                    let i1 = iv[ipn - 1] as usize;
                    ipn -= 1;
                    let fix = if b[2 * (i1 - 1)] >= b[2 * (i1 - 1) + 1] {
                        true
                    } else {
                        let xi = x[i1 - 1];
                        let gi = g[i1 - 1];
                        (xi <= b[2 * (i1 - 1)] && gi > 0.0) || (xi >= b[2 * (i1 - 1) + 1] && gi < 0.0)
                    };
                    if fix {
                        if i1 < p1 {
                            let idx = pp1 - i;
                            i7shft(p1, idx as i32, &mut iv[ipi - 1..]);
                            if havrm {
                                let r_idx = rmat1 as usize;
                                let q_idx = qtr1 as usize;
                                let pp1o2 = p * (p + 1) / 2;
                                let mut r_buf = v[r_idx - 1..r_idx - 1 + pp1o2].to_vec();
                                let mut q_buf = v[q_idx - 1..q_idx - 1 + p].to_vec();
                                let mut w_buf = v[w1 - 1..w1 - 1 + p].to_vec();
                                dq7rsh(idx, p1, havqtr, &mut q_buf, &mut r_buf, &mut w_buf);
                                v[r_idx - 1..r_idx - 1 + pp1o2].copy_from_slice(&r_buf);
                                v[q_idx - 1..q_idx - 1 + p].copy_from_slice(&q_buf);
                                v[w1 - 1..w1 - 1 + p].copy_from_slice(&w_buf);
                            }
                        }
                        p1 -= 1;
                    } else {
                        let j = ipiv2 + i1;
                        if iv[j - 1] > k {
                            iv[CNVCOD - 1] = 0;
                        }
                    }
                }
                iv[PC - 1] = p1 as i32;

                v[DGNORM - 1] = 0.0;
                if p1 > 0 {
                    let dig1 = iv[DIG - 1] as usize;
                    dv7vmp(p, &mut v[dig1 - 1..], g, d, -1);
                    dv7ipr(p, &iv[ipi - 1..], &mut v[dig1 - 1..]);
                    v[DGNORM - 1] = dv2nrm(p1, &v[dig1 - 1..]);
                }

                if iv[CNVCOD - 1] != 0 {
                    label = 580;
                    continue;
                }
                if iv[MODE - 1] == 0 {
                    label = 510;
                    continue;
                }
                iv[MODE - 1] = 0;
                v[F0 - 1] = v[F - 1];
                if iv[INITS - 1] <= 2 {
                    label = 170;
                    continue;
                }
                iv[XIRC - 1] = iv[COVREQ - 1];
                iv[COVREQ - 1] = if iv[INITS - 1] > 3 { 1 } else { -1 };
                iv[CNVCOD - 1] = 70;
                label = 600;
            }
            // After F.D. Hessian for init S
            120 => {
                let h1 = iv[FDH - 1];
                if h1 <= 0 {
                    label = 660;
                    continue;
                }
                let h1_u = h1 as usize;
                iv[CNVCOD - 1] = 0;
                iv[MODE - 1] = 0;
                iv[NFCOV - 1] = 0;
                iv[NGCOV - 1] = 0;
                iv[COVREQ - 1] = iv[XIRC - 1];
                let s1 = iv[S - 1] as usize;
                let pp1o2 = ps * (ps + 1) / 2;
                let hc1 = iv[HC - 1];
                let h_buf = v[h1_u - 1..h1_u - 1 + pp1o2].to_vec();
                if hc1 > 0 {
                    let hc_buf = v[hc1 as usize - 1..hc1 as usize - 1 + pp1o2].to_vec();
                    dv2axy(pp1o2, &mut v[s1 - 1..], -1.0, &hc_buf, &h_buf);
                } else {
                    let rmat1 = iv[RMAT - 1] as usize;
                    let lmat1 = iv[LMAT - 1] as usize;
                    let p_tri = p * (p + 1) / 2;
                    let r_buf = v[rmat1 - 1..rmat1 - 1 + p_tri].to_vec();
                    dl7sqr(p, &mut v[lmat1 - 1..], &r_buf);
                    let ipi = iv[IPIVOT - 1] as usize;
                    let ipiv1 = iv[PERM - 1] as usize + p;
                    let ipi_buf = iv[ipi - 1..ipi - 1 + p].to_vec();
                    i7pnvr(p, &mut iv[ipiv1 - 1..], &ipi_buf);
                    ds7ipr(p, &mut iv[ipiv1 - 1..], &mut v[lmat1 - 1..]);
                    let l_buf = v[lmat1 - 1..lmat1 - 1 + pp1o2].to_vec();
                    dv2axy(pp1o2, &mut v[s1 - 1..], -1.0, &l_buf, &h_buf);
                }
                // Zero portion of S corresponding to fixed X components
                for i in 1..=p {
                    if b[2 * (i - 1)] < b[2 * (i - 1) + 1] {
                        continue;
                    }
                    let mut k = s1 + i * (i - 1) / 2;
                    dv7scp(i, &mut v[k - 1..], 0.0);
                    if i >= p {
                        break;
                    }
                    k += 2 * i - 1;
                    for j in (i + 1)..=p {
                        v[k - 1] = 0.0;
                        k += j;
                    }
                }
                label = 170;
            }
            170 => {
                iv[0] = 2;
                label = 180;
            }
            // Main loop
            180 => {
                cb.ditsum(d, g, iv, v, x);
                label = 190;
            }
            190 => {
                let k = iv[NITER - 1];
                if k >= iv[MXITER - 1] {
                    iv[0] = 10;
                    return;
                }
                iv[NITER - 1] = k + 1;
                if k != 0 {
                    let step1 = iv[STEP - 1] as usize;
                    for i in 0..p {
                        v[step1 - 1 + i] *= d[i];
                    }
                    let t = v[RADFAC - 1] * dv2nrm(p, &v[step1 - 1..]);
                    if v[RADFAC - 1] < 1.0 || t > v[RADIUS - 1] {
                        v[RADIUS - 1] = t;
                    }
                }
                label = 220;
            }
            220 => {
                let x01 = iv[X0 - 1] as usize;
                v[F0 - 1] = v[F - 1];
                iv[IRC - 1] = 4;
                iv[H - 1] = -iv[H - 1].abs();
                iv[SUSED - 1] = iv[MODEL - 1];
                dv7cpy(p, &mut v[x01 - 1..], x);
                label = 230;
            }
            230 => {
                if cb.stopx() {
                    iv[0] = 11;
                    label = 260;
                } else {
                    label = 250;
                }
            }
            240 => {
                if v[F - 1] < v[F0 - 1] {
                    v[RADFAC - 1] = 1.0;
                    let k = iv[NITER - 1];
                    iv[NITER - 1] = k + 1;
                    if k != 0 {
                        let step1 = iv[STEP - 1] as usize;
                        for i in 0..p {
                            v[step1 - 1 + i] *= d[i];
                        }
                        let t = v[RADFAC - 1] * dv2nrm(p, &v[step1 - 1..]);
                        if v[RADFAC - 1] < 1.0 || t > v[RADIUS - 1] {
                            v[RADIUS - 1] = t;
                        }
                    }
                    label = 220;
                } else {
                    label = 250;
                }
            }
            250 => {
                if iv[NFCALL - 1] >= iv[MXFCAL - 1] + iv[NFCOV - 1] {
                    iv[0] = 9;
                    label = 260;
                } else {
                    label = 270;
                }
            }
            260 => {
                if v[F - 1] >= v[F0 - 1] {
                    return;
                }
                iv[CNVCOD - 1] = iv[0];
                label = 500;
            }
            // Compute candidate step
            270 => {
                let step1 = iv[STEP - 1] as usize;
                let tg1 = iv[DIG - 1] as usize;
                let td1 = tg1 + p;
                let x01 = iv[X0 - 1] as usize;
                let w1 = iv[W - 1] as usize;
                let h1 = iv[H - 1];
                let p1 = iv[PC - 1] as usize;
                let ipi = iv[PERM - 1] as usize;
                let ipiv1 = ipi + p;
                let ipiv2 = ipiv1 + p;
                let ipiv0 = iv[IPIVOT - 1] as usize;

                if iv[MODEL - 1] != 2 && iv[RMAT - 1] > 0 && iv[QTR - 1] > 0 {
                    let rmat1 = iv[RMAT - 1] as usize;
                    let qtr1 = iv[QTR - 1] as usize;
                    let lmat1 = iv[LMAT - 1] as usize;
                    let wlm1 = w1 + p;
                    let pp1o2 = p * (p + 1) / 2;

                    let mut ipiv0_b = iv[ipiv0 - 1..ipiv0 - 1 + p].to_vec();
                    let mut ipiv1_b = iv[ipiv1 - 1..ipiv1 - 1 + p].to_vec();
                    let mut ipiv2_b = iv[ipiv2 - 1..ipiv2 - 1 + p].to_vec();
                    let mut kalm = iv[KALM - 1];
                    let mut p0_val = iv[P0 - 1].max(0) as usize;
                    let ierr = iv[IERR - 1];

                    let mut lmat_b = v[lmat1 - 1..lmat1 - 1 + pp1o2].to_vec();
                    let mut qtr_b = v[qtr1 - 1..qtr1 - 1 + p].to_vec();
                    let mut rmat_b = v[rmat1 - 1..rmat1 - 1 + pp1o2].to_vec();
                    let mut step_b = v[step1 - 1..step1 - 1 + 3 * p].to_vec();
                    let mut td_b = v[td1 - 1..td1 - 1 + p].to_vec();
                    let mut tg_b = v[tg1 - 1..tg1 - 1 + p].to_vec();
                    let mut w_b = v[w1 - 1..w1 - 1 + p].to_vec();
                    let wlm_len = 3 * p + 7 + pp1o2;
                    let wlm_end = (wlm1 - 1 + wlm_len).min(v.len());
                    let mut wlm_b = v[wlm1 - 1..wlm_end].to_vec();
                    if wlm_b.len() < wlm_len {
                        wlm_b.resize(wlm_len, 0.0);
                    }
                    let x0_b = v[x01 - 1..x01 - 1 + p].to_vec();

                    dl7msb(
                        b,
                        d,
                        g,
                        ierr,
                        &mut ipiv0_b,
                        &mut ipiv1_b,
                        &mut ipiv2_b,
                        &mut kalm,
                        &mut lmat_b,
                        lv,
                        p,
                        &mut p0_val,
                        p1,
                        &mut qtr_b,
                        &mut rmat_b,
                        &mut step_b,
                        &mut td_b,
                        &mut tg_b,
                        v,
                        &mut w_b,
                        &mut wlm_b,
                        x,
                        &x0_b,
                    );

                    iv[ipiv0 - 1..ipiv0 - 1 + p].copy_from_slice(&ipiv0_b);
                    iv[ipiv1 - 1..ipiv1 - 1 + p].copy_from_slice(&ipiv1_b);
                    iv[ipiv2 - 1..ipiv2 - 1 + p].copy_from_slice(&ipiv2_b);
                    iv[KALM - 1] = kalm;
                    iv[P0 - 1] = p0_val as i32;
                    v[lmat1 - 1..lmat1 - 1 + pp1o2].copy_from_slice(&lmat_b);
                    v[qtr1 - 1..qtr1 - 1 + p].copy_from_slice(&qtr_b);
                    v[rmat1 - 1..rmat1 - 1 + pp1o2].copy_from_slice(&rmat_b);
                    v[step1 - 1..step1 - 1 + 3 * p].copy_from_slice(&step_b);
                    v[td1 - 1..td1 - 1 + p].copy_from_slice(&td_b);
                    v[tg1 - 1..tg1 - 1 + p].copy_from_slice(&tg_b);
                    v[w1 - 1..w1 - 1 + p].copy_from_slice(&w_b);
                    let copy_wlm = wlm_end - (wlm1 - 1);
                    v[wlm1 - 1..wlm_end].copy_from_slice(&wlm_b[..copy_wlm]);

                    iv[H - 1] = -h1.abs();
                    iv[KAGQT - 1] = -1;
                    label = 330;
                    continue;
                }

                // 280
                let mut h1_u = h1;
                if h1_u <= 0 {
                    let p1len = p1 * (p1 + 1) / 2;
                    h1_u = -h1_u;
                    iv[H - 1] = h1_u;
                    iv[FDH - 1] = 0;
                    if p1 > 0 {
                        let ipiv0_b = iv[ipiv0 - 1..ipiv0 - 1 + p].to_vec();
                        i7copy(p, &mut iv[ipi - 1..], &ipiv0_b);
                        let h1_idx = h1_u as usize;
                        let pp1o2 = p * (p + 1) / 2;
                        let j = iv[HC - 1];
                        if j > 0 {
                            let hc_b = v[j as usize - 1..j as usize - 1 + pp1o2].to_vec();
                            dv7cpy(pp1o2, &mut v[h1_idx - 1..], &hc_b);
                            let mut ipi_tmp = iv[ipi - 1..ipi - 1 + p].to_vec();
                            ds7ipr(p, &mut ipi_tmp, &mut v[h1_idx - 1..]);
                            iv[ipi - 1..ipi - 1 + p].copy_from_slice(&ipi_tmp);
                        } else {
                            let rmat1 = iv[RMAT - 1] as usize;
                            let r_b = v[rmat1 - 1..rmat1 - 1 + p1len].to_vec();
                            dl7sqr(p1, &mut v[h1_idx - 1..], &r_b);
                        }
                        if iv[MODEL - 1] != 1 {
                            let lmat1 = iv[LMAT - 1] as usize;
                            let s1 = iv[S - 1] as usize;
                            let s_b = v[s1 - 1..s1 - 1 + pp1o2].to_vec();
                            dv7cpy(pp1o2, &mut v[lmat1 - 1..], &s_b);
                            let mut ipi_tmp = iv[ipi - 1..ipi - 1 + p].to_vec();
                            ds7ipr(p, &mut ipi_tmp, &mut v[lmat1 - 1..]);
                            iv[ipi - 1..ipi - 1 + p].copy_from_slice(&ipi_tmp);
                            let l_b = v[lmat1 - 1..lmat1 - 1 + p1len].to_vec();
                            dv2axy_inplace_y(p1len, 1.0, &l_b, &mut v[h1_idx - 1..]);
                        }
                        dv7cpy(p, &mut v[td1 - 1..], d);
                        dv7ipr(p, &iv[ipi - 1..], &mut v[td1 - 1..]);
                        let td_b = v[td1 - 1..td1 - 1 + p].to_vec();
                        ds7dmp_inplace(p1, &mut v[h1_idx - 1..], &td_b, -1);
                        iv[KAGQT - 1] = -1;
                    }
                }

                // 320: Goldfeld-Quandt-Trotter step with bounds
                let h1_idx = iv[H - 1] as usize;
                let lmat1 = iv[LMAT - 1] as usize;
                let pp1o2 = p * (p + 1) / 2;

                let mut ipi_b = iv[ipi - 1..ipi - 1 + p].to_vec();
                let mut ipiv1_b = iv[ipiv1 - 1..ipiv1 - 1 + p].to_vec();
                let mut ipiv2_b = iv[ipiv2 - 1..ipiv2 - 1 + p].to_vec();
                let mut kagqt = iv[KAGQT - 1];
                let mut p0_val = iv[P0 - 1].max(0) as usize;

                let mut h_b = v[h1_idx - 1..h1_idx - 1 + pp1o2].to_vec();
                let mut l_b = v[lmat1 - 1..lmat1 - 1 + pp1o2].to_vec();
                let mut step_b = v[step1 - 1..step1 - 1 + 3 * p].to_vec();
                let mut td_b = v[td1 - 1..td1 - 1 + p].to_vec();
                let mut tg_b = v[tg1 - 1..tg1 - 1 + p].to_vec();
                let mut w_b = v[w1 - 1..w1 - 1 + 4 * p + 7].to_vec();
                let x0_b = v[x01 - 1..x01 - 1 + p].to_vec();

                dg7qsb(
                    b,
                    d,
                    &mut h_b,
                    g,
                    &mut ipi_b,
                    &mut ipiv1_b,
                    &mut ipiv2_b,
                    &mut kagqt,
                    &mut l_b,
                    lv,
                    p,
                    &mut p0_val,
                    p1,
                    &mut step_b,
                    &mut td_b,
                    &mut tg_b,
                    v,
                    &mut w_b,
                    x,
                    &x0_b,
                );

                iv[ipi - 1..ipi - 1 + p].copy_from_slice(&ipi_b);
                iv[ipiv1 - 1..ipiv1 - 1 + p].copy_from_slice(&ipiv1_b);
                iv[ipiv2 - 1..ipiv2 - 1 + p].copy_from_slice(&ipiv2_b);
                iv[KAGQT - 1] = kagqt;
                iv[P0 - 1] = p0_val as i32;
                v[h1_idx - 1..h1_idx - 1 + pp1o2].copy_from_slice(&h_b);
                v[lmat1 - 1..lmat1 - 1 + pp1o2].copy_from_slice(&l_b);
                v[step1 - 1..step1 - 1 + 3 * p].copy_from_slice(&step_b);
                v[td1 - 1..td1 - 1 + p].copy_from_slice(&td_b);
                v[tg1 - 1..tg1 - 1 + p].copy_from_slice(&tg_b);
                v[w1 - 1..w1 - 1 + 4 * p + 7].copy_from_slice(&w_b);
                if iv[KALM - 1] > 0 {
                    iv[KALM - 1] = 0;
                }
                label = 330;
            }
            330 => {
                if iv[IRC - 1] == 6 {
                    if iv[RESTOR - 1] != 2 {
                        label = 360;
                    } else {
                        rstrst = 2;
                        label = 370;
                    }
                    continue;
                }
                // 340
                iv[TOOBIG - 1] = 0;
                if v[DSTNRM - 1] <= 0.0 {
                    label = 360;
                    continue;
                }
                if iv[IRC - 1] == 5 && v[RADFAC - 1] > 1.0 && v[PREDUC - 1] <= 1.2 * v[FDIF - 1] {
                    let step1 = iv[STEP - 1] as usize;
                    let x01 = iv[X0 - 1] as usize;
                    let x0_b = v[x01 - 1..x01 - 1 + p].to_vec();
                    dv2axy(p, &mut v[step1 - 1..], -1.0, &x0_b, x);
                    if iv[RESTOR - 1] != 2 {
                        label = 360;
                    } else {
                        rstrst = 0;
                        label = 370;
                    }
                    continue;
                }
                // 350
                let x01 = iv[X0 - 1] as usize;
                let step1 = iv[STEP - 1] as usize;
                dv2axy(p, x, 1.0, &v[step1 - 1..], &v[x01 - 1..]);
                iv[NFCALL - 1] += 1;
                iv[0] = 1;
                label = 710;
            }
            360 => {
                rstrst = 3;
                label = 370;
            }
            370 => {
                let x01 = iv[X0 - 1] as usize;
                v[RELDX - 1] = drldst(p, d, x, &v[x01 - 1..]);
                da7sst(iv, liv, lv, v);
                let step1 = iv[STEP - 1] as usize;
                let lstgst = x01 + p;
                match iv[RESTOR - 1] + 1 {
                    2 => dv7cpy(p, x, &v[x01 - 1..]),
                    3 => {
                        let s_b = v[step1 - 1..step1 - 1 + p].to_vec();
                        dv7cpy(p, &mut v[lstgst - 1..], &s_b);
                    }
                    4 => {
                        let l_b = v[lstgst - 1..lstgst - 1 + p].to_vec();
                        dv7cpy(p, &mut v[step1 - 1..], &l_b);
                        dv2axy(p, x, 1.0, &v[step1 - 1..], &v[x01 - 1..]);
                        v[RELDX - 1] = drldst(p, d, x, &v[x01 - 1..]);
                        iv[RESTOR - 1] = rstrst;
                    }
                    _ => {}
                }
                if iv[SWITCH - 1] != 0 {
                    iv[H - 1] = -iv[H - 1].abs();
                    iv[SUSED - 1] += 2;
                    let l = iv[VSAVE - 1] as usize;
                    let vs_b = v[l - 1..l - 1 + NVSAVE].to_vec();
                    dv7cpy(NVSAVE, v, &vs_b);
                }
                let l = iv[IRC - 1] - 4;
                stpmod = iv[MODEL - 1];
                if l > 0 {
                    match l {
                        1 => {
                            label = 440;
                            continue;
                        }
                        2 => {
                            label = 450;
                            continue;
                        }
                        3..=8 => {
                            label = 460;
                            continue;
                        }
                        9 => {
                            label = 570;
                            continue;
                        }
                        10 => {
                            label = 510;
                            continue;
                        }
                        _ => {}
                    }
                }
                // Decide whether to change models
                let e = v[PREDUC - 1] - v[FDIF - 1];
                let s1 = iv[S - 1] as usize;
                ds7lvm(ps, y, &v[s1 - 1..], &v[step1 - 1..]);
                let mut sttsst = 0.5 * dd7tpr(ps, &v[step1 - 1..], y);
                if iv[MODEL - 1] == 1 {
                    sttsst = -sttsst;
                }
                if (e + sttsst).abs() * v[FUZZ - 1] >= e.abs() {
                    if -3 < l {
                        label = 470;
                    } else {
                        label = 440;
                    }
                } else {
                    iv[MODEL - 1] = 3 - iv[MODEL - 1];
                    if -2 < l {
                        label = 470;
                    } else {
                        iv[H - 1] = -iv[H - 1].abs();
                        iv[SUSED - 1] += 2;
                        let vs = iv[VSAVE - 1] as usize;
                        let v_head = v[..NVSAVE].to_vec();
                        dv7cpy(NVSAVE, &mut v[vs - 1..], &v_head);
                        label = 230;
                    }
                }
            }
            440 => {
                v[RADIUS - 1] = v[RADFAC - 1] * v[DSTNRM - 1];
                label = 230;
            }
            450 => {
                v[RADIUS - 1] = v[LMAXS - 1];
                label = 270;
            }
            460 => {
                let l = iv[IRC - 1] - 4;
                iv[CNVCOD - 1] = l;
                if v[F - 1] >= v[F0 - 1] || iv[XIRC - 1] == 14 {
                    label = 580;
                } else {
                    iv[XIRC - 1] = 14;
                    label = 470;
                }
            }
            470 => {
                iv[COVMAT - 1] = 0;
                iv[REGD - 1] = 0;
                if iv[IRC - 1] == 3 {
                    let step1 = iv[STEP - 1] as usize;
                    let temp1 = step1 + p;
                    let temp2 = iv[X0 - 1] as usize;
                    let step_b = v[step1 - 1..step1 - 1 + p].to_vec();
                    let mut t1_b = vec![0.0; p];
                    let hc1 = iv[HC - 1];
                    if hc1 > 0 {
                        ds7lvm(p, &mut t1_b, &v[hc1 as usize - 1..], &step_b);
                    } else {
                        let rmat1 = iv[RMAT - 1] as usize;
                        let ipiv0 = iv[IPIVOT - 1] as usize;
                        let r_b = v[rmat1 - 1..rmat1 - 1 + p * (p + 1) / 2].to_vec();
                        t1_b.copy_from_slice(&step_b);
                        dv7ipr(p, &iv[ipiv0 - 1..], &mut t1_b);
                        dl7tvm_inplace(p, &mut t1_b, &r_b);
                        dl7vml_inplace(p, &mut t1_b, &r_b);
                        let ipiv1 = iv[PERM - 1] as usize + p;
                        let ipiv0_b = iv[ipiv0 - 1..ipiv0 - 1 + p].to_vec();
                        i7pnvr(p, &mut iv[ipiv1 - 1..], &ipiv0_b);
                        dv7ipr(p, &iv[ipiv1 - 1..], &mut t1_b);
                    }
                    if stpmod != 1 {
                        let s1 = iv[S - 1] as usize;
                        let mut t2_b = vec![0.0; ps];
                        ds7lvm(ps, &mut t2_b, &v[s1 - 1..], &step_b);
                        v[temp2 - 1..temp2 - 1 + ps].copy_from_slice(&t2_b);
                        dv2axy_inplace_y(ps, 1.0, &t2_b, &mut t1_b);
                    }
                    v[temp1 - 1..temp1 - 1 + p].copy_from_slice(&t1_b);
                }
                label = 500;
            }
            500 => {
                iv[NGCALL - 1] += 1;
                let g01 = iv[W - 1] as usize;
                dv7cpy(p, &mut v[g01 - 1..], g);
                label = 690;
            }
            510 => {
                let g01 = iv[W - 1] as usize;
                let g0_old = v[g01 - 1..g01 - 1 + p].to_vec();
                dv2axy(p, &mut v[g01 - 1..], -1.0, &g0_old, g);
                let step1 = iv[STEP - 1] as usize;
                let temp1 = step1 + p;
                let temp2 = iv[X0 - 1] as usize;
                if iv[IRC - 1] == 3 {
                    for i in 0..p {
                        v[temp1 - 1 + i] = (v[temp1 - 1 + i] - v[g01 - 1 + i]) / d[i];
                    }
                    if dv2nrm(p, &v[temp1 - 1..]) <= v[DGNORM - 1] * v[TUNER4 - 1]
                        || dd7tpr(p, g, &v[step1 - 1..]) < v[GTSTEP - 1] * v[TUNER5 - 1]
                    {
                        v[RADFAC - 1] = v[INCFAC - 1];
                    }
                }
                // 540
                let y_old = y[..ps].to_vec();
                dv2axy(ps, y, -1.0, &y_old, g);
                let s1 = iv[S - 1] as usize;
                let step_b = v[step1 - 1..step1 - 1 + p].to_vec();
                let mut t1_b = vec![0.0; ps];
                ds7lvm(ps, &mut t1_b, &v[s1 - 1..], &step_b);
                v[temp1 - 1..temp1 - 1 + ps].copy_from_slice(&t1_b);

                let t1 = dd7tpr(ps, &step_b, &t1_b).abs();
                let t = dd7tpr(ps, &step_b, y).abs();
                v[SIZE - 1] = if t < t1 { t / t1 } else { 1.0 };

                let hc1 = iv[HC - 1];
                let mut g0_b = vec![0.0; p];
                if hc1 > 0 {
                    ds7lvm(ps, &mut g0_b, &v[hc1 as usize - 1..], &step_b);
                } else {
                    let rmat1 = iv[RMAT - 1] as usize;
                    let ipiv0 = iv[IPIVOT - 1] as usize;
                    let r_b = v[rmat1 - 1..rmat1 - 1 + p * (p + 1) / 2].to_vec();
                    g0_b.copy_from_slice(&step_b);
                    if ps < p {
                        for val in &mut g0_b[ps..p] {
                            *val = 0.0;
                        }
                    }
                    dv7ipr(p, &iv[ipiv0 - 1..], &mut g0_b);
                    dl7tvm_inplace(p, &mut g0_b, &r_b);
                    dl7vml_inplace(p, &mut g0_b, &r_b);
                    let ipiv1 = iv[PERM - 1] as usize + p;
                    let ipiv0_b = iv[ipiv0 - 1..ipiv0 - 1 + p].to_vec();
                    i7pnvr(p, &mut iv[ipiv1 - 1..], &ipiv0_b);
                    dv7ipr(p, &iv[ipiv1 - 1..], &mut g0_b);
                }
                dv2axy_inplace_y(ps, 1.0, y, &mut g0_b);
                v[g01 - 1..g01 - 1 + p].copy_from_slice(&g0_b);

                let pp1o2 = ps * (ps + 1) / 2;
                let mut s_b = v[s1 - 1..s1 - 1 + pp1o2].to_vec();
                let mut t2_b = v[temp2 - 1..temp2 - 1 + ps].to_vec();
                let mut wscale = v[WSCALE - 1];
                let cosmin = v[COSMIN - 1];
                let size_val = v[SIZE - 1];
                ds7lup(&mut s_b, cosmin, ps, size_val, &step_b, &mut t1_b, &mut t2_b, &g0_b, &mut wscale, y);
                v[s1 - 1..s1 - 1 + pp1o2].copy_from_slice(&s_b);
                v[temp1 - 1..temp1 - 1 + ps].copy_from_slice(&t1_b);
                v[temp2 - 1..temp2 - 1 + ps].copy_from_slice(&t2_b);
                v[WSCALE - 1] = wscale;
                iv[0] = 2;
                label = 180;
            }
            570 => {
                iv[0] = 64;
                return;
            }
            580 => {
                if iv[RDREQ - 1] == 0
                    || iv[FDH - 1] != 0
                    || iv[CNVCOD - 1] >= 7
                    || iv[REGD - 1] > 0
                    || iv[COVMAT - 1] > 0
                {
                    label = 660;
                } else if iv[COVREQ - 1].abs() >= 3 {
                    label = 640;
                } else {
                    if iv[RESTOR - 1] == 0 {
                        iv[RESTOR - 1] = 2;
                    }
                    label = 600;
                }
            }
            590 => {
                iv[RESTOR - 1] = 0;
                label = 600;
            }
            600 => {
                let mut irt = 0i32;
                df7dhb(b, d, g, &mut irt, iv, liv, lv, p, v, x);
                match irt {
                    1 => {
                        iv[NFCOV - 1] += 1;
                        iv[NFCALL - 1] += 1;
                        iv[0] = 1;
                        label = 710;
                    }
                    2 => {
                        iv[NGCOV - 1] += 1;
                        iv[NGCALL - 1] += 1;
                        iv[NFGCAL - 1] = iv[NFCALL - 1] + iv[NGCOV - 1];
                        label = 690;
                    }
                    3 => {
                        if iv[CNVCOD - 1] == 70 {
                            label = 120;
                        } else {
                            label = 660;
                        }
                    }
                    _ => return,
                }
            }
            640 => {
                let h1 = iv[H - 1].unsigned_abs() as usize;
                iv[FDH - 1] = h1 as i32;
                iv[H - 1] = -(h1 as i32);
                let hc1 = iv[HC - 1];
                let pp1o2 = p * (p + 1) / 2;
                if hc1 > 0 {
                    let hc_b = v[hc1 as usize - 1..hc1 as usize - 1 + pp1o2].to_vec();
                    dv7cpy(pp1o2, &mut v[h1 - 1..], &hc_b);
                } else {
                    let rmat1 = iv[RMAT - 1] as usize;
                    let r_b = v[rmat1 - 1..rmat1 - 1 + pp1o2].to_vec();
                    dl7sqr(p, &mut v[h1 - 1..], &r_b);
                }
                label = 660;
            }
            660 => {
                iv[MODE - 1] = 0;
                iv[0] = iv[CNVCOD - 1];
                iv[CNVCOD - 1] = 0;
                return;
            }
            670 => {
                iv[0] = 1400;
                return;
            }
            680 => {
                iv[0] = 82;
                return;
            }
            690 => {
                iv[0] = 2;
                let j = iv[IPIVOT - 1] as usize;
                let ipi = iv[PERM - 1] as usize;
                let j_b = iv[j - 1..j - 1 + p].to_vec();
                i7pnvr(p, &mut iv[ipi - 1..], &j_b);
                for i in 0..p {
                    iv[j - 1 + i] = (i + 1) as i32;
                }
                label = 710;
            }
            710 => {
                for i in 0..p {
                    if x[i] < b[2 * i] {
                        x[i] = b[2 * i];
                    }
                    if x[i] > b[2 * i + 1] {
                        x[i] = b[2 * i + 1];
                    }
                }
                iv[TOOBIG - 1] = 0;
                return;
            }
            _ => unreachable!(),
        }
    }
}

/// Revised iteration driver for NL2SOL (version 2.3), unconstrained.
// R: portsrc.f:DRN2G
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn drn2g<Cb: PortCallbacks>(
    d: &mut [f64],
    dr: &mut [f64],
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    n: usize,
    nd: usize,
    n1: &mut usize,
    n2: &mut usize,
    p: usize,
    r: &mut [f64],
    rd: &mut [f64],
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    const CNVCOD: usize = 55;
    const COVMAT: usize = 26;
    const COVREQ: usize = 15;
    const DINIT: usize = 38;
    const DTYPE: usize = 16;
    const DTINIT: usize = 39;
    const D0INIT: usize = 40;
    const F: usize = 10;
    const FDH: usize = 74;
    const G: usize = 28;
    const H: usize = 56;
    const IPIVOT: usize = 76;
    const IVNEED: usize = 3;
    const JCN: usize = 66;
    const JTOL: usize = 59;
    const LMAT: usize = 42;
    const MODE: usize = 35;
    const NEXTIV: usize = 46;
    const NEXTV: usize = 47;
    const NF0: usize = 68;
    const NF00: usize = 81;
    const NF1: usize = 69;
    const NFCALL: usize = 6;
    const NFCOV: usize = 52;
    const NFGCAL: usize = 7;
    const NGCALL: usize = 30;
    const NGCOV: usize = 53;
    const QTR: usize = 77;
    const RDREQ: usize = 57;
    const REGD: usize = 67;
    const RESTOR: usize = 9;
    const RLIMIT: usize = 46;
    const RMAT: usize = 78;
    const TOOBIG: usize = 2;
    const VNEED: usize = 4;
    const Y: usize = 48;

    let lh = p * (p + 1) / 2;
    if iv[0] == 0 {
        let _ = divset(1, iv, liv, lv, v);
    }
    let iv1 = iv[0];
    let mut nn = 0usize;
    let mut g1 = 0usize;

    let mut label = if iv1 <= 2 {
        nn = n2.saturating_sub(*n1) + 1;
        iv[RESTOR - 1] = 0;
        let i = iv1 + 4;
        if iv[TOOBIG - 1] == 0 {
            match i {
                1 | 3 | 6 => 150,
                2 => 130,
                4 | 5 => 120,
                _ => 40,
            }
        } else {
            if i != 5 {
                iv[0] = 2;
            }
            40
        }
    } else {
        10
    };

    loop {
        match label {
            10 => {
                if nd == 0 || p == 0 || n == 0 {
                    label = 210;
                    continue;
                }
                if iv1 == 14 {
                    label = 30;
                    continue;
                }
                if iv1 > 16 {
                    label = 300;
                    continue;
                }
                if iv1 < 12 {
                    label = 40;
                    continue;
                }
                if iv1 == 12 {
                    iv[0] = 13;
                }
                if iv[0] == 13 {
                    iv[IVNEED - 1] += p as i32;
                    iv[VNEED - 1] += (p * (p + 13) / 2) as i32;
                }
                let mut dummy_g = x[..p].to_vec();
                let mut dummy_y = x[..p].to_vec();
                dg7lit(d, &mut dummy_g, iv, liv, lv, p, p, v, x, &mut dummy_y, cb);
                if iv[0] != 14 {
                    return;
                }
                iv[IPIVOT - 1] = iv[NEXTIV - 1];
                iv[NEXTIV - 1] = iv[IPIVOT - 1] + p as i32;
                iv[Y - 1] = iv[NEXTV - 1];
                iv[G - 1] = iv[Y - 1] + p as i32;
                iv[JCN - 1] = iv[G - 1] + p as i32;
                iv[RMAT - 1] = iv[JCN - 1] + p as i32;
                iv[QTR - 1] = iv[RMAT - 1] + lh as i32;
                iv[JTOL - 1] = iv[QTR - 1] + p as i32;
                iv[NEXTV - 1] = iv[JTOL - 1] + 2 * p as i32;
                if iv1 == 13 {
                    return;
                }
                label = 30;
            }
            30 => {
                let jtol1 = iv[JTOL - 1] as usize;
                if v[DINIT - 1] >= 0.0 {
                    dv7scp(p, d, v[DINIT - 1]);
                }
                if v[DTINIT - 1] > 0.0 {
                    let dtinit = v[DTINIT - 1];
                    dv7scp(p, &mut v[jtol1 - 1..], dtinit);
                }
                if v[D0INIT - 1] > 0.0 {
                    let d0init = v[D0INIT - 1];
                    dv7scp(p, &mut v[jtol1 + p - 1..], d0init);
                }
                iv[NF0 - 1] = 0;
                iv[NF1 - 1] = 0;
                if nd >= n {
                    label = 40;
                    continue;
                }
                g1 = iv[G - 1] as usize;
                let y1 = iv[Y - 1] as usize;
                let mut g_b = v[g1 - 1..g1 - 1 + p].to_vec();
                let mut y_b = v[y1 - 1..y1 - 1 + p].to_vec();
                dg7lit(d, &mut g_b, iv, liv, lv, p, p, v, x, &mut y_b, cb);
                v[g1 - 1..g1 - 1 + p].copy_from_slice(&g_b);
                v[y1 - 1..y1 - 1 + p].copy_from_slice(&y_b);
                if iv[0] != 1 {
                    label = 220;
                    continue;
                }
                v[F - 1] = 0.0;
                dv7scp(p, &mut v[g1 - 1..], 0.0);
                iv[0] = -1;
                let qtr1 = iv[QTR - 1] as usize;
                dv7scp(p, &mut v[qtr1 - 1..], 0.0);
                iv[REGD - 1] = 0;
                label = 100;
            }
            40 => {
                g1 = iv[G - 1] as usize;
                let y1 = iv[Y - 1] as usize;
                let mut g_b = v[g1 - 1..g1 - 1 + p].to_vec();
                let mut y_b = v[y1 - 1..y1 - 1 + p].to_vec();
                dg7lit(d, &mut g_b, iv, liv, lv, p, p, v, x, &mut y_b, cb);
                v[g1 - 1..g1 - 1 + p].copy_from_slice(&g_b);
                v[y1 - 1..y1 - 1 + p].copy_from_slice(&y_b);
                if iv[0] == 2 {
                    label = 60;
                    continue;
                }
                if iv[0] > 2 {
                    label = 220;
                    continue;
                }
                v[F - 1] = 0.0;
                if iv[NF1 - 1] != 0 && iv[RESTOR - 1] == 2 {
                    iv[NF0 - 1] = iv[NF1 - 1];
                    dv7cpy(n, rd, r);
                    iv[REGD - 1] = 0;
                }
                label = 260;
            }
            60 => {
                g1 = iv[G - 1] as usize;
                let y1 = iv[Y - 1] as usize;
                dv7scp(p, &mut v[g1 - 1..], 0.0);
                if iv[MODE - 1] > 0 {
                    label = 230;
                    continue;
                }
                let rmat1 = iv[RMAT - 1] as usize;
                let qtr1 = iv[QTR - 1] as usize;
                dv7scp(p, &mut v[qtr1 - 1..], 0.0);
                iv[REGD - 1] = 0;
                if nd < n || *n1 != 1 {
                    label = 90;
                    continue;
                }
                if iv[MODE - 1] < 0 {
                    label = 100;
                    continue;
                }
                if iv[NF1 - 1] == iv[NFGCAL - 1] {
                    dv7cpy(n, rd, r);
                } else if iv[NF0 - 1] == iv[NFGCAL - 1] {
                    dv7cpy(n, r, rd);
                } else {
                    label = 90;
                    continue;
                }
                dq7apl(nd, n, p, dr, rd, 0);
                let rmat_b = v[rmat1 - 1..rmat1 - 1 + lh].to_vec();
                dl7vml(p, &mut v[y1 - 1..], &rmat_b, rd);
                label = 110;
            }
            90 => {
                iv[0] = if iv[MODE - 1] < 0 { -1 } else { -2 };
                label = 100;
            }
            100 => {
                let y1 = iv[Y - 1] as usize;
                dv7scp(p, &mut v[y1 - 1..], 0.0);
                label = 110;
            }
            110 => {
                let rmat1 = iv[RMAT - 1] as usize;
                dv7scp(lh, &mut v[rmat1 - 1..], 0.0);
                label = 260;
            }
            // Compute F(X)
            120 => {
                let t = dv2nrm(nn, r);
                if t > v[RLIMIT - 1] {
                    label = 200;
                    continue;
                }
                v[F - 1] += 0.5 * t * t;
                if *n2 < n {
                    label = 270;
                    continue;
                }
                if *n1 == 1 {
                    iv[NF1 - 1] = iv[NFCALL - 1];
                }
                label = 40;
            }
            // Compute Y
            130 => {
                let y1 = iv[Y - 1] as usize;
                for l in 0..p {
                    v[y1 - 1 + l] += dd7tpr(nn, &dr[l * nd..], r);
                }
                if *n2 < n {
                    label = 270;
                    continue;
                }
                iv[0] = if *n1 > 1 { -3 } else { 2 };
                label = 260;
            }
            // Compute gradient information
            150 => {
                if iv[MODE - 1] > p as i32 {
                    label = 240;
                    continue;
                }
                g1 = iv[G - 1] as usize;
                let ivmode = iv[MODE - 1];
                if ivmode > 0 {
                    iv[0] = 2;
                    for l in 0..p {
                        v[g1 - 1 + l] += dd7tpr(nn, r, &dr[l * nd..]);
                    }
                    if *n2 < n {
                        label = 270;
                    } else {
                        label = 40;
                    }
                    continue;
                }
                if ivmode < 0 && n > nd {
                    let t = dv2nrm(nn, r);
                    if t > v[RLIMIT - 1] {
                        label = 200;
                        continue;
                    }
                    v[F - 1] += 0.5 * t * t;
                }
                // 180: update D if desired
                if iv[DTYPE - 1] > 0 {
                    dd7upd(d, dr, iv, liv, lv, n, nd, nn, *n2, p, v);
                }
                let qtr1 = iv[QTR - 1] as usize;
                let rmat1 = iv[RMAT - 1] as usize;
                let mut qtr_b = v[qtr1 - 1..qtr1 - 1 + p].to_vec();
                let mut rmat_b = v[rmat1 - 1..rmat1 - 1 + lh].to_vec();
                dq7rad(nn, nd, p, &mut qtr_b, true, &mut rmat_b, dr, r);
                v[qtr1 - 1..qtr1 - 1 + p].copy_from_slice(&qtr_b);
                v[rmat1 - 1..rmat1 - 1 + lh].copy_from_slice(&rmat_b);
                iv[NF1 - 1] = 0;

                if *n2 < n {
                    label = 270;
                    continue;
                }
                iv[NF00 - 1] = iv[NFGCAL - 1];
                dl7vml(p, &mut v[g1 - 1..], &rmat_b, &qtr_b);
                iv[0] = 2;
                if ivmode == 0 || n <= nd {
                    label = 40;
                    continue;
                }
                let y1 = iv[Y - 1] as usize;
                iv[0] = 1;
                let mut g_b = v[g1 - 1..g1 - 1 + p].to_vec();
                let mut y_b = v[y1 - 1..y1 - 1 + p].to_vec();
                dg7lit(d, &mut g_b, iv, liv, lv, p, p, v, x, &mut y_b, cb);
                v[g1 - 1..g1 - 1 + p].copy_from_slice(&g_b);
                v[y1 - 1..y1 - 1 + p].copy_from_slice(&y_b);
                if iv[0] != 2 {
                    label = 220;
                } else {
                    label = 40;
                }
            }
            200 => {
                iv[TOOBIG - 1] = 1;
                label = 40;
            }
            210 => {
                iv[0] = 66;
                label = 290;
            }
            220 => {
                if iv[COVMAT - 1] != 0 || iv[REGD - 1] != 0 {
                    label = 290;
                    continue;
                }
                let k = iv[FDH - 1];
                if k <= 0 {
                    iv[COVMAT - 1] = k;
                    iv[REGD - 1] = k;
                    label = 290;
                    continue;
                }
                if iv[RDREQ - 1] <= 0 {
                    label = 290;
                    continue;
                }
                let mut i_flag = 0i32;
                if iv[RDREQ - 1] % 4 >= 2 {
                    i_flag = 1;
                }
                if iv[RDREQ - 1] % 2 == 1 && iv[COVREQ - 1].abs() <= 1 {
                    i_flag += 2;
                }
                if i_flag == 0 {
                    label = 250;
                    continue;
                }
                iv[MODE - 1] = p as i32 + i_flag;
                iv[NGCALL - 1] += 1;
                iv[NGCOV - 1] += 1;
                iv[CNVCOD - 1] = iv[0];
                if i_flag >= 2 {
                    let l = iv[H - 1].unsigned_abs() as usize;
                    dv7scp(lh, &mut v[l - 1..], 0.0);
                }
                label = 230;
            }
            230 => {
                iv[NFCOV - 1] += 1;
                iv[NFCALL - 1] += 1;
                iv[NFGCAL - 1] = iv[NFCALL - 1];
                iv[0] = -1;
                label = 260;
            }
            240 => {
                let l = iv[LMAT - 1] as usize;
                let l_b = v[l - 1..l - 1 + lh].to_vec();
                dn2lrd(dr, iv, &l_b, lh, liv, lv, nd, nn, p, r, rd, v);
                if *n2 < n {
                    label = 270;
                    continue;
                }
                if *n1 <= 1 {
                    let rmat1 = iv[RMAT - 1] as usize;
                    let mut rmat_b = vec![0.0; lh];
                    let mut qtr_dummy = r[..nn].to_vec();
                    dq7rad(nn, nd, p, &mut qtr_dummy, false, &mut rmat_b, dr, r);
                    v[rmat1 - 1..rmat1 - 1 + lh].copy_from_slice(&rmat_b);
                    iv[NF1 - 1] = 0;
                }
                label = 250;
            }
            250 => {
                let l = iv[LMAT - 1] as usize;
                let l_b = v[l - 1..l - 1 + lh].to_vec();
                dc7vfn(iv, &l_b, lh, liv, lv, n, p, v);
                label = 290;
            }
            260 => {
                *n2 = 0;
                label = 270;
            }
            270 => {
                *n1 = *n2 + 1;
                *n2 += nd;
                if *n2 > n {
                    *n2 = n;
                }
                return;
            }
            290 => {
                g1 = iv[G - 1] as usize;
                label = 300;
            }
            300 => {
                let g_buf = if g1 > 0 && g1 - 1 + p <= v.len() { v[g1 - 1..g1 - 1 + p].to_vec() } else { Vec::new() };
                cb.ditsum(d, &g_buf, iv, v, x);
                if iv[0] <= 6 && iv[RDREQ - 1] > 0 {
                    cb.dn2cvp(iv, p, v);
                }
                return;
            }
            _ => unreachable!(),
        }
    }
}

/// Revised iteration driver for NL2SOL with simple bounds.
// R: portsrc.f:DRN2GB
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn drn2gb<Cb: PortCallbacks>(
    b: &[f64],
    d: &mut [f64],
    dr: &mut [f64],
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    n: usize,
    nd: usize,
    n1: &mut usize,
    n2: &mut usize,
    p: usize,
    r: &mut [f64],
    rd: &mut [f64],
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    const DINIT: usize = 38;
    const DTYPE: usize = 16;
    const DTINIT: usize = 39;
    const D0INIT: usize = 40;
    const F: usize = 10;
    const G: usize = 28;
    const JCN: usize = 66;
    const JTOL: usize = 59;
    const MODE: usize = 35;
    const NEXTV: usize = 47;
    const NF0: usize = 68;
    const NF00: usize = 81;
    const NF1: usize = 69;
    const NFCALL: usize = 6;
    const NFCOV: usize = 52;
    const NFGCAL: usize = 7;
    const QTR: usize = 77;
    const RDREQ: usize = 57;
    const REGD: usize = 67;
    const RESTOR: usize = 9;
    const RLIMIT: usize = 46;
    const RMAT: usize = 78;
    const TOOBIG: usize = 2;
    const VNEED: usize = 4;

    let lh = p * (p + 1) / 2;
    if iv[0] == 0 {
        let _ = divset(1, iv, liv, lv, v);
    }
    let iv1 = iv[0];
    let mut nn = 0usize;
    let mut g1 = 0usize;

    let mut label = if iv1 <= 2 {
        nn = n2.saturating_sub(*n1) + 1;
        iv[RESTOR - 1] = 0;
        let i = iv1 + 4;
        if iv[TOOBIG - 1] == 0 {
            match i {
                1 | 3 | 6 => 150,
                2 => 130,
                4 | 5 => 120,
                _ => 40,
            }
        } else {
            if i != 5 {
                iv[0] = 2;
            }
            40
        }
    } else {
        10
    };

    loop {
        match label {
            10 => {
                if nd == 0 || p == 0 || n == 0 {
                    label = 220;
                    continue;
                }
                if iv1 == 14 {
                    label = 30;
                    continue;
                }
                if iv1 > 16 {
                    label = 270;
                    continue;
                }
                if iv1 < 12 {
                    label = 40;
                    continue;
                }
                if iv1 == 12 {
                    iv[0] = 13;
                }
                if iv[0] == 13 {
                    iv[VNEED - 1] += (p * (p + 15) / 2) as i32;
                }
                let mut dummy_g = x[..p].to_vec();
                let mut dummy_y = x[..p].to_vec();
                dg7itb(b, d, &mut dummy_g, iv, liv, lv, p, p, v, x, &mut dummy_y, cb);
                if iv[0] != 14 {
                    return;
                }
                iv[G - 1] = iv[NEXTV - 1];
                iv[JCN - 1] = iv[G - 1] + 2 * p as i32;
                iv[RMAT - 1] = iv[JCN - 1] + p as i32;
                iv[QTR - 1] = iv[RMAT - 1] + lh as i32;
                iv[JTOL - 1] = iv[QTR - 1] + 2 * p as i32;
                iv[NEXTV - 1] = iv[JTOL - 1] + 2 * p as i32;
                iv[RDREQ - 1] = 0;
                if iv1 == 13 {
                    return;
                }
                label = 30;
            }
            30 => {
                let jtol1 = iv[JTOL - 1] as usize;
                if v[DINIT - 1] >= 0.0 {
                    dv7scp(p, d, v[DINIT - 1]);
                }
                if v[DTINIT - 1] > 0.0 {
                    let dtinit = v[DTINIT - 1];
                    dv7scp(p, &mut v[jtol1 - 1..], dtinit);
                }
                if v[D0INIT - 1] > 0.0 {
                    let d0init = v[D0INIT - 1];
                    dv7scp(p, &mut v[jtol1 + p - 1..], d0init);
                }
                iv[NF0 - 1] = 0;
                iv[NF1 - 1] = 0;
                if nd >= n {
                    label = 40;
                    continue;
                }
                g1 = iv[G - 1] as usize;
                let y1 = g1 + p;
                let mut g_b = v[g1 - 1..g1 - 1 + p].to_vec();
                let mut y_b = v[y1 - 1..y1 - 1 + p].to_vec();
                dg7itb(b, d, &mut g_b, iv, liv, lv, p, p, v, x, &mut y_b, cb);
                v[g1 - 1..g1 - 1 + p].copy_from_slice(&g_b);
                v[y1 - 1..y1 - 1 + p].copy_from_slice(&y_b);
                if iv[0] != 1 {
                    label = 260;
                    continue;
                }
                v[F - 1] = 0.0;
                dv7scp(p, &mut v[g1 - 1..], 0.0);
                iv[0] = -1;
                let qtr1 = iv[QTR - 1] as usize;
                dv7scp(p, &mut v[qtr1 - 1..], 0.0);
                iv[REGD - 1] = 0;
                label = 100;
            }
            40 => {
                g1 = iv[G - 1] as usize;
                let y1 = g1 + p;
                let mut g_b = v[g1 - 1..g1 - 1 + p].to_vec();
                let mut y_b = v[y1 - 1..y1 - 1 + p].to_vec();
                dg7itb(b, d, &mut g_b, iv, liv, lv, p, p, v, x, &mut y_b, cb);
                v[g1 - 1..g1 - 1 + p].copy_from_slice(&g_b);
                v[y1 - 1..y1 - 1 + p].copy_from_slice(&y_b);
                if iv[0] == 2 {
                    label = 60;
                    continue;
                }
                if iv[0] > 2 {
                    label = 260;
                    continue;
                }
                v[F - 1] = 0.0;
                if iv[NF1 - 1] != 0 && iv[RESTOR - 1] == 2 {
                    iv[NF0 - 1] = iv[NF1 - 1];
                    dv7cpy(n, rd, r);
                    iv[REGD - 1] = 0;
                }
                label = 240;
            }
            60 => {
                g1 = iv[G - 1] as usize;
                let y1 = g1 + p;
                dv7scp(p, &mut v[g1 - 1..], 0.0);
                if iv[MODE - 1] > 0 {
                    label = 230;
                    continue;
                }
                let qtr1 = iv[QTR - 1] as usize;
                let rd1 = qtr1 + p;
                dv7scp(p, &mut v[qtr1 - 1..], 0.0);
                iv[REGD - 1] = 0;
                if nd < n || *n1 != 1 {
                    label = 90;
                    continue;
                }
                if iv[MODE - 1] < 0 {
                    label = 100;
                    continue;
                }
                if iv[NF1 - 1] == iv[NFGCAL - 1] {
                    dv7cpy(n, rd, r);
                } else if iv[NF0 - 1] == iv[NFGCAL - 1] {
                    dv7cpy(n, r, rd);
                } else {
                    label = 90;
                    continue;
                }
                dq7apl(nd, n, p, dr, rd, 0);
                let rd_diag = v[rd1 - 1..rd1 - 1 + p].to_vec();
                dr7tvm(nd, n.min(p), &mut v[y1 - 1..], &rd_diag, dr, rd);
                iv[REGD - 1] = 0;
                label = 110;
            }
            90 => {
                iv[0] = if iv[MODE - 1] < 0 { -3 } else { -2 };
                label = 100;
            }
            100 => {
                let y1 = iv[G - 1] as usize + p;
                dv7scp(p, &mut v[y1 - 1..], 0.0);
                label = 110;
            }
            110 => {
                let rmat1 = iv[RMAT - 1] as usize;
                dv7scp(lh, &mut v[rmat1 - 1..], 0.0);
                label = 240;
            }
            120 => {
                let t = dv2nrm(nn, r);
                if t > v[RLIMIT - 1] {
                    label = 210;
                    continue;
                }
                v[F - 1] += 0.5 * t * t;
                if *n2 < n {
                    label = 250;
                    continue;
                }
                if *n1 == 1 {
                    iv[NF1 - 1] = iv[NFCALL - 1];
                }
                label = 40;
            }
            130 => {
                let y1 = iv[G - 1] as usize + p;
                for l in 0..p {
                    v[y1 - 1 + l] += dd7tpr(nn, &dr[l * nd..], r);
                }
                if *n2 < n {
                    label = 250;
                    continue;
                }
                iv[0] = if *n1 > 1 { -3 } else { 2 };
                label = 240;
            }
            150 => {
                g1 = iv[G - 1] as usize;
                let ivmode = iv[MODE - 1];
                if ivmode > 0 {
                    iv[0] = 2;
                    for l in 0..p {
                        v[g1 - 1 + l] += dd7tpr(nn, r, &dr[l * nd..]);
                    }
                    if *n2 < n {
                        label = 250;
                    } else {
                        label = 40;
                    }
                    continue;
                }
                if ivmode < 0 && n > nd {
                    let t = dv2nrm(nn, r);
                    if t > v[RLIMIT - 1] {
                        label = 210;
                        continue;
                    }
                    v[F - 1] += 0.5 * t * t;
                }
                if iv[DTYPE - 1] > 0 {
                    dd7upd(d, dr, iv, liv, lv, n, nd, nn, *n2, p, v);
                }
                let qtr1 = iv[QTR - 1] as usize;
                let rmat1 = iv[RMAT - 1] as usize;
                let mut qtr_b = v[qtr1 - 1..qtr1 - 1 + p].to_vec();
                let mut rmat_b = v[rmat1 - 1..rmat1 - 1 + lh].to_vec();
                dq7rad(nn, nd, p, &mut qtr_b, true, &mut rmat_b, dr, r);
                v[qtr1 - 1..qtr1 - 1 + p].copy_from_slice(&qtr_b);
                v[rmat1 - 1..rmat1 - 1 + lh].copy_from_slice(&rmat_b);
                iv[NF1 - 1] = 0;

                if *n1 <= 1 {
                    if *n2 < n {
                        label = 250;
                        continue;
                    }
                    let rd1_base = qtr1 + p;
                    let mut l = rmat1 - 1;
                    for i in 1..=p {
                        l += i;
                        v[rd1_base + i - 2] = v[l - 1];
                    }
                }
                if *n2 < n {
                    label = 250;
                    continue;
                }
                iv[NF00 - 1] = iv[NFGCAL - 1];
                dl7vml(p, &mut v[g1 - 1..], &rmat_b, &qtr_b);
                iv[0] = 2;
                if ivmode == 0 || n <= nd {
                    label = 40;
                    continue;
                }
                let y1 = g1 + p;
                iv[0] = 1;
                let mut g_b = v[g1 - 1..g1 - 1 + p].to_vec();
                let mut y_b = v[y1 - 1..y1 - 1 + p].to_vec();
                dg7itb(b, d, &mut g_b, iv, liv, lv, p, p, v, x, &mut y_b, cb);
                v[g1 - 1..g1 - 1 + p].copy_from_slice(&g_b);
                v[y1 - 1..y1 - 1 + p].copy_from_slice(&y_b);
                if iv[0] != 2 {
                    label = 260;
                } else {
                    label = 40;
                }
            }
            210 => {
                iv[TOOBIG - 1] = 1;
                label = 40;
            }
            220 => {
                iv[0] = 66;
                label = 260;
            }
            230 => {
                iv[NFCOV - 1] += 1;
                iv[NFCALL - 1] += 1;
                iv[NFGCAL - 1] = iv[NFCALL - 1];
                iv[0] = -1;
                label = 240;
            }
            240 => {
                *n2 = 0;
                label = 250;
            }
            250 => {
                *n1 = *n2 + 1;
                *n2 += nd;
                if *n2 > n {
                    *n2 = n;
                }
                return;
            }
            260 => {
                g1 = iv[G - 1] as usize;
                label = 270;
            }
            270 => {
                let g_buf = if g1 > 0 && g1 - 1 + p <= v.len() { v[g1 - 1..g1 - 1 + p].to_vec() } else { Vec::new() };
                cb.ditsum(d, &g_buf, iv, v, x);
                return;
            }
            _ => unreachable!(),
        }
    }
}

/// Unified `nlsb_iterate` wrapper matching GNU R's `port.c:nlsb_iterate`.
// R: port.c:nlsb_iterate
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn nlsb_iterate<Cb: PortCallbacks>(
    b: Option<&[f64]>,
    d: &mut [f64],
    dr: &mut [f64],
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    n: usize,
    nd: usize,
    p: usize,
    r: &mut [f64],
    rd: &mut [f64],
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    let mut n1 = 1usize;
    let mut n2 = nd;
    if let Some(bounds) = b {
        drn2gb(bounds, d, dr, iv, liv, lv, n, nd, &mut n1, &mut n2, p, r, rd, v, x, cb);
    } else {
        drn2g(d, dr, iv, liv, lv, n, nd, &mut n1, &mut n2, p, r, rd, v, x, cb);
    }
}
