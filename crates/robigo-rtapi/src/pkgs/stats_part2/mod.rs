//! Pure-Rust replacement for Part 2 of GNU R 4.6.2's `stats.so`
//! (28 implementation C files + all 14 `.Fortran` entries from `stats/src/init.c`,
//! `docs/g3.md` §10, §14.2 M8 L4).
//!
//! All entry points delegate to `#[cold]` implementations so startup
//! (`--vanilla -e 1`) faults zero extra `.text` pages. Wiring into `rdynload.rs`
//! happens in the follow-up PR that combines Part 1 (`pkgs/stats/`) and Part 2
//! (`pkgs/stats_part2/`).

mod cluster;
mod exact_tests;
mod fortran_abi;
mod helpers;
mod lm_wishart;
mod loess_sbart_port;
mod rank_tests;
mod ts_arima;
mod ts_misc;

use robigo_rtcore::Sexp;
use std::ffi::{CStr, c_char, c_int, c_void};

/// Entry-point table tuple: `(symbol_name, fn_ptr, num_args)` matching `rdynload::builtin_dll`.
pub(crate) type EntryDef = (&'static [u8], *const c_void, i32);

/// Machine-entry stub for `>= 6`-argument `.Call` / `.C` / `.Fortran` entries on x86-64 SysV.
///
/// Mirrors `crate::entry!`'s exact GC scan boundary contract: pushes the callee-saved registers
/// just below C's return address so `lo` (address of pushed `r15`) closes the C segment with no
/// Rust frame inside it, spills the 6 register arguments below `lo`, and passes `stack_args`
/// pointing to C's stack arguments above `lo`.
macro_rules! entry_many {
    (
        $(
            $(#[$m:meta])*
            fn $name:ident(
                $a0:ident: $t0:ty,
                $a1:ident: $t1:ty,
                $a2:ident: $t2:ty,
                $a3:ident: $t3:ty,
                $a4:ident: $t4:ty,
                $a5:ident: $t5:ty
                $(, $as:ident: $ts:ty)* $(,)?
            ) -> $ret:ty => |$cx:ident, $s:ident| $body:block
        )*
    ) => {$(
        const _: () = assert!(
            <$t0 as crate::entry::CArg<'static>>::INT
                && <$t1 as crate::entry::CArg<'static>>::INT
                && <$t2 as crate::entry::CArg<'static>>::INT
                && <$t3 as crate::entry::CArg<'static>>::INT
                && <$t4 as crate::entry::CArg<'static>>::INT
                && <$t5 as crate::entry::CArg<'static>>::INT
                $(&& <$ts as crate::entry::CArg<'static>>::INT)*
                && ::core::mem::size_of::<$t0>() <= 8
                && ::core::mem::size_of::<$t1>() <= 8
                && ::core::mem::size_of::<$t2>() <= 8
                && ::core::mem::size_of::<$t3>() <= 8
                && ::core::mem::size_of::<$t4>() <= 8
                && ::core::mem::size_of::<$t5>() <= 8
                $(&& ::core::mem::size_of::<$ts>() <= 8)*
                && ::core::mem::size_of::<<$ret as crate::entry::CRet>::C>() <= 8
        );
        $(#[$m])*
        #[allow(non_snake_case, dead_code, clippy::too_many_arguments)]
        #[unsafe(naked)]
        pub(crate) unsafe extern "C" fn $name(
            $a0: $t0,
            $a1: $t1,
            $a2: $t2,
            $a3: $t3,
            $a4: $t4,
            $a5: $t5
            $(, $as: $ts)*
        ) -> $ret {
            // SAFETY: x86-64 SysV naked stub establishing the C scan-segment boundary at `r15`
            // (`lo`), spilling `rdi..r9` below `lo`, and forwarding C's stack args (`[rsp + 56]`).
            ::core::arch::naked_asm!(
                "push rbp",
                "push rbx",
                "push r12",
                "push r13",
                "push r14",
                "push r15",
                "mov rax, rsp",
                "lea r10, [rsp + 56]",
                "push r9",
                "push r8",
                "push rcx",
                "push rdx",
                "push rsi",
                "push rdi",
                "mov rdi, rax",
                "mov rsi, rsp",
                "mov rdx, r10",
                "sub rsp, 8",
                "call {body}",
                "add rsp, 56",
                "pop r15",
                "pop r14",
                "pop r13",
                "pop r12",
                "pop rbx",
                "pop rbp",
                "ret",
                body = sym $name::body,
            );
        }
        #[allow(non_snake_case, dead_code)]
        mod $name {
            use super::*;
            /// # Safety
            /// Invoked only by `$name`'s naked stub with `lo` at the lowest pushed
            /// callee-saved register, `reg_args` pointing to the 6 spilled register args,
            /// and `stack_args` pointing to the caller's stack args.
            #[cold]
            pub(super) unsafe extern "C" fn body(
                lo: usize,
                reg_args: *const usize,
                stack_args: *const usize,
            ) -> $ret {
                let mut seg = crate::entry::ScanSegmentNode::new();
                // SAFETY: `reg_args` holds the 6 spilled integer register arguments.
                let ($a0, $a1, $a2, $a3, $a4, $a5) = unsafe {
                    (
                        *(reg_args as *const $t0),
                        *(reg_args.add(1) as *const $t1),
                        *(reg_args.add(2) as *const $t2),
                        *(reg_args.add(3) as *const $t3),
                        *(reg_args.add(4) as *const $t4),
                        *(reg_args.add(5) as *const $t5),
                    )
                };
                let mut _stack_idx = 0usize;
                $(
                    // SAFETY: `stack_args` holds C's stack arguments in SysV order.
                    let $as: $ts = unsafe { *(stack_args.add(_stack_idx) as *const $ts) };
                    _stack_idx += 1;
                )*
                let _ = (stack_args, _stack_idx);
                let f = |$cx: &mut ::robigo_rtcore::Cx| {
                    $cx.scope(|$cx, $s| -> ::robigo_rtcore::RResult<$ret> {
                        let $a0 = crate::entry::CArg::enter($a0, $cx, $s);
                        let $a1 = crate::entry::CArg::enter($a1, $cx, $s);
                        let $a2 = crate::entry::CArg::enter($a2, $cx, $s);
                        let $a3 = crate::entry::CArg::enter($a3, $cx, $s);
                        let $a4 = crate::entry::CArg::enter($a4, $cx, $s);
                        let $a5 = crate::entry::CArg::enter($a5, $cx, $s);
                        $(let $as = crate::entry::CArg::enter($as, $cx, $s);)*
                        $body
                    })
                };
                // SAFETY: `lo` is the stub's lowest callee-saved register, `seg` lives in
                // this frame below `lo`, and this frame holds nothing to drop on exit.
                unsafe { crate::entry::run(lo, seg.get(), f) }
            }
        }
    )*};
}

// =========================================================================
// `<= 5`-argument `.Call` & `.Fortran` entries via `crate::entry!`
// =========================================================================

// Not yet wired into `rdynload.rs` (follow-up wiring PR combines Part 1 + Part 2).
#[allow(dead_code)]
mod entries {
    use super::*;

    crate::entry! {
        // ---- rank_tests.rs ----
        [3] fn robigo_rtapi_stats2_pAnsari(q: Sexp, sm: Sexp, sn: Sexp) -> Sexp => |cx, s| {
            rank_tests::p_ansari(cx, s, q, sm, sn)
        }
        [3] fn robigo_rtapi_stats2_qAnsari(p: Sexp, sm: Sexp, sn: Sexp) -> Sexp => |cx, s| {
            rank_tests::q_ansari(cx, s, p, sm, sn)
        }
        [2] fn robigo_rtapi_stats2_pKendall(q: Sexp, sn: Sexp) -> Sexp => |cx, s| {
            rank_tests::p_kendall(cx, s, q, sn)
        }
        [3] fn robigo_rtapi_stats2_pRho(q: Sexp, sn: Sexp, lower: Sexp) -> Sexp => |cx, s| {
            rank_tests::p_rho(cx, s, q, sn, lower)
        }
        [1] fn robigo_rtapi_stats2_SWilk(x: Sexp) -> Sexp => |cx, s| {
            rank_tests::swilk(cx, s, x)
        }

        // ---- exact_tests.rs ----
        [4] fn robigo_rtapi_stats2_Fexact(x: Sexp, pars: Sexp, work: Sexp, smult: Sexp) -> Sexp => |cx, s| {
            exact_tests::fexact(cx, s, x, pars, work, smult)
        }
        [3] fn robigo_rtapi_stats2_Fisher_sim(sr: Sexp, sc: Sexp, sb: Sexp) -> Sexp => |cx, s| {
            exact_tests::fisher_sim(cx, s, sr, sc, sb)
        }
        [4] fn robigo_rtapi_stats2_chisq_sim(sr: Sexp, sc: Sexp, sb: Sexp, se: Sexp) -> Sexp => |cx, s| {
            exact_tests::chisq_sim(cx, s, sr, sc, sb, se)
        }
        [5] fn robigo_rtapi_stats2_d2x2xk(sk: Sexp, m: Sexp, n: Sexp, t: Sexp, srn: Sexp) -> Sexp => |cx, s| {
            exact_tests::d2x2xk(cx, s, sk, m, n, t, srn)
        }
        [2] fn robigo_rtapi_stats2_pkolmogorov_two_exact(sq: Sexp, sn: Sexp) -> Sexp => |cx, s| {
            exact_tests::pkolmogorov_two_exact(cx, s, sq, sn)
        }
        [3] fn robigo_rtapi_stats2_pkolmogorov_two_limit(sq: Sexp, slower: Sexp, stol: Sexp) -> Sexp => |cx, s| {
            exact_tests::pkolmogorov_two_limit(cx, s, sq, slower, stol)
        }
        [4] fn robigo_rtapi_stats2_Smirnov_sim(sr: Sexp, sc: Sexp, sb: Sexp, twosided: Sexp) -> Sexp => |cx, s| {
            exact_tests::smirnov_sim(cx, s, sr, sc, sb, twosided)
        }
        [1] fn robigo_rtapi_stats2_dpermdist1(x: Sexp) -> Sexp => |cx, s| {
            exact_tests::dpermdist1(cx, s, x)
        }
        [2] fn robigo_rtapi_stats2_dpermdist2(x: Sexp, m: Sexp) -> Sexp => |cx, s| {
            exact_tests::dpermdist2(cx, s, x, m)
        }

        // ---- ts_misc.rs ----
        [4] fn robigo_rtapi_stats2_cfilter(sx: Sexp, sf: Sexp, ss: Sexp, sc: Sexp) -> Sexp => |cx, s| {
            ts_misc::cfilter(cx, s, sx, sf, ss, sc)
        }
        [3] fn robigo_rtapi_stats2_rfilter(sx: Sexp, sf: Sexp, so: Sexp) -> Sexp => |cx, s| {
            ts_misc::rfilter(cx, s, sx, sf, so)
        }
        [3] fn robigo_rtapi_stats2_acf(sx: Sexp, lmax: Sexp, scor: Sexp) -> Sexp => |cx, s| {
            ts_misc::acf(cx, s, sx, lmax, scor)
        }
        [2] fn robigo_rtapi_stats2_pp_sum(u: Sexp, sl: Sexp) -> Sexp => |cx, s| {
            ts_misc::pp_sum(cx, s, u, sl)
        }
        [3] fn robigo_rtapi_stats2_intgrt_vec(x: Sexp, xi: Sexp, slag: Sexp) -> Sexp => |cx, s| {
            ts_misc::intgrt_vec(cx, s, x, xi, slag)
        }
        [2] fn robigo_rtapi_stats2_Burg(x: Sexp, order: Sexp) -> Sexp => |cx, s| {
            ts_misc::burg(cx, s, x, order)
        }

        // ---- ts_arima.rs (pacf.c + arima.c, <= 5 args) ----
        [2] fn robigo_rtapi_stats2_pacf1(acf: Sexp, lmax: Sexp) -> Sexp => |cx, s| {
            ts_arima::pacf1(cx, s, acf, lmax)
        }
        [1] fn robigo_rtapi_stats2_free_starma(pg: Sexp) -> Sexp => |cx, s| {
            ts_arima::free_starma(cx, s, pg)
        }
        [2] fn robigo_rtapi_stats2_Starma_method(pg: Sexp, method: Sexp) -> Sexp => |cx, s| {
            ts_arima::starma_method(cx, s, pg, method)
        }
        [2] fn robigo_rtapi_stats2_Dotrans(pg: Sexp, x: Sexp) -> Sexp => |cx, s| {
            ts_arima::dotrans(cx, s, pg, x)
        }
        [2] fn robigo_rtapi_stats2_set_trans(pg: Sexp, ptrans: Sexp) -> Sexp => |cx, s| {
            ts_arima::set_trans(cx, s, pg, ptrans)
        }
        [2] fn robigo_rtapi_stats2_arma0fa(pg: Sexp, inparams: Sexp) -> Sexp => |cx, s| {
            ts_arima::arma0fa(cx, s, pg, inparams)
        }
        [1] fn robigo_rtapi_stats2_get_s2(pg: Sexp) -> Sexp => |cx, s| {
            ts_arima::get_s2(cx, s, pg)
        }
        [1] fn robigo_rtapi_stats2_get_resid(pg: Sexp) -> Sexp => |cx, s| {
            ts_arima::get_resid(cx, s, pg)
        }
        [4] fn robigo_rtapi_stats2_arma0_kfore(pg: Sexp, pd: Sexp, psd: Sexp, nahead: Sexp) -> Sexp => |cx, s| {
            ts_arima::arma0_kfore(cx, s, pg, pd, psd, nahead)
        }
        [2] fn robigo_rtapi_stats2_ar2ma(ar: Sexp, npsi: Sexp) -> Sexp => |cx, s| {
            ts_arima::ar2ma(cx, s, ar, npsi)
        }
        [2] fn robigo_rtapi_stats2_Invtrans(pg: Sexp, x: Sexp) -> Sexp => |cx, s| {
            ts_arima::invtrans(cx, s, pg, x)
        }
        [2] fn robigo_rtapi_stats2_Gradtrans(pg: Sexp, x: Sexp) -> Sexp => |cx, s| {
            ts_arima::gradtrans(cx, s, pg, x)
        }
        [3] fn robigo_rtapi_stats2_ARMAtoMA(ar: Sexp, ma: Sexp, lag_max: Sexp) -> Sexp => |cx, s| {
            ts_arima::arma_to_ma(cx, s, ar, ma, lag_max)
        }
        [5] fn robigo_rtapi_stats2_KalmanLike(sy: Sexp, smod: Sexp, sup: Sexp, op: Sexp, upd: Sexp) -> Sexp => |cx, s| {
            ts_arima::kalman_like(cx, s, sy, smod, sup, op, upd)
        }
        [3] fn robigo_rtapi_stats2_KalmanSmooth(sy: Sexp, smod: Sexp, sup: Sexp) -> Sexp => |cx, s| {
            ts_arima::kalman_smooth(cx, s, sy, smod, sup)
        }
        [3] fn robigo_rtapi_stats2_KalmanFore(nahead: Sexp, smod: Sexp, upd: Sexp) -> Sexp => |cx, s| {
            ts_arima::kalman_fore(cx, s, nahead, smod, upd)
        }
        [2] fn robigo_rtapi_stats2_ARIMA_undoPars(sin: Sexp, sarma: Sexp) -> Sexp => |cx, s| {
            ts_arima::arima_undo_pars(cx, s, sin, sarma)
        }
        [3] fn robigo_rtapi_stats2_ARIMA_transPars(sin: Sexp, sarma: Sexp, strans: Sexp) -> Sexp => |cx, s| {
            ts_arima::arima_trans_pars(cx, s, sin, sarma, strans)
        }
        [2] fn robigo_rtapi_stats2_ARIMA_Invtrans(sin: Sexp, sarma: Sexp) -> Sexp => |cx, s| {
            ts_arima::arima_invtrans(cx, s, sin, sarma)
        }
        [2] fn robigo_rtapi_stats2_ARIMA_Gradtrans(sin: Sexp, sarma: Sexp) -> Sexp => |cx, s| {
            ts_arima::arima_gradtrans(cx, s, sin, sarma)
        }
        [4] fn robigo_rtapi_stats2_ARIMA_Like(sy: Sexp, smod: Sexp, sup: Sexp, gr: Sexp) -> Sexp => |cx, s| {
            ts_arima::arima_like(cx, s, sy, smod, sup, gr)
        }
        [2] fn robigo_rtapi_stats2_TSconv(a: Sexp, b: Sexp) -> Sexp => |cx, s| {
            ts_arima::ts_conv(cx, s, a, b)
        }
        [2] fn robigo_rtapi_stats2_getQ0(sphi: Sexp, stheta: Sexp) -> Sexp => |cx, s| {
            ts_arima::get_q0(cx, s, sphi, stheta)
        }
        [3] fn robigo_rtapi_stats2_getQ0bis(sphi: Sexp, stheta: Sexp, stol: Sexp) -> Sexp => |cx, s| {
            ts_arima::get_q0_bis(cx, s, sphi, stheta, stol)
        }

        // ---- cluster.rs ----
        [4] fn robigo_rtapi_stats2_Cdist(x: Sexp, smethod: Sexp, attrs: Sexp, p: Sexp) -> Sexp => |cx, s| {
            cluster::cdist(cx, s, x, smethod, attrs, p)
        }
        [1] fn robigo_rtapi_stats2_DoubleCentre(a: Sexp) -> Sexp => |cx, s| {
            cluster::double_centre(cx, s, a)
        }
        [2] fn robigo_rtapi_stats2_cutree(merge: Sexp, which: Sexp) -> Sexp => |cx, s| {
            cluster::cutree(cx, s, merge, which)
        }

        // ---- lm_wishart.rs ----
        [4] fn robigo_rtapi_stats2_Cdqrls(x: Sexp, y: Sexp, tol: Sexp, chk: Sexp) -> Sexp => |cx, s| {
            lm_wishart::cdqrls(cx, s, x, y, tol, chk)
        }
        [3] fn robigo_rtapi_stats2_influence(mqr: Sexp, e: Sexp, stol: Sexp) -> Sexp => |cx, s| {
            lm_wishart::influence(cx, s, mqr, e, stol)
        }
        [3] fn robigo_rtapi_stats2_rWishart(ns: Sexp, nu: Sexp, scal: Sexp) -> Sexp => |cx, s| {
            lm_wishart::r_wishart(cx, s, ns, nu, scal)
        }

        // ---- loess_sbart_port.rs ----
        [3] fn robigo_rtapi_stats2_port_ivset(kind: Sexp, iv: Sexp, v: Sexp) -> Sexp => |cx, s| {
            loess_sbart_port::port_ivset(cx, s, kind, iv, v)
        }
        [5] fn robigo_rtapi_stats2_Rf_divset(alg: c_int, iv: *mut c_int, liv: c_int, lv: c_int, v: *mut f64) -> () => |cx, _s| {
            // SAFETY: C callable contract (`stats/src/port.c:Rf_divset`).
            unsafe { loess_sbart_port::rf_divset_impl(cx, alg, iv, liv, lv, v) }
        }

        // ---- fortran_abi.rs (1-arg setsmu needs Cx) ----
        [1] fn robigo_rtapi_stats2_F_setsmu(tr: *const c_int) -> () => |cx, _s| {
            // SAFETY: `.Fortran("setsmu", ...)` passes a valid `int *`.
            unsafe { fortran_abi::f_setsmu_impl(cx, tr) }
        }
    }
}

use entries::*;

// =========================================================================
// `>= 6`-argument `.Call` entries
// =========================================================================

// Not yet wired into `rdynload.rs` (follow-up wiring PR combines Part 1 + Part 2).
entry_many! {
    fn robigo_rtapi_stats2_psmirnov_exact(
        sq: Sexp,
        sm: Sexp,
        sn: Sexp,
        sz: Sexp,
        stwo: Sexp,
        slower: Sexp,
    ) -> Sexp => |cx, s| {
        exact_tests::psmirnov_exact(cx, s, sq, sm, sn, sz, stwo, slower)
    }

    fn robigo_rtapi_stats2_setup_starma(
        na: Sexp,
        x: Sexp,
        pn: Sexp,
        xreg: Sexp,
        pm: Sexp,
        dt: Sexp,
        ptrans: Sexp,
        sncond: Sexp,
    ) -> Sexp => |cx, s| {
        ts_arima::setup_starma(cx, s, na, x, pn, xreg, pm, dt, ptrans, sncond)
    }

    fn robigo_rtapi_stats2_ARIMA_CSS(
        sy: Sexp,
        sarma: Sexp,
        sphi: Sexp,
        stheta: Sexp,
        sncond: Sexp,
        give_resid: Sexp,
    ) -> Sexp => |cx, s| {
        ts_arima::arima_css(cx, s, sy, sarma, sphi, stheta, sncond, give_resid)
    }

    fn robigo_rtapi_stats2_port_nlminb(
        r_fn: Sexp,
        r_gr: Sexp,
        r_hs: Sexp,
        rho: Sexp,
        lowerb: Sexp,
        upperb: Sexp,
        d: Sexp,
        iv: Sexp,
        v: Sexp,
    ) -> Sexp => |cx, s| {
        loess_sbart_port::port_nlminb(cx, s, r_fn, r_gr, r_hs, rho, lowerb, upperb, d, iv, v)
    }

    fn robigo_rtapi_stats2_port_nlsb(
        m: Sexp,
        d: Sexp,
        gg: Sexp,
        iv: Sexp,
        v: Sexp,
        lowerb: Sexp,
        upperb: Sexp,
    ) -> Sexp => |cx, s| {
        loess_sbart_port::port_nlsb(cx, s, m, d, gg, iv, v, lowerb, upperb)
    }
}

// =========================================================================
// `.C` entry wrappers (10 routines)
// =========================================================================

#[inline]
unsafe fn c_sl<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if len == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees `ptr` is valid for `len` elements.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

#[inline]
unsafe fn c_sl_mut<'a, T>(ptr: *mut T, len: usize) -> &'a mut [T] {
    if len == 0 {
        &mut []
    } else {
        // SAFETY: caller guarantees `ptr` is valid and uniquely accessible for `len` elements.
        unsafe { std::slice::from_raw_parts_mut(ptr, len) }
    }
}

entry_many! {
    fn robigo_rtapi_stats2_loess_raw(
        y: *const f64,
        x: *const f64,
        weights: *const f64,
        robust: *const f64,
        d: *const c_int,
        n: *const c_int,
        span: *const f64,
        degree: *const c_int,
        nonparametric: *const c_int,
        drop_square: *const c_int,
        sum_drop_sqr: *const c_int,
        cell: *const f64,
        surf_stat: *const c_void,
        surface: *mut f64,
        parameter: *mut c_int,
        a: *mut c_int,
        xi: *mut f64,
        vert: *mut f64,
        vval: *mut f64,
        diagonal: *mut f64,
        tr_l: *mut f64,
        one_delta: *mut f64,
        two_delta: *mut f64,
        set_lf: *const c_int,
    ) -> () => |cx, _s| {
        // SAFETY: `.C("loess_raw", ...)` passes valid pointers matching `loess.R`.
        unsafe {
            let dv = (*d).max(0) as usize;
            let nv = (*n).max(0) as usize;
            let max_kd = nv.max(200);
            let ss_ptr = surf_stat as *const *const c_char;
            let ss = if ss_ptr.is_null() || (*ss_ptr).is_null() {
                b"".as_slice()
            } else {
                CStr::from_ptr(*ss_ptr).to_bytes()
            };
            // `loess.R` passes scalar `1` for the unused weight vector:
            // "*/none" uses `robust` only; all other modes use `weights` only.
            let uses_robust = matches!(ss, b"interpolate/none" | b"direct/none");
            let w_sl = if uses_robust { &[] } else { c_sl(weights, nv) };
            let r_sl = if uses_robust { c_sl(robust, nv) } else { &[] };
            loess_sbart_port::loess_raw_impl(
                cx,
                c_sl(y, nv),
                c_sl(x, nv * dv),
                w_sl,
                r_sl,
                dv,
                nv,
                *span,
                *degree,
                *nonparametric,
                c_sl(drop_square, dv),
                *sum_drop_sqr,
                *cell,
                ss,
                c_sl_mut(surface, nv),
                c_sl_mut(parameter, 7),
                c_sl_mut(a, max_kd),
                c_sl_mut(xi, max_kd),
                c_sl_mut(vert, 2 * dv),
                c_sl_mut(vval, (dv + 1) * max_kd),
                c_sl_mut(diagonal, nv),
                &mut *tr_l,
                &mut *one_delta,
                &mut *two_delta,
                *set_lf != 0,
            )
        }
    }

    fn robigo_rtapi_stats2_loess_dfit(
        y: *const f64,
        x: *const f64,
        x_evaluate: *const f64,
        weights: *const f64,
        span: *const f64,
        degree: *const c_int,
        nonparametric: *const c_int,
        drop_square: *const c_int,
        sum_drop_sqr: *const c_int,
        d: *const c_int,
        n: *const c_int,
        m: *const c_int,
        fit: *mut f64,
    ) -> () => |cx, _s| {
        // SAFETY: `.C("loess_dfit", ...)` passes valid pointers matching `loess.R`.
        unsafe {
            let dv = (*d).max(0) as usize;
            let nv = (*n).max(0) as usize;
            let mv = (*m).max(0) as usize;
            loess_sbart_port::loess_dfit_impl(
                cx,
                c_sl(y, nv),
                c_sl(x, nv * dv),
                c_sl(x_evaluate, mv * dv),
                c_sl(weights, nv),
                *span,
                *degree,
                *nonparametric,
                c_sl(drop_square, dv),
                *sum_drop_sqr,
                dv,
                nv,
                mv,
                c_sl_mut(fit, mv),
            )
        }
    }

    fn robigo_rtapi_stats2_loess_dfitse(
        y: *const f64,
        x: *const f64,
        x_evaluate: *const f64,
        weights: *const f64,
        robust: *const f64,
        family: *const c_int,
        span: *const f64,
        degree: *const c_int,
        nonparametric: *const c_int,
        drop_square: *const c_int,
        sum_drop_sqr: *const c_int,
        d: *const c_int,
        n: *const c_int,
        m: *const c_int,
        fit: *mut f64,
        l_mat: *mut f64,
    ) -> () => |cx, _s| {
        // SAFETY: `.C("loess_dfitse", ...)` passes valid pointers matching `loess.R`.
        unsafe {
            let dv = (*d).max(0) as usize;
            let nv = (*n).max(0) as usize;
            let mv = (*m).max(0) as usize;
            let r_sl = if *family == 0 { c_sl(robust, nv) } else { &[] };
            loess_sbart_port::loess_dfitse_impl(
                cx,
                c_sl(y, nv),
                c_sl(x, nv * dv),
                c_sl(x_evaluate, mv * dv),
                c_sl(weights, nv),
                r_sl,
                *family,
                *span,
                *degree,
                *nonparametric,
                c_sl(drop_square, dv),
                *sum_drop_sqr,
                dv,
                nv,
                mv,
                c_sl_mut(fit, mv),
                c_sl_mut(l_mat, mv * nv),
            )
        }
    }

    fn robigo_rtapi_stats2_loess_ifit(
        parameter: *const c_int,
        a: *const c_int,
        xi: *const f64,
        vert: *const f64,
        vval: *const f64,
        m: *const c_int,
        x_evaluate: *const f64,
        fit: *mut f64,
    ) -> () => |cx, _s| {
        // SAFETY: `.C("loess_ifit", ...)` passes valid pointers matching `loess.R`.
        unsafe {
            let par = c_sl(parameter, 7);
            let dv = par[0].max(0) as usize;
            let nc = par[3].max(0) as usize;
            let nv = par[4].max(0) as usize;
            let mv = (*m).max(0) as usize;
            loess_sbart_port::loess_ifit_impl(
                cx,
                par,
                c_sl(a, nc),
                c_sl(xi, nc),
                c_sl(vert, 2 * dv),
                c_sl(vval, (dv + 1) * nv),
                mv,
                c_sl(x_evaluate, mv * dv),
                c_sl_mut(fit, mv),
            )
        }
    }

    fn robigo_rtapi_stats2_loess_ise(
        y: *const f64,
        x: *const f64,
        x_evaluate: *const f64,
        weights: *const f64,
        span: *const f64,
        degree: *const c_int,
        nonparametric: *const c_int,
        drop_square: *const c_int,
        sum_drop_sqr: *const c_int,
        cell: *const f64,
        d: *const c_int,
        n: *const c_int,
        m: *const c_int,
        _fit: *mut f64,
        l_mat: *mut f64,
    ) -> () => |cx, _s| {
        // SAFETY: `.C("loess_ise", ...)` passes valid pointers matching `loess.R`.
        unsafe {
            let dv = (*d).max(0) as usize;
            let nv = (*n).max(0) as usize;
            let mv = (*m).max(0) as usize;
            loess_sbart_port::loess_ise_impl(
                cx,
                c_sl(y, nv),
                c_sl(x, nv * dv),
                c_sl(x_evaluate, mv * dv),
                c_sl(weights, nv),
                *span,
                *degree,
                *nonparametric,
                c_sl(drop_square, dv),
                *sum_drop_sqr,
                *cell,
                dv,
                nv,
                mv,
                c_sl_mut(l_mat, mv * nv),
            )
        }
    }

    fn robigo_rtapi_stats2_multi_burg(
        pn: *const c_int,
        x: *mut f64,
        pomax: *const c_int,
        pnser: *const c_int,
        coef: *mut f64,
        pacf: *mut f64,
        var: *mut f64,
        aic: *mut f64,
        porder: *mut c_int,
        useaic: *const c_int,
        vmethod: *const c_int,
    ) -> () => |cx, _s| {
        // SAFETY: `.C("multi_burg", ...)` passes valid pointers matching `ar.burg.mts`.
        unsafe {
            let n = (*pn).max(0) as usize;
            let omax = (*pomax).max(0) as usize;
            let nser = (*pnser).max(0) as usize;
            let arr_len = (omax + 1) * nser * nser;
            ts_misc::multi_burg_impl(
                cx,
                n,
                c_sl_mut(x, nser * n),
                omax,
                nser,
                c_sl_mut(coef, arr_len),
                c_sl_mut(pacf, arr_len),
                c_sl_mut(var, arr_len),
                c_sl_mut(aic, omax + 1),
                &mut *porder,
                *useaic,
                *vmethod,
            )
        }
    }

    fn robigo_rtapi_stats2_multi_yw(
        acf: *const f64,
        pn: *const c_int,
        pomax: *const c_int,
        pnser: *const c_int,
        coef: *mut f64,
        pacf: *mut f64,
        var: *mut f64,
        aic: *mut f64,
        porder: *mut c_int,
        useaic: *const c_int,
    ) -> () => |cx, _s| {
        // SAFETY: `.C("multi_yw", ...)` passes valid pointers matching `ar.yw.mts`.
        unsafe {
            let n = (*pn).max(0) as usize;
            let omax = (*pomax).max(0) as usize;
            let nser = (*pnser).max(0) as usize;
            let arr_len = (omax + 1) * nser * nser;
            ts_misc::multi_yw_impl(
                cx,
                c_sl(acf, arr_len),
                n,
                omax,
                nser,
                c_sl_mut(coef, arr_len),
                c_sl_mut(pacf, arr_len),
                c_sl_mut(var, arr_len),
                c_sl_mut(aic, omax + 1),
                &mut *porder,
                *useaic,
            )
        }
    }
}

#[allow(dead_code, non_snake_case, clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe extern "C" fn robigo_rtapi_stats2_HoltWinters(
    x: *const f64,
    xl: *const c_int,
    alpha: *const f64,
    beta: *const f64,
    gamma: *const f64,
    start_time: *const c_int,
    seasonal: *const c_int,
    period: *const c_int,
    dotrend: *const c_int,
    doseasonal: *const c_int,
    a: *const f64,
    b: *const f64,
    s: *const f64,
    sse: *mut f64,
    level: *mut f64,
    trend: *mut f64,
    season: *mut f64,
) {
    // SAFETY: `.C("HoltWinters", ...)` passes valid pointers matching `HoltWinters.R`.
    unsafe {
        let len = (*xl).max(0) as usize;
        let st = (*start_time).max(1) as usize;
        let per = (*period).max(0) as usize;
        // R allocates `len_r = xl - start_time + 1`, `level = double(len_r + 1)`,
        // `trend = double(len_r + 1)`, `seasonal = double(len_r + period)`.
        let len_r = len.saturating_sub(st - 1);
        let n_out = len_r + 1;
        let do_trend = *dotrend == 1;
        let do_seas = *doseasonal == 1;
        let b_val = if do_trend { *b } else { 0.0 };
        let s_in = if do_seas && per > 0 { c_sl(s, per) } else { &[] };
        let seas_out = if do_seas { c_sl_mut(season, len_r + per) } else { &mut [] };
        ts_misc::holt_winters_impl(
            c_sl(x, len),
            *alpha,
            *beta,
            *gamma,
            st,
            *seasonal,
            per,
            *dotrend,
            *doseasonal,
            *a,
            b_val,
            s_in,
            &mut *sse,
            c_sl_mut(level, n_out),
            c_sl_mut(trend, n_out),
            seas_out,
        );
    }
}

#[allow(dead_code, non_snake_case, clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe extern "C" fn robigo_rtapi_stats2_kmeans_Lloyd(
    x: *const f64,
    pn: *const c_int,
    pp: *const c_int,
    cen: *mut f64,
    pk: *const c_int,
    cl: *mut c_int,
    pmaxiter: *mut c_int,
    nc: *mut c_int,
    wss: *mut f64,
) {
    // SAFETY: `.C("kmeans_Lloyd", ...)` passes valid pointers matching `kmeans.R`.
    unsafe {
        let n = (*pn).max(0) as usize;
        let p = (*pp).max(0) as usize;
        let k = (*pk).max(0) as usize;
        cluster::kmeans_lloyd_impl(
            c_sl(x, n * p),
            n,
            p,
            c_sl_mut(cen, k * p),
            k,
            c_sl_mut(cl, n),
            &mut *pmaxiter,
            c_sl_mut(nc, k),
            c_sl_mut(wss, k),
        );
    }
}

#[allow(dead_code, non_snake_case, clippy::too_many_arguments)]
#[cold]
pub(crate) unsafe extern "C" fn robigo_rtapi_stats2_kmeans_MacQueen(
    x: *const f64,
    pn: *const c_int,
    pp: *const c_int,
    cen: *mut f64,
    pk: *const c_int,
    cl: *mut c_int,
    pmaxiter: *mut c_int,
    nc: *mut c_int,
    wss: *mut f64,
) {
    // SAFETY: `.C("kmeans_MacQueen", ...)` passes valid pointers matching `kmeans.R`.
    unsafe {
        let n = (*pn).max(0) as usize;
        let p = (*pp).max(0) as usize;
        let k = (*pk).max(0) as usize;
        cluster::kmeans_macqueen_impl(
            c_sl(x, n * p),
            n,
            p,
            c_sl_mut(cen, k * p),
            k,
            c_sl_mut(cl, n),
            &mut *pmaxiter,
            c_sl_mut(nc, k),
            c_sl_mut(wss, k),
        );
    }
}

// =========================================================================
// `>= 6`-argument `.Fortran` entries that need `Cx`
// =========================================================================

entry_many! {
    fn robigo_rtapi_stats2_F_setppr(
        span1: *const f64,
        alpha1: *const f64,
        optlevel: *const c_int,
        ism: *const c_int,
        df1: *const f64,
        gcvpen1: *const f64,
    ) -> () => |cx, _s| {
        // SAFETY: `.Fortran("setppr", ...)` passes valid pointers.
        unsafe { fortran_abi::f_setppr_impl(cx, span1, alpha1, optlevel, ism, df1, gcvpen1) }
    }

    fn robigo_rtapi_stats2_F_smart(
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
    ) -> () => |cx, _s| {
        // SAFETY: `.Fortran("smart", ...)` passes valid pointers.
        unsafe { fortran_abi::f_smart_impl(cx, m, mu, p, q, n, w, x, y, ww, smod, nsmod, sp, nsp, dp, ndp, edf) }
    }

    fn robigo_rtapi_stats2_F_rbart(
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
    ) -> () => |cx, _s| {
        // SAFETY: `.Fortran("rbart", ...)` passes valid pointers.
        unsafe {
            fortran_abi::f_rbart_impl(
                cx, penalt, dofoff, xs, ys, ws, ssw, n, knot, nk, coef, sz, lev, crit, iparms, spar, parms, scrtch,
                ld4, ldnk, ier,
            )
        }
    }

    fn robigo_rtapi_stats2_F_bvalus(
        n: *const c_int,
        knot: *const f64,
        coef: *const f64,
        nk: *const c_int,
        x: *const f64,
        s_out: *mut f64,
        order: *const c_int,
    ) -> () => |cx, _s| {
        // SAFETY: `.Fortran("bvalus", ...)` passes valid pointers.
        unsafe { fortran_abi::f_bvalus_impl(cx, n, knot, coef, nk, x, s_out, order) }
    }

    fn robigo_rtapi_stats2_F_supsmu(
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
    ) -> () => |cx, _s| {
        // SAFETY: `.Fortran("supsmu", ...)` passes valid pointers.
        unsafe { fortran_abi::f_supsmu_impl(cx, n, x, y, w, iper, span, alpha, smo, sc, edf) }
    }

    fn robigo_rtapi_stats2_F_kmns(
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
    ) -> () => |cx, _s| {
        // SAFETY: `.Fortran("kmns", ...)` passes valid pointers.
        unsafe {
            fortran_abi::f_kmns_impl(cx, a, m, n, c, k, ic1, ic2, nc, an1, an2, ncp, d, itran, live, iter, wss, ifault)
        }
    }
}

// =========================================================================
// Registration tables matching `stats/src/init.c`
// =========================================================================

pub(crate) const PART2_C_ENTRIES: &[EntryDef] = &[
    (b"loess_raw", robigo_rtapi_stats2_loess_raw as *const c_void, 24),
    (b"loess_dfit", robigo_rtapi_stats2_loess_dfit as *const c_void, 13),
    (b"loess_dfitse", robigo_rtapi_stats2_loess_dfitse as *const c_void, 16),
    (b"loess_ifit", robigo_rtapi_stats2_loess_ifit as *const c_void, 8),
    (b"loess_ise", robigo_rtapi_stats2_loess_ise as *const c_void, 15),
    (b"multi_burg", robigo_rtapi_stats2_multi_burg as *const c_void, 11),
    (b"multi_yw", robigo_rtapi_stats2_multi_yw as *const c_void, 10),
    (b"HoltWinters", robigo_rtapi_stats2_HoltWinters as *const c_void, 17),
    (b"kmeans_Lloyd", robigo_rtapi_stats2_kmeans_Lloyd as *const c_void, 9),
    (b"kmeans_MacQueen", robigo_rtapi_stats2_kmeans_MacQueen as *const c_void, 9),
];

pub(crate) const PART2_CALL_ENTRIES: &[EntryDef] = &[
    (b"cutree", robigo_rtapi_stats2_cutree as *const c_void, 2),
    (b"setup_starma", robigo_rtapi_stats2_setup_starma as *const c_void, 8),
    (b"free_starma", robigo_rtapi_stats2_free_starma as *const c_void, 1),
    (b"set_trans", robigo_rtapi_stats2_set_trans as *const c_void, 2),
    (b"arma0fa", robigo_rtapi_stats2_arma0fa as *const c_void, 2),
    (b"get_s2", robigo_rtapi_stats2_get_s2 as *const c_void, 1),
    (b"get_resid", robigo_rtapi_stats2_get_resid as *const c_void, 1),
    (b"Dotrans", robigo_rtapi_stats2_Dotrans as *const c_void, 2),
    (b"arma0_kfore", robigo_rtapi_stats2_arma0_kfore as *const c_void, 4),
    (b"Starma_method", robigo_rtapi_stats2_Starma_method as *const c_void, 2),
    (b"Invtrans", robigo_rtapi_stats2_Invtrans as *const c_void, 2),
    (b"Gradtrans", robigo_rtapi_stats2_Gradtrans as *const c_void, 2),
    (b"ARMAtoMA", robigo_rtapi_stats2_ARMAtoMA as *const c_void, 3),
    (b"KalmanLike", robigo_rtapi_stats2_KalmanLike as *const c_void, 5),
    (b"KalmanFore", robigo_rtapi_stats2_KalmanFore as *const c_void, 3),
    (b"KalmanSmooth", robigo_rtapi_stats2_KalmanSmooth as *const c_void, 3),
    (b"ARIMA_undoPars", robigo_rtapi_stats2_ARIMA_undoPars as *const c_void, 2),
    (b"ARIMA_transPars", robigo_rtapi_stats2_ARIMA_transPars as *const c_void, 3),
    (b"ARIMA_Invtrans", robigo_rtapi_stats2_ARIMA_Invtrans as *const c_void, 2),
    (b"ARIMA_Gradtrans", robigo_rtapi_stats2_ARIMA_Gradtrans as *const c_void, 2),
    (b"ARIMA_Like", robigo_rtapi_stats2_ARIMA_Like as *const c_void, 4),
    (b"ARIMA_CSS", robigo_rtapi_stats2_ARIMA_CSS as *const c_void, 6),
    (b"TSconv", robigo_rtapi_stats2_TSconv as *const c_void, 2),
    (b"getQ0", robigo_rtapi_stats2_getQ0 as *const c_void, 2),
    (b"getQ0bis", robigo_rtapi_stats2_getQ0bis as *const c_void, 3),
    (b"port_ivset", robigo_rtapi_stats2_port_ivset as *const c_void, 3),
    (b"port_nlminb", robigo_rtapi_stats2_port_nlminb as *const c_void, 9),
    (b"port_nlsb", robigo_rtapi_stats2_port_nlsb as *const c_void, 7),
    (b"rWishart", robigo_rtapi_stats2_rWishart as *const c_void, 3),
    (b"Cdqrls", robigo_rtapi_stats2_Cdqrls as *const c_void, 4),
    (b"Cdist", robigo_rtapi_stats2_Cdist as *const c_void, 4),
    (b"cfilter", robigo_rtapi_stats2_cfilter as *const c_void, 4),
    (b"rfilter", robigo_rtapi_stats2_rfilter as *const c_void, 3),
    (b"DoubleCentre", robigo_rtapi_stats2_DoubleCentre as *const c_void, 1),
    (b"influence", robigo_rtapi_stats2_influence as *const c_void, 3),
    (b"pkolmogorov_two_exact", robigo_rtapi_stats2_pkolmogorov_two_exact as *const c_void, 2),
    (b"pkolmogorov_two_limit", robigo_rtapi_stats2_pkolmogorov_two_limit as *const c_void, 3),
    (b"psmirnov_exact", robigo_rtapi_stats2_psmirnov_exact as *const c_void, 6),
    (b"pAnsari", robigo_rtapi_stats2_pAnsari as *const c_void, 3),
    (b"qAnsari", robigo_rtapi_stats2_qAnsari as *const c_void, 3),
    (b"pKendall", robigo_rtapi_stats2_pKendall as *const c_void, 2),
    (b"pRho", robigo_rtapi_stats2_pRho as *const c_void, 3),
    (b"SWilk", robigo_rtapi_stats2_SWilk as *const c_void, 1),
    (b"acf", robigo_rtapi_stats2_acf as *const c_void, 3),
    (b"pacf1", robigo_rtapi_stats2_pacf1 as *const c_void, 2),
    (b"ar2ma", robigo_rtapi_stats2_ar2ma as *const c_void, 2),
    (b"Burg", robigo_rtapi_stats2_Burg as *const c_void, 2),
    (b"intgrt_vec", robigo_rtapi_stats2_intgrt_vec as *const c_void, 3),
    (b"pp_sum", robigo_rtapi_stats2_pp_sum as *const c_void, 2),
    (b"Fexact", robigo_rtapi_stats2_Fexact as *const c_void, 4),
    (b"Fisher_sim", robigo_rtapi_stats2_Fisher_sim as *const c_void, 3),
    (b"chisq_sim", robigo_rtapi_stats2_chisq_sim as *const c_void, 4),
    (b"d2x2xk", robigo_rtapi_stats2_d2x2xk as *const c_void, 5),
    (b"Smirnov_sim", robigo_rtapi_stats2_Smirnov_sim as *const c_void, 4),
    (b"dpermdist1", robigo_rtapi_stats2_dpermdist1 as *const c_void, 1),
    (b"dpermdist2", robigo_rtapi_stats2_dpermdist2 as *const c_void, 2),
];

pub(crate) const PART2_FORTRAN_ENTRIES: &[EntryDef] = &[
    (b"lowesw", fortran_abi::f_lowesw as *const c_void, 4),
    (b"lowesp", fortran_abi::f_lowesp as *const c_void, 7),
    (b"setppr", robigo_rtapi_stats2_F_setppr as *const c_void, 6),
    (b"smart", robigo_rtapi_stats2_F_smart as *const c_void, 16),
    (b"pppred", fortran_abi::f_pppred as *const c_void, 5),
    (b"setsmu", robigo_rtapi_stats2_F_setsmu as *const c_void, 1),
    (b"rbart", robigo_rtapi_stats2_F_rbart as *const c_void, 20),
    (b"bvalus", robigo_rtapi_stats2_F_bvalus as *const c_void, 7),
    (b"supsmu", robigo_rtapi_stats2_F_supsmu as *const c_void, 10),
    (b"hclust", fortran_abi::f_hclust as *const c_void, 10),
    (b"hcass2", fortran_abi::f_hcass2 as *const c_void, 6),
    (b"kmns", robigo_rtapi_stats2_F_kmns as *const c_void, 17),
    (b"eureka", fortran_abi::f_eureka as *const c_void, 6),
    (b"stl", fortran_abi::f_stl as *const c_void, 17),
];

pub(crate) const PART2_EXT_ENTRIES: &[EntryDef] = &[];

/// Register `stats` Part 2 C callables (`R_init_stats`: `nlminb_iterate`, `nlsb_iterate`,
/// `Rf_divset`, `dpermdist1`, `dpermdist2`).
#[cold]
pub(crate) fn register_ccallables(cx: &robigo_rtcore::Cx) {
    crate::rdynload::register_ccallable(
        cx,
        "stats",
        "nlminb_iterate",
        loess_sbart_port::c_nlminb_iterate as *const c_void,
    );
    crate::rdynload::register_ccallable(cx, "stats", "nlsb_iterate", loess_sbart_port::c_nlsb_iterate as *const c_void);
    crate::rdynload::register_ccallable(cx, "stats", "Rf_divset", robigo_rtapi_stats2_Rf_divset as *const c_void);
    crate::rdynload::register_ccallable(cx, "stats", "dpermdist1", robigo_rtapi_stats2_dpermdist1 as *const c_void);
    crate::rdynload::register_ccallable(cx, "stats", "dpermdist2", robigo_rtapi_stats2_dpermdist2 as *const c_void);
}
