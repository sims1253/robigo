//! Pure-Rust port of GNU R 4.6.2's smoothing spline Fortran and C routines:
//! `bsplvd.f`, `bvalue.f`, `bvalus.f`, `qsbart.f` (`rbart`), `sgram.f`,
//! `sinerp.f`, `sslvrg.f`, `stxwx.f`, and `sbart.c` (`sbart`).

use robigo_numerics::linpack::{daxpy, ddot};

/// Optional diagnostic/trace callbacks for smoothing spline routines.
pub trait SplinesCallbacks {
    /// Called when `bvalue` sees `mflag != 0`.
    fn warn(&mut self, _msg: &str) {}
    /// Called for `sbart` trace output when `ispar < 0`.
    fn printf(&mut self, _msg: &str) {}
    /// Called for `sbart` non-finite diagnostic messages (`REprintf`).
    fn eprintf(&mut self, _msg: &str) {}
}

/// Default no-op callbacks for smoothing spline routines.
#[derive(Default, Debug, Clone, Copy)]
pub struct NoopSplinesCallbacks;
impl SplinesCallbacks for NoopSplinesCallbacks {}

/// Safe slice-based `interv` (`appl/interv.c:findInterval2` with `rightmost_closed = false`,
/// `all_inside = false`, `left_open = false`).
///
/// Returns 1-based interval index `ilo` and sets `mflag` (`-1`, `0`, `+1`).
// R: appl/interv.c:findInterval2
fn interv(xt: &[f64], n: usize, x: f64, ilo_in: usize) -> (usize, i32) {
    if n == 0 {
        return (0, 0);
    }
    let mut ilo = ilo_in;
    if ilo == 0 {
        if x < xt[0] {
            return (0, -1);
        }
        ilo = 1;
    }
    let mut ihi = ilo + 1;
    if ihi >= n {
        if x >= xt[n - 1] {
            return (n, 1);
        }
        if n <= 1 {
            return (0, -1);
        }
        ilo = n - 1;
        ihi = n;
    }

    if x < xt[ihi - 1] {
        if x >= xt[ilo - 1] {
            return (ilo, 0);
        }
        let mut istep: usize = 1;
        loop {
            ihi = ilo;
            if ihi <= istep + 1 {
                ilo = 1;
                if x < xt[0] {
                    return (0, -1);
                }
                break;
            }
            ilo = ihi - istep;
            if x >= xt[ilo - 1] {
                break;
            }
            istep *= 2;
        }
    } else {
        let mut istep: usize = 1;
        loop {
            ilo = ihi;
            ihi = ilo + istep;
            if ihi >= n {
                if x >= xt[n - 1] {
                    return (n, 1);
                }
                ihi = n;
                break;
            }
            if x < xt[ihi - 1] {
                break;
            }
            istep *= 2;
        }
    }

    loop {
        let middle = (ilo + ihi) / 2;
        if middle == ilo {
            return (ilo, 0);
        }
        if x >= xt[middle - 1] {
            ilo = middle;
        } else {
            ihi = middle;
        }
    }
}

/// Safe slice-based `dpbfa` (`appl/dpbfa.f`): Cholesky factorization of a
/// symmetric positive definite band matrix stored in column-major `abd(lda, n)`.
// R: appl/dpbfa.f
fn dpbfa(abd: &mut [f64], lda: usize, n: usize, m: usize) -> i32 {
    for j in 1..=n {
        let mut s = 0.0;
        let mut ik = m + 1;
        let jk0 = j.saturating_sub(m).max(1);
        let mu = (m + 2).saturating_sub(j).max(1);
        for (k, jk) in (mu..=m).zip(jk0..) {
            let len = k - mu;
            let dot = if len > 0 {
                let a_ik_jk = (ik - 1) + (jk - 1) * lda;
                let a_mu_j = (mu - 1) + (j - 1) * lda;
                ddot(len, &abd[a_ik_jk..a_ik_jk + len], &abd[a_mu_j..a_mu_j + len])
            } else {
                0.0
            };
            let idx_kj = (k - 1) + (j - 1) * lda;
            let idx_m1_jk = m + (jk - 1) * lda;
            let t = (abd[idx_kj] - dot) / abd[idx_m1_jk];
            abd[idx_kj] = t;
            s += t * t;
            ik -= 1;
        }
        let diag_idx = m + (j - 1) * lda;
        s = abd[diag_idx] - s;
        if s <= 0.0 {
            return j as i32;
        }
        abd[diag_idx] = s.sqrt();
    }
    0
}

/// Safe slice-based `dpbsl` (`appl/dpbsl.f`): solves `A * x = b` using the
/// Cholesky factor computed by [`dpbfa`].
// R: appl/dpbsl.f
fn dpbsl(abd: &mut [f64], lda: usize, n: usize, m: usize, b: &mut [f64]) {
    for k in 1..=n {
        let lm = (k - 1).min(m);
        let la = m + 1 - lm;
        let lb = k - lm;
        let t = if lm > 0 {
            let a_off = (la - 1) + (k - 1) * lda;
            ddot(lm, &abd[a_off..a_off + lm], &b[lb - 1..lb - 1 + lm])
        } else {
            0.0
        };
        b[k - 1] = (b[k - 1] - t) / abd[m + (k - 1) * lda];
    }
    for kb in 1..=n {
        let k = n + 1 - kb;
        let lm = (k - 1).min(m);
        let la = m + 1 - lm;
        let lb = k - lm;
        b[k - 1] /= abd[m + (k - 1) * lda];
        let t = -b[k - 1];
        if lm > 0 {
            let a_off = (la - 1) + (k - 1) * lda;
            daxpy(lm, t, &abd[a_off..a_off + lm], &mut b[lb - 1..lb - 1 + lm]);
        }
    }
}

/// Local state replacing `SAVE j, deltal, deltar` in `bsplvd.f:bsplvb`.
struct BsplvbState {
    j: usize,
    deltal: [f64; 20],
    deltar: [f64; 20],
}

impl Default for BsplvbState {
    fn default() -> Self {
        Self { j: 1, deltal: [0.0; 20], deltar: [0.0; 20] }
    }
}

// R: bsplvd.f:bsplvb
fn bsplvb(t: &[f64], jhigh: usize, index: usize, x: f64, left: usize, biatx: &mut [f64], st: &mut BsplvbState) {
    if index != 2 {
        st.j = 1;
        biatx[0] = 1.0;
        if st.j >= jhigh {
            return;
        }
    }
    loop {
        let jp1 = st.j + 1;
        st.deltar[st.j - 1] = t[left + st.j - 1] - x;
        st.deltal[st.j - 1] = x - t[left - st.j];
        let mut saved = 0.0;
        for i in 1..=st.j {
            let term = biatx[i - 1] / (st.deltar[i - 1] + st.deltal[jp1 - i - 1]);
            biatx[i - 1] = saved + st.deltar[i - 1] * term;
            saved = st.deltal[jp1 - i - 1] * term;
        }
        biatx[jp1 - 1] = saved;
        st.j = jp1;
        if st.j >= jhigh {
            break;
        }
    }
}

/// Evaluate all non-vanishing B-splines and their derivatives at `x`
/// (`bsplvd.f:bsplvd`).
///
/// - `t`: knot array of length `>= left + k`.
/// - `k`: B-spline order.
/// - `x`: evaluation point (`t[left - 1] <= x <= t[left]`).
/// - `left`: 1-based left knot index.
/// - `a`: column-major `k x k` scratch array.
/// - `dbiatx`: column-major `k x nderiv` output array.
/// - `nderiv`: number of derivative orders (`1` = values only).
// R: bsplvd.f:bsplvd
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn bsplvd(
    t: &[f64],
    _lent: usize,
    k: usize,
    x: f64,
    left: usize,
    a: &mut [f64],
    dbiatx: &mut [f64],
    nderiv: usize,
) {
    let mhigh = nderiv.min(k).max(1);
    let kp1 = k + 1;
    let mut st = BsplvbState::default();
    bsplvb(t, kp1 - mhigh, 1, x, left, dbiatx, &mut st);
    if mhigh == 1 {
        return;
    }

    let mut ideriv = mhigh;
    for _m in 2..=mhigh {
        for (jp1mid, j) in (1..).zip(ideriv..=k) {
            dbiatx[(ideriv - 1) * k + (j - 1)] = dbiatx[jp1mid - 1];
        }
        ideriv -= 1;
        bsplvb(t, kp1 - ideriv, 2, x, left, dbiatx, &mut st);
    }

    let mut jlow = 1;
    for i in 1..=k {
        for j in jlow..=k {
            a[(i - 1) * k + (j - 1)] = 0.0;
        }
        jlow = i;
        a[(i - 1) * k + (i - 1)] = 1.0;
    }

    for m in 2..=mhigh {
        let kp1mm = kp1 - m;
        let fkp1mm = kp1mm as f64;
        let mut il = left;
        let mut i = k;
        for _ldummy in 1..=kp1mm {
            let factor = fkp1mm / (t[il + kp1mm - 1] - t[il - 1]);
            for j in 1..=i {
                let idx_ij = (j - 1) * k + (i - 1);
                let idx_im1_j = (j - 1) * k + (i - 2);
                a[idx_ij] = (a[idx_ij] - a[idx_im1_j]) * factor;
            }
            il -= 1;
            i -= 1;
        }

        for i in 1..=k {
            let mut sum = 0.0;
            let jl = i.max(m);
            for j in jl..=k {
                sum += a[(i - 1) * k + (j - 1)] * dbiatx[(m - 1) * k + (j - 1)];
            }
            dbiatx[(m - 1) * k + (i - 1)] = sum;
        }
    }
}

/// Evaluate `jderiv`-th derivative of a B-spline at `x` (`bvalue.f:bvalue`).
// R: bvalue.f:bvalue
#[cold]
pub fn bvalue_with_hint<Cb: SplinesCallbacks>(
    t: &[f64],
    bcoef: &[f64],
    n: usize,
    k: usize,
    x: f64,
    jderiv: usize,
    ilo_hint: &mut usize,
    cb: &mut Cb,
) -> f64 {
    if jderiv >= k {
        return 0.0;
    }
    let i = if x != t[n] || t[n] != t[n + k - 1] {
        let (idx, mflag) = interv(t, n + k, x, *ilo_hint);
        *ilo_hint = idx;
        if mflag != 0 {
            cb.warn("bvalue()  mflag != 0: should never happen!");
            return 0.0;
        }
        idx
    } else {
        *ilo_hint = n;
        n
    };

    let km1 = k - 1;
    if km1 == 0 {
        return bcoef[i - 1];
    }

    let mut aj = [0.0_f64; 20];
    let mut dm = [0.0_f64; 20];
    let mut dp = [0.0_f64; 20];

    let mut jcmin = 1usize;
    let imk = i as isize - k as isize;
    if imk >= 0 {
        for j in 1..=km1 {
            dm[j - 1] = x - t[i - j];
        }
    } else {
        jcmin = (1 - imk) as usize;
        for j in 1..=i {
            dm[j - 1] = x - t[i - j];
        }
        for j in i..=km1 {
            aj[k - j - 1] = 0.0;
            dm[j - 1] = dm[i - 1];
        }
    }

    let mut jcmax = k;
    let nmi = n as isize - i as isize;
    if nmi >= 0 {
        for j in 1..=km1 {
            dp[j - 1] = t[i + j - 1] - x;
        }
    } else {
        jcmax = (k as isize + nmi) as usize;
        for j in 1..=jcmax {
            dp[j - 1] = t[i + j - 1] - x;
        }
        for j in jcmax..=km1 {
            aj[j] = 0.0;
            dp[j - 1] = dp[jcmax - 1];
        }
    }

    for jc in jcmin..=jcmax {
        aj[jc - 1] = bcoef[(imk + jc as isize - 1) as usize];
    }

    if jderiv >= 1 {
        for j in 1..=jderiv {
            let kmj = k - j;
            let fkmj = kmj as f64;
            let mut ilo = kmj;
            for jj in 1..=kmj {
                aj[jj - 1] = ((aj[jj] - aj[jj - 1]) / (dm[ilo - 1] + dp[jj - 1])) * fkmj;
                ilo -= 1;
            }
        }
    }

    if jderiv != km1 {
        for j in (jderiv + 1)..=km1 {
            let kmj = k - j;
            let mut ilo = kmj;
            for jj in 1..=kmj {
                aj[jj - 1] = (aj[jj] * dm[ilo - 1] + aj[jj - 1] * dp[jj - 1]) / (dm[ilo - 1] + dp[jj - 1]);
                ilo -= 1;
            }
        }
    }

    aj[0]
}

/// Evaluate `jderiv`-th derivative of a B-spline at `x` (`bvalue.f:bvalue`).
// R: bvalue.f:bvalue
#[cold]
pub fn bvalue(t: &[f64], bcoef: &[f64], n: usize, k: usize, x: f64, jderiv: usize) -> f64 {
    let mut ilo = 1usize;
    let mut cb = NoopSplinesCallbacks;
    bvalue_with_hint(t, bcoef, n, k, x, jderiv, &mut ilo, &mut cb)
}

/// Evaluate cubic B-spline (or its `order`-th derivative) at vector `x`
/// (`bvalus.f:bvalus`).
// R: bvalus.f:bvalus
#[cold]
pub fn bvalus<Cb: SplinesCallbacks>(
    n: usize,
    knot: &[f64],
    coef: &[f64],
    nk: usize,
    x: &[f64],
    s: &mut [f64],
    order: usize,
    cb: &mut Cb,
) {
    let mut ilo = 1usize;
    for i in 0..n {
        s[i] = bvalue_with_hint(knot, coef, nk, 4, x[i], order, &mut ilo, cb);
    }
}

/// Compute the upper four diagonals of the cubic B-spline Gram matrix `SIGMA`
/// (`sgram.f:sgram`).
// R: sgram.f:sgram
#[cold]
pub fn sgram(sg0: &mut [f64], sg1: &mut [f64], sg2: &mut [f64], sg3: &mut [f64], tb: &[f64], nb: usize) {
    let lentb = nb + 4;
    sg0[..nb].fill(0.0);
    sg1[..nb].fill(0.0);
    sg2[..nb].fill(0.0);
    sg3[..nb].fill(0.0);

    let mut vnikx = [0.0_f64; 12]; // 4 x 3
    let mut work = [0.0_f64; 16];
    let mut yw1 = [0.0_f64; 4];
    let mut yw2 = [0.0_f64; 4];
    let mut ileft = 1usize;

    #[inline]
    fn contrib(wpt: f64, yw1: &[f64; 4], yw2: &[f64; 4], ii: usize, jj: usize) -> f64 {
        // R: sgram.f uses literal 0.3330d0 (not 1/3)
        wpt * (yw1[ii] * yw1[jj] + (yw2[ii] * yw1[jj] + yw2[jj] * yw1[ii]) * 0.5 + yw2[ii] * yw2[jj] * 0.3330)
    }

    for i in 0..nb {
        let (il, _mflag) = interv(tb, nb + 1, tb[i], ileft);
        ileft = il;

        bsplvd(tb, lentb, 4, tb[i], ileft, &mut work, &mut vnikx, 3);
        for ii in 0..4 {
            yw1[ii] = vnikx[2 * 4 + ii];
        }

        bsplvd(tb, lentb, 4, tb[i + 1], ileft, &mut work, &mut vnikx, 3);
        for ii in 0..4 {
            yw2[ii] = vnikx[2 * 4 + ii] - yw1[ii];
        }

        let wpt = tb[i + 1] - tb[i];
        if ileft >= 4 {
            for ii in 0..4 {
                let idx = ileft - 4 + ii;
                sg0[idx] += contrib(wpt, &yw1, &yw2, ii, ii);
                if ii + 1 < 4 {
                    sg1[idx] += contrib(wpt, &yw1, &yw2, ii, ii + 1);
                }
                if ii + 2 < 4 {
                    sg2[idx] += contrib(wpt, &yw1, &yw2, ii, ii + 2);
                }
                if ii + 3 < 4 {
                    sg3[idx] += contrib(wpt, &yw1, &yw2, ii, ii + 3);
                }
            }
        } else if ileft == 3 {
            for ii in 0..3 {
                let idx = ileft - 3 + ii;
                sg0[idx] += contrib(wpt, &yw1, &yw2, ii, ii);
                if ii + 1 < 3 {
                    sg1[idx] += contrib(wpt, &yw1, &yw2, ii, ii + 1);
                }
                if ii + 2 < 3 {
                    sg2[idx] += contrib(wpt, &yw1, &yw2, ii, ii + 2);
                }
            }
        } else if ileft == 2 {
            for ii in 0..2 {
                let idx = ileft - 2 + ii;
                sg0[idx] += contrib(wpt, &yw1, &yw2, ii, ii);
                if ii + 1 < 2 {
                    sg1[idx] += contrib(wpt, &yw1, &yw2, ii, ii + 1);
                }
            }
        } else if ileft == 1 {
            sg0[0] += contrib(wpt, &yw1, &yw2, 0, 0);
        }
    }
}

/// Compute `X' W^2 X` (banded diagonals `hs0..hs3`) and `X' W^2 Z` (`y`)
/// (`stxwx.f:stxwx`).
// R: stxwx.f:stxwx
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn stxwx(
    x: &[f64],
    z: &[f64],
    w: &[f64],
    k: usize,
    xknot: &[f64],
    n: usize,
    y: &mut [f64],
    hs0: &mut [f64],
    hs1: &mut [f64],
    hs2: &mut [f64],
    hs3: &mut [f64],
) {
    let lenxk = n + 4;
    y[..n].fill(0.0);
    hs0[..n].fill(0.0);
    hs1[..n].fill(0.0);
    hs2[..n].fill(0.0);
    hs3[..n].fill(0.0);

    let mut vnikx = [0.0_f64; 4];
    let mut work = [0.0_f64; 16];
    let mut ileft = 1usize;
    let eps = 0.1e-9;

    for i in 0..k {
        let (mut il, mflag) = interv(xknot, n + 1, x[i], ileft);
        if mflag == 1 {
            if x[i] <= xknot[il - 1] + eps {
                il -= 1;
            } else {
                return;
            }
        }
        ileft = il;
        bsplvd(xknot, lenxk, 4, x[i], ileft, &mut work, &mut vnikx, 1);

        let w2 = w[i] * w[i];
        let v0 = vnikx[0];
        let v1 = vnikx[1];
        let v2 = vnikx[2];
        let v3 = vnikx[3];

        let j0 = ileft - 4;
        y[j0] += w2 * z[i] * v0;
        hs0[j0] += w2 * v0 * v0;
        hs1[j0] += w2 * v0 * v1;
        hs2[j0] += w2 * v0 * v2;
        hs3[j0] += w2 * v0 * v3;

        let j1 = ileft - 3;
        y[j1] += w2 * z[i] * v1;
        hs0[j1] += w2 * v1 * v1;
        hs1[j1] += w2 * v1 * v2;
        hs2[j1] += w2 * v1 * v3;

        let j2 = ileft - 2;
        y[j2] += w2 * z[i] * v2;
        hs0[j2] += w2 * v2 * v2;
        hs1[j2] += w2 * v2 * v3;

        let j3 = ileft - 1;
        y[j3] += w2 * z[i] * v3;
        hs0[j3] += w2 * v3 * v3;
    }
}

/// Compute inner products between columns of `L^{-1}` (`sinerp.f:sinerp`).
// R: sinerp.f:sinerp
#[cold]
pub fn sinerp(abd: &[f64], ld4: usize, nk: usize, p1ip: &mut [f64], p2ip: &mut [f64], ldnk: usize, flag: i32) {
    let mut wjm3 = [0.0_f64; 3];
    let mut wjm2 = [0.0_f64; 2];
    let mut wjm1 = [0.0_f64; 1];

    for i in 1..=nk {
        let j = nk - i + 1; // 1..=nk descending
        let j0 = j - 1;
        let c0 = 1.0 / abd[j0 * ld4 + 3];
        let (c1, c2, c3) = if j + 3 <= nk {
            (abd[(j0 + 3) * ld4] * c0, abd[(j0 + 2) * ld4 + 1] * c0, abd[(j0 + 1) * ld4 + 2] * c0)
        } else if j + 2 == nk {
            (0.0, abd[(j0 + 2) * ld4 + 1] * c0, abd[(j0 + 1) * ld4 + 2] * c0)
        } else if j + 1 == nk {
            (0.0, 0.0, abd[(j0 + 1) * ld4 + 2] * c0)
        } else {
            (0.0, 0.0, 0.0)
        };

        let p1 = -(c1 * wjm3[0] + c2 * wjm3[1] + c3 * wjm3[2]);
        let p2 = -(c1 * wjm3[1] + c2 * wjm2[0] + c3 * wjm2[1]);
        let p3 = -(c1 * wjm3[2] + c2 * wjm2[1] + c3 * wjm1[0]);
        let p4 = c0 * c0
            + c1 * c1 * wjm3[0]
            + 2.0 * c1 * c2 * wjm3[1]
            + 2.0 * c1 * c3 * wjm3[2]
            + c2 * c2 * wjm2[0]
            + 2.0 * c2 * c3 * wjm2[1]
            + c3 * c3 * wjm1[0];

        p1ip[j0 * ld4] = p1;
        p1ip[j0 * ld4 + 1] = p2;
        p1ip[j0 * ld4 + 2] = p3;
        p1ip[j0 * ld4 + 3] = p4;

        wjm3[0] = wjm2[0];
        wjm3[1] = wjm2[1];
        wjm3[2] = p2;
        wjm2[0] = wjm1[0];
        wjm2[1] = p3;
        wjm1[0] = p4;
    }

    if flag != 0 {
        for i in 1..=nk {
            let j = nk - i + 1;
            for k in 1..=4 {
                if j + k - 1 > nk {
                    break;
                }
                p2ip[(j + k - 2) * ldnk + (j - 1)] = p1ip[(j - 1) * ld4 + (4 - k)];
            }
        }
        for i in 1..=nk {
            let j = nk - i + 1;
            if j > 4 {
                for k in (1..=(j - 4)).rev() {
                    let k0 = k - 1;
                    let c0 = 1.0 / abd[k0 * ld4 + 3];
                    let c1 = abd[(k0 + 3) * ld4] * c0;
                    let c2 = abd[(k0 + 2) * ld4 + 1] * c0;
                    let c3 = abd[(k0 + 1) * ld4 + 2] * c0;
                    let col = (j - 1) * ldnk;
                    p2ip[col + k0] = -(c1 * p2ip[col + k0 + 3] + c2 * p2ip[col + k0 + 2] + c3 * p2ip[col + k0 + 1]);
                }
            }
        }
    }
}

/// Compute smoothing spline for parameter `lambda` and evaluate GCV / OCV / df
/// criterion (`sslvrg.f:sslvrg`).
// R: sslvrg.f:sslvrg
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn sslvrg<Cb: SplinesCallbacks>(
    penalt: f64,
    dofoff: f64,
    x: &[f64],
    y: &[f64],
    w: &[f64],
    ssw: f64,
    n: usize,
    knot: &[f64],
    nk: usize,
    coef: &mut [f64],
    sz: &mut [f64],
    lev: &mut [f64],
    crit: &mut f64,
    icrit: i32,
    lambda: f64,
    xwy: &[f64],
    hs0: &[f64],
    hs1: &[f64],
    hs2: &[f64],
    hs3: &[f64],
    sg0: &[f64],
    sg1: &[f64],
    sg2: &[f64],
    sg3: &[f64],
    abd: &mut [f64],
    p1ip: &mut [f64],
    p2ip: &mut [f64],
    ld4: usize,
    ldnk: usize,
    info: &mut i32,
    cb: &mut Cb,
) {
    let lenkno = nk + 4;
    let eps = 1e-11;

    for i in 0..nk {
        coef[i] = xwy[i];
        abd[i * ld4 + 3] = hs0[i] + lambda * sg0[i];
    }
    for i in 0..nk.saturating_sub(1) {
        abd[(i + 1) * ld4 + 2] = hs1[i] + lambda * sg1[i];
    }
    for i in 0..nk.saturating_sub(2) {
        abd[(i + 2) * ld4 + 1] = hs2[i] + lambda * sg2[i];
    }
    for i in 0..nk.saturating_sub(3) {
        abd[(i + 3) * ld4] = hs3[i] + lambda * sg3[i];
    }

    *info = dpbfa(abd, ld4, nk, 3);
    if *info != 0 {
        return;
    }
    dpbsl(abd, ld4, nk, 3, coef);

    let mut ilo_bval = 1usize;
    for i in 0..n {
        sz[i] = bvalue_with_hint(knot, coef, nk, 4, x[i], 0, &mut ilo_bval, cb);
    }

    if icrit >= 1 {
        sinerp(abd, ld4, nk, p1ip, p2ip, ldnk, 0);
        let mut ileft = 1usize;
        let mut vnikx = [0.0_f64; 4];
        let mut work = [0.0_f64; 16];
        for i in 0..n {
            let mut xv = x[i];
            let (mut il, mflag) = interv(knot, nk + 1, xv, ileft);
            if mflag == -1 {
                il = 4;
                xv = knot[3] + eps;
            } else if mflag == 1 {
                il = nk;
                xv = knot[nk] - eps;
            }
            ileft = il;
            let j0 = ileft - 4; // 0-based version of j = ileft - 3
            bsplvd(knot, lenkno, 4, xv, ileft, &mut work, &mut vnikx, 1);
            let b0 = vnikx[0];
            let b1 = vnikx[1];
            let b2 = vnikx[2];
            let b3 = vnikx[3];
            let w2 = w[i] * w[i];
            lev[i] = (p1ip[j0 * ld4 + 3] * b0 * b0
                + 2.0 * p1ip[j0 * ld4 + 2] * b0 * b1
                + 2.0 * p1ip[j0 * ld4 + 1] * b0 * b2
                + 2.0 * p1ip[j0 * ld4] * b0 * b3
                + p1ip[(j0 + 1) * ld4 + 3] * b1 * b1
                + 2.0 * p1ip[(j0 + 1) * ld4 + 2] * b1 * b2
                + 2.0 * p1ip[(j0 + 1) * ld4 + 1] * b1 * b3
                + p1ip[(j0 + 2) * ld4 + 3] * b2 * b2
                + 2.0 * p1ip[(j0 + 2) * ld4 + 2] * b2 * b3
                + p1ip[(j0 + 3) * ld4 + 3] * b3 * b3)
                * w2;
        }

        let mut df = 0.0;
        if icrit == 1 {
            let mut rss = ssw;
            let mut sumw = 0.0;
            for i in 0..n {
                let t = (y[i] - sz[i]) * w[i];
                rss += t * t;
                df += lev[i];
                sumw += w[i] * w[i];
            }
            let d = 1.0 - (dofoff + penalt * df) / sumw;
            *crit = (rss / sumw) / (d * d);
        } else if icrit == 2 {
            let mut c = 0.0;
            for i in 0..n {
                let t = ((y[i] - sz[i]) * w[i]) / (1.0 - lev[i]);
                c += t * t;
            }
            *crit = c / (n as f64);
        } else {
            for i in 0..n {
                df += lev[i];
            }
            if icrit == 3 {
                *crit = 3.0 + (dofoff - df) * (dofoff - df);
            } else {
                *crit = df - dofoff;
            }
        }
    }
}

#[inline]
fn fsign(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        return x + y;
    }
    if y >= 0.0 { x.abs() } else { -x.abs() }
}

/// Format a float like C `printf("%<width>.<prec>e", val)` (2-digit signed exponent).
fn fmt_c_e(val: f64, width: usize, prec: usize) -> String {
    if !val.is_finite() {
        let s = if val.is_nan() {
            "nan"
        } else if val.is_sign_negative() {
            "-inf"
        } else {
            "inf"
        };
        return format!("{s:>width$}");
    }
    let raw = format!("{val:.prec$e}");
    let (mant, exp_str) = raw.split_once('e').unwrap_or((&raw, "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let sign = if exp < 0 { '-' } else { '+' };
    let body = format!("{mant}e{sign}{:02}", exp.abs());
    format!("{body:>width$}")
}

/// Format a float like C `printf("%<width>.<prec>g", val)`.
fn fmt_c_g(val: f64, width: usize, prec: usize) -> String {
    if !val.is_finite() {
        let s = if val.is_nan() {
            "nan"
        } else if val.is_sign_negative() {
            "-inf"
        } else {
            "inf"
        };
        return format!("{s:>width$}");
    }
    let p = prec.max(1);
    let prec_e = p - 1;
    let raw = format!("{val:.prec_e$e}");
    let (mant, exp_str) = raw.split_once('e').unwrap_or((&raw, "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let body = if exp < -4 || exp >= p as i32 {
        let trimmed = if mant.contains('.') { mant.trim_end_matches('0').trim_end_matches('.') } else { mant };
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{trimmed}e{sign}{:02}", exp.abs())
    } else {
        let frac = (p as i32 - 1 - exp).max(0) as usize;
        let fixed = format!("{val:.frac$}");
        if fixed.contains('.') { fixed.trim_end_matches('0').trim_end_matches('.').to_string() } else { fixed }
    };
    format!("{body:>width$}")
}

/// Cubic B-spline smoother with Brent golden-section/parabolic search
/// (`sbart.c:sbart`).
// R: sbart.c:sbart
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn sbart<Cb: SplinesCallbacks>(
    penalt: f64,
    dofoff: f64,
    xs: &[f64],
    ys: &[f64],
    ws: &mut [f64],
    ssw: f64,
    n: usize,
    knot: &[f64],
    nk: usize,
    coef: &mut [f64],
    sz: &mut [f64],
    lev: &mut [f64],
    crit: &mut f64,
    icrit: i32,
    spar: &mut f64,
    ispar: i32,
    iter: &mut i32,
    lspar: &mut f64,
    uspar: f64,
    tol: f64,
    eps: f64,
    ratio_out: &mut f64,
    isetup: &mut i32,
    xwy: &mut [f64],
    hs0: &mut [f64],
    hs1: &mut [f64],
    hs2: &mut [f64],
    hs3: &mut [f64],
    sg0: &mut [f64],
    sg1: &mut [f64],
    sg2: &mut [f64],
    sg3: &mut [f64],
    abd: &mut [f64],
    p1ip: &mut [f64],
    p2ip: &mut [f64],
    ld4: usize,
    ldnk: usize,
    ier: &mut i32,
    cb: &mut Cb,
) {
    const C_GOLD: f64 = 0.38196601125010515;
    const BIG_F: f64 = 1e100;

    let tracing = ispar < 0;
    let mut spar_is_lambda = false;
    let mut ratio = 1.0;

    for wi in ws.iter_mut().take(n) {
        if *wi > 0.0 {
            *wi = wi.sqrt();
        }
    }

    if *isetup < 0 {
        spar_is_lambda = true;
    } else if *isetup != 1 {
        sgram(sg0, sg1, sg2, sg3, knot, nk);
        stxwx(xs, ys, ws, n, knot, nk, xwy, hs0, hs1, hs2, hs3);
        spar_is_lambda = *isetup == 2;
        if !spar_is_lambda {
            let mut t1 = 0.0;
            let mut t2 = 0.0;
            for i in 2..nk.saturating_sub(3) {
                t1 += hs0[i];
                t2 += sg0[i];
            }
            ratio = t1 / t2;
        }
        *isetup = 1;
    } else {
        ratio = *ratio_out;
    }

    let sspline_comp = |sp: f64,
                        lspar: &mut f64,
                        coef: &mut [f64],
                        sz: &mut [f64],
                        lev: &mut [f64],
                        crit: &mut f64,
                        abd: &mut [f64],
                        p1ip: &mut [f64],
                        p2ip: &mut [f64],
                        ier: &mut i32,
                        cb: &mut Cb| {
        *lspar = if spar_is_lambda { sp } else { ratio * 16.0_f64.powf(sp * 6.0 - 2.0) };
        sslvrg(
            penalt, dofoff, xs, ys, ws, ssw, n, knot, nk, coef, sz, lev, crit, icrit, *lspar, xwy, hs0, hs1, hs2, hs3,
            sg0, sg1, sg2, sg3, abd, p1ip, p2ip, ld4, ldnk, ier, cb,
        );
    };

    if ispar == 1 {
        sspline_comp(*spar, lspar, coef, sz, lev, crit, abd, p1ip, p2ip, ier, cb);
        *ratio_out = ratio;
        return;
    }

    let ax = *lspar;
    let bx = uspar;
    let maxit = *iter;
    *iter = 0;
    let mut a = ax;
    let mut b = bx;
    let mut v = a + C_GOLD * (b - a);
    let mut w = v;
    let mut x = v;
    let mut e: f64 = 0.0;
    let mut d = 0.0;

    sspline_comp(x, lspar, coef, sz, lev, crit, abd, p1ip, p2ip, ier, cb);
    let mut fx = *crit;
    let mut fv = fx;
    let mut fw = fx;

    let crit_disp = |val: f64| if icrit == 3 { val - 3.0 } else { val };

    while *ier == 0 {
        let xm = (a + b) * 0.5;
        let tol1 = eps * x.abs() + tol / 3.0;
        let tol2 = tol1 * 2.0;
        *iter += 1;

        let mut fparabol = false;
        if tracing {
            if *iter == 1 {
                let kind = match icrit {
                    1 => "GCV",
                    2 => "CV",
                    3 => "(df0-df)^2",
                    _ => "?f?",
                };
                cb.printf(&format!(
                    "sbart (ratio = {}) iterations; initial tol1 = {} :\n\
                     {:>11} {:>14}  {:>9} {:>11}  Kind {:>11} {:>12}\n\
                     \x20-------------------------------------------------------------------------------\n",
                    fmt_c_g(ratio, 15, 8),
                    fmt_c_e(tol1, 12, 6),
                    "spar",
                    kind,
                    "b - a",
                    "e",
                    "NEW lspar",
                    "crit"
                ));
            }
            cb.printf(&format!(
                "{x:11.8} {} {} {}",
                fmt_c_g(crit_disp(fx), 14, 9),
                fmt_c_e(b - a, 9, 4),
                fmt_c_g(e, 11, 5)
            ));
        }

        if (x - xm).abs() <= tol2 - (b - a) * 0.5 || *iter > maxit {
            break;
        }

        let mut do_golden = e.abs() <= tol1 || fx >= BIG_F || fv >= BIG_F || fw >= BIG_F;

        if !do_golden {
            if tracing {
                cb.printf(" FP");
                fparabol = true;
            }
            let r_val = (x - w) * (fx - fv);
            let mut q = (x - v) * (fx - fw);
            let mut p = (x - v) * q - (x - w) * r_val;
            q = (q - r_val) * 2.0;
            if q > 0.0 {
                p = -p;
            }
            q = q.abs();
            let r_old = e;
            e = d;

            if p.abs() >= (0.5 * q * r_old).abs() || q == 0.0 || p <= q * (a - x) || p >= q * (b - x) {
                do_golden = true;
            } else {
                if tracing {
                    cb.printf(" PI ");
                }
                d = p / q;
                if !d.is_finite() {
                    cb.eprintf(&format!(" !FIN(d:=p/q): ier={}, (v,w, p,q)= {v}, {w}, {p}, {q}\n", *ier));
                }
                let u_tmp = x + d;
                if u_tmp - a < tol2 || b - u_tmp < tol2 {
                    d = fsign(tol1, xm - x);
                }
            }
        }

        if do_golden {
            if tracing {
                cb.printf(if fparabol { " GS " } else { " GS -- " });
            }
            e = if x >= xm { a - x } else { b - x };
            d = C_GOLD * e;
        }

        let u = x + if d.abs() >= tol1 { d } else { fsign(tol1, d) };
        sspline_comp(u, lspar, coef, sz, lev, crit, abd, p1ip, p2ip, ier, cb);
        let mut fu = *crit;
        if tracing {
            cb.printf(&format!("{} {}\n", fmt_c_g(*lspar, 11, 6), fmt_c_g(crit_disp(fu), 12, 6)));
        }
        if !fu.is_finite() {
            cb.eprintf(&format!("spar-finding: non-finite value {fu}; using BIG value\n"));
            fu = 2.0 * BIG_F;
        }

        if fu <= fx {
            if u >= x {
                a = x;
            } else {
                b = x;
            }
            v = w;
            fv = fw;
            w = x;
            fw = fx;
            x = u;
            fx = fu;
        } else {
            if u < x {
                a = u;
            } else {
                b = u;
            }
            if fu <= fw || w == x {
                v = w;
                fv = fw;
                w = u;
                fw = fu;
            } else if fu <= fv || v == x || v == w {
                v = u;
                fv = fu;
            }
        }
    }

    if tracing {
        cb.printf(&format!("  >>> {} {}\n", fmt_c_g(*lspar, 12, 6), fmt_c_g(crit_disp(fx), 12, 6)));
    }
    *ratio_out = ratio;
    *spar = x;
    *crit = fx;
}

/// Top-level `rbart` entry point (`qsbart.f:rbart`) used by R's `smooth.spline`.
///
/// `scrtch` must have length at least `(9 + 2 * ld4 + ldnk) * nk` (or
/// `(9 + 2 * ld4) * nk` when `ldnk == 0`).
// R: qsbart.f:rbart
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn rbart<Cb: SplinesCallbacks>(
    penalt: f64,
    dofoff: f64,
    xs: &[f64],
    ys: &[f64],
    ws: &mut [f64],
    ssw: f64,
    n: usize,
    knot: &[f64],
    nk: usize,
    coef: &mut [f64],
    sz: &mut [f64],
    lev: &mut [f64],
    crit: &mut f64,
    iparms: &mut [i32; 4],
    spar: &mut f64,
    parms: &mut [f64; 5],
    scrtch: &mut [f64],
    ld4: usize,
    ldnk: usize,
    ier: &mut i32,
    cb: &mut Cb,
) {
    let mut isetup = if iparms[3] == 1 { 2 } else { 0 };
    let (xwy, rest) = scrtch.split_at_mut(nk);
    let (hs0, rest) = rest.split_at_mut(nk);
    let (hs1, rest) = rest.split_at_mut(nk);
    let (hs2, rest) = rest.split_at_mut(nk);
    let (hs3, rest) = rest.split_at_mut(nk);
    let (sg0, rest) = rest.split_at_mut(nk);
    let (sg1, rest) = rest.split_at_mut(nk);
    let (sg2, rest) = rest.split_at_mut(nk);
    let (sg3, rest) = rest.split_at_mut(nk);
    let (abd, rest) = rest.split_at_mut(ld4 * nk);
    let (p1ip, p2ip) = rest.split_at_mut(ld4 * nk);

    let icrit = iparms[0];
    let ispar = iparms[1];
    let mut iter = iparms[2];
    let mut lspar = parms[0];
    let uspar = parms[1];
    let tol = parms[2];
    let eps = parms[3];
    let mut ratio = parms[4];

    sbart(
        penalt,
        dofoff,
        xs,
        ys,
        ws,
        ssw,
        n,
        knot,
        nk,
        coef,
        sz,
        lev,
        crit,
        icrit,
        spar,
        ispar,
        &mut iter,
        &mut lspar,
        uspar,
        tol,
        eps,
        &mut ratio,
        &mut isetup,
        xwy,
        hs0,
        hs1,
        hs2,
        hs3,
        sg0,
        sg1,
        sg2,
        sg3,
        abd,
        p1ip,
        p2ip,
        ld4,
        ldnk,
        ier,
        cb,
    );

    iparms[2] = iter;
    parms[0] = lspar;
    parms[4] = ratio;
}
