//! arithmetic.c's mathematical functions: `do_math1`'s rows (`floor`,
//! `ceiling`, `sqrt`, `sign`, `exp` ... `tanpi`, with `math1` and
//! `math1_ari`), `trunc` (`do_trunc`), `abs` (`do_abs`), and `log`, `log2`
//! and `log10` (`do_log`, `do_log1arg`, with `math2`), `round` and
//! `signif` (`do_Math2`, with `math2` and complex.c's `complex_math2`). All
//! are "Math" group generics.

use crate::attrib::Attrs;
use crate::registry::Builtin;
use crate::util::{is_numeric, not_yet};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Built, Cx, Diag, Dispatched, Generic, Out, RResult, Rcomplex, Ref, Root, View};

const NONNUM: &str = "non-numeric argument to mathematical function";

/// `DispatchGroup("Math", ...)` for an object argument.
pub(crate) fn math_dispatch<'o>(
    cx: &mut Cx,
    g: &'static Generic,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'o>,
) -> RResult<Dispatched<'o>> {
    if !args.is_empty() && args.get(cx, 0).is_object() {
        cx.try_dispatch(g, call, args, env, out)
    } else {
        Ok(Dispatched::Default(out))
    }
}

/// The double coercion of a numeric vector's elements (`coerceVector(sa,
/// REALSXP)`: an integer or logical NA is NA_real_).
fn reals(x: Ref<'_>) -> Option<Vec<f64>> {
    let int = |i: i32| if i == i32::MIN { robigo_text::NA_REAL } else { i as f64 };
    Some(match x.view() {
        View::Real(v) => v.as_slice().unwrap().to_vec(),
        View::Int(v) => v.as_slice().unwrap().iter().map(|&i| int(i)).collect(),
        View::Lgl(v) => v.as_slice().unwrap().iter().map(|i| int(i.0)).collect(),
        _ => return None,
    })
}

/// Raise, as `warning()`s, what nmath's `ML_WARNING`/`MATHLIB_WARNING`
/// queued.
// R: nmath/nmath.h:MATHLIB_WARNING
fn nmath_warnings(cx: &mut Cx) -> RResult<()> {
    for w in robigo_numerics::take_warnings() {
        cx.warning(w.strip_suffix('\n').unwrap_or(&w))?;
    }
    Ok(())
}

/// Cold NaN repair after a branchless `math1` pass: restores incoming NaN/NA
/// payloads and reports whether any non-NaN input produced NaN (`naflag`).
#[cold]
#[inline(never)]
fn repair_math1_slice(src: &[f64], dst: &mut [f64]) -> bool {
    let mut naflag = false;
    for (d, &x) in dst.iter_mut().zip(src) {
        if d.is_nan() {
            if x.is_nan() {
                *d = x;
            } else {
                naflag = true;
            }
        }
    }
    naflag
}

/// Apply `f` in place over `vals`, keeping incoming NaN/NA payloads and
/// returning whether any finite/Inf input produced NaN (`naflag`).
#[inline(always)]
fn apply_math1_inplace(vals: &mut [f64], f: impl Fn(f64) -> f64) -> bool {
    let mut naflag = false;
    for slot in vals.iter_mut() {
        let x = *slot;
        let y = f(x);
        if y.is_nan() {
            if !x.is_nan() {
                naflag = true;
                *slot = y;
            }
        } else {
            *slot = y;
        }
    }
    naflag
}

/// Cold out-of-line parallel `math1` fast path for compute-bound / large
/// flag-only `REALSXP` kernels (`sqrt`, `exp`, `log`, `log1p`). Returns
/// `Ok(None)` when handled in parallel, or `Ok(Some(out))` to fall back to
/// sequential [`math1`].
#[cold]
#[inline(never)]
fn try_math1_par<'a>(
    cx: &mut Cx,
    call: Root<'_>,
    x: Root<'_>,
    op: robigo_kernels::elem::Math1Op,
    out: Out<'a>,
) -> RResult<Option<Out<'a>>> {
    if !is_numeric(x.bind(cx)) {
        return Err(cx.error_call(Some(call), NONNUM));
    }
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "a math function of a package ALTREP vector"));
    }
    let min_n = robigo_kernels::threshold(op.default_min());
    let is_par_real = matches!(
        x.bind(cx).view(),
        View::Real(v) if v.dataptr_or_null().is_some_and(|s| s.len() >= min_n && s.len() >= 2)
    );
    if !is_par_real {
        return Ok(Some(out));
    }
    // In-place reuse cannot retry after a cancel (the input buffer would be
    // left half-transformed on a `resume` restart), so pass `cancel = None`;
    // only the allocating loop below polls `cancel`.
    if let Some((naflag, cancelled)) =
        cx.with_reused::<f64, (bool, bool)>(x, true, |s| robigo_kernels::elem::math1_inplace(op, s, None))
    {
        debug_assert!(!cancelled);
        out.set(cx, x.bind(cx));
        if naflag {
            cx.warning_call(Some(call), "NaNs produced")?;
        }
        return Ok(None);
    }
    let slot = out.root();
    let mut out = out;
    let mut cancel = cx.interrupt_cancel_flag();
    let naflag = loop {
        let (naflag, cancelled) = cx.build_with(out, |cx| {
            let xv = x.bind(cx);
            let mut a = Attrs::new();
            a.copy_all(xv);
            let View::Real(v) = xv.view() else { unreachable!() };
            let src = v.dataptr_or_null().unwrap();
            let (mut naflag, mut cancelled) = (false, false);
            let mut r = cx.alloc_init_slice::<f64>(src.len(), |buf| {
                let (init, na, c) = robigo_kernels::elem::math1_uninit(op, src, buf, cancel);
                naflag = na;
                cancelled = c;
                init
            })?;
            a.apply(cx, &mut r)?;
            Ok(Built::done(r.finish()).with((naflag, cancelled)))
        })?;
        if !cancelled {
            break naflag;
        }
        cx.check_user_interrupt()?;
        out = slot.reset(cx);
        cancel = None;
    };
    if naflag {
        cx.warning_call(Some(call), "NaNs produced")?;
    }
    Ok(None)
}

/// Parallel-capable `math1` dispatch keeping `f` generic (`impl Fn(f64) -> f64`)
/// so the sequential [`math1`] path monomorphizes and inlines `rsqrt`/`rexp`/
/// `rlog1p`/`r_log` with zero indirect-call overhead.
#[inline]
fn math1_par(
    cx: &mut Cx,
    call: Root<'_>,
    x: Root<'_>,
    op: robigo_kernels::elem::Math1Op,
    f: impl Fn(f64) -> f64,
    out: Out<'_>,
) -> RResult<()> {
    let out = if robigo_kernels::effective_threads() > 1 {
        match try_math1_par(cx, call, x, op, out)? {
            None => return Ok(()),
            Some(out) => out,
        }
    } else {
        out
    };
    math1(cx, call, x, f, false, out)
}

/// `math1(sa, f, lcall)` (and `math1_ari`, whose `x == arg` test is in
/// `f`): `f` over the double coercion of a numeric vector, its attributes
/// kept, "NaNs produced" against `lcall` when a NaN appears from a number.
/// `nmath`: `f` is nmath's, whose warnings come first.
// R: arithmetic.c:math1
fn math1<F: Fn(f64) -> f64>(cx: &mut Cx, call: Root<'_>, x: Root<'_>, f: F, nmath: bool, out: Out<'_>) -> RResult<()> {
    if !is_numeric(x.bind(cx)) {
        return Err(cx.error_call(Some(call), NONNUM));
    }
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "a math function of a package ALTREP vector"));
    }
    if !nmath && let Some(naflag) = cx.with_reused::<f64, bool>(x, true, |s| apply_math1_inplace(s, &f)) {
        out.set(cx, x.bind(cx));
        if naflag {
            cx.warning_call(Some(call), "NaNs produced")?;
        }
        return Ok(());
    }
    let naflag = cx.build_with(out, |cx| {
        if nmath {
            // a rerun after a collection computes (and warns) again
            robigo_numerics::take_warnings();
        }
        let xv = x.bind(cx);
        let mut a = Attrs::new();
        a.copy_all(xv);
        let (mut r, naflag) = match xv.view() {
            View::Real(v) => {
                if let Some(src) = v.dataptr_or_null() {
                    let mut any_nan = false;
                    let mut r = cx.alloc_with(src.len(), |i| {
                        let y = f(src[i]);
                        any_nan |= y.is_nan();
                        y
                    })?;
                    let naflag = if any_nan { repair_math1_slice(src, r.as_mut_slice()) } else { false };
                    (r, naflag)
                } else {
                    let mut naflag = false;
                    let r = cx.alloc_with(v.len(), |i| {
                        let x = v.get(i);
                        let y = f(x);
                        if y.is_nan() {
                            if x.is_nan() {
                                return x;
                            }
                            naflag = true;
                        }
                        y
                    })?;
                    (r, naflag)
                }
            }
            View::Int(v) => {
                let mut naflag = false;
                let r = if let Some(src) = v.dataptr_or_null() {
                    cx.alloc_with(src.len(), |i| {
                        let iv = src[i];
                        if iv == i32::MIN {
                            return robigo_text::NA_REAL;
                        }
                        let y = f(iv as f64);
                        if y.is_nan() {
                            naflag = true;
                        }
                        y
                    })?
                } else {
                    cx.alloc_with(v.len(), |i| {
                        let iv = v.get(i);
                        if iv == i32::MIN {
                            return robigo_text::NA_REAL;
                        }
                        let y = f(iv as f64);
                        if y.is_nan() {
                            naflag = true;
                        }
                        y
                    })?
                };
                (r, naflag)
            }
            View::Lgl(v) => {
                let mut naflag = false;
                let r = if let Some(src) = v.dataptr_or_null() {
                    cx.alloc_with(src.len(), |i| {
                        let iv = src[i].0;
                        if iv == i32::MIN {
                            return robigo_text::NA_REAL;
                        }
                        let y = f(iv as f64);
                        if y.is_nan() {
                            naflag = true;
                        }
                        y
                    })?
                } else {
                    cx.alloc_with(v.len(), |i| {
                        let iv = v.get(i).0;
                        if iv == i32::MIN {
                            return robigo_text::NA_REAL;
                        }
                        let y = f(iv as f64);
                        if y.is_nan() {
                            naflag = true;
                        }
                        y
                    })?
                };
                (r, naflag)
            }
            _ => return Ok(Built::fail(Diag::error_call(Some(call), NONNUM))),
        };
        a.apply(cx, &mut r)?;
        Ok(Built::done(r.finish()).with(naflag))
    })?;
    if nmath {
        nmath_warnings(cx)?;
    }
    if naflag {
        cx.warning_call(Some(call), "NaNs produced")?;
    }
    Ok(())
}

/// `math2(sa, sb, f, lcall)`: `f` over the double coercions of two
/// numeric vectors, recycled (silently) to the longer; NA where either is
/// NA, else NaN where either is NaN. The longer's attributes are kept (the
/// first's on a tie; the first's alone if it is empty), and "NaNs
/// produced" is a `warning()`, against the context.
// R: arithmetic.c:math2
fn math2(cx: &mut Cx, call: Root<'_>, sa: Root<'_>, sb: Root<'_>, f: fn(f64, f64) -> f64, out: Out<'_>) -> RResult<()> {
    if !is_numeric(sa.bind(cx)) || !is_numeric(sb.bind(cx)) {
        return Err(cx.error_call(Some(call), NONNUM));
    }
    if sa.bind(cx).needs_rooted_altrep() || sb.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "a math function of a package ALTREP vector"));
    }
    let naflag = cx.build_with(out, |cx| {
        let (av, bv) = (sa.bind(cx), sb.bind(cx));
        let (na, nb) = (av.len().unwrap_or(0), bv.len().unwrap_or(0));
        let mut attrs = Attrs::new();
        if na == 0 || nb == 0 {
            if na == 0 {
                attrs.copy_all(av);
            }
            let mut r = cx.alloc_with::<f64>(0, |_| 0.0)?;
            attrs.apply(cx, &mut r)?;
            return Ok(Built::done(r.finish()).with(false));
        }
        let n = na.max(nb);
        if n == na {
            attrs.copy_all(av);
        } else if n == nb {
            attrs.copy_all(bv);
        }
        let (Some(a), Some(b)) = (reals(av), reals(bv)) else {
            return Ok(Built::fail(Diag::error_call(Some(call), NONNUM)));
        };
        let mut naflag = false;
        let mut r = cx.alloc_with(n, |i| {
            let (ai, bi) = (a[i % na], b[i % nb]);
            if robigo_text::is_na(ai) || robigo_text::is_na(bi) {
                robigo_text::NA_REAL
            } else if ai.is_nan() || bi.is_nan() {
                f64::NAN
            } else {
                let y = f(ai, bi);
                naflag |= y.is_nan();
                y
            }
        })?;
        attrs.apply(cx, &mut r)?;
        Ok(Built::done(r.finish()).with(naflag))
    })?;
    if naflag {
        cx.warning("NaNs produced")?;
    }
    Ok(())
}

/// `R_log(x)`: -Inf at 0 and NaN below, whatever the C library does.
// R: arithmetic.h:R_log
/// bcEval's `math1funs` (eval.c): the function `MATH1`'s index names, the
/// C library's (or nmath's) as the table has it, never `do_math1`'s
/// wrappers, whose exact answers at `x == 0` drop `-0`; and whether it is
/// nmath's, which may queue a warning (`ML_WARNING`).
// R: eval.c:math1funs
pub const BC_MATH1: [(&str, fn(f64) -> f64, bool); 24] = [
    ("floor", f64::floor, false),
    ("ceiling", f64::ceil, false),
    ("sign", sign, false),
    ("expm1", robigo_numerics::expm1, false),
    ("log1p", robigo_numerics::log1p, false),
    ("cos", f64::cos, false),
    ("sin", f64::sin, false),
    ("tan", f64::tan, false),
    ("acos", f64::acos, false),
    ("asin", f64::asin, false),
    ("atan", f64::atan, false),
    ("cosh", f64::cosh, false),
    ("sinh", f64::sinh, false),
    ("tanh", f64::tanh, false),
    ("acosh", robigo_numerics::acosh, false),
    ("asinh", robigo_numerics::asinh, false),
    ("atanh", robigo_numerics::atanh, false),
    ("lgamma", robigo_numerics::lgammafn, true),
    ("gamma", robigo_numerics::gammafn, true),
    ("digamma", robigo_numerics::digamma, true),
    ("trigamma", robigo_numerics::trigamma, true),
    ("cospi", robigo_numerics::cospi, true),
    ("sinpi", robigo_numerics::sinpi, true),
    ("tanpi", robigo_numerics::r_tanpi, true),
];

/// The warnings nmath queued since the last take (`MATHLIB_WARNING`'s
/// messages, each ending in a newline).
pub fn take_nmath_warnings() -> Vec<String> {
    robigo_numerics::take_warnings()
}

/// `R_log(x)`, bcEval's `LOG` of one number.
// R: arithmetic.c:R_log
pub fn bc_log(x: f64) -> f64 {
    r_log(x)
}

/// `logbase(x, base)`, bcEval's `LOGBASE` of two numbers.
// R: arithmetic.c:logbase
pub fn bc_logbase(x: f64, base: f64) -> f64 {
    logbase(x, base)
}

#[inline(always)]
fn r_log(x: f64) -> f64 {
    robigo_kernels::elem::Math1Op::Log.eval(x)
}

/// `logbase(x, base)`: `log10` and `log2` for those bases (HAVE_LOG10,
/// HAVE_LOG2), else `R_log(x) / R_log(base)`.
// R: arithmetic.h:logbase
fn logbase(x: f64, base: f64) -> f64 {
    let pole = |f: fn(f64) -> f64| {
        if x > 0.0 {
            f(x)
        } else if x == 0.0 {
            f64::NEG_INFINITY
        } else {
            f64::NAN
        }
    };
    if base == 10.0 {
        return pole(f64::log10);
    }
    if base == 2.0 {
        return pole(f64::log2);
    }
    r_log(x) / r_log(base)
}

const LOG: Generic = Generic::group("Math", "log");

/// `log(x, base = exp(1))` on its evaluated arguments, missing ones kept
/// (robigo-rt's `log` special evaluates them, as `do_log` does):
/// `log(x)` and `log(x, b)` of non-objects skip the matching and the
/// dispatch.
// R: arithmetic.c:do_log_builtin
pub fn do_log_builtin(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let n = args.len();
        let missing = cx.missing_arg();
        let tag_is = |cx: &Cx, i: usize, name: &[u8]| args.name(cx, i).is_some_and(|t| t.name_bytes() == name);
        if n == 1 && args.name(cx, 0).is_none() {
            // log(x)
            let x = args.get(cx, 0);
            if x != missing && !x.is_object() {
                if x.sexptype() == CPLXSXP {
                    return complex_math1(cx, call, args.root(0), "log", out);
                }
                return math1_par(cx, call, args.root(0), robigo_kernels::elem::Math1Op::Log, r_log, out);
            }
        } else if n == 2 && args.name(cx, 0).is_none() && (args.name(cx, 1).is_none() || tag_is(cx, 1, b"base")) {
            // log(x, y) or log(x, base = y)
            let (x, y) = (args.get(cx, 0), args.get(cx, 1));
            if x != missing && y != missing && !x.is_object() && !y.is_object() {
                if x.sexptype() == CPLXSXP || y.sexptype() == CPLXSXP {
                    return complex_math2_fn(
                        cx,
                        args.root(0),
                        args.root(1),
                        "log",
                        crate::kernel::complex::z_logbase,
                        out,
                    );
                }
                return math2(cx, call, args.root(0), args.root(1), logbase, out);
            }
        }
        if n == 1 {
            if args.get(cx, 0) == missing || (args.name(cx, 0).is_some() && !tag_is(cx, 0, b"x")) {
                return Err(cx.missing_arg_error("x", Some(call), "log1Error"));
            }
            let Dispatched::Default(out) = math_dispatch(cx, &LOG, call, args, env, out)? else { return Ok(()) };
            if args.get(cx, 0).sexptype() == CPLXSXP {
                return complex_math1(cx, call, args.root(0), "log", out);
            }
            return math1_par(cx, call, args.root(0), robigo_kernels::elem::Math1Op::Log, r_log, out);
        }
        // match the names if supplied: after it, the arguments are
        // (x, base), untagged
        let m = crate::util::match_args(cx, call, &["x", "base"], args)?;
        let missing = cx.missing_arg();
        let x = match m.formals[0] {
            Some(i) if args.get(cx, i) != missing => args.root(i),
            _ => return Err(cx.missing_arg_error("x", Some(call), "log2Error")),
        };
        let base = match m.formals[1] {
            Some(i) if args.get(cx, i) != cx.missing_arg() => args.root(i),
            // DFLT_LOG_BASE
            _ => s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[std::f64::consts::E])?.finish().into())))?,
        };
        let args = s.args(cx, &[x.bind(cx), base.bind(cx)], None);
        let Dispatched::Default(out) = math_dispatch(cx, &LOG, call, args, env, out)? else { return Ok(()) };
        let Some(len) = crate::builtin::length_mut(cx, base)? else {
            return Err(not_yet(cx, Some(call), "log() with an environment 'base' robigo cannot list"));
        };
        if len == 0 {
            return Err(cx.error_call(Some(call), "invalid argument 'base' of length 0"));
        }
        if x.bind(cx).sexptype() == CPLXSXP || base.bind(cx).sexptype() == CPLXSXP {
            return complex_math2_fn(cx, x, base, "log", crate::kernel::complex::z_logbase, out);
        }
        math2(cx, call, x, base, logbase, out)
    })
}

/// `log2(x)` (code 10002) and `log10(x)` (code 10010): `logbase` with
/// the base 2 or 10.
// R: arithmetic.c:do_log1arg
pub fn do_log1arg<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    struct Log1<const CODE: i32>;
    impl<const CODE: i32> Log1<CODE> {
        const NAME: &'static str = match CODE {
            10002 => "log2",
            10010 => "log10",
            _ => panic!("robigo: not a do_log1arg code"),
        };
        const GENERIC: Generic = Generic::group("Math", Self::NAME);
        const ROW: &'static Builtin = crate::registry::find(Self::NAME, None);
    }
    Log1::<CODE>::ROW.check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let Dispatched::Default(out) = math_dispatch(cx, &Log1::<CODE>::GENERIC, call, args, env, out)? else {
        return Ok(());
    };
    let base = if CODE == 10010 { 10.0 } else { 2.0 };
    cx.scope(|cx, s| {
        let tmp = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[base])?.finish().into())))?;
        // dispatch again, on `log(x, base)` with (x, base): a call through
        // a `.default` name skips the first (DispatchGroup), not this one
        let call2 = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let log = cx.install(b"log")?;
                cx.lang3(log.as_ref(), args.get(cx, 0), tmp.bind(cx))
            })
        })?;
        let args2 = s.args(cx, &[args.get(cx, 0), tmp.bind(cx)], None);
        let Dispatched::Default(out) = math_dispatch(cx, &Log1::<CODE>::GENERIC, call2, args2, env, out)? else {
            return Ok(());
        };
        if args.get(cx, 0).sexptype() == CPLXSXP {
            return complex_math2_fn(cx, args.root(0), tmp, Log1::<CODE>::NAME, crate::kernel::complex::z_logbase, out);
        }
        math2(cx, call, args.root(0), tmp, logbase, out)
    })
}

/// `Rsqrt(x)`: IEEE-754 `sqrt` is already exact for `-0.0` and all perfect
/// squares `1..=11`.
// R: arithmetic.c:Rsqrt
#[inline(always)]
fn rsqrt(x: f64) -> f64 {
    robigo_kernels::elem::Math1Op::Sqrt.eval(x)
}

/// `Rexp(x)`: `1 + x` where `x^2 < DBL_EPSILON` (covers `+-0.0` -> `1.0`).
// R: arithmetic.c:Rexp
#[inline(always)]
fn rexp(x: f64) -> f64 {
    robigo_kernels::elem::Math1Op::Exp.eval(x)
}

// R: arithmetic.c:Rexpm1
#[inline(always)]
fn rexpm1(x: f64) -> f64 {
    if x.abs() <= f64::EPSILON { if x == 0.0 { 0.0 } else { x } } else { x.exp_m1() }
}

// R: arithmetic.c:Rlog1p
#[inline(always)]
fn rlog1p(x: f64) -> f64 {
    robigo_kernels::elem::Math1Op::Log1p.eval(x)
}

// R: arithmetic.c:Rsin
#[inline(always)]
fn rsin(x: f64) -> f64 {
    if x.abs() <= (3.0 * f64::EPSILON).sqrt() { if x == 0.0 { 0.0 } else { x } } else { x.sin() }
}

// R: arithmetic.c:Rtan
#[inline(always)]
fn rtan(x: f64) -> f64 {
    if x.abs() <= (1.5 * f64::EPSILON).sqrt() { if x == 0.0 { 0.0 } else { x } } else { x.tan() }
}

/// `Rcos(x)`: `1 - x^2/2` where `x^4 < 12 DBL_EPSILON` (covers `+-0.0` -> `1.0`).
// R: arithmetic.c:Rcos
#[inline(always)]
fn rcos(x: f64) -> f64 {
    if x.abs() < (12.0 * f64::EPSILON).sqrt().sqrt() { 1.0 - x * x * 0.5 } else { x.cos() }
}

// R: arithmetic.c:Rasin
#[inline(always)]
fn rasin(x: f64) -> f64 {
    if x.abs() <= (3.0 * f64::EPSILON).sqrt() { if x == 0.0 { 0.0 } else { x } } else { x.asin() }
}

// R: arithmetic.c:Ratan
#[inline(always)]
fn ratan(x: f64) -> f64 {
    if x.abs() <= (1.5 * f64::EPSILON).sqrt() { if x == 0.0 { 0.0 } else { x } } else { x.atan() }
}

/// `math1_ari(sa, f, arg, res, lcall)`'s element: `res` where `x == arg`
/// (so `-0` too), else `f(x)`. One function per row, so that `math1`
/// takes a plain function pointer as GNU R's does.
macro_rules! ari {
    ($($name:ident = $f:expr, $arg:literal, $res:literal;)*) => {$(
        // R: arithmetic.c:math1_ari
        fn $name(x: f64) -> f64 {
            if x == $arg { $res } else { $f(x) }
        }
    )*};
}

ari! {
    acos_ari = f64::acos, 1.0, 0.0;
    cosh_ari = f64::cosh, 0.0, 1.0;
    sinh_ari = f64::sinh, 0.0, 0.0;
    tanh_ari = f64::tanh, 0.0, 0.0;
    acosh_ari = robigo_numerics::acosh, 1.0, 0.0;
    asinh_ari = robigo_numerics::asinh, 0.0, 0.0;
    atanh_ari = robigo_numerics::atanh, 0.0, 0.0;
}

/// nmath's `sign(x)`: -1, 0 or 1; NaN stays.
// R: nmath/sign.c:sign
fn sign(x: f64) -> f64 {
    if x.is_nan() {
        x
    } else if x > 0.0 {
        1.0
    } else if x == 0.0 {
        0.0
    } else {
        -1.0
    }
}

/// One of `do_math1`'s rows, by its names.c code.
struct Math1<const CODE: i32>;

impl<const CODE: i32> Math1<CODE> {
    /// The row's name, its `PRIMNAME`.
    const NAME: &'static str = match CODE {
        1 => "floor",
        2 => "ceiling",
        3 => "sqrt",
        4 => "sign",
        10 => "exp",
        11 => "expm1",
        12 => "log1p",
        20 => "cos",
        21 => "sin",
        22 => "tan",
        23 => "acos",
        24 => "asin",
        25 => "atan",
        30 => "cosh",
        31 => "sinh",
        32 => "tanh",
        33 => "acosh",
        34 => "asinh",
        35 => "atanh",
        40 => "lgamma",
        41 => "gamma",
        42 => "digamma",
        43 => "trigamma",
        47 => "cospi",
        48 => "sinpi",
        49 => "tanpi",
        _ => panic!("robigo: not a do_math1 code"),
    };
    const GENERIC: Generic = Generic::group("Math", Self::NAME);
    const ROW: &'static Builtin = crate::registry::find(Self::NAME, None);
    /// The element function (`MATH1(f)` or a `math1_ari` row's), and
    /// whether it is nmath's, which may warn (`ML_WARNING`).
    const KERNEL: (fn(f64) -> f64, bool) = match CODE {
        1 => (f64::floor, false),
        2 => (f64::ceil, false),
        3 => (rsqrt, false),
        4 => (sign, false),
        10 => (rexp, false),
        11 => (rexpm1, false),
        12 => (rlog1p, false),
        20 => (rcos, false),
        21 => (rsin, false),
        22 => (rtan, false),
        23 => (acos_ari, false),
        24 => (rasin, false),
        25 => (ratan, false),
        30 => (cosh_ari, false),
        31 => (sinh_ari, false),
        32 => (tanh_ari, false),
        33 => (acosh_ari, false),
        34 => (asinh_ari, false),
        35 => (atanh_ari, false),
        40 => (robigo_numerics::lgammafn, true),
        41 => (robigo_numerics::gammafn, true),
        42 => (robigo_numerics::digamma, true),
        43 => (robigo_numerics::trigamma, true),
        47 => (robigo_numerics::cospi, true),
        48 => (robigo_numerics::sinpi, true),
        // "our own in any case"
        49 => (robigo_numerics::r_tanpi, true),
        _ => panic!("robigo: not a do_math1 code"),
    };
}

/// `floor(x)`, `sqrt(x)`, `gamma(x)`, ...: `do_math1`'s rows, by names.c
/// code.
// R: arithmetic.c:do_math1
pub fn do_math1<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    Math1::<CODE>::ROW.check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let Dispatched::Default(out) = math_dispatch(cx, &Math1::<CODE>::GENERIC, call, args, env, out)? else {
        return Ok(());
    };
    if args.get(cx, 0).sexptype() == CPLXSXP {
        return complex_math1(cx, call, args.root(0), Math1::<CODE>::NAME, out);
    }
    match CODE {
        1 => math1(cx, call, args.root(0), f64::floor, false, out),
        2 => math1(cx, call, args.root(0), f64::ceil, false, out),
        3 => math1_par(cx, call, args.root(0), robigo_kernels::elem::Math1Op::Sqrt, rsqrt, out),
        10 => math1_par(cx, call, args.root(0), robigo_kernels::elem::Math1Op::Exp, rexp, out),
        12 => math1_par(cx, call, args.root(0), robigo_kernels::elem::Math1Op::Log1p, rlog1p, out),
        20 => math1(cx, call, args.root(0), rcos, false, out),
        21 => math1(cx, call, args.root(0), rsin, false, out),
        _ => {
            let (f, nmath) = Math1::<CODE>::KERNEL;
            math1(cx, call, args.root(0), f, nmath, out)
        }
    }
}

/// `.Internal(atan2(y, x))`, `lbeta(a, b)`, `beta(a, b)`, `lchoose(n, k)`
/// and `choose(n, k)`: `do_math2`'s rows 0 and 2-5, [`math2`] of the two
/// arguments. As `.Internal`s their errors are `error()`'s, against the
/// context's call (`call = R_CurrentExpression`); the C library's `atan2`,
/// nmath's others.
// R: arithmetic.c:do_math2
pub fn do_math2_internal<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let (row, f): (&crate::registry::Builtin, fn(f64, f64) -> f64) = match CODE {
        0 => (crate::row!("atan2", true), f64::atan2),
        2 => (crate::row!("lbeta", true), robigo_numerics::lbeta),
        3 => (crate::row!("beta", true), robigo_numerics::beta_fn),
        4 => (crate::row!("lchoose", true), robigo_numerics::lchoose),
        _ => (crate::row!("choose", true), robigo_numerics::choose),
    };
    row.check_arity(cx, call, args)?;
    let (a, b) = (args.get(cx, 0), args.get(cx, 1));
    if a.sexptype() == CPLXSXP || (CODE == 0 && b.sexptype() == CPLXSXP) {
        if CODE == 0 {
            return complex_math2_fn(cx, args.root(0), args.root(1), "atan2", crate::kernel::complex::z_atan2, out);
        }
        return Err(cx.error("unimplemented complex function"));
    }
    // (math2's errorcall(lcall, ...) with lcall the context's call)
    if CODE == 0 {
        if !is_numeric(a) || !is_numeric(b) {
            return Err(cx.error(NONNUM));
        }
        math2(cx, call, args.root(0), args.root(1), f, out)
    } else {
        crate::dist::math2_nmath(cx, args.root(0), args.root(1), f, out)
    }
}

const TRUNC: Generic = Generic::group("Math", "trunc");

/// `trunc(x, ...)`: methods may take more arguments; the default reads
/// the first.
// R: arithmetic.c:do_trunc
pub fn do_trunc(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let Dispatched::Default(out) = math_dispatch(cx, &TRUNC, call, args, env, out)? else { return Ok(()) };
    // checkArity(op, args): its arity is -1 in names.c
    crate::util::check1arg(cx, args, call, "x")?;
    if args.is_empty() {
        // CAR(R_NilValue) is R_NilValue: not numeric
        return Err(cx.error_call(Some(call), NONNUM));
    }
    if args.get(cx, 0).sexptype() == CPLXSXP {
        return Err(cx.error_call(Some(call), "unimplemented complex function"));
    }
    math1(cx, call, args.root(0), f64::trunc, false, out)
}

const ABS: Generic = Generic::group("Math", "abs");

/// `abs(x)`: integer for integer or logical input, double for double.
// R: arithmetic.c:do_abs
pub fn do_abs(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("abs").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let Dispatched::Default(out) = math_dispatch(cx, &ABS, call, args, env, out)? else { return Ok(()) };
    let x = args.root(0);
    match x.bind(cx).sexptype() {
        INTSXP | LGLSXP | REALSXP | CPLXSXP => {}
        _ => return Err(cx.error_call(Some(call), NONNUM)),
    }
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "abs() of a package ALTREP vector"));
    }
    // PLANT(A4, crash): a panic on one input class, which must cost one case
    assert!(
        !(cfg!(feature = "diff-plant") && x.bind(cx).sexptype() == INTSXP && x.bind(cx).len() == Some(3)),
        "robigo: A4 planted crash"
    );
    let out = if robigo_kernels::effective_threads() > 1 {
        match try_abs_par(cx, x, out)? {
            None => return Ok(()),
            Some(out) => out,
        }
    } else {
        out
    };
    match x.bind(cx).sexptype() {
        REALSXP
            if cx
                .with_reused::<f64, ()>(x, true, |s| {
                    for v in s.iter_mut() {
                        *v = v.abs();
                    }
                })
                .is_some() =>
        {
            out.set(cx, x.bind(cx));
            return Ok(());
        }
        INTSXP
            if cx
                .with_reused::<i32, ()>(x, true, |s| {
                    for v in s.iter_mut() {
                        if *v != i32::MIN {
                            *v = v.abs();
                        }
                    }
                })
                .is_some() =>
        {
            out.set(cx, x.bind(cx));
            return Ok(());
        }
        _ => {}
    }
    cx.build(out, |cx| {
        let xv = x.bind(cx);
        let mut a = Attrs::new();
        a.copy_all(xv);
        match xv.view() {
            View::Real(v) => {
                let v = v.as_slice().unwrap();
                let mut r = cx.alloc_with(v.len(), |i| v[i].abs())?;
                a.apply(cx, &mut r)?;
                Ok(r.finish().into())
            }
            View::Cplx(v) => {
                let na = crate::kernel::arith::NA_REAL;
                let xs = v.as_slice().unwrap();
                let mut r = cx.alloc_with(xs.len(), |i| {
                    let z = xs[i];
                    if robigo_text::is_na(z.r) || robigo_text::is_na(z.i) { na } else { z.r.hypot(z.i) }
                })?;
                a.apply(cx, &mut r)?;
                Ok(r.finish().into())
            }
            _ => {
                let v = xv.as_ints().unwrap();
                let mut r = cx.alloc_with(v.len(), |i| if v[i] == i32::MIN { v[i] } else { v[i].abs() })?;
                a.apply(cx, &mut r)?;
                Ok(r.finish().into())
            }
        }
    })
}

/// Cold out-of-line parallel `abs()` for large `REALSXP` vectors.
#[cold]
#[inline(never)]
fn try_abs_par<'a>(cx: &mut Cx, x: Root<'_>, out: Out<'a>) -> RResult<Option<Out<'a>>> {
    let min_n = robigo_kernels::threshold(robigo_kernels::elem::Math1Op::Abs.default_min());
    let eligible = matches!(
        x.bind(cx).view(),
        View::Real(v) if v.dataptr_or_null().is_some_and(|s| s.len() >= min_n && s.len() >= 2)
    );
    if !eligible {
        return Ok(Some(out));
    }
    // In-place reuse stays uncancellable so a `resume` restart can never
    // publish a half-transformed buffer; the allocating loop below retries.
    if let Some((_, cancelled)) = cx.with_reused::<f64, (bool, bool)>(x, true, |s| {
        robigo_kernels::elem::math1_inplace(robigo_kernels::elem::Math1Op::Abs, s, None)
    }) {
        debug_assert!(!cancelled);
        out.set(cx, x.bind(cx));
        return Ok(None);
    }
    let slot = out.root();
    let mut out = out;
    let mut cancel = cx.interrupt_cancel_flag();
    loop {
        let cancelled = cx.build_with(out, |cx| {
            let xv = x.bind(cx);
            let mut a = Attrs::new();
            a.copy_all(xv);
            let View::Real(v) = xv.view() else { unreachable!() };
            let v = v.dataptr_or_null().unwrap();
            let mut cancelled = false;
            let mut r = cx.alloc_init_slice::<f64>(v.len(), |buf| {
                let (init, _, c) =
                    robigo_kernels::elem::math1_uninit(robigo_kernels::elem::Math1Op::Abs, v, buf, cancel);
                cancelled = c;
                init
            })?;
            a.apply(cx, &mut r)?;
            Ok(Built::done(r.finish()).with(cancelled))
        })?;
        if !cancelled {
            return Ok(None);
        }
        cx.check_user_interrupt()?;
        out = slot.reset(cx);
        cancel = None;
    }
}

const ROUND: Generic = Generic::group("Math", "round");
const SIGNIF: Generic = Generic::group("Math", "signif");

/// `round(x, digits = 0, ...)` (`SIGNIF` false, code 10001) and
/// `signif(x, digits = 6)` (code 10004) on their evaluated arguments,
/// missing ones kept (robigo-rt's special evaluates them, as `do_Math2`
/// does): `signif` matches `(x, digits)` and supplies the default digits
/// before the "Math" group dispatch; `round` matches `(x, ...)`, so that a
/// method (`round.POSIXt`) sees its other arguments, and `(x, digits)` only
/// for the default method. The dispatch's call is `LCONS(CAR(call),
/// args)`: the method sees the matched values.
// R: arithmetic.c:do_Math2
pub fn do_math2_special<const IS_SIGNIF: bool>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let dflt_digits = if IS_SIGNIF { 6.0 } else { 0.0 };
        let args = if IS_SIGNIF {
            match_math2_dflt_args(cx, s, call, args, dflt_digits)?
        } else {
            match_round_gen_args(cx, s, call, args)?
        };
        let n = args.len();
        let obj = (n > 0 && args.get(cx, 0).is_object()) || (n > 1 && args.get(cx, 1).is_object());
        let out = if obj {
            // DispatchGroup("Math", call2, op, args, env, &res); it
            // returns at once unless the first or second argument is an
            // object, so call2 is made only then
            let call2 = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut l = cx.nil();
                    for i in (0..n).rev() {
                        l = match args.name(cx, i) {
                            Some(t) => cx.cons_tagged(args.get(cx, i), l, t)?,
                            None => cx.cons(args.get(cx, i), l)?,
                        };
                    }
                    let head = call.bind(cx).as_cons().map_or(cx.nil(), |c| c.car());
                    cx.lcons(head, l)
                })
            })?;
            let g = if IS_SIGNIF { &SIGNIF } else { &ROUND };
            match cx.try_dispatch(g, call2, args, env, out)? {
                Dispatched::Default(out) => out,
                _ => return Ok(()),
            }
        } else {
            out
        };
        let args = if IS_SIGNIF { args } else { match_math2_dflt_args(cx, s, call, args, dflt_digits)? };
        if args.get(cx, 0) == cx.missing_arg() {
            return Err(cx.missing_arg_error("x", Some(call), "MathMissingError"));
        }
        let Some(len) = crate::builtin::length_mut(cx, args.root(1))? else {
            return Err(not_yet(cx, Some(call), "round()/signif() with an environment 'digits' robigo cannot list"));
        };
        if len == 0 {
            return Err(cx.error_call(Some(call), "invalid second argument of length 0"));
        }
        // do_math2: complex_math2 for a complex x, else Math2(args, f)
        if args.get(cx, 0).sexptype() == CPLXSXP {
            return complex_math2(cx, args.root(0), args.root(1), IS_SIGNIF, out);
        }
        let f = if IS_SIGNIF { robigo_numerics::fround::fprec } else { robigo_numerics::fround::fround };
        math2(cx, call, args.root(0), args.root(1), f, out)
    })
}

/// The arguments as `(x, ...)`: `x`'s (the missing argument for none)
/// first, untagged, then those `...` took, with their tags; the supplied
/// ones as they are for one or two arguments, the first untagged and the
/// second not tagged `x`.
// R: arithmetic.c:match_round_gen_args
fn match_round_gen_args<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    call: Root<'_>,
    args: Args<'_>,
) -> RResult<Args<'s>> {
    let n = args.len();
    let x_sym = |cx: &Cx, i: usize| args.name(cx, i).is_some_and(|t| t.name_bytes() == b"x");
    if (1..=2).contains(&n) && args.name(cx, 0).is_none() && !(n == 2 && x_sym(cx, 1)) {
        return Ok(reargs(cx, s, args, &(0..n).map(Some).collect::<Vec<_>>(), true));
    }
    let m = crate::util::match_args(cx, call, &["x", "..."], args)?;
    let mut pick = vec![m.formals[0]];
    pick.extend(m.dots.iter().map(|&i| Some(i)));
    Ok(reargs(cx, s, args, &pick, false))
}

/// The arguments as `(x, digits)`, untagged, `digits` the default
/// `dflt_digits` when missing: by position for none, one untagged or two
/// untagged, else `matchArgs_NR`'s.
// R: arithmetic.c:match_Math2_dflt_args
fn match_math2_dflt_args<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    call: Root<'_>,
    args: Args<'_>,
    dflt_digits: f64,
) -> RResult<Args<'s>> {
    let n = args.len();
    let untagged = |cx: &Cx, i: usize| args.name(cx, i).is_none();
    let pick: Vec<Option<usize>> = if n == 0 {
        vec![None, None]
    } else if n == 1 && untagged(cx, 0) {
        vec![Some(0), None]
    } else if n == 2 && untagged(cx, 0) && untagged(cx, 1) {
        vec![Some(0), Some(1)]
    } else {
        crate::util::match_args(cx, call, &["x", "digits"], args)?.formals
    };
    let missing = cx.missing_arg();
    // if (CADR(args) == R_MissingArg) SETCADR(args, ScalarReal(dflt_digits))
    let digits = match pick[1] {
        Some(i) if args.get(cx, i) != missing => args.root(i),
        _ => s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[dflt_digits])?.finish().into())))?,
    };
    let x = match pick[0] {
        Some(i) => args.get(cx, i),
        None => cx.missing_arg(),
    };
    Ok(s.args(cx, &[x, digits.bind(cx)], None))
}

/// A window of `args`' picks (None: the missing argument), with their tags
/// when `tags` (else the first untagged and the rest tagged).
fn reargs<'s>(cx: &Cx, s: robigo_rtcore::Scope<'s>, args: Args<'_>, pick: &[Option<usize>], tags: bool) -> Args<'s> {
    let missing = cx.missing_arg();
    let values: Vec<Ref<'_>> = pick.iter().map(|p| p.map_or(missing, |i| args.get(cx, i))).collect();
    let names: Vec<_> = pick
        .iter()
        .enumerate()
        .map(|(k, p)| if !tags && k == 0 { None } else { p.and_then(|i| args.name(cx, i)) })
        .collect();
    s.args(cx, &values, Some(&names))
}

/// `cmath1` / `complex_math1` (R: complex.c).
// R: complex.c:complex_math1
fn complex_math1(cx: &mut Cx, call: Root<'_>, x: Root<'_>, name: &str, out: Out<'_>) -> RResult<()> {
    use crate::kernel::complex as kc;
    let f: fn(Rcomplex) -> Rcomplex = match name {
        "sqrt" => kc::csqrt,
        "exp" => kc::cexp,
        "log" => kc::clog,
        "cos" => kc::ccos,
        "sin" => kc::csin,
        "tan" => kc::z_tan,
        "acos" => kc::z_acos,
        "asin" => kc::z_asin,
        "atan" => kc::z_atan,
        "cosh" => kc::ccosh,
        "sinh" => kc::csinh,
        "tanh" => kc::ctanh,
        "acosh" => kc::z_acosh,
        "asinh" => kc::z_asinh,
        "atanh" => kc::z_atanh,
        _ => return Err(cx.error_call(Some(call), "unimplemented complex function")),
    };
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "a math function of a package ALTREP vector"));
    }
    let naflag = cx.build_with(out, |cx| {
        let xv = x.bind(cx);
        let a = cplx_slice(xv).unwrap();
        let n = a.len();
        let mut attrs = Attrs::new();
        attrs.copy_all(xv);
        let a = a.to_vec();
        let isna = robigo_text::is_na;
        let mut naflag = false;
        let mut r = cx.alloc_with(n, |i| {
            let z = a[i];
            if isna(z.r) || isna(z.i) {
                Rcomplex { r: robigo_text::NA_REAL, i: robigo_text::NA_REAL }
            } else {
                let y = f(z);
                if (y.r.is_nan() || y.i.is_nan()) && !(z.r.is_nan() || z.i.is_nan()) {
                    naflag = true;
                }
                y
            }
        })?;
        attrs.apply(cx, &mut r)?;
        Ok(Built::done(r.finish()).with(naflag))
    })?;
    if naflag {
        cx.warning(&format!("NaNs produced in function \"{name}\""))?;
    }
    Ok(())
}

// R: complex.c:complex_math2
fn complex_math2(cx: &mut Cx, x: Root<'_>, digits: Root<'_>, is_signif: bool, out: Out<'_>) -> RResult<()> {
    if is_signif {
        complex_math2_fn(cx, x, digits, "signif", |a, b| z_prec_r(a, b.r), out)
    } else {
        complex_math2_fn(cx, x, digits, "round", z_rround, out)
    }
}

/// `complex_math2` for `round`, `signif`, `log`, and `atan2`.
// R: complex.c:complex_math2
fn complex_math2_fn(
    cx: &mut Cx,
    x: Root<'_>,
    y_arg: Root<'_>,
    name: &str,
    f: fn(Rcomplex, Rcomplex) -> Rcomplex,
    out: Out<'_>,
) -> RResult<()> {
    if x.bind(cx).needs_rooted_altrep() || y_arg.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, None, "a math function of a package ALTREP vector"));
    }
    cx.scope(|cx, s| {
        let sa = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, x, CPLXSXP, o))?;
        let sb = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, y_arg, CPLXSXP, o))?;
        let naflag = cx.build_with(out, |cx| {
            let (av, bv) = (sa.bind(cx), sb.bind(cx));
            let (Some(a), Some(b)) = (cplx_slice(av), cplx_slice(bv)) else {
                unreachable!("coerceVector(, CPLXSXP) is complex");
            };
            let (na, nb) = (a.len(), b.len());
            if na == 0 || nb == 0 {
                return Ok(
                    Built::done(cx.alloc_with::<Rcomplex>(0, |_| Rcomplex { r: 0.0, i: 0.0 })?.finish()).with(false)
                );
            }
            let n = na.max(nb);
            let mut attrs = Attrs::new();
            if n == na {
                attrs.copy_all(av);
            } else if n == nb {
                attrs.copy_all(bv);
            }
            let (a, b) = (a.to_vec(), b.to_vec());
            let isna = robigo_text::is_na;
            let mut naflag = false;
            let mut r = cx.alloc_with(n, |i| {
                let (ai, bi) = (a[i % na], b[i % nb]);
                if isna(ai.r) && isna(ai.i) && isna(bi.r) && isna(bi.i) {
                    Rcomplex { r: robigo_text::NA_REAL, i: robigo_text::NA_REAL }
                } else {
                    let y = f(ai, bi);
                    if (y.r.is_nan() || y.i.is_nan())
                        && !(ai.r.is_nan() || ai.i.is_nan() || bi.r.is_nan() || bi.i.is_nan())
                    {
                        naflag = true;
                    }
                    y
                }
            })?;
            attrs.apply(cx, &mut r)?;
            Ok(Built::done(r.finish()).with(naflag))
        })?;
        if naflag {
            cx.warning(&format!("NaNs produced in function \"{name}\""))?;
        }
        Ok(())
    })
}

fn cplx_slice<'g>(x: Ref<'g>) -> Option<&'g [Rcomplex]> {
    match x.view() {
        View::Cplx(v) => v.as_slice(),
        _ => None,
    }
}

// R: complex.c:z_rround
fn z_rround(x: Rcomplex, p: Rcomplex) -> Rcomplex {
    use robigo_numerics::fround::fround;
    Rcomplex { r: fround(x.r, p.r), i: fround(x.i, p.r) }
}

/// `signif(x, digits)` of a complex number: both parts to the digits of
/// the larger finite one's magnitude.
// R: complex.c:z_prec_r
fn z_prec_r(x: Rcomplex, digits: f64) -> Rcomplex {
    use robigo_numerics::fround::fround;
    const MAX_DIGITS: i32 = 22;
    let mut r = x;
    let (m1, m2) = (x.r.abs(), x.i.abs());
    let mut m = 0.0;
    if m1.is_finite() {
        m = m1;
    }
    if m2.is_finite() && m2 > m {
        m = m2;
    }
    if m == 0.0 {
        return r;
    }
    if !digits.is_finite() {
        if digits > 0.0 {
            return r;
        }
        return Rcomplex { r: 0.0, i: 0.0 };
    }
    // C's (int) conversions (cvttsd2si: INT_MIN out of range)
    let mut dig = robigo_numerics::c_int_cast((digits + 0.5).floor());
    if dig > MAX_DIGITS {
        return r;
    } else if dig < 1 {
        dig = 1;
    }
    let mag = robigo_numerics::c_int_cast(m.log10().floor());
    dig = dig - mag - 1;
    if dig > 306 {
        let pow10 = 1.0e4;
        let d = (dig - 4) as f64;
        r.r = fround(pow10 * x.r, d) / pow10;
        r.i = fround(pow10 * x.i, d) / pow10;
    } else {
        let d = dig as f64;
        r.r = fround(x.r, d);
        r.i = fround(x.i, d);
    }
    r
}
