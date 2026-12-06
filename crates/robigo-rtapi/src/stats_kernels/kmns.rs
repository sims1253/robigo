//! Pure-Rust port of GNU R 4.6.2's `src/library/stats/src/kmns.f`.
//!
//! Hartigan-Wong k-means clustering (Algorithm AS 136): `kmns`, `optra`, `qtran`.

/// Trace and interrupt callbacks for Hartigan-Wong k-means (`kmns.f`).
pub trait KmnsCallbacks {
    /// Called after each `optra` pass when `trace > 0` (`kmns1` in `kmeans.c`).
    fn trace_optra(&mut self, _k: i32, _iter: i32, _indx: i32) {}
    /// Called on each quick-transfer pass after the first when `trace > 0` (`kmnsQpr` in `kmeans.c`).
    fn trace_qtran(&mut self, _istep: i32, _icoun: i32, _ncp: &[i32], _trace: i32) {}
    /// Called between quick-transfer sweeps (`rchkusr`); return `true` to abort on interrupt.
    fn check_interrupt(&mut self) -> bool {
        false
    }
}

/// Default no-op callbacks for [`kmns`].
#[derive(Default, Debug, Clone, Copy)]
pub struct NoopKmnsCallbacks;
impl KmnsCallbacks for NoopKmnsCallbacks {}

const BIG: f64 = 1.0e30;

/// Hartigan-Wong k-means (`kmns.f:KMNS`).
///
/// - `a`: `m x n` column-major data matrix.
/// - `c`: `k x n` column-major initial/output cluster centers.
/// - `ic1`, `ic2`: length `m` (1-based cluster assignments).
/// - `nc`, `an1`, `an2`, `ncp`, `live`, `wss`: length `k`.
/// - `d`: length `m`.
/// - `itran`: length `k + 1` (`itran[0]` on input holds `iMaxQtr`, the quick-transfer step limit).
/// - `iter`: on input max iterations; on output number of iterations performed.
/// - `ifault`: on input trace level (`iTrace`); on output fault code (`0` = ok, `1` = empty cluster,
///   `2` = did not converge in `iter` steps, `3` = invalid `k`, `4` = quick-transfer step limit).
// R: kmns.f:KMNS
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn kmns<Cb: KmnsCallbacks>(
    a: &[f64],
    m: usize,
    n: usize,
    c: &mut [f64],
    k: usize,
    ic1: &mut [i32],
    ic2: &mut [i32],
    nc: &mut [i32],
    an1: &mut [f64],
    an2: &mut [f64],
    ncp: &mut [i32],
    d: &mut [f64],
    itran: &mut [i32],
    live: &mut [i32],
    iter: &mut i32,
    wss: &mut [f64],
    ifault: &mut i32,
    cb: &mut Cb,
) -> Result<(), &'static str> {
    let itrace = *ifault;
    let mut imax_qtr = itran[0];
    *ifault = 3;
    if k <= 1 || k >= m {
        return Ok(());
    }
    *ifault = 0;

    // For each point I, find its two closest centres, IC1(I) and IC2(I).
    for i in 0..m {
        ic1[i] = 1;
        ic2[i] = 2;
        let mut dt = [0.0_f64; 2];
        for il in 0..2 {
            let mut s = 0.0;
            for j in 0..n {
                let da = a[j * m + i] - c[j * k + il];
                s += da * da;
            }
            dt[il] = s;
        }
        if dt[0] > dt[1] {
            ic1[i] = 2;
            ic2[i] = 1;
            dt.swap(0, 1);
        }
        'l_loop: for l in 3..=k {
            let mut db = 0.0;
            for j in 0..n {
                let dc = a[j * m + i] - c[j * k + (l - 1)];
                db += dc * dc;
                if db >= dt[1] {
                    continue 'l_loop;
                }
            }
            if db >= dt[0] {
                dt[1] = db;
                ic2[i] = l as i32;
            } else {
                dt[1] = dt[0];
                ic2[i] = ic1[i];
                dt[0] = db;
                ic1[i] = l as i32;
            }
        }
    }

    // Update cluster centres to be the average of points contained within them.
    for v in nc.iter_mut().take(k) {
        *v = 0;
    }
    for v in c.iter_mut().take(k * n) {
        *v = 0.0;
    }
    for i in 0..m {
        let l = (ic1[i] - 1) as usize;
        nc[l] += 1;
        for j in 0..n {
            c[j * k + l] += a[j * m + i];
        }
    }

    // Check for empty cluster and initialize AN1, AN2, ITRAN, NCP.
    for l in 0..k {
        if nc[l] == 0 {
            *ifault = 1;
            return Ok(());
        }
        let aa = nc[l] as f64;
        for j in 0..n {
            c[j * k + l] /= aa;
        }
        an2[l] = aa / (aa + 1.0);
        an1[l] = BIG;
        if aa > 1.0 {
            an1[l] = aa / (aa - 1.0);
        }
        itran[l] = 1;
        ncp[l] = -1;
    }

    let max_iter = *iter;
    let mut indx: i32 = 0;
    let mut ij_final = max_iter + 1;
    let mut converged = false;

    for ij in 1..=max_iter {
        if cb.check_interrupt() {
            return Err("interrupted");
        }
        optra(a, m, n, c, k, ic1, ic2, nc, an1, an2, ncp, d, itran, live, &mut indx);
        if itrace > 0 {
            cb.trace_optra(k as i32, ij, indx);
        }
        if indx == m as i32 {
            ij_final = ij;
            converged = true;
            break;
        }

        qtran(a, m, n, c, k, ic1, ic2, nc, an1, an2, ncp, d, itran, &mut indx, itrace, &mut imax_qtr, cb)?;
        if imax_qtr < 0 {
            *ifault = 4;
            ij_final = ij;
            converged = true;
            break;
        }
        if k == 2 {
            ij_final = ij;
            converged = true;
            break;
        }
        for v in ncp.iter_mut().take(k) {
            *v = 0;
        }
    }

    if !converged {
        *ifault = 2;
    }
    *iter = ij_final;

    // Compute within-cluster sum of squares for each cluster.
    for v in wss.iter_mut().take(k) {
        *v = 0.0;
    }
    for v in c.iter_mut().take(k * n) {
        *v = 0.0;
    }
    for i in 0..m {
        let ii = (ic1[i] - 1) as usize;
        for j in 0..n {
            c[j * k + ii] += a[j * m + i];
        }
    }
    for j in 0..n {
        for l in 0..k {
            c[j * k + l] /= nc[l] as f64;
        }
        for i in 0..m {
            let ii = (ic1[i] - 1) as usize;
            let da = a[j * m + i] - c[j * k + ii];
            wss[ii] += da * da;
        }
    }
    Ok(())
}

/// Optimal-transfer stage (`kmns.f:OPTRA`).
// R: kmns.f:OPTRA
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn optra(
    a: &[f64],
    m: usize,
    n: usize,
    c: &mut [f64],
    k: usize,
    ic1: &mut [i32],
    ic2: &mut [i32],
    nc: &mut [i32],
    an1: &mut [f64],
    an2: &mut [f64],
    ncp: &mut [i32],
    d: &mut [f64],
    itran: &mut [i32],
    live: &mut [i32],
    indx: &mut i32,
) {
    let m_i32 = m as i32;
    for l in 0..k {
        if itran[l] == 1 {
            live[l] = m_i32 + 1;
        }
    }

    for i in 1..=m {
        let i0 = i - 1;
        let i_i32 = i as i32;
        *indx += 1;
        let l1 = (ic1[i0] - 1) as usize;
        let mut l2 = (ic2[i0] - 1) as usize;
        let ll = l2;

        if nc[l1] != 1 {
            if ncp[l1] != 0 {
                let mut de = 0.0;
                for j in 0..n {
                    let df = a[j * m + i0] - c[j * k + l1];
                    de += df * df;
                }
                d[i0] = de * an1[l1];
            }

            let mut da = 0.0;
            for j in 0..n {
                let db = a[j * m + i0] - c[j * k + l2];
                da += db * db;
            }
            let mut r2 = da * an2[l2];

            'l_loop: for l in 0..k {
                if (i_i32 >= live[l1] && i_i32 >= live[l]) || l == l1 || l == ll {
                    continue;
                }
                let rr = r2 / an2[l];
                let mut dc = 0.0;
                for j in 0..n {
                    let dd = a[j * m + i0] - c[j * k + l];
                    dc += dd * dd;
                    if dc >= rr {
                        continue 'l_loop;
                    }
                }
                r2 = dc * an2[l];
                l2 = l;
            }

            if r2 >= d[i0] {
                ic2[i0] = (l2 + 1) as i32;
            } else {
                *indx = 0;
                live[l1] = m_i32 + i_i32;
                live[l2] = m_i32 + i_i32;
                ncp[l1] = i_i32;
                ncp[l2] = i_i32;
                let al1 = nc[l1] as f64;
                let alw = al1 - 1.0;
                let al2 = nc[l2] as f64;
                let alt = al2 + 1.0;
                for j in 0..n {
                    c[j * k + l1] = (c[j * k + l1] * al1 - a[j * m + i0]) / alw;
                    c[j * k + l2] = (c[j * k + l2] * al2 + a[j * m + i0]) / alt;
                }
                nc[l1] -= 1;
                nc[l2] += 1;
                an2[l1] = alw / al1;
                an1[l1] = BIG;
                if alw > 1.0 {
                    an1[l1] = alw / (alw - 1.0);
                }
                an1[l2] = alt / al2;
                an2[l2] = alt / (alt + 1.0);
                ic1[i0] = (l2 + 1) as i32;
                ic2[i0] = (l1 + 1) as i32;
            }
        }

        if *indx == m_i32 {
            return;
        }
    }

    for l in 0..k {
        itran[l] = 0;
        live[l] -= m_i32;
    }
}

/// Quick-transfer stage (`kmns.f:QTRAN`).
// R: kmns.f:QTRAN
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn qtran<Cb: KmnsCallbacks>(
    a: &[f64],
    m: usize,
    n: usize,
    c: &mut [f64],
    k: usize,
    ic1: &mut [i32],
    ic2: &mut [i32],
    nc: &mut [i32],
    an1: &mut [f64],
    an2: &mut [f64],
    ncp: &mut [i32],
    d: &mut [f64],
    itran: &mut [i32],
    indx: &mut i32,
    itrace: i32,
    imax_qtr: &mut i32,
    cb: &mut Cb,
) -> Result<(), &'static str> {
    let m_i32 = m as i32;
    let mut icoun: i32 = 0;
    let mut istep: i32 = 0;

    loop {
        for i in 1..=m {
            let i0 = i - 1;
            if itrace > 0 && istep >= 1 && i == 1 {
                cb.trace_qtran(istep, icoun, &ncp[..k], itrace);
            }
            icoun += 1;
            istep += 1;
            if istep >= *imax_qtr {
                *imax_qtr = -1;
                return Ok(());
            }
            let l1 = (ic1[i0] - 1) as usize;
            let l2 = (ic2[i0] - 1) as usize;

            if nc[l1] != 1 {
                if istep <= ncp[l1] {
                    let mut da = 0.0;
                    for j in 0..n {
                        let db = a[j * m + i0] - c[j * k + l1];
                        da += db * db;
                    }
                    d[i0] = da * an1[l1];
                }

                if istep < ncp[l1] || istep < ncp[l2] {
                    let r2 = d[i0] / an2[l2];
                    let mut dd = 0.0;
                    let mut transfer = true;
                    for j in 0..n {
                        let de = a[j * m + i0] - c[j * k + l2];
                        dd += de * de;
                        if dd >= r2 {
                            transfer = false;
                            break;
                        }
                    }
                    if transfer {
                        icoun = 0;
                        *indx = 0;
                        itran[l1] = 1;
                        itran[l2] = 1;
                        ncp[l1] = istep + m_i32;
                        ncp[l2] = istep + m_i32;
                        let al1 = nc[l1] as f64;
                        let alw = al1 - 1.0;
                        let al2 = nc[l2] as f64;
                        let alt = al2 + 1.0;
                        for j in 0..n {
                            c[j * k + l1] = (c[j * k + l1] * al1 - a[j * m + i0]) / alw;
                            c[j * k + l2] = (c[j * k + l2] * al2 + a[j * m + i0]) / alt;
                        }
                        nc[l1] -= 1;
                        nc[l2] += 1;
                        an2[l1] = alw / al1;
                        an1[l1] = BIG;
                        if alw > 1.0 {
                            an1[l1] = alw / (alw - 1.0);
                        }
                        an1[l2] = alt / al2;
                        an2[l2] = alt / (alt + 1.0);
                        ic1[i0] = (l2 + 1) as i32;
                        ic2[i0] = (l1 + 1) as i32;
                    }
                }
            }

            if icoun == m_i32 {
                return Ok(());
            }
        }

        if cb.check_interrupt() {
            return Err("interrupted");
        }
    }
}
