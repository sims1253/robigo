//! sort.c: `.Internal(sort, psort, qsort, order, rank, is.unsorted,
//! sorted_fpass)` and the `xtfrm` primitive; radixsort.c's
//! `.Internal(radixsort())` ([`radix`]); altclasses.c's `wrap_meta`.
//!
//! Where comparisons are observable, use GNU R's algorithms: Shell sort with
//! Sedgewick's increments (`sort2_body`, `sort2_with_index`,
//! `orderVector`), `Psort`'s quickselect and Singleton's quicksort
//! (qsort-body.c). Where the comparison is a total order (an index breaks
//! every tie) any correct sort gives the same result, but `.Internal(sort())`
//! and `psort` move values that compare equal (`-0` and `0`, strings that
//! collate equal), and a comparison that calls R (`.gt`, `rank` of an
//! object) is observable call by call: only the same algorithm agrees.
use crate::text::{CollateError, Scollator};
use crate::util::{as_logical, not_yet};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Lgl, Out, RError, RResult, Rcomplex, Ref, Root, View};
use std::borrow::Cow;

pub mod radix;

const NA_INTEGER: i32 = i32::MIN;

// R: sort.c:icmp
fn icmp(x: i32, y: i32, nalast: bool) -> i32 {
    if x == NA_INTEGER && y == NA_INTEGER {
        return 0;
    }
    if x == NA_INTEGER {
        return if nalast { 1 } else { -1 };
    }
    if y == NA_INTEGER {
        return if nalast { -1 } else { 1 };
    }
    (x > y) as i32 - (x < y) as i32
}

/// `rcmp`: every NaN (NA too) equal, after (`nalast`) or before the
/// numbers.
// R: sort.c:rcmp
fn rcmp(x: f64, y: f64, nalast: bool) -> i32 {
    let (nax, nay) = (x.is_nan(), y.is_nan());
    if nax && nay {
        return 0;
    }
    if nax {
        return if nalast { 1 } else { -1 };
    }
    if nay {
        return if nalast { -1 } else { 1 };
    }
    (x > y) as i32 - (x < y) as i32
}

/// `ccmp`: the real parts (two NaN ones are equal, whatever follows), then
/// the imaginary ones.
// R: sort.c:ccmp
fn ccmp(x: Rcomplex, y: Rcomplex, nalast: bool) -> i32 {
    if x.r.is_nan() && y.r.is_nan() {
        return 0;
    }
    match rcmp(x.r, y.r, nalast) {
        0 => rcmp(x.i, y.i, nalast),
        c => c,
    }
}

// R: sort.c:scmp
fn scmp(x: Char<'_>, y: Char<'_>, nalast: bool, na: Char<'_>, coll: &Scollator<'_>) -> Result<i32, CollateError> {
    if x == na && y == na {
        return Ok(0);
    }
    if x == na {
        return Ok(if nalast { 1 } else { -1 });
    }
    if y == na {
        return Ok(if nalast { -1 } else { 1 });
    }
    if x == y {
        return Ok(0);
    }
    collate(x, y, coll)
}

/// `ssort(x, n)` of native strings given as bytes (platform.c's
/// `list.files` sorts its result so): Shell sort with `scmp` (the same
/// string is equal, else `Scollate`), which is not stable, so the
/// algorithm is GNU R's. On `Err` (collation failed), `x` is left
/// partially permuted with one element emptied: the caller discards it.
// R: sort.c:ssort, sort_body
pub fn ssort_native(x: &mut [Vec<u8>], coll: &Scollator<'_>) -> Result<(), CollateError> {
    let cmp = |a: &[u8], b: &[u8]| -> Result<i32, CollateError> {
        if a == b {
            return Ok(0);
        }
        let e = robigo_text::Enc::Native;
        Ok(coll.cmp(robigo_text::Str::new(a, e), robigo_text::Str::new(b, e))? as i32)
    };
    let n = x.len();
    let mut h = 1;
    while h <= n / 9 {
        h = 3 * h + 1;
    }
    while h > 0 {
        for i in h..n {
            let v = std::mem::take(&mut x[i]);
            let mut j = i;
            while j >= h && cmp(&x[j - h], &v)? > 0 {
                x[j] = std::mem::take(&mut x[j - h]);
                j -= h;
            }
            x[j] = v;
        }
        h /= 3;
    }
    Ok(())
}

fn collate(x: Char<'_>, y: Char<'_>, coll: &Scollator<'_>) -> Result<i32, CollateError> {
    Ok(coll.cmp(crate::coerce::text(x), crate::coerce::text(y))? as i32)
}

enum Key<'g> {
    Int(Cow<'g, [i32]>),
    Real(&'g [f64]),
    Cplx(&'g [Rcomplex]),
    Str(&'g [Char<'g>]),
    Other(&'static str),
}

impl<'g> Key<'g> {
    fn of(x: Ref<'g>) -> Key<'g> {
        match x.view() {
            View::Lgl(v) => Key::Int(Cow::Owned(v.as_slice().unwrap_or(&[]).iter().map(|l| l.0).collect())),
            View::Int(v) => Key::Int(Cow::Borrowed(v.as_slice().unwrap_or(&[]))),
            View::Real(v) => Key::Real(v.as_slice().unwrap_or(&[])),
            View::Cplx(v) => Key::Cplx(v.as_slice().unwrap_or(&[])),
            View::Str(v) => Key::Str(v.as_slice().unwrap_or(&[])),
            _ => Key::Other(crate::util::type_to_char(x)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn cmp(
        &self,
        i: usize,
        j: usize,
        nalast: bool,
        na: Char<'_>,
        coll: &Scollator<'_>,
        func: &'static str,
    ) -> Result<i32, CmpErr> {
        Ok(match self {
            Key::Int(x) => icmp(x[i], x[j], nalast),
            Key::Real(x) => rcmp(x[i], x[j], nalast),
            Key::Cplx(x) => ccmp(x[i], x[j], nalast),
            Key::Str(x) => scmp(x[i], x[j], nalast, na, coll)?,
            Key::Other(t) => return Err(CmpErr::Type(t, func)),
        })
    }
}

pub(crate) enum CmpErr {
    Collate(CollateError),
    Type(&'static str, &'static str),
}

impl From<CollateError> for CmpErr {
    fn from(e: CollateError) -> CmpErr {
        CmpErr::Collate(e)
    }
}

impl CmpErr {
    pub(crate) fn raise(self, cx: &mut Cx, call: Root<'_>) -> RError {
        match self {
            CmpErr::Collate(e) => e.raise(cx, Some(call)),
            CmpErr::Type(t, f) => unimplemented_type(cx, t, f),
        }
    }
}

/// `UNIMPLEMENTED_TYPE(func, x)`: `error()`'s message, newline and all.
// R: util.c:UNIMPLEMENTED_TYPEt
fn unimplemented_type(cx: &mut Cx, t: &str, func: &str) -> RError {
    cx.error(&format!("unimplemented type '{t}' in '{func}'\n"))
}

/// `isUnsorted(x, strictly)` of an atomic vector without NAs (the R code
/// removes them): GNU R's loops over one region, its `INT_MIN` and `-Inf`
/// barrier values included.
// R: sort.c:isUnsorted
fn is_unsorted(x: Ref<'_>, strictly: bool, na: Char<'_>, coll: &Scollator<'_>) -> Result<bool, CmpErr> {
    let n = crate::coerce::xlength(x);
    if n < 2 {
        return Ok(false);
    }
    Ok(match x.view() {
        View::Lgl(_) | View::Int(_) => {
            let Key::Int(v) = Key::of(x) else { unreachable!() };
            if strictly {
                // (GNU R's barrier INT_MIN >= x[0]: only an NA first)
                v[0] == NA_INTEGER || v.windows(2).any(|w| w[0] >= w[1])
            } else {
                v.windows(2).any(|w| w[0] > w[1])
            }
        }
        View::Real(v) => {
            let v = v.as_slice().unwrap_or(&[]);
            // the barrier (-Inf) is checked after the first region only
            if strictly {
                v.windows(2).any(|w| w[0] >= w[1])
            } else {
                f64::NEG_INFINITY > v[0] || v.windows(2).any(|w| w[0] > w[1])
            }
        }
        View::Cplx(v) => {
            let v = v.as_slice().unwrap_or(&[]);
            let c = if strictly { 0 } else { 1 };
            v.windows(2).any(|w| ccmp(w[0], w[1], true) >= c)
        }
        View::Str(v) => {
            let v = v.as_slice().unwrap_or(&[]);
            let c = if strictly { 0 } else { 1 };
            for w in v.windows(2) {
                if scmp(w[0], w[1], true, na, coll)? >= c {
                    return Ok(true);
                }
            }
            false
        }
        View::Raw(v) => {
            let v = v.as_slice().unwrap_or(&[]);
            if strictly { v.windows(2).any(|w| w[0] >= w[1]) } else { v.windows(2).any(|w| w[0] > w[1]) }
        }
        _ => return Err(CmpErr::Type(crate::util::type_to_char(x), "isUnsorted")),
    })
}

// R: sort.c:do_isunsorted
pub fn do_isunsorted(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.len() == 2 {
        // an old call's .Internal(is.unsorted(x, strictly)): na.rm = FALSE
        // inserted (untagged) before the dispatch, so that methods see the
        // closure's signature
        return cx.scope(|cx, s| {
            let f = cx.logical_value(0);
            let vals = [args.get(cx, 0), f, args.get(cx, 1)];
            let names = [args.name(cx, 0), None, args.name(cx, 1)];
            let named = names.iter().any(Option::is_some);
            let args3 = s.args(cx, &vals, named.then_some(&names[..]));
            isunsorted3(cx, call, args3, env, out)
        });
    }
    isunsorted3(cx, call, args, env, out)
}

fn isunsorted3(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("is.unsorted", true).check_arity(cx, call, args)?;
    let robigo_rtcore::Dispatched::Default(out) =
        crate::coerce::dispatch_or_eval(cx, &IS_UNSORTED, call, args, env, out)?
    else {
        return Ok(());
    };
    let x = args.root(0);
    let strictly_arg = args.root(2);
    let strictly = as_logical(cx, strictly_arg.bind(cx));
    if strictly == NA_INTEGER {
        return Err(cx.error("invalid 'strictly' argument"));
    }
    let xv = x.bind(cx);
    if crate::util::is_vector_atomic(xv) {
        if xv.needs_rooted_altrep() {
            return is_unsorted_package_altrep(cx, call, x, strictly != 0, out);
        }
        let n = crate::coerce::xlength(xv);
        if n < 2 {
            return cx.build_scalar(out, Lgl(0));
        }
        // R: sort.c:do_isunsorted — O(1) metadata check for compact sequences
        // and wrap_meta sorted vectors (INTSXP / REALSXP).
        if matches!(xv.sexptype(), INTSXP | REALSXP)
            && let Some(sorted) = xv.known_sorted()
        {
            if xv.is_compact_seq() {
                let (_, n1, inc) = xv.compact_info();
                if inc > 0.0 {
                    // CompactIntseq with inc == 1 is always strictly increasing;
                    // CompactRealseq is strictly increasing while values < 2^53.
                    let last = n1 + inc * (n - 1) as f64;
                    if strictly == 0
                        || xv.sexptype() == INTSXP
                        || (n1.abs() < 9_007_199_254_740_992.0 && last.abs() < 9_007_199_254_740_992.0)
                    {
                        return cx.build_scalar(out, Lgl(0));
                    }
                } else if inc < 0.0 {
                    let last = n1 + inc * (n - 1) as f64;
                    let all_eq = n1 == last;
                    return cx.build_scalar(out, Lgl((!all_eq || strictly != 0) as i32));
                }
            } else if strictly == 0 {
                match sorted {
                    robigo_rtcore::altrep::KNOWN_UNSORTED => return cx.build_scalar(out, Lgl(1)),
                    robigo_rtcore::altrep::SORTED_INCR | robigo_rtcore::altrep::SORTED_INCR_NA_1ST => {
                        return cx.build_scalar(out, Lgl(0));
                    }
                    robigo_rtcore::altrep::SORTED_DECR | robigo_rtcore::altrep::SORTED_DECR_NA_1ST => {
                        let all_eq = match xv.view() {
                            View::Int(v) => v.get(0) == v.get(n - 1),
                            View::Real(v) => v.get(0) == v.get(n - 1),
                            _ => false,
                        };
                        return cx.build_scalar(out, Lgl((!all_eq) as i32));
                    }
                    _ => {}
                }
            }
        }
        let r = is_unsorted(xv, strictly != 0, cx.na_string(), &crate::text::Scollator::new(cx));
        return match r {
            Ok(b) => cx.build_scalar(out, Lgl(b as i32)),
            Err(e) => Err(e.raise(cx, call)),
        };
    }
    if xv.is_object() {
        // .gtn(x, strictly)
        return cx.scope(|cx, s| {
            let f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b".gtn")?.into())))?;
            let c = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang3(f.bind(cx), x.bind(cx), strictly_arg.bind(cx))))?;
            cx.eval(c, env, out)
        });
    }
    cx.build_scalar(out, Lgl::NA)
}

/// `do_isunsorted` for a package ALTREP atomic vector: for `INTSXP` and
/// `REALSXP`, consult `Is_sorted` (returning immediately on `KNOWN_UNSORTED`
/// or `SORTED_INCR*`, and checking only endpoints for `SORTED_DECR*`, matching
/// `sort.c:do_isunsorted`); otherwise materialize via `Elt` and check.
// R: sort.c:do_isunsorted
#[cold]
#[inline(never)]
fn is_unsorted_package_altrep(cx: &mut Cx, call: Root<'_>, x: Root<'_>, strictly: bool, out: Out<'_>) -> RResult<()> {
    let t = x.bind(cx).sexptype();
    // R: sort.c:do_isunsorted: consult `Is_sorted` for INTSXP/REALSXP before
    // checking `strictly` or `len < 2`.
    if matches!(t, INTSXP | REALSXP) {
        let sorted = cx.altrep_is_sorted(x)?;
        if !strictly {
            match sorted {
                robigo_rtcore::altrep::KNOWN_UNSORTED => return cx.build_scalar(out, Lgl(1)),
                robigo_rtcore::altrep::SORTED_INCR | robigo_rtcore::altrep::SORTED_INCR_NA_1ST => {
                    return cx.build_scalar(out, Lgl(0));
                }
                robigo_rtcore::altrep::SORTED_DECR | robigo_rtcore::altrep::SORTED_DECR_NA_1ST => {
                    let len = cx.altrep_length(x)?;
                    if len < 2 {
                        return cx.build_scalar(out, Lgl(0));
                    }
                    let all_eq = if t == INTSXP {
                        let first = cx.altinteger_elt(x, 0)?;
                        let last = cx.altinteger_elt(x, len - 1)?;
                        first == last
                    } else {
                        let first = cx.altreal_elt(x, 0)?;
                        let last = cx.altreal_elt(x, len - 1)?;
                        first == last
                    };
                    return cx.build_scalar(out, Lgl((!all_eq) as i32));
                }
                _ => {}
            }
        }
    }
    let len = cx.altrep_length(x)?;
    if len < 2 {
        return cx.build_scalar(out, Lgl(0));
    }
    cx.scope(|cx, s| {
        let mat = s.capture(cx, |cx, o| cx.altrep_to_std_vec(x, false, o))?;
        let mv = mat.bind(cx);
        match is_unsorted(mv, strictly, cx.na_string(), &crate::text::Scollator::new(cx)) {
            Ok(b) => cx.build_scalar(out, Lgl(b as i32)),
            Err(e) => Err(e.raise(cx, call)),
        }
    })
}

static IS_UNSORTED: robigo_rtcore::Generic = robigo_rtcore::Generic::builtin("is.unsorted");

// R: sort.c:incs
const INCS: &[usize] = &[
    #[cfg(target_pointer_width = "64")]
    274878693377,
    #[cfg(target_pointer_width = "64")]
    68719869953,
    #[cfg(target_pointer_width = "64")]
    17180065793,
    #[cfg(target_pointer_width = "64")]
    4295065601,
    1073790977,
    268460033,
    67121153,
    16783361,
    4197377,
    1050113,
    262913,
    65921,
    16577,
    4193,
    1073,
    281,
    77,
    23,
    8,
    1,
    0,
];

// R: sort.c:sort2_body
fn sort2<T: Copy, E>(x: &mut [T], mut gt: impl FnMut(&T, &T) -> Result<bool, E>) -> Result<(), E> {
    let n = x.len();
    let mut t = 0;
    while INCS[t] > n {
        t += 1;
    }
    while t < INCS.len() - 1 {
        let h = INCS[t];
        for i in h..n {
            let v = x[i];
            let mut j = i;
            while j >= h && gt(&x[j - h], &v)? {
                x[j] = x[j - h];
                j -= h;
            }
            x[j] = v;
        }
        t += 1;
    }
    Ok(())
}

/// `sortVector`'s STRSXP arm for the C API's `Rf_sortVector`: nothing
/// (`None`) for fewer than two strings or, increasing, when
/// `isUnsorted(s, FALSE)` says it is sorted; otherwise `ssort2`'s
/// arrangement as positions into `x`. Scollate's first error ends the
/// sort, as GNU R's `error()` does.
// R: sort.c:sortVector, ssort2
pub fn ssort2_positions(
    x: &[Char<'_>],
    decreasing: bool,
    na: Char<'_>,
    coll: &Scollator<'_>,
) -> Result<Option<Vec<usize>>, CollateError> {
    let n = x.len();
    if n < 2 {
        return Ok(None);
    }
    if !decreasing {
        let mut unsorted = false;
        for w in x.windows(2) {
            if scmp(w[0], w[1], true, na, coll)? >= 1 {
                unsorted = true;
                break;
            }
        }
        if !unsorted {
            return Ok(None);
        }
    }
    let mut p: Vec<usize> = (0..n).collect();
    sort_strings(&mut p, x, decreasing, na, coll)?;
    Ok(Some(p))
}

fn sort_strings(
    p: &mut [usize],
    x: &[Char<'_>],
    decreasing: bool,
    na: Char<'_>,
    coll: &Scollator<'_>,
) -> Result<(), CollateError> {
    if (32..=i32::MAX as usize).contains(&x.len())
        && let Ok(r) = rank_strings(x, na, coll)
        && !r.tied
    {
        r.order(p, !decreasing, decreasing);
        return Ok(());
    }
    // Preserve ssort2's permutation of distinct but equivalent strings
    // and its first error when collation fails.
    sort2(p, |&a, &b| {
        let c = scmp(x[a], x[b], true, na, coll)?;
        Ok(if decreasing { c < 0 } else { c > 0 })
    })
}

/// The data `sortVector` sorts, out of the duplicate: values, or for
/// strings the positions (the algorithm moves positions as it would move
/// the CHARSXPs, so the arrangement is the same).
enum Vals {
    Int(Vec<i32>),
    Real(Vec<f64>),
    Cplx(Vec<Rcomplex>),
    Str(Vec<usize>),
}

// R: sort.c:sortVector, R_isort2, R_rsort2, R_csort2, ssort2
fn sort_vector(x: Ref<'_>, decreasing: bool, na: Char<'_>, coll: &Scollator<'_>) -> Result<Vals, CmpErr> {
    let n = crate::coerce::xlength(x);
    let sort = n >= 2 && (decreasing || is_unsorted(x, false, na, coll)?);
    Ok(match x.view() {
        View::Lgl(_) | View::Int(_) => {
            let Key::Int(v) = Key::of(x) else { unreachable!() };
            let mut v = v.into_owned();
            if sort {
                sort_i32_slice(&mut v, decreasing);
            }
            Vals::Int(v)
        }
        View::Real(v) => {
            let mut v = v.as_slice().unwrap_or(&[]).to_vec();
            if sort {
                sort_f64_slice(&mut v, decreasing);
            }
            Vals::Real(v)
        }
        View::Cplx(v) => {
            let mut v = v.as_slice().unwrap_or(&[]).to_vec();
            if sort {
                sort2(&mut v, |a, b| {
                    Ok::<_, CmpErr>(if decreasing {
                        a.r < b.r || (a.r == b.r && a.i < b.i)
                    } else {
                        a.r > b.r || (a.r == b.r && a.i > b.i)
                    })
                })?;
            }
            Vals::Cplx(v)
        }
        View::Str(v) => {
            let v = v.as_slice().unwrap_or(&[]);
            let mut p: Vec<usize> = (0..n).collect();
            if sort {
                sort_strings(&mut p, v, decreasing, na, coll)?;
            }
            Vals::Str(p)
        }
        _ => return Err(CmpErr::Type(crate::util::type_to_char(x), "sortVector")),
    })
}

/// Fast exact sort of `i32` values (all equal values are bit-identical):
/// O(n) sorted/reversed shortcut, counting sort for narrow ranges,
/// `sort_unstable` for small inputs, 11-bit LSD radix sort otherwise.
fn sort_i32_slice(v: &mut [i32], decreasing: bool) {
    let n = v.len();
    if n < 2 {
        return;
    }
    let (mut asc, mut desc) = (true, true);
    let (mut lo, mut hi) = (v[0], v[0]);
    for w in v.windows(2) {
        let (a, b) = (w[0], w[1]);
        asc &= a <= b;
        desc &= a >= b;
        lo = lo.min(b);
        hi = hi.max(b);
    }
    if (!decreasing && asc) || (decreasing && desc) {
        return;
    }
    if (!decreasing && desc) || (decreasing && asc) {
        v.reverse();
        return;
    }
    let range = (hi as i64 - lo as i64) as u64;
    if n <= u32::MAX as usize && range < 100_000 && range as usize <= n {
        let mut counts = vec![0u32; range as usize + 1];
        for &x in v.iter() {
            counts[(x as i64 - lo as i64) as usize] += 1;
        }
        let mut pos = 0;
        if decreasing {
            for (d, &c) in counts.iter().enumerate().rev() {
                if c > 0 {
                    let val = (lo as i64 + d as i64) as i32;
                    v[pos..pos + c as usize].fill(val);
                    pos += c as usize;
                }
            }
        } else {
            for (d, &c) in counts.iter().enumerate() {
                if c > 0 {
                    let val = (lo as i64 + d as i64) as i32;
                    v[pos..pos + c as usize].fill(val);
                    pos += c as usize;
                }
            }
        }
        return;
    }
    if n <= 256 || n > u32::MAX as usize {
        v.sort_unstable();
        if decreasing {
            v.reverse();
        }
        return;
    }
    // 11-bit LSD radix sort on order-preserving u32 keys (3 passes).
    const W: u32 = 11;
    const B: usize = 1 << W;
    let key = |x: i32| {
        let k = (x as u32) ^ 0x8000_0000;
        if decreasing { !k } else { k }
    };
    let mut hist = vec![0u32; 3 * B];
    for &x in v.iter() {
        let k = key(x);
        hist[(k as usize) & (B - 1)] += 1;
        hist[B + (((k >> W) as usize) & (B - 1))] += 1;
        hist[2 * B + ((k >> (2 * W)) as usize)] += 1;
    }
    let mut tmp = vec![0i32; n];
    let mut in_tmp = false;
    for p in 0..3 {
        let shift = p as u32 * W;
        let h = &mut hist[p * B..(p + 1) * B];
        let first_d = ((key(if in_tmp { tmp[0] } else { v[0] }) >> shift) as usize) & (B - 1);
        if h[first_d] as usize == n {
            continue;
        }
        let mut sum = 0u32;
        for c in h.iter_mut() {
            let t = *c;
            *c = sum;
            sum += t;
        }
        if !in_tmp {
            for &x in v.iter() {
                let d = ((key(x) >> shift) as usize) & (B - 1);
                tmp[h[d] as usize] = x;
                h[d] += 1;
            }
        } else {
            for &x in tmp.iter() {
                let d = ((key(x) >> shift) as usize) & (B - 1);
                v[h[d] as usize] = x;
                h[d] += 1;
            }
        }
        in_tmp = !in_tmp;
    }
    if in_tmp {
        v.copy_from_slice(&tmp);
    }
}

/// Fast exact sort of `f64` values when no NaN or `-0.0` is present
/// (otherwise falls back to GNU R's Shell sort so `-0.0`/`0.0` and NaN
/// placement match bit for bit).
fn sort_f64_slice(v: &mut [f64], decreasing: bool) {
    let n = v.len();
    if n < 2 {
        return;
    }
    const NEG_ZERO: u64 = (-0.0f64).to_bits();
    let has_special = v.iter().any(|&x| x.is_nan() || x.to_bits() == NEG_ZERO);
    if has_special {
        let _ = sort2(v, |a, b| Ok::<_, ()>(if decreasing { a < b } else { a > b }));
        return;
    }
    let (mut asc, mut desc) = (true, true);
    for w in v.windows(2) {
        asc &= w[0] <= w[1];
        desc &= w[0] >= w[1];
        if !(asc || desc) {
            break;
        }
    }
    if (!decreasing && asc) || (decreasing && desc) {
        return;
    }
    if (!decreasing && desc) || (decreasing && asc) {
        v.reverse();
        return;
    }
    if decreasing {
        v.sort_unstable_by(|a, b| b.total_cmp(a));
    } else {
        v.sort_unstable_by(f64::total_cmp);
    }
}

// R: sort.c:do_sort
pub fn do_sort(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("sort", true).check_arity(cx, call, args)?;
    let decreasing = as_logical(cx, args.get(cx, 1));
    if decreasing == NA_INTEGER {
        return Err(cx.error("'decreasing' must be TRUE or FALSE"));
    }
    let decreasing = decreasing != 0;
    let x = args.get(cx, 0);
    if x.sexptype() == NILSXP {
        return cx.build(out, |cx| Ok(cx.nil()));
    }
    if !crate::util::is_vector_atomic(x) {
        return Err(cx.error("only atomic vectors can be sorted"));
    }
    if x.sexptype() == RAWSXP {
        return Err(cx.error("raw vectors cannot be sorted"));
    }
    if x.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "sort() of a package ALTREP vector"));
    }
    let t = x.sexptype();
    match t {
        INTSXP => {
            return cx.build(out, |cx| {
                let xv = args.get(cx, 0).as_vector::<i32>().unwrap();
                let mut v = match xv.dataptr_or_null() {
                    Some(src) => cx.alloc_copy(src)?,
                    None => cx.alloc_with(xv.len(), |i| xv.get(i))?,
                };
                sort_i32_slice(v.as_mut_slice(), decreasing);
                Ok(v.finish().into())
            });
        }
        LGLSXP => {
            return cx.build(out, |cx| {
                let xv = args.get(cx, 0).as_vector::<Lgl>().unwrap();
                let mut buf: Vec<i32> = match xv.dataptr_or_null() {
                    Some(src) => src.iter().map(|l| l.0).collect(),
                    None => (0..xv.len()).map(|i| xv.get(i).0).collect(),
                };
                sort_i32_slice(&mut buf, decreasing);
                let mut v = cx.alloc_vector::<Lgl>(buf.len())?;
                for (d, &i) in v.as_mut_slice().iter_mut().zip(&buf) {
                    *d = Lgl(i);
                }
                Ok(v.finish().into())
            });
        }
        REALSXP => {
            return cx.build(out, |cx| {
                let xv = args.get(cx, 0).as_vector::<f64>().unwrap();
                let mut v = match xv.dataptr_or_null() {
                    Some(src) => cx.alloc_copy(src)?,
                    None => cx.alloc_with(xv.len(), |i| xv.get(i))?,
                };
                sort_f64_slice(v.as_mut_slice(), decreasing);
                Ok(v.finish().into())
            });
        }
        _ => {}
    }
    let vals = match sort_vector(x, decreasing, cx.na_string(), &crate::text::Scollator::new(cx)) {
        Ok(v) => v,
        Err(e) => return Err(e.raise(cx, call)),
    };
    cx.build(out, |cx| {
        Ok(match vals {
            Vals::Int(ref v) if t == LGLSXP => {
                cx.alloc_copy(&v.iter().map(|&i| Lgl(i)).collect::<Vec<_>>())?.finish().into()
            }
            Vals::Int(ref v) => cx.alloc_copy(v)?.finish().into(),
            Vals::Real(ref v) => cx.alloc_copy(v)?.finish().into(),
            Vals::Cplx(ref v) => cx.alloc_copy(v)?.finish().into(),
            Vals::Str(ref p) => {
                let x = args.get(cx, 0).as_vector::<Char<'_>>().unwrap();
                let mut s = cx.alloc_vector::<Char<'_>>(p.len())?;
                for (i, &k) in p.iter().enumerate() {
                    s.set(i, x.get(k));
                }
                s.finish().into()
            }
        })
    })
}

/// `psort_body`: quickselect, so that `x[k]` is in its place, the smaller
/// to its left and the larger to its right (0-based, `lo <= k <= hi`).
// R: sort.c:psort_body
fn psort2<T: Copy>(
    x: &mut [T],
    lo: usize,
    hi: usize,
    k: usize,
    mut cmp: impl FnMut(&T, &T) -> Result<i32, CmpErr>,
) -> Result<(), CmpErr> {
    let (mut l, mut r) = (lo as isize, hi as isize);
    let k = k as isize;
    while l < r {
        let v = x[k as usize];
        let (mut i, mut j) = (l, r);
        while i <= j {
            while cmp(&x[i as usize], &v)? < 0 {
                i += 1;
            }
            while cmp(&v, &x[j as usize])? < 0 {
                j -= 1;
            }
            if i <= j {
                x.swap(i as usize, j as usize);
                i += 1;
                j -= 1;
            }
        }
        if j < k {
            l = i;
        }
        if k < i {
            r = j;
        }
    }
    Ok(())
}

/// `Psort0`: each of the 1-based positions `ind` (sorted) in its place,
/// the one nearest the middle first.
// R: sort.c:Psort0, Psort
fn psort0(
    v: &mut Vals,
    cmp_str: &mut dyn FnMut(usize, usize) -> Result<i32, CmpErr>,
    lo: isize,
    hi: isize,
    ind: &[usize],
) -> Result<(), CmpErr> {
    if ind.is_empty() || hi - lo < 1 {
        return Ok(());
    }
    let (lo_u, hi_u) = (lo as usize, hi as usize);
    let mut one = |v: &mut Vals, z: usize| -> Result<(), CmpErr> {
        match v {
            Vals::Int(x) => psort2(x, lo_u, hi_u, z, |a, b| Ok(icmp(*a, *b, true))),
            Vals::Real(x) => psort2(x, lo_u, hi_u, z, |a, b| Ok(rcmp(*a, *b, true))),
            Vals::Cplx(x) => psort2(x, lo_u, hi_u, z, |a, b| Ok(ccmp(*a, *b, true))),
            Vals::Str(p) => psort2(p, lo_u, hi_u, z, |&a, &b| cmp_str(a, b)),
        }
    };
    if ind.len() <= 1 {
        return one(v, ind[0] - 1);
    }
    let mid = (lo + hi) / 2;
    let mut this = 0;
    for (i, &k) in ind.iter().enumerate() {
        if (k as isize) - 1 <= mid {
            this = i;
        }
    }
    let z = ind[this] - 1;
    one(v, z)?;
    psort0(v, cmp_str, lo, z as isize - 1, &ind[..this])?;
    psort0(v, cmp_str, z as isize + 1, hi, &ind[this + 1..])
}

// R: sort.c:sincs
const SINCS: [usize; 17] = [
    1073790977, 268460033, 67121153, 16783361, 4197377, 1050113, 262913, 65921, 16577, 4193, 1073, 281, 77, 23, 8, 1, 0,
];

fn first_inc(n: usize) -> usize {
    let mut t = 0;
    while SINCS[t] > n {
        t += 1;
    }
    t
}

// R: sort.c:sort2_with_index
fn sort2_with_index<E>(
    indx: &mut [usize],
    lo: usize,
    hi: usize,
    mut t: usize,
    mut less: impl FnMut(usize, usize) -> Result<bool, E>,
) -> Result<(), E> {
    while t < 16 {
        let h = SINCS[t];
        let mut i = lo + h;
        while i <= hi {
            let itmp = indx[i];
            let mut j = i;
            while j >= lo + h && less(indx[j - h], itmp)? {
                indx[j] = indx[j - h];
                j -= h;
            }
            indx[j] = itmp;
            i += 1;
        }
        t += 1;
    }
    Ok(())
}

/// Dense ranks of the non-missing values, with one extra bucket for NA.
/// Distinct CHARSXPs can collate equal. The distinction matters for
/// sortVector, where the order of those ties is observable.
struct StringRanks {
    ranks: Vec<i32>,
    groups: usize,
    tied: bool,
}

impl StringRanks {
    /// Stable counting sort. Reverse the buckets, never the positions in
    /// a bucket. This also partitions missing values in linear time.
    fn order(&self, out: &mut [usize], nalast: bool, decreasing: bool) {
        let bucket = |r: i32| {
            if r == NA_INTEGER {
                if nalast { self.groups } else { 0 }
            } else {
                let k = if decreasing { self.groups - 1 - r as usize } else { r as usize };
                k + usize::from(!nalast)
            }
        };
        let mut offsets = vec![0; self.groups + 1];
        for &r in &self.ranks {
            offsets[bucket(r)] += 1;
        }
        let mut pos = 0;
        for count in &mut offsets {
            let n = *count;
            *count = pos;
            pos += n;
        }
        for (i, &r) in self.ranks.iter().enumerate() {
            let p = &mut offsets[bucket(r)];
            out[*p] = i;
            *p += 1;
        }
    }
}

/// Sort one representative per CHARSXP. A primary prefix is decisive
/// only when the entire set is ASCII and the collator is the root one.
fn rank_strings(x: &[Char<'_>], na: Char<'_>, coll: &Scollator<'_>) -> Result<StringRanks, CollateError> {
    let mut index = crate::unique::CharIndex::new(x.len());
    let mut first = Vec::with_capacity(x.len());
    let mut unique = Vec::new();
    let mut ascii = true;
    for (i, &c) in x.iter().enumerate() {
        let j = index.insert(c, i, |j| x[j]);
        first.push(j);
        if i == j && c != na {
            unique.push((0u64, i));
            ascii &= c.is_ascii();
        }
    }
    drop(index);
    let root_ascii = unique.len() > 1 && ascii && coll.uses_root();
    let mut skip = 0;
    if root_ascii {
        // Skip a shared byte prefix so identifiers with a long common
        // stem still get useful keys. ASCII has no contractions.
        let first = x[unique[0].1].bytes();
        skip = first.len();
        for &(_, i) in &unique[1..] {
            let other = x[i].bytes();
            skip = first[..skip].iter().zip(other).take_while(|(a, b)| a == b).count();
            if skip == 0 {
                break;
            }
        }
        for (prefix, i) in &mut unique {
            *prefix = robigo_text::collate::root_ascii_prefix(&x[*i].bytes()[skip..]);
        }
    }
    let compare = |i: usize, j: usize| {
        if root_ascii {
            Ok(robigo_text::collate::root_ascii_cmp(&x[i].bytes()[skip..], &x[j].bytes()[skip..]))
        } else {
            coll.cmp(crate::coerce::text(x[i]), crate::coerce::text(x[j]))
        }
    };
    let mut err = None;
    unique.sort_unstable_by(|&(p, i), &(q, j)| {
        if err.is_some() {
            return std::cmp::Ordering::Equal;
        }
        p.cmp(&q).then_with(|| {
            compare(i, j).unwrap_or_else(|e| {
                err = Some(e);
                std::cmp::Ordering::Equal
            })
        })
    });
    if let Some(e) = err {
        return Err(e);
    }
    let mut ranks = vec![NA_INTEGER; x.len()];
    let mut groups = 0;
    let mut prev = None;
    for &(prefix, i) in &unique {
        let equal = match prev {
            Some((p, j)) if p == prefix => compare(j, i)?.is_eq(),
            _ => false,
        };
        groups += usize::from(!equal);
        ranks[i] = (groups - 1) as i32;
        prev = Some((prefix, i));
    }
    for (i, j) in first.into_iter().enumerate() {
        ranks[i] = ranks[j];
    }
    Ok(StringRanks { ranks, groups, tied: groups < unique.len() })
}

/// `orderVector(indx, n, key, nalast, decreasing, listgreater)`: the
/// keys in turn (`nalast ^ decreasing` placing NAs), the index last.
// R: sort.c:orderVector, listgreater
#[allow(clippy::too_many_arguments)]
fn order_vector(
    indx: &mut [usize],
    keys: &[Key<'_>],
    nalast: bool,
    decreasing: bool,
    na: Char<'_>,
    coll: &Scollator<'_>,
) -> Result<(), CmpErr> {
    let n = indx.len();
    if n < 2 {
        return Ok(());
    }
    let nl = nalast ^ decreasing;
    // Fast path for n >= 32 when all keys are atomic: pre-rank string keys
    // once (deduplicating unique strings before ICU collation) and sort with
    // O(n log n) comparison sort instead of Shell sort.
    if n >= 32 && keys.iter().any(|k| matches!(k, Key::Str(_))) && keys.iter().all(|k| !matches!(k, Key::Other(_))) {
        let mut ranked: Vec<Key<'_>> = Vec::with_capacity(keys.len());
        let mut ok = true;
        for (ki, k) in keys.iter().enumerate() {
            match k {
                Key::Int(s) => ranked.push(Key::Int(Cow::Borrowed(s.as_ref()))),
                Key::Real(s) => ranked.push(Key::Real(s)),
                Key::Cplx(s) => ranked.push(Key::Cplx(s)),
                Key::Str(s) => match rank_strings(s, na, coll) {
                    Ok(r) => ranked.push(Key::Int(Cow::Owned(r.ranks))),
                    Err(e) if ki == 0 => return Err(e.into()),
                    Err(_) => {
                        ok = false;
                        break;
                    }
                },
                Key::Other(_) => unreachable!(),
            }
        }
        if ok {
            indx.sort_unstable_by(|&i, &j| {
                for k in &ranked {
                    let mut c = match k {
                        Key::Int(x) => icmp(x[i], x[j], nl),
                        Key::Real(x) => rcmp(x[i], x[j], nl),
                        Key::Cplx(x) => ccmp(x[i], x[j], nl),
                        _ => unreachable!(),
                    };
                    if decreasing {
                        c = -c;
                    }
                    if c != 0 {
                        return c.cmp(&0);
                    }
                }
                i.cmp(&j)
            });
            return Ok(());
        }
    }
    let greater = |i: usize, j: usize| -> Result<bool, CmpErr> {
        let mut c = -1;
        for k in keys {
            c = k.cmp(i, j, nl, na, coll, "listgreater")?;
            if decreasing {
                c = -c;
            }
            if c > 0 {
                return Ok(true);
            }
            if c < 0 {
                return Ok(false);
            }
        }
        Ok(!(c == 0 && i < j))
    };
    let mut t = first_inc(n);
    while t < 16 {
        let h = SINCS[t];
        for i in h..n {
            let itmp = indx[i];
            let mut j = i;
            while j >= h && greater(indx[j - h], itmp)? {
                indx[j] = indx[j - h];
                j -= h;
            }
            indx[j] = itmp;
        }
        t += 1;
    }
    Ok(())
}

// R: sort.c:orderVector1
#[allow(clippy::too_many_arguments)]
pub(crate) fn order_vector1(
    indx: &mut [usize],
    key: Ref<'_>,
    nalast: bool,
    decreasing: bool,
    na: Char<'_>,
    coll: &Scollator<'_>,
) -> Result<(), CmpErr> {
    let n = indx.len();
    if n < 2 {
        return Ok(());
    }
    order_key(indx, &mut Key::of(key), Some(nalast), decreasing, na, coll)
}

/// `rank` passes no NA placement. Its R wrapper has already removed
/// missing values, but a direct .Internal call need not have done so.
/// Keep the original comparisons in that case (notably NaN vs a number).
/// Replace a ranked string key so rank's equality pass reuses its ranks.
fn order_key(
    indx: &mut [usize],
    k: &mut Key<'_>,
    nalast: Option<bool>,
    decreasing: bool,
    na: Char<'_>,
    coll: &Scollator<'_>,
) -> Result<(), CmpErr> {
    let n = indx.len();
    if (32..=i32::MAX as usize).contains(&n) {
        match k {
            Key::Real(x) if nalast.is_none() && x[..n].iter().any(|v| v.is_nan()) => {}
            Key::Int(_) | Key::Real(_) => {
                radix::order_numeric(indx, k, nalast.unwrap_or(false), decreasing);
                return Ok(());
            }
            Key::Str(x) if nalast.is_some() || !x[..n].contains(&na) => {
                if let Ok(r) = rank_strings(&x[..n], na, coll) {
                    // Unlike scmp, orderVector1 calls Scollate even for
                    // two identical strings. This decides the locale and
                    // can raise a translation error for a bytes string.
                    if r.groups == 1 && !r.tied {
                        let mut values = x[..n].iter().copied().filter(|&v| v != na);
                        if let (Some(a), Some(b)) = (values.next(), values.next()) {
                            collate(a, b, coll)?;
                        }
                    }
                    r.order(indx, nalast.unwrap_or(true), decreasing);
                    *k = Key::Int(Cow::Owned(r.ranks));
                    return Ok(());
                }
            }
            _ => {}
        }
    }
    let Some(nalast) = nalast else {
        return order_values(indx, 0, n - 1, k, decreasing, coll);
    };
    let missing = |i: usize| match &*k {
        Key::Int(x) => x[i] == NA_INTEGER,
        Key::Real(x) => x[i].is_nan(),
        Key::Cplx(x) => x[i].r.is_nan() || x[i].i.is_nan(),
        Key::Str(x) => x[i] == na,
        Key::Other(_) => unreachable!(),
    };
    if let Key::Other(t) = k {
        return Err(CmpErr::Type(t, "orderVector1"));
    }
    let numna = (0..n).filter(|&i| missing(i)).count();
    let lo = if nalast { 0 } else { numna };
    let len = n - numna;
    if numna > 0 {
        let mut m = if nalast { len } else { 0 };
        let mut v = lo;
        for i in 0..n {
            let pos = if missing(i) { &mut m } else { &mut v };
            indx[*pos] = i;
            *pos += 1;
        }
    }
    if len < 2 {
        return Ok(());
    }
    order_values(indx, lo, lo + len - 1, k, decreasing, coll)
}

/// `orderVector1`'s sort of `indx[lo..=hi]` by the values of an atomic key
/// (its typed `less` macros: plain `<`/`>` on numbers, `ccmp(, , 0)`,
/// `Scollate` with no NA check: under `rank` NAs are not moved first).
// R: sort.c:orderVector1
#[allow(clippy::too_many_arguments)]
fn order_values(
    indx: &mut [usize],
    lo: usize,
    hi: usize,
    k: &Key<'_>,
    decreasing: bool,
    coll: &Scollator<'_>,
) -> Result<(), CmpErr> {
    let t = first_inc(hi - lo + 1);
    match k {
        Key::Int(x) => sort2_with_index(indx, lo, hi, t, |a, b| {
            Ok(if decreasing { x[a] < x[b] || (x[a] == x[b] && a > b) } else { x[a] > x[b] || (x[a] == x[b] && a > b) })
        }),
        Key::Real(x) => sort2_with_index(indx, lo, hi, t, |a, b| {
            Ok(if decreasing { x[a] < x[b] || (x[a] == x[b] && a > b) } else { x[a] > x[b] || (x[a] == x[b] && a > b) })
        }),
        Key::Cplx(x) => sort2_with_index(indx, lo, hi, t, |a, b| {
            let c = ccmp(x[a], x[b], false);
            let eq = x[a].r == x[b].r && x[a].i == x[b].i && a > b;
            Ok(if decreasing { c < 0 || eq } else { c > 0 || eq })
        }),
        Key::Str(x) => sort2_with_index(indx, lo, hi, t, |a, b| {
            let c = collate(x[a], x[b], coll)?;
            Ok(if decreasing { c < 0 || (c == 0 && a > b) } else { c > 0 || (c == 0 && a > b) })
        }),
        Key::Other(t) => Err(CmpErr::Type(t, "greater")),
    }
}

// R: sort.c:do_order
pub fn do_order(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    // GNU R reads CAR and CADR of what it has (asLogical(NULL) is NA)
    let nalast = if args.is_empty() { NA_INTEGER } else { as_logical(cx, args.get(cx, 0)) };
    if nalast == NA_INTEGER {
        return Err(cx.error("invalid 'na.last' value"));
    }
    let decreasing = if args.len() < 2 { NA_INTEGER } else { as_logical(cx, args.get(cx, 1)) };
    if decreasing == NA_INTEGER {
        return Err(cx.error("'decreasing' must be TRUE or FALSE"));
    }
    let (nalast, decreasing) = (nalast != 0, decreasing != 0);
    if args.len() == 2 {
        return cx.build(out, |cx| Ok(cx.nil()));
    }
    let nkeys = args.len() - 2;
    let n0 = args.get(cx, 2);
    let n = if crate::attrib::is_vector(n0) { Some(crate::coerce::xlength(n0)) } else { None };
    for k in 0..nkeys {
        let x = args.get(cx, 2 + k);
        if !crate::attrib::is_vector(x) {
            return Err(cx.error(&format!("argument {} is not a vector", k + 1)));
        }
        if Some(crate::coerce::xlength(x)) != n {
            return Err(cx.error("argument lengths differ"));
        }
        if x.needs_rooted_altrep() {
            return Err(not_yet(cx, Some(call), "order() of a package ALTREP vector"));
        }
    }
    let n = n.unwrap_or(0);
    let mut indx: Vec<usize> = (0..n).collect();
    if n != 0 {
        let (na, coll) = (cx.na_string(), &crate::text::Scollator::new(cx));
        let r = if nkeys == 1 {
            order_vector1(&mut indx, args.get(cx, 2), nalast, decreasing, na, coll)
        } else {
            let keys: Vec<Key<'_>> = (0..nkeys).map(|k| Key::of(args.get(cx, 2 + k))).collect();
            order_vector(&mut indx, &keys, nalast, decreasing, na, coll)
        };
        if let Err(e) = r {
            return Err(e.raise(cx, call));
        }
    }
    cx.build(out, |cx| Ok(cx.alloc_with(n, |i| indx[i] as i32 + 1)?.finish().into()))
}

/// `.gt(x, i, j)` in `rho` (1-based `i`, `j`) as `asInteger` reads it: how
/// `rank` compares the elements of an object.
// R: sort.c:greater, equal (isObject(x) && !isNull(rho))
fn gt_call(cx: &mut Cx, x: Root<'_>, i: usize, j: usize, rho: Root<'_>) -> RResult<i32> {
    cx.scope(|cx, s| {
        let call = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let sj = cx.alloc_copy(&[j as i32 + 1])?.finish().into();
                let tail = cx.cons(sj, cx.nil())?;
                let si = cx.alloc_copy(&[i as i32 + 1])?.finish().into();
                let tail = cx.cons(si, tail)?;
                let tail = cx.cons(x.bind(cx), tail)?;
                let f = cx.install(b".gt")?;
                cx.lcons(f.into(), tail)
            })
        })?;
        let r = s.capture(cx, |cx, o| cx.eval(call, rho, o))?;
        let (v, _) = crate::coerce::vector::as_integer(cx, r.bind(cx)).map_err(|m| cx.error_bytes(&m))?;
        Ok(v)
    })
}

/// `.Internal(rank(x, length(x), ties.method))`: `orderVector1` with `rho`
/// (no NAs moved first; an object compared by `.gt`), then each run of
/// equal elements ranked.
// R: sort.c:do_rank
pub fn do_rank(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("rank", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    let xv = x.bind(cx);
    if xv.sexptype() == RAWSXP && !xv.is_object() {
        return Err(cx.error("raw vectors cannot be sorted"));
    }
    let n: usize = if args.get(cx, 1).sexptype() == REALSXP {
        let sn = args.get(cx, 1);
        let d = sn.as_vector::<f64>().map_or(f64::NAN, |v| if v.is_empty() { f64::NAN } else { v.get(0) });
        if d.is_nan() {
            return Err(cx.error("vector size cannot be NA/NaN"));
        }
        if !d.is_finite() {
            return Err(cx.error("vector size cannot be infinite"));
        }
        if d > 4503599627370496.0 {
            return Err(cx.error("vector size specified is too large"));
        }
        if d < 0.0 {
            return Err(cx.error("invalid 'length(xx)' value"));
        }
        d as usize
    } else {
        let nn = match crate::coerce::vector::as_integer(cx, args.get(cx, 1)) {
            Ok((v, _)) => v,
            Err(m) => return Err(cx.error_bytes(&m)),
        };
        if nn == NA_INTEGER || nn < 0 {
            return Err(cx.error("invalid 'length(xx)' value"));
        }
        nn as usize
    };
    let ties = as_char_bytes(args.get(cx, 2));
    #[derive(Clone, Copy, PartialEq)]
    enum Ties {
        Average,
        Max,
        Min,
    }
    let ties = match ties.as_slice() {
        b"average" => Ties::Average,
        b"max" => Ties::Max,
        b"min" => Ties::Min,
        _ => return Err(cx.error("invalid ties.method for rank() [should never happen]")),
    };
    if n > crate::coerce::xlength(xv) {
        // GNU R reads past the vector
        return Err(not_yet(cx, Some(call), ".Internal(rank()) of more elements than the vector has"));
    }
    if xv.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "rank() of a package ALTREP vector"));
    }
    let mut indx: Vec<usize> = (0..n).collect();
    // runs of equal elements, as `equal` finds them
    let mut eq: Vec<bool> = Vec::new();
    // orderVector1 returns at once for fewer than two
    if n > 1 {
        if xv.is_object() {
            // greater(a, b): c > 0 || (c == 0 && b < a); equal: c == 0
            let t = first_inc(n);
            sort2_with_index(&mut indx, 0, n - 1, t, |a, b| {
                let c = gt_call(cx, x, a, b, env)?;
                Ok::<_, RError>(c > 0 || (c == 0 && b < a))
            })?;
            for w in 0..n - 1 {
                eq.push(gt_call(cx, x, indx[w], indx[w + 1], env)? == 0);
            }
        } else {
            let (na, coll) = (cx.na_string(), &crate::text::Scollator::new(cx));
            let mut k = Key::of(x.bind(cx));
            let r = order_key(&mut indx, &mut k, None, false, na, coll).and_then(|()| {
                (0..n - 1)
                    .map(|w| Ok(k.cmp(indx[w], indx[w + 1], true, na, coll, "equal")? == 0))
                    .collect::<Result<Vec<bool>, CmpErr>>()
            });
            match r {
                Ok(e) => eq = e,
                Err(e) => return Err(e.raise(cx, call)),
            }
        }
    }
    // the runs: equal() is asked only up to the end of each
    let mut real = vec![0f64; if ties == Ties::Average { n } else { 0 }];
    let mut int = vec![0i32; if ties == Ties::Average { 0 } else { n }];
    let mut i = 0;
    while i < n {
        let mut j = i;
        while j < n - 1 && eq[j] {
            j += 1;
        }
        for k in i..=j {
            match ties {
                Ties::Average => real[indx[k]] = (i as f64 + j as f64 + 2.0) / 2.0,
                Ties::Max => int[indx[k]] = j as i32 + 1,
                Ties::Min => int[indx[k]] = i as i32 + 1,
            }
        }
        i = j + 1;
    }
    cx.build(out, |cx| {
        Ok(if ties == Ties::Average {
            cx.alloc_copy(&real)?.finish().into()
        } else {
            cx.alloc_copy(&int)?.finish().into()
        })
    })
}

// R: sort.c:do_psort
pub fn do_psort(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("psort", true).check_arity(cx, call, args)?;
    let x = args.get(cx, 0);
    if !crate::util::is_vector_atomic(x) {
        return Err(cx.error("only atomic vectors can be sorted"));
    }
    if x.sexptype() == RAWSXP {
        return Err(cx.error("raw vectors cannot be sorted"));
    }
    if x.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "psort() of a package ALTREP vector"));
    }
    let n = crate::coerce::xlength(x);
    // coerceVector(p, INTSXP), its warnings given
    let p = as_int_vec(cx, args.root(1))?;
    let mut ind = Vec::with_capacity(p.len());
    for &l in &p {
        if l == NA_INTEGER {
            return Err(cx.error("NA index"));
        }
        if l < 1 || l as usize > n {
            return Err(cx.error(&format!("'partial' index {l} outside bounds")));
        }
        ind.push(l as usize);
    }
    let x = args.get(cx, 0);
    let t = x.sexptype();
    let (na, coll) = (cx.na_string(), &crate::text::Scollator::new(cx));
    let mut vals = match x.view() {
        View::Lgl(_) | View::Int(_) => {
            let Key::Int(v) = Key::of(x) else { unreachable!() };
            Vals::Int(v.into_owned())
        }
        View::Real(v) => Vals::Real(v.as_slice().unwrap_or(&[]).to_vec()),
        View::Cplx(v) => Vals::Cplx(v.as_slice().unwrap_or(&[]).to_vec()),
        View::Str(_) => Vals::Str((0..n).collect()),
        _ => unreachable!("robigo: atomic, not raw"),
    };
    let strs: &[Char<'_>] = match x.view() {
        View::Str(v) => v.as_slice().unwrap_or(&[]),
        _ => &[],
    };
    let mut cmp_str = |a: usize, b: usize| -> Result<i32, CmpErr> { Ok(scmp(strs[a], strs[b], true, na, coll)?) };
    if let Err(e) = psort0(&mut vals, &mut cmp_str, 0, n as isize - 1, &ind) {
        return Err(e.raise(cx, call));
    }
    build_vals(cx, out, vals, t, args.root(0))
}

fn build_vals(cx: &mut Cx, out: Out<'_>, vals: Vals, t: u8, x: Root<'_>) -> RResult<()> {
    cx.build(out, |cx| {
        Ok(match vals {
            Vals::Int(ref v) if t == LGLSXP => {
                cx.alloc_copy(&v.iter().map(|&i| Lgl(i)).collect::<Vec<_>>())?.finish().into()
            }
            Vals::Int(ref v) => cx.alloc_copy(v)?.finish().into(),
            Vals::Real(ref v) => cx.alloc_copy(v)?.finish().into(),
            Vals::Cplx(ref v) => cx.alloc_copy(v)?.finish().into(),
            Vals::Str(ref p) => {
                let x = x.bind(cx).as_vector::<Char<'_>>().unwrap();
                let mut s = cx.alloc_vector::<Char<'_>>(p.len())?;
                for (i, &k) in p.iter().enumerate() {
                    s.set(i, x.get(k));
                }
                s.finish().into()
            }
        })
    })
}

/// Singleton's quicksort (ACM algorithm 347, with R's changes) of
/// `v[i..=j]` (1-based), and `ix` alongside when given.
// R: qsort-body.c
fn r_qsort<T: Copy + PartialOrd>(v: &mut [T], mut ix: Option<&mut [i32]>, i: usize, j: usize) {
    // 1-based access, as the body has it after `--v`
    macro_rules! v {
        ($k:expr) => {
            v[$k - 1]
        };
    }
    let swap_ix = |ix: &mut Option<&mut [i32]>, a: usize, b: usize| {
        if let Some(ix) = ix.as_deref_mut() {
            ix.swap(a - 1, b - 1);
        }
    };
    let (mut i, mut j) = (i as isize, j as isize);
    let (mut il, mut iu) = ([0isize; 40], [0isize; 40]);
    let mut r = 0.375f64;
    let ii = i;
    let mut m = 1usize;
    let (mut k, mut l);
    #[derive(PartialEq)]
    enum At {
        L10,
        L20,
        L80,
        Tail,
    }
    let mut at = At::L10;
    loop {
        match at {
            At::L10 => {
                if i < j {
                    if r < 0.5898437 {
                        r += 0.0390625;
                    } else {
                        r -= 0.21875;
                    }
                    at = At::L20;
                } else {
                    at = At::L80;
                }
                continue;
            }
            At::L20 => {
                k = i;
                let ij = i + ((j - i) as f64 * r) as isize;
                let (iu_, ij_, ju) = (i as usize, ij as usize, j as usize);
                let mut vt = v!(ij_);
                if v!(iu_) > vt {
                    v!(ij_) = v!(iu_);
                    v!(iu_) = vt;
                    vt = v!(ij_);
                    swap_ix(&mut ix, ij_, iu_);
                }
                l = j;
                if v!(ju) < vt {
                    v!(ij_) = v!(ju);
                    v!(ju) = vt;
                    vt = v!(ij_);
                    swap_ix(&mut ix, ij_, ju);
                    if v!(iu_) > vt {
                        v!(ij_) = v!(iu_);
                        v!(iu_) = vt;
                        vt = v!(ij_);
                        swap_ix(&mut ix, ij_, iu_);
                    }
                }
                loop {
                    loop {
                        l -= 1;
                        if !(l > i - 1 && v!(l as usize) > vt) {
                            break;
                        }
                    }
                    let vtt = v!(l as usize);
                    loop {
                        k += 1;
                        if !(k < j + 1 && v!(k as usize) < vt) {
                            break;
                        }
                    }
                    if k > l {
                        break;
                    }
                    v!(l as usize) = v!(k as usize);
                    v!(k as usize) = vtt;
                    swap_ix(&mut ix, l as usize, k as usize);
                }
                m += 1;
                if l - i <= j - k {
                    il[m] = k;
                    iu[m] = j;
                    j = l;
                } else {
                    il[m] = i;
                    iu[m] = l;
                    i = k;
                }
                at = At::Tail;
                continue;
            }
            At::L80 => {
                if m == 1 {
                    return;
                }
                i = il[m];
                j = iu[m];
                m -= 1;
                at = At::Tail;
                continue;
            }
            At::Tail => {
                if j - i > 10 {
                    at = At::L20;
                    continue;
                }
                if i == ii {
                    at = At::L10;
                    continue;
                }
                // L100: insertion sort of v[i..=j], v[i - 1] the sentinel
                i -= 1;
                loop {
                    i += 1;
                    if i == j {
                        break;
                    }
                    let vt = v!(i as usize + 1);
                    if v!(i as usize) <= vt {
                        continue;
                    }
                    let it = ix.as_deref().map(|x| x[i as usize]);
                    let mut k = i;
                    loop {
                        v!(k as usize + 1) = v!(k as usize);
                        if let Some(x) = ix.as_deref_mut() {
                            x[k as usize] = x[k as usize - 1];
                        }
                        k -= 1;
                        if !(k >= 1 && vt < v!(k as usize)) {
                            break;
                        }
                    }
                    v!(k as usize + 1) = vt;
                    if let (Some(x), Some(it)) = (ix.as_deref_mut(), it) {
                        x[k as usize] = it;
                    }
                }
                at = At::L80;
                continue;
            }
        }
    }
}

// R: qsort.c:do_qsort
pub fn do_qsort(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("qsort", true).check_arity(cx, call, args)?;
    let x = args.get(cx, 0);
    if !crate::util::is_numeric(x) {
        return Err(cx.error("argument is not a numeric vector"));
    }
    if x.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "qsort() of a package ALTREP vector"));
    }
    let t = x.sexptype();
    let index = as_logical(cx, args.get(cx, 1));
    // NA is TRUE here: `if(indx_ret)`
    let index = index != 0;
    let n = crate::coerce::xlength(x);
    let mut ix: Vec<i32> = (1..=n as i32).collect();
    let mut vals = match x.view() {
        View::Real(v) => Vals::Real(v.as_slice().unwrap_or(&[]).to_vec()),
        _ => {
            let Key::Int(v) = Key::of(x) else { unreachable!() };
            Vals::Int(v.into_owned())
        }
    };
    if n > 0 {
        let ixs = if index { Some(&mut ix[..]) } else { None };
        match &mut vals {
            Vals::Real(v) => r_qsort(v, ixs, 1, n),
            Vals::Int(v) => r_qsort(v, ixs, 1, n),
            _ => unreachable!(),
        }
    }
    if !index {
        return build_vals(cx, out, vals, t, args.root(0));
    }
    cx.scope(|cx, s| {
        let sx = s.out(cx);
        let sxr = sx.root();
        build_vals(cx, sx, vals, t, args.root(0))?;
        cx.build(out, |cx| {
            let mut l = cx.alloc_vector::<Ref<'_>>(2)?;
            l.set(0, sxr.bind(cx));
            l.set(1, cx.alloc_copy(&ix)?.finish().into());
            let mut nm = cx.alloc_vector::<Char<'_>>(2)?;
            nm.set(0, cx.mk_char(b"x", robigo_rtcore::Encoding::Native)?);
            nm.set(1, cx.mk_char(b"ix", robigo_rtcore::Encoding::Native)?);
            let mut a = crate::attrib::Attrs::new();
            a.install(crate::attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Names), value: nm.finish().into() });
            a.apply(cx, &mut l)?;
            Ok(l.finish().into())
        })
    })
}

fn make_sort_enum(decr: i32, nalast: i32) -> i32 {
    if decr == NA_INTEGER {
        return robigo_rtcore::altrep::UNKNOWN_SORTEDNESS;
    }
    let nalast = if nalast == NA_INTEGER { 1 } else { nalast };
    if decr != 0 {
        if nalast != 0 { robigo_rtcore::altrep::SORTED_DECR } else { robigo_rtcore::altrep::SORTED_DECR_NA_1ST }
    } else if nalast != 0 {
        robigo_rtcore::altrep::SORTED_INCR
    } else {
        robigo_rtcore::altrep::SORTED_INCR_NA_1ST
    }
}

#[inline(always)]
fn is_known_sorted(srt: i32) -> bool {
    matches!(srt, -2 | -1 | 1 | 2)
}

/// `.Internal(sorted_fpass(x, decr, nalast))`: whether `x` is known to be
/// sorted in the requested direction and NA placement (from compact sequences,
/// `wrap_meta` metadata, or package ALTREP `Is_sorted`/`No_NA`), or is a
/// non-ALTREP increasing integer vector without NAs.
// R: sort.c:do_sorted_fpass, fastpass_sortcheck, makeSortEnum
pub fn do_sorted_fpass(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("sorted_fpass", true).check_arity(cx, call, args)?;
    let (decr, _) = crate::coerce::vector::as_integer(cx, args.get(cx, 1)).map_err(|m| cx.error_bytes(&m))?;
    let (nalast, _) = crate::coerce::vector::as_integer(cx, args.get(cx, 2)).map_err(|m| cx.error_bytes(&m))?;
    let wanted = make_sort_enum(decr, nalast);
    if !is_known_sorted(wanted) {
        return cx.build_scalar(out, Lgl(0));
    }
    let x_root = args.root(0);
    let (t, is_rooted_alt, is_alt, sorted, no_na) = {
        let x = x_root.bind(cx);
        let t = x.sexptype();
        if matches!(t, INTSXP | REALSXP) && x.needs_rooted_altrep() {
            (t, true, true, robigo_rtcore::altrep::UNKNOWN_SORTEDNESS, false)
        } else if matches!(t, INTSXP | REALSXP) {
            (
                t,
                false,
                x.is_altrep(),
                x.known_sorted().unwrap_or(robigo_rtcore::altrep::UNKNOWN_SORTEDNESS),
                x.known_no_na(),
            )
        } else {
            (t, false, x.is_altrep(), robigo_rtcore::altrep::UNKNOWN_SORTEDNESS, false)
        }
    };
    let (sorted, no_na) =
        if is_rooted_alt { (cx.altrep_is_sorted(x_root)?, cx.altrep_no_na(x_root)?) } else { (sorted, no_na) };
    let mut done = false;
    if is_known_sorted(sorted) {
        if sorted == wanted || (no_na && (sorted as i64 * wanted as i64) > 0) {
            done = true;
        }
    }
    // R: sort.c:471 — quick check for non-ALTREP increasing integer vectors without NAs.
    if !done && t == INTSXP && wanted > 0 && !is_alt {
        let x = x_root.bind(cx);
        if let View::Int(v) = x.view() {
            let v = v.as_slice().unwrap_or(&[]);
            done = !v.is_empty() && v[0] != NA_INTEGER && v.windows(2).all(|w| w[1] >= w[0] && w[1] != NA_INTEGER);
        }
    }
    cx.build_scalar(out, Lgl(done as i32))
}

const XTFRM: robigo_rtcore::Generic = robigo_rtcore::Generic::builtin("xtfrm");

// R: sort.c:do_xtfrm
pub fn do_xtfrm(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("xtfrm").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let robigo_rtcore::Dispatched::Default(out) = crate::coerce::dispatch_or_eval(cx, &XTFRM, call, args, env, out)?
    else {
        return Ok(());
    };
    cx.scope(|cx, s| {
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"xtfrm.default")?.into())))?;
        let f = s.capture(cx, |cx, o| cx.find_fun3(sym, env, Some(call), o))?;
        cx.apply(call, f, args, env, out)
    })
}

/// `.Internal(wrap_meta(x, srt, no_na))`: validates `srt` and `no_na` and
/// records sortedness and `no_na` metadata in standard vector header bits
/// (cleared on any in-place write), giving `sorted_fpass`, `is.unsorted`,
/// `anyNA`, and `anyDuplicated` O(1)/linear fast paths without wrapper overhead.
// R: altclasses.c:do_wrap_meta, wrap_meta
pub fn do_wrap_meta(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("wrap_meta", true).check_arity(cx, call, args)?;
    let x_root = args.root(0);
    let x = x_root.bind(cx);
    let wrappable = matches!(x.sexptype(), INTSXP | REALSXP | LGLSXP | CPLXSXP | RAWSXP | STRSXP | VECSXP);
    if wrappable {
        let (srt, _) = crate::coerce::vector::as_integer(cx, args.get(cx, 1)).map_err(|m| cx.error_bytes(&m))?;
        let (no_na, _) = crate::coerce::vector::as_integer(cx, args.get(cx, 2)).map_err(|m| cx.error_bytes(&m))?;
        if !matches!(srt, -2 | -1 | 0 | 1 | 2 | NA_INTEGER) {
            return Err(cx.error("srt must be -2, -1, 0, or +1, +2, or NA"));
        }
        if !(0..=1).contains(&no_na) {
            return Err(cx.error("no_na must be 0 or +1"));
        }
        if matches!(x_root.bind(cx).sexptype(), INTSXP | REALSXP | LGLSXP | STRSXP) {
            cx.set_sorted_meta(x_root, srt, no_na != 0);
        }
    }
    out.set(cx, x_root.bind(cx));
    Ok(())
}

/// `CHAR(asChar(x))` as far as `rank` reads it: a string's first element,
/// a symbol's name; anything else matches no ties method.
// R: coerce.c:asChar
fn as_char_bytes(x: Ref<'_>) -> Vec<u8> {
    match x.view() {
        View::Str(v) if !v.is_empty() => v.get(0).bytes().to_vec(),
        View::Sym(s) => s.name_bytes().to_vec(),
        _ => Vec::new(),
    }
}

fn as_int_vec(cx: &mut Cx, p: Root<'_>) -> RResult<Vec<i32>> {
    let (v, w) = cx.scope(|cx, s| {
        let o = s.out(cx);
        let r = o.root();
        let w = cx.build_with(o, |cx| crate::coerce::vector::coerce(cx, p.bind(cx), INTSXP, false))?;
        let v = r.bind(cx).as_ints().unwrap_or(&[]).to_vec();
        Ok((v, w))
    })?;
    w.signal(cx)?;
    Ok(v)
}
