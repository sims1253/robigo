//! Pure-Rust port of GNU R 4.6.2's LINPACK routines (`src/appl/*.f`),
//! `d1mach` (`src/nmath/d1mach.c`), `interv` (`src/appl/interv.c`), and
//! Fortran printing/interrupt/error helpers (`src/main/xxxpr.f`, `src/main/util.c`).

use crate::entry;
use robigo_rtcore::{Cx, RResult};
use std::ffi::{c_char, c_int};

unsafe fn sl<'a>(p: *const f64, n: usize) -> &'a [f64] {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    if n == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p, n) } }
}

unsafe fn sl_mut<'a>(p: *mut f64, n: usize) -> &'a mut [f64] {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    if n == 0 { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(p, n) } }
}

fn us(n: c_int) -> usize {
    n.max(0) as usize
}

// ---- Reference BLAS level-1 helpers (private; packages link their own BLAS) -

// BLAS: ddot.f (unit strides, unrolled by 5)
fn ddot(n: usize, dx: &[f64], dy: &[f64]) -> f64 {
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
fn daxpy(n: usize, da: f64, dx: &[f64], dy: &mut [f64]) {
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
fn dscal(n: usize, da: f64, dx: &mut [f64]) {
    for v in dx.iter_mut().take(n) {
        *v *= da;
    }
}

// BLAS: dnrm2.f90 (Blue's scaling, unit stride)
fn dnrm2(n: usize, x: &[f64]) -> f64 {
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

unsafe fn ddot_ptr(n: c_int, dx: *const f64, dy: *const f64) -> f64 {
    let n = us(n);
    if n == 0 {
        return 0.0;
    }
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe { ddot(n, sl(dx, n), sl(dy, n)) }
}

unsafe fn daxpy_ptr(n: c_int, da: f64, dx: *const f64, dy: *mut f64) {
    let n = us(n);
    if n == 0 || da == 0.0 {
        return;
    }
    // Copy dx to avoid aliasing issues if dx and dy overlap.
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    let x = unsafe { sl(dx, n) }.to_vec();
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe { daxpy(n, da, &x, sl_mut(dy, n)) };
}

unsafe fn dscal_ptr(n: c_int, da: f64, dx: *mut f64) {
    let n = us(n);
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe { dscal(n, da, sl_mut(dx, n)) };
}

unsafe fn dnrm2_ptr(n: c_int, x: *const f64) -> f64 {
    let n = us(n);
    if n == 0 {
        return 0.0;
    }
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe { dnrm2(n, sl(x, n)) }
}

unsafe fn dswap_ptr(n: usize, x: *mut f64, y: *mut f64) {
    for i in 0..n {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        unsafe { std::ptr::swap(x.add(i), y.add(i)) };
    }
}

fn fsign(a: f64, b: f64) -> f64 {
    if b.is_sign_negative() { -a.abs() } else { a.abs() }
}

// ---- Core QR routines (dqrdc2, dqrsl, dqrls, dqrutl) -----------------------

// R: appl/dqrdc2.f
#[allow(clippy::too_many_arguments)]
fn dqrdc2_impl(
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
struct Qrsl<'a> {
    qy: Option<&'a mut [f64]>,
    qty: Option<&'a mut [f64]>,
    b: Option<&'a mut [f64]>,
    rsd: Option<&'a mut [f64]>,
    xb: Option<&'a mut [f64]>,
}

// R: appl/dqrsl.f
#[allow(clippy::too_many_arguments)]
fn dqrsl_impl(x: &mut [f64], ldx: usize, n: usize, k: usize, qraux: &[f64], y: &[f64], o: &mut Qrsl, job: i32) -> i32 {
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
fn dqrls_impl(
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
    let k = dqrdc2_impl(x, n, n, p, tol, qraux, jpvt, work);
    if k > 0 {
        for jj in 0..ny {
            let yc = &y[jj * n..(jj + 1) * n];
            let mut o = Qrsl {
                qty: Some(&mut qty[jj * n..(jj + 1) * n]),
                b: Some(&mut b[jj * p..(jj + 1) * p]),
                rsd: Some(&mut rsd[jj * n..(jj + 1) * n]),
                ..Default::default()
            };
            dqrsl_impl(x, n, n, k, qraux, yc, &mut o, 1110);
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

enum QrUtil {
    Qty,
    Qy,
    Coef,
    Rsd,
    Xb,
}

#[allow(clippy::too_many_arguments)]
fn dqrutl_impl(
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
                info = dqrsl_impl(x, n, n, k, qraux, &ycol, &mut o, 1000);
            }
            QrUtil::Qy => {
                let mut o = Qrsl { qy: Some(&mut out[j * n..(j + 1) * n]), ..Default::default() };
                info = dqrsl_impl(x, n, n, k, qraux, &ycol, &mut o, 10000);
            }
            QrUtil::Coef => {
                let mut o = Qrsl {
                    qty: Some(&mut y[j * n..(j + 1) * n]),
                    b: Some(&mut out[j * k..(j + 1) * k]),
                    ..Default::default()
                };
                info = dqrsl_impl(x, n, n, k, qraux, &ycol, &mut o, 100);
            }
            QrUtil::Rsd => {
                let mut o = Qrsl {
                    qty: Some(&mut y[j * n..(j + 1) * n]),
                    rsd: Some(&mut out[j * n..(j + 1) * n]),
                    ..Default::default()
                };
                info = dqrsl_impl(x, n, n, k, qraux, &ycol, &mut o, 10);
            }
            QrUtil::Xb => {
                let mut o = Qrsl {
                    qty: Some(&mut y[j * n..(j + 1) * n]),
                    xb: Some(&mut out[j * n..(j + 1) * n]),
                    ..Default::default()
                };
                info = dqrsl_impl(x, n, n, k, qraux, &ycol, &mut o, 1);
            }
        }
    }
    info
}

// ---- Exported LINPACK routines (Fortran ABI, pure leaves) -------------------

/// `dqrdc2_` (`appl/dqrdc2.f`).
// R: appl/dqrdc2.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dqrdc2_(
    x: *mut f64,
    ldx: *const c_int,
    n: *const c_int,
    p: *const c_int,
    tol: *const f64,
    k: *mut c_int,
    qraux: *mut f64,
    jpvt: *mut c_int,
    work: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (ldx, n, p) = (us(*ldx), us(*n), us(*p));
        let x = sl_mut(x, ldx * p);
        let jp = if p == 0 { &mut [][..] } else { std::slice::from_raw_parts_mut(jpvt, p) };
        *k = dqrdc2_impl(x, ldx, n, p, *tol, sl_mut(qraux, p), jp, sl_mut(work, 2 * p)) as c_int;
    }
}

/// `dqrsl_` (`appl/dqrsl.f`).
// R: appl/dqrsl.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dqrsl_(
    x: *mut f64,
    ldx: *const c_int,
    n: *const c_int,
    k: *const c_int,
    qraux: *const f64,
    y: *const f64,
    qy: *mut f64,
    qty: *mut f64,
    b: *mut f64,
    rsd: *mut f64,
    xb: *mut f64,
    job: *const c_int,
    info: *mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    // Outputs may alias each other in Fortran `dqrsl.f` (e.g., `qty` with `b`/`rsd`/`xb`), so compute
    // into disjoint temporary buffers and write back in `dqrsl.f` order (`qy`, `qty`, `b`, `rsd`, `xb`).
    unsafe {
        let (ldx, n, k, job) = (us(*ldx), us(*n), us(*k), *job);
        let yv = sl(y, n).to_vec();
        let x = sl_mut(x, ldx * k);
        let q = sl(qraux, k);
        let cqy = job / 10000 != 0;
        let cqty = job % 10000 != 0;
        let cb = (job % 1000) / 100 != 0;
        let cr = (job % 100) / 10 != 0;
        let cxb = job % 10 != 0;
        let mut qy_buf = if cqy { vec![0.0; n] } else { Vec::new() };
        let mut qty_buf = if cqty { vec![0.0; n] } else { Vec::new() };
        let mut b_buf = if cb { vec![0.0; k] } else { Vec::new() };
        let mut rsd_buf = if cr { vec![0.0; n] } else { Vec::new() };
        let mut xb_buf = if cxb { vec![0.0; n] } else { Vec::new() };
        let mut o = Qrsl::default();
        if cqy {
            o.qy = Some(&mut qy_buf);
        }
        if cqty {
            o.qty = Some(&mut qty_buf);
        }
        if cb {
            o.b = Some(&mut b_buf);
        }
        if cr {
            o.rsd = Some(&mut rsd_buf);
        }
        if cxb {
            o.xb = Some(&mut xb_buf);
        }
        let ret = dqrsl_impl(x, ldx, n, k, q, &yv, &mut o, job);
        if cqy && n > 0 {
            std::ptr::copy_nonoverlapping(qy_buf.as_ptr(), qy, n);
        }
        if cqty && n > 0 {
            std::ptr::copy_nonoverlapping(qty_buf.as_ptr(), qty, n);
        }
        if cb && k > 0 {
            // R: appl/dqrsl.f — back-substitution runs j = k down to 1 and breaks
            // with info = j when x[j,j] == 0, leaving b[0..j] untouched.
            let start = if ret > 0 { (ret as usize).min(k) } else { 0 };
            if start < k {
                std::ptr::copy_nonoverlapping(b_buf.as_ptr().add(start), b.add(start), k - start);
            }
        }
        if cr && n > 0 {
            std::ptr::copy_nonoverlapping(rsd_buf.as_ptr(), rsd, n);
        }
        if cxb && n > 0 {
            std::ptr::copy_nonoverlapping(xb_buf.as_ptr(), xb, n);
        }
        *info = ret;
    }
}

/// `dqrls_` (`appl/dqrls.f`).
// R: appl/dqrls.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dqrls_(
    x: *mut f64,
    n: *const c_int,
    p: *const c_int,
    y: *const f64,
    ny: *const c_int,
    tol: *const f64,
    b: *mut f64,
    rsd: *mut f64,
    qty: *mut f64,
    k: *mut c_int,
    jpvt: *mut c_int,
    qraux: *mut f64,
    work: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (n, p, ny) = (us(*n), us(*p), us(*ny));
        let yv = sl(y, n * ny).to_vec();
        let jp = if p == 0 { &mut [][..] } else { std::slice::from_raw_parts_mut(jpvt, p) };
        *k = dqrls_impl(
            sl_mut(x, n * p),
            n,
            p,
            &yv,
            ny,
            *tol,
            sl_mut(b, p * ny),
            sl_mut(rsd, n * ny),
            sl_mut(qty, n * ny),
            jp,
            sl_mut(qraux, p),
            sl_mut(work, 2 * p),
        ) as c_int;
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn qrutl_c(
    what: QrUtil,
    x: *mut f64,
    n: *const c_int,
    k: *const c_int,
    qraux: *const f64,
    y: *mut f64,
    ny: *const c_int,
    out: *mut f64,
    outlen: usize,
) -> c_int {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (n, k, ny) = (us(*n), us(*k), us(*ny));
        let mut ycopy = sl(y, n * ny).to_vec();
        let mut o = vec![0.0; outlen];
        let info = dqrutl_impl(what, sl_mut(x, n * k), n, k, sl(qraux, k), &mut ycopy, ny, &mut o);
        sl_mut(y, n * ny).copy_from_slice(&ycopy);
        sl_mut(out, outlen).copy_from_slice(&o);
        info
    }
}

/// `dqrcf_` (`appl/dqrutl.f`).
// R: appl/dqrutl.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dqrcf_(
    x: *mut f64,
    n: *const c_int,
    k: *const c_int,
    qraux: *const f64,
    y: *mut f64,
    ny: *const c_int,
    b: *mut f64,
    info: *mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        *info = qrutl_c(QrUtil::Coef, x, n, k, qraux, y, ny, b, us(*k) * us(*ny));
    }
}

/// `dqrqty_` (`appl/dqrutl.f`).
// R: appl/dqrutl.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dqrqty_(
    x: *mut f64,
    n: *const c_int,
    k: *const c_int,
    qraux: *const f64,
    y: *mut f64,
    ny: *const c_int,
    qty: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        qrutl_c(QrUtil::Qty, x, n, k, qraux, y, ny, qty, us(*n) * us(*ny));
    }
}

/// `dqrqy_` (`appl/dqrutl.f`).
// R: appl/dqrutl.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dqrqy_(
    x: *mut f64,
    n: *const c_int,
    k: *const c_int,
    qraux: *const f64,
    y: *mut f64,
    ny: *const c_int,
    qy: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        qrutl_c(QrUtil::Qy, x, n, k, qraux, y, ny, qy, us(*n) * us(*ny));
    }
}

/// `dqrrsd_` (`appl/dqrutl.f`).
// R: appl/dqrutl.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dqrrsd_(
    x: *mut f64,
    n: *const c_int,
    k: *const c_int,
    qraux: *const f64,
    y: *mut f64,
    ny: *const c_int,
    rsd: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        qrutl_c(QrUtil::Rsd, x, n, k, qraux, y, ny, rsd, us(*n) * us(*ny));
    }
}

/// `dqrxb_` (`appl/dqrutl.f`).
// R: appl/dqrutl.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dqrxb_(
    x: *mut f64,
    n: *const c_int,
    k: *const c_int,
    qraux: *const f64,
    y: *mut f64,
    ny: *const c_int,
    xb: *mut f64,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        qrutl_c(QrUtil::Xb, x, n, k, qraux, y, ny, xb, us(*n) * us(*ny));
    }
}

/// `dqrdc_` (`appl/dqrdc.f`).
// R: appl/dqrdc.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dqrdc_(
    x: *mut f64,
    ldx: *const c_int,
    n: *const c_int,
    p: *const c_int,
    qraux: *mut f64,
    jpvt: *mut c_int,
    work: *mut f64,
    job: *const c_int,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (ldx, n, p) = (us(*ldx), *n, *p);
        let xa = |i: c_int, j: c_int| x.add((i - 1) as usize + (j - 1) as usize * ldx);
        let col = |j: c_int| x.add((j - 1) as usize * ldx);
        let q = |j: c_int| qraux.add((j - 1) as usize);
        let w = |j: c_int| work.add((j - 1) as usize);
        let jv = |j: c_int| jpvt.add((j - 1) as usize);
        let mut pl = 1;
        let mut pu = 0;
        if *job != 0 {
            for j in 1..=p {
                let swapj = *jv(j) > 0;
                let negj = *jv(j) < 0;
                *jv(j) = j;
                if negj {
                    *jv(j) = -j;
                }
                if swapj {
                    if j != pl {
                        dswap_ptr(n.max(0) as usize, col(pl), col(j));
                    }
                    *jv(j) = *jv(pl);
                    *jv(pl) = j;
                    pl += 1;
                }
            }
            pu = p;
            for jj in 1..=p {
                let j = p - jj + 1;
                if *jv(j) < 0 {
                    *jv(j) = -*jv(j);
                    if j != pu {
                        dswap_ptr(n.max(0) as usize, col(pu), col(j));
                        let jp = *jv(pu);
                        *jv(pu) = *jv(j);
                        *jv(j) = jp;
                    }
                    pu -= 1;
                }
            }
        }
        if pu >= pl {
            for j in pl..=pu {
                *q(j) = dnrm2_ptr(n, col(j));
                *w(j) = *q(j);
            }
        }
        let lup = n.min(p);
        for l in 1..=lup {
            if !(l < pl || l >= pu) {
                let mut maxnrm = 0.0;
                let mut maxj = l;
                for j in l..=pu {
                    if *q(j) > maxnrm {
                        maxnrm = *q(j);
                        maxj = j;
                    }
                }
                if maxj != l {
                    dswap_ptr(n.max(0) as usize, col(l), col(maxj));
                    *q(maxj) = *q(l);
                    *w(maxj) = *w(l);
                    let jp = *jv(maxj);
                    *jv(maxj) = *jv(l);
                    *jv(l) = jp;
                }
            }
            *q(l) = 0.0;
            if l == n {
                continue;
            }
            let m = n - l + 1;
            let mut nrmxl = dnrm2_ptr(m, xa(l, l));
            if nrmxl == 0.0 {
                continue;
            }
            if *xa(l, l) != 0.0 {
                nrmxl = if *xa(l, l) >= 0.0 { nrmxl.abs() } else { -nrmxl.abs() };
            }
            dscal_ptr(m, 1.0 / nrmxl, xa(l, l));
            *xa(l, l) += 1.0;
            let lp1 = l + 1;
            if p >= lp1 {
                for j in lp1..=p {
                    let t = -ddot_ptr(m, xa(l, l), xa(l, j)) / *xa(l, l);
                    daxpy_ptr(m, t, xa(l, l), xa(l, j));
                    if j < pl || j > pu || *q(j) == 0.0 {
                        continue;
                    }
                    let r = (*xa(l, j)).abs() / *q(j);
                    let mut tt = (1.0 - r * r).max(0.0);
                    let t = tt;
                    let r2 = *q(j) / *w(j);
                    tt = 1.0 + 0.05 * tt * (r2 * r2);
                    if tt != 1.0 {
                        *q(j) *= t.sqrt();
                    } else {
                        *q(j) = dnrm2_ptr(n - l, xa(l + 1, j));
                        *w(j) = *q(j);
                    }
                }
            }
            *q(l) = *xa(l, l);
            *xa(l, l) = -nrmxl;
        }
    }
}

/// `dpofa_` (`appl/dpofa.f`).
// R: appl/dpofa.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dpofa_(a: *mut f64, lda: *const c_int, n: *const c_int, info: *mut c_int) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let lda = us(*lda);
        let at = |i: c_int, j: c_int| a.add((i - 1) as usize + (j - 1) as usize * lda);
        let eps = 1e-14;
        for j in 1..=*n {
            *info = j;
            let mut s = 0.0;
            let jm1 = j - 1;
            for k in 1..=jm1 {
                let km1 = k - 1;
                let mut t = *at(k, j) - ddot_ptr(km1, at(1, k), at(1, j));
                t /= *at(k, k);
                *at(k, j) = t;
                s += t * t;
            }
            s = *at(j, j) - s;
            if s <= eps * (*at(j, j)).abs() {
                return;
            }
            *at(j, j) = s.sqrt();
        }
        *info = 0;
    }
}

/// `dtrsl_` (`appl/dtrsl.f`).
// R: appl/dtrsl.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dtrsl_(
    t: *mut f64,
    ldt: *const c_int,
    n: *const c_int,
    b: *mut f64,
    job: *const c_int,
    info: *mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let ldt = us(*ldt);
        let n = *n;
        let tt = |i: c_int, j: c_int| t.add((i - 1) as usize + (j - 1) as usize * ldt);
        let bb = |i: c_int| b.add((i - 1) as usize);
        for i in 1..=n {
            *info = i;
            if *tt(i, i) == 0.0 {
                return;
            }
        }
        *info = 0;
        let mut kase = 1;
        if *job % 10 != 0 {
            kase = 2;
        }
        if (*job % 100) / 10 != 0 {
            kase += 2;
        }
        match kase {
            1 => {
                *bb(1) /= *tt(1, 1);
                for j in 2..=n {
                    let temp = -*bb(j - 1);
                    daxpy_ptr(n - j + 1, temp, tt(j, j - 1), bb(j));
                    *bb(j) /= *tt(j, j);
                }
            }
            2 => {
                *bb(n) /= *tt(n, n);
                for jj in 2..=n {
                    let j = n - jj + 1;
                    let temp = -*bb(j + 1);
                    daxpy_ptr(j, temp, tt(1, j + 1), bb(1));
                    *bb(j) /= *tt(j, j);
                }
            }
            3 => {
                *bb(n) /= *tt(n, n);
                for jj in 2..=n {
                    let j = n - jj + 1;
                    *bb(j) -= ddot_ptr(jj - 1, tt(j + 1, j), bb(j + 1));
                    *bb(j) /= *tt(j, j);
                }
            }
            _ => {
                *bb(1) /= *tt(1, 1);
                for j in 2..=n {
                    *bb(j) -= ddot_ptr(j - 1, tt(1, j), bb(1));
                    *bb(j) /= *tt(j, j);
                }
            }
        }
    }
}

/// `dpbfa_` (`appl/dpbfa.f`).
// R: appl/dpbfa.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dpbfa_(abd: *mut f64, lda: *const c_int, n: *const c_int, m: *const c_int, info: *mut c_int) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let lda = us(*lda);
        let m = *m;
        let a = |i: c_int, j: c_int| abd.add((i - 1) as usize + (j - 1) as usize * lda);
        for j in 1..=*n {
            *info = j;
            let mut s = 0.0;
            let mut ik = m + 1;
            let jk = (j - m).max(1);
            let mu = (m + 2 - j).max(1);
            for (k, jk) in (mu..=m).zip(jk..) {
                let mut t = *a(k, j) - ddot_ptr(k - mu, a(ik, jk), a(mu, j));
                t /= *a(m + 1, jk);
                *a(k, j) = t;
                s += t * t;
                ik -= 1;
            }
            s = *a(m + 1, j) - s;
            if s <= 0.0 {
                return;
            }
            *a(m + 1, j) = s.sqrt();
        }
        *info = 0;
    }
}

/// `dpbsl_` (`appl/dpbsl.f`).
// R: appl/dpbsl.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dpbsl_(abd: *mut f64, lda: *const c_int, n: *const c_int, m: *const c_int, b: *mut f64) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let lda = us(*lda);
        let (n, m) = (*n, *m);
        let a = |i: c_int, j: c_int| abd.add((i - 1) as usize + (j - 1) as usize * lda);
        let bb = |i: c_int| b.add((i - 1) as usize);
        for k in 1..=n {
            let lm = (k - 1).min(m);
            let la = m + 1 - lm;
            let lb = k - lm;
            let t = ddot_ptr(lm, a(la, k), bb(lb));
            *bb(k) = (*bb(k) - t) / *a(m + 1, k);
        }
        for kb in 1..=n {
            let k = n + 1 - kb;
            let lm = (k - 1).min(m);
            let la = m + 1 - lm;
            let lb = k - lm;
            *bb(k) /= *a(m + 1, k);
            let t = -*bb(k);
            daxpy_ptr(lm, t, a(la, k), bb(lb));
        }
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

unsafe fn drot(n: c_int, x: *mut f64, y: *mut f64, c: f64, s: f64) {
    for i in 0..n.max(0) as usize {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        unsafe {
            let t = c * *x.add(i) + s * *y.add(i);
            *y.add(i) = c * *y.add(i) - s * *x.add(i);
            *x.add(i) = t;
        }
    }
}

/// `dsvdc_` (`appl/dsvdc.f`).
// R: appl/dsvdc.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dsvdc_(
    x: *mut f64,
    ldx: *const c_int,
    n: *const c_int,
    p: *const c_int,
    s: *mut f64,
    e: *mut f64,
    u: *mut f64,
    ldu: *const c_int,
    v: *mut f64,
    ldv: *const c_int,
    work: *mut f64,
    job: *const c_int,
    info: *mut c_int,
) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (ldx, ldu, ldv) = (us(*ldx), us(*ldu), us(*ldv));
        let (n, p, job) = (*n, *p, *job);
        let xa = |i: c_int, j: c_int| x.add((i - 1) as usize + (j - 1) as usize * ldx);
        let ua = |i: c_int, j: c_int| u.add((i - 1) as usize + (j - 1) as usize * ldu);
        let va = |i: c_int, j: c_int| v.add((i - 1) as usize + (j - 1) as usize * ldv);
        let sv = |i: c_int| s.add((i - 1) as usize);
        let ev = |i: c_int| e.add((i - 1) as usize);
        let wv = |i: c_int| work.add((i - 1) as usize);
        let sign = |a: f64, b: f64| if b >= 0.0 { a.abs() } else { -a.abs() };
        let maxit = 30;
        let jobu = (job % 100) / 10;
        let ncu = if jobu > 1 { n.min(p) } else { n };
        let wantu = jobu != 0;
        let wantv = job % 10 != 0;
        *info = 0;
        let nct = (n - 1).min(p);
        let nrt = 0.max((p - 2).min(n));
        let lu = nct.max(nrt);
        for l in 1..=lu {
            let lp1 = l + 1;
            if l <= nct {
                let m1 = n - l + 1;
                *sv(l) = dnrm2_ptr(m1, xa(l, l));
                if *sv(l) != 0.0 {
                    if *xa(l, l) != 0.0 {
                        *sv(l) = sign(*sv(l), *xa(l, l));
                    }
                    dscal_ptr(m1, 1.0 / *sv(l), xa(l, l));
                    *xa(l, l) += 1.0;
                }
                *sv(l) = -*sv(l);
            }
            for j in lp1..=p {
                if l <= nct && *sv(l) != 0.0 {
                    let m1 = n - l + 1;
                    let t = -ddot_ptr(m1, xa(l, l), xa(l, j)) / *xa(l, l);
                    daxpy_ptr(m1, t, xa(l, l), xa(l, j));
                }
                *ev(j) = *xa(l, j);
            }
            if wantu && l <= nct {
                for i in l..=n {
                    *ua(i, l) = *xa(i, l);
                }
            }
            if l <= nrt {
                let m1 = p - l;
                *ev(l) = dnrm2_ptr(m1, ev(lp1));
                if *ev(l) != 0.0 {
                    if *ev(lp1) != 0.0 {
                        *ev(l) = sign(*ev(l), *ev(lp1));
                    }
                    dscal_ptr(m1, 1.0 / *ev(l), ev(lp1));
                    *ev(lp1) += 1.0;
                }
                *ev(l) = -*ev(l);
                if !(lp1 > n || *ev(l) == 0.0) {
                    for i in lp1..=n {
                        *wv(i) = 0.0;
                    }
                    let m2 = n - l;
                    for j in lp1..=p {
                        daxpy_ptr(m2, *ev(j), xa(lp1, j), wv(lp1));
                    }
                    for j in lp1..=p {
                        let t = -*ev(j) / *ev(lp1);
                        daxpy_ptr(m2, t, wv(lp1), xa(lp1, j));
                    }
                }
                if wantv {
                    for i in lp1..=p {
                        *va(i, l) = *ev(i);
                    }
                }
            }
        }
        let mut m = p.min(n + 1);
        let nctp1 = nct + 1;
        let nrtp1 = nrt + 1;
        if nct < p {
            *sv(nctp1) = *xa(nctp1, nctp1);
        }
        if n < m {
            *sv(m) = 0.0;
        }
        if nrtp1 < m {
            *ev(nrtp1) = *xa(nrtp1, m);
        }
        *ev(m) = 0.0;
        if wantu {
            for j in nctp1..=ncu {
                for i in 1..=n {
                    *ua(i, j) = 0.0;
                }
                *ua(j, j) = 1.0;
            }
            for ll in 1..=nct {
                let l = nct - ll + 1;
                if *sv(l) != 0.0 {
                    let lp1 = l + 1;
                    let m1 = n - l + 1;
                    for j in lp1..=ncu {
                        let t = -ddot_ptr(m1, ua(l, l), ua(l, j)) / *ua(l, l);
                        daxpy_ptr(m1, t, ua(l, l), ua(l, j));
                    }
                    dscal_ptr(m1, -1.0, ua(l, l));
                    *ua(l, l) += 1.0;
                    for i in 1..l {
                        *ua(i, l) = 0.0;
                    }
                } else {
                    for i in 1..=n {
                        *ua(i, l) = 0.0;
                    }
                    *ua(l, l) = 1.0;
                }
            }
        }
        if wantv {
            for ll in 1..=p {
                let l = p - ll + 1;
                let lp1 = l + 1;
                if l <= nrt && *ev(l) != 0.0 {
                    let m1 = p - l;
                    for j in lp1..=p {
                        let t = -ddot_ptr(m1, va(lp1, l), va(lp1, j)) / *va(lp1, l);
                        daxpy_ptr(m1, t, va(lp1, l), va(lp1, j));
                    }
                }
                for i in 1..=p {
                    *va(i, l) = 0.0;
                }
                *va(l, l) = 1.0;
            }
        }
        let mm = m;
        let mut iter = 0;
        loop {
            if m == 0 {
                return;
            }
            if iter >= maxit {
                *info = m;
                return;
            }
            let mut l = 0;
            for ll in 1..=m {
                l = m - ll;
                if l == 0 {
                    break;
                }
                let test = (*sv(l)).abs() + (*sv(l + 1)).abs();
                let ztest = test + (*ev(l)).abs();
                let acc = (test - ztest).abs() / (1.0e-100 + test);
                if !(acc > 1.0e-15) {
                    *ev(l) = 0.0;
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
                        test += (*ev(ls)).abs();
                    }
                    if ls != l + 1 {
                        test += (*ev(ls - 1)).abs();
                    }
                    let ztest = test + (*sv(ls)).abs();
                    let acc = (test - ztest).abs() / (1.0e-100 + test);
                    if !(acc > 1.0e-15) {
                        *sv(ls) = 0.0;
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
                    let mut f = *ev(m - 1);
                    *ev(m - 1) = 0.0;
                    for kk in l..=mm1 {
                        let k = mm1 - kk + l;
                        let mut t1 = *sv(k);
                        drotg(&mut t1, &mut f, &mut cs, &mut sn);
                        *sv(k) = t1;
                        if k != l {
                            f = -sn * *ev(k - 1);
                            *ev(k - 1) *= cs;
                        }
                        if wantv {
                            drot(p, va(1, k), va(1, m), cs, sn);
                        }
                    }
                }
                2 => {
                    let mut f = *ev(l - 1);
                    *ev(l - 1) = 0.0;
                    for k in l..=m {
                        let mut t1 = *sv(k);
                        drotg(&mut t1, &mut f, &mut cs, &mut sn);
                        *sv(k) = t1;
                        f = -sn * *ev(k);
                        *ev(k) *= cs;
                        if wantu {
                            drot(n, ua(1, k), ua(1, l - 1), cs, sn);
                        }
                    }
                }
                3 => {
                    let scale = (*sv(m))
                        .abs()
                        .max((*sv(m - 1)).abs())
                        .max((*ev(m - 1)).abs())
                        .max((*sv(l)).abs())
                        .max((*ev(l)).abs());
                    let sm = *sv(m) / scale;
                    let smm1 = *sv(m - 1) / scale;
                    let emm1 = *ev(m - 1) / scale;
                    let sl = *sv(l) / scale;
                    let el = *ev(l) / scale;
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
                            *ev(k - 1) = f;
                        }
                        f = cs * *sv(k) + sn * *ev(k);
                        *ev(k) = cs * *ev(k) - sn * *sv(k);
                        g = sn * *sv(k + 1);
                        *sv(k + 1) *= cs;
                        if wantv {
                            drot(p, va(1, k), va(1, k + 1), cs, sn);
                        }
                        drotg(&mut f, &mut g, &mut cs, &mut sn);
                        *sv(k) = f;
                        f = cs * *ev(k) + sn * *sv(k + 1);
                        *sv(k + 1) = -sn * *ev(k) + cs * *sv(k + 1);
                        g = sn * *ev(k + 1);
                        *ev(k + 1) *= cs;
                        if wantu && k < n {
                            drot(n, ua(1, k), ua(1, k + 1), cs, sn);
                        }
                    }
                    *ev(m - 1) = f;
                    iter += 1;
                }
                _ => {
                    if !(*sv(l) >= 0.0) {
                        *sv(l) = -*sv(l);
                        if wantv {
                            dscal_ptr(p, -1.0, va(1, l));
                        }
                    }
                    while l != mm && !(*sv(l) >= *sv(l + 1)) {
                        std::ptr::swap(sv(l), sv(l + 1));
                        if wantv && l < p {
                            dswap_ptr(p.max(0) as usize, va(1, l), va(1, l + 1));
                        }
                        if wantu && l < n {
                            dswap_ptr(n.max(0) as usize, ua(1, l), ua(1, l + 1));
                        }
                        l += 1;
                    }
                    iter = 0;
                    m -= 1;
                }
            }
        }
    }
}

// ---- d1mach & interv (pure leaves) ------------------------------------------

/// `Rf_d1mach(i)` (`nmath/d1mach.c`).
// R: nmath/d1mach.c:Rf_d1mach
#[unsafe(no_mangle)]
pub extern "C" fn Rf_d1mach(i: c_int) -> f64 {
    match i {
        1 => f64::MIN_POSITIVE,
        2 => f64::MAX,
        3 => 0.5 * f64::EPSILON,
        4 => f64::EPSILON,
        5 => std::f64::consts::LOG10_2,
        _ => 0.0,
    }
}

/// `d1mach_(i)` (`nmath/d1mach.c`).
// R: nmath/d1mach.c:d1mach_
#[unsafe(no_mangle)]
pub unsafe extern "C" fn d1mach_(i: *const c_int) -> f64 {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    Rf_d1mach(unsafe { *i })
}

/// `findInterval2` (`appl/interv.c`).
// R: appl/interv.c:findInterval2
#[unsafe(no_mangle)]
pub unsafe extern "C" fn findInterval2(
    xt: *const f64,
    n: c_int,
    x: f64,
    rightmost_closed: c_int,
    all_inside: c_int,
    left_open: c_int,
    ilo: c_int,
    mflag: *mut c_int,
) -> c_int {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (rc, ai, lo) = (rightmost_closed != 0, all_inside != 0, left_open != 0);
        let xt1 = |i: c_int| *xt.offset(i as isize - 1);
        let grtr = |v: f64| x > v || (!lo && x >= v);
        let smlr = |v: f64| x < v || (lo && x <= v);
        let left_boundary = |mflag: *mut c_int| -> c_int {
            *mflag = -1;
            if ai || (rc && x == xt1(1)) { 1 } else { 0 }
        };
        let right_boundary = |mflag: *mut c_int| -> c_int {
            *mflag = 1;
            if ai || (rc && x == xt1(n)) { n - 1 } else { n }
        };
        if n == 0 {
            *mflag = 0;
            return 0;
        }
        let mut ilo = ilo;
        if ilo <= 0 {
            if smlr(xt1(1)) {
                return left_boundary(mflag);
            }
            ilo = 1;
        }
        let mut ihi = ilo + 1;
        if ihi >= n {
            if grtr(xt1(n)) {
                return right_boundary(mflag);
            }
            if n <= 1 {
                return left_boundary(mflag);
            }
            ilo = n - 1;
            ihi = n;
        }
        'search: {
            if smlr(xt1(ihi)) {
                if grtr(xt1(ilo)) {
                    *mflag = 0;
                    return ilo;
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
                    return left_boundary(mflag);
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
                    return right_boundary(mflag);
                }
                ihi = n;
            }
        }
        loop {
            let middle = (ilo + ihi) / 2;
            if middle == ilo {
                *mflag = 0;
                return ilo;
            }
            let go_right = if lo { x > xt1(middle) } else { x >= xt1(middle) };
            if go_right {
                ilo = middle;
            } else {
                ihi = middle;
            }
        }
    }
}

/// `findInterval` (`appl/interv.c`).
// R: appl/interv.c:findInterval
#[unsafe(no_mangle)]
pub unsafe extern "C" fn findInterval(
    xt: *const f64,
    n: c_int,
    x: f64,
    rightmost_closed: c_int,
    all_inside: c_int,
    ilo: c_int,
    mflag: *mut c_int,
) -> c_int {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe { findInterval2(xt, n, x, rightmost_closed, all_inside, 0, ilo, mflag) }
}

/// `interv_` (`appl/interv.c:F77_SUB(interv)`).
// R: appl/interv.c:F77_SUB(interv)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn interv_(
    xt: *const f64,
    n: *const c_int,
    x: *const f64,
    rightmost_closed: *const c_int,
    all_inside: *const c_int,
    ilo: *const c_int,
    mflag: *mut c_int,
) -> c_int {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe { findInterval(xt, *n, *x, *rightmost_closed, *all_inside, *ilo, mflag) }
}

// ---- Fortran printing, interrupt, and error helpers (entries) ---------------

unsafe fn print_label(cx: &mut Cx, label: *const c_char, nchar: c_int, len: usize, what: &str) -> RResult<()> {
    let nc = if nchar < 0 { len as c_int } else { nchar };
    if nc > 255 {
        cx.warning(&format!("invalid character length in '{what}'"))?;
    } else if nc > 0 && !label.is_null() {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let b = unsafe { std::slice::from_raw_parts(label.cast::<u8>(), nc as usize) };
        let mut s = b.to_vec();
        s.push(b'\n');
        cx.write_console_out(&s);
    }
    Ok(())
}

unsafe fn print_ints(cx: &mut Cx, data: *const c_int, ndata: c_int) -> RResult<()> {
    if ndata <= 0 || data.is_null() {
        return Ok(());
    }
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    let slice = unsafe { std::slice::from_raw_parts(data, ndata as usize) };
    cx.scope(|cx, s| {
        let v = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(slice)?.finish().into())))?;
        let global = s.root(cx, cx.global_env());
        robigo_rt::print::print_value_env(cx, v, global)
    })
}

unsafe fn print_reals(cx: &mut Cx, data: *const f64, ndata: c_int) -> RResult<()> {
    if ndata <= 0 || data.is_null() {
        return Ok(());
    }
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    let slice = unsafe { std::slice::from_raw_parts(data, ndata as usize) };
    cx.scope(|cx, s| {
        let v = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(slice)?.finish().into())))?;
        let global = s.root(cx, cx.global_env());
        robigo_rt::print::print_value_env(cx, v, global)
    })
}

unsafe fn print_f32s(cx: &mut Cx, data: *const f32, ndata: c_int) -> RResult<()> {
    if ndata <= 0 || data.is_null() {
        return Ok(());
    }
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    let slice = unsafe { std::slice::from_raw_parts(data, ndata as usize) };
    let vals: Vec<f64> = slice.iter().map(|&v| v as f64).collect();
    cx.scope(|cx, s| {
        let v = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&vals)?.finish().into())))?;
        let global = s.root(cx, cx.global_env());
        robigo_rt::print::print_value_env(cx, v, global)
    })
}

unsafe fn fortran_msg(cx: &mut Cx, msg: *const c_char, nchar: c_int, what: &str) -> RResult<String> {
    let mut nc = nchar.max(0) as usize;
    if nc > 255 {
        cx.warning(&format!("{what} message truncated to 255 chars"))?;
        nc = 255;
    }
    if msg.is_null() || nc == 0 {
        return Ok(String::new());
    }
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    let b = unsafe { std::slice::from_raw_parts(msg.cast::<u8>(), nc) };
    let b = b.split(|&c| c == 0).next().unwrap_or(&[]);
    Ok(String::from_utf8_lossy(b).into_owned())
}

entry! {
    /// `rchkusr_()` (`util.c:F77_SUB(rchkusr)`).
    // R: util.c:F77_SUB(rchkusr)
    [0] fn rchkusr_() -> () => |cx, _s| {
        cx.check_user_interrupt()
    }

    /// `intpr_` (`main/xxxpr.f`).
    // R: main/xxxpr.f:intpr
    [5] fn intpr_(l: *const c_char, nchar: *const c_int, data: *const c_int, ndata: *const c_int, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        unsafe {
            print_label(cx, l, *nchar, len, "intpr")?;
            print_ints(cx, data, *ndata)
        }
    }

    /// `dblepr_` (`main/xxxpr.f`).
    // R: main/xxxpr.f:dblepr
    [5] fn dblepr_(l: *const c_char, nchar: *const c_int, data: *const f64, ndata: *const c_int, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        unsafe {
            print_label(cx, l, *nchar, len, "dblepr")?;
            print_reals(cx, data, *ndata)
        }
    }

    /// `realpr_` (`main/xxxpr.f`).
    // R: main/xxxpr.f:realpr
    [5] fn realpr_(l: *const c_char, nchar: *const c_int, data: *const f32, ndata: *const c_int, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        unsafe {
            print_label(cx, l, *nchar, len, "realpr")?;
            print_f32s(cx, data, *ndata)
        }
    }

    /// `rexit_` (`util.c:F77_SUB(rexit)`).
    // R: util.c:F77_SUB(rexit)
    [2] fn rexit_(msg: *const c_char, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let m = unsafe { fortran_msg(cx, msg, len as c_int, "error") }?;
        Err(cx.error(&m))
    }

    /// `rwarn_` (`util.c:F77_SUB(rwarn)`).
    // R: util.c:F77_SUB(rwarn)
    [2] fn rwarn_(msg: *const c_char, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let m = unsafe { fortran_msg(cx, msg, len as c_int, "warning") }?;
        cx.warning(&m)
    }

    /// `rexitc_` (`util.c:F77_SUB(rexitc)`).
    // R: util.c:F77_SUB(rexitc)
    [3] fn rexitc_(msg: *const c_char, nchar: *const c_int, _len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let m = unsafe { fortran_msg(cx, msg, *nchar, "error") }?;
        Err(cx.error(&m))
    }

    /// `rwarnc_` (`util.c:F77_SUB(rwarnc)`).
    // R: util.c:F77_SUB(rwarnc)
    [3] fn rwarnc_(msg: *const c_char, nchar: *const c_int, _len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let m = unsafe { fortran_msg(cx, msg, *nchar, "warning") }?;
        cx.warning(&m)
    }
}
