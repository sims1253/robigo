//! PORT optimizer step assessment, finite-difference gradient/Hessian,
//! scale vector updates, and covariance/diagnostics (`da7sst`, `dc7vfn`,
//! `dd7dup`, `dd7upd`, `df7dhb`, `df7hes`, `dn2lrd`, `ds3grd`, `ds7grd`).

use super::linalg::{dl7itv_inplace, dl7ivm_inplace, dl7nvr, dl7tsq_inplace, do7prd};
use super::util::{dd7tpr, dr7mdc, dv7cpy, dv7scl_inplace, dv7scp};

/// Assess candidate step (`portsrc.f:DA7SST`).
// R: portsrc.f:DA7SST
pub fn da7sst(iv: &mut [i32], _liv: usize, _lv: usize, v: &mut [f64]) {
    const IRC: usize = 29;
    const MLSTGD: usize = 32;
    const MODEL: usize = 5;
    const NFCALL: usize = 6;
    const NFGCAL: usize = 7;
    const RADINC: usize = 8;
    const RESTOR: usize = 9;
    const STAGE: usize = 10;
    const STGLIM: usize = 11;
    const SWITCH: usize = 12;
    const TOOBIG: usize = 2;
    const XIRC: usize = 13;

    const AFCTOL: usize = 31;
    const DECFAC: usize = 22;
    const DSTNRM: usize = 2;
    const DST0: usize = 3;
    const DSTSAV: usize = 18;
    const F: usize = 10;
    const FDIF: usize = 11;
    const FLSTGD: usize = 12;
    const F0: usize = 13;
    const GTSLST: usize = 14;
    const GTSTEP: usize = 4;
    const INCFAC: usize = 23;
    const LMAXS: usize = 36;
    const NREDUC: usize = 6;
    const PLSTGD: usize = 15;
    const PREDUC: usize = 7;
    const RADFAC: usize = 16;
    const RDFCMN: usize = 24;
    const RDFCMX: usize = 25;
    const RELDX: usize = 17;
    const RFCTOL: usize = 32;
    const SCTOL: usize = 37;
    const STPPAR: usize = 5;
    const TUNER1: usize = 26;
    const TUNER2: usize = 27;
    const TUNER3: usize = 28;
    const XCTOL: usize = 33;
    const XFTOL: usize = 34;

    let mut nfc = iv[NFCALL - 1];
    iv[SWITCH - 1] = 0;
    iv[RESTOR - 1] = 0;
    let mut rfac1 = 1.0;
    let mut goodx = true;
    let mut i = iv[IRC - 1];

    #[derive(Clone, Copy)]
    enum L {
        L10,
        L20,
        L30,
        L40,
        L50,
        L60,
        L70,
        L80,
        L110,
        L140,
        L160,
        L170,
        L190,
        L200,
        L210,
        L220,
        L230,
        L240,
        L250,
        L280,
        L290,
    }

    let mut lbl = match i {
        1 => L::L20,
        2 => L::L30,
        3 | 4 => L::L10,
        5 => L::L40,
        6 => L::L280,
        7..=11 => L::L220,
        12 => L::L170,
        _ => {
            iv[IRC - 1] = 13;
            return;
        }
    };

    loop {
        match lbl {
            L::L10 => {
                iv[STAGE - 1] = 1;
                iv[RADINC - 1] = 0;
                v[FLSTGD - 1] = v[F0 - 1];
                if iv[TOOBIG - 1] == 0 {
                    lbl = L::L110;
                } else {
                    iv[STAGE - 1] = -1;
                    iv[XIRC - 1] = i;
                    lbl = L::L60;
                }
            }
            L::L20 => {
                if iv[MODEL - 1] != iv[MLSTGD - 1] {
                    lbl = L::L30;
                } else {
                    iv[STAGE - 1] = iv[STGLIM - 1];
                    iv[RADINC - 1] = -1;
                    lbl = L::L110;
                }
            }
            L::L30 => {
                iv[STAGE - 1] += 1;
                lbl = L::L40;
            }
            L::L40 => {
                if iv[STAGE - 1] > 0 {
                    lbl = L::L50;
                } else if iv[TOOBIG - 1] != 0 {
                    lbl = L::L60;
                } else {
                    iv[STAGE - 1] = -iv[STAGE - 1];
                    i = iv[XIRC - 1];
                    lbl = match i {
                        1 => L::L20,
                        2 => L::L30,
                        3 | 4 => L::L110,
                        5 => L::L70,
                        _ => return,
                    };
                }
            }
            L::L50 => {
                if iv[TOOBIG - 1] == 0 {
                    lbl = L::L70;
                } else {
                    iv[TOOBIG - 1] = 0;
                    if iv[RADINC - 1] > 0 {
                        lbl = L::L80;
                    } else {
                        iv[STAGE - 1] = -iv[STAGE - 1];
                        iv[XIRC - 1] = iv[IRC - 1];
                        lbl = L::L60;
                    }
                }
            }
            L::L60 => {
                iv[TOOBIG - 1] = 0;
                v[RADFAC - 1] = v[DECFAC - 1];
                iv[RADINC - 1] -= 1;
                iv[IRC - 1] = 5;
                iv[RESTOR - 1] = 1;
                v[F - 1] = v[FLSTGD - 1];
                return;
            }
            L::L70 => {
                if v[F - 1] < v[FLSTGD - 1] {
                    lbl = L::L110;
                } else {
                    if iv[MODEL - 1] != iv[MLSTGD - 1] {
                        iv[MODEL - 1] = iv[MLSTGD - 1];
                        iv[SWITCH - 1] = 1;
                    }
                    lbl = L::L80;
                }
            }
            L::L80 => {
                if v[FLSTGD - 1] >= v[F0 - 1] {
                    lbl = L::L110;
                } else {
                    if iv[STAGE - 1] < iv[STGLIM - 1]
                        || nfc < iv[NFGCAL - 1] + iv[STGLIM - 1] + 2
                        || iv[SWITCH - 1] != 0
                    {
                        goodx = false;
                    }
                    iv[RESTOR - 1] = 3;
                    v[F - 1] = v[FLSTGD - 1];
                    v[PREDUC - 1] = v[PLSTGD - 1];
                    v[GTSTEP - 1] = v[GTSLST - 1];
                    if iv[SWITCH - 1] == 0 {
                        rfac1 = v[DSTNRM - 1] / v[DSTSAV - 1];
                    }
                    v[DSTNRM - 1] = v[DSTSAV - 1];
                    if goodx {
                        v[FDIF - 1] = v[F0 - 1] - v[F - 1];
                        iv[IRC - 1] = 4;
                        v[RADFAC - 1] = rfac1;
                        return;
                    }
                    nfc = iv[NFGCAL - 1];
                    lbl = L::L110;
                }
            }
            L::L110 => {
                v[FDIF - 1] = v[F0 - 1] - v[F - 1];
                if v[FDIF - 1] > v[TUNER2 - 1] * v[PREDUC - 1] || iv[RADINC - 1] > 0 {
                    lbl = L::L140;
                } else {
                    if v[F - 1] >= v[F0 - 1] {
                        iv[MLSTGD - 1] = iv[MODEL - 1];
                        v[FLSTGD - 1] = v[F - 1];
                        v[F - 1] = v[F0 - 1];
                        iv[RESTOR - 1] = 1;
                    } else {
                        iv[NFGCAL - 1] = nfc;
                    }
                    iv[IRC - 1] = 1;
                    if iv[STAGE - 1] >= iv[STGLIM - 1] {
                        iv[IRC - 1] = 5;
                        iv[RADINC - 1] -= 1;
                    }
                    lbl = L::L160;
                }
            }
            L::L140 => {
                iv[NFGCAL - 1] = nfc;
                rfac1 = 1.0;
                v[DSTSAV - 1] = v[DSTNRM - 1];
                if v[FDIF - 1] > v[PREDUC - 1] * v[TUNER1 - 1] {
                    lbl = L::L190;
                } else {
                    if iv[STAGE - 1] < iv[STGLIM - 1] {
                        iv[IRC - 1] = 2;
                    } else {
                        iv[IRC - 1] = 4;
                    }
                    lbl = L::L160;
                }
            }
            L::L160 => {
                iv[XIRC - 1] = iv[IRC - 1];
                let emax = v[GTSTEP - 1] + v[FDIF - 1];
                v[RADFAC - 1] = 0.5 * rfac1;
                if emax < v[GTSTEP - 1] {
                    v[RADFAC - 1] = rfac1 * v[RDFCMN - 1].max(0.5 * v[GTSTEP - 1] / emax);
                }
                lbl = L::L170;
            }
            L::L170 => {
                if v[RELDX - 1] <= v[XFTOL - 1] {
                    iv[IRC - 1] = 12;
                    lbl = L::L240;
                } else {
                    iv[IRC - 1] = iv[XIRC - 1];
                    if v[F - 1] < v[F0 - 1] {
                        lbl = L::L200;
                    } else {
                        lbl = L::L230;
                    }
                }
            }
            L::L190 => {
                if v[FDIF - 1] < -v[TUNER3 - 1] * v[GTSTEP - 1]
                    || iv[RADINC - 1] < 0
                    || iv[RESTOR - 1] == 1
                    || iv[RESTOR - 1] == 3
                {
                    lbl = L::L210;
                } else {
                    v[RADFAC - 1] = v[RDFCMX - 1];
                    let gts = v[GTSTEP - 1];
                    if v[FDIF - 1] < (0.5 / v[RADFAC - 1] - 1.0) * gts {
                        v[RADFAC - 1] = v[INCFAC - 1].max(0.5 * gts / (gts + v[FDIF - 1]));
                    }
                    iv[IRC - 1] = 4;
                    if v[STPPAR - 1] == 0.0
                        || (v[DST0 - 1] >= 0.0
                            && (v[DST0 - 1] < 2.0 * v[DSTNRM - 1] || v[NREDUC - 1] < 1.2 * v[FDIF - 1]))
                    {
                        lbl = L::L230;
                    } else {
                        iv[IRC - 1] = 5;
                        iv[RADINC - 1] += 1;
                        lbl = L::L200;
                    }
                }
            }
            L::L200 => {
                v[FLSTGD - 1] = v[F - 1];
                iv[MLSTGD - 1] = iv[MODEL - 1];
                if iv[RESTOR - 1] == 0 {
                    iv[RESTOR - 1] = 2;
                }
                v[DSTSAV - 1] = v[DSTNRM - 1];
                iv[NFGCAL - 1] = nfc;
                v[PLSTGD - 1] = v[PREDUC - 1];
                v[GTSLST - 1] = v[GTSTEP - 1];
                lbl = L::L230;
            }
            L::L210 => {
                v[RADFAC - 1] = 1.0;
                iv[IRC - 1] = 3;
                lbl = L::L230;
            }
            L::L220 => {
                iv[IRC - 1] = iv[XIRC - 1];
                if v[DSTSAV - 1] < 0.0 {
                    iv[IRC - 1] = 12;
                }
                lbl = L::L240;
            }
            L::L230 => {
                iv[XIRC - 1] = iv[IRC - 1];
                lbl = L::L240;
            }
            L::L240 => {
                if iv[RESTOR - 1] == 1 && v[FLSTGD - 1] < v[F0 - 1] {
                    iv[RESTOR - 1] = 3;
                }
                if v[F - 1].abs() < v[AFCTOL - 1] {
                    iv[IRC - 1] = 10;
                }
                if 0.5 * v[FDIF - 1] > v[PREDUC - 1] {
                    return;
                }
                let emax = v[RFCTOL - 1] * v[F0 - 1].abs();
                let emaxs = v[SCTOL - 1] * v[F0 - 1].abs();
                if v[PREDUC - 1] <= emaxs && (v[DSTNRM - 1] > v[LMAXS - 1] || v[STPPAR - 1] == 0.0) {
                    iv[IRC - 1] = 11;
                }
                if v[DST0 - 1] >= 0.0 {
                    let mut code = 0;
                    if (v[NREDUC - 1] > 0.0 && v[NREDUC - 1] <= emax) || (v[NREDUC - 1] == 0.0 && v[PREDUC - 1] == 0.0)
                    {
                        code = 2;
                    }
                    if v[STPPAR - 1] == 0.0 && v[RELDX - 1] <= v[XCTOL - 1] && goodx {
                        code += 1;
                    }
                    if code > 0 {
                        iv[IRC - 1] = code + 6;
                    }
                }
                lbl = L::L250;
            }
            L::L250 => {
                if iv[IRC - 1] > 5 && iv[IRC - 1] != 12 {
                    return;
                }
                if v[STPPAR - 1] == 0.0 {
                    return;
                }
                let emaxs = v[SCTOL - 1] * v[F0 - 1].abs();
                let need_recomp = if v[DSTNRM - 1] > v[LMAXS - 1] {
                    if 0.5 * v[DSTNRM - 1] <= v[LMAXS - 1] {
                        false
                    } else {
                        let xmax = v[LMAXS - 1] / v[DSTNRM - 1];
                        xmax * (2.0 - xmax) * v[PREDUC - 1] < emaxs
                    }
                } else if v[PREDUC - 1] >= emaxs {
                    false
                } else if v[DST0 - 1] <= 0.0 {
                    true
                } else {
                    0.5 * v[DST0 - 1] > v[LMAXS - 1]
                };
                if !need_recomp {
                    return;
                }
                if v[NREDUC - 1] < 0.0 {
                    lbl = L::L290;
                } else {
                    v[GTSLST - 1] = v[GTSTEP - 1];
                    v[DSTSAV - 1] = v[DSTNRM - 1];
                    if iv[IRC - 1] == 12 {
                        v[DSTSAV - 1] = -v[DSTSAV - 1];
                    }
                    v[PLSTGD - 1] = v[PREDUC - 1];
                    let prev_restor = iv[RESTOR - 1];
                    iv[RESTOR - 1] = if prev_restor == 3 { 0 } else { 2 };
                    iv[IRC - 1] = 6;
                    return;
                }
            }
            L::L280 => {
                v[GTSTEP - 1] = v[GTSLST - 1];
                v[DSTNRM - 1] = v[DSTSAV - 1].abs();
                iv[IRC - 1] = iv[XIRC - 1];
                if v[DSTSAV - 1] <= 0.0 {
                    iv[IRC - 1] = 12;
                }
                v[NREDUC - 1] = -v[PREDUC - 1];
                v[PREDUC - 1] = v[PLSTGD - 1];
                iv[RESTOR - 1] = 3;
                lbl = L::L290;
            }
            L::L290 => {
                if -v[NREDUC - 1] <= v[SCTOL - 1] * v[F0 - 1].abs() {
                    iv[IRC - 1] = 11;
                }
                return;
            }
        }
    }
}

/// Finish covariance computation for `drn2g` (`portsrc.f:DC7VFN`).
// R: portsrc.f:DC7VFN
pub fn dc7vfn(iv: &mut [i32], l: &[f64], lh: usize, _liv: usize, _lv: usize, n: usize, p: usize, v: &mut [f64]) {
    const CNVCOD: usize = 55;
    const COVMAT: usize = 26;
    const F: usize = 10;
    const FDH: usize = 74;
    const H: usize = 56;
    const MODE: usize = 35;
    const RDREQ: usize = 57;
    const REGD: usize = 67;

    iv[0] = iv[CNVCOD - 1];
    let i = iv[MODE - 1] - p as i32;
    iv[MODE - 1] = 0;
    iv[CNVCOD - 1] = 0;
    if iv[FDH - 1] <= 0 {
        return;
    }
    if (i - 2) * (i - 2) == 1 {
        iv[REGD - 1] = 1;
    }
    if iv[RDREQ - 1] % 2 != 1 {
        return;
    }

    let cov = iv[H - 1].unsigned_abs() as usize;
    iv[FDH - 1] = 0;
    if iv[COVMAT - 1] != 0 {
        return;
    }
    if i < 2 {
        dl7nvr(p, &mut v[cov - 1..], l);
        dl7tsq_inplace(p, &mut v[cov - 1..]);
    }
    let scale = v[F - 1] / (0.5 * ((n as isize - p as isize).max(1) as f64));
    dv7scl_inplace(lh, &mut v[cov - 1..], scale);
    iv[COVMAT - 1] = cov as i32;
}

/// Update scale vector `d` for `drmnh` (`portsrc.f:DD7DUP`).
// R: portsrc.f:DD7DUP
pub fn dd7dup(d: &mut [f64], hdiag: &[f64], iv: &[i32], _liv: usize, _lv: usize, n: usize, v: &[f64]) {
    const DFAC: usize = 41;
    const DTOL: usize = 59;
    const DTYPE: usize = 16;
    const NITER: usize = 31;

    if iv[DTYPE - 1] != 1 && iv[NITER - 1] > 0 {
        return;
    }
    let dtoli_base = (iv[DTOL - 1] - 1) as usize;
    let d0i_base = dtoli_base + n;
    let vdfac = v[DFAC - 1];
    for i in 0..n {
        let mut t = hdiag[i].abs().sqrt().max(vdfac * d[i]);
        if t < v[dtoli_base + i] {
            t = v[dtoli_base + i].max(v[d0i_base + i]);
        }
        d[i] = t;
    }
}

/// Update scale vector `d` for `drn2g` (`portsrc.f:DD7UPD`).
// R: portsrc.f:DD7UPD
#[allow(clippy::too_many_arguments)]
pub fn dd7upd(
    d: &mut [f64],
    dr: &[f64],
    iv: &mut [i32],
    _liv: usize,
    _lv: usize,
    n: usize,
    nd: usize,
    nn: usize,
    n2: usize,
    p: usize,
    v: &mut [f64],
) {
    const DFAC: usize = 41;
    const DTYPE: usize = 16;
    const JCN: usize = 66;
    const JTOL: usize = 59;
    const NITER: usize = 31;
    const S: usize = 62;

    if iv[DTYPE - 1] != 1 && iv[NITER - 1] > 0 {
        return;
    }
    let jcn1 = iv[JCN - 1];
    let jcn0 = (jcn1.unsigned_abs() as usize) - 1;
    if jcn1 >= 0 {
        iv[JCN - 1] = -jcn1;
        dv7scp(p, &mut v[jcn0..], 0.0);
    }
    for i in 0..p {
        let mut t = v[jcn0 + i];
        let col = i * nd;
        for k in 0..nn {
            t = t.max(dr[col + k].abs());
        }
        v[jcn0 + i] = t;
    }
    if n2 < n {
        return;
    }
    let vdfac = v[DFAC - 1];
    let jtol0 = (iv[JTOL - 1] - 1) as usize;
    let d0_base = jtol0 + p;
    let mut sii = (iv[S - 1] - 1) as usize;
    for i in 0..p {
        sii += i;
        let mut t = v[jcn0 + i];
        if v[sii] > 0.0 {
            t = t.max(v[sii].sqrt());
        }
        let jtoli = jtol0 + i;
        if t < v[jtoli] {
            t = v[d0_base + i].max(v[jtoli]);
        }
        d[i] = (vdfac * d[i]).max(t);
        sii += 1;
    }
}

/// Compute regression diagnostics and default covariance matrix for `drn2g`
/// (`portsrc.f:DN2LRD`).
// R: portsrc.f:DN2LRD
#[allow(clippy::too_many_arguments)]
pub fn dn2lrd(
    dr: &[f64],
    iv: &[i32],
    l: &[f64],
    lh: usize,
    _liv: usize,
    _lv: usize,
    nd: usize,
    nn: usize,
    p: usize,
    r: &[f64],
    rd: &mut [f64],
    v: &mut [f64],
) {
    const F: usize = 10;
    const H: usize = 56;
    const MODE: usize = 35;
    const RDREQ: usize = 57;
    const STEP: usize = 40;

    let step1 = (iv[STEP - 1] - 1) as usize;
    let req = iv[RDREQ - 1];
    if req <= 0 {
        return;
    }
    if req % 4 >= 2 {
        let ff = if v[F - 1] != 0.0 { 1.0 / v[F - 1].abs().sqrt() } else { 1.0 };
        dv7scp(nn, rd, -1.0);
        for i in 0..nn {
            let a = r[i] * r[i];
            for j in 0..p {
                v[step1 + j] = dr[j * nd + i];
            }
            dl7ivm_inplace(p, &mut v[step1..], l);
            let s = dd7tpr(p, &v[step1..], &v[step1..]);
            let t = 1.0 - s;
            if t <= 0.0 {
                continue;
            }
            rd[i] = (a * s / t).sqrt() * ff;
        }
    }
    if iv[MODE - 1] - (p as i32) < 2 {
        return;
    }
    let cov = (iv[H - 1].unsigned_abs() as usize) - 1;
    let onev = [1.0_f64];
    let mut step_buf = vec![0.0_f64; p];
    for i in 0..nn {
        for j in 0..p {
            step_buf[j] = dr[j * nd + i];
        }
        dl7ivm_inplace(p, &mut step_buf, l);
        dl7itv_inplace(p, &mut step_buf, l);
        do7prd(1, lh, p, &mut v[cov..], &onev, &step_buf, &step_buf);
    }
    v[step1..step1 + p].copy_from_slice(&step_buf);
}

/// Finite-difference Hessian (unconstrained) (`portsrc.f:DF7HES`).
// R: portsrc.f:DF7HES
#[allow(clippy::too_many_arguments)]
pub fn df7hes(
    d: &[f64],
    g: &mut [f64],
    irt: &mut i32,
    iv: &mut [i32],
    _liv: usize,
    _lv: usize,
    p: usize,
    v: &mut [f64],
    x: &mut [f64],
) {
    const COVREQ: usize = 15;
    const DELTA: usize = 52;
    const DELTA0: usize = 44;
    const DLTFDC: usize = 42;
    const F: usize = 10;
    const FDH: usize = 74;
    const FX: usize = 53;
    const H: usize = 56;
    const KAGQT: usize = 33;
    const MODE: usize = 35;
    const NFGCAL: usize = 7;
    const SAVEI: usize = 63;
    const SWITCH: usize = 12;
    const TOOBIG: usize = 2;
    const W: usize = 65;
    const XMSAVE: usize = 51;

    *irt = 4;
    let kind = iv[COVREQ - 1];
    let mut m = iv[MODE - 1] as usize;
    if m == 0 {
        iv[H - 1] = -iv[H - 1].abs();
        iv[FDH - 1] = 0;
        iv[KAGQT - 1] = -1;
        v[FX - 1] = v[F - 1];
    }
    if m > p {
        return;
    }

    if kind >= 0 {
        // Gradient differences
        let gsave1 = (iv[W - 1] as usize) + p - 1;
        if m == 0 {
            dv7cpy(p, &mut v[gsave1..], g);
            iv[SWITCH - 1] = iv[NFGCAL - 1];
        } else {
            let mut del = v[DELTA - 1];
            x[m - 1] = v[XMSAVE - 1];
            if iv[TOOBIG - 1] != 0 {
                if del * x[m - 1] > 0.0 {
                    del *= -0.5;
                    x[m - 1] += del;
                    v[DELTA - 1] = del;
                    *irt = 2;
                    return;
                }
                iv[FDH - 1] = -2;
                v[F - 1] = v[FX - 1];
                *irt = 3;
                iv[NFGCAL - 1] = iv[SWITCH - 1];
                dv7cpy(p, g, &v[gsave1..]);
                return;
            }
            let hes = (-iv[H - 1]) as usize;
            for i in 0..p {
                g[i] = (g[i] - v[gsave1 + i]) / del;
            }
            let k_base = hes + m * (m - 1) / 2 - 1;
            let mut l = k_base + m - 1;
            for i in 0..(m - 1) {
                v[k_base + i] = 0.5 * (v[k_base + i] + g[i]);
            }
            for i in m..=p {
                v[l] = g[i - 1];
                l += i;
            }
        }
        m += 1;
        iv[MODE - 1] = m as i32;
        if m > p {
            iv[FDH - 1] = -iv[H - 1];
            v[F - 1] = v[FX - 1];
            *irt = 3;
            iv[NFGCAL - 1] = iv[SWITCH - 1];
            dv7cpy(p, g, &v[gsave1..]);
            return;
        }
        let mut del = v[DELTA0 - 1] * (1.0 / d[m - 1]).max(x[m - 1].abs());
        if x[m - 1] < 0.0 {
            del = -del;
        }
        v[XMSAVE - 1] = x[m - 1];
        x[m - 1] += del;
        v[DELTA - 1] = del;
        *irt = 2;
        return;
    }

    // Function differences only
    let stp0 = (iv[W - 1] as usize) + p - 2; // 0-based base so stp0 + i is 0-based for 1-based i
    let hes = (-iv[H - 1]) as usize;
    let mut advance_m = m == 0;
    if m == 0 {
        iv[SAVEI - 1] = 0;
    } else {
        let mm1 = m - 1;
        let mm1o2 = m * mm1 / 2;
        let mut i = iv[SAVEI - 1] as usize;
        if i == 0 {
            if iv[TOOBIG - 1] != 0 {
                let stpm = stp0 + m;
                let mut del = v[stpm];
                // R: portsrc.f:8574 has typo X(XMSAVE), intended V(XMSAVE)
                if del * v[XMSAVE - 1] > 0.0 {
                    del *= -0.5;
                    x[m - 1] = v[XMSAVE - 1] + del;
                    v[stpm] = del;
                    *irt = 1;
                    return;
                }
                iv[FDH - 1] = -2;
                v[F - 1] = v[FX - 1];
                *irt = 3;
                return;
            }
            let pp1o2 = p * (p - 1) / 2;
            v[hes + pp1o2 + mm1 - 1] = v[F - 1];
            let mut hmi = hes + mm1o2 - 1;
            for hpi in (hes + pp1o2 - 1..).take(mm1) {
                v[hmi] = v[FX - 1] - (v[F - 1] + v[hpi]);
                hmi += 1;
            }
            v[hmi] = v[F - 1] - 2.0 * v[FX - 1];
            i = 1;
        } else {
            x[i - 1] = v[DELTA - 1];
            if iv[TOOBIG - 1] != 0 {
                iv[FDH - 1] = -2;
                v[F - 1] = v[FX - 1];
                *irt = 3;
                return;
            }
            let stpi = stp0 + i;
            let hmi = hes + mm1o2 + i - 2;
            let stpm = stp0 + m;
            v[hmi] = (v[hmi] + v[F - 1]) / (v[stpi] * v[stpm]);
            i += 1;
            if i > m {
                iv[SAVEI - 1] = 0;
                x[m - 1] = v[XMSAVE - 1];
                advance_m = true;
            }
        }
        if !advance_m {
            iv[SAVEI - 1] = i as i32;
            let stpi = stp0 + i;
            v[DELTA - 1] = x[i - 1];
            x[i - 1] += v[stpi];
            if i == m {
                x[i - 1] = v[XMSAVE - 1] - v[stpi];
            }
            *irt = 1;
            return;
        }
    }

    m += 1;
    iv[MODE - 1] = m as i32;
    if m > p {
        iv[FDH - 1] = hes as i32;
        v[F - 1] = v[FX - 1];
        *irt = 3;
        return;
    }
    let mut del = v[DLTFDC - 1] * (1.0 / d[m - 1]).max(x[m - 1].abs());
    if x[m - 1] < 0.0 {
        del = -del;
    }
    v[XMSAVE - 1] = x[m - 1];
    x[m - 1] += del;
    v[stp0 + m] = del;
    *irt = 1;
}

/// Finite-difference Hessian honoring simple box bounds `b(2, p)` (`portsrc.f:DF7DHB`).
// R: portsrc.f:DF7DHB
#[allow(clippy::too_many_arguments)]
pub fn df7dhb(
    b: &[f64],
    d: &[f64],
    g: &mut [f64],
    irt: &mut i32,
    iv: &mut [i32],
    _liv: usize,
    _lv: usize,
    p: usize,
    v: &mut [f64],
    x: &mut [f64],
) {
    const COVREQ: usize = 15;
    const DELTA: usize = 52;
    const DELTA0: usize = 44;
    const DLTFDC: usize = 42;
    const F: usize = 10;
    const FDH: usize = 74;
    const FX: usize = 53;
    const H: usize = 56;
    const KAGQT: usize = 33;
    const MODE: usize = 35;
    const NFGCAL: usize = 7;
    const SAVEI: usize = 63;
    const SWITCH: usize = 12;
    const TOOBIG: usize = 2;
    const W: usize = 65;
    const XMSAVE: usize = 51;
    const HLIM: f64 = 0.1;

    let b1 = |idx: usize| b[2 * (idx - 1)];
    let b2 = |idx: usize| b[2 * (idx - 1) + 1];

    *irt = 4;
    let kind = iv[COVREQ - 1];
    let mut m = iv[MODE - 1] as usize;
    if m == 0 {
        let hes0 = iv[H - 1].unsigned_abs() as usize;
        iv[H - 1] = -(hes0 as i32);
        iv[FDH - 1] = 0;
        iv[KAGQT - 1] = -1;
        v[FX - 1] = v[F - 1];
        dv7scp(p * (p + 1) / 2, &mut v[hes0 - 1..], 0.0);
    }
    if m > p {
        return;
    }

    let finish = |iv: &mut [i32], v: &mut [f64], g: &mut [f64], irt: &mut i32| {
        v[F - 1] = v[FX - 1];
        *irt = 3;
        if kind >= 0 {
            iv[NFGCAL - 1] = iv[SWITCH - 1];
            let gsave1 = (iv[W - 1] as usize) + p - 1;
            dv7cpy(p, g, &v[gsave1..]);
        }
    };

    if kind >= 0 {
        let gsave1 = (iv[W - 1] as usize) + p - 1;
        if m == 0 {
            dv7cpy(p, &mut v[gsave1..], g);
            iv[SWITCH - 1] = iv[NFGCAL - 1];
        } else {
            let mut del = v[DELTA - 1];
            x[m - 1] = v[XMSAVE - 1];
            if iv[TOOBIG - 1] != 0 {
                let del0 = v[DELTA0 - 1] * (1.0 / d[m - 1]).max(x[m - 1].abs());
                del *= 0.5;
                if (del / del0).abs() <= HLIM {
                    iv[FDH - 1] = -2;
                    finish(iv, v, g, irt);
                    return;
                }
            }
            let hes = (-iv[H - 1]) as usize;
            let inv_del = 1.0 / del;
            for i in 0..p {
                g[i] = inv_del * (g[i] - v[gsave1 + i]);
            }
            let k_base = hes + m * (m - 1) / 2 - 1;
            let mut l = k_base + m - 1;
            for i in 1..m {
                if b1(i) < b2(i) {
                    v[k_base + i - 1] = 0.5 * (v[k_base + i - 1] + g[i - 1]);
                }
            }
            for i in m..=p {
                if b1(i) < b2(i) {
                    v[l] = g[i - 1];
                }
                l += i;
            }
        }
        loop {
            m += 1;
            iv[MODE - 1] = m as i32;
            if m > p {
                iv[FDH - 1] = -iv[H - 1];
                finish(iv, v, g, irt);
                return;
            }
            if b1(m) < b2(m) {
                break;
            }
        }
        let mut del = v[DELTA0 - 1] * (1.0 / d[m - 1]).max(x[m - 1].abs());
        let xm = x[m - 1];
        let xm1;
        if xm >= 0.0 {
            if xm + del <= b2(m) {
                xm1 = xm + del;
            } else if xm - del >= b1(m) {
                xm1 = xm - del;
                del = -del;
            } else {
                iv[FDH - 1] = -2;
                finish(iv, v, g, irt);
                return;
            }
        } else if xm - del >= b1(m) {
            xm1 = xm - del;
            del = -del;
        } else if xm + del <= b2(m) {
            xm1 = xm + del;
        } else {
            iv[FDH - 1] = -2;
            finish(iv, v, g, irt);
            return;
        }
        v[XMSAVE - 1] = xm;
        x[m - 1] = xm1;
        v[DELTA - 1] = del;
        *irt = 2;
        return;
    }

    // Function differences with box bounds
    let stp0 = (iv[W - 1] as usize) + p - 2;
    let hes = (-iv[H - 1]) as usize;

    let compute_step = |m_cur: usize, v: &[f64]| -> Option<(f64, f64, bool)> {
        let xm = v[XMSAVE - 1];
        let mut del = v[DLTFDC - 1] * (1.0 / d[m_cur - 1]).max(xm.abs());
        let mut xm1 = xm + del;
        let mut offsid = false;
        if xm1 > b2(m_cur) {
            offsid = true;
            xm1 = xm - del;
            if xm - 2.0 * del >= b1(m_cur) {
                del = -del;
                return Some((del, xm1, offsid));
            }
            return None;
        }
        if xm - del < b1(m_cur) {
            offsid = true;
            if xm + 2.0 * del <= b2(m_cur) {
                return Some((del, xm1, offsid));
            }
            return None;
        }
        if xm < 0.0 {
            xm1 = xm - del;
            del = -del;
        }
        Some((del, xm1, offsid))
    };

    let need_next_m;
    if m == 0 {
        iv[SAVEI - 1] = 0;
        need_next_m = true;
    } else {
        if iv[TOOBIG - 1] != 0 {
            iv[FDH - 1] = -2;
            finish(iv, v, g, irt);
            return;
        }
        let mm1 = m - 1;
        let mm1o2 = m * mm1 / 2;
        let mut i = iv[SAVEI - 1] as usize;
        if i == 0 {
            let pp1o2 = p * (p - 1) / 2;
            v[hes + pp1o2 + mm1 - 1] = v[F - 1];
            let Some((_, _, offsid)) = compute_step(m, v) else {
                iv[FDH - 1] = -2;
                finish(iv, v, g, irt);
                return;
            };
            let mut hmi = hes + mm1o2 - 1;
            for (hpi, idx) in (hes + pp1o2 - 1..).zip(1..=mm1) {
                v[hmi] = if b1(idx) < b2(idx) { v[FX - 1] - (v[F - 1] + v[hpi]) } else { 0.0 };
                hmi += 1;
            }
            v[hmi] = if offsid { v[FX - 1] - 2.0 * v[F - 1] } else { v[F - 1] - 2.0 * v[FX - 1] };
        } else {
            x[i - 1] = v[DELTA - 1];
            let stpi = stp0 + i;
            let hmi = hes + mm1o2 + i - 2;
            let stpm = stp0 + m;
            v[hmi] = (v[hmi] + v[F - 1]) / (v[stpi] * v[stpm]);
        }

        loop {
            i += 1;
            if i > m {
                iv[SAVEI - 1] = 0;
                x[m - 1] = v[XMSAVE - 1];
                need_next_m = true;
                break;
            }
            if b1(i) < b2(i) {
                iv[SAVEI - 1] = i as i32;
                let stpi = stp0 + i;
                v[DELTA - 1] = x[i - 1];
                x[i - 1] += v[stpi];
                *irt = 1;
                if i == m {
                    let Some((del, _, offsid)) = compute_step(m, v) else {
                        iv[FDH - 1] = -2;
                        finish(iv, v, g, irt);
                        return;
                    };
                    x[m - 1] = if offsid { v[XMSAVE - 1] + 2.0 * del } else { v[XMSAVE - 1] - del };
                }
                return;
            }
        }
    }

    if need_next_m {
        loop {
            m += 1;
            iv[MODE - 1] = m as i32;
            if m > p {
                if b1(p) >= b2(p) {
                    let off = hes + p * (p - 1) / 2 - 1;
                    dv7scp(p, &mut v[off..], 0.0);
                }
                iv[FDH - 1] = hes as i32;
                finish(iv, v, g, irt);
                return;
            }
            if b1(m) < b2(m) {
                break;
            }
        }
        v[XMSAVE - 1] = x[m - 1];
        let Some((del, xm1, _)) = compute_step(m, v) else {
            iv[FDH - 1] = -2;
            finish(iv, v, g, irt);
            return;
        };
        x[m - 1] = xm1;
        v[stp0 + m] = del;
        *irt = 1;
    }
}

/// Stewart's finite-difference gradient (unconstrained) (`portsrc.f:DS7GRD`).
// R: portsrc.f:DS7GRD
#[allow(clippy::too_many_arguments)]
pub fn ds7grd(
    alpha: &[f64],
    d: &[f64],
    eta0: f64,
    fx: &mut f64,
    g: &mut [f64],
    irc: &mut i32,
    n: usize,
    w: &mut [f64],
    x: &mut [f64],
) {
    const C2000: f64 = 2.0e3;
    const HMAX0: f64 = 0.02;
    const HMIN0: f64 = 50.0;
    const P002: f64 = 0.002;
    const FH: usize = 2; // 0-based for 3
    const FX0: usize = 3; // 0-based for 4
    const HSAVE: usize = 4; // 0-based for 5
    const XISAVE: usize = 5; // 0-based for 6

    if *irc < 0 {
        let h = -w[HSAVE];
        let i = (-*irc) as usize;
        if h <= 0.0 {
            w[FH] = *fx;
            x[i - 1] = w[XISAVE] + h;
            w[HSAVE] = h;
            return;
        }
        g[i - 1] = (w[FH] - *fx) / (2.0 * h);
        x[i - 1] = w[XISAVE];
    } else if *irc > 0 {
        let i = *irc as usize;
        g[i - 1] = (*fx - w[FX0]) / w[HSAVE];
        x[i - 1] = w[XISAVE];
    } else {
        w[0] = dr7mdc(3);
        w[1] = w[0].sqrt();
        w[FX0] = *fx;
    }

    let i = (*irc).unsigned_abs() as usize + 1;
    if i > n {
        *fx = w[FX0];
        *irc = 0;
        return;
    }
    *irc = i as i32;
    let afx = w[FX0].abs();
    let machep = w[0];
    let h0 = w[1];
    let hmin = HMIN0 * machep;
    w[XISAVE] = x[i - 1];
    let axi = x[i - 1].abs();
    let axibar = axi.max(1.0 / d[i - 1]);
    let gi = g[i - 1];
    let agi = gi.abs();
    let mut eta = eta0.abs();
    if afx > 0.0 {
        eta = eta.max(agi * axi * machep / afx);
    }
    let alphai = alpha[i - 1];
    let h = if alphai == 0.0 {
        axibar
    } else if gi == 0.0 || *fx == 0.0 {
        h0 * axibar
    } else {
        let afxeta = afx * eta;
        let aai = alphai.abs();
        let mut hf = if gi * gi > afxeta * aai {
            let h1 = 2.0 * (afxeta / aai).sqrt();
            h1 * (1.0 - aai * h1 / (3.0 * aai * h1 + 4.0 * agi))
        } else {
            let h1 = 2.0 * (afxeta * agi).powf(1.0 / 3.0) * aai.powf(-2.0 / 3.0);
            h1 * (1.0 - 2.0 * agi / (3.0 * aai * h1 + 4.0 * agi))
        };
        hf = hf.max(hmin * axibar);
        if aai * hf <= P002 * agi {
            if hf >= HMAX0 * axibar {
                hf = h0 * axibar;
            }
            if alphai * gi < 0.0 {
                hf = -hf;
            }
            hf
        } else {
            let discon = C2000 * afxeta;
            let mut hc = discon / (agi + (gi * gi + aai * discon).sqrt());
            hc = hc.max(hmin * axibar);
            if hc >= HMAX0 * axibar {
                hc = axibar * h0.powf(2.0 / 3.0);
            }
            *irc = -(i as i32);
            hc
        }
    };
    x[i - 1] = w[XISAVE] + h;
    w[HSAVE] = h;
}

/// Stewart's finite-difference gradient honoring box bounds `b(2, p)`
/// (`portsrc.f:DS3GRD`).
// R: portsrc.f:DS3GRD
#[allow(clippy::too_many_arguments)]
pub fn ds3grd(
    alpha: &[f64],
    b: &[f64],
    d: &[f64],
    eta0: f64,
    fx: &mut f64,
    g: &mut [f64],
    irc: &mut i32,
    p: usize,
    w: &mut [f64],
    x: &mut [f64],
) {
    const C2000: f64 = 2.0e3;
    const HMAX0: f64 = 0.02;
    const HMIN0: f64 = 50.0;
    const P002: f64 = 0.002;
    const FH: usize = 2;
    const FX0: usize = 3;
    const HSAVE: usize = 4;
    const XISAVE: usize = 5;

    let b1 = |idx: usize| b[2 * (idx - 1)];
    let b2 = |idx: usize| b[2 * (idx - 1) + 1];

    if *irc < 0 {
        let mut i = (-*irc) as usize;
        if i <= p {
            let h = -w[HSAVE];
            if h <= 0.0 {
                w[FH] = *fx;
                x[i - 1] = w[XISAVE] + h;
                w[HSAVE] = h;
                return;
            }
            g[i - 1] = (w[FH] - *fx) / (2.0 * h);
            x[i - 1] = w[XISAVE];
        } else {
            i -= p;
            if i <= p {
                w[FH] = *fx;
                let h = 2.0 * w[HSAVE];
                x[i - 1] = w[XISAVE] + h;
                w[HSAVE] = h;
                *irc -= p as i32;
                return;
            }
            i -= p;
            g[i - 1] = (4.0 * w[FH] - *fx - 3.0 * w[FX0]) / w[HSAVE];
            *irc = i as i32;
            x[i - 1] = w[XISAVE];
        }
    } else if *irc > 0 {
        let i = *irc as usize;
        g[i - 1] = (*fx - w[FX0]) / w[HSAVE];
        x[i - 1] = w[XISAVE];
    } else {
        w[0] = dr7mdc(3);
        w[1] = w[0].sqrt();
        w[FX0] = *fx;
    }

    loop {
        let i = (*irc).unsigned_abs() as usize + 1;
        if i > p {
            *irc = 0;
            *fx = w[FX0];
            return;
        }
        *irc = i as i32;
        if b1(i) >= b2(i) {
            g[i - 1] = 0.0;
            continue;
        }
        let afx = w[FX0].abs();
        let machep = w[0];
        let h0 = w[1];
        let hmin = HMIN0 * machep;
        let xi = x[i - 1];
        w[XISAVE] = xi;
        let axi = xi.abs();
        let axibar = axi.max(1.0 / d[i - 1]);
        let gi = g[i - 1];
        let agi = gi.abs();
        let mut eta = eta0.abs();
        if afx > 0.0 {
            eta = eta.max(agi * axi * machep / afx);
        }
        let alphai = alpha[i - 1];

        let forward_h: Option<f64>;
        if alphai == 0.0 {
            forward_h = Some(axibar);
        } else if gi == 0.0 || *fx == 0.0 {
            forward_h = Some(h0 * axibar);
        } else {
            let afxeta = afx * eta;
            let aai = alphai.abs();
            let mut h = if gi * gi > afxeta * aai {
                let h1 = 2.0 * (afxeta / aai).sqrt();
                h1 * (1.0 - aai * h1 / (3.0 * aai * h1 + 4.0 * agi))
            } else {
                let h1 = 2.0 * (afxeta * agi).powf(1.0 / 3.0) * aai.powf(-2.0 / 3.0);
                h1 * (1.0 - 2.0 * agi / (3.0 * aai * h1 + 4.0 * agi))
            };
            h = h.max(hmin * axibar);
            if aai * h <= P002 * agi {
                if h >= HMAX0 * axibar {
                    h = h0 * axibar;
                }
                if alphai * gi < 0.0 {
                    h = -h;
                }
                forward_h = Some(h);
            } else {
                let discon = C2000 * afxeta;
                h = discon / (agi + (gi * gi + aai * discon).sqrt());
                h = h.max(hmin * axibar);
                if h >= HMAX0 * axibar {
                    h = axibar * h0.powf(2.0 / 3.0);
                }
                let mut xih = xi + h;
                if xi - h < b1(i) {
                    if xi + 2.0 * h > b2(i) {
                        *irc = (i + p) as i32;
                        *fx = w[FX0];
                        return;
                    }
                    *irc = -((i + p) as i32);
                } else if xih <= b2(i) {
                    *irc = -(i as i32);
                } else {
                    h = -h;
                    xih = xi + h;
                    if xi + 2.0 * h < b1(i) {
                        *irc = (i + p) as i32;
                        *fx = w[FX0];
                        return;
                    }
                    *irc = -((i + p) as i32);
                }
                x[i - 1] = xih;
                w[HSAVE] = h;
                return;
            }
        }

        if let Some(mut h) = forward_h {
            let mut hit = false;
            loop {
                let xih = xi + h;
                let ok = if h > 0.0 { xih <= b2(i) } else { xih >= b1(i) };
                if ok {
                    x[i - 1] = xih;
                    w[HSAVE] = h;
                    return;
                }
                if hit {
                    *irc = (i + p) as i32;
                    *fx = w[FX0];
                    return;
                }
                hit = true;
                h = -h;
            }
        }
    }
}
