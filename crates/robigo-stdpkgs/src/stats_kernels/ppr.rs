//! Pure-Rust port of GNU R 4.6.2's `src/library/stats/src/ppr.f`.
//!
//! Projection Pursuit Regression (`setppr`, `smart`, `pppred`) and
//! Friedman's SuperSmoother (`setsmu`, `supsmu`).
//!
//! Fortran `COMMON` blocks (`/pprpar/`, `/pprz01/`, `/spsmooth/`, `/spans/`,
//! `/consts/`) are replaced by explicit per-isolate parameter structs
//! [`PprParams`] and [`SupsmuParams`].

use crate::stats_kernels::splines::{SplinesCallbacks, rbart};

/// Callbacks for PPR / SuperSmoother trace output and user-interrupt checks.
pub trait PprCallbacks: SplinesCallbacks {
    /// Called at each term in `subfit` (`rchkusr`); return `true` to abort on interrupt.
    fn check_interrupt(&mut self) -> bool {
        false
    }
    /// Called in `smooth` when `trace` is true (`smoothprt`).
    fn smooth_prt(&mut self, _span: f64, _iper: i32, _var: f64, _cvar: f64) {}
    /// Called in `splineAA` when `ier > 0` (`intpr("spline(.) TROUBLE:", ...)`).
    fn spline_trouble(&mut self, _ier: i32) {}
    /// Called in `splineAA` when `trace` is true (`splineprt`).
    fn spline_prt(&mut self, _df: f64, _gcvpen: f64, _ismethod: i32, _lambda: f64, _edf: f64) {}
}

/// Default no-op callbacks for PPR / SuperSmoother.
#[derive(Default, Debug, Clone, Copy)]
pub struct NoopPprCallbacks;
impl SplinesCallbacks for NoopPprCallbacks {}
impl PprCallbacks for NoopPprCallbacks {}

/// State replacing Fortran `/spans/`, `/consts/`, and `/spsmooth/` COMMON blocks.
// R: ppr.f:bksupsmu, ppr.f:bkppr
#[derive(Debug, Clone, Copy)]
pub struct SupsmuParams {
    pub spans: [f64; 3],
    pub big: f64,
    pub sml: f64,
    pub eps: f64,
    pub df: f64,
    pub gcvpen: f64,
    pub ismethod: i32,
    pub trace: bool,
}

impl Default for SupsmuParams {
    fn default() -> Self {
        Self {
            spans: [0.05, 0.2, 0.5],
            big: 1.0e20,
            sml: 1.0e-7,
            eps: 1.0e-3,
            df: 4.0,
            gcvpen: 1.0,
            ismethod: 0,
            trace: false,
        }
    }
}

/// State replacing Fortran `/pprpar/`, `/pprz01/`, and `/spsmooth/` COMMON blocks.
// R: ppr.f:bkppr
#[derive(Debug, Clone, Copy)]
pub struct PprParams {
    pub ifl: i32,
    pub lf: i32,
    pub span: f64,
    pub alpha: f64,
    pub big: f64,
    pub conv: f64,
    pub maxit: i32,
    pub mitone: i32,
    pub cutmin: f64,
    pub fdel: f64,
    pub cjeps: f64,
    pub mitcj: i32,
    pub supsmu: SupsmuParams,
}

impl Default for PprParams {
    fn default() -> Self {
        Self {
            ifl: 6,
            lf: 2,
            span: 0.0,
            alpha: 0.0,
            big: 1.0e20,
            conv: 0.005,
            maxit: 20,
            mitone: 20,
            cutmin: 0.1,
            fdel: 0.02,
            cjeps: 0.001,
            mitcj: 1,
            supsmu: SupsmuParams::default(),
        }
    }
}

/// Set PPR parameters (`ppr.f:setppr`).
// R: ppr.f:setppr
#[cold]
pub fn setppr(params: &mut PprParams, span1: f64, alpha1: f64, optlevel: i32, ism: i32, df1: f64, gcvpen1: f64) {
    params.span = span1;
    params.lf = optlevel;
    params.alpha = alpha1;
    if ism >= 0 {
        params.supsmu.ismethod = ism;
        params.supsmu.trace = false;
    } else {
        params.supsmu.ismethod = -(ism + 1);
        params.supsmu.trace = true;
    }
    params.supsmu.df = df1;
    params.supsmu.gcvpen = gcvpen1;
}

/// Set SuperSmoother parameters (`ppr.f:setsmu`).
// R: ppr.f:setsmu
#[cold]
pub fn setsmu(params: &mut SupsmuParams, tr: i32) {
    params.ismethod = 0;
    params.trace = tr != 0;
}

/// Fit a Projection Pursuit Regression model (`ppr.f:smart`).
///
/// Returns `Err("br is too large")` if `pprder` hits the PR#13517 sanity check.
// R: ppr.f:smart
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn smart<Cb: PprCallbacks>(
    m: usize,
    mu: usize,
    p: usize,
    q: usize,
    n: usize,
    w: &[f64],
    x: &[f64],
    y: &[f64],
    ww: &[f64],
    smod: &mut [f64],
    sp: &mut [f64],
    dp: &mut [f64],
    edf: &mut [f64],
    params: &mut PprParams,
    cb: &mut Cb,
) -> Result<(), &'static str> {
    smod[0] = m as f64;
    smod[1] = p as f64;
    smod[2] = q as f64;
    smod[3] = n as f64;

    // Partition smod (1-based offsets converted to 0-based):
    // flm: smod[4]
    // yb:  smod[5 .. 5 + q]
    // ys:  smod[5 + q]
    // a:   smod[6 + q .. 6 + q + p*m]
    // b:   smod[6 + q + p*m .. 6 + q + m*(p+q)]
    // f:   smod[6 + q + m*(p+q) .. 6 + q + m*(p+q+n)]
    // t:   smod[6 + q + m*(p+q+n) .. 6 + q + m*(p+q+2*n)]
    // asr: smod[6 + q + m*(p+q+2*n) ..]
    let (_, rest) = smod.split_at_mut(4);
    let (flm_sl, rest) = rest.split_at_mut(1);
    let (yb, rest) = rest.split_at_mut(q);
    let (ys_sl, rest) = rest.split_at_mut(1);
    let (a, rest) = rest.split_at_mut(p * m);
    let (b, rest) = rest.split_at_mut(q * m);
    let (f, rest) = rest.split_at_mut(n * m);
    let (t, asr) = rest.split_at_mut(n * m);

    // Partition sp:
    // r:  sp[0 .. q*n]
    // sc: sp[q*n .. n*(q+15)]
    // bt: sp[n*(q+15) .. n*(q+15) + q]
    // g:  sp[n*(q+15) + q ..]
    let (r, rest_sp) = sp.split_at_mut(q * n);
    let (sc, rest_sp) = rest_sp.split_at_mut(15 * n);
    let (bt, g) = rest_sp.split_at_mut(q);

    smart1(
        m,
        mu,
        p,
        q,
        n,
        w,
        x,
        y,
        ww,
        yb,
        &mut ys_sl[0],
        a,
        b,
        f,
        t,
        asr,
        r,
        sc,
        bt,
        g,
        dp,
        &mut flm_sl[0],
        edf,
        params,
        cb,
    )
}

// R: ppr.f:smart1
#[allow(clippy::too_many_arguments)]
fn smart1<Cb: PprCallbacks>(
    m: usize,
    mu: usize,
    p: usize,
    q: usize,
    n: usize,
    w: &[f64],
    x: &[f64],
    y: &[f64],
    ww: &[f64],
    yb: &mut [f64],
    ys: &mut f64,
    a: &mut [f64],
    b: &mut [f64],
    f: &mut [f64],
    t: &mut [f64],
    asr: &mut [f64],
    r: &mut [f64],
    sc: &mut [f64],
    bt: &mut [f64],
    g: &mut [f64],
    dp: &mut [f64],
    flm: &mut f64,
    edf: &mut [f64],
    params: &mut PprParams,
    cb: &mut Cb,
) -> Result<(), &'static str> {
    let mut sw = 0.0;
    for &wj in w.iter().take(n) {
        sw += wj;
    }
    for j in 0..n {
        for i in 0..q {
            r[j * q + i] = y[j * q + i];
        }
    }
    for i in 0..q {
        let mut s = 0.0;
        for j in 0..n {
            s += w[j] * r[j * q + i];
        }
        yb[i] = s / sw;
    }
    for j in 0..n {
        for i in 0..q {
            r[j * q + i] -= yb[i];
        }
    }
    *ys = 0.0;
    for i in 0..q {
        let mut s = 0.0;
        for j in 0..n {
            s += w[j] * r[j * q + i] * r[j * q + i];
        }
        *ys += ww[i] * s / sw;
    }
    if *ys <= 0.0 {
        return Ok(());
    }
    *ys = ys.sqrt();
    let inv_ys = 1.0 / *ys;
    for j in 0..n {
        for i in 0..q {
            r[j * q + i] *= inv_ys;
        }
    }

    let mut lm = 0usize;
    subfit(m, p, q, n, w, sw, x, r, ww, &mut lm, a, b, f, t, asr, sc, bt, g, dp, edf, params, cb)?;
    if params.lf <= 0 {
        *flm = lm as f64;
        return Ok(());
    }
    fulfit(lm, params.lf, p, q, n, w, sw, x, r, ww, a, b, f, t, asr, sc, bt, g, dp, edf, params, cb)?;

    loop {
        for l in 0..lm {
            sc[l] = (l + 1) as f64 + 0.1;
            let mut s = 0.0;
            for i in 0..q {
                s += ww[i] * b[l * q + i].abs();
            }
            sc[n + l] = -s;
        }
        {
            let (sc1, sc2_rest) = sc.split_at_mut(n);
            ppr_sort(sc2_rest, sc1, 1, lm);
        }
        for j in 0..n {
            for i in 0..q {
                r[j * q + i] = y[j * q + i];
            }
        }
        for i in 0..q {
            for j in 0..n {
                r[j * q + i] -= yb[i];
                let mut s = 0.0;
                for l in 0..lm {
                    s += b[l * q + i] * f[l * n + j];
                }
                r[j * q + i] = r[j * q + i] / *ys - s;
            }
        }
        if lm <= mu {
            break;
        }
        let l = sc[lm - 1] as usize; // 1-based
        let mut asr1 = 0.0;
        for j in 0..n {
            for i in 0..q {
                r[j * q + i] += b[(l - 1) * q + i] * f[(l - 1) * n + j];
                let rij = r[j * q + i];
                asr1 += w[j] * ww[i] * rij * rij;
            }
        }
        asr1 /= sw;
        asr[0] = asr1;
        if l < lm {
            for i in 0..p {
                a[(l - 1) * p + i] = a[(lm - 1) * p + i];
            }
            for i in 0..q {
                b[(l - 1) * q + i] = b[(lm - 1) * q + i];
            }
            for j in 0..n {
                f[(l - 1) * n + j] = f[(lm - 1) * n + j];
                t[(l - 1) * n + j] = t[(lm - 1) * n + j];
            }
        }
        lm -= 1;
        fulfit(lm, params.lf, p, q, n, w, sw, x, r, ww, a, b, f, t, asr, sc, bt, g, dp, edf, params, cb)?;
    }

    *flm = lm as f64;
    Ok(())
}

// R: ppr.f:subfit
#[allow(clippy::too_many_arguments)]
fn subfit<Cb: PprCallbacks>(
    m: usize,
    p: usize,
    q: usize,
    n: usize,
    w: &[f64],
    sw: f64,
    x: &[f64],
    r: &mut [f64],
    ww: &[f64],
    lm: &mut usize,
    a: &mut [f64],
    b: &mut [f64],
    f: &mut [f64],
    t: &mut [f64],
    asr: &mut [f64],
    sc: &mut [f64],
    bt: &mut [f64],
    g: &mut [f64],
    dp: &mut [f64],
    edf: &mut [f64],
    params: &mut PprParams,
    cb: &mut Cb,
) -> Result<(), &'static str> {
    asr[0] = params.big;
    *lm = 0;
    for _l in 1..=m {
        if cb.check_interrupt() {
            return Err("interrupted");
        }
        *lm += 1;
        let asrold = asr[0];
        let lm0 = *lm - 1;
        newb(*lm, q, ww, b, params.big);
        onetrm(
            0,
            p,
            q,
            n,
            w,
            sw,
            x,
            r,
            ww,
            &mut a[lm0 * p..(lm0 + 1) * p],
            &mut b[lm0 * q..(lm0 + 1) * q],
            &mut f[lm0 * n..(lm0 + 1) * n],
            &mut t[lm0 * n..(lm0 + 1) * n],
            &mut asr[0],
            sc,
            g,
            dp,
            &mut edf[0],
            params,
            cb,
        )?;
        for j in 0..n {
            for i in 0..q {
                r[j * q + i] -= b[lm0 * q + i] * f[lm0 * n + j];
            }
        }
        if *lm == 1 {
            continue;
        }
        if params.lf > 0 {
            if *lm == m {
                return Ok(());
            }
            let iflsv = params.ifl;
            params.ifl = 0;
            fulfit(*lm, 1, p, q, n, w, sw, x, r, ww, a, b, f, t, asr, sc, bt, g, dp, edf, params, cb)?;
            params.ifl = iflsv;
        }
        if asr[0] <= 0.0 || (asrold - asr[0]) / asrold < params.conv {
            return Ok(());
        }
    }
    Ok(())
}

// R: ppr.f:fulfit
#[allow(clippy::too_many_arguments)]
fn fulfit<Cb: PprCallbacks>(
    lm: usize,
    lbf: i32,
    p: usize,
    q: usize,
    n: usize,
    w: &[f64],
    sw: f64,
    x: &[f64],
    r: &mut [f64],
    ww: &[f64],
    a: &mut [f64],
    b: &mut [f64],
    f: &mut [f64],
    t: &mut [f64],
    asr: &mut [f64],
    sc: &mut [f64],
    bt: &mut [f64],
    g: &mut [f64],
    dp: &mut [f64],
    edf: &mut [f64],
    params: &mut PprParams,
    cb: &mut Cb,
) -> Result<(), &'static str> {
    if lbf <= 0 {
        return Ok(());
    }
    let mut asri = asr[0];
    let fsv = params.cutmin;
    let isv = params.mitone;
    if lbf < 3 {
        params.cutmin = 1.0;
        params.mitone = lbf - 1;
    }
    let mut iter = 0i32;

    loop {
        let asrold = asri;
        iter += 1;
        for lp in 0..lm {
            for i in 0..q {
                bt[i] = b[lp * q + i];
            }
            for i in 0..p {
                g[2 * p + i] = a[lp * p + i];
            }
            for j in 0..n {
                for i in 0..q {
                    r[j * q + i] += bt[i] * f[lp * n + j];
                }
            }

            {
                let (sc_13, sc_1415) = sc.split_at_mut(13 * n);
                let (sc_14, sc_15) = sc_1415.split_at_mut(n);
                let (g_12, g_3) = g.split_at_mut(2 * p);
                onetrm(
                    1,
                    p,
                    q,
                    n,
                    w,
                    sw,
                    x,
                    r,
                    ww,
                    &mut g_3[..p],
                    bt,
                    sc_14,
                    &mut sc_15[..n],
                    &mut asri,
                    sc_13,
                    g_12,
                    dp,
                    &mut edf[lp],
                    params,
                    cb,
                )?;
            }

            if asri < asrold {
                for i in 0..q {
                    b[lp * q + i] = bt[i];
                }
                for i in 0..p {
                    a[lp * p + i] = g[2 * p + i];
                }
                for j in 0..n {
                    f[lp * n + j] = sc[13 * n + j];
                    t[lp * n + j] = sc[14 * n + j];
                }
            } else {
                asri = asrold;
            }
            for j in 0..n {
                for i in 0..q {
                    r[j * q + i] -= b[lp * q + i] * f[lp * n + j];
                }
            }
        }
        if !(iter <= params.maxit && asri > 0.0 && (asrold - asri) / asrold >= params.conv) {
            break;
        }
    }

    params.cutmin = fsv;
    params.mitone = isv;
    if params.ifl > 0 {
        asr[lm] = asri;
        asr[0] = asri;
    }
    Ok(())
}

// R: ppr.f:onetrm
#[allow(clippy::too_many_arguments)]
fn onetrm<Cb: PprCallbacks>(
    jfl: i32,
    p: usize,
    q: usize,
    n: usize,
    w: &[f64],
    sw: f64,
    x: &[f64],
    y: &[f64],
    ww: &[f64],
    a: &mut [f64],
    b: &mut [f64],
    f: &mut [f64],
    t: &mut [f64],
    asr: &mut f64,
    sc: &mut [f64],
    g: &mut [f64],
    dp: &mut [f64],
    edf: &mut f64,
    params: &PprParams,
    cb: &mut Cb,
) -> Result<(), &'static str> {
    let mut iter = 0i32;
    *asr = params.big;
    loop {
        iter += 1;
        let asrold = *asr;
        for j in 0..n {
            let mut s = 0.0;
            for i in 0..q {
                s += ww[i] * b[i] * y[j * q + i];
            }
            sc[12 * n + j] = s;
        }
        {
            let (sc_12, sc_13) = sc.split_at_mut(12 * n);
            oneone(jfl.max(iter - 1), p, n, w, sw, &sc_13[..n], x, a, f, t, asr, sc_12, g, dp, edf, params, cb)?;
        }
        for i in 0..q {
            let mut s = 0.0;
            for j in 0..n {
                s += w[j] * y[j * q + i] * f[j];
            }
            b[i] = s / sw;
        }
        *asr = 0.0;
        for i in 0..q {
            let mut s = 0.0;
            for j in 0..n {
                let d = y[j * q + i] - b[i] * f[j];
                s += w[j] * d * d;
            }
            *asr += ww[i] * s / sw;
        }
        if !(q != 1 && iter <= params.maxit && *asr > 0.0 && (asrold - *asr) / asrold >= params.conv) {
            break;
        }
    }
    Ok(())
}

// R: ppr.f:oneone
#[allow(clippy::too_many_arguments)]
fn oneone<Cb: PprCallbacks>(
    ist: i32,
    p: usize,
    n: usize,
    w: &[f64],
    sw: f64,
    y: &[f64],
    x: &[f64],
    a: &mut [f64],
    f: &mut [f64],
    t: &mut [f64],
    asr: &mut f64,
    sc: &mut [f64],
    g: &mut [f64],
    dp: &mut [f64],
    edf: &mut f64,
    params: &PprParams,
    cb: &mut Cb,
) -> Result<(), &'static str> {
    let sml = 1.0 / params.big;
    if ist <= 0 {
        if p <= 1 {
            a[0] = 1.0;
        }
        for j in 0..n {
            sc[n + j] = 1.0;
        }
        pprdir(p, n, w, sw, y, x, &sc[n..2 * n], a, dp, params);
    }
    let mut s = 0.0;
    for i in 0..p {
        g[i] = 0.0;
        s += a[i] * a[i];
    }
    s = 1.0 / s.sqrt();
    for ai in a.iter_mut().take(p) {
        *ai *= s;
    }

    let mut iter = 0i32;
    *asr = params.big;
    let mut cut = 1.0;

    'outer: loop {
        iter += 1;
        let asrold = *asr;

        let s_new = loop {
            let mut norm2 = 0.0;
            for i in 0..p {
                let gi2 = a[i] + g[i];
                g[p + i] = gi2;
                norm2 += gi2 * gi2;
            }
            let inv_norm = 1.0 / norm2.sqrt();
            for i in 0..p {
                g[p + i] *= inv_norm;
            }
            for j in 0..n {
                sc[j] = (j + 1) as f64 + 0.1;
                let mut dot = 0.0;
                for i in 0..p {
                    dot += g[p + i] * x[j * p + i];
                }
                sc[10 * n + j] = dot;
            }
            {
                let (sc_first, sc_rest) = sc.split_at_mut(10 * n);
                ppr_sort(&mut sc_rest[..n], &mut sc_first[..n], 1, n);
            }
            for j in 0..n {
                let k = sc[j] as usize - 1;
                sc[n + j] = y[k];
                sc[2 * n + j] = w[k].max(sml);
            }
            {
                let (_, rest) = sc.split_at_mut(n);
                let (sc2, rest) = rest.split_at_mut(n);
                let (sc3, rest) = rest.split_at_mut(n);
                let (sc4_10, rest) = rest.split_at_mut(7 * n);
                let (sc11, sc12) = rest.split_at_mut(n);
                supsmu(
                    n,
                    sc11,
                    sc2,
                    sc3,
                    1,
                    params.span,
                    params.alpha,
                    &mut sc12[..n],
                    sc4_10,
                    edf,
                    &params.supsmu,
                    cb,
                );
            }
            let mut s_cur = 0.0;
            for j in 0..n {
                let diff = sc[n + j] - sc[11 * n + j];
                s_cur += sc[2 * n + j] * diff * diff;
            }
            s_cur /= sw;
            if s_cur < *asr {
                break s_cur;
            }
            cut *= 0.5;
            if cut < params.cutmin {
                break 'outer;
            }
            for i in 0..p {
                g[i] *= cut;
            }
        };

        *asr = s_new;
        cut = 1.0;
        a[..p].copy_from_slice(&g[p..2 * p]);
        for j in 0..n {
            let k = sc[j] as usize - 1;
            t[k] = sc[10 * n + j];
            f[k] = sc[11 * n + j];
        }
        if *asr <= 0.0 || (asrold - *asr) / asrold < params.conv {
            break;
        }
        if iter > params.mitone || p <= 1 {
            break;
        }

        {
            let (_, rest) = sc.split_at_mut(2 * n);
            let (sc3, rest) = rest.split_at_mut(n);
            let (sc4, rest) = rest.split_at_mut(n);
            let (sc5_7, rest) = rest.split_at_mut(6 * n);
            let (sc11, sc12) = rest.split_at_mut(n);
            pprder(n, sc11, &sc12[..n], sc3, params.fdel, sc4, sc5_7)?;
        }
        for j in 0..n {
            let k = sc[j] as usize - 1;
            sc[4 * n + j] = y[j] - f[j];
            sc[5 * n + k] = sc[3 * n + j];
        }
        pprdir(p, n, w, sw, &sc[4 * n..5 * n], x, &sc[5 * n..6 * n], &mut g[..p], dp, params);
    }

    let mut mean = 0.0;
    for j in 0..n {
        mean += w[j] * f[j];
    }
    mean /= sw;
    let mut v = 0.0;
    for j in 0..n {
        f[j] -= mean;
        v += w[j] * f[j] * f[j];
    }
    if v > 0.0 {
        let inv_std = 1.0 / (v / sw).sqrt();
        for fj in f.iter_mut().take(n) {
            *fj *= inv_std;
        }
    }
    Ok(())
}

// R: ppr.f:pprdir
#[allow(clippy::too_many_arguments)]
fn pprdir(
    p: usize,
    n: usize,
    w: &[f64],
    sw: f64,
    r: &[f64],
    x: &[f64],
    d: &[f64],
    e: &mut [f64],
    g: &mut [f64],
    params: &PprParams,
) {
    for i in 0..p {
        let mut s = 0.0;
        for j in 0..n {
            s += w[j] * d[j] * x[j * p + i];
        }
        e[i] = s / sw;
    }
    let mut k = 0usize;
    let m1 = p * (p + 1) / 2;
    let m2 = m1 + p;
    for j in 0..p {
        let mut s = 0.0;
        for l in 0..n {
            s += w[l] * r[l] * (d[l] * x[l * p + j] - e[j]);
        }
        g[m1 + j] = s / sw;
        for i in 0..=j {
            let mut s2 = 0.0;
            for l in 0..n {
                s2 += w[l] * (d[l] * x[l * p + i] - e[i]) * (d[l] * x[l * p + j] - e[j]);
            }
            g[k] = s2 / sw;
            k += 1;
        }
    }
    {
        let (g_mat, rest) = g.split_at_mut(m1);
        let (c_vec, rest) = rest.split_at_mut(p);
        let (x_vec, sc_work) = rest.split_at_mut(p);
        ppconj(p, g_mat, c_vec, x_vec, params.cjeps, params.mitcj, sc_work);
    }
    e[..p].copy_from_slice(&g[m2..m2 + p]);
}

// R: ppr.f:ppconj
fn ppconj(p: usize, g: &[f64], c: &[f64], x: &mut [f64], eps: f64, maxit: i32, sc: &mut [f64]) {
    for i in 0..p {
        x[i] = 0.0;
        sc[p + i] = 0.0;
    }
    let mut nit = 0i32;
    loop {
        nit += 1;
        let mut h = 0.0;
        let mut beta = 0.0;
        for i in 1..=p {
            let i0 = i - 1;
            sc[3 * p + i0] = x[i0];
            let mut s = g[i * (i - 1) / 2 + i - 1] * x[i0];
            for j in 1..i {
                s += g[i * (i - 1) / 2 + j - 1] * x[j - 1];
            }
            for j in (i + 1)..=p {
                s += g[j * (j - 1) / 2 + i - 1] * x[j - 1];
            }
            sc[i0] = s - c[i0];
            h += sc[i0] * sc[i0];
        }
        if h <= 0.0 {
            return;
        }
        for _iter in 0..p {
            for i in 0..p {
                sc[p + i] = beta * sc[p + i] - sc[i];
            }
            let mut t = 0.0;
            for i in 1..=p {
                let i0 = i - 1;
                let mut s = g[i * (i - 1) / 2 + i - 1] * sc[p + i0];
                for j in 1..i {
                    s += g[i * (i - 1) / 2 + j - 1] * sc[p + j - 1];
                }
                for j in (i + 1)..=p {
                    s += g[j * (j - 1) / 2 + i - 1] * sc[p + j - 1];
                }
                sc[2 * p + i0] = s;
                t += s * sc[p + i0];
            }
            let alpha = h / t;
            let mut s = 0.0;
            for i in 0..p {
                x[i] += alpha * sc[p + i];
                sc[i] += alpha * sc[2 * p + i];
                s += sc[i] * sc[i];
            }
            if s <= 0.0 {
                break;
            }
            beta = s / h;
            h = s;
        }
        let mut s: f64 = 0.0;
        for i in 0..p {
            s = s.max((x[i] - sc[3 * p + i]).abs());
        }
        if !(s >= eps && nit < maxit) {
            break;
        }
    }
}

// R: ppr.f:pprder
fn pprder(
    n: usize,
    x: &[f64],
    s: &[f64],
    w: &[f64],
    fdel: f64,
    d: &mut [f64],
    sc: &mut [f64],
) -> Result<(), &'static str> {
    if x[n - 1] <= x[0] {
        d[..n].fill(0.0);
        return Ok(());
    }
    let mut i = (n / 4).max(1);
    let mut j = (3 * i).min(n);
    let mut scale = x[j - 1] - x[i - 1];
    while scale <= 0.0 {
        if j < n {
            j += 1;
        }
        if i > 1 {
            i -= 1;
        }
        scale = x[j - 1] - x[i - 1];
    }
    let del = fdel * scale * 2.0;
    sc[..n].copy_from_slice(&x[..n]);
    sc[n..2 * n].copy_from_slice(&s[..n]);
    sc[2 * n..3 * n].copy_from_slice(&w[..n]);
    {
        let (sc1, rest) = sc.split_at_mut(n);
        let (sc2, sc3) = rest.split_at_mut(n);
        pool(n, sc1, sc2, &mut sc3[..n], del);
    }

    let mut bl = 0usize;
    let mut el = 0usize;
    let mut bc = 0usize;
    let mut ec = 0usize;
    let mut er = 0usize;

    loop {
        let br = er + 1;
        er = br;
        while er < n && sc[br - 1] == sc[er] {
            er += 1;
        }
        if br == 1 {
            bl = br;
            el = er;
            continue;
        }
        if bc == 0 {
            bc = br;
            ec = er;
            let slope = (sc[n + bc - 1] - sc[n + bl - 1]) / (sc[bc - 1] - sc[bl - 1]);
            for dj in d.iter_mut().take(el).skip(bl - 1) {
                *dj = slope;
            }
            continue;
        }
        if br > n {
            return Err("br is too large");
        }
        let slope_c = (sc[n + br - 1] - sc[n + bl - 1]) / (sc[br - 1] - sc[bl - 1]);
        for dj in d.iter_mut().take(ec).skip(bc - 1) {
            *dj = slope_c;
        }
        if er == n {
            let slope_r = (sc[n + br - 1] - sc[n + bc - 1]) / (sc[br - 1] - sc[bc - 1]);
            for dj in d.iter_mut().take(er).skip(br - 1) {
                *dj = slope_r;
            }
            break;
        }
        bl = bc;
        el = ec;
        bc = br;
        ec = er;
    }
    Ok(())
}

// R: ppr.f:pool
fn pool(n: usize, x: &mut [f64], y: &mut [f64], w: &mut [f64], del: f64) {
    let mut eb = 0usize;
    while eb < n {
        let mut bb = eb + 1;
        eb = bb;
        while eb < n && x[bb - 1] == x[eb] {
            eb += 1;
        }
        if eb < n && x[eb] - x[eb - 1] < del {
            let br = eb + 1;
            let mut er = br;
            while er < n && x[er] == x[br - 1] {
                er += 1;
            }
            if er < n && (x[er] - x[er - 1]) < (x[eb] - x[eb - 1]) {
                continue;
            }
            eb = er;
            let pw = w[bb - 1] + w[eb - 1];
            let px = (x[bb - 1] * w[bb - 1] + x[eb - 1] * w[eb - 1]) / pw;
            let py = (y[bb - 1] * w[bb - 1] + y[eb - 1] * w[eb - 1]) / pw;
            for i in (bb - 1)..eb {
                x[i] = px;
                y[i] = py;
                w[i] = pw;
            }
        }
        while bb > 1 && x[bb - 1] - x[bb - 2] < del {
            let el = bb - 1;
            let mut bl = el;
            while bl > 1 && x[bl - 2] == x[el - 1] {
                bl -= 1;
            }
            bb = bl;
            let pw = w[bb - 1] + w[eb - 1];
            let px = (x[bb - 1] * w[bb - 1] + x[eb - 1] * w[eb - 1]) / pw;
            let py = (y[bb - 1] * w[bb - 1] + y[eb - 1] * w[eb - 1]) / pw;
            for i in (bb - 1)..eb {
                x[i] = px;
                y[i] = py;
                w[i] = pw;
            }
        }
    }
}

// R: ppr.f:newb
fn newb(lm: usize, q: usize, ww: &[f64], b: &mut [f64], big: f64) {
    let sml = 1.0 / big;
    let col = (lm - 1) * q;
    if q == 1 {
        b[col] = 1.0;
        return;
    }
    if lm == 1 {
        for i in 0..q {
            b[col + i] = (i + 1) as f64;
        }
        return;
    }
    let lm1 = lm - 1;
    let mut t = 0.0;
    for i in 0..q {
        let mut s = 0.0;
        for l in 0..lm1 {
            s += b[l * q + i].abs();
        }
        b[col + i] = s;
        t += s;
    }
    for i in 0..q {
        b[col + i] = ww[i] * (t - b[col + i]);
    }
    let l1 = lm.saturating_sub(q);
    for l in l1..lm1 {
        let mut s = 0.0;
        let mut tt = 0.0;
        for i in 0..q {
            s += ww[i] * b[col + i] * b[l * q + i];
            tt += ww[i] * b[l * q + i] * b[l * q + i];
        }
        s /= tt.sqrt();
        for i in 0..q {
            b[col + i] -= s * b[l * q + i];
        }
    }
    for i in 1..q {
        if (b[col + i - 1] - b[col + i]).abs() > sml {
            return;
        }
    }
    for i in 0..q {
        b[col + i] = (i + 1) as f64;
    }
}

// R: ppr.f:fsort
fn fsort(mu: usize, n: usize, f: &mut [f64], t: &mut [f64], sp: &mut [f64]) {
    let (sp1, sp2) = sp.split_at_mut(n);
    for l in 0..mu {
        let col = l * n;
        for j in 0..n {
            sp1[j] = (j + 1) as f64 + 0.1;
            sp2[j] = f[col + j];
        }
        ppr_sort(&mut t[col..col + n], sp1, 1, n);
        for j in 0..n {
            let k = sp1[j] as usize - 1;
            f[col + j] = sp2[k];
        }
    }
}

/// Predict from a fitted PPR model (`ppr.f:pppred`).
// R: ppr.f:pppred
#[cold]
pub fn pppred(np: usize, x: &[f64], smod: &mut [f64], y: &mut [f64], sc: &mut [f64]) {
    let m = (smod[0] + 0.1) as usize;
    let p = (smod[1] + 0.1) as usize;
    let q = (smod[2] + 0.1) as usize;
    let n = (smod[3] + 0.1) as usize;
    let mu = (smod[4] + 0.1) as usize;
    let ys = smod[q + 5];
    let ja0 = q + 6;
    let jb0 = ja0 + p * m;
    let jf0 = jb0 + m * q;
    let jt0 = jf0 + n * m;

    {
        let (_, rest) = smod.split_at_mut(jf0);
        let (f_sl, t_sl) = rest.split_at_mut(n * m);
        fsort(mu, n, f_sl, t_sl, sc);
    }

    for inp in 0..np {
        let mut ja = ja0;
        let mut jb = jb0;
        let mut jf = jf0;
        let mut jt = jt0;
        for i in 0..q {
            y[i * np + inp] = 0.0;
        }
        for _l in 0..mu {
            let mut s = 0.0;
            for j in 0..p {
                s += smod[ja + j] * x[j * np + inp];
            }
            let t_val = if s <= smod[jt] {
                smod[jf]
            } else if s >= smod[jt + n - 1] {
                smod[jf + n - 1]
            } else {
                let mut low = 0usize;
                let mut high = n + 1;
                loop {
                    if low + 1 >= high {
                        let jfl = jf + low - 1;
                        let jfh = jf + high - 1;
                        let jtl = jt + low - 1;
                        let jth = jt + high - 1;
                        break smod[jfl] + (smod[jfh] - smod[jfl]) * (s - smod[jtl]) / (smod[jth] - smod[jtl]);
                    }
                    let place = (low + high) / 2;
                    let t_mid = smod[jt + place - 1];
                    if s == t_mid {
                        break smod[jf + place - 1];
                    }
                    if s < t_mid {
                        high = place;
                    } else {
                        low = place;
                    }
                }
            };
            for i in 0..q {
                y[i * np + inp] += smod[jb + i] * t_val;
            }
            ja += p;
            jb += q;
            jf += n;
            jt += n;
        }
        for i in 0..q {
            y[i * np + inp] = ys * y[i * np + inp] + smod[i + 5];
        }
    }
}

/// Friedman's SuperSmoother (`ppr.f:supsmu`).
// R: ppr.f:supsmu
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn supsmu<Cb: PprCallbacks>(
    n: usize,
    x: &[f64],
    y: &[f64],
    w: &[f64],
    iper: i32,
    span: f64,
    alpha: f64,
    smo: &mut [f64],
    sc: &mut [f64],
    edf: &mut f64,
    params: &SupsmuParams,
    cb: &mut Cb,
) {
    if n == 0 {
        return;
    }
    if x[n - 1] <= x[0] {
        let mut sy = 0.0;
        let mut sw = 0.0;
        for j in 0..n {
            sy += w[j] * y[j];
            sw += w[j];
        }
        let a = if sw > 0.0 { sy / sw } else { 0.0 };
        smo[..n].fill(a);
        return;
    }

    if params.ismethod != 0 {
        spline_aa(n, x, y, w, smo, edf, params, cb);
        return;
    }

    let mut i = (n / 4).max(1);
    let mut j = (3 * i).min(n);
    let mut scale = x[j - 1] - x[i - 1];
    while scale <= 0.0 {
        if j < n {
            j += 1;
        }
        if i > 1 {
            i -= 1;
        }
        scale = x[j - 1] - x[i - 1];
    }
    let vsmlsq = (params.eps * scale) * (params.eps * scale);
    let mut jper = iper;
    if iper == 2 && (x[0] < 0.0 || x[n - 1] > 1.0) {
        jper = 1;
    }
    if !(1..=2).contains(&jper) {
        jper = 1;
    }
    if span > 0.0 {
        smooth(n, x, y, w, span, jper, vsmlsq, smo, &mut sc[..n], params, cb);
        return;
    }

    let mut h = vec![0.0_f64; n];
    for idx in 0..3 {
        let (sc_before, sc_rest) = sc.split_at_mut(6 * n);
        let c1 = 2 * idx * n;
        let c2 = (2 * idx + 1) * n;
        smooth(n, x, y, w, params.spans[idx], jper, vsmlsq, &mut sc_before[c1..c1 + n], &mut sc_rest[..n], params, cb);
        smooth(n, x, &sc_rest[..n], w, params.spans[1], -jper, vsmlsq, &mut sc_before[c2..c2 + n], &mut h, params, cb);
    }

    for j in 0..n {
        let mut resmin = params.big;
        for idx in 0..3 {
            let val = sc[(2 * idx + 1) * n + j];
            if val < resmin {
                resmin = val;
                sc[6 * n + j] = params.spans[idx];
            }
        }
        let sc6 = sc[5 * n + j];
        if alpha > 0.0 && alpha <= 10.0 && resmin < sc6 && resmin > 0.0 {
            sc[6 * n + j] += (params.spans[2] - sc[6 * n + j]) * (resmin / sc6).max(params.sml).powf(10.0 - alpha);
        }
    }

    {
        let (sc_before, sc7) = sc.split_at_mut(6 * n);
        smooth(n, x, &sc7[..n], w, params.spans[1], -jper, vsmlsq, &mut sc_before[n..2 * n], &mut h, params, cb);
    }

    for j in 0..n {
        let mut s2 = sc[n + j];
        if s2 <= params.spans[0] {
            s2 = params.spans[0];
        }
        if s2 >= params.spans[2] {
            s2 = params.spans[2];
        }
        sc[n + j] = s2;
        let f = s2 - params.spans[1];
        if f < 0.0 {
            let ff = -f / (params.spans[1] - params.spans[0]);
            sc[3 * n + j] = (1.0 - ff) * sc[2 * n + j] + ff * sc[j];
        } else {
            let ff = f / (params.spans[2] - params.spans[1]);
            sc[3 * n + j] = (1.0 - ff) * sc[2 * n + j] + ff * sc[4 * n + j];
        }
    }

    smooth(n, x, &sc[3 * n..4 * n], w, params.spans[0], -jper, vsmlsq, smo, &mut h, params, cb);
    *edf = 0.0;
}

// R: ppr.f:smooth
#[allow(clippy::too_many_arguments)]
fn smooth<Cb: PprCallbacks>(
    n: usize,
    x: &[f64],
    y: &[f64],
    w: &[f64],
    span: f64,
    iper: i32,
    vsmlsq: f64,
    smo: &mut [f64],
    acvr: &mut [f64],
    params: &SupsmuParams,
    cb: &mut Cb,
) {
    let mut xm = 0.0;
    let mut ym = 0.0;
    let mut var = 0.0;
    let mut cvar = 0.0;
    let mut fbw = 0.0;
    let jper = iper.abs();
    let mut ibw = (0.5 * span * (n as f64) + 0.5) as isize;
    if ibw < 2 {
        ibw = 2;
    }
    let it = ((2 * ibw + 1) as usize).min(n);
    // When jper == 2 and 2 * ibw + 1 > n (so it == n), center the n-point
    // periodic window at left_bw = (n / 2) as isize and advance by (out, out + it)
    // so initialization and sliding cover the exact same gap-free periodic window.
    let left_bw = if jper == 2 && it < (2 * ibw + 1) as usize { (n / 2) as isize } else { ibw };

    for i in 1..=it {
        let mut j = i as isize;
        if jper == 2 {
            j = i as isize - left_bw - 1;
        }
        let (j_idx, xti) = if j >= 1 {
            ((j - 1) as usize, x[(j - 1) as usize])
        } else {
            let mut jj = j;
            let mut shift = 0.0;
            while jj < 1 {
                jj += n as isize;
                shift -= 1.0;
            }
            let idx = (jj - 1) as usize;
            (idx, x[idx] + shift)
        };
        let wt = w[j_idx];
        let fbo = fbw;
        fbw += wt;
        if fbw > 0.0 {
            xm = (fbo * xm + wt * xti) / fbw;
            ym = (fbo * ym + wt * y[j_idx]) / fbw;
        }
        let tmp = if fbo > 0.0 { fbw * wt * (xti - xm) / fbo } else { 0.0 };
        var += tmp * (xti - xm);
        cvar += tmp * (y[j_idx] - ym);
    }

    for j in 1..=n {
        let out_raw = j as isize - left_bw - 1;
        let in_raw = if jper == 2 && it < (2 * ibw + 1) as usize { out_raw + it as isize } else { j as isize + ibw };
        if !(jper != 2 && (out_raw < 1 || in_raw > n as isize)) {
            // Note: when jper == 2 and n <= 4, out_raw < 1 and in_raw > n can
            // hold simultaneously; upstream ppr.f:1182 uses `else if` and reads
            // x(in)/y(in) out of bounds. Under #[forbid(unsafe_code)], we wrap
            // both endpoints independently into 1..=n with periodic +/-1 shifts.
            let (out_idx, xto) = if out_raw < 1 {
                let mut o = out_raw;
                let mut shift = 0.0;
                while o < 1 {
                    o += n as isize;
                    shift -= 1.0;
                }
                let idx = (o - 1) as usize;
                (idx, x[idx] + shift)
            } else {
                let idx = (out_raw - 1) as usize;
                (idx, x[idx])
            };
            let (in_idx, xti) = if in_raw > n as isize {
                let mut ii = in_raw;
                let mut shift = 0.0;
                while ii > n as isize {
                    ii -= n as isize;
                    shift += 1.0;
                }
                let idx = (ii - 1) as usize;
                (idx, x[idx] + shift)
            } else {
                let idx = (in_raw - 1) as usize;
                (idx, x[idx])
            };
            let wt_out = w[out_idx];
            let fbo = fbw;
            fbw -= wt_out;
            let tmp = if fbw > 0.0 { fbo * wt_out * (xto - xm) / fbw } else { 0.0 };
            var -= tmp * (xto - xm);
            cvar -= tmp * (y[out_idx] - ym);
            if fbw > 0.0 {
                xm = (fbo * xm - wt_out * xto) / fbw;
                ym = (fbo * ym - wt_out * y[out_idx]) / fbw;
            }
            let wt_in = w[in_idx];
            let fbo2 = fbw;
            fbw += wt_in;
            if fbw > 0.0 {
                xm = (fbo2 * xm + wt_in * xti) / fbw;
                ym = (fbo2 * ym + wt_in * y[in_idx]) / fbw;
            }
            let tmp2 = if fbo2 > 0.0 { fbw * wt_in * (xti - xm) / fbo2 } else { 0.0 };
            var += tmp2 * (xti - xm);
            cvar += tmp2 * (y[in_idx] - ym);
        }

        let j0 = j - 1;
        let a = if var > vsmlsq { cvar / var } else { 0.0 };
        smo[j0] = a * (x[j0] - xm) + ym;
        if iper > 0 {
            let mut h = if fbw > 0.0 { 1.0 / fbw } else { 0.0 };
            if var > vsmlsq {
                h += (x[j0] - xm) * (x[j0] - xm) / var;
            }
            let aa = 1.0 - w[j0] * h;
            if aa > 0.0 {
                acvr[j0] = (y[j0] - smo[j0]).abs() / aa;
            } else if j > 1 {
                acvr[j0] = acvr[j0 - 1];
            } else {
                acvr[j0] = 0.0;
            }
        }
    }

    if params.trace {
        cb.smooth_prt(span, iper, var, cvar);
    }

    // Recompute fitted values as weighted mean for tied x values.
    let mut j = 0usize;
    while j < n {
        let j0 = j;
        let mut sy = smo[j] * w[j];
        let mut fbw_tie = w[j];
        while j + 1 < n && x[j + 1] <= x[j] {
            j += 1;
            sy += w[j] * smo[j];
            fbw_tie += w[j];
        }
        if j > j0 {
            let a = if fbw_tie > 0.0 { sy / fbw_tie } else { 0.0 };
            for s in smo.iter_mut().take(j + 1).skip(j0) {
                *s = a;
            }
        }
        j += 1;
    }
}

// R: ppr.f:splineAA
#[allow(clippy::too_many_arguments)]
fn spline_aa<Cb: PprCallbacks>(
    n: usize,
    x: &[f64],
    y: &[f64],
    w: &[f64],
    smo: &mut [f64],
    edf: &mut f64,
    params: &SupsmuParams,
    cb: &mut Cb,
) {
    let mut dx = vec![0.0_f64; n];
    let mut dy = vec![0.0_f64; n];
    let mut dw = vec![0.0_f64; n];
    let mut dsmo = vec![0.0_f64; n];
    let mut lev = vec![0.0_f64; n];

    let denom = x[n - 1] - x[0];
    for i in 0..n {
        dx[i] = (x[i] - x[0]) / denom;
        dy[i] = y[i];
        dw[i] = w[i];
    }

    let nk = n.min(15);
    let mut knot = [0.0_f64; 29];
    let mut coef = [0.0_f64; 25];
    let mut work = [0.0_f64; (17 + 25) * 25];

    knot[0] = dx[0];
    knot[1] = dx[0];
    knot[2] = dx[0];
    knot[3] = dx[0];
    knot[nk] = dx[n - 1];
    knot[nk + 1] = dx[n - 1];
    knot[nk + 2] = dx[n - 1];
    knot[nk + 3] = dx[n - 1];
    for i in 5..=nk {
        // R: ppr.f:1363 uses single-precision real() before assigning to double precision p
        let p_raw = (((n - 1) as f32) * ((i - 4) as f32) / ((nk - 3) as f32)) as f64;
        let ip = p_raw as usize;
        let p = p_raw - (ip as f64);
        knot[i - 1] = (1.0 - p) * dx[ip] + p * dx[ip + 1];
    }

    let (icrit, df1) = if params.ismethod == 1 { (3, params.df) } else { (1, 0.0) };
    let mut iparms = [icrit, 0, 500, 0];
    let mut param = [0.0, 1.5, 1e-2, 0.000244, 0.0];
    let mut lambda = 0.0;
    let mut crit = 0.0;
    let mut ier = 1;

    rbart(
        params.gcvpen,
        df1,
        &dx,
        &dy,
        &mut dw,
        0.0,
        n,
        &knot[..nk + 4],
        nk,
        &mut coef[..nk],
        &mut dsmo,
        &mut lev,
        &mut crit,
        &mut iparms,
        &mut lambda,
        &mut param,
        &mut work,
        4,
        1,
        &mut ier,
        cb,
    );
    if ier > 0 {
        cb.spline_trouble(ier);
    }
    smo[..n].copy_from_slice(&dsmo[..n]);
    let s: f64 = lev.iter().sum();
    *edf = s;
    if params.trace {
        cb.spline_prt(params.df, params.gcvpen, params.ismethod, lambda, *edf);
    }
}

/// Singleton's modified Hoare quicksort (`ppr.f:sort`), sorting `v[ii-1..jj]`
/// in ascending order while permuting `a[ii-1..jj]` (truncated to integer on
/// swaps, matching Fortran `t = int(a(ij))`).
// R: ppr.f:sort
fn ppr_sort(v: &mut [f64], a: &mut [f64], ii: usize, jj: usize) {
    let mut iu = [0usize; 20];
    let mut il = [0usize; 20];
    let mut m: usize = 1;
    let mut i = ii;
    let mut j = jj;

    // State machine faithfully reproducing the GOTO structure of CACM #347.
    #[derive(Clone, Copy)]
    enum Label {
        L10,
        L20,
        L80,
        L90,
    }
    let mut lbl = Label::L10;

    loop {
        match lbl {
            Label::L10 => {
                if i >= j {
                    lbl = Label::L80;
                } else {
                    lbl = Label::L20;
                }
            }
            Label::L20 => {
                let mut k = i;
                let ij = (j + i) / 2;
                let mut t = a[ij - 1] as i32;
                let mut vt = v[ij - 1];
                if v[i - 1] > vt {
                    a[ij - 1] = a[i - 1];
                    a[i - 1] = t as f64;
                    t = a[ij - 1] as i32;
                    v[ij - 1] = v[i - 1];
                    v[i - 1] = vt;
                    vt = v[ij - 1];
                }
                let mut l = j;
                if v[j - 1] < vt {
                    a[ij - 1] = a[j - 1];
                    a[j - 1] = t as f64;
                    t = a[ij - 1] as i32;
                    v[ij - 1] = v[j - 1];
                    v[j - 1] = vt;
                    vt = v[ij - 1];
                    if v[i - 1] > vt {
                        a[ij - 1] = a[i - 1];
                        a[i - 1] = t as f64;
                        v[ij - 1] = v[i - 1];
                        v[i - 1] = vt;
                        vt = v[ij - 1];
                    }
                }
                loop {
                    loop {
                        l -= 1;
                        if v[l - 1] <= vt {
                            break;
                        }
                    }
                    let tt = a[l - 1] as i32;
                    let vtt = v[l - 1];
                    loop {
                        k += 1;
                        if v[k - 1] >= vt {
                            break;
                        }
                    }
                    if k <= l {
                        a[l - 1] = a[k - 1];
                        a[k - 1] = tt as f64;
                        v[l - 1] = v[k - 1];
                        v[k - 1] = vtt;
                    } else {
                        break;
                    }
                }
                if l - i <= j - k {
                    il[m - 1] = k;
                    iu[m - 1] = j;
                    j = l;
                    m += 1;
                } else {
                    il[m - 1] = i;
                    iu[m - 1] = l;
                    i = k;
                    m += 1;
                }
                lbl = Label::L90;
            }
            Label::L80 => {
                m -= 1;
                if m == 0 {
                    return;
                }
                i = il[m - 1];
                j = iu[m - 1];
                lbl = Label::L90;
            }
            Label::L90 => {
                if j - i > 10 {
                    lbl = Label::L20;
                } else if i == ii {
                    lbl = Label::L10;
                } else {
                    i -= 1;
                    loop {
                        i += 1;
                        if i == j {
                            lbl = Label::L80;
                            break;
                        }
                        let t = a[i] as i32;
                        let vt = v[i];
                        if v[i - 1] <= vt {
                            continue;
                        }
                        let mut k = i;
                        loop {
                            a[k] = a[k - 1];
                            v[k] = v[k - 1];
                            k -= 1;
                            if vt >= v[k - 1] {
                                break;
                            }
                        }
                        a[k] = t as f64;
                        v[k] = vt;
                    }
                }
            }
        }
    }
}
