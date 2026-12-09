//! summary.c's `sum`, `mean`, `min`, `max`, `prod` (`do_summary`), `range`
//! (`do_range`), `.Internal(pmin(na.rm, ...))`/`pmax`, `which`,
//! `which.min`/`which.max` (`do_first_min`), and logic.c's `all`/`any`
//! (`do_logic3`).
//!
//! The "Summary" group dispatches for an object argument (GNU R's
//! `DispatchGroup`), through the isolate's dispatch hook.

use crate::coerce::vector::{coerce, coerce_vector_with};
use crate::util::{not_yet, type_to_char};
use robigo_numerics::ldouble::LDouble as LD;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Built, Char, Cx, Dispatched, Encoding, Generic, Out, RResult, Rcomplex, Ref, Root, View};

const NA_INTEGER: i32 = i32::MIN;
const NA_REAL: f64 = robigo_text::NA_REAL;

/// `fixup_NaRm(args)` then `matchArgExact(R_NaRmSymbol, &args)`: the
/// arguments other than `na.rm` and `na.rm`'s value (FALSE if absent).
// R: summary.c:fixup_NaRm, match.c:matchArgExact
fn split_na_rm(cx: &mut Cx, args: Args<'_>) -> RResult<(Vec<usize>, Option<usize>)> {
    let mut rest = Vec::new();
    let mut narm = None;
    for i in 0..args.len() {
        if args.name(cx, i).is_some_and(|t| t.name_bytes() == b"na.rm") {
            if narm.is_some() {
                return Err(cx.error("formal argument \"na.rm\" matched by multiple actual arguments"));
            }
            narm = Some(i);
        } else {
            rest.push(i);
        }
    }
    Ok((rest, narm))
}

/// GNU R's `fixup_NaRm` + `DispatchGroup("Summary", ...)`: when the first
/// argument is an object, ensures `na.rm` is last (defaulting to `FALSE`)
/// before dispatching.
// R: summary.c:fixup_NaRm, do_summary, do_range
fn summary_dispatch<'o>(
    cx: &mut Cx,
    g: &'static Generic,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'o>,
) -> RResult<Dispatched<'o>> {
    // R: summary.c:fixup_NaRm runs before DispatchGroup checks CAR(args), so
    // `sum(na.rm = TRUE, x)` still dispatches on `x`. Avoid allocating a `Vec`
    // unless the first non-`na.rm` argument is actually an object.
    let mut first = None;
    for i in 0..args.len() {
        if !args.name(cx, i).is_some_and(|t| t.name_bytes() == b"na.rm") {
            first = Some(i);
            break;
        }
    }
    if !first.is_some_and(|i| args.get(cx, i).is_object()) {
        return Ok(Dispatched::Default(out));
    }
    let (rest, narm_i) = split_na_rm(cx, args)?;
    let dispatched = cx.scope(|cx, s| {
        let narm_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"na.rm")?.into())))?;
        let narm_val = match narm_i {
            Some(i) => args.root(i),
            // fixup_NaRm's ScalarLogical(FALSE): the shared value
            None => s.root(cx, cx.logical_value(0)),
        };
        let mut vals = Vec::with_capacity(rest.len() + 1);
        let mut names = Vec::with_capacity(rest.len() + 1);
        for &i in &rest {
            vals.push(args.get(cx, i));
            names.push(args.name(cx, i));
        }
        vals.push(narm_val.bind(cx));
        names.push(narm_sym.bind(cx).as_sym());
        let fixed_args = s.args(cx, &vals, Some(&names));
        let call2 = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut list = cx.cons_tagged(narm_val.bind(cx), cx.nil(), narm_sym.bind(cx).as_sym().unwrap())?;
                for &i in rest.iter().rev() {
                    list = match args.name(cx, i) {
                        Some(sym) => cx.cons_tagged(args.get(cx, i), list, sym)?,
                        None => cx.cons(args.get(cx, i), list)?,
                    };
                }
                let head = call.bind(cx).as_cons().map_or_else(|| cx.nil(), |c| c.car());
                cx.lcons(head, list)
            })
        })?;
        match cx.try_dispatch(g, call2, fixed_args, env, out)? {
            Dispatched::Done => Ok(None),
            Dispatched::Default(o) => Ok(Some(o)),
        }
    })?;
    Ok(match dispatched {
        None => Dispatched::Done,
        Some(o) => Dispatched::Default(o),
    })
}

const SUMMARY: [Generic; 5] = [
    Generic::group("Summary", "sum"),
    Generic::group("Summary", "mean"),
    Generic::group("Summary", "min"),
    Generic::group("Summary", "max"),
    Generic::group("Summary", "prod"),
];

/// The integer (or logical) data of a summary's argument: one of robigo's
/// compact sequences is read by element (`ITERATE_BY_REGION`), not
/// expanded.
fn int_data(a: Ref<'_>) -> std::borrow::Cow<'_, [i32]> {
    if a.own_class().is_some() {
        a.as_vector::<i32>().expect("robigo: a compact integer sequence").elements()
    } else {
        std::borrow::Cow::Borrowed(a.as_ints().unwrap())
    }
}

const RANGE_GENERIC: Generic = Generic::group("Summary", "range");

/// `sum(..., na.rm = FALSE)` (`CODE` 0), `.Internal(mean(x))` (1), `min` (2),
/// `max` (3), `prod` (4).
// R: summary.c:do_summary
pub fn do_summary<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    if CODE == 1 {
        crate::row!("mean", true).check_arity(cx, call, args)?;
        return mean(cx, args, out);
    }
    let Dispatched::Default(out) = summary_dispatch(cx, &SUMMARY[CODE as usize], call, args, env, out)? else {
        return Ok(());
    };
    let (rest, narm_i) = split_na_rm(cx, args)?;
    let narm = match narm_i {
        Some(i) => crate::util::as_bool2(cx, call, args.root(i))?,
        None => false,
    };
    if args.any_altrep() {
        if args.any_package_altrep() {
            return summary_package_altrep::<CODE>(cx, call, args, &rest, narm, out);
        }
        // an ALTREP first argument alone (na.rm the only other one): its
        // class's Sum (a compact sequence has no Min or Max method, so those
        // read it as GNU R's region iteration does: here, materialized)
        if CODE == 0
            && rest == [0]
            && let Some(s) = args.get(cx, 0).own_sum()
        {
            return match s {
                Ok(i) => cx.build(out, |cx| Ok(cx.alloc_copy(&[i])?.finish().into())),
                Err(d) => cx.build(out, |cx| Ok(cx.alloc_copy(&[d])?.finish().into())),
            };
        }
        // the rest read a compact sequence by element, as GNU R's
        // ITERATE_BY_REGION reads it (a compact sequence has no Min or Max
        // method): not expanded
    }
    let iop = CODE;
    summary_items(cx, call, iop, ArgsItems(args, &rest), narm, out)
}

trait SummarySource: Copy {
    fn len(self) -> usize;
    fn get<'g>(self, cx: &'g Cx, i: usize) -> Ref<'g>;
}

#[derive(Clone, Copy)]
struct ArgsItems<'a>(Args<'a>, &'a [usize]);

impl SummarySource for ArgsItems<'_> {
    #[inline(always)]
    fn len(self) -> usize {
        self.1.len()
    }

    #[inline(always)]
    fn get<'g>(self, cx: &'g Cx, i: usize) -> Ref<'g> {
        self.0.get(cx, self.1[i])
    }
}

#[derive(Clone, Copy)]
struct RootsItems<'a>(&'a [Root<'a>]);

impl SummarySource for RootsItems<'_> {
    #[inline(always)]
    fn len(self) -> usize {
        self.0.len()
    }

    #[inline(always)]
    fn get<'g>(self, cx: &'g Cx, i: usize) -> Ref<'g> {
        self.0[i].bind(cx)
    }
}

#[cold]
#[inline(never)]
fn summary_package_altrep<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    rest: &[usize],
    narm: bool,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        // R: summary.c:588-614: single ALTREP argument dispatches to Sum/Min/Max.
        if rest.len() == 1 && args.get(cx, rest[0]).is_package_altrep() {
            let r = args.root(rest[0]);
            let mo = s.out(cx);
            let mr = mo.root();
            let handled = match CODE {
                0 => cx.altrep_sum(r, narm, mo)?,
                2 => cx.altrep_min(r, narm, mo)?,
                3 => cx.altrep_max(r, narm, mo)?,
                _ => false,
            };
            if handled {
                out.set(cx, mr.bind(cx));
                return Ok(());
            }
        }
        let mut items = Vec::with_capacity(rest.len());
        for &i in rest {
            let r = args.root(i);
            if r.bind(cx).is_package_altrep() {
                let mat = s.capture(cx, |cx, o| cx.altrep_to_std_vec_region(r, o))?;
                items.push(mat);
            } else {
                items.push(r);
            }
        }
        summary_items(cx, call, CODE, RootsItems(&items), narm, out)
    })
}

fn summary_items<S: SummarySource>(
    cx: &mut Cx,
    call: Root<'_>,
    iop: i32,
    items: S,
    narm: bool,
    out: Out<'_>,
) -> RResult<()> {
    // check the types first (GNU R's invalid_type, against the call)
    for i in 0..items.len() {
        let a = items.get(cx, i);
        let t = a.sexptype();
        let n = crate::coerce::xlength(a);
        let ok = match iop {
            0 | 4 => matches!(t, INTSXP | LGLSXP | NILSXP | REALSXP | CPLXSXP),
            _ if n > 0 => matches!(t, LGLSXP | INTSXP | REALSXP | STRSXP),
            _ => matches!(t, LGLSXP | INTSXP | REALSXP | NILSXP | STRSXP),
        };
        if !ok {
            let msg = format!("invalid 'type' ({}) of argument", type_to_char(a));
            return Err(cx.error_call(Some(call), &msg));
        }
    }
    if iop == 0 {
        return sum(cx, items, narm, out);
    }
    if iop == 4 {
        return prod(cx, items, narm, out);
    }
    minmax(cx, call, items, narm, iop == 3, out)
}

/// `.Internal(mean(x))` (summary.c:logical_mean, integer_mean, real_mean,
/// complex_mean).
// R: summary.c:do_summary (op == 1)
fn mean(cx: &mut Cx, args: Args<'_>, out: Out<'_>) -> RResult<()> {
    let x = args.get(cx, 0);
    match x.view() {
        View::Lgl(_) | View::Int(_) => {
            let res = {
                let xs = &*int_data(x);
                let n = xs.len();
                let mut s = LD::from(0.0);
                let mut has_na = false;
                for &xi in xs {
                    if xi == NA_INTEGER {
                        has_na = true;
                        break;
                    }
                    s += LD::from(xi as f64);
                }
                if has_na { NA_REAL } else { (s / LD::from(n as f64)).to_f64() }
            };
            cx.build(out, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))
        }
        View::Real(v) => {
            let res = {
                let xs = v.elements();
                let n = xs.len();
                let dn = LD::from(n as f64);
                let mut s = LD::from(0.0);
                for &xi in xs.iter() {
                    s += LD::from(xi);
                }
                let finite_s = s.to_f64().is_finite();
                if finite_s {
                    s /= dn;
                } else {
                    s = LD::from(0.0);
                    let nf = n as f64;
                    for &xi in xs.iter() {
                        s += LD::from(xi / nf);
                    }
                }
                if finite_s && s.to_f64().is_finite() {
                    let mut t = LD::from(0.0);
                    for &xi in xs.iter() {
                        t += LD::from(xi) - s;
                    }
                    s += t / dn;
                } else if s.to_f64().is_finite() {
                    let mut t = LD::from(0.0);
                    for &xi in xs.iter() {
                        t += (LD::from(xi) - s) / dn;
                    }
                    s += t;
                }
                s.to_f64()
            };
            cx.build(out, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))
        }
        View::Cplx(v) => {
            let res = {
                let xs = v.as_slice().unwrap();
                let n = xs.len();
                let dn = LD::from(n as f64);
                let (mut s, mut si) = (LD::from(0.0), LD::from(0.0));
                for &xi in xs {
                    s += LD::from(xi.r);
                    si += LD::from(xi.i);
                }
                s /= dn;
                si /= dn;
                if s.to_f64().is_finite() && si.to_f64().is_finite() {
                    let (mut t, mut ti) = (LD::from(0.0), LD::from(0.0));
                    for &xi in xs {
                        t += LD::from(xi.r) - s;
                        ti += LD::from(xi.i) - si;
                    }
                    s += t / dn;
                    si += ti / dn;
                }
                Rcomplex { r: s.to_f64(), i: si.to_f64() }
            };
            cx.build(out, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))
        }
        _ => {
            let msg = format!("invalid 'type' ({}) of argument", type_to_char(x));
            Err(cx.error(&msg))
        }
    }
}

/// `range(..., na.rm = FALSE)`.
// R: summary.c:do_range
pub fn do_range(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let (rest, narm_i) = split_na_rm(cx, args)?;
    cx.scope(|cx, s| {
        let narm_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"na.rm")?.into())))?;
        let narm_val = match narm_i {
            Some(i) => args.root(i),
            // fixup_NaRm's ScalarLogical(FALSE): the shared value
            None => s.root(cx, cx.logical_value(0)),
        };
        let mut vals = Vec::with_capacity(rest.len() + 1);
        let mut names = Vec::with_capacity(rest.len() + 1);
        for &i in &rest {
            vals.push(args.get(cx, i));
            names.push(args.name(cx, i));
        }
        vals.push(narm_val.bind(cx));
        names.push(narm_sym.bind(cx).as_sym());
        let fixed_args = s.args(cx, &vals, Some(&names));
        if rest.first().is_some_and(|&i| args.get(cx, i).is_object()) {
            let call2 = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut list = cx.cons_tagged(narm_val.bind(cx), cx.nil(), narm_sym.bind(cx).as_sym().unwrap())?;
                    for &i in rest.iter().rev() {
                        list = match args.name(cx, i) {
                            Some(sym) => cx.cons_tagged(args.get(cx, i), list, sym)?,
                            None => cx.cons(args.get(cx, i), list)?,
                        };
                    }
                    let head = call.bind(cx).as_cons().map_or_else(|| cx.nil(), |c| c.car());
                    cx.lcons(head, list)
                })
            })?;
            let Dispatched::Default(out) = cx.try_dispatch(&RANGE_GENERIC, call2, fixed_args, env, out)? else {
                return Ok(());
            };
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"range.default")?.into())))?;
            let f = s.capture(cx, |cx, o| cx.find_fun3(sym, env, Some(call), o))?;
            return cx.apply(call, f, fixed_args, env, out);
        }
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"range.default")?.into())))?;
        let f = s.capture(cx, |cx, o| cx.find_fun3(sym, env, Some(call), o))?;
        cx.apply(call, f, fixed_args, env, out)
    })
}

/// `sum`'s accumulation: an integer sum in 64 bits while it fits (`isum`),
/// doubles (`rsum`) and complex numbers (`csum`) in long double.
fn sum<S: SummarySource>(cx: &mut Cx, items: S, narm: bool, out: Out<'_>) -> RResult<()> {
    let (mut complex_a, mut real_a) = (false, false);
    for i in 0..items.len() {
        match items.get(cx, i).sexptype() {
            REALSXP => real_a = true,
            CPLXSXP => complex_a = true,
            _ => {}
        }
    }
    let mut ans_type = if complex_a {
        CPLXSXP
    } else if real_a {
        REALSXP
    } else {
        INTSXP
    };
    let (mut zr, mut zi) = (0.0f64, 0.0f64);
    let mut il: i64 = 0;
    let mut use_isum = true;
    let mut empty = true;
    let mut na_answer = false;
    for i in 0..items.len() {
        let a = items.get(cx, i);
        if crate::coerce::xlength(a) == 0 {
            continue;
        }
        let updated;
        match a.view() {
            View::Lgl(_) | View::Int(_) => {
                let xs = &*int_data(a);
                // isum: NA (unless na.rm) is the answer; 42 is an
                // impending overflow (then risum)
                let r = isum(xs, narm);
                match r {
                    Isum::Na => {
                        na_answer = true;
                        break;
                    }
                    Isum::Overflow if use_isum => {
                        use_isum = false;
                        if ans_type == INTSXP {
                            ans_type = REALSXP;
                        }
                        zr = il as f64 + risum(xs, narm).1;
                        updated = true;
                    }
                    Isum::Value(v, up) if use_isum => {
                        updated = up;
                        if up {
                            if ans_type == INTSXP {
                                let s = il as f64 + v as f64;
                                if s > i32::MAX as f64 || s < i32::MIN as f64 + 1.0 {
                                    ans_type = REALSXP;
                                    zr = s;
                                } else {
                                    il += v;
                                }
                            } else {
                                zr += v as f64;
                            }
                        }
                    }
                    _ => {
                        let (up, t) = risum(xs, narm);
                        updated = up;
                        if up {
                            zr += t;
                        }
                    }
                }
            }
            View::Real(v) => {
                if ans_type == INTSXP {
                    ans_type = REALSXP;
                    if !empty {
                        zr = il as f64;
                    }
                }
                let (up, t) = rsum(&v.elements(), narm);
                updated = up;
                if up {
                    zr = add_sse(zr, t);
                }
            }
            View::Cplx(v) => {
                if ans_type == INTSXP {
                    ans_type = CPLXSXP;
                    if !empty {
                        zr = il as f64;
                    }
                } else if ans_type == REALSXP {
                    ans_type = CPLXSXP;
                }
                let (up, t) = csum(v.as_slice().unwrap(), narm);
                updated = up;
                if up {
                    zr += t.r;
                    zi += t.i;
                }
            }
            _ => unreachable!("robigo: checked"),
        }
        if empty && updated {
            empty = false;
        }
    }
    cx.build(out, |cx| {
        Ok(match ans_type {
            INTSXP => cx.alloc_copy(&[if na_answer { NA_INTEGER } else { il as i32 }])?.finish().into(),
            REALSXP => cx.alloc_copy(&[if na_answer { NA_REAL } else { zr }])?.finish().into(),
            _ => {
                let z = if na_answer { Rcomplex { r: NA_REAL, i: NA_REAL } } else { Rcomplex { r: zr, i: zi } };
                cx.alloc_copy(&[z])?.finish().into()
            }
        })
    })
}

/// `isum`'s outcome.
enum Isum {
    /// an NA without na.rm
    Na,
    /// the running sum left the range `isum` checks (`return 42`)
    Overflow,
    Value(i64, bool),
}

/// `isum(sx, &value, narm, call)` with `LONG_INT`: the 64-bit sum and
/// whether any element counted; the overflow check every 1000 elements
/// past the first 2^32 is unreachable for vectors robigo can hold.
// R: summary.c:isum
fn isum(xs: &[i32], narm: bool) -> Isum {
    let mut s: i64 = 0;
    let mut updated = false;
    for (k, &x) in xs.iter().enumerate() {
        if x != NA_INTEGER {
            updated = true;
            s += x as i64;
            if k > (1usize << 31) && !(-9000000000000000..=9000000000000000).contains(&s) {
                return Isum::Overflow;
            }
        } else if !narm {
            return Isum::Na;
        }
    }
    Isum::Value(s, updated)
}

/// `risum`: an integer vector's sum in long double.
// R: summary.c:risum
fn risum(xs: &[i32], narm: bool) -> (bool, f64) {
    let mut s = LD::ZERO;
    let mut updated = false;
    for &x in xs {
        if x != NA_INTEGER {
            updated = true;
            s += x as f64;
        } else if !narm {
            return (true, NA_REAL);
        }
    }
    (updated, ld_to_double(s))
}

/// A long double sum as `rsum` returns it: beyond `DBL_MAX` infinite.
fn ld_to_double(s: LD) -> f64 {
    if s > LD::from_f64(f64::MAX) {
        f64::INFINITY
    } else if s < LD::from_f64(-f64::MAX) {
        f64::NEG_INFINITY
    } else {
        s.to_f64()
    }
}

/// Double addition with SSE NaN propagation (first NaN operand wins),
/// matching GNU R's compiled C code on x86_64.
#[inline]
fn add_sse(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        f64::from_bits(a.to_bits() | (1u64 << 51))
    } else if b.is_nan() {
        f64::from_bits(b.to_bits() | (1u64 << 51))
    } else {
        a + b
    }
}

/// Double multiplication with SSE NaN propagation (first NaN operand wins).
#[inline]
fn mul_sse(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        f64::from_bits(a.to_bits() | (1u64 << 51))
    } else if b.is_nan() {
        f64::from_bits(b.to_bits() | (1u64 << 51))
    } else {
        a * b
    }
}

/// `rsum`: a double vector's sum in long double.
// R: summary.c:rsum
fn rsum(xs: &[f64], narm: bool) -> (bool, f64) {
    if !narm {
        return (!xs.is_empty(), ld_to_double(LD::ZERO.sum_from(xs)));
    }
    let mut s = LD::ZERO;
    let mut updated = false;
    for run in xs.split(|v| v.is_nan()) {
        if !run.is_empty() {
            updated = true;
            s = s.sum_from(run);
        }
    }
    (updated, ld_to_double(s))
}

/// `csum`.
// R: summary.c:csum
fn csum(xs: &[Rcomplex], narm: bool) -> (bool, Rcomplex) {
    let (mut sr, mut si) = (LD::ZERO, LD::ZERO);
    let mut updated = false;
    for z in xs {
        if !narm || (!z.r.is_nan() && !z.i.is_nan()) {
            updated = true;
            sr += z.r;
            si += z.i;
        }
    }
    (updated, Rcomplex { r: sr.to_f64(), i: si.to_f64() })
}

/// `prod`: the product of the arguments' products (`iprod`, `rprod`,
/// `cprod`), a double unless an argument is complex (an empty one too).
// R: summary.c:do_summary (prod), iprod, rprod, cprod
fn prod<S: SummarySource>(cx: &mut Cx, items: S, narm: bool, out: Out<'_>) -> RResult<()> {
    let (mut zr, mut zi) = (1.0f64, 0.0f64);
    let mut cplx = false;
    for i in 0..items.len() {
        let a = items.get(cx, i);
        if crate::coerce::xlength(a) == 0 {
            cplx |= a.sexptype() == CPLXSXP;
            continue;
        }
        let (updated, tmp) = match a.view() {
            View::Real(v) => rprod(&v.elements(), narm),
            View::Lgl(v) => iprod(v.as_slice().unwrap().iter().map(|l| l.0), narm),
            View::Int(v) => iprod(v.elements().iter().copied(), narm),
            View::Cplx(v) => {
                cplx = true;
                let (updated, z) = cprod(v.as_slice().unwrap(), narm);
                if updated {
                    let (r, im) = (zr, zi);
                    zr = r * z.r - im * z.i;
                    zi = r * z.i + im * z.r;
                }
                continue;
            }
            _ => unreachable!("robigo: checked"),
        };
        if updated {
            zr = mul_sse(zr, tmp);
            zi = mul_sse(zi, tmp);
        }
    }
    if cplx { cx.build_scalar(out, Rcomplex { r: zr, i: zi }) } else { cx.build_scalar(out, zr) }
}

/// `iprod`: an integer vector's product in long double; NA (and the
/// product so far NaN) NA.
// R: summary.c:iprod
fn iprod(xs: impl Iterator<Item = i32>, narm: bool) -> (bool, f64) {
    let mut s = LD::ONE;
    let mut updated = false;
    for x in xs {
        if x != NA_INTEGER {
            s *= x as f64;
            updated = true;
        } else if !narm {
            return (true, NA_REAL);
        }
        if s.is_nan() {
            return (updated, NA_REAL);
        }
    }
    (updated, ld_to_double(s))
}

/// `rprod`.
// R: summary.c:rprod
fn rprod(xs: &[f64], narm: bool) -> (bool, f64) {
    let (s, updated) = if !narm {
        (LD::ONE.prod_from(xs), !xs.is_empty())
    } else {
        let mut s = LD::ONE;
        let mut updated = false;
        for run in xs.split(|v| v.is_nan()) {
            if !run.is_empty() {
                updated = true;
                s = s.prod_from(run);
            }
        }
        (s, updated)
    };
    (updated, ld_to_double(s))
}

/// `cprod`.
// R: summary.c:cprod
fn cprod(xs: &[Rcomplex], narm: bool) -> (bool, Rcomplex) {
    let (mut sr, mut si) = (LD::ONE, LD::ZERO);
    let mut updated = false;
    for z in xs {
        if !narm || (!z.r.is_nan() && !z.i.is_nan()) {
            updated = true;
            let (tr, ti) = (sr, si);
            sr = tr * z.r - ti * z.i;
            si = tr * z.i + ti * z.r;
        }
    }
    (updated, Rcomplex { r: sr.to_f64(), i: si.to_f64() })
}

/// `min` and `max` over the arguments (`imin`/`imax`, `rmin`/`rmax`,
/// `smin`/`smax` and the merge across arguments).
fn minmax<S: SummarySource>(cx: &mut Cx, call: Root<'_>, items: S, narm: bool, max: bool, out: Out<'_>) -> RResult<()> {
    let mut ans_type = INTSXP;
    let mut icum: i32 = if max { i32::MIN + 1 } else { i32::MAX };
    let mut zr: f64 = if max { f64::NEG_INFINITY } else { f64::INFINITY };
    let mut empty = true;
    // the string answer, a CHARSXP's bytes and mark (None: NA), kept
    // outside the reads
    let mut scum: Option<Option<(Vec<u8>, Encoding)>> = None;
    let loc = cx.locale();
    // Scollate's first error, raised once the arguments are read (nothing
    // GNU R does between its comparisons is observable)
    let mut collate_err = None;
    let icu_ov = cx.icu_override();
    let custom = cx.icu_collator();
    let mut cmp = |a: robigo_text::Str<'_>, b: robigo_text::Str<'_>| -> std::cmp::Ordering {
        crate::text::mark_icu_used(cx);
        match crate::text::scollate_custom(a, b, loc, icu_ov, custom.as_deref()) {
            Ok(o) => o,
            Err(e) => {
                collate_err.get_or_insert(e);
                std::cmp::Ordering::Equal
            }
        }
    };
    let int_str = |v: i32| -> Option<(Vec<u8>, Encoding)> {
        let mut b = Vec::new();
        crate::coerce::int_string(&mut b, v).then_some((b, Encoding::Native))
    };
    let dec = cx.out_dec();
    let real_str = |v: f64| -> Option<(Vec<u8>, Encoding)> {
        let mut b = Vec::new();
        crate::coerce::real_string(&mut b, v, &dec).then_some((b, Encoding::Native))
    };
    for i in 0..items.len() {
        let a = items.get(cx, i);
        let n = crate::coerce::xlength(a);
        if n == 0 {
            if a.sexptype() == STRSXP {
                if !empty && ans_type == INTSXP {
                    scum = Some(int_str(icum));
                } else if !empty && ans_type == REALSXP {
                    scum = Some(real_str(zr));
                }
                ans_type = STRSXP;
            } else if ans_type < a.sexptype() && a.sexptype() != NILSXP && ans_type != CPLXSXP {
                if !empty && ans_type == INTSXP {
                    zr = if icum == NA_INTEGER { NA_REAL } else { icum as f64 };
                }
                ans_type = a.sexptype();
            }
            continue;
        }
        let mut updated = false;
        let (mut int_a, mut real_a) = (false, false);
        let (mut itmp, mut tmp) = (0i32, 0.0f64);
        let mut stmp: Option<(Vec<u8>, Encoding)> = None;
        match a.view() {
            View::Lgl(_) | View::Int(_) => {
                int_a = true;
                let xs = &*int_data(a);
                let mut s = 0;
                for &x in xs {
                    if x != NA_INTEGER {
                        if !updated || (if max { s < x } else { s > x }) {
                            s = x;
                            updated = true;
                        }
                    } else if !narm {
                        s = NA_INTEGER;
                        updated = true;
                        break;
                    }
                }
                itmp = s;
            }
            View::Real(v) => {
                real_a = true;
                if ans_type == INTSXP {
                    ans_type = REALSXP;
                    if !empty {
                        zr = if icum == NA_INTEGER { NA_REAL } else { icum as f64 };
                    }
                }
                let mut s = 0.0f64;
                for &x in v.elements().iter() {
                    if x.is_nan() {
                        if !narm {
                            if !robigo_text::is_na(s) {
                                s = x;
                            }
                            updated = true;
                        }
                    } else if !updated || (if max { x > s } else { x < s }) {
                        s = x;
                        updated = true;
                    }
                }
                tmp = s;
            }
            View::Str(v) => {
                if !empty && ans_type == INTSXP {
                    scum = Some(int_str(icum));
                } else if !empty && ans_type == REALSXP {
                    scum = Some(real_str(zr));
                }
                ans_type = STRSXP;
                let na = cx.na_string();
                let mut s: Option<Char<'_>> = None;
                for &c in v.as_slice().unwrap() {
                    if c != na {
                        let better = match s {
                            None => true,
                            Some(p) => {
                                p != c && {
                                    let o = cmp(crate::coerce::text(p), crate::coerce::text(c));
                                    if max { o == std::cmp::Ordering::Less } else { o == std::cmp::Ordering::Greater }
                                }
                            }
                        };
                        if !updated || better {
                            s = Some(c);
                            updated = true;
                        }
                    } else if !narm {
                        s = None;
                        updated = true;
                        break;
                    }
                }
                stmp = s.map(|c| (c.bytes().to_vec(), c.enc()));
            }
            _ => unreachable!("robigo: checked"),
        }
        if updated {
            match ans_type {
                INTSXP => {
                    if icum == NA_INTEGER {
                    } else if itmp == NA_INTEGER || (!max && itmp < icum) || (max && itmp > icum) {
                        icum = itmp;
                    }
                }
                REALSXP => {
                    if int_a {
                        tmp = if itmp == NA_INTEGER { NA_REAL } else { itmp as f64 };
                    }
                    if robigo_text::is_na(zr) {
                    } else if tmp.is_nan() {
                        if robigo_text::is_na(tmp) {
                            zr = tmp;
                        } else {
                            zr += tmp;
                        }
                    } else if (!max && tmp < zr) || (max && tmp > zr) {
                        zr = tmp;
                    }
                }
                _ => {
                    if int_a {
                        stmp = int_str(itmp);
                    } else if real_a {
                        stmp = real_str(tmp);
                    }
                    if empty {
                        scum = Some(stmp);
                    } else if let Some(Some(cur)) = &scum {
                        let replace = match &stmp {
                            None => true,
                            Some(st) => {
                                st != cur && {
                                    let o = cmp(crate::coerce::text_held(st), crate::coerce::text_held(cur));
                                    if max { o == std::cmp::Ordering::Greater } else { o == std::cmp::Ordering::Less }
                                }
                            }
                        };
                        if replace {
                            scum = Some(stmp);
                        }
                    }
                }
            }
        }
        if empty && updated {
            empty = false;
        }
    }
    if let Some(e) = collate_err {
        return Err(e.raise(cx, Some(call)));
    }
    if empty {
        if ans_type == STRSXP {
            cx.warning_call(Some(call), "no non-missing arguments, returning NA")?;
        } else {
            let msg = if max {
                "no non-missing arguments to max; returning -Inf"
            } else {
                "no non-missing arguments to min; returning Inf"
            };
            cx.warning_call(Some(call), msg)?;
            ans_type = REALSXP;
        }
    }
    cx.build_with(out, |cx| {
        Ok(Built::done(match ans_type {
            INTSXP => cx.alloc_copy(&[icum])?.finish().into(),
            REALSXP => cx.alloc_copy(&[zr])?.finish().into(),
            _ => {
                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                let c = match scum.as_ref().and_then(|s| s.as_ref()) {
                    None => cx.na_string(),
                    Some((b, e)) => cx.mk_char(b, *e)?,
                };
                v.set(0, c);
                Ref::from(v.finish())
            }
        }))
    })
}

const ALL_ANY: [Generic; 2] = [Generic::group("Summary", "all"), Generic::group("Summary", "any")];

/// `all(..., na.rm = FALSE)` (`CODE` 1), `any` (2).
// R: logic.c:do_logic3, checkValues
pub fn do_logic3<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let is_any = CODE == 2;
    let Dispatched::Default(out) = summary_dispatch(cx, &ALL_ANY[(CODE - 1) as usize], call, args, env, out)? else {
        return Ok(());
    };
    let (rest, narm_i) = split_na_rm(cx, args)?;
    let narm = match narm_i {
        Some(i) => {
            let (v, n) = crate::util::as_logical_n(cx, args.get(cx, i));
            if crate::util::is_vector_atomic(args.get(cx, i)) && n > 1 {
                let msg = format!("'length = {n}' in coercion to 'logical(1)'");
                return Err(cx.error_call(Some(call), &msg));
            }
            v
        }
        None => 0,
    };
    // checkValues reads an NA na.rm as true
    let narm = narm != 0;
    let mut val = !is_any;
    let mut has_na = false;
    for &i in &rest {
        let t = args.get(cx, i);
        if crate::coerce::xlength(t) == 0 {
            continue;
        }
        if t.sexptype() != LGLSXP && t.sexptype() != INTSXP {
            let msg = format!("coercing argument of type '{}' to logical", type_to_char(t));
            cx.warning_call(Some(call), &msg)?;
        }
        let r = cx.scope(|cx, s| {
            let o = s.out(cx);
            let lr = o.root();
            if args.get(cx, i).sexptype() == LGLSXP {
                o.set(cx, args.get(cx, i));
            } else {
                let w = cx.build_with(o, |cx| coerce(cx, args.get(cx, i), LGLSXP, true))?;
                w.signal(cx)?;
            }
            let xs = lr.bind(cx).as_ints().unwrap();
            // checkValues
            let mut na = false;
            for &x in xs {
                if !narm && x == NA_INTEGER {
                    na = true;
                } else {
                    if x == 1 && is_any {
                        return Ok(Some(true));
                    }
                    if x == 0 && !is_any {
                        return Ok(Some(false));
                    }
                }
            }
            Ok(if na { None } else { Some(!is_any) })
        })?;
        match r {
            Some(v) => {
                val = v;
                if (is_any && v) || (!is_any && !v) {
                    has_na = false;
                    break;
                }
            }
            None => has_na = true,
        }
    }
    // the shared value (ScalarLogical)
    let ans = if has_na { NA_INTEGER } else { val as i32 };
    cx.scalar_logical(out, ans)
}

/// `.Internal(pmin(na.rm, ...))` (`CODE` 0), `pmax` (1).
// R: summary.c:do_pmin
pub fn do_pmin<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let is_max = CODE == 1;
    // CAR(args): R_NilValue (asLogical NA) when there is none
    let narm = if args.is_empty() { NA_INTEGER } else { crate::util::as_logical(cx, args.get(cx, 0)) };
    if narm == NA_INTEGER {
        return Err(cx.error("invalid 'na.rm' value"));
    }
    let narm = narm != 0;
    if args.len() < 2 {
        return Err(cx.error("no arguments"));
    }
    let ok = |t: u8| matches!(t, NILSXP | LGLSXP | INTSXP | REALSXP | STRSXP);
    let x0 = args.get(cx, 1);
    let mut anstype = x0.sexptype();
    if !ok(anstype) {
        return Err(cx.error("invalid input type"));
    }
    if args.len() == 2 {
        out.set(cx, args.get(cx, 1));
        return Ok(());
    }
    let mut len = crate::coerce::xlength(x0);
    for i in 2..args.len() {
        let x = args.get(cx, i);
        let t = x.sexptype();
        if !ok(t) {
            return Err(cx.error("invalid input type"));
        }
        if t > anstype {
            anstype = t;
        }
        let n = crate::coerce::xlength(x);
        if (len > 0) ^ (n > 0) {
            len = 0;
            break;
        }
        len = len.max(n);
    }
    if anstype < INTSXP {
        anstype = INTSXP;
    }
    if len == 0 {
        return cx.build(out, |cx| {
            Ok(match anstype {
                INTSXP => cx.alloc_vector::<i32>(0)?.finish().into(),
                REALSXP => cx.alloc_vector::<f64>(0)?.finish().into(),
                _ => cx.alloc_vector::<Char<'_>>(0)?.finish().into(),
            })
        });
    }
    if (1..args.len()).any(|i| !len.is_multiple_of(crate::coerce::xlength(args.get(cx, i)))) {
        cx.warning("an argument will be fractionally recycled")?;
    }
    cx.scope(|cx, s| {
        let mut parts: Vec<Root<'_>> = Vec::with_capacity(args.len() - 1);
        for i in 1..args.len() {
            let arg = args.root(i);
            if arg.bind(cx).sexptype() == anstype {
                parts.push(arg);
            } else {
                let c = s.capture(cx, |cx, o| coerce_vector_with(cx, arg, anstype, false, o))?;
                parts.push(c);
            }
        }
        cx.build_with(out, |cx| {
            let parts: Vec<Ref<'_>> = parts.iter().map(|r| r.bind(cx)).collect();
            if anstype == STRSXP {
                let loc = cx.locale();
                let na = cx.na_string();
                let first = parts[0].as_vector::<Char<'_>>().unwrap();
                let mut ra: Vec<Char<'_>> = (0..len).map(|i| first.get(i % first.len())).collect();
                let custom = cx.icu_collator();
                for p in &parts[1..] {
                    let r = p.as_vector::<Char<'_>>().unwrap();
                    for (i, slot) in ra.iter_mut().enumerate() {
                        let (tmp, t2) = (r.get(i % r.len()), *slot);
                        let better = t2 != na && tmp != na && tmp != t2 && {
                            crate::text::mark_icu_used(cx);
                            match crate::text::scollate_custom(
                                crate::coerce::text(tmp),
                                crate::coerce::text(t2),
                                loc,
                                cx.icu_override(),
                                custom.as_deref(),
                            ) {
                                Ok(o) => {
                                    o == if is_max { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less }
                                }
                                Err(e) => return Ok(Built::fail(e.diag(Some(call)))),
                            }
                        };
                        if (narm && t2 == na) || better || (!narm && tmp == na) {
                            *slot = tmp;
                        }
                    }
                }
                let mut v = cx.alloc_vector::<Char<'_>>(len)?;
                for (i, &c) in ra.iter().enumerate() {
                    v.set(i, c);
                }
                Ok(Built::done(v.finish()))
            } else if anstype == INTSXP {
                let first = parts[0].as_ints().unwrap();
                let mut ra: Vec<i32> = (0..len).map(|i| first[i % first.len()]).collect();
                for p in &parts[1..] {
                    let r = p.as_ints().unwrap();
                    for (i, slot) in ra.iter_mut().enumerate() {
                        let tmp = r[i % r.len()];
                        let a = *slot;
                        let better = if is_max { tmp > a } else { tmp < a };
                        if (narm && a == NA_INTEGER)
                            || (a != NA_INTEGER && tmp != NA_INTEGER && better)
                            || (!narm && tmp == NA_INTEGER)
                        {
                            *slot = tmp;
                        }
                    }
                }
                Ok(Built::done(cx.alloc_copy(&ra)?.finish()))
            } else {
                let first = parts[0].as_vector::<f64>().unwrap().as_slice().unwrap();
                let mut ra: Vec<f64> = (0..len).map(|i| first[i % first.len()]).collect();
                for p in &parts[1..] {
                    let r = p.as_vector::<f64>().unwrap().as_slice().unwrap();
                    for (i, slot) in ra.iter_mut().enumerate() {
                        let tmp = r[i % r.len()];
                        let a = *slot;
                        let better = if is_max { tmp > a } else { tmp < a };
                        if (narm && a.is_nan()) || (!a.is_nan() && !tmp.is_nan() && better) || (!narm && tmp.is_nan()) {
                            *slot = tmp;
                        }
                    }
                }
                Ok(Built::done(cx.alloc_copy(&ra)?.finish()))
            }
        })
    })
}

/// `.Internal(which(x))`: the 1-based positions of `x`'s TRUEs, named by
/// `x`'s names.
// R: summary.c:do_which
pub fn do_which(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("which", true).check_arity(cx, call, args)?;
    let v = args.get(cx, 0);
    let View::Lgl(l) = v.view() else {
        return Err(cx.error("argument to 'which' is not logical"));
    };
    if v.is_package_altrep() {
        return Err(not_yet(cx, Some(call), "which() of a package ALTREP vector"));
    }
    let pos: Vec<i32> =
        l.as_slice().unwrap().iter().enumerate().filter(|(_, x)| x.0 == 1).map(|(i, _)| i as i32 + 1).collect();
    let x = args.root(0);
    cx.build(out, |cx| {
        let mut ans = cx.alloc_copy(&pos)?;
        if let Some(nm) = crate::attrib::names(x.bind(cx)).and_then(|n| n.as_vector::<Char<'_>>()) {
            let mut n = cx.alloc_vector::<Char<'_>>(pos.len())?;
            for (k, &p) in pos.iter().enumerate() {
                n.set(k, nm.get(p as usize - 1));
            }
            let mut a = crate::attrib::Attrs::new();
            a.install(crate::attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Names), value: n.finish().into() });
            a.apply(cx, &mut ans)?;
        }
        Ok(ans.finish().into())
    })
}

/// `.Internal(which.min(x))` (CODE 0) and `.Internal(which.max(x))` (1):
/// the 1-based position of the first minimum (maximum) of `x`, NA and NaN
/// skipped, named by the element's name; `integer(0)` when there is none.
/// An object other than a data frame is compared by `xtfrm(x)`, evaluated
/// in the caller's environment; anything else not numeric is coerced to
/// double first.
// R: summary.c:do_first_min
pub fn do_first_min<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = if CODE == 0 { crate::row!("which.min", true) } else { crate::row!("which.max", true) };
    row.check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let mut sx = args.root(0);
        let x = sx.bind(cx);
        if x.is_object() && !crate::attrib::inherits(x, b"data.frame") {
            // eval(lang2(install("xtfrm"), sx), rho)
            let c = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let tail = cx.cons(sx.bind(cx), cx.nil())?;
                    let f = cx.install(b"xtfrm")?;
                    cx.lcons(f.into(), tail)
                })
            })?;
            sx = s.capture(cx, |cx, o| cx.eval(c, env, o))?;
        } else if !crate::util::is_numeric(x) {
            sx = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, sx, REALSXP, o))?;
        }
        let x = sx.bind(cx);
        if x.is_package_altrep() {
            let what = if CODE == 0 {
                "which.min() of a package ALTREP vector"
            } else {
                "which.max() of a package ALTREP vector"
            };
            return Err(not_yet(cx, Some(call), what));
        }
        let mut indx: Option<usize> = None;
        match x.view() {
            // with only (TRUE, FALSE, NA): the first FALSE (TRUE) ends the
            // search, else the first non-NA
            View::Lgl(v) => {
                let want = if CODE == 0 { 0 } else { 1 };
                for (i, l) in v.as_slice().unwrap().iter().enumerate() {
                    if l.0 == want {
                        indx = Some(i);
                        break;
                    } else if indx.is_none() && l.0 != NA_INTEGER {
                        indx = Some(i);
                    }
                }
            }
            View::Int(v) => {
                let mut best = if CODE == 0 { i32::MAX } else { i32::MIN };
                for (i, &r) in v.as_slice().unwrap().iter().enumerate() {
                    let better = if CODE == 0 { r < best } else { r > best };
                    if r != NA_INTEGER && (better || indx.is_none()) {
                        best = r;
                        indx = Some(i);
                    }
                }
            }
            View::Real(v) => {
                let mut best = if CODE == 0 { f64::INFINITY } else { f64::NEG_INFINITY };
                for (i, &r) in v.as_slice().unwrap().iter().enumerate() {
                    let better = if CODE == 0 { r < best } else { r > best };
                    if !r.is_nan() && (better || indx.is_none()) {
                        best = r;
                        indx = Some(i);
                    }
                }
            }
            _ => {}
        }
        cx.build(out, |cx| {
            let x = sx.bind(cx);
            let Some(i) = indx else { return Ok(cx.alloc_vector::<i32>(0)?.finish().into()) };
            let name = crate::attrib::names(x).and_then(|n| n.as_vector::<Char<'_>>()).map(|n| n.get(i));
            let mut a = crate::attrib::Attrs::new();
            if let Some(name) = name {
                let mut n = cx.alloc_vector::<Char<'_>>(1)?;
                n.set(0, name);
                a.install(crate::attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Names), value: n.finish().into() });
            }
            // a position past INT_MAX is a double
            if i + 1 > i32::MAX as usize {
                let mut ans = cx.alloc_copy(&[(i + 1) as f64])?;
                a.apply(cx, &mut ans)?;
                Ok(ans.finish().into())
            } else {
                let mut ans = cx.alloc_copy(&[(i + 1) as i32])?;
                a.apply(cx, &mut ans)?;
                Ok(ans.finish().into())
            }
        })
    })
}
