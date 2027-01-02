use crate::entry;
use robigo_rtcore::{Cx, RResult};
use robigo_stdpkgs::linpack::{self, QrUtil, Qrsl};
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

// ---- Exported LINPACK routines (Fortran ABI, pure leaves) -------------------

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
        let qraux = sl_mut(qraux, p);
        let jpvt = if p == 0 { &mut [] } else { std::slice::from_raw_parts_mut(jpvt, p) };
        let work = sl_mut(work, 2 * p);
        *k = linpack::dqrdc2(x, ldx, n, p, *tol, qraux, jpvt, work) as c_int;
    }
}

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
    // Outputs may alias each other in Fortran `dqrsl.f` (e.g., `qty` with `b`/`rsd`/`xb`), so compute
    // into disjoint temporary buffers and write back in `dqrsl.f` order (`qy`, `qty`, `b`, `rsd`, `xb`).
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (ldx, n, k, job) = (us(*ldx), us(*n), us(*k), *job);
        let yv = sl(y, n).to_vec();
        let cqy = job / 10000 != 0;
        let cqty = job % 10000 != 0;
        let cb = (job % 1000) / 100 != 0;
        let cr = (job % 100) / 10 != 0;
        let cxb = job % 10 != 0;
        let mut b_qy = if cqy { vec![0.0; n] } else { vec![] };
        let mut b_qty = if cqty { vec![0.0; n] } else { vec![] };
        let mut b_b = if cb { vec![0.0; k] } else { vec![] };
        let mut b_rsd = if cr { vec![0.0; n] } else { vec![] };
        let mut b_xb = if cxb { vec![0.0; n] } else { vec![] };
        let mut o = Qrsl {
            qy: cqy.then_some(b_qy.as_mut_slice()),
            qty: cqty.then_some(b_qty.as_mut_slice()),
            b: cb.then_some(b_b.as_mut_slice()),
            rsd: cr.then_some(b_rsd.as_mut_slice()),
            xb: cxb.then_some(b_xb.as_mut_slice()),
        };
        let rv = linpack::dqrsl(sl_mut(x, ldx * k), ldx, n, k, sl(qraux, k), &yv, &mut o, job);
        if cqy {
            sl_mut(qy, n).copy_from_slice(&b_qy);
        }
        if cqty {
            sl_mut(qty, n).copy_from_slice(&b_qty);
        }
        if cb && k > 0 && !(n == 1 && rv != 0) {
            sl_mut(b, k).copy_from_slice(&b_b);
        }
        if cr {
            sl_mut(rsd, n).copy_from_slice(&b_rsd);
        }
        if cxb {
            sl_mut(xb, n).copy_from_slice(&b_xb);
        }
        *info = rv;
    }
}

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
        let jpvt = if p == 0 { &mut [] } else { std::slice::from_raw_parts_mut(jpvt, p) };
        // `dqrls` leaves `qty` untouched when rank `k == 0` (it only calls
        // `dqrsl` for `k > 0`), so the caller's distinct output buffers can be
        // written directly without temporary allocations or copy-backs.
        let kv = linpack::dqrls(
            sl_mut(x, n * p),
            n,
            p,
            &yv,
            ny,
            *tol,
            sl_mut(b, p * ny),
            sl_mut(rsd, n * ny),
            sl_mut(qty, n * ny),
            jpvt,
            sl_mut(qraux, p),
            sl_mut(work, 2 * p),
        );
        *k = kv as c_int;
    }
}

unsafe fn qrutl_c(
    what: QrUtil,
    x: *mut f64,
    n: *const c_int,
    k: *const c_int,
    qraux: *const f64,
    y: *mut f64,
    ny: *const c_int,
    out: *mut f64,
    out_len: usize,
) -> c_int {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (n, k, ny) = (us(*n), us(*k), us(*ny));
        let mut yv = sl(y, n * ny).to_vec();
        let mut ov = vec![0.0; out_len];
        let info = linpack::dqrutl(what, sl_mut(x, n * k), n, k, sl(qraux, k), &mut yv, ny, &mut ov);
        if matches!(what, QrUtil::Coef | QrUtil::Rsd | QrUtil::Xb) {
            sl_mut(y, n * ny).copy_from_slice(&yv);
        }
        sl_mut(out, out_len).copy_from_slice(&ov);
        info
    }
}

// R: appl/dqrutl.f:dqrcf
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

// R: appl/dqrutl.f:dqrqty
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

// R: appl/dqrutl.f:dqrqy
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

// R: appl/dqrutl.f:dqrrsd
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

// R: appl/dqrutl.f:dqrxb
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
        let (ldx, n, p) = (us(*ldx), us(*n), us(*p));
        let jpvt_sl = if p == 0 || *job == 0 { &mut [] } else { std::slice::from_raw_parts_mut(jpvt, p) };
        let work_sl = if p == 0 || *job == 0 { &mut [] } else { sl_mut(work, p) };
        linpack::dqrdc(sl_mut(x, ldx * p), ldx, n, p, sl_mut(qraux, p), jpvt_sl, work_sl, *job);
    }
}

// R: appl/dpofa.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dpofa_(a: *mut f64, lda: *const c_int, n: *const c_int, info: *mut c_int) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (lda, n) = (us(*lda), us(*n));
        *info = linpack::dpofa(sl_mut(a, lda * n), lda, n);
    }
}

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
        let (ldt, n) = (us(*ldt), us(*n));
        *info = linpack::dtrsl(sl(t, ldt * n), ldt, n, sl_mut(b, n), *job);
    }
}

// R: appl/dpbfa.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dpbfa_(abd: *mut f64, lda: *const c_int, n: *const c_int, m: *const c_int, info: *mut c_int) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (lda, n, m) = (us(*lda), us(*n), us(*m));
        *info = linpack::dpbfa(sl_mut(abd, lda * n), lda, n, m);
    }
}

// R: appl/dpbsl.f
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dpbsl_(abd: *mut f64, lda: *const c_int, n: *const c_int, m: *const c_int, b: *mut f64) {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    unsafe {
        let (lda, n, m) = (us(*lda), us(*n), us(*m));
        linpack::dpbsl(sl(abd, lda * n), lda, n, m, sl_mut(b, n));
    }
}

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
        let (nu, pu, job) = (us(*n), us(*p), *job);
        let jobu = (job % 100) / 10;
        let ncu = if jobu > 1 { nu.min(pu) } else { nu };
        let u_sl = if jobu != 0 { sl_mut(u, ldu * ncu) } else { &mut [] };
        let v_sl = if job % 10 != 0 { sl_mut(v, ldv * pu) } else { &mut [] };
        let s_len = pu.min(nu + 1); // dsvdc.f: m = min(p, n + 1)
        *info = linpack::dsvdc(
            sl_mut(x, ldx * pu),
            ldx,
            nu,
            pu,
            sl_mut(s, s_len),
            sl_mut(e, pu.max(s_len)),
            u_sl,
            ldu,
            v_sl,
            ldv,
            sl_mut(work, nu),
            job,
        );
    }
}

// ---- d1mach & interv (pure leaves) ------------------------------------------

// R: nmath/d1mach.c:Rf_d1mach
#[unsafe(no_mangle)]
pub extern "C" fn Rf_d1mach(i: c_int) -> f64 {
    linpack::d1mach(i)
}

// R: nmath/d1mach.c:d1mach_
#[unsafe(no_mangle)]
pub unsafe extern "C" fn d1mach_(i: *const c_int) -> f64 {
    // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
    linpack::d1mach(unsafe { *i })
}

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
        let (idx, flag) =
            linpack::find_interval2(sl(xt, us(n)), x, rightmost_closed != 0, all_inside != 0, left_open != 0, ilo);
        *mflag = flag;
        idx
    }
}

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
    let nc = if nchar < 0 { len } else { nchar as usize };
    if nc > 255 {
        cx.warning(&format!("invalid character length in '{what}'"))?;
    } else if nc > 0 && !label.is_null() {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let b = unsafe { std::slice::from_raw_parts(label.cast::<u8>(), nc) };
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
    // R: util.c:F77_SUB(rchkusr)
    [0] fn rchkusr_() -> () => |cx, _s| {
        cx.check_user_interrupt()
    }

    // R: main/xxxpr.f:intpr
    [5] fn intpr_(l: *const c_char, nchar: *const c_int, data: *const c_int, ndata: *const c_int, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        unsafe {
            print_label(cx, l, *nchar, len, "intpr")?;
            print_ints(cx, data, *ndata)
        }
    }

    // R: main/xxxpr.f:dblepr
    [5] fn dblepr_(l: *const c_char, nchar: *const c_int, data: *const f64, ndata: *const c_int, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        unsafe {
            print_label(cx, l, *nchar, len, "dblepr")?;
            print_reals(cx, data, *ndata)
        }
    }

    // R: main/xxxpr.f:realpr
    [5] fn realpr_(l: *const c_char, nchar: *const c_int, data: *const f32, ndata: *const c_int, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        unsafe {
            print_label(cx, l, *nchar, len, "realpr")?;
            print_f32s(cx, data, *ndata)
        }
    }

    // R: main/xxxpr.f:intpr1
    [4] fn intpr1_(l: *const c_char, nchar: *const c_int, var: *const c_int, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and Fortran ABI (R_ext/Print.h).
        unsafe {
            print_label(cx, l, *nchar, len, "intpr")?;
            print_ints(cx, var, 1)
        }
    }

    // R: main/xxxpr.f:dblepr1
    [4] fn dblepr1_(l: *const c_char, nchar: *const c_int, var: *const f64, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and Fortran ABI (R_ext/Print.h).
        unsafe {
            print_label(cx, l, *nchar, len, "dblepr")?;
            print_reals(cx, var, 1)
        }
    }

    // R: main/xxxpr.f:realpr1
    [4] fn realpr1_(l: *const c_char, nchar: *const c_int, var: *const f32, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and Fortran ABI (R_ext/Print.h).
        unsafe {
            print_label(cx, l, *nchar, len, "realpr")?;
            print_f32s(cx, var, 1)
        }
    }

    // R: main/xxxpr.f:labelpr
    [3] fn labelpr_(l: *const c_char, nchar: *const c_int, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and Fortran ABI (R_ext/Print.h).
        unsafe {
            print_label(cx, l, *nchar, len, "intpr")
        }
    }

    // R: util.c:F77_SUB(rexit)
    [2] fn rexit_(msg: *const c_char, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let m = unsafe { fortran_msg(cx, msg, len as c_int, "error") }?;
        Err(cx.error(&m))
    }

    // R: util.c:F77_SUB(rwarn)
    [2] fn rwarn_(msg: *const c_char, len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let m = unsafe { fortran_msg(cx, msg, len as c_int, "warning") }?;
        cx.warning(&m)
    }

    // R: util.c:F77_SUB(rexitc)
    [3] fn rexitc_(msg: *const c_char, nchar: *const c_int, _len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let m = unsafe { fortran_msg(cx, msg, *nchar, "error") }?;
        Err(cx.error(&m))
    }

    // R: util.c:F77_SUB(rwarnc)
    [3] fn rwarnc_(msg: *const c_char, nchar: *const c_int, _len: usize) -> () => |cx, _s| {
        // SAFETY: caller guarantees valid pointers and array dimensions per R_ext/Linpack.h / Fortran ABI.
        let m = unsafe { fortran_msg(cx, msg, *nchar, "warning") }?;
        cx.warning(&m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dqrsl_singular_single_row_preserves_b() {
        let mut x = [0.0f64];
        let (ldx, n, k, job) = (1, 1, 1, 100);
        let qraux = [0.0f64];
        let y = [3.0f64];
        let mut qy = [0.0f64];
        let mut qty = [0.0f64];
        let mut b = [42.0f64];
        let mut rsd = [0.0f64];
        let mut xb = [0.0f64];
        let mut info = 0;
        // SAFETY: all pointers refer to stack arrays matching the passed dimensions.
        unsafe {
            dqrsl_(
                x.as_mut_ptr(),
                &ldx,
                &n,
                &k,
                qraux.as_ptr(),
                y.as_ptr(),
                qy.as_mut_ptr(),
                qty.as_mut_ptr(),
                b.as_mut_ptr(),
                rsd.as_mut_ptr(),
                xb.as_mut_ptr(),
                &job,
                &mut info,
            );
        }
        assert_eq!(info, 1);
        assert_eq!(b[0], 42.0);
    }

    #[test]
    fn dqrls_rank_zero_preserves_qty() {
        let mut x = [0.0f64; 2];
        let (n, p, ny) = (2, 1, 1);
        let y = [1.0f64, 2.0];
        let tol = 1e-7;
        let mut b = [9.0f64];
        let mut rsd = [0.0f64; 2];
        let mut qty = [7.0f64, 8.0];
        let mut k = -1;
        let mut jpvt = [1];
        let mut qraux = [0.0f64];
        let mut work = [0.0f64; 2];
        // SAFETY: all pointers refer to stack arrays matching the passed dimensions.
        unsafe {
            dqrls_(
                x.as_mut_ptr(),
                &n,
                &p,
                y.as_ptr(),
                &ny,
                &tol,
                b.as_mut_ptr(),
                rsd.as_mut_ptr(),
                qty.as_mut_ptr(),
                &mut k,
                jpvt.as_mut_ptr(),
                qraux.as_mut_ptr(),
                work.as_mut_ptr(),
            );
        }
        assert_eq!(k, 0);
        assert_eq!(b, [0.0]);
        assert_eq!(rsd, [1.0, 2.0]);
        assert_eq!(qty, [7.0, 8.0]);
    }

    #[test]
    fn xxxpr1_and_labelpr_match_gnu_r_formatting() {
        use std::io::{self, Write};
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let cx = iso.cx();
        robigo_rt::install(cx);
        crate::install(cx);

        let out = SharedBuf::default();
        let err = SharedBuf::default();
        let old = cx.replace_console(robigo_rtcore::Console::new(Box::new(out.clone()), Box::new(err.clone())));

        unsafe extern "C" fn call_all() {
            let lbl = b"hello world";
            let nc_normal: c_int = 5;
            let nc_neg: c_int = -1;
            let nc_zero: c_int = 0;
            let iv: c_int = 42;
            let dv: f64 = 1.5;
            let fv: f32 = 2.25;
            // SAFETY: stack values match the Fortran ABI parameter types and lengths.
            unsafe {
                intpr1_(lbl.as_ptr().cast(), &nc_normal, &iv, lbl.len());
                intpr1_(lbl.as_ptr().cast(), &nc_neg, &iv, lbl.len());
                intpr1_(lbl.as_ptr().cast(), &nc_zero, &iv, lbl.len());
                realpr1_(lbl.as_ptr().cast(), &nc_normal, &fv, lbl.len());
                dblepr1_(lbl.as_ptr().cast(), &nc_neg, &dv, lbl.len());
                labelpr_(lbl.as_ptr().cast(), &nc_normal, lbl.len());
                labelpr_(lbl.as_ptr().cast(), &nc_neg, lbl.len());
                labelpr_(lbl.as_ptr().cast(), &nc_zero, lbl.len());
            }
        }

        // SAFETY: invoking our own `entry!` wrappers inside a native segment on the isolate's thread.
        unsafe {
            cx.call_c(call_all as unsafe extern "C" fn(), [], 0).unwrap();
        }
        let got_out = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let got_err = String::from_utf8(err.0.lock().unwrap().clone()).unwrap();
        assert_eq!(
            got_out,
            concat!(
                "hello\n[1] 42\n",
                "hello world\n[1] 42\n",
                "[1] 42\n",
                "hello\n[1] 2.25\n",
                "hello world\n[1] 1.5\n",
                "hello\n",
                "hello world\n",
            )
        );
        assert!(got_err.is_empty(), "unexpected stderr: {got_err:?}");

        // nc > 255 emits GNU R's exact warning text (xxxpr.f forwards to intpr0/realp0/dblep0).
        out.0.lock().unwrap().clear();
        err.0.lock().unwrap().clear();
        unsafe extern "C" fn call_too_long() {
            let lbl = b"x";
            let nc_bad: c_int = 256;
            let iv: c_int = 7;
            let dv: f64 = 3.0;
            let fv: f32 = 4.0;
            // SAFETY: stack values match the Fortran ABI parameter types; `print_label` warns before reading `lbl`.
            unsafe {
                intpr1_(lbl.as_ptr().cast(), &nc_bad, &iv, 1);
                realpr1_(lbl.as_ptr().cast(), &nc_bad, &fv, 1);
                dblepr1_(lbl.as_ptr().cast(), &nc_bad, &dv, 1);
            }
        }
        // SAFETY: invoking our own `entry!` wrappers inside a native segment on the isolate's thread.
        unsafe {
            cx.call_c(call_too_long as unsafe extern "C" fn(), [], 0).unwrap();
        }
        // Default warn=0 collects warnings until PrintWarnings runs.
        robigo_rt::conditions::print_warnings(cx);
        let got_out = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let got_err = String::from_utf8(err.0.lock().unwrap().clone()).unwrap();
        assert_eq!(got_out, "[1] 7\n[1] 4\n[1] 3\n");
        assert!(got_err.contains("invalid character length in 'intpr'"), "stderr: {got_err:?}");
        assert!(got_err.contains("invalid character length in 'realpr'"), "stderr: {got_err:?}");
        assert!(got_err.contains("invalid character length in 'dblepr'"), "stderr: {got_err:?}");

        // Dedicated labelpr_ nc > 255 warning check, separate from intpr1_.
        out.0.lock().unwrap().clear();
        err.0.lock().unwrap().clear();
        unsafe extern "C" fn call_labelpr_too_long() {
            let lbl = b"x";
            let nc_bad: c_int = 256;
            // SAFETY: stack values match the Fortran ABI parameter types; `print_label` warns before reading `lbl`.
            unsafe {
                labelpr_(lbl.as_ptr().cast(), &nc_bad, 1);
            }
        }
        // SAFETY: invoking our own `entry!` wrapper inside a native segment on the isolate's thread.
        unsafe {
            cx.call_c(call_labelpr_too_long as unsafe extern "C" fn(), [], 0).unwrap();
        }
        robigo_rt::conditions::print_warnings(cx);
        let got_out = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let got_err = String::from_utf8(err.0.lock().unwrap().clone()).unwrap();
        assert!(got_out.is_empty(), "unexpected stdout from labelpr_(nc=256): {got_out:?}");
        assert!(got_err.contains("invalid character length in 'intpr'"), "labelpr_ stderr: {got_err:?}");

        cx.replace_console(old);
    }
}
