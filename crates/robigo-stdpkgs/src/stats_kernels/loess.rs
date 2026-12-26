use robigo_numerics::linpack::{Qrsl, daxpy, ddot, dnrm2, dqrsl, dscal};

pub trait LoessCallbacks {
    /// Called on `loesswarn(code)` (originally `ehg182`).
    fn warn_code(&mut self, _code: i32) {}
    fn warn_ints(&mut self, _prefix: &str, _vals: &[i32]) {}
    fn warn_reals(&mut self, _prefix: &str, _vals: &[f64]) {}
}

#[derive(Default, Debug, Clone, Copy)]
pub struct NoopLoessCallbacks;
impl LoessCallbacks for NoopLoessCallbacks {}

// R: loessc.c:loesswarn
#[cold]
pub fn loesswarn_message(code: i32) -> &'static str {
    match code {
        100 => "wrong version number in lowesd.   Probably typo in caller.",
        101 => "d>dMAX in ehg131.  Need to recompile with increased dimensions.",
        102 => "liv too small.    (Discovered by lowesd)",
        103 => "lv too small.     (Discovered by lowesd)",
        104 => "span too small.   fewer data values than degrees of freedom.",
        105 => "k>d2MAX in ehg136.  Need to recompile with increased dimensions.",
        106 => "lwork too small",
        107 => "invalid value for kernel",
        108 => "invalid value for ideg",
        109 => "lowstt only applies when kernel=1.",
        110 => "not enough extra workspace for robustness calculation",
        120 => "zero-width neighborhood. make span bigger",
        121 => "all data on boundary of neighborhood. make span bigger",
        122 => "extrapolation not allowed with blending",
        123 => "ihat=1 (diag L) in l2fit only makes sense if z=x (eval=data).",
        171 => "lowesd must be called first.",
        172 => "lowesf must not come between lowesb and lowese, lowesr, or lowesl.",
        173 => "lowesb must come before lowese, lowesr, or lowesl.",
        174 => "lowesb need not be called twice.",
        175 => "need setLf=.true. for lowesl.",
        180 => "nv>nvmax in cpvert.",
        181 => "nt>20 in eval.",
        182 => "svddc failed in l2fit.",
        183 => "didn't find edge in vleaf.",
        184 => "zero-width cell found in vleaf.",
        185 => "trouble descending to leaf in vleaf.",
        186 => "insufficient workspace for lowesf.",
        187 => "insufficient stack space",
        188 => "lv too small for computing explicit L",
        191 => "computed trace L was negative; something is wrong!",
        192 => "computed delta was negative; something is wrong!",
        193 => "workspace in loread appears to be corrupted",
        194 => "trouble in l2fit/l2tr",
        195 => "only constant, linear, or quadratic local models allowed",
        196 => "degree must be at least 1 for vertex influence matrix",
        999 => "not yet implemented",
        _ => "Assert failed",
    }
}

#[inline]
fn ifloor(x: f64) -> i32 {
    let mut r = x as i32;
    if (r as f64) > x {
        r -= 1;
    }
    r
}

/// 1-based BLAS `idamax` for unit stride.
#[inline]
fn idamax1(n: usize, x: &[f64]) -> usize {
    if n == 0 {
        return 0;
    }
    let mut best = 0usize;
    let mut dmax = x[0].abs();
    for (i, &v) in x.iter().enumerate().take(n).skip(1) {
        let a = v.abs();
        if a > dmax {
            dmax = a;
            best = i;
        }
    }
    best + 1
}

#[inline]
fn ddot_strided(n: usize, x: &[f64], incx: usize, y: &[f64], incy: usize) -> f64 {
    if incx == 1 && incy == 1 {
        return ddot(n, x, y);
    }
    let mut s = 0.0;
    let mut ix = 0usize;
    let mut iy = 0usize;
    for _ in 0..n {
        s += x[ix] * y[iy];
        ix += incx;
        iy += incy;
    }
    s
}

// R: appl/dqrdc.f
fn dqrdc_nopivot(x: &mut [f64], ldx: usize, n: usize, p: usize, qraux: &mut [f64]) {
    let lup = n.min(p);
    for l in 1..=lup {
        qraux[l - 1] = 0.0;
        if l == n {
            continue;
        }
        let m = n - l + 1;
        let col_l = (l - 1) * ldx + (l - 1);
        let mut nrmxl = dnrm2(m, &x[col_l..col_l + m]);
        if nrmxl == 0.0 {
            continue;
        }
        if x[col_l] != 0.0 {
            nrmxl = if x[col_l] >= 0.0 { nrmxl.abs() } else { -nrmxl.abs() };
        }
        dscal(m, 1.0 / nrmxl, &mut x[col_l..col_l + m]);
        x[col_l] += 1.0;
        let lp1 = l + 1;
        if p >= lp1 {
            let diag = x[col_l];
            for j in lp1..=p {
                let col_j = (j - 1) * ldx + (l - 1);
                let (left, right) = x.split_at_mut(col_j);
                let t = -ddot(m, &left[col_l..col_l + m], &right[..m]) / diag;
                daxpy(m, t, &left[col_l..col_l + m], &mut right[..m]);
            }
        }
        qraux[l - 1] = x[col_l];
        x[col_l] = -nrmxl;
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
        let sigma = if anorm > bnorm { 1.0_f64.copysign(*a) } else { 1.0_f64.copysign(*b) };
        let as_ = *a / scl;
        let bs = *b / scl;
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

fn drot_cols(mat: &mut [f64], ld: usize, n: usize, col1: usize, col2: usize, c: f64, s: f64) {
    let o1 = (col1 - 1) * ld;
    let o2 = (col2 - 1) * ld;
    for i in 0..n {
        let t = c * mat[o1 + i] + s * mat[o2 + i];
        mat[o2 + i] = c * mat[o2 + i] - s * mat[o1 + i];
        mat[o1 + i] = t;
    }
}

fn dswap_cols(mat: &mut [f64], ld: usize, n: usize, col1: usize, col2: usize) {
    let o1 = (col1 - 1) * ld;
    let o2 = (col2 - 1) * ld;
    for i in 0..n {
        mat.swap(o1 + i, o2 + i);
    }
}

/// Safe slice-based `dsvdc` for square `k x k` matrix (`k <= 15`, `ld = 15`, `job = 21`)
/// (`appl/dsvdc.f`).
// R: appl/dsvdc.f
fn dsvdc_sq15(
    u: &mut [f64; 225],
    k: usize,
    s: &mut [f64; 15],
    e: &mut [f64; 15],
    v: &mut [f64; 225],
    work: &mut [f64; 15],
) -> i32 {
    let mut x = *u;
    let ld = 15usize;
    let n = k;
    let p = k;
    let ncu = k;
    let maxit = 30;
    let sign = |a: f64, b: f64| if b >= 0.0 { a.abs() } else { -a.abs() };

    let nct = n.saturating_sub(1).min(p);
    let nrt = p.saturating_sub(2).min(n);
    let lu = nct.max(nrt);

    for l in 1..=lu {
        let lp1 = l + 1;
        if l <= nct {
            let m1 = n - l + 1;
            let o = (l - 1) * ld + (l - 1);
            s[l - 1] = dnrm2(m1, &x[o..o + m1]);
            if s[l - 1] != 0.0 {
                if x[o] != 0.0 {
                    s[l - 1] = sign(s[l - 1], x[o]);
                }
                dscal(m1, 1.0 / s[l - 1], &mut x[o..o + m1]);
                x[o] += 1.0;
            }
            s[l - 1] = -s[l - 1];
        }
        for j in lp1..=p {
            if l <= nct && s[l - 1] != 0.0 {
                let m1 = n - l + 1;
                let ol = (l - 1) * ld + (l - 1);
                let oj = (j - 1) * ld + (l - 1);
                let (left, right) = x.split_at_mut(oj);
                let t = -ddot(m1, &left[ol..ol + m1], &right[..m1]) / left[ol];
                daxpy(m1, t, &left[ol..ol + m1], &mut right[..m1]);
            }
            e[j - 1] = x[(j - 1) * ld + (l - 1)];
        }
        if l <= nct {
            for i in l..=n {
                u[(l - 1) * ld + (i - 1)] = x[(l - 1) * ld + (i - 1)];
            }
        }
        if l <= nrt {
            let m1 = p - l;
            e[l - 1] = dnrm2(m1, &e[lp1 - 1..lp1 - 1 + m1]);
            if e[l - 1] != 0.0 {
                if e[lp1 - 1] != 0.0 {
                    e[l - 1] = sign(e[l - 1], e[lp1 - 1]);
                }
                dscal(m1, 1.0 / e[l - 1], &mut e[lp1 - 1..lp1 - 1 + m1]);
                e[lp1 - 1] += 1.0;
            }
            e[l - 1] = -e[l - 1];
            if lp1 <= n && e[l - 1] != 0.0 {
                for wi in work.iter_mut().take(n).skip(lp1 - 1) {
                    *wi = 0.0;
                }
                let m2 = n - l;
                for j in lp1..=p {
                    let oj = (j - 1) * ld + (lp1 - 1);
                    daxpy(m2, e[j - 1], &x[oj..oj + m2], &mut work[lp1 - 1..lp1 - 1 + m2]);
                }
                for j in lp1..=p {
                    let t = -e[j - 1] / e[lp1 - 1];
                    let oj = (j - 1) * ld + (lp1 - 1);
                    daxpy(m2, t, &work[lp1 - 1..lp1 - 1 + m2], &mut x[oj..oj + m2]);
                }
            }
            for i in lp1..=p {
                v[(l - 1) * ld + (i - 1)] = e[i - 1];
            }
        }
    }

    let mut m = p.min(n + 1);
    let nctp1 = nct + 1;
    let nrtp1 = nrt + 1;
    if nct < p {
        s[nctp1 - 1] = x[(nctp1 - 1) * ld + (nctp1 - 1)];
    }
    if n < m {
        s[m - 1] = 0.0;
    }
    if nrtp1 < m {
        e[nrtp1 - 1] = x[(m - 1) * ld + (nrtp1 - 1)];
    }
    e[m - 1] = 0.0;

    // Generate U
    for j in nctp1..=ncu {
        for i in 1..=n {
            u[(j - 1) * ld + (i - 1)] = 0.0;
        }
        u[(j - 1) * ld + (j - 1)] = 1.0;
    }
    for ll in 1..=nct {
        let l = nct - ll + 1;
        if s[l - 1] != 0.0 {
            let lp1 = l + 1;
            let m1 = n - l + 1;
            let ol = (l - 1) * ld + (l - 1);
            for j in lp1..=ncu {
                let oj = (j - 1) * ld + (l - 1);
                let (left, right) = u.split_at_mut(oj);
                let t = -ddot(m1, &left[ol..ol + m1], &right[..m1]) / left[ol];
                daxpy(m1, t, &left[ol..ol + m1], &mut right[..m1]);
            }
            dscal(m1, -1.0, &mut u[ol..ol + m1]);
            u[ol] += 1.0;
            for i in 1..l {
                u[(l - 1) * ld + (i - 1)] = 0.0;
            }
        } else {
            for i in 1..=n {
                u[(l - 1) * ld + (i - 1)] = 0.0;
            }
            u[(l - 1) * ld + (l - 1)] = 1.0;
        }
    }

    // Generate V
    for ll in 1..=p {
        let l = p - ll + 1;
        let lp1 = l + 1;
        if l <= nrt && e[l - 1] != 0.0 {
            let m1 = p - l;
            let ol = (l - 1) * ld + (lp1 - 1);
            for j in lp1..=p {
                let oj = (j - 1) * ld + (lp1 - 1);
                let (left, right) = v.split_at_mut(oj);
                let t = -ddot(m1, &left[ol..ol + m1], &right[..m1]) / left[ol];
                daxpy(m1, t, &left[ol..ol + m1], &mut right[..m1]);
            }
        }
        for i in 1..=p {
            v[(l - 1) * ld + (i - 1)] = 0.0;
        }
        v[(l - 1) * ld + (l - 1)] = 1.0;
    }

    let mm = m;
    let mut iter = 0;
    loop {
        if m == 0 {
            return 0;
        }
        if iter >= maxit {
            return m as i32;
        }
        let mut l = 0usize;
        for ll in 1..=m {
            l = m - ll;
            if l == 0 {
                break;
            }
            let test = s[l - 1].abs() + s[l].abs();
            let ztest = test + e[l - 1].abs();
            let acc = (test - ztest).abs() / (1.0e-100 + test);
            if !(acc > 1.0e-15) {
                e[l - 1] = 0.0;
                break;
            }
        }
        let kase = if l == m - 1 {
            4
        } else {
            let lp1 = l + 1;
            let mp1 = m + 1;
            let mut ls = l;
            for lls in lp1..=mp1 {
                ls = m + lp1 - lls;
                if ls == l {
                    break;
                }
                let mut test = 0.0;
                if ls != m {
                    test += e[ls - 1].abs();
                }
                if ls != l + 1 {
                    test += e[ls - 2].abs();
                }
                let ztest = test + s[ls - 1].abs();
                let acc = (test - ztest).abs() / (1.0e-100 + test);
                if !(acc > 1.0e-15) {
                    s[ls - 1] = 0.0;
                    break;
                }
            }
            if ls == l {
                3
            } else if ls == m {
                1
            } else {
                l = ls;
                2
            }
        };
        l += 1;
        let (mut cs, mut sn) = (0.0, 0.0);
        match kase {
            1 => {
                let mm1 = m - 1;
                let mut f = e[m - 2];
                e[m - 2] = 0.0;
                for kk in l..=mm1 {
                    let ki = mm1 - kk + l;
                    let mut t1 = s[ki - 1];
                    drotg(&mut t1, &mut f, &mut cs, &mut sn);
                    s[ki - 1] = t1;
                    if ki != l {
                        f = -sn * e[ki - 2];
                        e[ki - 2] *= cs;
                    }
                    drot_cols(v, ld, p, ki, m, cs, sn);
                }
            }
            2 => {
                let mut f = e[l - 2];
                e[l - 2] = 0.0;
                for ki in l..=m {
                    let mut t1 = s[ki - 1];
                    drotg(&mut t1, &mut f, &mut cs, &mut sn);
                    s[ki - 1] = t1;
                    f = -sn * e[ki - 1];
                    e[ki - 1] *= cs;
                    drot_cols(u, ld, n, ki, l - 1, cs, sn);
                }
            }
            3 => {
                let scale =
                    s[m - 1].abs().max(s[m - 2].abs()).max(e[m - 2].abs()).max(s[l - 1].abs()).max(e[l - 1].abs());
                let sm = s[m - 1] / scale;
                let smm1 = s[m - 2] / scale;
                let emm1 = e[m - 2] / scale;
                let sl = s[l - 1] / scale;
                let el = e[l - 1] / scale;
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
                for ki in l..=mm1 {
                    drotg(&mut f, &mut g, &mut cs, &mut sn);
                    if ki != l {
                        e[ki - 2] = f;
                    }
                    f = cs * s[ki - 1] + sn * e[ki - 1];
                    e[ki - 1] = cs * e[ki - 1] - sn * s[ki - 1];
                    g = sn * s[ki];
                    s[ki] *= cs;
                    drot_cols(v, ld, p, ki, ki + 1, cs, sn);
                    drotg(&mut f, &mut g, &mut cs, &mut sn);
                    s[ki - 1] = f;
                    f = cs * e[ki - 1] + sn * s[ki];
                    s[ki] = -sn * e[ki - 1] + cs * s[ki];
                    g = sn * e[ki];
                    e[ki] *= cs;
                    if ki < n {
                        drot_cols(u, ld, n, ki, ki + 1, cs, sn);
                    }
                }
                e[m - 2] = f;
                iter += 1;
            }
            _ => {
                if !(s[l - 1] >= 0.0) {
                    s[l - 1] = -s[l - 1];
                    let ol = (l - 1) * ld;
                    dscal(p, -1.0, &mut v[ol..ol + p]);
                }
                while l != mm && !(s[l - 1] >= s[l]) {
                    s.swap(l - 1, l);
                    if l < p {
                        dswap_cols(v, ld, p, l, l + 1);
                    }
                    if l < n {
                        dswap_cols(u, ld, n, l, l + 1);
                    }
                    l += 1;
                }
                iter = 0;
                m -= 1;
            }
        }
    }
}

// R: loessf.f:ehg126
fn ehg126(d: usize, n: usize, vc: usize, x: &[f64], v: &mut [f64], nvmax: usize) {
    let machin = f64::MAX;
    for k in 0..d {
        let mut alpha = machin;
        let mut beta = -machin;
        for i in 0..n {
            let t = x[k * n + i];
            alpha = alpha.min(t);
            beta = beta.max(t);
        }
        let mu = 0.005 * (beta - alpha).max(1.0e-10 * alpha.abs().max(beta.abs()) + 1.0e-30);
        alpha -= mu;
        beta += mu;
        v[k * nvmax] = alpha;
        v[k * nvmax + (vc - 1)] = beta;
    }
    for i in 2..vc {
        let mut j = i - 1;
        for k in 0..d {
            let idx = (j % 2) * (vc - 1);
            v[k * nvmax + (i - 1)] = v[k * nvmax + idx];
            j /= 2;
        }
    }
}

// R: loessf.f:ehg125
#[allow(clippy::too_many_arguments)]
fn ehg125<Cb: LoessCallbacks>(
    p: i32,
    nv: &mut usize,
    v: &mut [f64],
    vhit: &mut [i32],
    nvmax: usize,
    d: usize,
    k: usize,
    t: f64,
    r: usize,
    s: usize,
    f: &[i32],
    l: &mut [i32],
    u: &mut [i32],
    cb: &mut Cb,
) {
    let mut h = *nv;
    for i in 0..r {
        for j in 0..s {
            h += 1;
            let f0 = f[j * (2 * r) + i] as usize; // f(i+1, 0, j+1)
            let f1 = f[j * (2 * r) + r + i]; // f(i+1, 1, j+1)
            for i3 in 0..d {
                v[i3 * nvmax + (h - 1)] = v[i3 * nvmax + (f0 - 1)];
            }
            v[(k - 1) * nvmax + (h - 1)] = t;

            let mut matched = false;
            let mut m = 1usize;
            while !matched && m <= *nv {
                matched = v[m - 1] == v[h - 1];
                let mut mm = 1usize;
                while matched && mm < d {
                    matched = v[mm * nvmax + (m - 1)] == v[mm * nvmax + (h - 1)];
                    mm += 1;
                }
                m += 1;
            }
            m -= 1;
            if matched {
                h -= 1;
            } else {
                m = h;
                if vhit[0] >= 0 {
                    vhit[m - 1] = p;
                }
            }
            let m_i32 = m as i32;
            l[j * (2 * r) + i] = f0 as i32;
            l[j * (2 * r) + r + i] = m_i32;
            u[j * (2 * r) + i] = m_i32;
            u[j * (2 * r) + r + i] = f1;
        }
    }
    *nv = h;
    if *nv > nvmax {
        cb.warn_code(180);
    }
}

/// Partial sort of `p[pi[il-1..ir] - 1]` (Floyd-Rivest CACM #489)
/// (`loessf.f:ehg106`, with `nk == 1`).
// R: loessf.f:ehg106
fn ehg106(il: usize, ir: usize, k: usize, p: &[f64], pi: &mut [i32]) {
    let mut l = il;
    let mut r = ir;
    while l < r {
        let t = p[(pi[k - 1] - 1) as usize];
        let mut i = l;
        let mut j = r;
        pi.swap(l - 1, k - 1);
        if t < p[(pi[r - 1] - 1) as usize] {
            pi.swap(l - 1, r - 1);
        }
        while i < j {
            pi.swap(i - 1, j - 1);
            i += 1;
            j -= 1;
            while p[(pi[i - 1] - 1) as usize] < t {
                i += 1;
            }
            while t < p[(pi[j - 1] - 1) as usize] {
                j -= 1;
            }
        }
        if p[(pi[l - 1] - 1) as usize] == t {
            pi.swap(l - 1, j - 1);
        } else {
            j += 1;
            pi.swap(r - 1, j - 1);
        }
        if j <= k {
            l = j + 1;
        }
        if k <= j {
            r = j - 1;
        }
    }
}

// R: loessf.f:ehg127
#[allow(clippy::too_many_arguments)]
fn ehg127<Cb: LoessCallbacks>(
    q: &[f64],
    n: usize,
    d: usize,
    nf: usize,
    f: f64,
    x: &[f64],
    psi: &mut [i32],
    y: &[f64],
    rw: &[f64],
    kernel: i32,
    k: &mut usize,
    dist: &mut [f64],
    eb: &mut [f64],
    od: usize,
    w: &mut [f64],
    rcond: &mut f64,
    sing: &mut i32,
    sigma: &mut [f64; 15],
    u: &mut [f64; 225],
    e: &mut [f64; 225],
    dgamma: &mut [f64; 15],
    qraux: &mut [f64; 15],
    work: &mut [f64; 15],
    tol: &mut f64,
    dd: usize,
    tdeg: i32,
    cdeg: &[i32],
    s: &mut [f64],
    cb: &mut Cb,
) {
    let machep = f64::EPSILON;
    let mut g = [0.0_f64; 15];
    let mut colnor = [0.0_f64; 15];

    dist[..n].fill(0.0);
    for j in 0..dd {
        let i4 = q[j];
        for i3 in 0..n {
            let diff = x[j * n + i3] - i4;
            dist[i3] += diff * diff;
        }
    }
    ehg106(1, n, nf, dist, psi);
    let rho = dist[(psi[nf - 1] - 1) as usize] * f.max(1.0);
    if rho <= 0.0 {
        cb.warn_code(120);
    }

    if kernel == 2 {
        for i in 0..nf {
            let idx = (psi[i] - 1) as usize;
            w[i] = if dist[idx] < rho { rw[idx].sqrt() } else { 0.0 };
        }
    } else {
        for i3 in 0..nf {
            let idx = (psi[i3] - 1) as usize;
            w[i3] = (dist[idx] / rho).sqrt();
        }
        for i3 in 0..nf {
            let idx = (psi[i3] - 1) as usize;
            let t = 1.0 - w[i3] * w[i3] * w[i3];
            w[i3] = (rw[idx] * t * t * t).sqrt();
        }
    }
    if w[idamax1(nf, w) - 1].abs() == 0.0 {
        cb.warn_reals("at ", &q[..dd]);
        cb.warn_reals("radius ", &[rho]);
        cb.warn_code(121);
    }

    // Fill design matrix b(nf, k)
    {
        let (eta, b) = eb.split_at_mut(nf);
        let mut column = 1usize;
        b[..nf].copy_from_slice(&w[..nf]);
        if tdeg >= 1 {
            for j in 0..d {
                if cdeg[j] >= 1 {
                    column += 1;
                    let col_off = (column - 1) * nf;
                    let i5 = q[j];
                    for i3 in 0..nf {
                        let idx = (psi[i3] - 1) as usize;
                        b[col_off + i3] = w[i3] * (x[j * n + idx] - i5);
                    }
                }
            }
        }
        if tdeg >= 2 {
            for j in 0..d {
                if cdeg[j] >= 1 {
                    if cdeg[j] >= 2 {
                        column += 1;
                        let col_off = (column - 1) * nf;
                        let i6 = q[j];
                        for i3 in 0..nf {
                            let idx = (psi[i3] - 1) as usize;
                            let dx = x[j * n + idx] - i6;
                            b[col_off + i3] = w[i3] * dx * dx;
                        }
                    }
                    for jj in (j + 1)..d {
                        if cdeg[jj] >= 1 {
                            column += 1;
                            let col_off = (column - 1) * nf;
                            let i7 = q[j];
                            let i8 = q[jj];
                            for i3 in 0..nf {
                                let idx = (psi[i3] - 1) as usize;
                                b[col_off + i3] = w[i3] * (x[j * n + idx] - i7) * (x[jj * n + idx] - i8);
                            }
                        }
                    }
                }
            }
            *k = column;
        }
        let kk = *k;
        for i3 in 0..nf {
            let idx = (psi[i3] - 1) as usize;
            eta[i3] = w[i3] * y[idx];
        }

        // Equilibrate columns
        for j in 0..kk {
            let col_off = j * nf;
            let mut scal = 0.0;
            for inorm2 in 0..nf {
                scal += b[col_off + inorm2] * b[col_off + inorm2];
            }
            scal = scal.sqrt();
            if scal > 0.0 {
                for inorm2 in 0..nf {
                    b[col_off + inorm2] /= scal;
                }
                colnor[j] = scal;
            } else {
                colnor[j] = 1.0;
            }
        }

        // QR + SVD
        dqrdc_nopivot(b, nf, nf, kk, qraux);
        let eta_in: Vec<f64> = eta[..nf].to_vec();
        {
            let mut out = Qrsl { qy: None, qty: Some(&mut eta[..nf]), b: None, rsd: None, xb: None };
            let _info = dqrsl(b, nf, nf, kk, &qraux[..kk], &eta_in, &mut out, 1000);
        }
    }
    let kk = *k;

    for i9 in 0..kk {
        for i3 in 0..kk {
            u[i9 * 15 + i3] = 0.0;
        }
    }
    // Note: when nf < kk, GNU R's loessf.f:377 accesses b(i, j) and eta(i)
    // across the contiguous (eta, b, ...) workspace in wv. We model those
    // offsets safely with checked indexing into `eb` (defaulting to 0.0 past
    // the slice end) under #[forbid(unsafe_code)].
    for i in 0..kk {
        for j in i..kk {
            u[j * 15 + i] = eb.get(nf + j * nf + i).copied().unwrap_or(0.0);
        }
    }
    let svd_info = dsvdc_sq15(u, kk, sigma, &mut g, e, work);
    if svd_info != 0 {
        cb.warn_code(182);
    }

    *tol = sigma[0] * (100.0 * machep);
    *rcond = (*rcond).min(sigma[kk - 1] / sigma[0]);
    if sigma[kk - 1] <= *tol {
        *sing += 1;
        if *sing == 1 {
            cb.warn_reals("pseudoinverse used at", &q[..d]);
            cb.warn_reals("neighborhood radius", &[rho.sqrt()]);
            cb.warn_reals("reciprocal condition number ", &[*rcond]);
        } else if *sing == 2 {
            cb.warn_reals("There are other near singularities as well.", &[rho]);
        }
    }

    // Compensate for equilibration
    for j in 0..kk {
        let i10 = colnor[j];
        for i3 in 0..kk {
            e[i3 * 15 + j] /= i10;
        }
    }

    // Solve least squares problem
    for j in 0..kk {
        dgamma[j] = if *tol < sigma[j] {
            let mut dot = 0.0;
            for i in 0..kk {
                dot += u[j * 15 + i] * eb.get(i).copied().unwrap_or(0.0);
            }
            dot / sigma[j]
        } else {
            0.0
        };
    }
    for j in 0..=od {
        if j < kk {
            s[j] = ddot_strided(kk, &e[j..], 15, &dgamma[..kk], 1);
        } else {
            s[j] = 0.0;
        }
    }
}

// R: loessf.f:ehg131
#[allow(clippy::too_many_arguments)]
fn ehg131<Cb: LoessCallbacks>(
    x: &[f64],
    y: &[f64],
    rw: &[f64],
    trl: &mut f64,
    diagl: &mut [f64],
    kernel: i32,
    k: &mut usize,
    n: usize,
    d: usize,
    nc: &mut usize,
    ncmax: usize,
    vc: usize,
    nv: &mut usize,
    nvmax: usize,
    nf: usize,
    f: f64,
    a: &mut [i32],
    c: &mut [i32],
    hi: &mut [i32],
    lo: &mut [i32],
    pi: &mut [i32],
    psi: &mut [i32],
    v: &mut [f64],
    vhit: &mut [i32],
    vval: &mut [f64],
    xi: &mut [f64],
    dist: &mut [f64],
    eb: &mut [f64],
    ntol: usize,
    fd: &mut f64,
    w: &mut [f64],
    vval2: &mut [f64],
    rcond: &mut f64,
    sing: &mut i32,
    dd: usize,
    tdeg: i32,
    cdeg: &[i32],
    lq: &mut [i32],
    lf: &mut [f64],
    setlf: bool,
    cb: &mut Cb,
) {
    if d > 8 {
        cb.warn_code(101);
    }
    ehg126(d, n, vc, x, v, nvmax);
    *nv = vc;
    *nc = 1;
    for j in 0..vc {
        c[j] = (j + 1) as i32;
        vhit[j] = 0;
    }
    let mut delta = [0.0_f64; 8];
    for i1 in 0..d {
        delta[i1] = v[i1 * nvmax + (vc - 1)] - v[i1 * nvmax];
    }
    *fd *= dnrm2(d, &delta[..d]);
    for identi in 0..n {
        pi[identi] = (identi + 1) as i32;
    }
    ehg124(1, n, d, n, nv, nc, ncmax, vc, x, pi, a, xi, lo, hi, c, v, vhit, nvmax, ntol, *fd, dd, cb);
    if *trl != 0.0 {
        for v2 in vval2.iter_mut().take((d + 1) * *nv) {
            *v2 = 0.0;
        }
    }
    ehg139(
        v, nvmax, *nv, n, d, nf, f, x, pi, psi, y, rw, trl, kernel, k, dist, eb, d, w, diagl, vval2, *nc, vc, a, xi,
        lo, hi, c, rcond, sing, dd, tdeg, cdeg, lq, lf, setlf, vval, cb,
    );
}

// R: loessf.f:ehg133
#[allow(clippy::too_many_arguments)]
fn ehg133<Cb: LoessCallbacks>(
    d: usize,
    vc: usize,
    nvmax: usize,
    ncmax: usize,
    a: &[i32],
    c: &[i32],
    hi: &[i32],
    lo: &[i32],
    v: &[f64],
    vval: &[f64],
    xi: &[f64],
    m: usize,
    z: &[f64],
    s: &mut [f64],
    cb: &mut Cb,
) {
    let mut delta = [0.0_f64; 8];
    let mut g = vec![[0.0_f64; 9]; vc];
    for i in 0..m {
        for i1 in 0..d {
            delta[i1] = z[i1 * m + i];
        }
        s[i] = ehg128(&delta[..d], d, ncmax, vc, a, xi, lo, hi, c, v, nvmax, vval, &mut g, cb);
    }
}

// R: loessf.f:ehg141
#[allow(clippy::too_many_arguments)]
fn ehg141<Cb: LoessCallbacks>(
    trl: f64,
    n: usize,
    deg: i32,
    k: usize,
    d: usize,
    nsing: i32,
    dk: &mut i32,
    delta1: &mut f64,
    delta2: &mut f64,
    cb: &mut Cb,
) {
    const C: [f64; 48] = [
        0.2971620, 0.3802660, 0.5886043, 0.4263766, 0.3346498, 0.6271053, 0.5241198, 0.3484836, 0.6687687, 0.6338795,
        0.4076457, 0.7207693, 0.1611761, 0.3091323, 0.4401023, 0.2939609, 0.3580278, 0.5555741, 0.3972390, 0.4171278,
        0.6293196, 0.4675173, 0.4699070, 0.6674802, 0.2848308, 0.2254512, 0.2914126, 0.5393624, 0.2517230, 0.3898970,
        0.7603231, 0.2969113, 0.4740130, 0.9664956, 0.3629838, 0.5348889, 0.2075670, 0.2822574, 0.2369957, 0.3911566,
        0.2981154, 0.3623232, 0.5508869, 0.3501989, 0.4371032, 0.7002667, 0.4291632, 0.4930370,
    ];
    if deg == 0 {
        *dk = 1;
    } else if deg == 1 {
        *dk = (d + 1) as i32;
    } else if deg == 2 {
        *dk = (((d + 2) * (d + 1)) / 2) as i32;
    }
    let corx = (k as f64 / n as f64).sqrt();
    let mut z = ((k as f64 / trl).sqrt() - corx) / (1.0 - corx);
    if nsing == 0 && 1.0 < z {
        cb.warn_reals("Chernobyl! trL<k", &[trl]);
    } else if z < 0.0 {
        cb.warn_reals("Chernobyl! trL>n", &[trl]);
    }
    z = z.clamp(0.0, 1.0);
    let c4 = ehg176(z, cb).exp();
    let mut i = 3 * (d.min(4) - 1 + 4 * (deg as usize - 1));
    let (c1, c2, c3) = if d <= 4 {
        (C[i], C[i + 1], C[i + 2])
    } else {
        let df = (d - 4) as f64;
        (C[i] + df * (C[i] - C[i - 3]), C[i + 1] + df * (C[i + 1] - C[i - 2]), C[i + 2] + df * (C[i + 2] - C[i - 1]))
    };
    *delta1 = (n as f64) - trl * (c1 * z.powf(c2) * (1.0 - z).powf(c3) * c4).exp();
    i += 24;
    let (c1, c2, c3) = if d <= 4 {
        (C[i], C[i + 1], C[i + 2])
    } else {
        let df = (d - 4) as f64;
        (C[i] + df * (C[i] - C[i - 3]), C[i + 1] + df * (C[i + 1] - C[i - 2]), C[i + 2] + df * (C[i + 2] - C[i - 1]))
    };
    *delta2 = (n as f64) - trl * (c1 * z.powf(c2) * (1.0 - z).powf(c3) * c4).exp();
}

// R: loessf.f:lowesc
pub fn lowesc(n: usize, l: &mut [f64], ll: &mut [f64], trl: &mut f64, delta1: &mut f64, delta2: &mut f64) {
    if n == 0 {
        *trl = 0.0;
        *delta1 = 0.0;
        *delta2 = 0.0;
        return;
    }
    for i in 0..n {
        l[i * n + i] -= 1.0;
    }
    // Compute the upper triangle of LL = (L - I)(L - I)^T via blocked/SIMD
    // DSYRK (exact IEEE-754 k-order matching ddot_strided).
    robigo_kernels::blas::dsyrk_upper(robigo_numerics::blas::BlasMode::Full, false, n, n, l, n, ll, n, None);
    // Mirror upper triangle to lower triangle in cache-friendly tiles so `ll`
    // is full symmetric as expected by callers.
    const TILE: usize = 32;
    let mut jc = 0;
    while jc < n {
        let j_end = (jc + TILE).min(n);
        let mut ic = 0;
        while ic < j_end {
            let i_end = (ic + TILE).min(n);
            for j in jc..j_end {
                let col_j = j * n;
                let upper_i = i_end.min(j);
                for i in ic..upper_i {
                    ll[i * n + j] = ll[col_j + i];
                }
            }
            ic += TILE;
        }
        jc += TILE;
    }
    let mut tr = 0.0;
    let mut d1 = 0.0;
    for i in 0..n {
        let diag = i * n + i;
        l[diag] += 1.0;
        tr += l[diag];
        d1 += ll[diag];
    }
    *trl = tr;
    *delta1 = d1;
    // Since LL is symmetric, tr(LL^2) = sum_{i,j} LL[i,j]^2 = ||LL||_F^2.
    let mut d2_0 = 0.0;
    let mut d2_1 = 0.0;
    let mut d2_2 = 0.0;
    let mut d2_3 = 0.0;
    let chunks = ll[..n * n].chunks_exact(4);
    let rem = chunks.remainder();
    for c in chunks {
        d2_0 += c[0] * c[0];
        d2_1 += c[1] * c[1];
        d2_2 += c[2] * c[2];
        d2_3 += c[3] * c[3];
    }
    let mut d2 = (d2_0 + d2_1) + (d2_2 + d2_3);
    for &x in rem {
        d2 += x * x;
    }
    *delta2 = d2;
}

// R: loessf.f:ehg169
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn ehg169<Cb: LoessCallbacks>(
    d: usize,
    vc: usize,
    nc: usize,
    _ncmax: usize,
    nv: usize,
    nvmax: usize,
    v: &mut [f64],
    a: &[i32],
    xi: &[f64],
    c: &mut [i32],
    hi: &mut [i32],
    lo: &mut [i32],
    cb: &mut Cb,
) {
    for i in 2..vc {
        let mut j = i - 1;
        for k in 0..d {
            let idx = (j % 2) * (vc - 1);
            v[k * nvmax + (i - 1)] = v[k * nvmax + idx];
            j = ifloor(j as f64 / 2.0) as usize;
        }
    }
    let mut mc = 1usize;
    let mut mv = vc;
    let mut novhit = [-1i32];
    for j in 0..vc {
        c[j] = (j + 1) as i32;
    }
    let mut p = 1usize;
    let mut c_p_buf = vec![0i32; vc];
    let mut c_lo_buf = vec![0i32; vc];
    let mut c_hi_buf = vec![0i32; vc];
    while p <= nc {
        if a[p - 1] != 0 {
            let k = a[p - 1] as usize;
            mc += 1;
            lo[p - 1] = mc as i32;
            let lo_p = mc;
            mc += 1;
            hi[p - 1] = mc as i32;
            let hi_p = mc;
            c_p_buf.copy_from_slice(&c[(p - 1) * vc..p * vc]);
            ehg125(
                p as i32,
                &mut mv,
                v,
                &mut novhit,
                nvmax,
                d,
                k,
                xi[p - 1],
                1usize << (k - 1),
                1usize << (d - k),
                &c_p_buf,
                &mut c_lo_buf,
                &mut c_hi_buf,
                cb,
            );
            c[(lo_p - 1) * vc..lo_p * vc].copy_from_slice(&c_lo_buf);
            c[(hi_p - 1) * vc..hi_p * vc].copy_from_slice(&c_hi_buf);
        }
        p += 1;
    }
    if mc != nc {
        cb.warn_code(193);
    }
    if mv != nv {
        cb.warn_code(193);
    }
}

// R: loessf.f:ehg176
fn ehg176<Cb: LoessCallbacks>(z: f64, cb: &mut Cb) -> f64 {
    const A: [i32; 17] = [1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0];
    const HI: [i32; 17] = [3, 5, 7, 9, 11, 13, 15, 0, 0, 0, 0, 0, 0, 0, 17, 0, 0];
    const LO: [i32; 17] = [2, 4, 6, 8, 10, 12, 14, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0];
    const XI: [f64; 17] =
        [0.3705, 0.2017, 0.5591, 0.1204, 0.2815, 0.4536, 0.7132, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.8751, 0.0, 0.0];
    const C: [i32; 34] =
        [1, 2, 1, 3, 3, 2, 1, 4, 4, 3, 3, 5, 5, 2, 1, 6, 6, 4, 4, 7, 7, 3, 3, 8, 8, 5, 5, 9, 9, 2, 9, 10, 10, 2];
    const V: [f64; 10] = [-5.0e-3, 1.005, 0.3705, 0.2017, 0.5591, 0.1204, 0.2815, 0.4536, 0.7132, 0.8751];
    const VVAL: [f64; 20] = [
        -9.0572e-2, 4.4844, -1.0856e-2, -0.7736, -5.3718e-2, -0.3495, 2.6152e-2, -0.7286, -5.8387e-2, 0.1611,
        9.5807e-2, -0.7978, -3.1926e-2, -0.4457, -6.4170e-2, 3.2813e-2, -2.0636e-2, 0.3350, 4.0172e-2, -4.1032e-2,
    ];
    let mut g = [[0.0_f64; 9]; 2];
    ehg128(&[z], 1, 17, 2, &A, &XI, &LO, &HI, &C, &V, 10, &VVAL, &mut g, cb)
}

// R: loessf.f:lowesa
#[cold]
pub fn lowesa<Cb: LoessCallbacks>(
    trl: f64,
    n: usize,
    d: usize,
    tau: usize,
    nsing: i32,
    delta1: &mut f64,
    delta2: &mut f64,
    cb: &mut Cb,
) {
    let mut dka = 0i32;
    let mut dkb = 0i32;
    let mut d1a = 0.0;
    let mut d1b = 0.0;
    let mut d2a = 0.0;
    let mut d2b = 0.0;
    ehg141(trl, n, 1, tau, d, nsing, &mut dka, &mut d1a, &mut d2a, cb);
    ehg141(trl, n, 2, tau, d, nsing, &mut dkb, &mut d1b, &mut d2b, cb);
    let alpha = (tau as i32 - dka) as f64 / (dkb - dka) as f64;
    *delta1 = (1.0 - alpha) * d1a + alpha * d1b;
    *delta2 = (1.0 - alpha) * d2a + alpha * d2b;
}

// R: loessf.f:ehg191
#[allow(clippy::too_many_arguments)]
fn ehg191<Cb: LoessCallbacks>(
    m: usize,
    z: &[f64],
    l: &mut [f64],
    d: usize,
    n: usize,
    nf: usize,
    nv: usize,
    ncmax: usize,
    vc: usize,
    a: &[i32],
    xi: &[f64],
    lo: &[i32],
    hi: &[i32],
    c: &[i32],
    v: &[f64],
    nvmax: usize,
    vval2: &mut [f64],
    lf: &[f64],
    lq: &mut [i32],
    cb: &mut Cb,
) {
    let mut zi = [0.0_f64; 8];
    let mut g = vec![[0.0_f64; 9]; vc];
    let dp1 = d + 1;
    for j in 1..=n {
        let j_i32 = j as i32;
        vval2[..dp1 * nv].fill(0.0);
        for i in 0..nv {
            let lq1 = lq[i];
            lq[i] = j_i32;
            let mut p = nf;
            while lq[(p - 1) * nvmax + i] != j_i32 {
                p -= 1;
            }
            lq[i] = lq1;
            if lq[(p - 1) * nvmax + i] == j_i32 {
                let lf_off = (p - 1) * (dp1 * nvmax) + i * dp1;
                for i1 in 0..=d {
                    vval2[i * dp1 + i1] = lf[lf_off + i1];
                }
            }
        }
        for i in 0..m {
            for i1 in 0..d {
                zi[i1] = z[i1 * m + i];
            }
            l[(j - 1) * m + i] = ehg128(&zi[..d], d, ncmax, vc, a, xi, lo, hi, c, v, nvmax, vval2, &mut g, cb);
        }
    }
}

// R: loessf.f:ehg196
#[cold]
pub fn ehg196(tau: usize, d: usize, f: f64, trl: &mut f64) {
    let (dka, trla) = ehg197(1, d, f);
    let (dkb, trlb) = ehg197(2, d, f);
    let alpha = (tau as i32 - dka) as f64 / (dkb - dka) as f64;
    *trl = (1.0 - alpha) * trla + alpha * trlb;
}

// R: loessf.f:ehg197
fn ehg197(deg: i32, d: usize, f: f64) -> (i32, f64) {
    let dk = if deg == 1 {
        (d + 1) as i32
    } else if deg == 2 {
        (((d + 2) * (d + 1)) / 2) as i32
    } else {
        0
    };
    let df = d as f64;
    let g1 = (-0.08125 * df + 0.13) * df + 1.05;
    let trl = (dk as f64) * (1.0 + ((g1 - f) / f).max(0.0));
    (dk, trl)
}

// R: loessf.f:ehg192
#[allow(clippy::too_many_arguments)]
fn ehg192(
    y: &[f64],
    d: usize,
    _n: usize,
    nf: usize,
    nv: usize,
    nvmax: usize,
    vval: &mut [f64],
    lf: &[f64],
    lq: &[i32],
) {
    let dp1 = d + 1;
    vval[..dp1 * nv].fill(0.0);
    for i in 0..nv {
        for j in 0..nf {
            let i3 = y[(lq[j * nvmax + i] - 1) as usize];
            let lf_off = j * (dp1 * nvmax) + i * dp1;
            for i1 in 0..=d {
                vval[i * dp1 + i1] += i3 * lf[lf_off + i1];
            }
        }
    }
}

// R: loessf.f:ehg128
#[allow(clippy::too_many_arguments)]
fn ehg128<Cb: LoessCallbacks>(
    z: &[f64],
    d: usize,
    _ncmax: usize,
    vc: usize,
    a: &[i32],
    xi: &[f64],
    lo: &[i32],
    hi: &[i32],
    c: &[i32],
    v: &[f64],
    nvmax: usize,
    vval: &[f64],
    g: &mut [[f64; 9]],
    cb: &mut Cb,
) -> f64 {
    let dp1 = d + 1;
    let mut t = [0usize; 20];
    let mut nt = 1usize;
    t[0] = 1;
    let mut j = 1usize;
    while a[j - 1] != 0 {
        nt += 1;
        let ax = (a[j - 1] - 1) as usize;
        let i1 = if z[ax] <= xi[j - 1] { lo[j - 1] as usize } else { hi[j - 1] as usize };
        if nt >= 20 {
            cb.warn_code(181);
        }
        t[nt - 1] = i1;
        j = i1;
    }

    for i12 in 0..vc {
        let vid = (c[(j - 1) * vc + i12] - 1) as usize;
        for i11 in 0..=d {
            g[i12][i11] = vval[vid * dp1 + i11];
        }
    }

    let mut lg = vc;
    let ll = (c[(j - 1) * vc] - 1) as usize;
    let ur = (c[(j - 1) * vc + (vc - 1)] - 1) as usize;

    for i in (1..=d).rev() {
        let i0 = i - 1;
        let v_ll = v[i0 * nvmax + ll];
        let v_ur = v[i0 * nvmax + ur];
        let h = (z[i0] - v_ll) / (v_ur - v_ll);
        if h < -0.001 {
            cb.warn_reals("eval ", &z[..d]);
            let mut lim = [0.0_f64; 8];
            for kk in 0..d {
                lim[kk] = v[kk * nvmax + ll];
            }
            cb.warn_reals("lowerlimit ", &lim[..d]);
        } else if h > 1.001 {
            cb.warn_reals("eval ", &z[..d]);
            let mut lim = [0.0_f64; 8];
            for kk in 0..d {
                lim[kk] = v[kk * nvmax + ur];
            }
            cb.warn_reals("upperlimit ", &lim[..d]);
        }
        if !(-0.001..=1.001).contains(&h) {
            cb.warn_code(122);
        }
        lg /= 2;
        let phi0 = (1.0 - h) * (1.0 - h) * (1.0 + 2.0 * h);
        let phi1 = h * h * (3.0 - 2.0 * h);
        let psi0 = h * (1.0 - h) * (1.0 - h);
        let psi1 = h * h * (h - 1.0);
        for ig in 0..lg {
            g[ig][0] =
                phi0 * g[ig][0] + phi1 * g[ig + lg][0] + (psi0 * g[ig][i] + psi1 * g[ig + lg][i]) * (v_ur - v_ll);
            for ii in 1..i {
                g[ig][ii] = phi0 * g[ig][ii] + phi1 * g[ig + lg][ii];
            }
        }
    }

    let mut s = g[0][0];

    if d == 2 {
        let hermite = |h: f64| {
            (
                (1.0 - h) * (1.0 - h) * (1.0 + 2.0 * h),
                h * h * (3.0 - 2.0 * h),
                h * (1.0 - h) * (1.0 - h),
                h * h * (h - 1.0),
            )
        };
        let mut g0 = [0.0_f64; 3];
        let mut g1 = [0.0_f64; 3];

        // North
        let mut v0 = v[ll];
        let mut v1 = v[ur];
        let c3 = (c[(j - 1) * vc + 2] - 1) as usize;
        let c4 = (c[(j - 1) * vc + 3] - 1) as usize;
        for i11 in 0..=2 {
            g0[i11] = vval[c3 * dp1 + i11];
            g1[i11] = vval[c4 * dp1 + i11];
        }
        let xibar = v[nvmax + ur];
        let mut m = nt - 1;
        while m > 0 && !(a[t[m - 1] - 1] == 2 && xi[t[m - 1] - 1] == xibar) {
            m -= 1;
        }
        if m >= 1 {
            let mut mm = hi[t[m - 1] - 1] as usize;
            while a[mm - 1] != 0 {
                let ax = (a[mm - 1] - 1) as usize;
                mm = if z[ax] <= xi[mm - 1] { lo[mm - 1] as usize } else { hi[mm - 1] as usize };
            }
            let cm1 = (c[(mm - 1) * vc] - 1) as usize;
            let cm2 = (c[(mm - 1) * vc + 1] - 1) as usize;
            if v0 < v[cm1] {
                v0 = v[cm1];
                for i11 in 0..=2 {
                    g0[i11] = vval[cm1 * dp1 + i11];
                }
            }
            if v[cm2] < v1 {
                v1 = v[cm2];
                for i11 in 0..=2 {
                    g1[i11] = vval[cm2 * dp1 + i11];
                }
            }
        }
        let (phi0, phi1, psi0, psi1) = hermite((z[0] - v0) / (v1 - v0));
        let gn = phi0 * g0[0] + phi1 * g1[0] + (psi0 * g0[1] + psi1 * g1[1]) * (v1 - v0);
        let gpn = phi0 * g0[2] + phi1 * g1[2];

        // South
        let mut v0 = v[ll];
        let mut v1 = v[ur];
        let c1 = (c[(j - 1) * vc] - 1) as usize;
        let c2 = (c[(j - 1) * vc + 1] - 1) as usize;
        for i11 in 0..=2 {
            g0[i11] = vval[c1 * dp1 + i11];
            g1[i11] = vval[c2 * dp1 + i11];
        }
        let xibar = v[nvmax + ll];
        let mut m = nt - 1;
        while m > 0 && !(a[t[m - 1] - 1] == 2 && xi[t[m - 1] - 1] == xibar) {
            m -= 1;
        }
        if m >= 1 {
            let mut mm = lo[t[m - 1] - 1] as usize;
            while a[mm - 1] != 0 {
                let ax = (a[mm - 1] - 1) as usize;
                mm = if z[ax] <= xi[mm - 1] { lo[mm - 1] as usize } else { hi[mm - 1] as usize };
            }
            let cm3 = (c[(mm - 1) * vc + 2] - 1) as usize;
            let cm4 = (c[(mm - 1) * vc + 3] - 1) as usize;
            if v0 < v[cm3] {
                v0 = v[cm3];
                for i11 in 0..=2 {
                    g0[i11] = vval[cm3 * dp1 + i11];
                }
            }
            if v[cm4] < v1 {
                v1 = v[cm4];
                for i11 in 0..=2 {
                    g1[i11] = vval[cm4 * dp1 + i11];
                }
            }
        }
        let (phi0, phi1, psi0, psi1) = hermite((z[0] - v0) / (v1 - v0));
        let gs = phi0 * g0[0] + phi1 * g1[0] + (psi0 * g0[1] + psi1 * g1[1]) * (v1 - v0);
        let gps = phi0 * g0[2] + phi1 * g1[2];

        // East
        let mut v0 = v[nvmax + ll];
        let mut v1 = v[nvmax + ur];
        for i11 in 0..=2 {
            g0[i11] = vval[c2 * dp1 + i11];
            g1[i11] = vval[c4 * dp1 + i11];
        }
        let xibar = v[ur];
        let mut m = nt - 1;
        while m > 0 && !(a[t[m - 1] - 1] == 1 && xi[t[m - 1] - 1] == xibar) {
            m -= 1;
        }
        if m >= 1 {
            let mut mm = hi[t[m - 1] - 1] as usize;
            while a[mm - 1] != 0 {
                let ax = (a[mm - 1] - 1) as usize;
                mm = if z[ax] <= xi[mm - 1] { lo[mm - 1] as usize } else { hi[mm - 1] as usize };
            }
            let cm1 = (c[(mm - 1) * vc] - 1) as usize;
            let cm3 = (c[(mm - 1) * vc + 2] - 1) as usize;
            if v0 < v[nvmax + cm1] {
                v0 = v[nvmax + cm1];
                for i11 in 0..=2 {
                    g0[i11] = vval[cm1 * dp1 + i11];
                }
            }
            if v[nvmax + cm3] < v1 {
                v1 = v[nvmax + cm3];
                for i11 in 0..=2 {
                    g1[i11] = vval[cm3 * dp1 + i11];
                }
            }
        }
        let (phi0, phi1, psi0, psi1) = hermite((z[1] - v0) / (v1 - v0));
        let ge = phi0 * g0[0] + phi1 * g1[0] + (psi0 * g0[2] + psi1 * g1[2]) * (v1 - v0);
        let gpe = phi0 * g0[1] + phi1 * g1[1];

        // West
        let mut v0 = v[nvmax + ll];
        let mut v1 = v[nvmax + ur];
        for i11 in 0..=2 {
            g0[i11] = vval[c1 * dp1 + i11];
            g1[i11] = vval[c3 * dp1 + i11];
        }
        let xibar = v[ll];
        let mut m = nt - 1;
        while m > 0 && !(a[t[m - 1] - 1] == 1 && xi[t[m - 1] - 1] == xibar) {
            m -= 1;
        }
        if m >= 1 {
            let mut mm = lo[t[m - 1] - 1] as usize;
            while a[mm - 1] != 0 {
                let ax = (a[mm - 1] - 1) as usize;
                mm = if z[ax] <= xi[mm - 1] { lo[mm - 1] as usize } else { hi[mm - 1] as usize };
            }
            let cm2 = (c[(mm - 1) * vc + 1] - 1) as usize;
            let cm4 = (c[(mm - 1) * vc + 3] - 1) as usize;
            if v0 < v[nvmax + cm2] {
                v0 = v[nvmax + cm2];
                for i11 in 0..=2 {
                    g0[i11] = vval[cm2 * dp1 + i11];
                }
            }
            if v[nvmax + cm4] < v1 {
                v1 = v[nvmax + cm4];
                for i11 in 0..=2 {
                    g1[i11] = vval[cm4 * dp1 + i11];
                }
            }
        }
        let (phi0, phi1, psi0, psi1) = hermite((z[1] - v0) / (v1 - v0));
        let gw = phi0 * g0[0] + phi1 * g1[0] + (psi0 * g0[2] + psi1 * g1[2]) * (v1 - v0);
        let gpw = phi0 * g0[1] + phi1 * g1[1];

        // NS & EW blending
        let (phi0, phi1, psi0, psi1) = hermite((z[1] - v[nvmax + ll]) / (v[nvmax + ur] - v[nvmax + ll]));
        let sns = phi0 * gs + phi1 * gn + (psi0 * gps + psi1 * gpn) * (v[nvmax + ur] - v[nvmax + ll]);

        let (phi0, phi1, psi0, psi1) = hermite((z[0] - v[ll]) / (v[ur] - v[ll]));
        let sew = phi0 * gw + phi1 * ge + (psi0 * gpw + psi1 * gpe) * (v[ur] - v[ll]);

        s = (sns + sew) - s;
    }

    s
}

// R: loessf.f:ehg136
#[allow(clippy::too_many_arguments)]
fn ehg136<Cb: LoessCallbacks>(
    u: &[f64],
    lm: usize,
    m: usize,
    n: usize,
    d: usize,
    nf: usize,
    f: f64,
    x: &[f64],
    psi: &mut [i32],
    y: &[f64],
    rw: &[f64],
    kernel: i32,
    k: &mut usize,
    dist: &mut [f64],
    eb: &mut [f64],
    od: usize,
    o: &mut [f64],
    ihat: i32,
    w: &mut [f64],
    rcond: &mut f64,
    sing: &mut i32,
    dd: usize,
    tdeg: i32,
    cdeg: &[i32],
    s: &mut [f64],
    cb: &mut Cb,
) {
    if *k > nf.saturating_sub(1) {
        cb.warn_code(104);
    }
    if *k > 15 {
        cb.warn_code(105);
    }
    for identi in 0..n {
        psi[identi] = (identi + 1) as i32;
    }
    let mut sigma = [0.0_f64; 15];
    let mut e_mat = [0.0_f64; 225]; // U in SVD
    let mut g_mat = [0.0_f64; 225]; // V in SVD
    let mut dgamma = [0.0_f64; 15];
    let mut q = [0.0_f64; 8];
    let mut qraux = [0.0_f64; 15];
    let mut work = [0.0_f64; 15];
    let mut tol = 0.0;
    let mut eta_in = vec![0.0_f64; nf];

    let od1 = od + 1;
    for l in 1..=m {
        for i1 in 0..d {
            q[i1] = u[i1 * lm + (l - 1)];
        }
        ehg127(
            &q[..d],
            n,
            d,
            nf,
            f,
            x,
            psi,
            y,
            rw,
            kernel,
            k,
            dist,
            eb,
            od,
            w,
            rcond,
            sing,
            &mut sigma,
            &mut e_mat,
            &mut g_mat,
            &mut dgamma,
            &mut qraux,
            &mut work,
            &mut tol,
            dd,
            tdeg,
            cdeg,
            &mut s[(l - 1) * od1..l * od1],
            cb,
        );
        let kk = *k;
        if ihat == 1 {
            if m != n {
                cb.warn_code(123);
            }
            let mut i = 1usize;
            while (l as i32) != psi[i - 1] {
                i += 1;
                if i >= nf {
                    cb.warn_code(123);
                    break;
                }
            }
            eta_in.fill(0.0);
            if i <= nf {
                eta_in[i - 1] = w[i - 1];
            }
            {
                let (eta, b) = eb.split_at_mut(nf);
                let mut out = Qrsl { qy: None, qty: Some(&mut eta[..nf]), b: None, rsd: None, xb: None };
                let _info = dqrsl(b, nf, nf, kk, &qraux[..kk], &eta_in, &mut out, 1000);
            }
            dgamma[..kk].fill(0.0);
            for j in 0..kk {
                let i2 = eb.get(j).copied().unwrap_or(0.0);
                for i1 in 0..kk {
                    dgamma[i1] += i2 * e_mat[i1 * 15 + j];
                }
            }
            for j in 0..kk {
                if tol < sigma[j] {
                    dgamma[j] /= sigma[j];
                } else {
                    dgamma[j] = 0.0;
                }
            }
            o[l - 1] = ddot_strided(kk, &g_mat, 15, &dgamma[..kk], 1);
        } else if ihat == 2 {
            for i1 in 0..n {
                o[i1 * m + (l - 1)] = 0.0;
            }
            for j in 0..kk {
                eb[..nf].fill(0.0);
                for i1 in 0..kk {
                    if let Some(slot) = eb.get_mut(i1) {
                        *slot = e_mat[j * 15 + i1];
                    }
                }
                eta_in.copy_from_slice(&eb[..nf]);
                {
                    let (eta, b) = eb.split_at_mut(nf);
                    let mut out = Qrsl { qy: Some(&mut eta[..nf]), qty: None, b: None, rsd: None, xb: None };
                    let _info = dqrsl(b, nf, nf, kk, &qraux[..kk], &eta_in, &mut out, 10000);
                }
                let scale = if tol < sigma[j] { 1.0 / sigma[j] } else { 0.0 };
                for i1 in 0..nf {
                    eb[i1] *= scale * w[i1];
                }
                let g1j = g_mat[j * 15];
                for i in 0..nf {
                    let col = (psi[i] - 1) as usize;
                    o[col * m + (l - 1)] += g1j * eb[i];
                }
            }
        }
    }
}

// R: loessf.f:ehg139
#[allow(clippy::too_many_arguments)]
fn ehg139<Cb: LoessCallbacks>(
    v: &[f64],
    nvmax: usize,
    nv: usize,
    n: usize,
    d: usize,
    nf: usize,
    f: f64,
    x: &[f64],
    pi: &[i32],
    psi: &mut [i32],
    y: &[f64],
    rw: &[f64],
    trl: &mut f64,
    kernel: i32,
    k: &mut usize,
    dist: &mut [f64],
    eb: &mut [f64],
    od: usize,
    w: &mut [f64],
    diagl: &mut [f64],
    vval2: &mut [f64],
    ncmax: usize,
    vc: usize,
    a: &[i32],
    xi: &[f64],
    lo: &[i32],
    hi: &[i32],
    c: &[i32],
    rcond: &mut f64,
    sing: &mut i32,
    dd: usize,
    tdeg: i32,
    cdeg: &[i32],
    lq: &mut [i32],
    lf: &mut [f64],
    setlf: bool,
    s: &mut [f64],
    cb: &mut Cb,
) {
    if *k > nf.saturating_sub(1) {
        cb.warn_code(104);
    }
    if *k > 15 {
        cb.warn_code(105);
    }
    let dp1 = d + 1;
    let od1 = od + 1;
    if *trl != 0.0 {
        diagl[..n].fill(0.0);
        vval2[..dp1 * nv].fill(0.0);
    }
    for identi in 0..n {
        psi[identi] = (identi + 1) as i32;
    }

    let mut sigma = [0.0_f64; 15];
    let mut u_mat = [0.0_f64; 225];
    let mut e_mat = [0.0_f64; 225];
    let mut dgamma = [0.0_f64; 15];
    let mut q = [0.0_f64; 8];
    let mut qraux = [0.0_f64; 15];
    let mut work = [0.0_f64; 15];
    let mut z = [0.0_f64; 8];
    let mut leaf = [0usize; 256];
    let mut tol = 0.0;
    let mut phi = vec![0usize; n];
    let mut eta_in = vec![0.0_f64; nf];
    let mut g_scratch = vec![[0.0_f64; 9]; vc];

    for l in 0..nv {
        for i5 in 0..d {
            q[i5] = v[i5 * nvmax + l];
        }
        ehg127(
            &q[..d],
            n,
            d,
            nf,
            f,
            x,
            psi,
            y,
            rw,
            kernel,
            k,
            dist,
            eb,
            od,
            w,
            rcond,
            sing,
            &mut sigma,
            &mut u_mat,
            &mut e_mat,
            &mut dgamma,
            &mut qraux,
            &mut work,
            &mut tol,
            dd,
            tdeg,
            cdeg,
            &mut s[l * od1..(l + 1) * od1],
            cb,
        );
        let kk = *k;
        if *trl != 0.0 {
            phi.fill(0);
            for i in 0..nf {
                phi[(psi[i] - 1) as usize] = i + 1;
            }
            for i5 in 0..d {
                z[i5] = v[i5 * nvmax + l];
            }
            let nleaf = ehg137(&z[..d], &mut leaf, d, a, xi, lo, hi, cb);
            for &lf_cell in leaf.iter().take(nleaf) {
                let lo_c = lo[lf_cell - 1] as usize;
                let hi_c = hi[lf_cell - 1] as usize;
                for ii in lo_c..=hi_c {
                    let p_ii = pi[ii - 1];
                    let i = phi[(p_ii - 1) as usize];
                    if i != 0 {
                        if psi[i - 1] != p_ii {
                            cb.warn_code(194);
                        }
                        eta_in.fill(0.0);
                        eta_in[i - 1] = w[i - 1];
                        {
                            let (eta, b) = eb.split_at_mut(nf);
                            let mut out = Qrsl { qy: None, qty: Some(&mut eta[..nf]), b: None, rsd: None, xb: None };
                            let _info = dqrsl(b, nf, nf, kk, &qraux[..kk], &eta_in, &mut out, 1000);
                        }
                        for j in 0..kk {
                            dgamma[j] = if tol < sigma[j] {
                                let mut dot = 0.0;
                                for i5 in 0..kk {
                                    dot += u_mat[j * 15 + i5] * eb.get(i5).copied().unwrap_or(0.0);
                                }
                                dot / sigma[j]
                            } else {
                                0.0
                            };
                        }
                        for j in 0..dp1 {
                            vval2[l * dp1 + j] =
                                if j < kk { ddot_strided(kk, &e_mat[j..], 15, &dgamma[..kk], 1) } else { 0.0 };
                        }
                        let row = (p_ii - 1) as usize;
                        for i5 in 0..d {
                            z[i5] = x[i5 * n + row];
                        }
                        let term = ehg128(&z[..d], d, ncmax, vc, a, xi, lo, hi, c, v, nvmax, vval2, &mut g_scratch, cb);
                        diagl[row] += term;
                        for i5 in 0..dp1 {
                            vval2[l * dp1 + i5] = 0.0;
                        }
                    }
                }
            }
        }
        if setlf {
            if kk < d + 1 {
                cb.warn_code(196);
            }
            for i5 in 0..nf {
                lq[i5 * nvmax + l] = psi[i5];
            }
            for i6 in 0..nf {
                let lf_off = i6 * (dp1 * nvmax) + l * dp1;
                for i5 in 0..dp1 {
                    lf[lf_off + i5] = 0.0;
                }
            }
            for j in 0..kk {
                eb[..nf].fill(0.0);
                for i5 in 0..kk {
                    if let Some(slot) = eb.get_mut(i5) {
                        *slot = u_mat[j * 15 + i5];
                    }
                }
                eta_in.copy_from_slice(&eb[..nf]);
                {
                    let (eta, b) = eb.split_at_mut(nf);
                    let mut out = Qrsl { qy: Some(&mut eta[..nf]), qty: None, b: None, rsd: None, xb: None };
                    let _info = dqrsl(b, nf, nf, kk, &qraux[..kk], &eta_in, &mut out, 10000);
                }
                let scale = if tol < sigma[j] { 1.0 / sigma[j] } else { 0.0 };
                for i5 in 0..nf {
                    eb[i5] *= scale * w[i5];
                }
                for i in 0..nf {
                    let i7 = eb[i];
                    let lf_off = i * (dp1 * nvmax) + l * dp1;
                    for i5 in 0..dp1 {
                        if i5 < kk {
                            lf[lf_off + i5] += e_mat[j * 15 + i5] * i7;
                        } else {
                            lf[lf_off + i5] = 0.0;
                        }
                    }
                }
            }
        }
    }

    if *trl != 0.0 {
        if n == 0 {
            *trl = 0.0;
        } else {
            let mut acc = diagl[n - 1];
            for i2 in (0..(n - 1)).rev() {
                acc += diagl[i2];
            }
            *trl = acc;
        }
    }
}

// R: loessf.f:lowesd
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn lowesd<Cb: LoessCallbacks>(
    iv: &mut [i32],
    liv: usize,
    lv: usize,
    v: &mut [f64],
    d: usize,
    n: usize,
    f: f64,
    ideg: i32,
    nf: usize,
    nvmax: usize,
    setlf: bool,
    cb: &mut Cb,
) {
    iv[27] = 171;
    iv[1] = d as i32;
    iv[2] = n as i32;
    let vc = 1usize << d;
    iv[3] = vc as i32;
    if !(0.0 < f) {
        cb.warn_code(120);
    }
    iv[18] = nf as i32;
    iv[19] = 1;
    let i1 = match ideg {
        0 => 1,
        1 => (d + 1) as i32,
        2 => (((d + 2) * (d + 1)) / 2) as i32,
        _ => 0,
    };
    iv[28] = i1;
    iv[20] = 1;
    iv[13] = nvmax as i32;
    let ncmax = nvmax;
    iv[16] = ncmax as i32;
    iv[29] = 0;
    iv[31] = ideg;
    if !(0..=2).contains(&ideg) {
        cb.warn_code(195);
    }
    iv[32] = d as i32;
    for slot in iv.iter_mut().take(49).skip(40) {
        *slot = ideg;
    }
    iv[6] = 50;
    iv[7] = iv[6] + ncmax as i32;
    iv[8] = iv[7] + (vc * ncmax) as i32;
    iv[9] = iv[8] + ncmax as i32;
    iv[21] = iv[9] + ncmax as i32;
    let j = (iv[21] - 1) as usize;
    for i in 0..n {
        iv[j + i] = (i + 1) as i32;
    }
    iv[22] = iv[21] + n as i32;
    iv[24] = iv[22] + nvmax as i32;
    iv[26] = if setlf { iv[24] + (nvmax * nf) as i32 } else { iv[24] };
    let bound = (iv[26] as usize) + n;
    if bound - 1 > liv {
        cb.warn_code(102);
    }
    iv[10] = 50;
    iv[12] = iv[10] + (nvmax * d) as i32;
    iv[11] = iv[12] + ((d + 1) * nvmax) as i32;
    iv[14] = iv[11] + ncmax as i32;
    iv[15] = iv[14] + n as i32;
    iv[17] = iv[15] + nf as i32;
    iv[23] = iv[17] + iv[28] * (nf as i32);
    iv[33] = iv[23] + ((d + 1) * nvmax) as i32;
    iv[25] = if setlf { iv[33] + ((d + 1) * nvmax * nf) as i32 } else { iv[33] };
    let bound_v = (iv[25] as usize) + nf;
    if bound_v - 1 > lv {
        cb.warn_code(103);
    }
    v[0] = f;
    v[1] = 0.05;
    v[2] = 0.0;
    v[3] = 1.0;
}

// R: loessf.f:lowesb
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn lowesb<Cb: LoessCallbacks>(
    xx: &[f64],
    yy: &[f64],
    ww: &[f64],
    diagl: &mut [f64],
    infl: bool,
    iv: &mut [i32],
    wv: &mut [f64],
    cb: &mut Cb,
) {
    if iv[27] == 173 {
        cb.warn_code(174);
    }
    if iv[27] != 172 && iv[27] != 171 {
        cb.warn_code(171);
    }
    iv[27] = 173;
    let mut trl = if infl { 1.0 } else { 0.0 };
    let setlf = iv[26] != iv[24];

    let d = iv[1] as usize;
    let n = iv[2] as usize;
    let vc = iv[3] as usize;
    let mut nc = iv[4] as usize;
    let mut nv = iv[5] as usize;
    let nvmax = iv[13] as usize;
    let ncmax = iv[16] as usize;
    let nf = iv[18] as usize;
    let kernel = iv[19];
    let mut k = iv[28] as usize;
    let mut sing = iv[29];
    let tdeg = iv[31];
    let dd = iv[32] as usize;
    let mut cdeg = [0i32; 8];
    cdeg.copy_from_slice(&iv[40..48]);

    let f = wv[0];
    let ntol = ifloor((n as f64) * wv[1]).max(0) as usize;
    let mut fd = wv[2];
    let mut rcond = wv[3];

    // Extract disjoint mutable sub-slices from iv and wv (using exact 1-based offsets from lowesd).
    let o_a = (iv[6] - 1) as usize;
    let o_c = (iv[7] - 1) as usize;
    let o_hi = (iv[8] - 1) as usize;
    let o_lo = (iv[9] - 1) as usize;
    let o_pi = (iv[21] - 1) as usize;
    let o_vhit = (iv[22] - 1) as usize;
    let o_lq = (iv[24] - 1) as usize;
    let o_psi = (iv[26] - 1) as usize;

    let o_v = (iv[10] - 1) as usize;
    let o_vval = (iv[12] - 1) as usize;
    let o_xi = (iv[11] - 1) as usize;
    let o_dist = (iv[14] - 1) as usize;
    let o_eta = (iv[15] - 1) as usize;
    let o_vval2 = (iv[23] - 1) as usize;
    let o_lf = (iv[33] - 1) as usize;
    let o_w = (iv[25] - 1) as usize;

    // Order in iv: o_a <= o_c <= o_hi <= o_lo <= o_pi <= o_vhit <= o_lq <= o_psi
    let (_, iv_rest) = iv.split_at_mut(o_a);
    let (a, iv_rest) = iv_rest.split_at_mut(o_c - o_a);
    let (c, iv_rest) = iv_rest.split_at_mut(o_hi - o_c);
    let (hi, iv_rest) = iv_rest.split_at_mut(o_lo - o_hi);
    let (lo, iv_rest) = iv_rest.split_at_mut(o_pi - o_lo);
    let (pi, iv_rest) = iv_rest.split_at_mut(o_vhit - o_pi);
    let (vhit, iv_rest) = iv_rest.split_at_mut(o_lq - o_vhit);
    let (lq, psi) = iv_rest.split_at_mut(o_psi - o_lq);

    // Order in wv: o_v <= o_vval <= o_xi <= o_dist <= o_eta <= o_b <= o_vval2 <= o_lf <= o_w
    let (_, wv_rest) = wv.split_at_mut(o_v);
    let (v, wv_rest) = wv_rest.split_at_mut(o_vval - o_v);
    let (vval, wv_rest) = wv_rest.split_at_mut(o_xi - o_vval);
    let (xi, wv_rest) = wv_rest.split_at_mut(o_dist - o_xi);
    let (dist, wv_rest) = wv_rest.split_at_mut(o_eta - o_dist);
    let (eb, wv_rest) = wv_rest.split_at_mut(o_vval2 - o_eta);
    let (vval2, wv_rest) = wv_rest.split_at_mut(o_lf - o_vval2);
    let (lf, w) = wv_rest.split_at_mut(o_w - o_lf);

    ehg131(
        xx, yy, ww, &mut trl, diagl, kernel, &mut k, n, d, &mut nc, ncmax, vc, &mut nv, nvmax, nf, f, a, c, hi, lo, pi,
        psi, v, vhit, vval, xi, dist, eb, ntol, &mut fd, w, vval2, &mut rcond, &mut sing, dd, tdeg, &cdeg, lq, lf,
        setlf, cb,
    );

    iv[4] = nc as i32;
    iv[5] = nv as i32;
    iv[28] = k as i32;
    iv[29] = sing;
    wv[2] = fd;
    wv[3] = rcond;

    if (nvmax as f64) < (nv as f64) + (vc as f64) / 2.0 {
        cb.warn_ints("k-d tree limited by memory; nvmax=", &[nvmax as i32]);
    } else if ncmax < nc + 2 {
        cb.warn_ints("k-d tree limited by memory. ncmax=", &[ncmax as i32]);
    }
}

// R: loessf.f:lowese
#[cold]
pub fn lowese<Cb: LoessCallbacks>(iv: &[i32], wv: &[f64], m: usize, z: &[f64], s: &mut [f64], cb: &mut Cb) {
    if iv[27] == 172 {
        cb.warn_code(172);
    }
    if iv[27] != 173 {
        cb.warn_code(173);
    }
    let d = iv[1] as usize;
    let vc = iv[3] as usize;
    let nvmax = iv[13] as usize;
    let ncmax = iv[16] as usize;
    ehg133(
        d,
        vc,
        nvmax,
        ncmax,
        &iv[(iv[6] - 1) as usize..],
        &iv[(iv[7] - 1) as usize..],
        &iv[(iv[8] - 1) as usize..],
        &iv[(iv[9] - 1) as usize..],
        &wv[(iv[10] - 1) as usize..],
        &wv[(iv[12] - 1) as usize..],
        &wv[(iv[11] - 1) as usize..],
        m,
        z,
        s,
        cb,
    );
}

// R: loessf.f:lowesf
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn lowesf<Cb: LoessCallbacks>(
    xx: &[f64],
    yy: &[f64],
    ww: &[f64],
    iv: &mut [i32],
    wv: &mut [f64],
    m: usize,
    z: &[f64],
    l: &mut [f64],
    ihat: i32,
    s: &mut [f64],
    cb: &mut Cb,
) {
    if !(171..=174).contains(&iv[27]) {
        cb.warn_code(171);
    }
    iv[27] = 172;
    if iv[13] < iv[18] {
        cb.warn_code(186);
    }

    let d = iv[1] as usize;
    let n = iv[2] as usize;
    let nf = iv[18] as usize;
    let kernel = iv[19];
    let mut k = iv[28] as usize;
    let mut sing = iv[29];
    let tdeg = iv[31];
    let dd = iv[32] as usize;
    let mut cdeg = [0i32; 8];
    cdeg.copy_from_slice(&iv[40..48]);

    let f = wv[0];
    let mut rcond = wv[3];

    let o_psi = (iv[21] - 1) as usize;
    let o_dist = (iv[14] - 1) as usize;
    let o_eta = (iv[15] - 1) as usize;
    let o_w = (iv[25] - 1) as usize;

    let (_, wv_rest) = wv.split_at_mut(o_dist);
    let (dist, wv_rest) = wv_rest.split_at_mut(o_eta - o_dist);
    let (eb, w) = wv_rest.split_at_mut(o_w - o_eta);

    ehg136(
        z,
        m,
        m,
        n,
        d,
        nf,
        f,
        xx,
        &mut iv[o_psi..],
        yy,
        ww,
        kernel,
        &mut k,
        dist,
        eb,
        0,
        l,
        ihat,
        w,
        &mut rcond,
        &mut sing,
        dd,
        tdeg,
        &cdeg,
        s,
        cb,
    );

    iv[28] = k as i32;
    iv[29] = sing;
    wv[3] = rcond;
}

// R: loessf.f:lowesl
pub fn lowesl<Cb: LoessCallbacks>(iv: &mut [i32], wv: &mut [f64], m: usize, z: &[f64], l: &mut [f64], cb: &mut Cb) {
    if iv[27] == 172 {
        cb.warn_code(172);
    }
    if iv[27] != 173 {
        cb.warn_code(173);
    }
    if iv[25] == iv[33] {
        cb.warn_code(175);
    }

    let d = iv[1] as usize;
    let n = iv[2] as usize;
    let vc = iv[3] as usize;
    let nv = iv[5] as usize;
    let nvmax = iv[13] as usize;
    let ncmax = iv[16] as usize;
    let nf = iv[18] as usize;

    let o_a = (iv[6] - 1) as usize;
    let o_c = (iv[7] - 1) as usize;
    let o_hi = (iv[8] - 1) as usize;
    let o_lo = (iv[9] - 1) as usize;
    let o_lq = (iv[24] - 1) as usize;

    let o_v = (iv[10] - 1) as usize;
    let o_xi = (iv[11] - 1) as usize;
    let o_vval2 = (iv[23] - 1) as usize;
    let o_lf = (iv[33] - 1) as usize;

    let (iv_ro, lq) = iv.split_at_mut(o_lq);
    let (wv_ro, wv_rest) = wv.split_at_mut(o_vval2);
    let (vval2, lf) = wv_rest.split_at_mut(o_lf - o_vval2);

    ehg191(
        m,
        z,
        l,
        d,
        n,
        nf,
        nv,
        ncmax,
        vc,
        &iv_ro[o_a..],
        &wv_ro[o_xi..],
        &iv_ro[o_lo..],
        &iv_ro[o_hi..],
        &iv_ro[o_c..],
        &wv_ro[o_v..],
        nvmax,
        vval2,
        lf,
        lq,
        cb,
    );
}

// R: loessf.f:lowesr
#[cold]
pub fn lowesr<Cb: LoessCallbacks>(yy: &[f64], iv: &[i32], wv: &mut [f64], cb: &mut Cb) {
    if iv[27] == 172 {
        cb.warn_code(172);
    }
    if iv[27] != 173 {
        cb.warn_code(173);
    }
    let d = iv[1] as usize;
    let n = iv[2] as usize;
    let nv = iv[5] as usize;
    let nvmax = iv[13] as usize;
    let nf = iv[18] as usize;
    let o_vval = (iv[12] - 1) as usize;
    let o_lf = (iv[33] - 1) as usize;
    let o_lq = (iv[24] - 1) as usize;

    let (_, wv_rest) = wv.split_at_mut(o_vval);
    let (vval, lf) = wv_rest.split_at_mut(o_lf - o_vval);
    ehg192(yy, d, n, nf, nv, nvmax, vval, lf, &iv[o_lq..]);
}

// R: loessf.f:lowesw
#[cold]
pub fn lowesw(res: &[f64], n: usize, rw: &mut [f64], pi: &mut [i32]) {
    for i in 0..n {
        rw[i] = res[i].abs();
        pi[i] = (i + 1) as i32;
    }
    let nh = (ifloor(n as f64 / 2.0) + 1) as usize;
    ehg106(1, n, nh, rw, pi);
    let cmad = if (n - nh) + 1 < nh {
        ehg106(1, nh - 1, nh - 1, rw, pi);
        3.0 * (rw[(pi[nh - 1] - 1) as usize] + rw[(pi[nh - 2] - 1) as usize])
    } else {
        6.0 * rw[(pi[nh - 1] - 1) as usize]
    };
    let rsmall = f64::MIN_POSITIVE;
    if cmad < rsmall {
        rw[..n].fill(1.0);
    } else {
        for r in rw.iter_mut().take(n) {
            if cmad * 0.999 < *r {
                *r = 0.0;
            } else if cmad * 0.001 < *r {
                let t = 1.0 - (*r / cmad) * (*r / cmad);
                *r = t * t;
            } else {
                *r = 1.0;
            }
        }
    }
}

// R: loessf.f:lowesp
#[cold]
pub fn lowesp(n: usize, y: &[f64], yhat: &[f64], pwgts: &[f64], rwgts: &[f64], pi: &mut [i32], ytilde: &mut [f64]) {
    for i in 0..n {
        ytilde[i] = (y[i] - yhat[i]).abs() * pwgts[i].sqrt();
        pi[i] = (i + 1) as i32;
    }
    let m = (ifloor(n as f64 / 2.0) + 1) as usize;
    ehg106(1, n, m, ytilde, pi);
    let mad = if (n - m) + 1 < m {
        ehg106(1, m - 1, m - 1, ytilde, pi);
        (ytilde[(pi[m - 2] - 1) as usize] + ytilde[(pi[m - 1] - 1) as usize]) / 2.0
    } else {
        ytilde[(pi[m - 1] - 1) as usize]
    };
    let mut c = (6.0 * mad) * (6.0 * mad) / 5.0;
    for i in 0..n {
        let diff = y[i] - yhat[i];
        ytilde[i] = (1.0 - (diff * diff * pwgts[i]) / c) * rwgts[i].sqrt();
    }
    let i4 = if n == 0 {
        0.0
    } else {
        let mut acc = ytilde[n - 1];
        for i2 in (0..(n - 1)).rev() {
            acc += ytilde[i2];
        }
        acc
    };
    c = (n as f64) / i4;
    for i in 0..n {
        ytilde[i] = yhat[i] + (c * rwgts[i]) * (y[i] - yhat[i]);
    }
}

// R: loessf.f:ehg124
#[allow(clippy::too_many_arguments)]
fn ehg124<Cb: LoessCallbacks>(
    ll: usize,
    uu: usize,
    d: usize,
    n: usize,
    nv: &mut usize,
    nc: &mut usize,
    ncmax: usize,
    vc: usize,
    x: &[f64],
    pi: &mut [i32],
    a: &mut [i32],
    xi: &mut [f64],
    lo: &mut [i32],
    hi: &mut [i32],
    c: &mut [i32],
    v: &mut [f64],
    vhit: &mut [i32],
    nvmax: usize,
    fc: usize,
    fd: f64,
    dd: usize,
    cb: &mut Cb,
) {
    let mut p = 1usize;
    let mut l = ll;
    let mut u = uu;
    lo[0] = l as i32;
    hi[0] = u as i32;

    let mut diag = [0.0_f64; 8];
    let mut sigma = [0.0_f64; 8];
    let mut c_p_buf = vec![0i32; vc];
    let mut c_lo_buf = vec![0i32; vc];
    let mut c_hi_buf = vec![0i32; vc];

    while p <= *nc {
        let c1_p = (c[(p - 1) * vc] - 1) as usize;
        let cvc_p = (c[(p - 1) * vc + (vc - 1)] - 1) as usize;
        for i4 in 0..dd {
            diag[i4] = v[i4 * nvmax + cvc_p] - v[i4 * nvmax + c1_p];
        }
        let mut diam = 0.0;
        for &dg in diag.iter().take(dd) {
            diam += dg * dg;
        }
        diam = diam.sqrt();

        let mut leaf =
            u < l || (u - l) < fc || diam <= fd || ncmax < *nc + 2 || (nvmax as f64) < (*nv as f64) + (vc as f64) / 2.0;

        let mut k = 0usize;
        let mut m = 0usize;
        if !leaf {
            ehg129(l, u, dd, x, pi, n, &mut sigma[..dd]);
            k = idamax1(dd, &sigma[..dd]);
            m = (l + u) / 2;
            let xk = &x[(k - 1) * n..k * n];
            ehg106(l, u, m, xk, pi);

            let mut offset: isize = 0;
            loop {
                let mo = m as isize + offset;
                if mo >= u as isize || mo < l as isize {
                    break;
                }
                let mo_u = mo as usize;
                let (lower, check, upper) = if offset < 0 { (l, mo_u, mo_u) } else { (mo_u + 1, mo_u + 1, u) };
                ehg106(lower, upper, check, xk, pi);
                if xk[(pi[mo_u - 1] - 1) as usize] == xk[(pi[mo_u] - 1) as usize] {
                    offset = -offset;
                    if offset >= 0 {
                        offset += 1;
                    }
                } else {
                    m = mo_u;
                    break;
                }
            }
            let x_mid = xk[(pi[m - 1] - 1) as usize];
            if v[(k - 1) * nvmax + c1_p] == x_mid || v[(k - 1) * nvmax + cvc_p] == x_mid {
                leaf = true;
            }
        }

        if leaf {
            a[p - 1] = 0;
        } else {
            a[p - 1] = k as i32;
            xi[p - 1] = x[(k - 1) * n + (pi[m - 1] - 1) as usize];
            *nc += 1;
            let lo_p = *nc;
            lo[p - 1] = lo_p as i32;
            lo[lo_p - 1] = l as i32;
            hi[lo_p - 1] = m as i32;

            *nc += 1;
            let hi_p = *nc;
            hi[p - 1] = hi_p as i32;
            lo[hi_p - 1] = (m + 1) as i32;
            hi[hi_p - 1] = u as i32;

            c_p_buf.copy_from_slice(&c[(p - 1) * vc..p * vc]);
            ehg125(
                p as i32,
                nv,
                v,
                vhit,
                nvmax,
                d,
                k,
                xi[p - 1],
                1usize << (k - 1),
                1usize << (d - k),
                &c_p_buf,
                &mut c_lo_buf,
                &mut c_hi_buf,
                cb,
            );
            c[(lo_p - 1) * vc..lo_p * vc].copy_from_slice(&c_lo_buf);
            c[(hi_p - 1) * vc..hi_p * vc].copy_from_slice(&c_hi_buf);
        }

        p += 1;
        if p <= *nc {
            l = lo[p - 1] as usize;
            u = hi[p - 1] as usize;
        }
    }
}

// R: loessf.f:ehg129
fn ehg129(l: usize, u: usize, d: usize, x: &[f64], pi: &[i32], n: usize, sigma: &mut [f64]) {
    let machin = f64::MAX;
    for k in 0..d {
        let mut alpha = machin;
        let mut beta = -machin;
        for i in l..=u {
            let t = x[k * n + (pi[i - 1] - 1) as usize];
            alpha = alpha.min(t);
            beta = beta.max(t);
        }
        sigma[k] = beta - alpha;
    }
}

// R: loessf.f:ehg137
#[allow(clippy::too_many_arguments)]
fn ehg137<Cb: LoessCallbacks>(
    z: &[f64],
    leaf: &mut [usize; 256],
    _d: usize,
    a: &[i32],
    xi: &[f64],
    lo: &[i32],
    hi: &[i32],
    cb: &mut Cb,
) -> usize {
    let mut pstack = [0usize; 20];
    let mut stackt = 0usize;
    let mut p = 1usize;
    let mut nleaf = 0usize;
    while p > 0 {
        if a[p - 1] == 0 {
            nleaf += 1;
            leaf[nleaf - 1] = p;
            if stackt >= 1 {
                p = pstack[stackt - 1];
                stackt -= 1;
            } else {
                p = 0;
            }
        } else {
            let ax = (a[p - 1] - 1) as usize;
            if z[ax] == xi[p - 1] {
                stackt += 1;
                if stackt > 20 {
                    cb.warn_code(187);
                }
                pstack[stackt - 1] = hi[p - 1] as usize;
                p = lo[p - 1] as usize;
            } else if z[ax] <= xi[p - 1] {
                p = lo[p - 1] as usize;
            } else {
                p = hi[p - 1] as usize;
            }
        }
    }
    if nleaf > 256 {
        cb.warn_code(185);
    }
    nleaf
}

#[cfg(test)]
mod lowesc_tests {
    use super::{ddot_strided, lowesc};

    fn lowesc_ref(n: usize, l: &mut [f64], ll: &mut [f64]) -> (f64, f64, f64) {
        for i in 0..n {
            l[i * n + i] -= 1.0;
        }
        for i in 0..n {
            for j in 0..=i {
                ll[j * n + i] = ddot_strided(n, &l[i..], n, &l[j..], n);
            }
        }
        for i in 0..n {
            for j in (i + 1)..n {
                ll[j * n + i] = ll[i * n + j];
            }
        }
        for i in 0..n {
            l[i * n + i] += 1.0;
        }
        let mut trl = 0.0;
        let mut d1 = 0.0;
        for i in 0..n {
            trl += l[i * n + i];
            d1 += ll[i * n + i];
        }
        let mut d2 = 0.0;
        for i in 0..n {
            d2 += ddot_strided(n, &ll[i..], n, &ll[i * n..], 1);
        }
        (trl, d1, d2)
    }

    #[test]
    fn lowesc_matches_reference_across_sizes() {
        for &n in &[0usize, 1, 2, 5, 31, 32, 33, 65] {
            let mut l1: Vec<f64> = (0..n * n).map(|i| ((i * 17 + 3) % 29) as f64 / 13.0 - 0.5).collect();
            let mut l2 = l1.clone();
            let mut ll1 = vec![0.0; n * n];
            let mut ll2 = vec![0.0; n * n];
            let (mut tr1, mut d1_1, mut d2_1) = (0.0, 0.0, 0.0);
            lowesc(n, &mut l1, &mut ll1, &mut tr1, &mut d1_1, &mut d2_1);
            let (tr2, d1_2, d2_2) = lowesc_ref(n, &mut l2, &mut ll2);
            assert_eq!(l1, l2, "L not restored identically for n={n}");
            for i in 0..n * n {
                assert!((ll1[i] - ll2[i]).abs() <= 1e-12, "LL mismatch at {i} for n={n}: {} vs {}", ll1[i], ll2[i]);
            }
            assert!((tr1 - tr2).abs() <= 1e-12, "trl mismatch for n={n}");
            assert!((d1_1 - d1_2).abs() <= 1e-12, "delta1 mismatch for n={n}");
            assert!((d2_1 - d2_2).abs() <= 1e-10 * d2_2.abs().max(1.0), "delta2 mismatch for n={n}: {d2_1} vs {d2_2}");
        }
    }
}
