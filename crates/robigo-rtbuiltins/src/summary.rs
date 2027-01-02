use crate::coerce::vector::{coerce, coerce_vector_with};
use crate::util::{not_yet, type_to_char};
use robigo_numerics::ldouble::LDouble as LD;
use robigo_numerics::policy::{Accumulator, NumericPolicy, mean_with};
use robigo_rtcore::types::*;
use robigo_rtcore::{
    Args, Built, Char, Cx, Dispatched, Encoding, Generic, Lgl, Out, RResult, Rcomplex, Ref, Root, View,
};

const NA_INTEGER: i32 = i32::MIN;
const NA_REAL: f64 = robigo_text::NA_REAL;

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
            None => s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(0)))?,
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

fn int_data(a: Ref<'_>) -> std::borrow::Cow<'_, [i32]> {
    if a.is_compact_seq() {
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
        if rest.len() == 1 && args.get(cx, rest[0]).needs_rooted_altrep() {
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
            if r.bind(cx).needs_rooted_altrep() {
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

// R: summary.c:do_summary (op == 1)
fn mean(cx: &mut Cx, args: Args<'_>, out: Out<'_>) -> RResult<()> {
    match cx.numeric_policy() {
        NumericPolicy::Exact => mean_with_policy::<LD>(cx, args, out),
        NumericPolicy::Fast => mean_with_policy::<f64>(cx, args, out),
    }
}

// R: summary.c:logical_mean, integer_mean, real_mean, complex_mean
fn mean_with_policy<A: Accumulator>(cx: &mut Cx, args: Args<'_>, out: Out<'_>) -> RResult<()> {
    let x = args.get(cx, 0);
    match x.view() {
        View::Lgl(_) | View::Int(_) => {
            let res = {
                let xs = &*int_data(x);
                let n = xs.len();
                let mut s = A::ZERO;
                let mut has_na = false;
                for &xi in xs {
                    if xi == NA_INTEGER {
                        has_na = true;
                        break;
                    }
                    s += xi as f64;
                }
                if has_na { NA_REAL } else { (s / A::from_f64(n as f64)).to_f64() }
            };
            cx.build(out, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))
        }
        View::Real(v) => {
            let res = mean_with::<A>(&v.elements());
            cx.build(out, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))
        }
        View::Cplx(v) => {
            let res = {
                let xs = v.as_slice().unwrap();
                let n = xs.len();
                let dn = A::from_f64(n as f64);
                let (mut s, mut si) = (A::ZERO, A::ZERO);
                for &xi in xs {
                    s += xi.r;
                    si += xi.i;
                }
                s /= dn;
                si /= dn;
                if s.to_f64().is_finite() && si.to_f64().is_finite() {
                    let (mut t, mut ti) = (A::ZERO, A::ZERO);
                    for &xi in xs {
                        t += A::from_f64(xi.r) - s;
                        ti += A::from_f64(xi.i) - si;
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

// R: summary.c:do_range
pub fn do_range(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let (rest, narm_i) = split_na_rm(cx, args)?;
    cx.scope(|cx, s| {
        let narm_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"na.rm")?.into())))?;
        let narm_val = match narm_i {
            Some(i) => args.root(i),
            None => s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(0)))?,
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

fn sum<S: SummarySource>(cx: &mut Cx, items: S, narm: bool, out: Out<'_>) -> RResult<()> {
    match cx.numeric_policy() {
        NumericPolicy::Exact => sum_with::<S, LD>(cx, items, narm, out),
        NumericPolicy::Fast => sum_with::<S, f64>(cx, items, narm, out),
    }
}

fn sum_with<S: SummarySource, A: Accumulator>(cx: &mut Cx, items: S, narm: bool, out: Out<'_>) -> RResult<()> {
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
                        zr = il as f64 + risum::<A>(xs, narm).1;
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
                        let (up, t) = risum::<A>(xs, narm);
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
                let (up, t) = rsum::<A>(&v.elements(), narm);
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
                let (up, t) = csum::<A>(v.as_slice().unwrap(), narm);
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

// R: summary.c:risum
fn risum<A: Accumulator>(xs: &[i32], narm: bool) -> (bool, f64) {
    let mut s = A::ZERO;
    let mut updated = false;
    for &x in xs {
        if x != NA_INTEGER {
            updated = true;
            s += x as f64;
        } else if !narm {
            return (true, NA_REAL);
        }
    }
    (updated, s.to_f64_clamped())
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

// R: summary.c:rsum
fn rsum<A: Accumulator>(xs: &[f64], narm: bool) -> (bool, f64) {
    if !narm {
        return (!xs.is_empty(), A::ZERO.sum_from(xs).to_f64_clamped());
    }
    let mut s = A::ZERO;
    let mut updated = false;
    for run in xs.split(|v| v.is_nan()) {
        if !run.is_empty() {
            updated = true;
            s = s.sum_from(run);
        }
    }
    (updated, s.to_f64_clamped())
}

// R: summary.c:csum
fn csum<A: Accumulator>(xs: &[Rcomplex], narm: bool) -> (bool, Rcomplex) {
    let (mut sr, mut si) = (A::ZERO, A::ZERO);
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

// R: summary.c:do_summary (prod), iprod, rprod, cprod
fn prod<S: SummarySource>(cx: &mut Cx, items: S, narm: bool, out: Out<'_>) -> RResult<()> {
    match cx.numeric_policy() {
        NumericPolicy::Exact => prod_with::<S, LD>(cx, items, narm, out),
        NumericPolicy::Fast => prod_with::<S, f64>(cx, items, narm, out),
    }
}

fn prod_with<S: SummarySource, A: Accumulator>(cx: &mut Cx, items: S, narm: bool, out: Out<'_>) -> RResult<()> {
    let (mut zr, mut zi) = (1.0f64, 0.0f64);
    let mut cplx = false;
    for i in 0..items.len() {
        let a = items.get(cx, i);
        if crate::coerce::xlength(a) == 0 {
            cplx |= a.sexptype() == CPLXSXP;
            continue;
        }
        let (updated, tmp) = match a.view() {
            View::Real(v) => rprod::<A>(&v.elements(), narm),
            View::Lgl(v) => iprod::<A>(v.as_slice().unwrap().iter().map(|l| l.0), narm),
            View::Int(v) => iprod::<A>(v.elements().iter().copied(), narm),
            View::Cplx(v) => {
                cplx = true;
                let (updated, z) = cprod::<A>(v.as_slice().unwrap(), narm);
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

// R: summary.c:iprod
fn iprod<A: Accumulator>(xs: impl Iterator<Item = i32>, narm: bool) -> (bool, f64) {
    let mut s = A::ONE;
    let mut updated = false;
    for x in xs {
        if x != NA_INTEGER {
            s *= A::from_f64(x as f64);
            updated = true;
        } else if !narm {
            return (true, NA_REAL);
        }
        if s.is_nan() {
            return (updated, NA_REAL);
        }
    }
    (updated, s.to_f64_clamped())
}

// R: summary.c:rprod
fn rprod<A: Accumulator>(xs: &[f64], narm: bool) -> (bool, f64) {
    let (s, updated) = if !narm {
        (A::ONE.prod_from(xs), !xs.is_empty())
    } else {
        let mut s = A::ONE;
        let mut updated = false;
        for run in xs.split(|v| v.is_nan()) {
            if !run.is_empty() {
                updated = true;
                s = s.prod_from(run);
            }
        }
        (s, updated)
    };
    (updated, s.to_f64_clamped())
}

// R: summary.c:cprod
fn cprod<A: Accumulator>(xs: &[Rcomplex], narm: bool) -> (bool, Rcomplex) {
    let (mut sr, mut si) = (A::ONE, A::ZERO);
    let mut updated = false;
    for z in xs {
        if !narm || (!z.r.is_nan() && !z.i.is_nan()) {
            updated = true;
            let (tr, ti) = (sr, si);
            let (zr, zi) = (A::from_f64(z.r), A::from_f64(z.i));
            sr = tr * zr - ti * zi;
            si = tr * zi + ti * zr;
        }
    }
    (updated, Rcomplex { r: sr.to_f64(), i: si.to_f64() })
}

fn minmax<S: SummarySource>(cx: &mut Cx, call: Root<'_>, items: S, narm: bool, max: bool, out: Out<'_>) -> RResult<()> {
    let mut ans_type = INTSXP;
    let mut icum: i32 = if max { i32::MIN + 1 } else { i32::MAX };
    let mut zr: f64 = if max { f64::NEG_INFINITY } else { f64::INFINITY };
    let mut empty = true;
    // the string answer, a CHARSXP's bytes and mark (None: NA), kept
    // outside the reads
    let mut scum: Option<Option<(Vec<u8>, Encoding)>> = None;
    let coll = crate::text::Scollator::new(cx);
    // Scollate's first error, raised once the arguments are read (nothing
    // GNU R does between its comparisons is observable)
    let mut collate_err = None;
    let mut cmp = |a: robigo_text::Str<'_>, b: robigo_text::Str<'_>| -> std::cmp::Ordering {
        match coll.cmp(a, b) {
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
    let dec_warn = cx.decimal_mark_warning(&dec);
    let mut dec_warns = 0usize;
    let mut real_str = |v: f64| -> Option<(Vec<u8>, Encoding)> {
        let mut b = Vec::new();
        let ok = crate::coerce::real_string_scipen(&mut b, v, &dec, cx.scipen());
        if ok && dec_warn.is_some() {
            dec_warns += 1;
        }
        ok.then_some((b, Encoding::Native))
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
    if let Some(m) = dec_warn {
        for _ in 0..dec_warns {
            cx.warning(m)?;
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
    let ans = if has_na { NA_INTEGER } else { val as i32 };
    cx.build_scalar(out, Lgl(ans))
}

// R: summary.c:do_pmin
// Matches GNU R's:
//   if ((narm && ISNAN(ra[i])) ||
//       (!ISNAN(ra[i]) && !ISNAN(tmp) && (is_max ? tmp > ra[i] : tmp < ra[i])) ||
//       (!narm && ISNAN(tmp)))
//       ra[i] = tmp;
// Note that when both `a` and `b` are NaN/NA_real_, GNU R overwrites `a` with
// `b` for BOTH `na.rm = TRUE` and `na.rm = FALSE` (e.g.
// `pmin(c(1, NA_real_), NaN, na.rm = TRUE)` yields `c(1, NaN)` while
// `pmin(c(1, NaN), NA_real_, na.rm = TRUE)` yields `c(1, NA_real_)`).
// For equal finite values such as `-0.0` and `+0.0`, strict `>` / `<` is false
// so `a`'s sign bit is preserved verbatim.
#[inline(always)]
fn pminmax_f64<const IS_MAX: bool, const NARM: bool>(a: f64, b: f64) -> f64 {
    let m = if IS_MAX {
        if b > a { b } else { a }
    } else if b < a {
        b
    } else {
        a
    };
    if NARM {
        if a.is_nan() { b } else { m }
    } else if b.is_nan() {
        b
    } else {
        m
    }
}

#[inline(always)]
fn pminmax_f64_non_nan_r<const IS_MAX: bool, const NARM: bool>(a: f64, s: f64) -> f64 {
    let m = if IS_MAX {
        if s > a { s } else { a }
    } else if s < a {
        s
    } else {
        a
    };
    if NARM { if a.is_nan() { s } else { m } } else { m }
}

#[inline(always)]
fn pminmax_f64_non_nan_l<const IS_MAX: bool, const NARM: bool>(s: f64, b: f64) -> f64 {
    let m = if IS_MAX {
        if b > s { b } else { s }
    } else if b < s {
        b
    } else {
        s
    };
    if NARM {
        m
    } else if b.is_nan() {
        b
    } else {
        m
    }
}

#[inline(always)]
fn pminmax_i32<const IS_MAX: bool, const NARM: bool>(a: i32, b: i32) -> i32 {
    match (IS_MAX, NARM) {
        (true, true) => a.max(b),
        (false, false) => a.min(b),
        (true, false) => {
            if a == NA_INTEGER || b == NA_INTEGER {
                NA_INTEGER
            } else {
                a.max(b)
            }
        }
        (false, true) => {
            if a == NA_INTEGER {
                b
            } else if b == NA_INTEGER {
                a
            } else {
                a.min(b)
            }
        }
    }
}

#[inline(always)]
fn pminmax_i32_non_na_s<const IS_MAX: bool, const NARM: bool>(a: i32, s: i32) -> i32 {
    match (IS_MAX, NARM) {
        (true, true) => a.max(s),
        (false, false) => a.min(s),
        (true, false) => {
            if a == NA_INTEGER {
                NA_INTEGER
            } else {
                a.max(s)
            }
        }
        (false, true) => {
            if a == NA_INTEGER {
                s
            } else {
                a.min(s)
            }
        }
    }
}

fn fill_recycled_nonempty<T: Copy>(dst: &mut [T], src: &[T]) {
    let n = dst.len();
    let slen = src.len();
    debug_assert!(!src.is_empty(), "fill_recycled_nonempty called with empty source");
    if n == 0 || slen == 0 {
        return;
    }
    if slen == 1 {
        dst.fill(src[0]);
    } else if slen >= n {
        dst.copy_from_slice(&src[..n]);
    } else {
        dst[..slen].copy_from_slice(src);
        let mut filled = slen;
        while filled < n {
            let take = (n - filled).min(filled);
            dst.copy_within(..take, filled);
            filled += take;
        }
    }
}

#[inline]
fn compact_intseq_no_na(len: usize, first: f64, inc: f64) -> bool {
    if len == 0 {
        return true;
    }
    let min_valid = (NA_INTEGER as i64) + 1;
    let max_valid = i32::MAX as i64;
    if !first.is_finite() || !inc.is_finite() || first.fract() != 0.0 || inc.fract() != 0.0 {
        return false;
    }
    let n1 = first as i64;
    let step = inc as i64;
    let Some(span) = step.checked_mul((len - 1) as i64) else {
        return false;
    };
    let Some(n2) = n1.checked_add(span) else {
        return false;
    };
    (min_valid..=max_valid).contains(&n1) && (min_valid..=max_valid).contains(&n2)
}

fn pmin_real_fold<const IS_MAX: bool, const NARM: bool>(dst: &mut [f64], rhs: &[f64]) {
    let rlen = rhs.len();
    if rlen == dst.len() {
        for (d, &b) in dst.iter_mut().zip(rhs) {
            *d = pminmax_f64::<IS_MAX, NARM>(*d, b);
        }
    } else if rlen == 1 {
        let s = rhs[0];
        if s.is_nan() {
            if NARM {
                for d in dst.iter_mut() {
                    if d.is_nan() {
                        *d = s;
                    }
                }
            } else {
                dst.fill(s);
            }
        } else {
            for d in dst.iter_mut() {
                *d = pminmax_f64_non_nan_r::<IS_MAX, NARM>(*d, s);
            }
        }
    } else {
        for chunk in dst.chunks_mut(rlen) {
            for (d, &b) in chunk.iter_mut().zip(rhs) {
                *d = pminmax_f64::<IS_MAX, NARM>(*d, b);
            }
        }
    }
}

fn pmin_real_exec<'g, const IS_MAX: bool, const NARM: bool>(
    cx: &'g Cx,
    parts: &[Ref<'g>],
    len: usize,
) -> Result<robigo_rtcore::FreshVec<'g, f64>, robigo_rtcore::NeedGc> {
    if parts.len() == 2 {
        let (p0, p1) = (parts[0], parts[1]);
        if p0.is_compact_seq() && !p0.own_is_expanded() && p1.len() == Some(1) {
            let (clen, first, inc) = p0.compact_info();
            if clen == len {
                let s = p1.as_vector::<f64>().unwrap().as_slice().unwrap()[0];
                let seq_finite = first.is_finite() && inc.is_finite();
                return if s.is_nan() {
                    if NARM {
                        if seq_finite {
                            cx.alloc_with::<f64>(len, |i| first + inc * (i as f64))
                        } else {
                            cx.alloc_with::<f64>(len, |i| {
                                let a = first + inc * (i as f64);
                                if a.is_nan() { s } else { a }
                            })
                        }
                    } else {
                        cx.alloc_with::<f64>(len, |_| s)
                    }
                } else {
                    cx.alloc_with::<f64>(len, |i| pminmax_f64_non_nan_r::<IS_MAX, NARM>(first + inc * (i as f64), s))
                };
            }
        } else if p1.is_compact_seq() && !p1.own_is_expanded() && p0.len() == Some(1) {
            let (clen, first, inc) = p1.compact_info();
            if clen == len {
                let s = p0.as_vector::<f64>().unwrap().as_slice().unwrap()[0];
                let seq_finite = first.is_finite() && inc.is_finite();
                return if s.is_nan() {
                    if NARM {
                        cx.alloc_with::<f64>(len, |i| first + inc * (i as f64))
                    } else if seq_finite {
                        cx.alloc_with::<f64>(len, |_| s)
                    } else {
                        cx.alloc_with::<f64>(len, |i| {
                            let b = first + inc * (i as f64);
                            if b.is_nan() { b } else { s }
                        })
                    }
                } else {
                    cx.alloc_with::<f64>(len, |i| pminmax_f64_non_nan_l::<IS_MAX, NARM>(s, first + inc * (i as f64)))
                };
            }
        }
    }
    let s0 = parts[0].as_vector::<f64>().unwrap().as_slice().unwrap();
    let s1 = parts[1].as_vector::<f64>().unwrap().as_slice().unwrap();
    let mut out = if s0.len() == len && s1.len() == len {
        let (xs, ys) = (&s0[..len], &s1[..len]);
        cx.alloc_with::<f64>(len, |i| pminmax_f64::<IS_MAX, NARM>(xs[i], ys[i]))?
    } else if s0.len() == len && s1.len() == 1 {
        let xs = &s0[..len];
        let s = s1[0];
        if s.is_nan() {
            if NARM {
                cx.alloc_with::<f64>(len, |i| {
                    let a = xs[i];
                    if a.is_nan() { s } else { a }
                })?
            } else {
                cx.alloc_with::<f64>(len, |_| s)?
            }
        } else {
            cx.alloc_with::<f64>(len, |i| pminmax_f64_non_nan_r::<IS_MAX, NARM>(xs[i], s))?
        }
    } else if s0.len() == 1 && s1.len() == len {
        let ys = &s1[..len];
        let s = s0[0];
        if s.is_nan() {
            if NARM {
                cx.alloc_copy(ys)?
            } else {
                cx.alloc_with::<f64>(len, |i| {
                    let b = ys[i];
                    if b.is_nan() { b } else { s }
                })?
            }
        } else {
            cx.alloc_with::<f64>(len, |i| pminmax_f64_non_nan_l::<IS_MAX, NARM>(s, ys[i]))?
        }
    } else {
        let mut v = cx.alloc_vector::<f64>(len)?;
        fill_recycled_nonempty(v.as_mut_slice(), s0);
        pmin_real_fold::<IS_MAX, NARM>(v.as_mut_slice(), s1);
        v
    };
    for p in &parts[2..] {
        let r = p.as_vector::<f64>().unwrap().as_slice().unwrap();
        pmin_real_fold::<IS_MAX, NARM>(out.as_mut_slice(), r);
    }
    Ok(out)
}

fn pmin_int_fold<const IS_MAX: bool, const NARM: bool>(dst: &mut [i32], rhs: &[i32]) {
    let rlen = rhs.len();
    if rlen == dst.len() {
        for (d, &b) in dst.iter_mut().zip(rhs) {
            *d = pminmax_i32::<IS_MAX, NARM>(*d, b);
        }
    } else if rlen == 1 {
        let s = rhs[0];
        if s == NA_INTEGER {
            if !NARM {
                dst.fill(NA_INTEGER);
            }
        } else {
            for d in dst.iter_mut() {
                *d = pminmax_i32_non_na_s::<IS_MAX, NARM>(*d, s);
            }
        }
    } else {
        for chunk in dst.chunks_mut(rlen) {
            for (d, &b) in chunk.iter_mut().zip(rhs) {
                *d = pminmax_i32::<IS_MAX, NARM>(*d, b);
            }
        }
    }
}

fn pmin_int_exec<'g, const IS_MAX: bool, const NARM: bool>(
    cx: &'g Cx,
    parts: &[Ref<'g>],
    len: usize,
) -> Result<robigo_rtcore::FreshVec<'g, i32>, robigo_rtcore::NeedGc> {
    if parts.len() == 2 {
        let (p0, p1) = (parts[0], parts[1]);
        let compact_scalar = if p0.is_compact_seq() && !p0.own_is_expanded() && p1.len() == Some(1) {
            Some((p0.compact_info(), p1.as_ints().unwrap()[0]))
        } else if p1.is_compact_seq() && !p1.own_is_expanded() && p0.len() == Some(1) {
            Some((p1.compact_info(), p0.as_ints().unwrap()[0]))
        } else {
            None
        };
        if let Some(((clen, first, inc), s)) = compact_scalar
            && clen == len
        {
            let n1 = first as i32;
            let step = inc as i32;
            return if s == NA_INTEGER {
                if NARM {
                    cx.alloc_with::<i32>(len, |i| n1.wrapping_add(step.wrapping_mul(i as i32)))
                } else {
                    cx.alloc_with::<i32>(len, |_| NA_INTEGER)
                }
            } else if compact_intseq_no_na(clen, first, inc) {
                cx.alloc_with::<i32>(len, |i| {
                    let a = n1.wrapping_add(step.wrapping_mul(i as i32));
                    if IS_MAX { a.max(s) } else { a.min(s) }
                })
            } else {
                cx.alloc_with::<i32>(len, |i| {
                    let a = n1.wrapping_add(step.wrapping_mul(i as i32));
                    pminmax_i32_non_na_s::<IS_MAX, NARM>(a, s)
                })
            };
        }
    }
    let s0 = parts[0].as_ints().unwrap();
    let s1 = parts[1].as_ints().unwrap();
    let mut out = if s0.len() == len && s1.len() == len {
        let (xs, ys) = (&s0[..len], &s1[..len]);
        cx.alloc_with::<i32>(len, |i| pminmax_i32::<IS_MAX, NARM>(xs[i], ys[i]))?
    } else if (s0.len() == len && s1.len() == 1) || (s0.len() == 1 && s1.len() == len) {
        let (xs, s) = if s0.len() == len { (&s0[..len], s1[0]) } else { (&s1[..len], s0[0]) };
        if s == NA_INTEGER {
            if NARM { cx.alloc_copy(xs)? } else { cx.alloc_with::<i32>(len, |_| NA_INTEGER)? }
        } else {
            cx.alloc_with::<i32>(len, |i| pminmax_i32_non_na_s::<IS_MAX, NARM>(xs[i], s))?
        }
    } else {
        let mut v = cx.alloc_vector::<i32>(len)?;
        fill_recycled_nonempty(v.as_mut_slice(), s0);
        pmin_int_fold::<IS_MAX, NARM>(v.as_mut_slice(), s1);
        v
    };
    for p in &parts[2..] {
        let r = p.as_ints().unwrap();
        pmin_int_fold::<IS_MAX, NARM>(out.as_mut_slice(), r);
    }
    Ok(out)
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
            if arg.bind(cx).needs_rooted_altrep() {
                return Err(not_yet(cx, Some(call), "pmin/pmax of a package ALTREP vector"));
            }
            if arg.bind(cx).sexptype() == anstype {
                parts.push(arg);
            } else {
                let c = s.capture(cx, |cx, o| coerce_vector_with(cx, arg, anstype, false, o))?;
                parts.push(c);
            }
        }
        let skip_mat_idx = if parts.len() == 2 && matches!(anstype, INTSXP | REALSXP) {
            let (p0, p1) = (parts[0].bind(cx), parts[1].bind(cx));
            if p0.is_compact_seq() && !p0.own_is_expanded() && p0.len() == Some(len) && p1.len() == Some(1) {
                Some(0usize)
            } else if p1.is_compact_seq() && !p1.own_is_expanded() && p1.len() == Some(len) && p0.len() == Some(1) {
                Some(1usize)
            } else {
                None
            }
        } else {
            None
        };
        for (idx, &p) in parts.iter().enumerate() {
            if skip_mat_idx != Some(idx) {
                cx.materialize(p)?;
            }
        }
        cx.build_with(out, |cx| {
            let parts: Vec<Ref<'_>> = parts.iter().map(|r| r.bind(cx)).collect();
            if anstype == STRSXP {
                let coll = crate::text::Scollator::new(cx);
                let na = cx.na_string();
                let first = parts[0].as_vector::<Char<'_>>().unwrap();
                let flen = first.len();
                let mut v = cx.alloc_vector::<Char<'_>>(len)?;
                if flen == 1 {
                    let c = first.get(0);
                    for i in 0..len {
                        v.set(i, c);
                    }
                } else {
                    let mut sidx = 0usize;
                    for i in 0..len {
                        v.set(i, first.get(sidx));
                        sidx += 1;
                        if sidx == flen {
                            sidx = 0;
                        }
                    }
                }
                let want = if is_max { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less };
                for p in &parts[1..] {
                    let r = p.as_vector::<Char<'_>>().unwrap();
                    let rlen = r.len();
                    let mut sidx = 0usize;
                    for i in 0..len {
                        let tmp = r.get(sidx);
                        sidx += 1;
                        if sidx == rlen {
                            sidx = 0;
                        }
                        let t2 = v.get(i);
                        let better = t2 != na && tmp != na && tmp != t2 && {
                            match coll.cmp(crate::coerce::text(tmp), crate::coerce::text(t2)) {
                                Ok(o) => o == want,
                                Err(e) => return Ok(Built::fail(e.diag(Some(call)))),
                            }
                        };
                        if (narm && t2 == na) || better || (!narm && tmp == na) {
                            v.set(i, tmp);
                        }
                    }
                }
                Ok(Built::done(v.finish()))
            } else if anstype == INTSXP {
                let v = match (is_max, narm) {
                    (true, true) => pmin_int_exec::<true, true>(cx, &parts, len)?,
                    (true, false) => pmin_int_exec::<true, false>(cx, &parts, len)?,
                    (false, true) => pmin_int_exec::<false, true>(cx, &parts, len)?,
                    (false, false) => pmin_int_exec::<false, false>(cx, &parts, len)?,
                };
                Ok(Built::done(v.finish()))
            } else {
                let v = match (is_max, narm) {
                    (true, true) => pmin_real_exec::<true, true>(cx, &parts, len)?,
                    (true, false) => pmin_real_exec::<true, false>(cx, &parts, len)?,
                    (false, true) => pmin_real_exec::<false, true>(cx, &parts, len)?,
                    (false, false) => pmin_real_exec::<false, false>(cx, &parts, len)?,
                };
                Ok(Built::done(v.finish()))
            }
        })
    })
}

// R: summary.c:do_which
pub fn do_which(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("which", true).check_arity(cx, call, args)?;
    let v = args.get(cx, 0);
    let View::Lgl(l) = v.view() else {
        return Err(cx.error("argument to 'which' is not logical"));
    };
    if v.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "which() of a package ALTREP vector"));
    }
    let count = l.as_slice().unwrap().iter().filter(|x| x.0 == 1).count();
    let x = args.root(0);
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<i32>(count)?;
        let src = x.bind(cx).as_vector::<Lgl>().unwrap().as_slice().unwrap();
        let out_slice = ans.as_mut_slice();
        let mut k = 0usize;
        for (i, v) in src.iter().enumerate() {
            if v.0 == 1 {
                out_slice[k] = i as i32 + 1;
                k += 1;
            }
        }
        if let Some(nm) = crate::attrib::names(x.bind(cx)).and_then(|n| n.as_vector::<Char<'_>>()) {
            let mut n = cx.alloc_vector::<Char<'_>>(count)?;
            for (k, &p) in ans.as_slice().iter().enumerate() {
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
        if x.needs_rooted_altrep() {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn gnur_pminmax_f64(is_max: bool, narm: bool, mut a: f64, b: f64) -> f64 {
        // Direct transcription of GNU R 4.6.2 `src/main/summary.c:do_pmin`.
        let better = if is_max { b > a } else { b < a };
        if (narm && a.is_nan()) || (!a.is_nan() && !b.is_nan() && better) || (!narm && b.is_nan()) {
            a = b;
        }
        a
    }

    #[test]
    fn pminmax_f64_matches_gnur_for_na_nan_and_signed_zero() {
        let vals = [NA_REAL, f64::NAN, -0.0, 0.0, -1.0, 1.0, f64::NEG_INFINITY, f64::INFINITY];
        for &a in &vals {
            for &b in &vals {
                assert_eq!(pminmax_f64::<false, false>(a, b).to_bits(), gnur_pminmax_f64(false, false, a, b).to_bits());
                assert_eq!(pminmax_f64::<false, true>(a, b).to_bits(), gnur_pminmax_f64(false, true, a, b).to_bits());
                assert_eq!(pminmax_f64::<true, false>(a, b).to_bits(), gnur_pminmax_f64(true, false, a, b).to_bits());
                assert_eq!(pminmax_f64::<true, true>(a, b).to_bits(), gnur_pminmax_f64(true, true, a, b).to_bits());
                if !b.is_nan() {
                    assert_eq!(
                        pminmax_f64_non_nan_r::<false, false>(a, b).to_bits(),
                        gnur_pminmax_f64(false, false, a, b).to_bits()
                    );
                    assert_eq!(
                        pminmax_f64_non_nan_r::<false, true>(a, b).to_bits(),
                        gnur_pminmax_f64(false, true, a, b).to_bits()
                    );
                    assert_eq!(
                        pminmax_f64_non_nan_r::<true, false>(a, b).to_bits(),
                        gnur_pminmax_f64(true, false, a, b).to_bits()
                    );
                    assert_eq!(
                        pminmax_f64_non_nan_r::<true, true>(a, b).to_bits(),
                        gnur_pminmax_f64(true, true, a, b).to_bits()
                    );
                }
                if !a.is_nan() {
                    assert_eq!(
                        pminmax_f64_non_nan_l::<false, false>(a, b).to_bits(),
                        gnur_pminmax_f64(false, false, a, b).to_bits()
                    );
                    assert_eq!(
                        pminmax_f64_non_nan_l::<false, true>(a, b).to_bits(),
                        gnur_pminmax_f64(false, true, a, b).to_bits()
                    );
                    assert_eq!(
                        pminmax_f64_non_nan_l::<true, false>(a, b).to_bits(),
                        gnur_pminmax_f64(true, false, a, b).to_bits()
                    );
                    assert_eq!(
                        pminmax_f64_non_nan_l::<true, true>(a, b).to_bits(),
                        gnur_pminmax_f64(true, true, a, b).to_bits()
                    );
                }
            }
        }
        // Explicit check of GNU R's `NA_real_` vs `NaN` overwrite under `na.rm = TRUE`.
        assert_eq!(pminmax_f64::<false, true>(NA_REAL, f64::NAN).to_bits(), f64::NAN.to_bits());
        assert_eq!(pminmax_f64::<true, true>(NA_REAL, f64::NAN).to_bits(), f64::NAN.to_bits());
        assert_eq!(pminmax_f64::<false, true>(f64::NAN, NA_REAL).to_bits(), NA_REAL.to_bits());
        assert_eq!(pminmax_f64::<true, true>(f64::NAN, NA_REAL).to_bits(), NA_REAL.to_bits());
    }

    #[test]
    fn compact_intseq_no_na_boundary_checks() {
        assert!(compact_intseq_no_na(0, NA_INTEGER as f64, 1.0));
        assert!(compact_intseq_no_na(10_000_000, 1.0, 1.0));
        assert!(compact_intseq_no_na(3, (NA_INTEGER + 1) as f64, 1.0));
        assert!(compact_intseq_no_na(3, i32::MAX as f64, -1.0));
        // Hits NA_INTEGER at start or end, or wraps past i32::MAX.
        assert!(!compact_intseq_no_na(2, NA_INTEGER as f64, 1.0));
        assert!(!compact_intseq_no_na(2, (NA_INTEGER + 1) as f64, -1.0));
        assert!(!compact_intseq_no_na(2, i32::MAX as f64, 1.0));
        assert!(!compact_intseq_no_na(2, f64::NAN, 1.0));
        // When NA_INTEGER is present, `pminmax_i32_non_na_s` preserves NA semantics.
        assert_eq!(pminmax_i32_non_na_s::<true, false>(NA_INTEGER, 5), NA_INTEGER);
        assert_eq!(pminmax_i32_non_na_s::<true, true>(NA_INTEGER, 5), 5);
        assert_eq!(pminmax_i32_non_na_s::<false, false>(NA_INTEGER, 5), NA_INTEGER);
        assert_eq!(pminmax_i32_non_na_s::<false, true>(NA_INTEGER, 5), 5);
    }

    #[test]
    fn fill_recycled_nonempty_handles_all_ratios() {
        let mut dst = [0i32; 7];
        fill_recycled_nonempty(&mut dst, &[1, 2, 3]);
        assert_eq!(dst, [1, 2, 3, 1, 2, 3, 1]);
        fill_recycled_nonempty(&mut dst, &[9]);
        assert_eq!(dst, [9; 7]);
        fill_recycled_nonempty(&mut dst, &[10, 11, 12, 13, 14, 15, 16, 17]);
        assert_eq!(dst, [10, 11, 12, 13, 14, 15, 16]);
        let mut empty: [i32; 0] = [];
        fill_recycled_nonempty(&mut empty, &[1, 2]);
    }
}
