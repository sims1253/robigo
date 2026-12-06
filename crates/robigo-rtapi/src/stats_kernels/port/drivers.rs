//! PORT optimizer unconstrained and box-constrained general minimization
//! reverse-communication drivers (`drmnf`, `drmnfb`, `drmng`, `drmngb`,
//! `drmnh`, `drmnhb`, and `nlminb_iterate`).

use super::assess::{da7sst, dd7dup, ds3grd, ds7grd};
use super::linalg::{
    dl7itv_inplace, dl7ivm, dl7tvm, dl7upd_inplace, dl7vml, dl7vml_inplace, dq7rsh, ds7ipr, ds7lvm, dw7zbf,
};
use super::trust::{dd7dgb, dd7dog, dg7qsb, dg7qts};
use super::util::{
    PortCallbacks, dd7tpr, divset, dparck, drldst, dv2axy, dv2nrm, dv7cpy, dv7ipr, dv7scp, dv7vmp, dv7vmp_inplace_y,
    i7pnvr, i7shft,
};

/// Unconstrained minimization with BFGS + double-dogleg (`portsrc.f:DRMNG`).
// R: portsrc.f:DRMNG
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn drmng<Cb: PortCallbacks>(
    d: &mut [f64],
    fx: f64,
    g: &[f64],
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    n: usize,
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    const CNVCOD: usize = 55;
    const DG: usize = 37;
    const G0: usize = 48;
    const INITH: usize = 25;
    const IRC: usize = 29;
    const KAGQT: usize = 33;
    const MODE: usize = 35;
    const MODEL: usize = 5;
    const MXFCAL: usize = 17;
    const MXITER: usize = 18;
    const NFCALL: usize = 6;
    const NFGCAL: usize = 7;
    const NGCALL: usize = 30;
    const NITER: usize = 31;
    const NWTSTP: usize = 34;
    const RADINC: usize = 8;
    const RESTOR: usize = 9;
    const STEP: usize = 40;
    const STGLIM: usize = 11;
    const STLSTG: usize = 41;
    const TOOBIG: usize = 2;
    const VNEED: usize = 4;
    const XIRC: usize = 13;
    const X0: usize = 43;

    const DGNORM: usize = 1;
    const DINIT: usize = 38;
    const DSTNRM: usize = 2;
    const DST0: usize = 3;
    const F: usize = 10;
    const F0: usize = 13;
    const FDIF: usize = 11;
    const GTHG: usize = 44;
    const GTSTEP: usize = 4;
    const INCFAC: usize = 23;
    const LMAT: usize = 42;
    const LMAX0: usize = 35;
    const LMAXS: usize = 36;
    const NEXTV: usize = 47;
    const NREDUC: usize = 6;
    const PREDUC: usize = 7;
    const RADFAC: usize = 16;
    const RADIUS: usize = 8;
    const RAD0: usize = 9;
    const RELDX: usize = 17;
    const TUNER4: usize = 29;
    const TUNER5: usize = 30;

    #[derive(Clone, Copy)]
    enum L {
        L10,
        L20,
        L50,
        L60,
        L80,
        L90,
        L100,
        L110,
        L120,
        L130,
        L140,
        L150,
        L190,
        L200,
        L280,
        L290,
        L300,
        L340,
        L350,
    }

    let mut rstrst = 3i32;
    let mut lbl = match iv[0] {
        1 => L::L50,
        2 => L::L60,
        _ => {
            if iv[0] == 0 {
                let _ = divset(2, iv, liv, lv, v);
            }
            if iv[0] == 12 || iv[0] == 13 {
                iv[VNEED - 1] += (n * (n + 13) / 2) as i32;
            }
            dparck(2, d, iv, liv, lv, n, v);
            let i = iv[0] - 2;
            if i > 12 {
                return;
            }
            match i {
                1..=6 => L::L190,
                7 | 9 => L::L120,
                8 => L::L90,
                10 | 11 => L::L10,
                12 => L::L20,
                _ => return,
            }
        }
    };

    loop {
        match lbl {
            L::L10 => {
                let l = iv[LMAT - 1];
                iv[X0 - 1] = l + (n * (n + 1) / 2) as i32;
                iv[STEP - 1] = iv[X0 - 1] + n as i32;
                iv[STLSTG - 1] = iv[STEP - 1] + n as i32;
                iv[G0 - 1] = iv[STLSTG - 1] + n as i32;
                iv[NWTSTP - 1] = iv[G0 - 1] + n as i32;
                iv[DG - 1] = iv[NWTSTP - 1] + n as i32;
                iv[NEXTV - 1] = iv[DG - 1] + n as i32;
                if iv[0] == 13 {
                    iv[0] = 14;
                    return;
                }
                lbl = L::L20;
            }
            L::L20 => {
                iv[NITER - 1] = 0;
                iv[NFCALL - 1] = 1;
                iv[NGCALL - 1] = 1;
                iv[NFGCAL - 1] = 1;
                iv[MODE - 1] = -1;
                iv[MODEL - 1] = 1;
                iv[STGLIM - 1] = 1;
                iv[TOOBIG - 1] = 0;
                iv[CNVCOD - 1] = 0;
                iv[RADINC - 1] = 0;
                v[RAD0 - 1] = 0.0;
                if v[DINIT - 1] >= 0.0 {
                    dv7scp(n, d, v[DINIT - 1]);
                }
                if iv[INITH - 1] == 1 {
                    let l = (iv[LMAT - 1] - 1) as usize;
                    dv7scp(n * (n + 1) / 2, &mut v[l..], 0.0);
                    let mut k = l;
                    for i in 1..=n {
                        k += i;
                        let mut t = d[i - 1];
                        if t <= 0.0 {
                            t = 1.0;
                        }
                        v[k - 1] = t;
                    }
                }
                iv[0] = 1;
                return;
            }
            L::L50 => {
                v[F - 1] = fx;
                if iv[MODE - 1] >= 0 {
                    lbl = L::L190;
                } else {
                    v[F0 - 1] = fx;
                    iv[0] = 2;
                    if iv[TOOBIG - 1] == 0 {
                        return;
                    }
                    iv[0] = 63;
                    lbl = L::L350;
                }
            }
            L::L60 => {
                if iv[TOOBIG - 1] != 0 {
                    iv[0] = 65;
                    lbl = L::L350;
                } else {
                    let dg1 = (iv[DG - 1] - 1) as usize;
                    dv7vmp(n, &mut v[dg1..], g, d, -1);
                    v[DGNORM - 1] = dv2nrm(n, &v[dg1..]);
                    if iv[CNVCOD - 1] != 0 {
                        lbl = L::L340;
                    } else if iv[MODE - 1] == 0 {
                        lbl = L::L300;
                    } else {
                        v[RADIUS - 1] = v[LMAX0 - 1];
                        iv[MODE - 1] = 0;
                        lbl = L::L80;
                    }
                }
            }
            L::L80 => {
                cb.ditsum(d, g, iv, v, x);
                lbl = L::L90;
            }
            L::L90 => {
                let k = iv[NITER - 1];
                if k >= iv[MXITER - 1] {
                    iv[0] = 10;
                    lbl = L::L350;
                } else {
                    lbl = L::L100;
                }
            }
            L::L100 => {
                let k = iv[NITER - 1];
                iv[NITER - 1] = k + 1;
                if k > 0 {
                    v[RADIUS - 1] = v[RADFAC - 1] * v[DSTNRM - 1];
                }
                let g01 = (iv[G0 - 1] - 1) as usize;
                let x01 = (iv[X0 - 1] - 1) as usize;
                v[F0 - 1] = v[F - 1];
                iv[IRC - 1] = 4;
                iv[KAGQT - 1] = -1;
                dv7cpy(n, &mut v[x01..], x);
                dv7cpy(n, &mut v[g01..], g);
                lbl = L::L110;
            }
            L::L110 => {
                if cb.stopx() {
                    iv[0] = 11;
                    lbl = L::L140;
                } else {
                    lbl = L::L130;
                }
            }
            L::L120 => {
                if v[F - 1] < v[F0 - 1] {
                    v[RADFAC - 1] = 1.0;
                    lbl = L::L100;
                } else {
                    lbl = L::L130;
                }
            }
            L::L130 => {
                if iv[NFCALL - 1] >= iv[MXFCAL - 1] {
                    iv[0] = 9;
                    lbl = L::L140;
                } else {
                    lbl = L::L150;
                }
            }
            L::L140 => {
                if v[F - 1] >= v[F0 - 1] {
                    lbl = L::L350;
                } else {
                    iv[CNVCOD - 1] = iv[0];
                    lbl = L::L290;
                }
            }
            L::L150 => {
                let step1 = (iv[STEP - 1] - 1) as usize;
                let dg1 = (iv[DG - 1] - 1) as usize;
                let nwtst1 = (iv[NWTSTP - 1] - 1) as usize;
                if iv[KAGQT - 1] < 0 {
                    let l = (iv[LMAT - 1] - 1) as usize;
                    let mut nwt_buf = vec![0.0_f64; n];
                    dl7ivm(n, &mut nwt_buf, &v[l..], g);
                    v[NREDUC - 1] = 0.5 * dd7tpr(n, &nwt_buf, &nwt_buf);
                    dl7itv_inplace(n, &mut nwt_buf, &v[l..]);
                    v[nwtst1..nwtst1 + n].copy_from_slice(&nwt_buf);
                    let mut stp_buf = vec![0.0_f64; n];
                    dv7vmp(n, &mut stp_buf, &nwt_buf, d, 1);
                    v[DST0 - 1] = dv2nrm(n, &stp_buf);
                    dv7vmp_inplace_y(n, &mut v[dg1..], d, -1);
                    dl7tvm(n, &mut stp_buf, &v[l..], &v[dg1..]);
                    v[GTHG - 1] = dv2nrm(n, &stp_buf);
                    v[step1..step1 + n].copy_from_slice(&stp_buf);
                    iv[KAGQT - 1] = 0;
                }
                let dig_copy = v[dg1..dg1 + n].to_vec();
                let nwt_copy = v[nwtst1..nwtst1 + n].to_vec();
                let mut stp_buf = vec![0.0_f64; n];
                dd7dog(&dig_copy, lv, n, &nwt_copy, &mut stp_buf, v);
                v[step1..step1 + n].copy_from_slice(&stp_buf);

                if iv[IRC - 1] == 6 {
                    if iv[RESTOR - 1] != 2 {
                        lbl = L::L190;
                    } else {
                        rstrst = 2;
                        lbl = L::L200;
                    }
                } else {
                    iv[TOOBIG - 1] = 0;
                    if v[DSTNRM - 1] <= 0.0 {
                        lbl = L::L190;
                    } else if iv[IRC - 1] == 5 && v[RADFAC - 1] > 1.0 && v[PREDUC - 1] <= 1.2 * v[FDIF - 1] {
                        if iv[RESTOR - 1] != 2 {
                            lbl = L::L190;
                        } else {
                            rstrst = 0;
                            lbl = L::L200;
                        }
                    } else {
                        let x01 = (iv[X0 - 1] - 1) as usize;
                        dv2axy(n, x, 1.0, &v[step1..], &v[x01..]);
                        iv[NFCALL - 1] += 1;
                        iv[0] = 1;
                        return;
                    }
                }
            }
            L::L190 => {
                rstrst = 3;
                lbl = L::L200;
            }
            L::L200 => {
                let x01 = (iv[X0 - 1] - 1) as usize;
                v[RELDX - 1] = drldst(n, d, x, &v[x01..]);
                da7sst(iv, liv, lv, v);
                let step1 = (iv[STEP - 1] - 1) as usize;
                let lstgst = (iv[STLSTG - 1] - 1) as usize;
                match iv[RESTOR - 1] {
                    1 => dv7cpy(n, x, &v[x01..]),
                    2 => v.copy_within(step1..step1 + n, lstgst),
                    3 => {
                        v.copy_within(lstgst..lstgst + n, step1);
                        dv2axy(n, x, 1.0, &v[step1..], &v[x01..]);
                        v[RELDX - 1] = drldst(n, d, x, &v[x01..]);
                        iv[RESTOR - 1] = rstrst;
                    }
                    _ => {}
                }
                let k = iv[IRC - 1];
                match k {
                    1 | 5 => {
                        v[RADIUS - 1] = v[RADFAC - 1] * v[DSTNRM - 1];
                        lbl = L::L110;
                    }
                    2..=4 => lbl = L::L280,
                    6 => {
                        v[RADIUS - 1] = v[LMAXS - 1];
                        lbl = L::L150;
                    }
                    7..=12 => {
                        iv[CNVCOD - 1] = k - 4;
                        if v[F - 1] >= v[F0 - 1] || iv[XIRC - 1] == 14 {
                            lbl = L::L340;
                        } else {
                            iv[XIRC - 1] = 14;
                            lbl = L::L280;
                        }
                    }
                    13 => {
                        iv[0] = 64;
                        lbl = L::L350;
                    }
                    14 => lbl = L::L300,
                    _ => return,
                }
            }
            L::L280 => {
                if iv[IRC - 1] == 3 {
                    let step1 = (iv[STEP - 1] - 1) as usize;
                    let temp1 = (iv[STLSTG - 1] - 1) as usize;
                    let l = (iv[LMAT - 1] - 1) as usize;
                    let mut tmp = vec![0.0_f64; n];
                    dl7tvm(n, &mut tmp, &v[l..], &v[step1..]);
                    dl7vml_inplace(n, &mut tmp, &v[l..]);
                    v[temp1..temp1 + n].copy_from_slice(&tmp);
                }
                lbl = L::L290;
            }
            L::L290 => {
                iv[NGCALL - 1] += 1;
                iv[0] = 2;
                return;
            }
            L::L300 => {
                let g01 = (iv[G0 - 1] - 1) as usize;
                for i in 0..n {
                    v[g01 + i] = g[i] - v[g01 + i];
                }
                let step1 = (iv[STEP - 1] - 1) as usize;
                let temp1 = (iv[STLSTG - 1] - 1) as usize;
                if iv[IRC - 1] == 3 {
                    for i in 0..n {
                        v[temp1 + i] = (v[temp1 + i] - v[g01 + i]) / d[i];
                    }
                    if dv2nrm(n, &v[temp1..]) <= v[DGNORM - 1] * v[TUNER4 - 1]
                        || dd7tpr(n, g, &v[step1..]) < v[GTSTEP - 1] * v[TUNER5 - 1]
                    {
                        v[RADFAC - 1] = v[INCFAC - 1];
                    }
                }
                let w_off = (iv[NWTSTP - 1] - 1) as usize;
                let z_off = (iv[X0 - 1] - 1) as usize;
                let l_off = (iv[LMAT - 1] - 1) as usize;
                let mut w_buf = vec![0.0_f64; n];
                let mut z_buf = vec![0.0_f64; n];
                dw7zbf(&v[l_off..], n, &v[step1..], &mut w_buf, &v[g01..], &mut z_buf);
                let mut beta = vec![0.0_f64; n];
                let mut gamma = vec![0.0_f64; n];
                let mut lambda = vec![0.0_f64; n];
                dl7upd_inplace(&mut beta, &mut gamma, &mut v[l_off..], &mut lambda, n, &mut w_buf, &mut z_buf);
                v[temp1..temp1 + n].copy_from_slice(&beta);
                v[step1..step1 + n].copy_from_slice(&gamma);
                v[g01..g01 + n].copy_from_slice(&lambda);
                v[w_off..w_off + n].copy_from_slice(&w_buf);
                v[z_off..z_off + n].copy_from_slice(&z_buf);
                iv[0] = 2;
                lbl = L::L80;
            }
            L::L340 => {
                iv[0] = iv[CNVCOD - 1];
                iv[CNVCOD - 1] = 0;
                lbl = L::L350;
            }
            L::L350 => {
                cb.ditsum(d, g, iv, v, x);
                return;
            }
        }
    }
}

/// Box-constrained minimization with BFGS + double-dogleg (`portsrc.f:DRMNGB`).
// R: portsrc.f:DRMNGB
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn drmngb<Cb: PortCallbacks>(
    b: &[f64],
    d: &mut [f64],
    fx: f64,
    g: &[f64],
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    n: usize,
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    const CNVCOD: usize = 55;
    const DG: usize = 37;
    const INITH: usize = 25;
    const IRC: usize = 29;
    const IVNEED: usize = 3;
    const KAGQT: usize = 33;
    const MODE: usize = 35;
    const MODEL: usize = 5;
    const MXFCAL: usize = 17;
    const MXITER: usize = 18;
    const NC: usize = 48;
    const NEXTIV: usize = 46;
    const NEXTV: usize = 47;
    const NFCALL: usize = 6;
    const NFGCAL: usize = 7;
    const NGCALL: usize = 30;
    const NITER: usize = 31;
    const NWTSTP: usize = 34;
    const PERM: usize = 58;
    const RADINC: usize = 8;
    const RESTOR: usize = 9;
    const STEP: usize = 40;
    const STGLIM: usize = 11;
    const STLSTG: usize = 41;
    const TOOBIG: usize = 2;
    const XIRC: usize = 13;
    const X0: usize = 43;

    const DGNORM: usize = 1;
    const DINIT: usize = 38;
    const DSTNRM: usize = 2;
    const F: usize = 10;
    const F0: usize = 13;
    const FDIF: usize = 11;
    const GTSTEP: usize = 4;
    const INCFAC: usize = 23;
    const LMAT: usize = 42;
    const LMAX0: usize = 35;
    const LMAXS: usize = 36;
    const PREDUC: usize = 7;
    const RADFAC: usize = 16;
    const RADIUS: usize = 8;
    const RAD0: usize = 9;
    const RELDX: usize = 17;
    const TUNER4: usize = 29;
    const TUNER5: usize = 30;
    const VNEED: usize = 4;

    let project_x = |x: &mut [f64]| {
        for i in 0..n {
            if x[i] < b[2 * i] {
                x[i] = b[2 * i];
            }
            if x[i] > b[2 * i + 1] {
                x[i] = b[2 * i + 1];
            }
        }
    };

    #[derive(Clone, Copy)]
    enum L {
        L20,
        L30,
        L70,
        L80,
        L140,
        L150,
        L160,
        L180,
        L190,
        L200,
        L210,
        L220,
        L250,
        L260,
        L340,
        L360,
        L370,
        L420,
        L430,
    }

    let mut rstrst = 3i32;
    let mut lbl = match iv[0] {
        1 => L::L70,
        2 => L::L80,
        _ => {
            if iv[0] == 0 {
                let _ = divset(2, iv, liv, lv, v);
            }
            if iv[0] == 12 || iv[0] == 13 {
                iv[VNEED - 1] += (n * (n + 19) / 2) as i32;
                iv[IVNEED - 1] += n as i32;
            }
            dparck(2, d, iv, liv, lv, n, v);
            let i = iv[0] - 2;
            if i > 12 {
                return;
            }
            match i {
                1..=6 => L::L250,
                7 | 9 => L::L190,
                8 => L::L150,
                10 | 11 => L::L20,
                12 => L::L30,
                _ => return,
            }
        }
    };

    loop {
        match lbl {
            L::L20 => {
                let l = iv[LMAT - 1];
                iv[X0 - 1] = l + (n * (n + 1) / 2) as i32;
                iv[STEP - 1] = iv[X0 - 1] + 2 * n as i32;
                iv[STLSTG - 1] = iv[STEP - 1] + 2 * n as i32;
                iv[NWTSTP - 1] = iv[STLSTG - 1] + n as i32;
                iv[DG - 1] = iv[NWTSTP - 1] + 2 * n as i32;
                iv[NEXTV - 1] = iv[DG - 1] + 2 * n as i32;
                iv[NEXTIV - 1] = iv[PERM - 1] + n as i32;
                if iv[0] == 13 {
                    iv[0] = 14;
                    return;
                }
                lbl = L::L30;
            }
            L::L30 => {
                iv[NITER - 1] = 0;
                iv[NFCALL - 1] = 1;
                iv[NGCALL - 1] = 1;
                iv[NFGCAL - 1] = 1;
                iv[MODE - 1] = -1;
                iv[MODEL - 1] = 1;
                iv[STGLIM - 1] = 1;
                iv[TOOBIG - 1] = 0;
                iv[CNVCOD - 1] = 0;
                iv[RADINC - 1] = 0;
                iv[NC - 1] = n as i32;
                v[RAD0 - 1] = 0.0;

                let ipi = (iv[PERM - 1] - 1) as usize;
                for i in 0..n {
                    iv[ipi + i] = (i + 1) as i32;
                    if b[2 * i] > b[2 * i + 1] {
                        iv[0] = 82;
                        lbl = L::L430;
                        break;
                    }
                }
                if matches!(lbl, L::L430) {
                    continue;
                }
                if v[DINIT - 1] >= 0.0 {
                    dv7scp(n, d, v[DINIT - 1]);
                }
                if iv[INITH - 1] == 1 {
                    let l = (iv[LMAT - 1] - 1) as usize;
                    dv7scp(n * (n + 1) / 2, &mut v[l..], 0.0);
                    let mut k = l;
                    for i in 1..=n {
                        k += i;
                        let mut t = d[i - 1];
                        if t <= 0.0 {
                            t = 1.0;
                        }
                        v[k - 1] = t;
                    }
                }
                iv[0] = 1;
                project_x(x);
                return;
            }
            L::L70 => {
                v[F - 1] = fx;
                if iv[MODE - 1] >= 0 {
                    lbl = L::L250;
                } else {
                    v[F0 - 1] = fx;
                    iv[0] = 2;
                    if iv[TOOBIG - 1] == 0 {
                        return;
                    }
                    iv[0] = 63;
                    lbl = L::L430;
                }
            }
            L::L80 => {
                if iv[TOOBIG - 1] != 0 {
                    iv[0] = 65;
                    lbl = L::L430;
                } else {
                    let ipi = (iv[PERM - 1] - 1) as usize;
                    let mut ipn = ipi + n;
                    let mut n1 = n;
                    let l_off = (iv[LMAT - 1] - 1) as usize;
                    let k = n - (iv[NC - 1] as usize);
                    let mut dummy_qtr = [0.0_f64; 0];
                    let mut w_buf = vec![0.0_f64; n];
                    for i in 1..=n {
                        ipn -= 1;
                        let j = iv[ipn] as usize;
                        let fix = b[2 * (j - 1)] >= b[2 * (j - 1) + 1]
                            || (x[j - 1] <= b[2 * (j - 1)] && g[j - 1] > 0.0)
                            || (x[j - 1] >= b[2 * (j - 1) + 1] && g[j - 1] < 0.0);
                        if !fix {
                            if i <= k {
                                iv[CNVCOD - 1] = 0;
                            }
                        } else {
                            let i1 = n + 1 - i;
                            if i1 < n1 {
                                i7shft(n1, i1 as i32, &mut iv[ipi..]);
                                dq7rsh(i1, n1, false, &mut dummy_qtr, &mut v[l_off..], &mut w_buf);
                            }
                            n1 -= 1;
                        }
                    }
                    iv[NC - 1] = n1 as i32;
                    v[DGNORM - 1] = 0.0;
                    if n1 > 0 {
                        let dg1 = (iv[DG - 1] - 1) as usize;
                        dv7vmp(n, &mut v[dg1..], g, d, -1);
                        dv7ipr(n, &iv[ipi..], &mut v[dg1..]);
                        v[DGNORM - 1] = dv2nrm(n1, &v[dg1..]);
                    }
                    if iv[CNVCOD - 1] != 0 {
                        lbl = L::L420;
                    } else if iv[MODE - 1] == 0 {
                        lbl = L::L370;
                    } else {
                        v[RADIUS - 1] = v[LMAX0 - 1];
                        iv[MODE - 1] = 0;
                        lbl = L::L140;
                    }
                }
            }
            L::L140 => {
                cb.ditsum(d, g, iv, v, x);
                lbl = L::L150;
            }
            L::L150 => {
                if iv[NITER - 1] >= iv[MXITER - 1] {
                    iv[0] = 10;
                    lbl = L::L430;
                } else {
                    lbl = L::L160;
                }
            }
            L::L160 => {
                let k = iv[NITER - 1];
                iv[NITER - 1] = k + 1;
                if k > 0 {
                    let t = v[RADFAC - 1] * v[DSTNRM - 1];
                    if v[RADFAC - 1] < 1.0 || t > v[RADIUS - 1] {
                        v[RADIUS - 1] = t;
                    }
                }
                let x01 = (iv[X0 - 1] - 1) as usize;
                v[F0 - 1] = v[F - 1];
                iv[IRC - 1] = 4;
                iv[KAGQT - 1] = -1;
                dv7cpy(n, &mut v[x01..], x);
                lbl = L::L180;
            }
            L::L180 => {
                if cb.stopx() {
                    iv[0] = 11;
                    lbl = L::L210;
                } else {
                    lbl = L::L200;
                }
            }
            L::L190 => {
                if v[F - 1] < v[F0 - 1] {
                    v[RADFAC - 1] = 1.0;
                    lbl = L::L160;
                } else {
                    lbl = L::L200;
                }
            }
            L::L200 => {
                if iv[NFCALL - 1] >= iv[MXFCAL - 1] {
                    iv[0] = 9;
                    lbl = L::L210;
                } else {
                    lbl = L::L220;
                }
            }
            L::L210 => {
                if v[F - 1] >= v[F0 - 1] {
                    lbl = L::L430;
                } else {
                    iv[CNVCOD - 1] = iv[0];
                    lbl = L::L360;
                }
            }
            L::L220 => {
                let step1 = (iv[STEP - 1] - 1) as usize;
                let dg1 = (iv[DG - 1] - 1) as usize;
                let nwtst1 = (iv[NWTSTP - 1] - 1) as usize;
                let w1 = nwtst1 + n;
                let dstep1 = step1 + n;
                let ipi = (iv[PERM - 1] - 1) as usize;
                let l_off = (iv[LMAT - 1] - 1) as usize;
                let tg1 = dg1 + n;
                let x01 = (iv[X0 - 1] - 1) as usize;
                let td1 = x01 + n;

                let mut dig_b = v[dg1..dg1 + n].to_vec();
                let mut dst_b = v[dstep1..dstep1 + n].to_vec();
                let mut l_b = v[l_off..l_off + n * (n + 1) / 2].to_vec();
                let mut nwt_b = v[nwtst1..nwtst1 + n].to_vec();
                let mut step_b = v[step1..step1 + n].to_vec();
                let mut td_b = v[td1..td1 + n].to_vec();
                let mut tg_b = v[tg1..tg1 + n].to_vec();
                let mut w_b = v[w1..w1 + n].to_vec();
                let x0_b = v[x01..x01 + n].to_vec();
                let mut ka = iv[KAGQT - 1];
                let nc = iv[NC - 1] as usize;
                dd7dgb(
                    b,
                    d,
                    &mut dig_b,
                    &mut dst_b,
                    g,
                    &mut iv[ipi..],
                    &mut ka,
                    &mut l_b,
                    lv,
                    n,
                    nc,
                    &mut nwt_b,
                    &mut step_b,
                    &mut td_b,
                    &mut tg_b,
                    v,
                    &mut w_b,
                    &x0_b,
                );
                iv[KAGQT - 1] = ka;
                v[dg1..dg1 + n].copy_from_slice(&dig_b);
                v[dstep1..dstep1 + n].copy_from_slice(&dst_b);
                v[l_off..l_off + n * (n + 1) / 2].copy_from_slice(&l_b);
                v[nwtst1..nwtst1 + n].copy_from_slice(&nwt_b);
                v[step1..step1 + n].copy_from_slice(&step_b);
                v[td1..td1 + n].copy_from_slice(&td_b);
                v[tg1..tg1 + n].copy_from_slice(&tg_b);
                v[w1..w1 + n].copy_from_slice(&w_b);

                if iv[IRC - 1] == 6 {
                    if iv[RESTOR - 1] != 2 {
                        lbl = L::L250;
                    } else {
                        rstrst = 2;
                        lbl = L::L260;
                    }
                } else {
                    iv[TOOBIG - 1] = 0;
                    if v[DSTNRM - 1] <= 0.0 {
                        lbl = L::L250;
                    } else if iv[IRC - 1] == 5 && v[RADFAC - 1] > 1.0 && v[PREDUC - 1] <= 1.2 * v[FDIF - 1] {
                        if iv[RESTOR - 1] != 2 {
                            lbl = L::L250;
                        } else {
                            rstrst = 0;
                            lbl = L::L260;
                        }
                    } else {
                        dv2axy(n, x, 1.0, &v[step1..], &v[x01..]);
                        iv[NFCALL - 1] += 1;
                        iv[0] = 1;
                        project_x(x);
                        return;
                    }
                }
            }
            L::L250 => {
                rstrst = 3;
                lbl = L::L260;
            }
            L::L260 => {
                let x01 = (iv[X0 - 1] - 1) as usize;
                v[RELDX - 1] = drldst(n, d, x, &v[x01..]);
                da7sst(iv, liv, lv, v);
                let step1 = (iv[STEP - 1] - 1) as usize;
                let lstgst = (iv[STLSTG - 1] - 1) as usize;
                match iv[RESTOR - 1] {
                    1 => dv7cpy(n, x, &v[x01..]),
                    2 => dv7cpy(n, &mut v[lstgst..], x),
                    3 => {
                        dv7cpy(n, x, &v[lstgst..]);
                        let x0_copy = v[x01..x01 + n].to_vec();
                        dv2axy(n, &mut v[step1..], -1.0, &x0_copy, x);
                        v[RELDX - 1] = drldst(n, d, x, &x0_copy);
                        iv[RESTOR - 1] = rstrst;
                    }
                    _ => {}
                }
                let k = iv[IRC - 1];
                match k {
                    1 | 5 => {
                        v[RADIUS - 1] = v[RADFAC - 1] * v[DSTNRM - 1];
                        lbl = L::L180;
                    }
                    2..=4 => lbl = L::L340,
                    6 => {
                        v[RADIUS - 1] = v[LMAXS - 1];
                        lbl = L::L220;
                    }
                    7..=12 => {
                        iv[CNVCOD - 1] = k - 4;
                        if v[F - 1] >= v[F0 - 1] || iv[XIRC - 1] == 14 {
                            lbl = L::L420;
                        } else {
                            iv[XIRC - 1] = 14;
                            lbl = L::L340;
                        }
                    }
                    13 => {
                        iv[0] = 64;
                        lbl = L::L430;
                    }
                    14 => lbl = L::L370,
                    _ => return,
                }
            }
            L::L340 => {
                let x01 = (iv[X0 - 1] - 1) as usize;
                let step1 = (iv[STEP - 1] - 1) as usize;
                let x0_copy = v[x01..x01 + n].to_vec();
                dv2axy(n, &mut v[step1..], -1.0, &x0_copy, x);
                if iv[IRC - 1] == 3 {
                    let ipi = (iv[PERM - 1] - 1) as usize;
                    let mut x0_tmp = v[step1..step1 + n].to_vec();
                    dv7ipr(n, &iv[ipi..], &mut x0_tmp);
                    let l_off = (iv[LMAT - 1] - 1) as usize;
                    let temp1 = (iv[STLSTG - 1] - 1) as usize;
                    let mut tmp = vec![0.0_f64; n];
                    dl7tvm(n, &mut tmp, &v[l_off..], &x0_tmp);
                    dl7vml(n, &mut x0_tmp, &v[l_off..], &tmp);
                    for i in 0..n {
                        let j = (iv[ipi + i] - 1) as usize;
                        v[temp1 + j] = x0_tmp[i];
                    }
                }
                lbl = L::L360;
            }
            L::L360 => {
                let g01 = (iv[NWTSTP - 1] - 1) as usize + n;
                dv7cpy(n, &mut v[g01..], g);
                iv[NGCALL - 1] += 1;
                iv[TOOBIG - 1] = 0;
                iv[0] = 2;
                return;
            }
            L::L370 => {
                let g01 = (iv[NWTSTP - 1] - 1) as usize + n;
                for i in 0..n {
                    v[g01 + i] = g[i] - v[g01 + i];
                }
                let step1 = (iv[STEP - 1] - 1) as usize;
                let temp1 = (iv[STLSTG - 1] - 1) as usize;
                if iv[IRC - 1] == 3 {
                    for i in 0..n {
                        v[temp1 + i] = (v[temp1 + i] - v[g01 + i]) / d[i];
                    }
                    if dv2nrm(n, &v[temp1..]) <= v[DGNORM - 1] * v[TUNER4 - 1]
                        || dd7tpr(n, g, &v[step1..]) < v[GTSTEP - 1] * v[TUNER5 - 1]
                    {
                        v[RADFAC - 1] = v[INCFAC - 1];
                    }
                }
                let w1 = (iv[NWTSTP - 1] - 1) as usize;
                let z_off = (iv[X0 - 1] - 1) as usize;
                let l_off = (iv[LMAT - 1] - 1) as usize;
                let ipi = (iv[PERM - 1] - 1) as usize;
                dv7ipr(n, &iv[ipi..], &mut v[step1..]);
                dv7ipr(n, &iv[ipi..], &mut v[g01..]);
                let mut w_buf = vec![0.0_f64; n];
                let mut z_buf = vec![0.0_f64; n];
                dw7zbf(&v[l_off..], n, &v[step1..], &mut w_buf, &v[g01..], &mut z_buf);
                let mut beta = vec![0.0_f64; n];
                let mut gamma = vec![0.0_f64; n];
                let mut lambda = vec![0.0_f64; n];
                dl7upd_inplace(&mut beta, &mut gamma, &mut v[l_off..], &mut lambda, n, &mut w_buf, &mut z_buf);
                v[temp1..temp1 + n].copy_from_slice(&beta);
                v[step1..step1 + n].copy_from_slice(&gamma);
                v[g01..g01 + n].copy_from_slice(&lambda);
                v[w1..w1 + n].copy_from_slice(&w_buf);
                v[z_off..z_off + n].copy_from_slice(&z_buf);
                iv[0] = 2;
                lbl = L::L140;
            }
            L::L420 => {
                iv[0] = iv[CNVCOD - 1];
                iv[CNVCOD - 1] = 0;
                lbl = L::L430;
            }
            L::L430 => {
                cb.ditsum(d, g, iv, v, x);
                return;
            }
        }
    }
}

/// Unconstrained minimization using finite-difference gradients (`portsrc.f:DRMNF`).
// R: portsrc.f:DRMNF
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn drmnf<Cb: PortCallbacks>(
    d: &mut [f64],
    fx: &mut f64,
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    n: usize,
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    const ETA0: usize = 42;
    const F: usize = 10;
    const G: usize = 28;
    const LMAT: usize = 42;
    const NEXTV: usize = 47;
    const NGCALL: usize = 30;
    const NITER: usize = 31;
    const SGIRC: usize = 57;
    const TOOBIG: usize = 2;
    const VNEED: usize = 4;

    #[derive(Clone, Copy)]
    enum L {
        L10,
        L20,
        L50,
        L60,
    }

    let mut iv1 = iv[0];
    let mut g1: usize;
    let mut lbl = if iv1 == 1 {
        g1 = 1;
        L::L10
    } else if iv1 == 2 {
        g1 = 1;
        L::L50
    } else {
        if iv[0] == 0 {
            let _ = divset(2, iv, liv, lv, v);
        }
        iv1 = iv[0];
        if iv1 == 12 || iv1 == 13 {
            iv[VNEED - 1] += (2 * n + 6) as i32;
        }
        if iv1 == 14 || (iv1 > 2 && iv1 < 12) {
            g1 = 1;
            L::L10
        } else {
            g1 = 1;
            if iv1 == 12 {
                iv[0] = 13;
            }
            L::L20
        }
    };

    loop {
        match lbl {
            L::L10 => {
                g1 = iv[G - 1] as usize;
                lbl = L::L20;
            }
            L::L20 => {
                let g_copy = v[g1 - 1..g1 - 1 + n].to_vec();
                drmng(d, *fx, &g_copy, iv, liv, lv, n, v, x, cb);
                if iv[0] < 2 {
                    return;
                }
                if iv[0] > 2 {
                    if iv[0] != 14 {
                        return;
                    }
                    iv[G - 1] = iv[NEXTV - 1] + n as i32 + 6;
                    iv[NEXTV - 1] = iv[G - 1] + n as i32;
                    if iv1 != 13 {
                        lbl = L::L10;
                        continue;
                    }
                    return;
                }
                if iv[NITER - 1] == 0 {
                    dv7scp(n, &mut v[g1 - 1..], 0.0);
                }
                let mut j = (iv[LMAT - 1] - 1) as usize;
                let k_base = g1 - 1 - n;
                for i in 1..=n {
                    v[k_base + i - 1] = dd7tpr(i, &v[j..], &v[j..]);
                    j += i;
                }
                iv[NGCALL - 1] -= 1;
                iv[SGIRC - 1] = 0;
                *fx = v[F - 1];
                lbl = L::L60;
            }
            L::L50 => {
                if iv[TOOBIG - 1] != 0 {
                    lbl = L::L10;
                } else {
                    lbl = L::L60;
                }
            }
            L::L60 => {
                let g1_0 = (iv[G - 1] - 1) as usize;
                let alpha = g1_0 - n;
                let w_off = alpha - 6;
                let eta0 = v[ETA0 - 1];
                let mut sgirc = iv[SGIRC - 1];
                let alpha_copy = v[alpha..alpha + n].to_vec();
                let mut g_buf = v[g1_0..g1_0 + n].to_vec();
                let mut w_buf = v[w_off..w_off + 6].to_vec();
                ds7grd(&alpha_copy, d, eta0, fx, &mut g_buf, &mut sgirc, n, &mut w_buf, x);
                v[g1_0..g1_0 + n].copy_from_slice(&g_buf);
                v[w_off..w_off + 6].copy_from_slice(&w_buf);
                iv[SGIRC - 1] = sgirc;
                if sgirc == 0 {
                    lbl = L::L10;
                } else {
                    iv[NGCALL - 1] += 1;
                    return;
                }
            }
        }
    }
}

/// Box-constrained minimization using finite-difference gradients (`portsrc.f:DRMNFB`).
// R: portsrc.f:DRMNFB
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn drmnfb<Cb: PortCallbacks>(
    b: &[f64],
    d: &mut [f64],
    fx: &mut f64,
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    p: usize,
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    const ETA0: usize = 42;
    const F: usize = 10;
    const G: usize = 28;
    const LMAT: usize = 42;
    const NEXTV: usize = 47;
    const NGCALL: usize = 30;
    const NITER: usize = 31;
    const PERM: usize = 58;
    const SGIRC: usize = 57;
    const TOOBIG: usize = 2;
    const VNEED: usize = 4;

    #[derive(Clone, Copy)]
    enum L {
        L10,
        L20,
        L50,
        L60,
    }

    let mut iv1 = iv[0];
    let mut g1: usize;
    let mut lbl = if iv1 == 1 {
        g1 = 1;
        L::L10
    } else if iv1 == 2 {
        g1 = 1;
        L::L50
    } else {
        if iv[0] == 0 {
            let _ = divset(2, iv, liv, lv, v);
        }
        iv1 = iv[0];
        if iv1 == 12 || iv1 == 13 {
            iv[VNEED - 1] += (2 * p + 6) as i32;
        }
        if iv1 == 14 || (iv1 > 2 && iv1 < 12) {
            g1 = 1;
            L::L10
        } else {
            g1 = 1;
            if iv1 == 12 {
                iv[0] = 13;
            }
            L::L20
        }
    };

    loop {
        match lbl {
            L::L10 => {
                g1 = iv[G - 1] as usize;
                lbl = L::L20;
            }
            L::L20 => {
                let g_copy = v[g1 - 1..g1 - 1 + p].to_vec();
                drmngb(b, d, *fx, &g_copy, iv, liv, lv, p, v, x, cb);
                if iv[0] < 2 {
                    return;
                }
                if iv[0] > 2 {
                    if iv[0] != 14 {
                        return;
                    }
                    iv[G - 1] = iv[NEXTV - 1] + p as i32 + 6;
                    iv[NEXTV - 1] = iv[G - 1] + p as i32;
                    if iv1 != 13 {
                        lbl = L::L10;
                        continue;
                    }
                    return;
                }
                if iv[NITER - 1] == 0 {
                    dv7scp(p, &mut v[g1 - 1..], 0.0);
                }
                let mut j = (iv[LMAT - 1] - 1) as usize;
                let alpha0 = g1 - 1 - p;
                let ipi_base = (iv[PERM - 1] - 1) as usize;
                for i in 1..=p {
                    let k = alpha0 + (iv[ipi_base + i - 1] as usize) - 1;
                    v[k] = dd7tpr(i, &v[j..], &v[j..]);
                    j += i;
                }
                iv[NGCALL - 1] -= 1;
                iv[SGIRC - 1] = 0;
                *fx = v[F - 1];
                lbl = L::L60;
            }
            L::L50 => {
                if iv[TOOBIG - 1] != 0 {
                    lbl = L::L10;
                } else {
                    lbl = L::L60;
                }
            }
            L::L60 => {
                let g1_0 = (iv[G - 1] - 1) as usize;
                let alpha = g1_0 - p;
                let w_off = alpha - 6;
                let eta0 = v[ETA0 - 1];
                let mut sgirc = iv[SGIRC - 1];
                let alpha_copy = v[alpha..alpha + p].to_vec();
                let mut g_buf = v[g1_0..g1_0 + p].to_vec();
                let mut w_buf = v[w_off..w_off + 6].to_vec();
                ds3grd(&alpha_copy, b, d, eta0, fx, &mut g_buf, &mut sgirc, p, &mut w_buf, x);
                v[g1_0..g1_0 + p].copy_from_slice(&g_buf);
                v[w_off..w_off + 6].copy_from_slice(&w_buf);
                iv[SGIRC - 1] = sgirc;
                if sgirc == 0 {
                    lbl = L::L10;
                } else if sgirc > p as i32 {
                    iv[TOOBIG - 1] = 1;
                    lbl = L::L10;
                } else {
                    iv[NGCALL - 1] += 1;
                    return;
                }
            }
        }
    }
}

/// Unconstrained minimization with caller-supplied Hessian (`portsrc.f:DRMNH`).
// R: portsrc.f:DRMNH
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn drmnh<Cb: PortCallbacks>(
    d: &mut [f64],
    fx: f64,
    g: &[f64],
    h: &mut [f64],
    iv: &mut [i32],
    lh: usize,
    liv: usize,
    lv: usize,
    n: usize,
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    const CNVCOD: usize = 55;
    const DG: usize = 37;
    const DTOL: usize = 59;
    const DTYPE: usize = 16;
    const IRC: usize = 29;
    const KAGQT: usize = 33;
    const LMAT: usize = 42;
    const MODE: usize = 35;
    const MODEL: usize = 5;
    const MXFCAL: usize = 17;
    const MXITER: usize = 18;
    const NEXTV: usize = 47;
    const NFCALL: usize = 6;
    const NFGCAL: usize = 7;
    const NGCALL: usize = 30;
    const NITER: usize = 31;
    const RADINC: usize = 8;
    const RESTOR: usize = 9;
    const STEP: usize = 40;
    const STGLIM: usize = 11;
    const STLSTG: usize = 41;
    const TOOBIG: usize = 2;
    const VNEED: usize = 4;
    const W: usize = 34;
    const XIRC: usize = 13;
    const X0: usize = 43;

    const DGNORM: usize = 1;
    const DINIT: usize = 38;
    const DSTNRM: usize = 2;
    const DTINIT: usize = 39;
    const D0INIT: usize = 40;
    const F: usize = 10;
    const F0: usize = 13;
    const FDIF: usize = 11;
    const GTSTEP: usize = 4;
    const INCFAC: usize = 23;
    const LMAX0: usize = 35;
    const LMAXS: usize = 36;
    const PHMXFC: usize = 21;
    const PREDUC: usize = 7;
    const RADFAC: usize = 16;
    const RADIUS: usize = 8;
    const RAD0: usize = 9;
    const RELDX: usize = 17;
    const STPPAR: usize = 5;
    const TUNER4: usize = 29;
    const TUNER5: usize = 30;

    #[derive(Clone, Copy)]
    enum L {
        L10,
        L20,
        L30,
        L40,
        L110,
        L120,
        L130,
        L150,
        L160,
        L170,
        L180,
        L190,
        L220,
        L230,
        L310,
        L340,
        L350,
        L390,
        L400,
    }

    let nn1o2 = n * (n + 1) / 2;
    let mut rstrst = 3i32;
    let mut lbl = match iv[0] {
        1 => L::L30,
        2 => L::L40,
        _ => {
            if iv[0] == 0 {
                let _ = divset(2, iv, liv, lv, v);
            }
            if iv[0] == 12 || iv[0] == 13 {
                iv[VNEED - 1] += (n * (n + 21) / 2 + 7) as i32;
            }
            dparck(2, d, iv, liv, lv, n, v);
            let i = iv[0] - 2;
            if i > 12 {
                return;
            }
            if lh < nn1o2 {
                iv[0] = 66;
                L::L400
            } else {
                match i {
                    1..=6 => L::L220,
                    7 | 9 => L::L160,
                    8 => L::L120,
                    10 | 11 => L::L10,
                    12 => L::L20,
                    _ => return,
                }
            }
        }
    };

    loop {
        match lbl {
            L::L10 => {
                iv[DTOL - 1] = iv[LMAT - 1] + nn1o2 as i32;
                iv[X0 - 1] = iv[DTOL - 1] + 2 * n as i32;
                iv[STEP - 1] = iv[X0 - 1] + n as i32;
                iv[STLSTG - 1] = iv[STEP - 1] + n as i32;
                iv[DG - 1] = iv[STLSTG - 1] + n as i32;
                iv[W - 1] = iv[DG - 1] + n as i32;
                iv[NEXTV - 1] = iv[W - 1] + 4 * n as i32 + 7;
                if iv[0] == 13 {
                    iv[0] = 14;
                    return;
                }
                lbl = L::L20;
            }
            L::L20 => {
                iv[NITER - 1] = 0;
                iv[NFCALL - 1] = 1;
                iv[NGCALL - 1] = 1;
                iv[NFGCAL - 1] = 1;
                iv[MODE - 1] = -1;
                iv[MODEL - 1] = 1;
                iv[STGLIM - 1] = 1;
                iv[TOOBIG - 1] = 0;
                iv[CNVCOD - 1] = 0;
                iv[RADINC - 1] = 0;
                v[RAD0 - 1] = 0.0;
                v[STPPAR - 1] = 0.0;
                if v[DINIT - 1] >= 0.0 {
                    dv7scp(n, d, v[DINIT - 1]);
                }
                let k = (iv[DTOL - 1] - 1) as usize;
                if v[DTINIT - 1] > 0.0 {
                    let dtinit = v[DTINIT - 1];
                    dv7scp(n, &mut v[k..], dtinit);
                }
                if v[D0INIT - 1] > 0.0 {
                    let d0init = v[D0INIT - 1];
                    dv7scp(n, &mut v[k + n..], d0init);
                }
                iv[0] = 1;
                return;
            }
            L::L30 => {
                v[F - 1] = fx;
                if iv[MODE - 1] >= 0 {
                    lbl = L::L220;
                } else {
                    v[F0 - 1] = fx;
                    iv[0] = 2;
                    if iv[TOOBIG - 1] == 0 {
                        return;
                    }
                    iv[0] = 63;
                    lbl = L::L400;
                }
            }
            L::L40 => {
                if iv[TOOBIG - 1] != 0 {
                    iv[0] = 65;
                    lbl = L::L400;
                } else {
                    let dg1 = (iv[DG - 1] - 1) as usize;
                    if iv[DTYPE - 1] > 0 {
                        let mut j = 0usize;
                        for i in 1..=n {
                            j += i;
                            v[dg1 + i - 1] = h[j - 1];
                        }
                        let hdiag = v[dg1..dg1 + n].to_vec();
                        dd7dup(d, &hdiag, iv, liv, lv, n, v);
                    }
                    for i in 0..n {
                        v[dg1 + i] = g[i] / d[i];
                    }
                    v[DGNORM - 1] = dv2nrm(n, &v[dg1..]);
                    let mut k = 0usize;
                    for i in 0..n {
                        let t = 1.0 / d[i];
                        for j in 0..=i {
                            h[k] = t * h[k] / d[j];
                            k += 1;
                        }
                    }
                    if iv[CNVCOD - 1] != 0 {
                        lbl = L::L390;
                    } else if iv[MODE - 1] == 0 {
                        lbl = L::L350;
                    } else {
                        v[RADIUS - 1] = v[LMAX0 - 1] / (1.0 + v[PHMXFC - 1]);
                        iv[MODE - 1] = 0;
                        lbl = L::L110;
                    }
                }
            }
            L::L110 => {
                cb.ditsum(d, g, iv, v, x);
                lbl = L::L120;
            }
            L::L120 => {
                if iv[NITER - 1] >= iv[MXITER - 1] {
                    iv[0] = 10;
                    lbl = L::L400;
                } else {
                    lbl = L::L130;
                }
            }
            L::L130 => {
                let k = iv[NITER - 1];
                iv[NITER - 1] = k + 1;
                let x01 = (iv[X0 - 1] - 1) as usize;
                v[F0 - 1] = v[F - 1];
                iv[IRC - 1] = 4;
                iv[KAGQT - 1] = -1;
                dv7cpy(n, &mut v[x01..], x);
                if k > 0 {
                    let step1 = (iv[STEP - 1] - 1) as usize;
                    for i in 0..n {
                        v[step1 + i] *= d[i];
                    }
                    v[RADIUS - 1] = v[RADFAC - 1] * dv2nrm(n, &v[step1..]);
                }
                lbl = L::L150;
            }
            L::L150 => {
                if cb.stopx() {
                    iv[0] = 11;
                    lbl = L::L180;
                } else {
                    lbl = L::L170;
                }
            }
            L::L160 => {
                if v[F - 1] < v[F0 - 1] {
                    v[RADFAC - 1] = 1.0;
                    lbl = L::L130;
                } else {
                    lbl = L::L170;
                }
            }
            L::L170 => {
                if iv[NFCALL - 1] >= iv[MXFCAL - 1] {
                    iv[0] = 9;
                    lbl = L::L180;
                } else {
                    lbl = L::L190;
                }
            }
            L::L180 => {
                if v[F - 1] >= v[F0 - 1] {
                    lbl = L::L400;
                } else {
                    iv[CNVCOD - 1] = iv[0];
                    lbl = L::L340;
                }
            }
            L::L190 => {
                let step1 = (iv[STEP - 1] - 1) as usize;
                let dg1 = (iv[DG - 1] - 1) as usize;
                let l_off = (iv[LMAT - 1] - 1) as usize;
                let w1 = (iv[W - 1] - 1) as usize;
                let dig_copy = v[dg1..dg1 + n].to_vec();
                let mut l_b = v[l_off..l_off + nn1o2].to_vec();
                let mut step_b = v[step1..step1 + n].to_vec();
                let mut w_b = v[w1..w1 + 4 * n + 7].to_vec();
                let mut ka = iv[KAGQT - 1];
                dg7qts(d, &dig_copy, h, &mut ka, &mut l_b, n, &mut step_b, v, &mut w_b);
                iv[KAGQT - 1] = ka;
                v[l_off..l_off + nn1o2].copy_from_slice(&l_b);
                v[step1..step1 + n].copy_from_slice(&step_b);
                v[w1..w1 + 4 * n + 7].copy_from_slice(&w_b);

                if iv[IRC - 1] == 6 {
                    if iv[RESTOR - 1] != 2 {
                        lbl = L::L220;
                    } else {
                        rstrst = 2;
                        lbl = L::L230;
                    }
                } else {
                    iv[TOOBIG - 1] = 0;
                    if v[DSTNRM - 1] <= 0.0 {
                        lbl = L::L220;
                    } else if iv[IRC - 1] == 5 && v[RADFAC - 1] > 1.0 && v[PREDUC - 1] <= 1.2 * v[FDIF - 1] {
                        if iv[RESTOR - 1] != 2 {
                            lbl = L::L220;
                        } else {
                            rstrst = 0;
                            lbl = L::L230;
                        }
                    } else {
                        let x01 = (iv[X0 - 1] - 1) as usize;
                        dv2axy(n, x, 1.0, &v[step1..], &v[x01..]);
                        iv[NFCALL - 1] += 1;
                        iv[0] = 1;
                        return;
                    }
                }
            }
            L::L220 => {
                rstrst = 3;
                lbl = L::L230;
            }
            L::L230 => {
                let x01 = (iv[X0 - 1] - 1) as usize;
                v[RELDX - 1] = drldst(n, d, x, &v[x01..]);
                da7sst(iv, liv, lv, v);
                let step1 = (iv[STEP - 1] - 1) as usize;
                let lstgst = (iv[STLSTG - 1] - 1) as usize;
                match iv[RESTOR - 1] {
                    1 => dv7cpy(n, x, &v[x01..]),
                    2 => v.copy_within(step1..step1 + n, lstgst),
                    3 => {
                        v.copy_within(lstgst..lstgst + n, step1);
                        dv2axy(n, x, 1.0, &v[step1..], &v[x01..]);
                        v[RELDX - 1] = drldst(n, d, x, &v[x01..]);
                        iv[RESTOR - 1] = rstrst;
                    }
                    _ => {}
                }
                let k = iv[IRC - 1];
                match k {
                    1 | 5 => {
                        v[RADIUS - 1] = v[RADFAC - 1] * v[DSTNRM - 1];
                        lbl = L::L150;
                    }
                    2..=4 => lbl = L::L310,
                    6 => {
                        v[RADIUS - 1] = v[LMAXS - 1];
                        lbl = L::L190;
                    }
                    7..=12 => {
                        iv[CNVCOD - 1] = k - 4;
                        if v[F - 1] >= v[F0 - 1] || iv[XIRC - 1] == 14 {
                            lbl = L::L390;
                        } else {
                            iv[XIRC - 1] = 14;
                            lbl = L::L310;
                        }
                    }
                    13 => {
                        iv[0] = 64;
                        lbl = L::L400;
                    }
                    14 => lbl = L::L350,
                    _ => return,
                }
            }
            L::L310 => {
                if iv[IRC - 1] == 3 {
                    let step1 = (iv[STEP - 1] - 1) as usize;
                    let temp1 = (iv[STLSTG - 1] - 1) as usize;
                    let x01 = (iv[X0 - 1] - 1) as usize;
                    let mut x0_tmp = vec![0.0_f64; n];
                    for i in 0..n {
                        x0_tmp[i] = d[i] * v[step1 + i];
                    }
                    v[x01..x01 + n].copy_from_slice(&x0_tmp);
                    let mut tmp = vec![0.0_f64; n];
                    ds7lvm(n, &mut tmp, h, &x0_tmp);
                    for i in 0..n {
                        v[temp1 + i] = d[i] * tmp[i] + g[i];
                    }
                }
                lbl = L::L340;
            }
            L::L340 => {
                iv[NGCALL - 1] += 1;
                iv[TOOBIG - 1] = 0;
                iv[0] = 2;
                return;
            }
            L::L350 => {
                iv[0] = 2;
                if iv[IRC - 1] == 3 {
                    let temp1 = (iv[STLSTG - 1] - 1) as usize;
                    let step1 = (iv[STEP - 1] - 1) as usize;
                    for i in 0..n {
                        v[temp1 + i] = (v[temp1 + i] - g[i]) / d[i];
                    }
                    if dv2nrm(n, &v[temp1..]) <= v[DGNORM - 1] * v[TUNER4 - 1]
                        || dd7tpr(n, g, &v[step1..]) < v[GTSTEP - 1] * v[TUNER5 - 1]
                    {
                        v[RADFAC - 1] = v[INCFAC - 1];
                    }
                }
                lbl = L::L110;
            }
            L::L390 => {
                iv[0] = iv[CNVCOD - 1];
                iv[CNVCOD - 1] = 0;
                lbl = L::L400;
            }
            L::L400 => {
                cb.ditsum(d, g, iv, v, x);
                return;
            }
        }
    }
}

/// Box-constrained minimization with caller-supplied Hessian (`portsrc.f:DRMNHB`).
// R: portsrc.f:DRMNHB
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn drmnhb<Cb: PortCallbacks>(
    b: &[f64],
    d: &mut [f64],
    fx: f64,
    g: &[f64],
    h: &mut [f64],
    iv: &mut [i32],
    lh: usize,
    liv: usize,
    lv: usize,
    n: usize,
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    const CNVCOD: usize = 55;
    const DG: usize = 37;
    const DTOL: usize = 59;
    const DTYPE: usize = 16;
    const IRC: usize = 29;
    const IVNEED: usize = 3;
    const KAGQT: usize = 33;
    const LMAT: usize = 42;
    const MODE: usize = 35;
    const MODEL: usize = 5;
    const MXFCAL: usize = 17;
    const MXITER: usize = 18;
    const N0: usize = 41;
    const NC: usize = 48;
    const NEXTIV: usize = 46;
    const NEXTV: usize = 47;
    const NFCALL: usize = 6;
    const NFGCAL: usize = 7;
    const NGCALL: usize = 30;
    const NITER: usize = 31;
    const PERM: usize = 58;
    const RADINC: usize = 8;
    const RESTOR: usize = 9;
    const STEP: usize = 40;
    const STGLIM: usize = 11;
    const TOOBIG: usize = 2;
    const VNEED: usize = 4;
    const W: usize = 34;
    const XIRC: usize = 13;
    const X0: usize = 43;

    const DGNORM: usize = 1;
    const DINIT: usize = 38;
    const DSTNRM: usize = 2;
    const DTINIT: usize = 39;
    const D0INIT: usize = 40;
    const F: usize = 10;
    const F0: usize = 13;
    const FDIF: usize = 11;
    const GTSTEP: usize = 4;
    const INCFAC: usize = 23;
    const LMAX0: usize = 35;
    const LMAXS: usize = 36;
    const PHMXFC: usize = 21;
    const PREDUC: usize = 7;
    const RADFAC: usize = 16;
    const RADIUS: usize = 8;
    const RAD0: usize = 9;
    const RELDX: usize = 17;
    const STPPAR: usize = 5;
    const TUNER4: usize = 29;
    const TUNER5: usize = 30;

    let project_x = |x: &mut [f64]| {
        for i in 0..n {
            if x[i] < b[2 * i] {
                x[i] = b[2 * i];
            }
            if x[i] > b[2 * i + 1] {
                x[i] = b[2 * i + 1];
            }
        }
    };

    #[derive(Clone, Copy)]
    enum L {
        L20,
        L30,
        L50,
        L60,
        L140,
        L150,
        L160,
        L180,
        L190,
        L200,
        L210,
        L220,
        L250,
        L260,
        L340,
        L370,
        L380,
        L430,
        L440,
    }

    let nn1o2 = n * (n + 1) / 2;
    let mut rstrst = 3i32;
    let mut lbl = match iv[0] {
        1 => L::L50,
        2 => L::L60,
        _ => {
            if iv[0] == 0 {
                let _ = divset(2, iv, liv, lv, v);
            }
            if iv[0] == 12 || iv[0] == 13 {
                iv[VNEED - 1] += (n * (n + 27) / 2 + 7) as i32;
                iv[IVNEED - 1] += (3 * n) as i32;
            }
            dparck(2, d, iv, liv, lv, n, v);
            let i = iv[0] - 2;
            if i > 12 {
                return;
            }
            if lh < nn1o2 {
                iv[0] = 81;
                L::L440
            } else {
                match i {
                    1..=6 => L::L250,
                    7 | 9 => L::L190,
                    8 => L::L150,
                    10 | 11 => L::L20,
                    12 => L::L30,
                    _ => return,
                }
            }
        }
    };

    loop {
        match lbl {
            L::L20 => {
                iv[DTOL - 1] = iv[LMAT - 1] + nn1o2 as i32;
                iv[X0 - 1] = iv[DTOL - 1] + 2 * n as i32;
                iv[STEP - 1] = iv[X0 - 1] + 2 * n as i32;
                iv[DG - 1] = iv[STEP - 1] + 3 * n as i32;
                iv[W - 1] = iv[DG - 1] + 2 * n as i32;
                iv[NEXTV - 1] = iv[W - 1] + 4 * n as i32 + 7;
                iv[NEXTIV - 1] = iv[PERM - 1] + 3 * n as i32;
                if iv[0] == 13 {
                    iv[0] = 14;
                    return;
                }
                lbl = L::L30;
            }
            L::L30 => {
                iv[NITER - 1] = 0;
                iv[NFCALL - 1] = 1;
                iv[NGCALL - 1] = 1;
                iv[NFGCAL - 1] = 1;
                iv[MODE - 1] = -1;
                iv[MODEL - 1] = 1;
                iv[STGLIM - 1] = 1;
                iv[TOOBIG - 1] = 0;
                iv[CNVCOD - 1] = 0;
                iv[RADINC - 1] = 0;
                iv[NC - 1] = n as i32;
                v[RAD0 - 1] = 0.0;
                v[STPPAR - 1] = 0.0;
                if v[DINIT - 1] >= 0.0 {
                    dv7scp(n, d, v[DINIT - 1]);
                }
                let k = (iv[DTOL - 1] - 1) as usize;
                if v[DTINIT - 1] > 0.0 {
                    let dtinit = v[DTINIT - 1];
                    dv7scp(n, &mut v[k..], dtinit);
                }
                if v[D0INIT - 1] > 0.0 {
                    let d0init = v[D0INIT - 1];
                    dv7scp(n, &mut v[k + n..], d0init);
                }
                let ipi = (iv[PERM - 1] - 1) as usize;
                for i in 0..n {
                    iv[ipi + i] = (i + 1) as i32;
                    if b[2 * i] > b[2 * i + 1] {
                        iv[0] = 82;
                        lbl = L::L440;
                        break;
                    }
                }
                if matches!(lbl, L::L440) {
                    continue;
                }
                iv[0] = 1;
                project_x(x);
                return;
            }
            L::L50 => {
                v[F - 1] = fx;
                if iv[MODE - 1] >= 0 {
                    lbl = L::L250;
                } else {
                    v[F0 - 1] = fx;
                    iv[0] = 2;
                    if iv[TOOBIG - 1] == 0 {
                        return;
                    }
                    iv[0] = 63;
                    lbl = L::L440;
                }
            }
            L::L60 => {
                if iv[TOOBIG - 1] != 0 {
                    iv[0] = 65;
                    lbl = L::L440;
                } else {
                    let dg1 = (iv[DG - 1] - 1) as usize;
                    if iv[DTYPE - 1] > 0 {
                        let mut j = 0usize;
                        for i in 1..=n {
                            j += i;
                            v[dg1 + i - 1] = h[j - 1];
                        }
                        let hdiag = v[dg1..dg1 + n].to_vec();
                        dd7dup(d, &hdiag, iv, liv, lv, n, v);
                    }
                    dv7vmp(n, &mut v[dg1..], g, d, -1);
                    let mut k = 0usize;
                    for i in 0..n {
                        let t = 1.0 / d[i];
                        for j in 0..=i {
                            h[k] = t * h[k] / d[j];
                            k += 1;
                        }
                    }

                    let perm0 = (iv[PERM - 1] - 1) as usize;
                    let mut ipi = perm0;
                    let mut ipn = perm0 + n;
                    let mut inv_p = vec![0i32; n];
                    i7pnvr(n, &mut inv_p, &iv[perm0..perm0 + n]);
                    iv[perm0 + n..perm0 + 2 * n].copy_from_slice(&inv_p);
                    let old_nc = iv[NC - 1];
                    for i in 1..=n {
                        let fix = b[2 * (i - 1)] >= b[2 * (i - 1) + 1]
                            || (x[i - 1] <= b[2 * (i - 1)] && g[i - 1] > 0.0)
                            || (x[i - 1] >= b[2 * (i - 1) + 1] && g[i - 1] < 0.0);
                        if !fix {
                            iv[ipi] = i as i32;
                            ipi += 1;
                            if inv_p[i - 1] > old_nc {
                                iv[CNVCOD - 1] = 0;
                            }
                        } else {
                            ipn -= 1;
                            iv[ipn] = i as i32;
                        }
                    }
                    iv[NC - 1] = (ipn - perm0) as i32;

                    ds7ipr(n, &mut iv[perm0..], h);
                    dv7ipr(n, &iv[perm0..], &mut v[dg1..]);
                    v[DGNORM - 1] = if iv[NC - 1] > 0 { dv2nrm(iv[NC - 1] as usize, &v[dg1..]) } else { 0.0 };

                    if iv[CNVCOD - 1] != 0 {
                        lbl = L::L430;
                    } else if iv[MODE - 1] == 0 {
                        lbl = L::L380;
                    } else {
                        v[RADIUS - 1] = v[LMAX0 - 1] / (1.0 + v[PHMXFC - 1]);
                        iv[MODE - 1] = 0;
                        lbl = L::L140;
                    }
                }
            }
            L::L140 => {
                cb.ditsum(d, g, iv, v, x);
                lbl = L::L150;
            }
            L::L150 => {
                if iv[NITER - 1] >= iv[MXITER - 1] {
                    iv[0] = 10;
                    lbl = L::L440;
                } else {
                    lbl = L::L160;
                }
            }
            L::L160 => {
                let k = iv[NITER - 1];
                iv[NITER - 1] = k + 1;
                let x01 = (iv[X0 - 1] - 1) as usize;
                v[F0 - 1] = v[F - 1];
                iv[IRC - 1] = 4;
                iv[KAGQT - 1] = -1;
                dv7cpy(n, &mut v[x01..], x);
                if k > 0 {
                    let step1 = (iv[STEP - 1] - 1) as usize;
                    for i in 0..n {
                        v[step1 + i] *= d[i];
                    }
                    let t = v[RADFAC - 1] * dv2nrm(n, &v[step1..]);
                    if v[RADFAC - 1] < 1.0 || t > v[RADIUS - 1] {
                        v[RADIUS - 1] = t;
                    }
                }
                lbl = L::L180;
            }
            L::L180 => {
                if cb.stopx() {
                    iv[0] = 11;
                    lbl = L::L210;
                } else {
                    lbl = L::L200;
                }
            }
            L::L190 => {
                if v[F - 1] < v[F0 - 1] {
                    v[RADFAC - 1] = 1.0;
                    lbl = L::L160;
                } else {
                    lbl = L::L200;
                }
            }
            L::L200 => {
                if iv[NFCALL - 1] >= iv[MXFCAL - 1] {
                    iv[0] = 9;
                    lbl = L::L210;
                } else {
                    lbl = L::L220;
                }
            }
            L::L210 => {
                if v[F - 1] >= v[F0 - 1] {
                    lbl = L::L440;
                } else {
                    iv[CNVCOD - 1] = iv[0];
                    lbl = L::L370;
                }
            }
            L::L220 => {
                let step1 = (iv[STEP - 1] - 1) as usize;
                let l_off = (iv[LMAT - 1] - 1) as usize;
                let w1 = (iv[W - 1] - 1) as usize;
                let ipi = (iv[PERM - 1] - 1) as usize;
                let tg1 = (iv[DG - 1] - 1) as usize;
                let td1 = tg1 + n;
                let x01 = (iv[X0 - 1] - 1) as usize;
                let x11 = x01 + n;

                let mut ipiv_b = iv[ipi..ipi + n].to_vec();
                let mut ipiv1_b = iv[ipi + n..ipi + 2 * n].to_vec();
                let mut ipiv2_b = iv[ipi + 2 * n..ipi + 3 * n].to_vec();
                let mut l_b = v[l_off..l_off + nn1o2].to_vec();
                let mut step_b = v[step1..step1 + 2 * n].to_vec();
                let mut td_b = v[td1..td1 + n].to_vec();
                let mut tg_b = v[tg1..tg1 + n].to_vec();
                let mut w_b = v[w1..w1 + 4 * n + 7].to_vec();
                let mut x1_b = v[x11..x11 + n].to_vec();
                let x0_b = v[x01..x01 + n].to_vec();
                let mut ka = iv[KAGQT - 1];
                let mut n0 = iv[N0 - 1].max(0) as usize;
                let nc = iv[NC - 1] as usize;

                dg7qsb(
                    b,
                    d,
                    h,
                    g,
                    &mut ipiv_b,
                    &mut ipiv1_b,
                    &mut ipiv2_b,
                    &mut ka,
                    &mut l_b,
                    lv,
                    n,
                    &mut n0,
                    nc,
                    &mut step_b,
                    &mut td_b,
                    &mut tg_b,
                    v,
                    &mut w_b,
                    &mut x1_b,
                    &x0_b,
                );
                iv[KAGQT - 1] = ka;
                iv[N0 - 1] = n0 as i32;
                iv[ipi..ipi + n].copy_from_slice(&ipiv_b);
                iv[ipi + n..ipi + 2 * n].copy_from_slice(&ipiv1_b);
                iv[ipi + 2 * n..ipi + 3 * n].copy_from_slice(&ipiv2_b);
                v[l_off..l_off + nn1o2].copy_from_slice(&l_b);
                v[step1..step1 + 2 * n].copy_from_slice(&step_b);
                v[td1..td1 + n].copy_from_slice(&td_b);
                v[tg1..tg1 + n].copy_from_slice(&tg_b);
                v[w1..w1 + 4 * n + 7].copy_from_slice(&w_b);
                v[x11..x11 + n].copy_from_slice(&x1_b);

                if iv[IRC - 1] == 6 {
                    if iv[RESTOR - 1] != 2 {
                        lbl = L::L250;
                    } else {
                        rstrst = 2;
                        lbl = L::L260;
                    }
                } else {
                    iv[TOOBIG - 1] = 0;
                    if v[DSTNRM - 1] <= 0.0 {
                        lbl = L::L250;
                    } else if iv[IRC - 1] == 5 && v[RADFAC - 1] > 1.0 && v[PREDUC - 1] <= 1.2 * v[FDIF - 1] {
                        if iv[RESTOR - 1] != 2 {
                            lbl = L::L250;
                        } else {
                            rstrst = 0;
                            lbl = L::L260;
                        }
                    } else {
                        dv2axy(n, x, 1.0, &v[step1..], &v[x01..]);
                        iv[NFCALL - 1] += 1;
                        iv[0] = 1;
                        project_x(x);
                        return;
                    }
                }
            }
            L::L250 => {
                rstrst = 3;
                lbl = L::L260;
            }
            L::L260 => {
                let x01 = (iv[X0 - 1] - 1) as usize;
                v[RELDX - 1] = drldst(n, d, x, &v[x01..]);
                da7sst(iv, liv, lv, v);
                let step1 = (iv[STEP - 1] - 1) as usize;
                let lstgst = step1 + 2 * n;
                match iv[RESTOR - 1] {
                    1 => dv7cpy(n, x, &v[x01..]),
                    2 => dv7cpy(n, &mut v[lstgst..], x),
                    3 => {
                        dv7cpy(n, x, &v[lstgst..]);
                        let x0_copy = v[x01..x01 + n].to_vec();
                        dv2axy(n, &mut v[step1..], -1.0, &x0_copy, x);
                        v[RELDX - 1] = drldst(n, d, x, &x0_copy);
                        iv[RESTOR - 1] = rstrst;
                    }
                    _ => {}
                }
                let k = iv[IRC - 1];
                match k {
                    1 | 5 => {
                        v[RADIUS - 1] = v[RADFAC - 1] * v[DSTNRM - 1];
                        lbl = L::L180;
                    }
                    2..=4 => lbl = L::L340,
                    6 => {
                        v[RADIUS - 1] = v[LMAXS - 1];
                        lbl = L::L220;
                    }
                    7..=12 => {
                        iv[CNVCOD - 1] = k - 4;
                        if v[F - 1] >= v[F0 - 1] || iv[XIRC - 1] == 14 {
                            lbl = L::L430;
                        } else {
                            iv[XIRC - 1] = 14;
                            lbl = L::L340;
                        }
                    }
                    13 => {
                        iv[0] = 64;
                        lbl = L::L440;
                    }
                    14 => lbl = L::L380,
                    _ => return,
                }
            }
            L::L340 => {
                if iv[IRC - 1] == 3 {
                    let step1 = (iv[STEP - 1] - 1) as usize;
                    let temp1 = step1 + 2 * n;
                    let x01 = (iv[X0 - 1] - 1) as usize;
                    let ipi = (iv[PERM - 1] - 1) as usize;
                    let mut tmp = vec![0.0_f64; n];
                    for i in 0..n {
                        let j = (iv[ipi + i] - 1) as usize;
                        tmp[i] = d[j] * v[step1 + j];
                    }
                    let mut x0_tmp = vec![0.0_f64; n];
                    ds7lvm(n, &mut x0_tmp, h, &tmp);
                    v[x01..x01 + n].copy_from_slice(&x0_tmp);
                    for i in 0..n {
                        let j = (iv[ipi + i] - 1) as usize;
                        v[temp1 + j] = d[j] * x0_tmp[i] + g[j];
                    }
                }
                lbl = L::L370;
            }
            L::L370 => {
                iv[NGCALL - 1] += 1;
                iv[TOOBIG - 1] = 0;
                iv[0] = 2;
                project_x(x);
                return;
            }
            L::L380 => {
                iv[0] = 2;
                if iv[IRC - 1] == 3 {
                    let step1 = (iv[STEP - 1] - 1) as usize;
                    let temp1 = step1 + 2 * n;
                    for i in 0..n {
                        v[temp1 + i] = (v[temp1 + i] - g[i]) / d[i];
                    }
                    if dv2nrm(n, &v[temp1..]) <= v[DGNORM - 1] * v[TUNER4 - 1]
                        || dd7tpr(n, g, &v[step1..]) < v[GTSTEP - 1] * v[TUNER5 - 1]
                    {
                        v[RADFAC - 1] = v[INCFAC - 1];
                    }
                }
                lbl = L::L140;
            }
            L::L430 => {
                iv[0] = iv[CNVCOD - 1];
                iv[CNVCOD - 1] = 0;
                lbl = L::L440;
            }
            L::L440 => {
                cb.ditsum(d, g, iv, v, x);
                return;
            }
        }
    }
}

/// Dispatch one reverse-communication step of `nlminb` (`port.c:nlminb_iterate`).
// R: port.c:nlminb_iterate
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn nlminb_iterate<Cb: PortCallbacks>(
    b: Option<&[f64]>,
    d: &mut [f64],
    fx: &mut f64,
    g: Option<&[f64]>,
    h: Option<&mut [f64]>,
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    n: usize,
    v: &mut [f64],
    x: &mut [f64],
    cb: &mut Cb,
) {
    let lh = n * (n + 1) / 2;
    match (b, g, h) {
        (Some(b), Some(g), Some(h)) => drmnhb(b, d, *fx, g, h, iv, lh, liv, lv, n, v, x, cb),
        (Some(b), Some(g), None) => drmngb(b, d, *fx, g, iv, liv, lv, n, v, x, cb),
        (Some(b), None, _) => drmnfb(b, d, fx, iv, liv, lv, n, v, x, cb),
        (None, Some(g), Some(h)) => drmnh(d, *fx, g, h, iv, lh, liv, lv, n, v, x, cb),
        (None, Some(g), None) => drmng(d, *fx, g, iv, liv, lv, n, v, x, cb),
        (None, None, _) => drmnf(d, fx, iv, liv, lv, n, v, x, cb),
    }
}
