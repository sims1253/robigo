//! Pure-Rust `.Fortran` ABI wrappers for all 14 `FortEntries` registered in
//! GNU R 4.6.2's `stats/src/init.c`, calling `crate::stats_kernels::*` and
//! `super::ts_misc::stl_impl`.
//!
//! Per-isolate PPR / SuperSmoother state (`PprParams`, `SupsmuParams`) is held
//! in `Cx::ext` via `RefCell<PprExtState>` — zero global or thread-local state.

use crate::stats_kernels::eureka::eureka;
use crate::stats_kernels::hclust::{hcass2, hclust};
use crate::stats_kernels::kmns::{KmnsCallbacks, kmns};
use crate::stats_kernels::loess::{lowesp, lowesw};
use crate::stats_kernels::ppr::{PprCallbacks, PprParams, SupsmuParams, pppred, setppr, setsmu, smart, supsmu};
use crate::stats_kernels::splines::{SplinesCallbacks, bvalus, rbart};
use robigo_rtcore::{Cx, RError, RResult};
use std::cell::RefCell;
use std::ffi::c_int;

/// Per-isolate PPR / SuperSmoother parameter state (replaces Fortran `COMMON` blocks).
#[derive(Default)]
struct PprExtState {
    ppr: PprParams,
    supsmu: SupsmuParams,
}

struct PprExtSlot(RefCell<PprExtState>);
robigo_rtcore::impl_blocking_ext!(PprExtSlot);

fn with_ppr_state<R>(cx: &mut Cx, f: impl FnOnce(&mut PprExtState) -> R) -> R {
    if cx.ext::<PprExtSlot>().is_none() {
        cx.set_ext(PprExtSlot(RefCell::new(PprExtState::default())));
    }
    let cell = &cx.ext::<PprExtSlot>().unwrap().0;
    let mut guard = cell.borrow_mut();
    f(&mut guard)
}

struct CxSplinesCallbacks<'a> {
    cx: &'a mut Cx,
    err: Option<RError>,
}

impl SplinesCallbacks for CxSplinesCallbacks<'_> {
    fn warn(&mut self, msg: &str) {
        if self.err.is_none()
            && let Err(e) = self.cx.warning(msg)
        {
            self.err = Some(e);
        }
    }
    fn printf(&mut self, msg: &str) {
        self.cx.rprintf(msg.as_bytes());
    }
    fn eprintf(&mut self, msg: &str) {
        self.cx.reprintf(msg.as_bytes());
    }
}

struct CxPprCallbacks<'a> {
    cx: &'a mut Cx,
    err: Option<RError>,
}

impl SplinesCallbacks for CxPprCallbacks<'_> {
    fn warn(&mut self, msg: &str) {
        if self.err.is_none()
            && let Err(e) = self.cx.warning(msg)
        {
            self.err = Some(e);
        }
    }
    fn printf(&mut self, msg: &str) {
        self.cx.rprintf(msg.as_bytes());
    }
    fn eprintf(&mut self, msg: &str) {
        self.cx.reprintf(msg.as_bytes());
    }
}

impl PprCallbacks for CxPprCallbacks<'_> {
    fn check_interrupt(&mut self) -> bool {
        if self.err.is_some() {
            return true;
        }
        if let Err(e) = self.cx.check_user_interrupt() {
            self.err = Some(e);
            true
        } else {
            false
        }
    }
    fn smooth_prt(&mut self, span: f64, iper: i32, var: f64, cvar: f64) {
        let s = format!(" span={span}, iper={iper}, var={var}, cvar={cvar}\n");
        self.cx.rprintf(s.as_bytes());
    }
    fn spline_trouble(&mut self, ier: i32) {
        let s = format!("spline(.) TROUBLE: {ier}\n");
        self.cx.rprintf(s.as_bytes());
    }
    fn spline_prt(&mut self, df: f64, gcvpen: f64, ismethod: i32, lambda: f64, edf: f64) {
        let s = format!(" df={df}, gcvpen={gcvpen}, ismethod={ismethod}, lambda={lambda}, edf={edf}\n");
        self.cx.rprintf(s.as_bytes());
    }
}

struct CxKmnsCallbacks<'a> {
    cx: &'a mut Cx,
    err: Option<RError>,
}

impl KmnsCallbacks for CxKmnsCallbacks<'_> {
    fn trace_optra(&mut self, k: i32, iter: i32, indx: i32) {
        let s = format!("KMNS(*, k={k}): iter={iter:3}, indx={indx}\n");
        self.cx.rprintf(s.as_bytes());
    }
    fn trace_qtran(&mut self, istep: i32, icoun: i32, ncp: &[i32], trace: i32) {
        let mut s = format!(" QTRAN(): istep={istep}, icoun={icoun}");
        if trace >= 2 {
            s.push_str(&format!(", NCP[1:{}]=", ncp.len()));
            for &v in ncp {
                s.push_str(&format!(" {v}"));
            }
        }
        s.push('\n');
        self.cx.rprintf(s.as_bytes());
    }
    fn check_interrupt(&mut self) -> bool {
        if self.err.is_some() {
            return true;
        }
        if let Err(e) = self.cx.check_user_interrupt() {
            self.err = Some(e);
            true
        } else {
            false
        }
    }
}

#[inline]
unsafe fn sl<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if len == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees `ptr` is valid for `len` elements.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

#[inline]
unsafe fn sl_mut<'a, T>(ptr: *mut T, len: usize) -> &'a mut [T] {
    if len == 0 {
        &mut []
    } else {
        // SAFETY: caller guarantees `ptr` is valid and uniquely accessible for `len` elements.
        unsafe { std::slice::from_raw_parts_mut(ptr, len) }
    }
}

// ---- 1. lowesw (4 args) -------------------------------------------------

#[cold]
pub(crate) unsafe extern "C" fn f_lowesw(res: *const f64, n: *const c_int, rw: *mut f64, pi: *mut c_int) {
    // SAFETY: `.Fortran("lowesw", ...)` passes valid pointers with length `*n`.
    unsafe {
        let nn = (*n).max(0) as usize;
        lowesw(sl(res, nn), nn, sl_mut(rw, nn), sl_mut(pi, nn));
    }
}

// ---- 2. lowesp (7 args) -------------------------------------------------

#[cold]
pub(crate) unsafe extern "C" fn f_lowesp(
    n: *const c_int,
    y: *const f64,
    yhat: *const f64,
    pwgts: *const f64,
    rwgts: *const f64,
    pi: *mut c_int,
    ytilde: *mut f64,
) {
    // SAFETY: `.Fortran("lowesp", ...)` passes valid pointers with length `*n`.
    unsafe {
        let nn = (*n).max(0) as usize;
        lowesp(nn, sl(y, nn), sl(yhat, nn), sl(pwgts, nn), sl(rwgts, nn), sl_mut(pi, nn), sl_mut(ytilde, nn));
    }
}

// ---- 3. setppr (6 args) -------------------------------------------------

#[cold]
pub(crate) unsafe fn f_setppr_impl(
    cx: &mut Cx,
    span1: *const f64,
    alpha1: *const f64,
    optlevel: *const c_int,
    ism: *const c_int,
    df1: *const f64,
    gcvpen1: *const f64,
) -> RResult<()> {
    // SAFETY: `.Fortran("setppr", ...)` passes valid scalar pointers.
    unsafe {
        let (sp, al, opt, ism_v, df, gcv) = (*span1, *alpha1, *optlevel, *ism, *df1, *gcvpen1);
        with_ppr_state(cx, |st| setppr(&mut st.ppr, sp, al, opt, ism_v, df, gcv));
    }
    Ok(())
}

// ---- 4. smart (16 args) -------------------------------------------------

#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe fn f_smart_impl(
    cx: &mut Cx,
    m: *const c_int,
    mu: *const c_int,
    p: *const c_int,
    q: *const c_int,
    n: *const c_int,
    w: *const f64,
    x: *const f64,
    y: *const f64,
    ww: *const f64,
    smod: *mut f64,
    nsmod: *const c_int,
    sp: *mut f64,
    nsp: *const c_int,
    dp: *mut f64,
    ndp: *const c_int,
    edf: *mut f64,
) -> RResult<()> {
    // SAFETY: `.Fortran("smart", ...)` passes valid array/scalar pointers of matching sizes.
    unsafe {
        let (mv, muv, pv, qv, nv) = (
            (*m).max(0) as usize,
            (*mu).max(0) as usize,
            (*p).max(0) as usize,
            (*q).max(0) as usize,
            (*n).max(0) as usize,
        );
        let nsmod_v = (*nsmod).max(0) as usize;
        let nsp_v = (*nsp).max(0) as usize;
        let ndp_v = (*ndp).max(0) as usize;
        let mut params = with_ppr_state(cx, |st| st.ppr);
        let mut cb = CxPprCallbacks { cx, err: None };
        let res = smart(
            mv,
            muv,
            pv,
            qv,
            nv,
            sl(w, nv),
            sl(x, pv * nv),
            sl(y, qv * nv),
            sl(ww, qv),
            sl_mut(smod, nsmod_v),
            sl_mut(sp, nsp_v),
            sl_mut(dp, ndp_v),
            sl_mut(edf, mv),
            &mut params,
            &mut cb,
        );
        let cb_err = cb.err;
        with_ppr_state(cx, |st| st.ppr = params);
        if let Some(e) = cb_err {
            return Err(e);
        }
        if let Err(msg) = res {
            return Err(cx.error(msg));
        }
    }
    Ok(())
}

// ---- 5. pppred (5 args) -------------------------------------------------

#[cold]
pub(crate) unsafe extern "C" fn f_pppred(np: *const c_int, x: *const f64, smod: *mut f64, y: *mut f64, sc: *mut f64) {
    // SAFETY: `.Fortran("pppred", ...)` passes valid pointers sized by `smod` header (`m`, `p`, `q`, `n`).
    unsafe {
        let npv = (*np).max(0) as usize;
        let m = (*smod + 0.1) as usize;
        let p = (*smod.add(1) + 0.1) as usize;
        let q = (*smod.add(2) + 0.1) as usize;
        let n = (*smod.add(3) + 0.1) as usize;
        // R's `predict.ppr()` passes a compact `smod` of length `q + 6 + m * (p + q + 2 * n)`,
        // and both `ppr()` and `predict.ppr()` allocate `sc` as `double(2 * smod[4L])`.
        let nsmod = m * (p + q + 2 * n) + q + 6;
        pppred(npv, sl(x, npv * p), sl_mut(smod, nsmod), sl_mut(y, npv * q), sl_mut(sc, 2 * n));
    }
}

// ---- 6. setsmu (1 arg) --------------------------------------------------

#[cold]
pub(crate) unsafe fn f_setsmu_impl(cx: &mut Cx, tr: *const c_int) -> RResult<()> {
    // SAFETY: `.Fortran("setsmu", ...)` passes a valid `int *`.
    let tr_v = unsafe { *tr };
    with_ppr_state(cx, |st| setsmu(&mut st.supsmu, tr_v));
    Ok(())
}

// ---- 7. rbart (20 args) -------------------------------------------------

#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe fn f_rbart_impl(
    cx: &mut Cx,
    penalt: *const f64,
    dofoff: *const f64,
    xs: *const f64,
    ys: *const f64,
    ws: *mut f64,
    ssw: *const f64,
    n: *const c_int,
    knot: *const f64,
    nk: *const c_int,
    coef: *mut f64,
    sz: *mut f64,
    lev: *mut f64,
    crit: *mut f64,
    iparms: *mut c_int,
    spar: *mut f64,
    parms: *mut f64,
    scrtch: *mut f64,
    ld4: *const c_int,
    ldnk: *const c_int,
    ier: *mut c_int,
) -> RResult<()> {
    // SAFETY: `.Fortran("rbart", ...)` passes valid pointers matching `smooth.spline`'s contract.
    unsafe {
        let nv = (*n).max(0) as usize;
        let nkv = (*nk).max(0) as usize;
        let ld4v = (*ld4).max(0) as usize;
        let ldnkv = (*ldnk).max(0) as usize;
        let scrtch_len = (9 + 2 * ld4v + ldnkv) * nkv + 1;
        let ip_ref = &mut *(iparms as *mut [i32; 4]);
        let p_ref = &mut *(parms as *mut [f64; 5]);
        let lev_len = if ip_ref[0] == 0 { 1 } else { nv };
        let mut cb = CxSplinesCallbacks { cx, err: None };
        rbart(
            *penalt,
            *dofoff,
            sl(xs, nv),
            sl(ys, nv),
            sl_mut(ws, nv),
            *ssw,
            nv,
            sl(knot, nkv + 4),
            nkv,
            sl_mut(coef, nkv),
            sl_mut(sz, nv),
            sl_mut(lev, lev_len),
            &mut *crit,
            ip_ref,
            &mut *spar,
            p_ref,
            sl_mut(scrtch, scrtch_len),
            ld4v,
            ldnkv,
            &mut *ier,
            &mut cb,
        );
        if let Some(e) = cb.err {
            return Err(e);
        }
    }
    Ok(())
}

// ---- 8. bvalus (7 args) -------------------------------------------------

#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe fn f_bvalus_impl(
    cx: &mut Cx,
    n: *const c_int,
    knot: *const f64,
    coef: *const f64,
    nk: *const c_int,
    x: *const f64,
    s_out: *mut f64,
    order: *const c_int,
) -> RResult<()> {
    // SAFETY: `.Fortran("bvalus", ...)` passes valid pointers.
    unsafe {
        let nv = (*n).max(0) as usize;
        let nkv = (*nk).max(0) as usize;
        let ord = (*order).max(0) as usize;
        let mut cb = CxSplinesCallbacks { cx, err: None };
        bvalus(nv, sl(knot, nkv + 4), sl(coef, nkv), nkv, sl(x, nv), sl_mut(s_out, nv), ord, &mut cb);
        if let Some(e) = cb.err {
            return Err(e);
        }
    }
    Ok(())
}

// ---- 9. supsmu (10 args) ------------------------------------------------

#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe fn f_supsmu_impl(
    cx: &mut Cx,
    n: *const c_int,
    x: *const f64,
    y: *const f64,
    w: *const f64,
    iper: *const c_int,
    span: *const f64,
    alpha: *const f64,
    smo: *mut f64,
    sc: *mut f64,
    edf: *mut f64,
) -> RResult<()> {
    // SAFETY: `.Fortran("supsmu", ...)` passes valid pointers with `sc` of length `7 * n`.
    unsafe {
        let nv = (*n).max(0) as usize;
        let params = with_ppr_state(cx, |st| st.supsmu);
        let mut cb = CxPprCallbacks { cx, err: None };
        supsmu(
            nv,
            sl(x, nv),
            sl(y, nv),
            sl(w, nv),
            *iper,
            *span,
            *alpha,
            sl_mut(smo, nv),
            sl_mut(sc, 7 * nv),
            &mut *edf,
            &params,
            &mut cb,
        );
        if let Some(e) = cb.err {
            return Err(e);
        }
    }
    Ok(())
}

// ---- 10. hclust (10 args) -----------------------------------------------

#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe extern "C" fn f_hclust(
    n: *const c_int,
    len: *const c_int,
    iopt: *const c_int,
    ia: *mut c_int,
    ib: *mut c_int,
    crit: *mut f64,
    membr: *mut f64,
    nn: *mut c_int,
    disnn: *mut f64,
    diss: *mut f64,
) {
    // SAFETY: `.Fortran("hclust", ...)` passes valid pointers.
    unsafe {
        let nv = (*n).max(0) as usize;
        let lenv = (*len).max(0) as usize;
        hclust(
            nv,
            lenv,
            *iopt,
            sl_mut(ia, nv),
            sl_mut(ib, nv),
            sl_mut(crit, nv),
            sl_mut(membr, nv),
            sl_mut(nn, nv),
            sl_mut(disnn, nv),
            sl_mut(diss, lenv),
        );
    }
}

// ---- 11. hcass2 (6 args) ------------------------------------------------

#[cold]
pub(crate) unsafe extern "C" fn f_hcass2(
    n: *const c_int,
    ia: *const c_int,
    ib: *const c_int,
    iorder: *mut c_int,
    iia: *mut c_int,
    iib: *mut c_int,
) {
    // SAFETY: `.Fortran("hcass2", ...)` passes valid pointers of length `*n`.
    unsafe {
        let nv = (*n).max(0) as usize;
        hcass2(nv, sl(ia, nv), sl(ib, nv), sl_mut(iorder, nv), sl_mut(iia, nv), sl_mut(iib, nv));
    }
}

// ---- 12. kmns (17 args) -------------------------------------------------

#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe fn f_kmns_impl(
    cx: &mut Cx,
    a: *const f64,
    m: *const c_int,
    n: *const c_int,
    c: *mut f64,
    k: *const c_int,
    ic1: *mut c_int,
    ic2: *mut c_int,
    nc: *mut c_int,
    an1: *mut f64,
    an2: *mut f64,
    ncp: *mut c_int,
    d: *mut f64,
    itran: *mut c_int,
    live: *mut c_int,
    iter: *mut c_int,
    wss: *mut f64,
    ifault: *mut c_int,
) -> RResult<()> {
    // SAFETY: `.Fortran("kmns", ...)` passes valid pointers matching `kmeans`'s contract.
    unsafe {
        let mv = (*m).max(0) as usize;
        let nv = (*n).max(0) as usize;
        let kv = (*k).max(0) as usize;
        let mut cb = CxKmnsCallbacks { cx, err: None };
        let res = kmns(
            sl(a, mv * nv),
            mv,
            nv,
            sl_mut(c, kv * nv),
            kv,
            sl_mut(ic1, mv),
            sl_mut(ic2, mv),
            sl_mut(nc, kv),
            sl_mut(an1, kv),
            sl_mut(an2, kv),
            sl_mut(ncp, kv),
            sl_mut(d, mv),
            sl_mut(itran, kv),
            sl_mut(live, kv),
            &mut *iter,
            sl_mut(wss, kv),
            &mut *ifault,
            &mut cb,
        );
        if let Some(e) = cb.err {
            return Err(e);
        }
        if let Err(msg) = res {
            return Err(cx.error(msg));
        }
    }
    Ok(())
}

// ---- 13. eureka (6 args) ------------------------------------------------

#[cold]
pub(crate) unsafe extern "C" fn f_eureka(
    lr: *const c_int,
    r: *const f64,
    g: *const f64,
    f: *mut f64,
    var: *mut f64,
    a: *mut f64,
) {
    // SAFETY: `.Fortran("eureka", ...)` passes valid pointers.
    unsafe {
        let lrv = (*lr).max(0) as usize;
        eureka(lrv, sl(r, lrv + 1), sl(g, lrv + 1), sl_mut(f, lrv * lrv), sl_mut(var, lrv), sl_mut(a, lrv));
    }
}

// ---- 14. stl (17 args) --------------------------------------------------

#[allow(clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe extern "C" fn f_stl(
    y: *const f64,
    n: *const c_int,
    np: *const c_int,
    ns: *const c_int,
    nt: *const c_int,
    nl: *const c_int,
    isdeg: *const c_int,
    itdeg: *const c_int,
    ildeg: *const c_int,
    nsjump: *const c_int,
    ntjump: *const c_int,
    nljump: *const c_int,
    ni: *const c_int,
    no: *const c_int,
    rw: *mut f64,
    season: *mut f64,
    trend: *mut f64,
) {
    // SAFETY: `.Fortran("stl", ...)` passes valid pointers with vector length `*n`.
    unsafe {
        let nv = (*n).max(0) as usize;
        super::ts_misc::stl_impl(
            sl(y, nv),
            *np,
            *ns,
            *nt,
            *nl,
            *isdeg,
            *itdeg,
            *ildeg,
            *nsjump,
            *ntjump,
            *nljump,
            *ni,
            *no,
            sl_mut(rw, nv),
            sl_mut(season, nv),
            sl_mut(trend, nv),
        );
    }
}

// =========================================================================
// C-callable exports registered by `R_init_stats` (`R_RegisterCCallable`)
// =========================================================================

struct LeafPortCallbacks;

impl robigo_stdpkgs::stats_kernels::port::PortCallbacks for LeafPortCallbacks {
    fn ditsum(&mut self, _d: &[f64], _g: &[f64], iv: &mut [i32], v: &mut [f64], x: &[f64]) {
        if let Some(line) = robigo_stdpkgs::stats_part2::loess_sbart_port::format_ditsum(iv, v, x) {
            // SAFETY: called on the isolate thread from a C callable (`nlminb_iterate`/`nlsb_iterate`).
            unsafe {
                robigo_rtcore::enter_leaf(|cx| cx.rprintf(&line));
            }
        }
    }
}

/// `Rf_divset(int alg, int iv[], int liv, int lv, double v[])` body.
// R: stats/src/port.c:Rf_divset
#[cold]
pub(crate) unsafe fn rf_divset_impl(
    cx: &mut robigo_rtcore::Cx,
    alg: c_int,
    iv: *mut c_int,
    liv: c_int,
    lv: c_int,
    v: *mut f64,
) -> robigo_rtcore::RResult<()> {
    let liv_u = liv.max(0) as usize;
    let lv_u = lv.max(0) as usize;
    if (liv_u > 0 && iv.is_null()) || (lv_u > 0 && v.is_null()) {
        return Err(cx.error("Rf_divset: null buffer paired with non-zero length"));
    }
    // SAFETY: C callable contract guarantees `iv[..liv]` and `v[..lv]` are writable.
    let iv_sl = if liv_u == 0 { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(iv, liv_u) } };
    // SAFETY: as above.
    let v_sl = if lv_u == 0 { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(v, lv_u) } };
    if !(1..=4).contains(&alg) {
        // R: port.c:130-133 updates PRUNIT/ALGSAV before raising
        if iv_sl.len() > 20 {
            iv_sl[20] = 0;
        }
        if iv_sl.len() > 50 {
            iv_sl[50] = alg;
        }
        return Err(cx.error(&format!("Rf_divset: alg = {alg} must be 1, 2, 3, or 4")));
    }
    if iv_sl.is_empty() {
        return Err(cx.error("Rf_divset: iv must provide at least one writable int"));
    }
    if let Err(msg) = robigo_stdpkgs::stats_kernels::port::divset(alg, iv_sl, liv_u, lv_u, v_sl) {
        return Err(cx.error(msg));
    }
    Ok(())
}

/// C-callable `nlminb_iterate` registered by `R_init_stats`.
///
/// # Safety
/// Caller must uphold GNU R's `stats/src/port.c:nlminb_iterate` pointer/length contract.
// R: stats/src/port.c:nlminb_iterate
#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn c_nlminb_iterate(
    b: *const f64,
    d: *mut f64,
    mut fx: f64,
    g: *const f64,
    h: *mut f64,
    iv: *mut c_int,
    liv: c_int,
    lv: c_int,
    n: c_int,
    v: *mut f64,
    x: *mut f64,
) {
    let n_u = n.max(0) as usize;
    let liv_u = liv.max(0) as usize;
    let lv_u = lv.max(0) as usize;
    let lh = n_u.saturating_mul(n_u.saturating_add(1)) / 2;
    // SAFETY: caller upholds `port.c:nlminb_iterate` array length contracts.
    unsafe {
        let b_sl = if b.is_null() { None } else { Some(std::slice::from_raw_parts(b, 2 * n_u)) };
        let d_sl = if d.is_null() || n_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(d, n_u) };
        let g_sl = if g.is_null() { None } else { Some(std::slice::from_raw_parts(g, n_u)) };
        let h_sl = if h.is_null() { None } else { Some(std::slice::from_raw_parts_mut(h, lh)) };
        let iv_sl = if iv.is_null() || liv_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(iv, liv_u) };
        let v_sl = if v.is_null() || lv_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(v, lv_u) };
        let x_sl = if x.is_null() || n_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(x, n_u) };
        let mut cb = LeafPortCallbacks;
        robigo_stdpkgs::stats_kernels::port::nlminb_iterate(
            b_sl, d_sl, &mut fx, g_sl, h_sl, iv_sl, liv_u, lv_u, n_u, v_sl, x_sl, &mut cb,
        );
    }
}

/// C-callable `nlsb_iterate` registered by `R_init_stats`.
///
/// # Safety
/// Caller must uphold GNU R's `stats/src/port.c:nlsb_iterate` pointer/length contract.
// R: stats/src/port.c:nlsb_iterate
#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn c_nlsb_iterate(
    b: *const f64,
    d: *mut f64,
    dr: *mut f64,
    iv: *mut c_int,
    liv: c_int,
    lv: c_int,
    n: c_int,
    nd: c_int,
    p: c_int,
    r: *mut f64,
    rd: *mut f64,
    v: *mut f64,
    x: *mut f64,
) {
    let n_u = n.max(0) as usize;
    let nd_u = nd.max(0) as usize;
    let p_u = p.max(0) as usize;
    let liv_u = liv.max(0) as usize;
    let lv_u = lv.max(0) as usize;
    // SAFETY: caller upholds `port.c:nlsb_iterate` array length contracts.
    unsafe {
        let Some(b_len) = p_u.checked_mul(2) else {
            return;
        };
        let Some(dr_len) = nd_u.checked_mul(p_u) else {
            return;
        };
        let b_sl = if b.is_null() { None } else { Some(std::slice::from_raw_parts(b, b_len)) };
        let d_sl = if d.is_null() || p_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(d, p_u) };
        let dr_sl = if dr.is_null() || dr_len == 0 { &mut [] } else { std::slice::from_raw_parts_mut(dr, dr_len) };
        let iv_sl = if iv.is_null() || liv_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(iv, liv_u) };
        let r_sl = if r.is_null() || nd_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(r, nd_u) };
        let rd_sl = if rd.is_null() || nd_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(rd, nd_u) };
        let v_sl = if v.is_null() || lv_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(v, lv_u) };
        let x_sl = if x.is_null() || p_u == 0 { &mut [] } else { std::slice::from_raw_parts_mut(x, p_u) };
        let mut cb = LeafPortCallbacks;
        robigo_stdpkgs::stats_kernels::port::nlsb_iterate(
            b_sl, d_sl, dr_sl, iv_sl, liv_u, lv_u, n_u, nd_u, p_u, r_sl, rd_sl, v_sl, x_sl, &mut cb,
        );
    }
}
