//! PORT optimizer linear algebra routines (Cholesky, Householder QR,
//! singular value estimates, BFGS/secant updates, symmetric matrix products).

use super::util::{dd7tpr, dr7mdc, dv2axy_inplace_y, dv2nrm, dv7cpy, dv7scl_inplace};

/// Compute `a = lower_triangle(l * l^T)` in packed row-wise storage (`portsrc.f:DL7SQR`).
// R: portsrc.f:DL7SQR
pub fn dl7sqr(n: usize, a: &mut [f64], l: &[f64]) {
    let mut i0 = n * (n + 1) / 2;
    for ii in 1..=n {
        let i = n + 1 - ii;
        i0 -= i;
        let mut j0 = i * (i + 1) / 2;
        for jj in 1..=i {
            let j = i + 1 - jj;
            j0 -= j;
            let mut t = 0.0;
            for k in 1..=j {
                t += l[i0 + k - 1] * l[j0 + k - 1];
            }
            a[i0 + j - 1] = t;
        }
    }
}

/// In-place `l = lower_triangle(l * l^T)` (`portsrc.f:DL7SQR`).
// R: portsrc.f:DL7SQR
pub fn dl7sqr_inplace(n: usize, l: &mut [f64]) {
    let mut i0 = n * (n + 1) / 2;
    for ii in 1..=n {
        let i = n + 1 - ii;
        i0 -= i;
        let mut j0 = i * (i + 1) / 2;
        for jj in 1..=i {
            let j = i + 1 - jj;
            j0 -= j;
            let mut t = 0.0;
            for k in 1..=j {
                t += l[i0 + k - 1] * l[j0 + k - 1];
            }
            l[i0 + j - 1] = t;
        }
    }
}

/// Compute `a = lower_triangle(l^T * l)` in packed row-wise storage (`portsrc.f:DL7TSQ`).
// R: portsrc.f:DL7TSQ
pub fn dl7tsq(n: usize, a: &mut [f64], l: &[f64]) {
    let mut ii = 0usize;
    for i in 1..=n {
        let i1 = ii + 1;
        ii += i;
        let mut m = 1usize;
        if i > 1 {
            let iim1 = ii - 1;
            for j in i1..=iim1 {
                let lj = l[j - 1];
                for k in i1..=j {
                    a[m - 1] += lj * l[k - 1];
                    m += 1;
                }
            }
        }
        let lii = l[ii - 1];
        for j in i1..=ii {
            a[j - 1] = lii * l[j - 1];
        }
    }
}

/// In-place `l = lower_triangle(l^T * l)` (`portsrc.f:DL7TSQ`).
// R: portsrc.f:DL7TSQ
pub fn dl7tsq_inplace(n: usize, l: &mut [f64]) {
    let mut ii = 0usize;
    for i in 1..=n {
        let i1 = ii + 1;
        ii += i;
        let mut m = 1usize;
        if i > 1 {
            let iim1 = ii - 1;
            for j in i1..=iim1 {
                let lj = l[j - 1];
                for k in i1..=j {
                    l[m - 1] += lj * l[k - 1];
                    m += 1;
                }
            }
        }
        let lii = l[ii - 1];
        for j in i1..=ii {
            l[j - 1] *= lii;
        }
    }
}

/// Compute `x = l * y` where `l` is packed row-wise lower triangular (`portsrc.f:DL7VML`).
// R: portsrc.f:DL7VML
pub fn dl7vml(n: usize, x: &mut [f64], l: &[f64], y: &[f64]) {
    let mut i0 = n * (n + 1) / 2;
    for ii in 1..=n {
        let i = n + 1 - ii;
        i0 -= i;
        let mut t = 0.0;
        for j in 1..=i {
            t += l[i0 + j - 1] * y[j - 1];
        }
        x[i - 1] = t;
    }
}

/// In-place `x = l * x` (`portsrc.f:DL7VML`).
// R: portsrc.f:DL7VML
pub fn dl7vml_inplace(n: usize, x: &mut [f64], l: &[f64]) {
    let mut i0 = n * (n + 1) / 2;
    for ii in 1..=n {
        let i = n + 1 - ii;
        i0 -= i;
        let mut t = 0.0;
        for j in 1..=i {
            t += l[i0 + j - 1] * x[j - 1];
        }
        x[i - 1] = t;
    }
}

/// Compute `x = l^T * y` (`portsrc.f:DL7TVM`).
// R: portsrc.f:DL7TVM
pub fn dl7tvm(n: usize, x: &mut [f64], l: &[f64], y: &[f64]) {
    let mut i0 = 0usize;
    for i in 1..=n {
        let yi = y[i - 1];
        x[i - 1] = 0.0;
        for j in 1..=i {
            x[j - 1] += yi * l[i0 + j - 1];
        }
        i0 += i;
    }
}

/// In-place `x = l^T * x` (`portsrc.f:DL7TVM`).
// R: portsrc.f:DL7TVM
pub fn dl7tvm_inplace(n: usize, x: &mut [f64], l: &[f64]) {
    let mut i0 = 0usize;
    for i in 1..=n {
        let yi = x[i - 1];
        x[i - 1] = 0.0;
        for j in 1..=i {
            x[j - 1] += yi * l[i0 + j - 1];
        }
        i0 += i;
    }
}

/// Solve `l * x = y` (`portsrc.f:DL7IVM`).
// R: portsrc.f:DL7IVM
pub fn dl7ivm(n: usize, x: &mut [f64], l: &[f64], y: &[f64]) {
    let mut k = 1usize;
    while k <= n {
        if y[k - 1] != 0.0 {
            break;
        }
        x[k - 1] = 0.0;
        k += 1;
    }
    if k > n {
        return;
    }
    let mut j = k * (k + 1) / 2;
    x[k - 1] = y[k - 1] / l[j - 1];
    if k >= n {
        return;
    }
    for i in (k + 1)..=n {
        let t = dd7tpr(i - 1, &l[j..], x);
        j += i;
        x[i - 1] = (y[i - 1] - t) / l[j - 1];
    }
}

/// In-place solve `l * x = x` (`portsrc.f:DL7IVM`).
// R: portsrc.f:DL7IVM
pub fn dl7ivm_inplace(n: usize, x: &mut [f64], l: &[f64]) {
    let mut k = 1usize;
    while k <= n {
        if x[k - 1] != 0.0 {
            break;
        }
        k += 1;
    }
    if k > n {
        return;
    }
    let mut j = k * (k + 1) / 2;
    x[k - 1] /= l[j - 1];
    if k >= n {
        return;
    }
    for i in (k + 1)..=n {
        let t = dd7tpr(i - 1, &l[j..], x);
        j += i;
        x[i - 1] = (x[i - 1] - t) / l[j - 1];
    }
}

/// Solve `l^T * x = y` (`portsrc.f:DL7ITV`).
// R: portsrc.f:DL7ITV
pub fn dl7itv(n: usize, x: &mut [f64], l: &[f64], y: &[f64]) {
    x[..n].copy_from_slice(&y[..n]);
    dl7itv_inplace(n, x, l);
}

/// In-place solve `l^T * x = x` (`portsrc.f:DL7ITV`).
// R: portsrc.f:DL7ITV
pub fn dl7itv_inplace(n: usize, x: &mut [f64], l: &[f64]) {
    let mut i0 = n * (n + 1) / 2;
    for ii in 1..=n {
        let i = n + 1 - ii;
        let xi = x[i - 1] / l[i0 - 1];
        x[i - 1] = xi;
        if i <= 1 {
            return;
        }
        i0 -= i;
        if xi == 0.0 {
            continue;
        }
        for j in 1..i {
            x[j - 1] -= xi * l[i0 + j - 1];
        }
    }
}

/// Compute `lin = l^-1` (`portsrc.f:DL7NVR`).
// R: portsrc.f:DL7NVR
pub fn dl7nvr(n: usize, lin: &mut [f64], l: &[f64]) {
    let mut j0 = n * (n + 1) / 2;
    for ii in 1..=n {
        let i = n + 1 - ii;
        lin[j0 - 1] = 1.0 / l[j0 - 1];
        if i <= 1 {
            return;
        }
        let j1 = j0;
        for jj in 1..i {
            let mut t = 0.0;
            j0 = j1;
            let mut k0 = j1 - jj;
            for k in 1..=jj {
                t -= l[k0 - 1] * lin[j0 - 1];
                j0 -= 1;
                k0 = k0 + k - i;
            }
            lin[j0 - 1] = t / l[k0 - 1];
        }
        j0 -= 1;
    }
}

/// In-place `l = l^-1` (`portsrc.f:DL7NVR`).
// R: portsrc.f:DL7NVR
pub fn dl7nvr_inplace(n: usize, l: &mut [f64]) {
    let mut j0 = n * (n + 1) / 2;
    for ii in 1..=n {
        let i = n + 1 - ii;
        l[j0 - 1] = 1.0 / l[j0 - 1];
        if i <= 1 {
            return;
        }
        let j1 = j0;
        for jj in 1..i {
            let mut t = 0.0;
            j0 = j1;
            let mut k0 = j1 - jj;
            for k in 1..=jj {
                t -= l[k0 - 1] * l[j0 - 1];
                j0 -= 1;
                k0 = k0 + k - i;
            }
            l[j0 - 1] = t / l[k0 - 1];
        }
        j0 -= 1;
    }
}

/// Rows `n1..=n` of Cholesky factor `l` of `a = l * l^T` (`portsrc.f:DL7SRT`).
/// Returns `0` on success or `j` (1-based) if leading `j x j` submatrix is not PD.
// R: portsrc.f:DL7SRT
pub fn dl7srt(n1: usize, n: usize, l: &mut [f64], a: &[f64]) -> i32 {
    let mut i0 = n1 * (n1 - 1) / 2;
    for i in n1..=n {
        let mut td = 0.0;
        if i > 1 {
            let mut j0 = 0usize;
            for j in 1..i {
                let mut t = 0.0;
                for k in 1..j {
                    t += l[i0 + k - 1] * l[j0 + k - 1];
                }
                let ij = i0 + j;
                j0 += j;
                let lij = (a[ij - 1] - t) / l[j0 - 1];
                l[ij - 1] = lij;
                td += lij * lij;
            }
        }
        i0 += i;
        let t = a[i0 - 1] - td;
        if t <= 0.0 {
            l[i0 - 1] = t;
            return i as i32;
        }
        l[i0 - 1] = t.sqrt();
    }
    0
}

/// In-place Cholesky `l = chol(l)` for rows `n1..=n` (`portsrc.f:DL7SRT`).
// R: portsrc.f:DL7SRT
pub fn dl7srt_inplace(n1: usize, n: usize, l: &mut [f64]) -> i32 {
    let mut i0 = n1 * (n1 - 1) / 2;
    for i in n1..=n {
        let mut td = 0.0;
        if i > 1 {
            let mut j0 = 0usize;
            for j in 1..i {
                let mut t = 0.0;
                for k in 1..j {
                    t += l[i0 + k - 1] * l[j0 + k - 1];
                }
                let ij = i0 + j;
                j0 += j;
                let lij = (l[ij - 1] - t) / l[j0 - 1];
                l[ij - 1] = lij;
                td += lij * lij;
            }
        }
        i0 += i;
        let t = l[i0 - 1] - td;
        if t <= 0.0 {
            l[i0 - 1] = t;
            return i as i32;
        }
        l[i0 - 1] = t.sqrt();
    }
    0
}

/// Estimate smallest singular value of packed lower triangular `l` (`portsrc.f:DL7SVN`).
// R: portsrc.f:DL7SVN
pub fn dl7svn(p: usize, l: &[f64], x: &mut [f64], y: &mut [f64]) -> f64 {
    const R9973: f64 = 9973.0;
    let mut ix: i32 = 2;
    let pm1 = p - 1;
    let j0 = p * pm1 / 2;
    let jj = j0 + p;
    if l[jj - 1] == 0.0 {
        return 0.0;
    }
    ix = (3432 * ix) % 9973;
    let b = 0.5 * (1.0 + (ix as f64) / R9973);
    let xplus = b / l[jj - 1];
    x[p - 1] = xplus;
    if p > 1 {
        let mut ii = 0usize;
        for i in 1..=pm1 {
            ii += i;
            if l[ii - 1] == 0.0 {
                return 0.0;
            }
            x[i - 1] = xplus * l[j0 + i - 1];
        }
        for jjj in 1..=pm1 {
            let j = p - jjj;
            ix = (3432 * ix) % 9973;
            let bj = 0.5 * (1.0 + (ix as f64) / R9973);
            let mut xp = bj - x[j - 1];
            let mut xm = -bj - x[j - 1];
            let mut splus = xp.abs();
            let mut sminus = xm.abs();
            let jm1 = j - 1;
            let j0_j = j * jm1 / 2;
            let jj_j = j0_j + j;
            xp /= l[jj_j - 1];
            xm /= l[jj_j - 1];
            for i in 1..=jm1 {
                let lji = l[j0_j + i - 1];
                splus += (x[i - 1] + lji * xp).abs();
                sminus += (x[i - 1] + lji * xm).abs();
            }
            if sminus > splus {
                xp = xm;
            }
            x[j - 1] = xp;
            if jm1 > 0 {
                dv2axy_inplace_y(jm1, xp, &l[j0_j..], x);
            }
        }
    }
    let t = 1.0 / dv2nrm(p, x);
    for xi in x.iter_mut().take(p) {
        *xi *= t;
    }
    for j in 1..=p {
        let jm1 = j - 1;
        let j0_j = j * jm1 / 2;
        let jj_j = j0_j + j;
        let sum = if jm1 > 0 { dd7tpr(jm1, &l[j0_j..], y) } else { 0.0 };
        y[j - 1] = (x[j - 1] - sum) / l[jj_j - 1];
    }
    1.0 / dv2nrm(p, y)
}

/// Aliasing variant of [`dl7svn`] where `x` and `y` share the same buffer (`y` overwrites `x`).
pub fn dl7svn_inplace(p: usize, l: &[f64], xy: &mut [f64]) -> f64 {
    let mut y = vec![0.0_f64; p];
    let res = dl7svn(p, l, xy, &mut y);
    if res != 0.0 {
        xy[..p].copy_from_slice(&y);
    }
    res
}

/// Estimate largest singular value of packed lower triangular `l` (`portsrc.f:DL7SVX`).
// R: portsrc.f:DL7SVX
pub fn dl7svx(p: usize, l: &[f64], x: &mut [f64], y: &mut [f64]) -> f64 {
    const R9973: f64 = 9973.0;
    let mut ix: i32 = 2;
    let pm1 = p - 1;
    let j0 = p * pm1 / 2;
    let jj = j0 + p;
    ix = (3432 * ix) % 9973;
    let b = 0.5 * (1.0 + (ix as f64) / R9973);
    x[p - 1] = b * l[jj - 1];
    if p > 1 {
        for i in 1..=pm1 {
            x[i - 1] = b * l[j0 + i - 1];
        }
        for jjj in 1..=pm1 {
            let j = p - jjj;
            ix = (3432 * ix) % 9973;
            let mut bj = 0.5 * (1.0 + (ix as f64) / R9973);
            let jm1 = j - 1;
            let j0_j = j * jm1 / 2;
            let mut splus = 0.0;
            let mut sminus = 0.0;
            for i in 1..=j {
                let blji = bj * l[j0_j + i - 1];
                splus += (blji + x[i - 1]).abs();
                sminus += (blji - x[i - 1]).abs();
            }
            if sminus > splus {
                bj = -bj;
            }
            x[j - 1] = 0.0;
            dv2axy_inplace_y(j, bj, &l[j0_j..], x);
        }
    }
    let t = dv2nrm(p, x);
    if t <= 0.0 {
        return 0.0;
    }
    let inv_t = 1.0 / t;
    for xi in x.iter_mut().take(p) {
        *xi *= inv_t;
    }
    for jjj in 1..=p {
        let j = p + 1 - jjj;
        let ji = j * (j - 1) / 2;
        y[j - 1] = dd7tpr(j, &l[ji..], x);
    }
    let t2 = 1.0 / dv2nrm(p, y);
    let mut ji = 0usize;
    for i in 1..=p {
        let yi = t2 * y[i - 1];
        x[i - 1] = 0.0;
        dv2axy_inplace_y(i, yi, &l[ji..], x);
        ji += i;
    }
    dv2nrm(p, x)
}

/// Aliasing variant of [`dl7svx`] where `x` and `y` share the same buffer (`x` overwrites `y`).
pub fn dl7svx_inplace(p: usize, l: &[f64], xy: &mut [f64]) -> f64 {
    let mut y = vec![0.0_f64; p];
    dl7svx(p, l, xy, &mut y)
}

/// Compute `y = s * x` where `s` is symmetric lower-triangular packed row-wise (`portsrc.f:DS7LVM`).
// R: portsrc.f:DS7LVM
pub fn ds7lvm(p: usize, y: &mut [f64], s: &[f64], x: &[f64]) {
    let mut j = 0usize;
    for i in 1..=p {
        y[i - 1] = dd7tpr(i, &s[j..], x);
        j += i;
    }
    if p <= 1 {
        return;
    }
    let mut j2 = 0usize;
    for i in 2..=p {
        let xi = x[i - 1];
        j2 += 1;
        for k in 1..i {
            y[k - 1] += s[j2] * xi;
            j2 += 1;
        }
    }
}

/// 2x2 Householder reflection generator (`portsrc.f:DH2RFG`).
// R: portsrc.f:DH2RFG
pub fn dh2rfg(a: f64, b: f64, x: &mut f64, y: &mut f64, z: &mut f64) -> f64 {
    if b == 0.0 {
        *x = 0.0;
        *y = 0.0;
        *z = 0.0;
        return a;
    }
    let t = a.abs() + b.abs();
    let mut a1 = a / t;
    let b1 = b / t;
    let mut c = (a1 * a1 + b1 * b1).sqrt();
    if a1 > 0.0 {
        c = -c;
    }
    a1 -= c;
    *z = b1 / a1;
    *x = a1 / c;
    *y = b1 / c;
    t * c
}

/// Apply 2x2 Householder reflection to vectors `a`, `b` (`portsrc.f:DH2RFA`).
// R: portsrc.f:DH2RFA
#[inline]
pub fn dh2rfa(n: usize, a: &mut [f64], b: &mut [f64], x: f64, y: f64, z: f64) {
    for i in 0..n {
        let t = a[i] * x + b[i] * y;
        a[i] += t;
        b[i] += t * z;
    }
}

/// Apply 2x2 Householder reflection to two scalars `a`, `b`.
#[inline]
pub fn dh2rfa1(a: &mut f64, b: &mut f64, x: f64, y: f64, z: f64) {
    let t = *a * x + *b * y;
    *a += t;
    *b += t * z;
}

/// Permute column `k` (1-based) of packed upper-triangular `r` to column `p`
/// (`portsrc.f:DQ7RSH`).
// R: portsrc.f:DQ7RSH
pub fn dq7rsh(k: usize, p: usize, havqtr: bool, qtr: &mut [f64], r: &mut [f64], w: &mut [f64]) {
    if k >= p {
        return;
    }
    let km1 = k - 1;
    let mut k1 = k * km1 / 2;
    dv7cpy(k, w, &r[k1..]);
    let mut wj = w[k - 1];
    let pm1 = p - 1;
    let mut j1 = k1 + km1;
    for j in k..=pm1 {
        let jm1 = j - 1;
        let jp1 = j + 1;
        if jm1 > 0 {
            let src_start = j1 + 1;
            r.copy_within(src_start..src_start + jm1, k1);
        }
        j1 += jp1;
        k1 += j;
        let a = r[j1 - 1];
        let b = r[j1];
        let (mut x, mut y, mut z) = (0.0, 0.0, 0.0);
        if b == 0.0 {
            r[k1 - 1] = a;
        } else {
            r[k1 - 1] = dh2rfg(a, b, &mut x, &mut y, &mut z);
            if j < pm1 {
                let mut i1 = j1;
                for i in jp1..=pm1 {
                    i1 += i;
                    let mut ra = r[i1 - 1];
                    let mut rb = r[i1];
                    dh2rfa1(&mut ra, &mut rb, x, y, z);
                    r[i1 - 1] = ra;
                    r[i1] = rb;
                }
            }
            if havqtr {
                let mut qa = qtr[j - 1];
                let mut qb = qtr[jp1 - 1];
                dh2rfa1(&mut qa, &mut qb, x, y, z);
                qtr[j - 1] = qa;
                qtr[jp1 - 1] = qb;
            }
        }
        let t = x * wj;
        w[j - 1] = wj + t;
        wj = t * z;
    }
    w[p - 1] = wj;
    dv7cpy(p, &mut r[k1..], w);
}

/// Apply symmetric permutation `ip` (1-based) to packed lower-triangular `h`
/// (`portsrc.f:DS7IPR`).
// R: portsrc.f:DS7IPR
pub fn ds7ipr(p: usize, ip: &mut [i32], h: &mut [f64]) {
    for i in 1..=p {
        let mut j = ip[i - 1];
        if j == i as i32 {
            continue;
        }
        ip[i - 1] = j.abs();
        if j < 0 {
            continue;
        }
        let mut k = i as i32;
        loop {
            let (j1_init, mut k1) = if j <= k { (j, k) } else { (k, j) };
            let kmj = (k1 - j1_init) as usize;
            let l = (j1_init - 1) as usize;
            let mut jm = (j1_init as usize) * l / 2;
            let mut km = (k1 as usize) * ((k1 - 1) as usize) / 2;
            for _m in 0..l {
                jm += 1;
                km += 1;
                h.swap(jm - 1, km - 1);
            }
            km += 1;
            let kk = km + kmj;
            jm += 1;
            h.swap(jm - 1, kk - 1);
            let j1_cur = l;
            if kmj > 1 {
                for m in 1..kmj {
                    jm += j1_cur + m;
                    km += 1;
                    h.swap(jm - 1, km - 1);
                }
            }
            if (k1 as usize) < p {
                let l_rem = p - k1 as usize;
                k1 -= 1;
                km = kk;
                for m in 1..=l_rem {
                    km += k1 as usize + m;
                    let jm_cur = km - kmj;
                    h.swap(jm_cur - 1, km - 1);
                }
            }
            k = j;
            j = ip[(k - 1) as usize];
            ip[(k - 1) as usize] = -j;
            if j <= i as i32 {
                break;
            }
        }
    }
}

/// Apply orthogonal transformations stored in `j_mat` to `r` (`portsrc.f:DQ7APL`).
// R: portsrc.f:DQ7APL
pub fn dq7apl(nn: usize, n: usize, p: usize, j_mat: &[f64], r: &mut [f64], ierr: i32) {
    let k = if ierr != 0 { (ierr.unsigned_abs() as usize).saturating_sub(1) } else { p };
    if k == 0 {
        return;
    }
    for l in 1..=k {
        let nl1 = n - l + 1;
        let j_off = (l - 1) * nn + (l - 1);
        let alpha = -dd7tpr(nl1, &j_mat[j_off..], &r[l - 1..]);
        dv2axy_inplace_y(nl1, alpha, &j_mat[j_off..], &mut r[l - 1..]);
    }
}

/// Symmetric secant update `a = size * a + u*w^T + w*u^T` (`portsrc.f:DS7LUP`).
// R: portsrc.f:DS7LUP
#[allow(clippy::too_many_arguments)]
pub fn ds7lup(
    a: &mut [f64],
    cosmin: f64,
    p: usize,
    size: f64,
    step: &[f64],
    u: &mut [f64],
    w: &mut [f64],
    wchmtd: &[f64],
    wscale: &mut f64,
    y: &[f64],
) {
    let sdotwm = dd7tpr(p, step, wchmtd);
    let denmin = cosmin * dv2nrm(p, step) * dv2nrm(p, wchmtd);
    *wscale = if denmin != 0.0 { 1.0_f64.min((sdotwm / denmin).abs()) } else { 1.0 };
    let t = if sdotwm != 0.0 { *wscale / sdotwm } else { 0.0 };
    for i in 0..p {
        w[i] = t * wchmtd[i];
    }
    ds7lvm(p, u, a, step);
    let t2 = 0.5 * (size * dd7tpr(p, step, u) - dd7tpr(p, step, y));
    for i in 0..p {
        u[i] = t2 * w[i] + y[i] - size * u[i];
    }
    let mut k = 0usize;
    for i in 0..p {
        let ui = u[i];
        let wi = w[i];
        for j in 0..=i {
            a[k] = size * a[k] + ui * w[j] + wi * u[j];
            k += 1;
        }
    }
}

/// `x = diag(z)^k * y * diag(z)^k` for packed lower-triangular `x, y` (`portsrc.f:DS7DMP`).
// R: portsrc.f:DS7DMP
pub fn ds7dmp(n: usize, x: &mut [f64], y: &[f64], z: &[f64], k: i32) {
    let mut l = 0usize;
    if k < 0 {
        for i in 0..n {
            let t = 1.0 / z[i];
            for j in 0..=i {
                x[l] = t * y[l] / z[j];
                l += 1;
            }
        }
    } else {
        for i in 0..n {
            let t = z[i];
            for j in 0..=i {
                x[l] = t * y[l] * z[j];
                l += 1;
            }
        }
    }
}

/// In-place `x = diag(z)^k * x * diag(z)^k` (`portsrc.f:DS7DMP`).
pub fn ds7dmp_inplace(n: usize, x: &mut [f64], z: &[f64], k: i32) {
    let mut l = 0usize;
    if k < 0 {
        for i in 0..n {
            let t = 1.0 / z[i];
            for j in 0..=i {
                x[l] = t * x[l] / z[j];
                l += 1;
            }
        }
    } else {
        for i in 0..n {
            let t = z[i];
            for j in 0..=i {
                x[l] = t * x[l] * z[j];
                l += 1;
            }
        }
    }
}

/// `x = diag(y)^k * z` for packed lower-triangular `x, z` (`portsrc.f:DD7MLP`).
// R: portsrc.f:DD7MLP
pub fn dd7mlp(n: usize, x: &mut [f64], y: &[f64], z: &[f64], k: i32) {
    let mut l = 0usize;
    if k < 0 {
        for i in 0..n {
            let t = 1.0 / y[i];
            for _j in 0..=i {
                x[l] = t * z[l];
                l += 1;
            }
        }
    } else {
        for i in 0..n {
            let t = y[i];
            for _j in 0..=i {
                x[l] = t * z[l];
                l += 1;
            }
        }
    }
}

/// In-place `x = diag(y)^k * x` (`portsrc.f:DD7MLP`).
pub fn dd7mlp_inplace(n: usize, x: &mut [f64], y: &[f64], k: i32) {
    let mut l = 0usize;
    if k < 0 {
        for i in 0..n {
            let t = 1.0 / y[i];
            for _j in 0..=i {
                x[l] *= t;
                l += 1;
            }
        }
    } else {
        for i in 0..n {
            let t = y[i];
            for _j in 0..=i {
                x[l] *= t;
                l += 1;
            }
        }
    }
}

/// `y = R * x` where `R` has diagonal `d` and strict upper triangle in `u(n, p)`
/// (`portsrc.f:DR7TVM`).
// R: portsrc.f:DR7TVM
pub fn dr7tvm(n: usize, p: usize, y: &mut [f64], d: &[f64], u: &[f64], x: &[f64]) {
    let pl = n.min(p);
    for ii in 1..=pl {
        let i = pl + 1 - ii;
        let mut t = x[i - 1] * d[i - 1];
        if i > 1 {
            t += dd7tpr(i - 1, &u[(i - 1) * n..], x);
        }
        y[i - 1] = t;
    }
}

/// Add rows `w(nn, p)` to packed QR factorization `rmat` and `qtr` (`portsrc.f:DQ7RAD`).
// R: portsrc.f:DQ7RAD
#[allow(clippy::too_many_arguments)]
pub fn dq7rad(
    n: usize,
    nn: usize,
    p: usize,
    qtr: &mut [f64],
    qtrset: bool,
    rmat: &mut [f64],
    w: &mut [f64],
    y: &mut [f64],
) {
    let mut tiny = dr7mdc(1);
    let big = dr7mdc(6);
    if tiny * big < 1.0 {
        tiny = 1.0 / big;
    }
    let bigrt = dr7mdc(5);
    let tinyrt = dr7mdc(2);

    let mut k = 1usize;
    let mut nk = n;
    let mut ii = 0usize;
    for i in 1..=p {
        ii += i;
        let ip1 = i + 1;
        let mut ij = ii + i;
        let col_i = (i - 1) * nn + (k - 1);
        let mut t = if nk <= 1 { w[col_i].abs() } else { dv2nrm(nk, &w[col_i..]) };
        if t < tiny {
            continue;
        }
        let mut ri = rmat[ii - 1];
        if ri == 0.0 {
            if nk <= 1 {
                let mut ij0 = ii;
                for j in i..=p {
                    rmat[ij0 - 1] = w[(j - 1) * nn + (k - 1)];
                    ij0 += j;
                }
                if qtrset {
                    qtr[i - 1] = y[k - 1];
                }
                w[col_i] = 0.0;
                return;
            }
            let mut wi = w[col_i];
            let s = if t <= tinyrt || t >= bigrt {
                let s0 = t.sqrt();
                if wi < 0.0 {
                    t = -t;
                    wi += t;
                    s0 * (-wi).sqrt()
                } else {
                    wi += t;
                    s0 * wi.sqrt()
                }
            } else {
                if wi < 0.0 {
                    t = -t;
                }
                wi += t;
                (t * wi).sqrt()
            };
            w[col_i] = wi;
            dv7scl_inplace(nk, &mut w[col_i..], 1.0 / s);
            rmat[ii - 1] = -t;
            if qtrset {
                let alpha = -dd7tpr(nk, &y[k - 1..], &w[col_i..]);
                dv2axy_inplace_y(nk, alpha, &w[col_i..], &mut y[k - 1..]);
                qtr[i - 1] = y[k - 1];
            }
            if ip1 > p {
                return;
            }
            for j in ip1..=p {
                let col_j = (j - 1) * nn + (k - 1);
                let (left, right) = w.split_at_mut(col_j);
                let alpha = -dd7tpr(nk, &right[..nk], &left[col_i..col_i + nk]);
                dv2axy_inplace_y(nk, alpha, &left[col_i..col_i + nk], &mut right[..nk]);
                rmat[ij - 1] = right[0];
                ij += j;
            }
            if nk <= 1 {
                return;
            }
            k += 1;
            nk -= 1;
        } else {
            let ari = ri.abs();
            if ari > t {
                t = ari * (1.0 + (t / ari) * (t / ari)).sqrt();
            } else {
                t *= (1.0 + (ari / t) * (ari / t)).sqrt();
            }
            if ri < 0.0 {
                t = -t;
            }
            ri += t;
            rmat[ii - 1] = -t;
            let s = -ri / t;
            if nk <= 1 {
                let wi = w[col_i] / ri;
                w[col_i] = wi;
                let mut t_q = 0.0;
                if qtrset {
                    let qri = qtr[i - 1];
                    t_q = s * (qri + y[k - 1] * wi);
                    qtr[i - 1] = qri + t_q;
                }
                if ip1 > p {
                    return;
                }
                if qtrset {
                    y[k - 1] += t_q * wi;
                }
                for j in ip1..=p {
                    let col_j = (j - 1) * nn + (k - 1);
                    let r_ij = rmat[ij - 1];
                    let tj = s * (r_ij + w[col_j] * wi);
                    w[col_j] += tj * wi;
                    rmat[ij - 1] = r_ij + tj;
                    ij += j;
                }
            } else {
                dv7scl_inplace(nk, &mut w[col_i..], 1.0 / ri);
                let mut t_q = 0.0;
                if qtrset {
                    let qri = qtr[i - 1];
                    t_q = s * (qri + dd7tpr(nk, &y[k - 1..], &w[col_i..]));
                    qtr[i - 1] = qri + t_q;
                }
                if ip1 > p {
                    return;
                }
                if qtrset {
                    dv2axy_inplace_y(nk, t_q, &w[col_i..], &mut y[k - 1..]);
                }
                for j in ip1..=p {
                    let col_j = (j - 1) * nn + (k - 1);
                    let r_ij = rmat[ij - 1];
                    let (left, right) = w.split_at_mut(col_j);
                    let tj = s * (r_ij + dd7tpr(nk, &right[..nk], &left[col_i..col_i + nk]));
                    dv2axy_inplace_y(nk, tj, &left[col_i..col_i + nk], &mut right[..nk]);
                    rmat[ij - 1] = r_ij + tj;
                    ij += j;
                }
            }
        }
    }
}

/// Compute `w` and `z` for BFGS update via [`dl7upd`] (`portsrc.f:DW7ZBF`).
// R: portsrc.f:DW7ZBF
pub fn dw7zbf(l: &[f64], n: usize, s: &[f64], w: &mut [f64], y: &[f64], z: &mut [f64]) {
    const EPS: f64 = 0.1;
    dl7tvm(n, w, l, s);
    let shs = dd7tpr(n, w, w);
    let ys = dd7tpr(n, y, s);
    let (cy, cs) = if ys < EPS * shs {
        let theta = (1.0 - EPS) * shs / (shs - ys);
        let epsrt = EPS.sqrt();
        (theta / (shs * epsrt), (1.0 + (theta - 1.0) / epsrt) / shs)
    } else {
        (1.0 / (ys.sqrt() * shs.sqrt()), 1.0 / shs)
    };
    dl7ivm(n, z, l, y);
    for i in 0..n {
        z[i] = cy * z[i] - cs * w[i];
    }
}

/// Compute secant update `lplus` of Cholesky factor `l` (`portsrc.f:DL7UPD`).
/// Works in-place on `l` (matching callers where `lplus` aliases `l`).
// R: portsrc.f:DL7UPD
#[allow(clippy::too_many_arguments)]
pub fn dl7upd_inplace(
    beta: &mut [f64],
    gamma: &mut [f64],
    l: &mut [f64],
    lambda: &mut [f64],
    n: usize,
    w: &mut [f64],
    z: &mut [f64],
) {
    let mut nu = 1.0;
    let mut eta = 0.0;
    if n > 1 {
        let nm1 = n - 1;
        let mut s = 0.0;
        for i in 1..=nm1 {
            let j = n - i;
            s += w[j] * w[j];
            lambda[j - 1] = s;
        }
        for j in 0..nm1 {
            let wj = w[j];
            let a = nu * z[j] - eta * wj;
            let theta = 1.0 + a * wj;
            let s_j = a * lambda[j];
            let mut lj = (theta * theta + a * s_j).sqrt();
            if theta > 0.0 {
                lj = -lj;
            }
            lambda[j] = lj;
            let b = theta * wj + s_j;
            gamma[j] = b * nu / lj;
            beta[j] = (a - b * eta) / lj;
            nu = -nu / lj;
            eta = -(eta + (a * a) / (theta - lj)) / lj;
        }
    }
    lambda[n - 1] = 1.0 + (nu * z[n - 1] - eta * w[n - 1]) * w[n - 1];

    let mut jj = n * (n + 1) / 2;
    for k in 1..=n {
        let j = n + 1 - k;
        let j0 = j - 1;
        let lj = lambda[j0];
        let ljj = l[jj - 1];
        l[jj - 1] = lj * ljj;
        let wj = w[j0];
        w[j0] = ljj * wj;
        let zj = z[j0];
        z[j0] = ljj * zj;
        if k > 1 {
            let bj = beta[j0];
            let gj = gamma[j0];
            let mut ij = jj + j;
            for i in (j + 1)..=n {
                let lij = l[ij - 1];
                l[ij - 1] = lj * lij + bj * w[i - 1] + gj * z[i - 1];
                w[i - 1] += lij * wj;
                z[i - 1] += lij * zj;
                ij += i;
            }
        }
        jj -= j;
    }
}

/// Accumulate outer products `s += sum_k w[k] * y[:, k] * z[:, k]^T` (`portsrc.f:DO7PRD`).
// R: portsrc.f:DO7PRD
pub fn do7prd(l: usize, _ls: usize, p: usize, s: &mut [f64], w: &[f64], y: &[f64], z: &[f64]) {
    for k in 0..l {
        let wk = w[k];
        if wk == 0.0 {
            continue;
        }
        let col = k * p;
        let mut m = 0usize;
        for i in 0..p {
            let yi = wk * y[col + i];
            for j in 0..=i {
                s[m] += yi * z[col + j];
                m += 1;
            }
        }
    }
}
