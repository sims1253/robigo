//! Safe, pure-Rust ports of GNU R 4.6.2's LINPACK routines (`src/appl/*.f`),
//! `d1mach` (`src/nmath/d1mach.c`), and `interv` (`src/appl/interv.c`).
//!
//! `robigo-rtapi::linpack` wraps these slice-based kernels in the exported
//! Fortran/C ABI shims.

// ---- Reference BLAS level-1 helpers -----------------------------------------

// BLAS: ddot.f (unit strides, unrolled by 5)
pub(crate) fn ddot(n: usize, dx: &[f64], dy: &[f64]) -> f64 {
    let mut dtemp = 0.0;
    if n == 0 {
        return dtemp;
    }
    let m = n % 5;
    for i in 0..m {
        dtemp += dx[i] * dy[i];
    }
    if n < 5 {
        return dtemp;
    }
    let mut i = m;
    while i < n {
        dtemp = dtemp
            + dx[i] * dy[i]
            + dx[i + 1] * dy[i + 1]
            + dx[i + 2] * dy[i + 2]
            + dx[i + 3] * dy[i + 3]
            + dx[i + 4] * dy[i + 4];
        i += 5;
    }
    dtemp
}

// BLAS: daxpy.f (unit strides, unrolled by 4)
pub(crate) fn daxpy(n: usize, da: f64, dx: &[f64], dy: &mut [f64]) {
    if n == 0 || da == 0.0 {
        return;
    }
    let m = n % 4;
    for i in 0..m {
        dy[i] += da * dx[i];
    }
    if n < 4 {
        return;
    }
    let mut i = m;
    while i < n {
        dy[i] += da * dx[i];
        dy[i + 1] += da * dx[i + 1];
        dy[i + 2] += da * dx[i + 2];
        dy[i + 3] += da * dx[i + 3];
        i += 4;
    }
}

// BLAS: dscal.f (unit stride)
pub(crate) fn dscal(n: usize, da: f64, dx: &mut [f64]) {
    for v in dx.iter_mut().take(n) {
        *v *= da;
    }
}

// BLAS: dnrm2.f90 (Blue's scaling, unit stride)
pub(crate) fn dnrm2(n: usize, x: &[f64]) -> f64 {
    let tsml = 2f64.powi(-511);
    let tbig = 2f64.powi(486);
    let ssml = 2f64.powi(537);
    let sbig = 2f64.powi(-538);
    let maxn = f64::MAX;
    if n == 0 {
        return 0.0;
    }
    let mut notbig = true;
    let (mut asml, mut amed, mut abig) = (0.0f64, 0.0f64, 0.0f64);
    for &v in x.iter().take(n) {
        let ax = v.abs();
        if ax > tbig {
            abig += (ax * sbig) * (ax * sbig);
            notbig = false;
        } else if ax < tsml {
            if notbig {
                asml += (ax * ssml) * (ax * ssml);
            }
        } else {
            amed += ax * ax;
        }
    }
    let (scl, sumsq);
    if abig > 0.0 {
        if amed > 0.0 || amed > maxn || amed.is_nan() {
            abig += (amed * sbig) * sbig;
        }
        scl = 1.0 / sbig;
        sumsq = abig;
    } else if asml > 0.0 {
        if amed > 0.0 || amed > maxn || amed.is_nan() {
            let amed2 = amed.sqrt();
            let asml2 = asml.sqrt() / ssml;
            let (ymin, ymax) = if asml2 > amed2 { (amed2, asml2) } else { (asml2, amed2) };
            scl = 1.0;
            sumsq = ymax * ymax * (1.0 + (ymin / ymax) * (ymin / ymax));
        } else {
            scl = 1.0 / ssml;
            sumsq = asml;
        }
    } else {
        scl = 1.0;
        sumsq = amed;
    }
    scl * sumsq.sqrt()
}

fn dswap_cols(buf: &mut [f64], n: usize, off_a: usize, off_b: usize) {
    if off_a == off_b || n == 0 {
        return;
    }
    for i in 0..n {
        buf.swap(off_a + i, off_b + i);
    }
}

/// `daxpy` between two slices within the same buffer `buf[src..src+n]` -> `buf[dst..dst+n]`.
fn daxpy_in(buf: &mut [f64], n: usize, da: f64, src: usize, dst: usize) {
    if n == 0 || da == 0.0 {
        return;
    }
    if src + n <= dst {
        let (head, tail) = buf.split_at_mut(dst);
        daxpy(n, da, &head[src..src + n], &mut tail[..n]);
    } else if dst + n <= src {
        let (head, tail) = buf.split_at_mut(src);
        daxpy(n, da, &tail[..n], &mut head[dst..dst + n]);
    } else {
        let tmp: Vec<f64> = buf[src..src + n].to_vec();
        daxpy(n, da, &tmp, &mut buf[dst..dst + n]);
    }
}

/// `drot` between two disjoint columns within the same buffer `buf`.
fn drot_in(buf: &mut [f64], n: usize, off_x: usize, off_y: usize, c: f64, s: f64) {
    for i in 0..n {
        let xi = buf[off_x + i];
        let yi = buf[off_y + i];
        buf[off_x + i] = c * xi + s * yi;
        buf[off_y + i] = c * yi - s * xi;
    }
}

fn fsign(a: f64, b: f64) -> f64 {
    if b.is_sign_negative() { -a.abs() } else { a.abs() }
}

// ---- Core QR routines (dqrdc2, dqrsl, dqrls, dqrutl) -----------------------

// R: appl/dqrdc2.f
#[allow(clippy::too_many_arguments)]
pub fn dqrdc2(
    x: &mut [f64],
    ldx: usize,
    n: usize,
    p: usize,
    tol: f64,
    qraux: &mut [f64],
    jpvt: &mut [i32],
    work: &mut [f64],
) -> usize {
    let at = |i: usize, j: usize| i + j * ldx;
    if n > 0 {
        for j in 0..p {
            qraux[j] = dnrm2(n, &x[at(0, j)..]);
            work[j] = qraux[j];
            work[p + j] = qraux[j];
            if work[p + j] == 0.0 {
                work[p + j] = 1.0;
            }
        }
    }
    let lup = n.min(p);
    let mut k = p + 1;
    for l in 1..=lup {
        loop {
            if l >= k || qraux[l - 1] >= work[p + l - 1] * tol {
                break;
            }
            for i in 0..n {
                let t = x[at(i, l - 1)];
                for j in (l + 1)..=p {
                    x[at(i, j - 2)] = x[at(i, j - 1)];
                }
                x[at(i, p - 1)] = t;
            }
            let i = jpvt[l - 1];
            let t = qraux[l - 1];
            let tt = work[l - 1];
            let ttt = work[p + l - 1];
            for j in (l + 1)..=p {
                jpvt[j - 2] = jpvt[j - 1];
                qraux[j - 2] = qraux[j - 1];
                work[j - 2] = work[j - 1];
                work[p + j - 2] = work[p + j - 1];
            }
            jpvt[p - 1] = i;
            qraux[p - 1] = t;
            work[p - 1] = tt;
            work[2 * p - 1] = ttt;
            k -= 1;
        }
        if l == n {
            continue;
        }
        let ll = l - 1;
        let col = at(ll, ll);
        let mut nrmxl = dnrm2(n - l + 1, &x[col..]);
        if nrmxl == 0.0 {
            continue;
        }
        if x[col] != 0.0 {
            nrmxl = fsign(nrmxl, x[col]);
        }
        dscal(n - l + 1, 1.0 / nrmxl, &mut x[col..]);
        x[col] += 1.0;
        for j in (l + 1)..=p {
            let cj = at(ll, j - 1);
            let (head, tail) = x.split_at_mut(cj);
            let t = -ddot(n - l + 1, &head[col..], tail) / head[col];
            daxpy(n - l + 1, t, &head[col..], tail);
            if qraux[j - 1] != 0.0 {
                let r = tail[0].abs() / qraux[j - 1];
                let tt = (1.0 - r * r).max(0.0);
                let t = tt;
                if t.abs() >= 1e-6 {
                    qraux[j - 1] *= t.sqrt();
                } else {
                    qraux[j - 1] = dnrm2(n - l, &tail[1..]);
                    work[j - 1] = qraux[j - 1];
                }
            }
        }
        qraux[ll] = x[col];
        x[col] = -nrmxl;
    }
    (k - 1).min(n)
}

#[derive(Default)]
pub struct Qrsl<'a> {
    pub qy: Option<&'a mut [f64]>,
    pub qty: Option<&'a mut [f64]>,
    pub b: Option<&'a mut [f64]>,
    pub rsd: Option<&'a mut [f64]>,
    pub xb: Option<&'a mut [f64]>,
}

// R: appl/dqrsl.f
#[allow(clippy::too_many_arguments)]
pub fn dqrsl(x: &mut [f64], ldx: usize, n: usize, k: usize, qraux: &[f64], y: &[f64], o: &mut Qrsl, job: i32) -> i32 {
    let at = |i: usize, j: usize| i + j * ldx;
    let mut info = 0;
    let cqy = job / 10000 != 0;
    let cqty = job % 10000 != 0;
    let cb = (job % 1000) / 100 != 0;
    let cr = (job % 100) / 10 != 0;
    let cxb = job % 10 != 0;
    let ju = k.min(n.saturating_sub(1));
    macro_rules! out {
        ($f:ident) => {
            o.$f.as_deref_mut().expect(concat!("dqrsl: ", stringify!($f)))
        };
    }
    if ju == 0 {
        if cqy {
            out!(qy)[0] = y[0];
        }
        if cqty {
            out!(qty)[0] = y[0];
        }
        if cxb {
            out!(xb)[0] = y[0];
        }
        if cb {
            if x[0] != 0.0 {
                out!(b)[0] = y[0] / x[0];
            } else {
                info = 1;
            }
        }
        if cr {
            out!(rsd)[0] = 0.0;
        }
        return info;
    }
    if cqy {
        out!(qy)[..n].copy_from_slice(&y[..n]);
    }
    if cqty {
        out!(qty)[..n].copy_from_slice(&y[..n]);
    }
    let house = |x: &mut [f64], j: usize, v: &mut [f64]| {
        if qraux[j - 1] == 0.0 {
            return;
        }
        let d = at(j - 1, j - 1);
        let temp = x[d];
        x[d] = qraux[j - 1];
        let t = -ddot(n - j + 1, &x[d..], &v[j - 1..]) / x[d];
        daxpy(n - j + 1, t, &x[d..], &mut v[j - 1..]);
        x[d] = temp;
    };
    if cqy {
        let qy = out!(qy);
        for jj in 1..=ju {
            house(x, ju - jj + 1, qy);
        }
    }
    if cqty {
        let qty = out!(qty);
        for j in 1..=ju {
            house(x, j, qty);
        }
    }
    let qty_copy: Vec<f64> = if cqty { out!(qty)[..n].to_vec() } else { vec![] };
    if cb {
        out!(b)[..k].copy_from_slice(&qty_copy[..k]);
    }
    if cxb {
        out!(xb)[..k].copy_from_slice(&qty_copy[..k]);
    }
    if cr && k < n {
        out!(rsd)[k..n].copy_from_slice(&qty_copy[k..n]);
    }
    if cxb && k < n {
        for v in out!(xb)[k..n].iter_mut() {
            *v = 0.0;
        }
    }
    if cr {
        for v in out!(rsd)[..k].iter_mut() {
            *v = 0.0;
        }
    }
    if cb {
        let b = out!(b);
        for jj in 1..=k {
            let j = k - jj + 1;
            let d = at(j - 1, j - 1);
            if x[d] == 0.0 {
                info = j as i32;
                break;
            }
            b[j - 1] /= x[d];
            if j != 1 {
                let t = -b[j - 1];
                daxpy(j - 1, t, &x[at(0, j - 1)..], b);
            }
        }
    }
    if cr || cxb {
        for jj in 1..=ju {
            let j = ju - jj + 1;
            if qraux[j - 1] == 0.0 {
                continue;
            }
            if cr {
                house(x, j, out!(rsd));
            }
            if cxb {
                house(x, j, out!(xb));
            }
        }
    }
    info
}

// R: appl/dqrls.f
#[allow(clippy::too_many_arguments)]
pub fn dqrls(
    x: &mut [f64],
    n: usize,
    p: usize,
    y: &[f64],
    ny: usize,
    tol: f64,
    b: &mut [f64],
    rsd: &mut [f64],
    qty: &mut [f64],
    jpvt: &mut [i32],
    qraux: &mut [f64],
    work: &mut [f64],
) -> usize {
    let k = dqrdc2(x, n, n, p, tol, qraux, jpvt, work);
    if k > 0 {
        for jj in 0..ny {
            let yc = &y[jj * n..(jj + 1) * n];
            let mut o = Qrsl {
                qty: Some(&mut qty[jj * n..(jj + 1) * n]),
                b: Some(&mut b[jj * p..(jj + 1) * p]),
                rsd: Some(&mut rsd[jj * n..(jj + 1) * n]),
                ..Default::default()
            };
            dqrsl(x, n, n, k, qraux, yc, &mut o, 1110);
        }
    } else {
        rsd[..n * ny].copy_from_slice(&y[..n * ny]);
    }
    for jj in 0..ny {
        for j in k..p {
            b[j + jj * p] = 0.0;
        }
    }
    k
}

#[derive(Clone, Copy)]
pub enum QrUtil {
    Qty,
    Qy,
    Coef,
    Rsd,
    Xb,
}

#[allow(clippy::too_many_arguments)]
pub fn dqrutl(
    what: QrUtil,
    x: &mut [f64],
    n: usize,
    k: usize,
    qraux: &[f64],
    y: &mut [f64],
    ny: usize,
    out: &mut [f64],
) -> i32 {
    let mut info = 0;
    for j in 0..ny {
        let ycol: Vec<f64> = y[j * n..(j + 1) * n].to_vec();
        match what {
            QrUtil::Qty => {
                let mut o = Qrsl { qty: Some(&mut out[j * n..(j + 1) * n]), ..Default::default() };
                info = dqrsl(x, n, n, k, qraux, &ycol, &mut o, 1000);
            }
            QrUtil::Qy => {
                let mut o = Qrsl { qy: Some(&mut out[j * n..(j + 1) * n]), ..Default::default() };
                info = dqrsl(x, n, n, k, qraux, &ycol, &mut o, 10000);
            }
            QrUtil::Coef => {
                let mut o = Qrsl {
                    qty: Some(&mut y[j * n..(j + 1) * n]),
                    b: Some(&mut out[j * k..(j + 1) * k]),
                    ..Default::default()
                };
                info = dqrsl(x, n, n, k, qraux, &ycol, &mut o, 100);
            }
            QrUtil::Rsd => {
                let mut o = Qrsl {
                    qty: Some(&mut y[j * n..(j + 1) * n]),
                    rsd: Some(&mut out[j * n..(j + 1) * n]),
                    ..Default::default()
                };
                info = dqrsl(x, n, n, k, qraux, &ycol, &mut o, 10);
            }
            QrUtil::Xb => {
                let mut o = Qrsl {
                    qty: Some(&mut y[j * n..(j + 1) * n]),
                    xb: Some(&mut out[j * n..(j + 1) * n]),
                    ..Default::default()
                };
                info = dqrsl(x, n, n, k, qraux, &ycol, &mut o, 1);
            }
        }
    }
    info
}

// ---- dqrdc, dpofa, dtrsl, dpbfa, dpbsl, dsvdc -------------------------------

/// `dqrdc` (`appl/dqrdc.f`).
///
/// All dimensions (`ldx`, `n`, `p`) use `usize`; Fortran ABI shims clamp
/// signed `c_int` values once at the boundary so negative sizes never reach
/// this module.
// R: appl/dqrdc.f
#[allow(clippy::too_many_arguments)]
pub fn dqrdc(
    x: &mut [f64],
    ldx: usize,
    n: usize,
    p: usize,
    qraux: &mut [f64],
    jpvt: &mut [i32],
    work: &mut [f64],
    job: i32,
) {
    let nu = n;
    let n = i32::try_from(n).expect("dqrdc: n exceeds i32::MAX");
    let p = i32::try_from(p).expect("dqrdc: p exceeds i32::MAX");
    let idx = |i: i32, j: i32| (i - 1) as usize + (j - 1) as usize * ldx;
    let col = |j: i32| (j - 1) as usize * ldx;
    let mut pl = 1;
    let mut pu = 0;
    if job != 0 {
        for j in 1..=p {
            let ju = (j - 1) as usize;
            let swapj = jpvt[ju] > 0;
            let negj = jpvt[ju] < 0;
            jpvt[ju] = j;
            if negj {
                jpvt[ju] = -j;
            }
            if swapj {
                if j != pl {
                    dswap_cols(x, nu, col(pl), col(j));
                }
                let plu = (pl - 1) as usize;
                jpvt[ju] = jpvt[plu];
                jpvt[plu] = j;
                pl += 1;
            }
        }
        pu = p;
        for jj in 1..=p {
            let j = p - jj + 1;
            let ju = (j - 1) as usize;
            if jpvt[ju] < 0 {
                jpvt[ju] = -jpvt[ju];
                if j != pu {
                    dswap_cols(x, nu, col(pu), col(j));
                    let puu = (pu - 1) as usize;
                    jpvt.swap(puu, ju);
                }
                pu -= 1;
            }
        }
    }
    if pu >= pl {
        for j in pl..=pu {
            let ju = (j - 1) as usize;
            qraux[ju] = dnrm2(nu, &x[col(j)..]);
            work[ju] = qraux[ju];
        }
    }
    let lup = n.min(p);
    for l in 1..=lup {
        let lu = (l - 1) as usize;
        if !(l < pl || l >= pu) {
            let mut maxnrm = 0.0;
            let mut maxj = l;
            for j in l..=pu {
                let ju = (j - 1) as usize;
                if qraux[ju] > maxnrm {
                    maxnrm = qraux[ju];
                    maxj = j;
                }
            }
            if maxj != l {
                let mju = (maxj - 1) as usize;
                dswap_cols(x, nu, col(l), col(maxj));
                qraux[mju] = qraux[lu];
                work[mju] = work[lu];
                jpvt.swap(mju, lu);
            }
        }
        qraux[lu] = 0.0;
        if l == n {
            continue;
        }
        let m = (n - l + 1).max(0) as usize;
        let ll_off = idx(l, l);
        let mut nrmxl = dnrm2(m, &x[ll_off..]);
        if nrmxl == 0.0 {
            continue;
        }
        if x[ll_off] != 0.0 {
            nrmxl = if x[ll_off] >= 0.0 { nrmxl.abs() } else { -nrmxl.abs() };
        }
        dscal(m, 1.0 / nrmxl, &mut x[ll_off..]);
        x[ll_off] += 1.0;
        let lp1 = l + 1;
        if p >= lp1 {
            for j in lp1..=p {
                let ju = (j - 1) as usize;
                let lj_off = idx(l, j);
                let t = -ddot(m, &x[ll_off..], &x[lj_off..]) / x[ll_off];
                daxpy_in(x, m, t, ll_off, lj_off);
                if j < pl || j > pu || qraux[ju] == 0.0 {
                    continue;
                }
                let r = x[lj_off].abs() / qraux[ju];
                let mut tt = (1.0 - r * r).max(0.0);
                let t = tt;
                let r2 = qraux[ju] / work[ju];
                tt = 1.0 + 0.05 * tt * (r2 * r2);
                if tt != 1.0 {
                    qraux[ju] *= t.sqrt();
                } else {
                    qraux[ju] = dnrm2((n - l).max(0) as usize, &x[idx(l + 1, j)..]);
                    work[ju] = qraux[ju];
                }
            }
        }
        qraux[lu] = x[ll_off];
        x[ll_off] = -nrmxl;
    }
}

/// `dpofa` (`appl/dpofa.f`): Cholesky factorization of a symmetric positive
/// definite matrix. Returns `info` (`0` on success, or failing column `1..=n`).
// R: appl/dpofa.f
pub fn dpofa(a: &mut [f64], lda: usize, n: usize) -> i32 {
    let n = i32::try_from(n).expect("dpofa: n exceeds i32::MAX");
    let at = |i: i32, j: i32| (i - 1) as usize + (j - 1) as usize * lda;
    let eps = 1e-14;
    for j in 1..=n {
        let mut s = 0.0;
        let jm1 = j - 1;
        for k in 1..=jm1 {
            let km1 = (k - 1).max(0) as usize;
            let dot = ddot(km1, &a[at(1, k)..], &a[at(1, j)..]);
            let mut t = a[at(k, j)] - dot;
            t /= a[at(k, k)];
            a[at(k, j)] = t;
            s += t * t;
        }
        let jj = at(j, j);
        s = a[jj] - s;
        if s <= eps * a[jj].abs() {
            return j;
        }
        a[jj] = s.sqrt();
    }
    0
}

/// `dtrsl` (`appl/dtrsl.f`): solve triangular system `T x = b` or `T' x = b`.
/// Returns `info` (`0` on success, or index `1..=n` of zero diagonal).
// R: appl/dtrsl.f
pub fn dtrsl(t: &[f64], ldt: usize, n: usize, b: &mut [f64], job: i32) -> i32 {
    let n = i32::try_from(n).expect("dtrsl: n exceeds i32::MAX");
    let tt = |i: i32, j: i32| (i - 1) as usize + (j - 1) as usize * ldt;
    for i in 1..=n {
        if t[tt(i, i)] == 0.0 {
            return i;
        }
    }
    if n <= 0 {
        return 0;
    }
    let mut kase = 1;
    if job % 10 != 0 {
        kase = 2;
    }
    if (job % 100) / 10 != 0 {
        kase += 2;
    }
    match kase {
        1 => {
            b[0] /= t[tt(1, 1)];
            for j in 2..=n {
                let ju = (j - 1) as usize;
                let temp = -b[ju - 1];
                daxpy((n - j + 1) as usize, temp, &t[tt(j, j - 1)..], &mut b[ju..]);
                b[ju] /= t[tt(j, j)];
            }
        }
        2 => {
            let nu = (n - 1) as usize;
            b[nu] /= t[tt(n, n)];
            for jj in 2..=n {
                let j = n - jj + 1;
                let ju = (j - 1) as usize;
                let temp = -b[ju + 1];
                daxpy(j as usize, temp, &t[tt(1, j + 1)..], b);
                b[ju] /= t[tt(j, j)];
            }
        }
        3 => {
            let nu = (n - 1) as usize;
            b[nu] /= t[tt(n, n)];
            for jj in 2..=n {
                let j = n - jj + 1;
                let ju = (j - 1) as usize;
                b[ju] -= ddot((jj - 1) as usize, &t[tt(j + 1, j)..], &b[ju + 1..]);
                b[ju] /= t[tt(j, j)];
            }
        }
        _ => {
            b[0] /= t[tt(1, 1)];
            for j in 2..=n {
                let ju = (j - 1) as usize;
                b[ju] -= ddot((j - 1) as usize, &t[tt(1, j)..], b);
                b[ju] /= t[tt(j, j)];
            }
        }
    }
    0
}

/// `dpbfa` (`appl/dpbfa.f`): Cholesky factorization of a banded SPD matrix.
// R: appl/dpbfa.f
pub fn dpbfa(abd: &mut [f64], lda: usize, n: usize, m: usize) -> i32 {
    let n = i32::try_from(n).expect("dpbfa: n exceeds i32::MAX");
    let m = i32::try_from(m).expect("dpbfa: m exceeds i32::MAX");
    let a = |i: i32, j: i32| (i - 1) as usize + (j - 1) as usize * lda;
    for j in 1..=n {
        let mut s = 0.0;
        let mut ik = m + 1;
        let jk0 = (j - m).max(1);
        let mu = (m + 2 - j).max(1);
        for (k, jk) in (mu..=m).zip(jk0..) {
            let len = (k - mu).max(0) as usize;
            let dot = ddot(len, &abd[a(ik, jk)..], &abd[a(mu, j)..]);
            let mut t = abd[a(k, j)] - dot;
            t /= abd[a(m + 1, jk)];
            abd[a(k, j)] = t;
            s += t * t;
            ik -= 1;
        }
        let diag = a(m + 1, j);
        s = abd[diag] - s;
        if s <= 0.0 {
            return j;
        }
        abd[diag] = s.sqrt();
    }
    0
}

/// `dpbsl` (`appl/dpbsl.f`): solve banded SPD system factored by `dpbfa`.
// R: appl/dpbsl.f
pub fn dpbsl(abd: &[f64], lda: usize, n: usize, m: usize, b: &mut [f64]) {
    let n = i32::try_from(n).expect("dpbsl: n exceeds i32::MAX");
    let m = i32::try_from(m).expect("dpbsl: m exceeds i32::MAX");
    let a = |i: i32, j: i32| (i - 1) as usize + (j - 1) as usize * lda;
    for k in 1..=n {
        let lm = (k - 1).min(m);
        let la = m + 1 - lm;
        let lb = (k - lm - 1) as usize;
        let t = ddot(lm.max(0) as usize, &abd[a(la, k)..], &b[lb..]);
        let ku = (k - 1) as usize;
        b[ku] = (b[ku] - t) / abd[a(m + 1, k)];
    }
    for kb in 1..=n {
        let k = n + 1 - kb;
        let lm = (k - 1).min(m);
        let la = m + 1 - lm;
        let lb = (k - lm - 1) as usize;
        let ku = (k - 1) as usize;
        b[ku] /= abd[a(m + 1, k)];
        let t = -b[ku];
        daxpy(lm.max(0) as usize, t, &abd[a(la, k)..], &mut b[lb..]);
    }
}

fn drotg(a: &mut f64, b: &mut f64, c: &mut f64, s: &mut f64) {
    let safmin = f64::MIN_POSITIVE;
    let safmax = 1.0 / safmin;
    let anorm = a.abs();
    let bnorm = b.abs();
    if bnorm == 0.0 {
        *c = 1.0;
        *s = 0.0;
        *b = 0.0;
    } else if anorm == 0.0 {
        *c = 0.0;
        *s = 1.0;
        *a = *b;
        *b = 1.0;
    } else {
        let scl = safmax.min(safmin.max(anorm).max(bnorm));
        let sigma = if anorm > bnorm { 1f64.copysign(*a) } else { 1f64.copysign(*b) };
        let (as_, bs) = (*a / scl, *b / scl);
        let r = sigma * (scl * (as_ * as_ + bs * bs).sqrt());
        *c = *a / r;
        *s = *b / r;
        let z = if anorm > bnorm {
            *s
        } else if *c != 0.0 {
            1.0 / *c
        } else {
            1.0
        };
        *a = r;
        *b = z;
    }
}

/// `dsvdc` (`appl/dsvdc.f`): singular value decomposition.
// R: appl/dsvdc.f
#[allow(clippy::too_many_arguments)]
pub fn dsvdc(
    x: &mut [f64],
    ldx: usize,
    n: usize,
    p: usize,
    s: &mut [f64],
    e: &mut [f64],
    u: &mut [f64],
    ldu: usize,
    v: &mut [f64],
    ldv: usize,
    work: &mut [f64],
    job: i32,
) -> i32 {
    if n == 0 || p == 0 {
        return 0;
    }
    let n = i32::try_from(n).expect("dsvdc: n exceeds i32::MAX");
    let p = i32::try_from(p).expect("dsvdc: p exceeds i32::MAX");
    let xa = |i: i32, j: i32| (i - 1) as usize + (j - 1) as usize * ldx;
    let ua = |i: i32, j: i32| (i - 1) as usize + (j - 1) as usize * ldu;
    let va = |i: i32, j: i32| (i - 1) as usize + (j - 1) as usize * ldv;
    let idx1 = |i: i32| (i - 1) as usize;
    let sign = |a: f64, b: f64| if b >= 0.0 { a.abs() } else { -a.abs() };
    let nu = n.max(0) as usize;
    let pu = p.max(0) as usize;
    let maxit = 30;
    let jobu = (job % 100) / 10;
    let ncu = if jobu > 1 { n.min(p) } else { n };
    let wantu = jobu != 0;
    let wantv = job % 10 != 0;
    let nct = (n - 1).min(p);
    let nrt = 0.max((p - 2).min(n));
    let lu = nct.max(nrt);
    for l in 1..=lu {
        let lp1 = l + 1;
        let l1 = idx1(l);
        if l <= nct {
            let m1 = (n - l + 1).max(0) as usize;
            let ll = xa(l, l);
            s[l1] = dnrm2(m1, &x[ll..]);
            if s[l1] != 0.0 {
                if x[ll] != 0.0 {
                    s[l1] = sign(s[l1], x[ll]);
                }
                dscal(m1, 1.0 / s[l1], &mut x[ll..]);
                x[ll] += 1.0;
            }
            s[l1] = -s[l1];
        }
        for j in lp1..=p {
            let lj = xa(l, j);
            if l <= nct && s[l1] != 0.0 {
                let m1 = (n - l + 1).max(0) as usize;
                let ll = xa(l, l);
                let t = -ddot(m1, &x[ll..], &x[lj..]) / x[ll];
                daxpy_in(x, m1, t, ll, lj);
            }
            e[idx1(j)] = x[lj];
        }
        if wantu && l <= nct {
            for i in l..=n {
                u[ua(i, l)] = x[xa(i, l)];
            }
        }
        if l <= nrt {
            let m1 = (p - l).max(0) as usize;
            let lp1_u = idx1(lp1);
            e[l1] = dnrm2(m1, &e[lp1_u..]);
            if e[l1] != 0.0 {
                if e[lp1_u] != 0.0 {
                    e[l1] = sign(e[l1], e[lp1_u]);
                }
                dscal(m1, 1.0 / e[l1], &mut e[lp1_u..]);
                e[lp1_u] += 1.0;
            }
            e[l1] = -e[l1];
            if !(lp1 > n || e[l1] == 0.0) {
                for i in lp1..=n {
                    work[idx1(i)] = 0.0;
                }
                let m2 = (n - l).max(0) as usize;
                for j in lp1..=p {
                    daxpy(m2, e[idx1(j)], &x[xa(lp1, j)..], &mut work[lp1_u..]);
                }
                for j in lp1..=p {
                    let t = -e[idx1(j)] / e[lp1_u];
                    daxpy(m2, t, &work[lp1_u..], &mut x[xa(lp1, j)..]);
                }
            }
            if wantv {
                for i in lp1..=p {
                    v[va(i, l)] = e[idx1(i)];
                }
            }
        }
    }
    let mut m = p.min(n + 1);
    let nctp1 = nct + 1;
    let nrtp1 = nrt + 1;
    if nct < p {
        s[idx1(nctp1)] = x[xa(nctp1, nctp1)];
    }
    if n < m {
        s[idx1(m)] = 0.0;
    }
    if nrtp1 < m {
        e[idx1(nrtp1)] = x[xa(nrtp1, m)];
    }
    e[idx1(m)] = 0.0;
    if wantu {
        for j in nctp1..=ncu {
            for i in 1..=n {
                u[ua(i, j)] = 0.0;
            }
            u[ua(j, j)] = 1.0;
        }
        for ll in 1..=nct {
            let l = nct - ll + 1;
            if s[idx1(l)] != 0.0 {
                let lp1 = l + 1;
                let m1 = (n - l + 1).max(0) as usize;
                let u_ll = ua(l, l);
                for j in lp1..=ncu {
                    let u_lj = ua(l, j);
                    let t = -ddot(m1, &u[u_ll..], &u[u_lj..]) / u[u_ll];
                    daxpy_in(u, m1, t, u_ll, u_lj);
                }
                dscal(m1, -1.0, &mut u[u_ll..]);
                u[u_ll] += 1.0;
                for i in 1..l {
                    u[ua(i, l)] = 0.0;
                }
            } else {
                for i in 1..=n {
                    u[ua(i, l)] = 0.0;
                }
                u[ua(l, l)] = 1.0;
            }
        }
    }
    if wantv {
        for ll in 1..=p {
            let l = p - ll + 1;
            let lp1 = l + 1;
            if l <= nrt && e[idx1(l)] != 0.0 {
                let m1 = (p - l).max(0) as usize;
                let v_l = va(lp1, l);
                for j in lp1..=p {
                    let v_j = va(lp1, j);
                    let t = -ddot(m1, &v[v_l..], &v[v_j..]) / v[v_l];
                    daxpy_in(v, m1, t, v_l, v_j);
                }
            }
            for i in 1..=p {
                v[va(i, l)] = 0.0;
            }
            v[va(l, l)] = 1.0;
        }
    }
    let mm = m;
    let mut iter = 0;
    loop {
        if m == 0 {
            return 0;
        }
        if iter >= maxit {
            return m;
        }
        let mut l = 0;
        for ll in 1..=m {
            l = m - ll;
            if l == 0 {
                break;
            }
            let test = s[idx1(l)].abs() + s[idx1(l + 1)].abs();
            let ztest = test + e[idx1(l)].abs();
            let acc = (test - ztest).abs() / (1.0e-100 + test);
            if !(acc > 1.0e-15) {
                e[idx1(l)] = 0.0;
                break;
            }
        }
        let kase;
        if l == m - 1 {
            kase = 4;
        } else {
            let lp1 = l + 1;
            let mp1 = m + 1;
            let mut ls = l;
            for lls in lp1..=mp1 {
                ls = m - lls + lp1;
                if ls == l {
                    break;
                }
                let mut test = 0.0;
                if ls != m {
                    test += e[idx1(ls)].abs();
                }
                if ls != l + 1 {
                    test += e[idx1(ls - 1)].abs();
                }
                let ztest = test + s[idx1(ls)].abs();
                let acc = (test - ztest).abs() / (1.0e-100 + test);
                if !(acc > 1.0e-15) {
                    s[idx1(ls)] = 0.0;
                    break;
                }
            }
            if ls == l {
                kase = 3;
            } else if ls == m {
                kase = 1;
            } else {
                kase = 2;
                l = ls;
            }
        }
        l += 1;
        let (mut cs, mut sn) = (0.0, 0.0);
        match kase {
            1 => {
                let mm1 = m - 1;
                let mut f = e[idx1(m - 1)];
                e[idx1(m - 1)] = 0.0;
                for kk in l..=mm1 {
                    let k = mm1 - kk + l;
                    let mut t1 = s[idx1(k)];
                    drotg(&mut t1, &mut f, &mut cs, &mut sn);
                    s[idx1(k)] = t1;
                    if k != l {
                        f = -sn * e[idx1(k - 1)];
                        e[idx1(k - 1)] *= cs;
                    }
                    if wantv {
                        drot_in(v, pu, va(1, k), va(1, m), cs, sn);
                    }
                }
            }
            2 => {
                let mut f = e[idx1(l - 1)];
                e[idx1(l - 1)] = 0.0;
                for k in l..=m {
                    let mut t1 = s[idx1(k)];
                    drotg(&mut t1, &mut f, &mut cs, &mut sn);
                    s[idx1(k)] = t1;
                    f = -sn * e[idx1(k)];
                    e[idx1(k)] *= cs;
                    if wantu {
                        drot_in(u, nu, ua(1, k), ua(1, l - 1), cs, sn);
                    }
                }
            }
            3 => {
                let scale = s[idx1(m)]
                    .abs()
                    .max(s[idx1(m - 1)].abs())
                    .max(e[idx1(m - 1)].abs())
                    .max(s[idx1(l)].abs())
                    .max(e[idx1(l)].abs());
                let sm = s[idx1(m)] / scale;
                let smm1 = s[idx1(m - 1)] / scale;
                let emm1 = e[idx1(m - 1)] / scale;
                let sl = s[idx1(l)] / scale;
                let el = e[idx1(l)] / scale;
                let b = ((smm1 + sm) * (smm1 - sm) + emm1 * emm1) / 2.0;
                let c = (sm * emm1) * (sm * emm1);
                let mut shift = 0.0;
                if !(b == 0.0 && c == 0.0) {
                    shift = (b * b + c).sqrt();
                    if b < 0.0 {
                        shift = -shift;
                    }
                    shift = c / (b + shift);
                }
                let mut f = (sl + sm) * (sl - sm) + shift;
                let mut g = sl * el;
                let mm1 = m - 1;
                for k in l..=mm1 {
                    drotg(&mut f, &mut g, &mut cs, &mut sn);
                    if k != l {
                        e[idx1(k - 1)] = f;
                    }
                    f = cs * s[idx1(k)] + sn * e[idx1(k)];
                    e[idx1(k)] = cs * e[idx1(k)] - sn * s[idx1(k)];
                    g = sn * s[idx1(k + 1)];
                    s[idx1(k + 1)] *= cs;
                    if wantv {
                        drot_in(v, pu, va(1, k), va(1, k + 1), cs, sn);
                    }
                    drotg(&mut f, &mut g, &mut cs, &mut sn);
                    s[idx1(k)] = f;
                    f = cs * e[idx1(k)] + sn * s[idx1(k + 1)];
                    s[idx1(k + 1)] = -sn * e[idx1(k)] + cs * s[idx1(k + 1)];
                    g = sn * e[idx1(k + 1)];
                    e[idx1(k + 1)] *= cs;
                    if wantu && k < n {
                        drot_in(u, nu, ua(1, k), ua(1, k + 1), cs, sn);
                    }
                }
                e[idx1(m - 1)] = f;
                iter += 1;
            }
            _ => {
                if !(s[idx1(l)] >= 0.0) {
                    s[idx1(l)] = -s[idx1(l)];
                    if wantv {
                        dscal(pu, -1.0, &mut v[va(1, l)..]);
                    }
                }
                while l != mm && !(s[idx1(l)] >= s[idx1(l + 1)]) {
                    s.swap(idx1(l), idx1(l + 1));
                    if wantv && l < p {
                        dswap_cols(v, pu, va(1, l), va(1, l + 1));
                    }
                    if wantu && l < n {
                        dswap_cols(u, nu, ua(1, l), ua(1, l + 1));
                    }
                    l += 1;
                }
                iter = 0;
                m -= 1;
            }
        }
    }
}

// ---- d1mach & findInterval2 -------------------------------------------------

/// `Rf_d1mach(i)` (`nmath/d1mach.c`).
// R: nmath/d1mach.c:Rf_d1mach
#[inline]
pub fn d1mach(i: i32) -> f64 {
    match i {
        1 => f64::MIN_POSITIVE,
        2 => f64::MAX,
        3 => 0.5 * f64::EPSILON,
        4 => f64::EPSILON,
        5 => std::f64::consts::LOG10_2,
        _ => 0.0,
    }
}

/// `findInterval2` (`appl/interv.c`).
// R: appl/interv.c:findInterval2
#[allow(clippy::too_many_arguments)]
pub fn find_interval2(
    xt: &[f64],
    x: f64,
    rightmost_closed: bool,
    all_inside: bool,
    left_open: bool,
    mut ilo: i32,
) -> (i32, i32) {
    let n = xt.len() as i32;
    let (rc, ai, lo) = (rightmost_closed, all_inside, left_open);
    let xt1 = |i: i32| xt[(i - 1) as usize];
    let grtr = |v: f64| x > v || (!lo && x >= v);
    let smlr = |v: f64| x < v || (lo && x <= v);
    let left_boundary = || -> (i32, i32) { (if ai || (rc && x == xt1(1)) { 1 } else { 0 }, -1) };
    let right_boundary = || -> (i32, i32) { (if ai || (rc && x == xt1(n)) { n - 1 } else { n }, 1) };
    if n == 0 {
        return (0, 0);
    }
    if ilo <= 0 {
        if smlr(xt1(1)) {
            return left_boundary();
        }
        ilo = 1;
    }
    let mut ihi = ilo + 1;
    if ihi >= n {
        if grtr(xt1(n)) {
            return right_boundary();
        }
        if n <= 1 {
            return left_boundary();
        }
        ilo = n - 1;
        ihi = n;
    }
    'search: {
        if smlr(xt1(ihi)) {
            if grtr(xt1(ilo)) {
                return (ilo, 0);
            }
            let mut istep = 1;
            loop {
                ihi = ilo;
                ilo = ihi - istep;
                if ilo <= 1 {
                    break;
                }
                if (!lo && x >= xt1(ilo)) || (lo && x > xt1(ilo)) {
                    break 'search;
                }
                istep *= 2;
            }
            ilo = 1;
            if smlr(xt1(1)) {
                return left_boundary();
            }
        } else {
            let mut istep = 1;
            loop {
                ilo = ihi;
                ihi = ilo + istep;
                if ihi >= n {
                    break;
                }
                if (!lo && x < xt1(ihi)) || (lo && x <= xt1(ihi)) {
                    break 'search;
                }
                istep *= 2;
            }
            if grtr(xt1(n)) {
                return right_boundary();
            }
            ihi = n;
        }
    }
    loop {
        let middle = (ilo + ihi) / 2;
        if middle == ilo {
            return (ilo, 0);
        }
        let go_right = if lo { x > xt1(middle) } else { x >= xt1(middle) };
        if go_right {
            ilo = middle;
        } else {
            ihi = middle;
        }
    }
}
