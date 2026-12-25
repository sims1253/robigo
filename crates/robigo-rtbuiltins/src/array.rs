use crate::attrib::set::dimnamesgets;
use crate::attrib::{self, Attr, Attrs};
use crate::coerce::vector::as_integer_warn;
use crate::kernel::nan::{add, hw_add, hw_mul, hw_sub, mul};
use crate::util::{as_logical, not_yet, type_to_char};
use robigo_numerics::blas::{self, Trans};
use robigo_numerics::ldouble::LDouble;
use robigo_numerics::policy::{Accumulator, NumericPolicy};
use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Built, Char, Cx, Dispatched, Generic, Lgl, Out, RResult, Rcomplex, Ref, Root, View};

const NA_INTEGER: i32 = i32::MIN;
const NA_REAL: f64 = crate::kernel::arith::NA_REAL;
const R_XLEN_T_MAX: f64 = 4503599627370496.0;

/// GNU R's `isNumeric`: an integer (not a factor), logical or double vector.
fn is_numeric(x: Ref<'_>) -> bool {
    match x.sexptype() {
        INTSXP => !crate::attrib::inherits(x, b"factor"),
        LGLSXP | REALSXP => true,
        _ => false,
    }
}

// R: array.c:do_matrix
pub fn do_matrix(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::registry::lookup("matrix", true).unwrap().check_arity(cx, call, args)?;
    let vals = args.root(0);
    let v = vals.bind(cx);
    if !crate::attrib::is_vector(v) {
        let msg = format!("'data' must be of a vector type, was '{}'", type_to_char(v));
        return Err(cx.error(&msg));
    }
    if v.needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "matrix() of an ALTREP vector"));
    }
    let lendat = v.len().unwrap_or(0);
    let byrow = as_logical(cx, args.get(cx, 3));
    if byrow == NA_INTEGER {
        return Err(cx.error("invalid 'byrow' argument"));
    }
    let byrow = byrow != 0;
    let miss_nr = as_logical(cx, args.get(cx, 5)) != 0;
    let miss_nc = as_logical(cx, args.get(cx, 6)) != 0;
    let (mut nr, mut nc) = (1i64, 1i64);
    for (missing, k, what) in [(miss_nr, 1, "nrow"), (miss_nc, 2, "ncol")] {
        if missing {
            continue;
        }
        if !is_numeric(args.get(cx, k)) {
            return Err(cx.error("non-numeric matrix extent"));
        }
        let n = as_integer_warn(cx, args.root(k))?;
        if n == NA_INTEGER {
            return Err(cx.error(&format!("invalid '{what}' value (too large or NA)")));
        }
        if n < 0 {
            return Err(cx.error(&format!("invalid '{what}' value (< 0)")));
        }
        if k == 1 { nr = n as i64 } else { nc = n as i64 }
    }
    let lendat_f = lendat as f64;
    if miss_nr && miss_nc {
        if lendat > i32::MAX as usize {
            return Err(cx.error("data is too long"));
        }
        nr = lendat as i64;
    } else if miss_nr {
        if lendat_f > nc as f64 * i32::MAX as f64 {
            return Err(cx.error("data is too long"));
        }
        nr = if nc == 0 { 0 } else { (lendat_f / nc as f64).ceil() as i64 };
    } else if miss_nc {
        if lendat_f > nr as f64 * i32::MAX as f64 {
            return Err(cx.error("data is too long"));
        }
        nc = if nr == 0 { 0 } else { (lendat_f / nr as f64).ceil() as i64 };
    }
    if lendat > 0 {
        let nrc = nr * nc;
        let ld = lendat as i64;
        if ld > 1 && nrc % ld != 0 {
            if (ld > nr && (ld / nr) * nr != ld) || (ld < nr && (nr / ld) * ld != nr) {
                let m = format!("data length [{ld}] is not a sub-multiple or multiple of the number of rows [{nr}]");
                cx.warning(&m)?;
            } else if (ld > nc && (ld / nc) * nc != ld) || (ld < nc && (nc / ld) * ld != nc) {
                let m = format!("data length [{ld}] is not a sub-multiple or multiple of the number of columns [{nc}]");
                cx.warning(&m)?;
            } else if nrc != ld {
                // (_R_CHECK_MATRIX_DATA_ makes this an error)
                if robigo_inputs::var("_R_CHECK_MATRIX_DATA_")
                    .is_ok_and(|p| matches!(p.as_str(), "T" | "True" | "TRUE" | "true"))
                {
                    return Err(cx.error(&format!("data length differs from size of matrix: [{ld} != {nr} x {nc}]")));
                }
                cx.warning(&format!("data length differs from size of matrix: [{ld} != {nr} x {nc}]"))?;
            }
        } else if ld > 1 && nrc == 0 {
            cx.warning("non-empty data for zero-extent matrix")?;
        }
    }
    if (nr as f64) * (nc as f64) > R_XLEN_T_MAX {
        return Err(cx.error("too many elements specified"));
    }
    let (nr, nc) = (nr as usize, nc as usize);
    cx.scope(|cx, s| {
        let ans = s.out(cx);
        let ansr = ans.root();
        cx.build(ans, |cx| {
            let v = vals.bind(cx);
            let n = nr * nc;
            // copyMatrix: by row, or the data recycled in order; no data:
            // NA (raw 0, list NULL)
            let src = |k: usize| -> usize {
                if byrow {
                    let (i, j) = (k % nr, k / nr);
                    (i * nc + j) % lendat
                } else {
                    k % lendat
                }
            };
            // allocMatrix's dim
            let mut a = Attrs::new();
            let dim = cx.alloc_copy(&[nr as i32, nc as i32])?.finish();
            a.set_dim(Attr { tag: cx.install(b"dim")?, value: dim.into() });
            macro_rules! plain {
                ($t:ty, $vec:expr, $na:expr) => {{
                    let xs = $vec.as_slice().unwrap();
                    let mut r = cx.alloc_vector::<$t>(n)?;
                    let dst = r.as_mut_slice();
                    if n > 0 {
                        if lendat == 0 {
                            dst.fill($na);
                        } else if lendat == 1 {
                            dst.fill(xs[0]);
                        } else if !byrow {
                            let first = lendat.min(n);
                            dst[..first].copy_from_slice(&xs[..first]);
                            let mut filled = first;
                            while filled < n {
                                let take = (n - filled).min(filled);
                                dst.copy_within(..take, filled);
                                filled += take;
                            }
                        } else if lendat >= n {
                            for i in 0..nr {
                                let row_off = i * nc;
                                for j in 0..nc {
                                    dst[j * nr + i] = xs[row_off + j];
                                }
                            }
                        } else {
                            let mut sidx = 0usize;
                            for i in 0..nr {
                                for j in 0..nc {
                                    dst[j * nr + i] = xs[sidx];
                                    sidx += 1;
                                    if sidx == lendat {
                                        sidx = 0;
                                    }
                                }
                            }
                        }
                    }
                    a.apply(cx, &mut r)?;
                    r.finish().into()
                }};
            }
            let r: Ref<'_> = match v.view() {
                View::Lgl(x) => plain!(Lgl, x, Lgl::NA),
                View::Int(x) => plain!(i32, x, NA_INTEGER),
                View::Real(x) => plain!(f64, x, NA_REAL),
                View::Cplx(x) => plain!(Rcomplex, x, Rcomplex { r: NA_REAL, i: 0.0 }),
                View::Raw(x) => plain!(u8, x, 0u8),
                View::Str(x) => {
                    let xs = x.as_slice().unwrap();
                    let mut r = cx.alloc_vector::<Char<'_>>(n)?;
                    for k in 0..n {
                        r.set(k, if lendat == 0 { cx.na_string() } else { xs[src(k)] });
                    }
                    a.apply(cx, &mut r)?;
                    r.finish().into()
                }
                View::List(x) | View::Expr(x) => {
                    let xs = x.as_slice().unwrap();
                    let mut r =
                        if v.sexptype() == EXPRSXP { cx.alloc_expression(n)? } else { cx.alloc_vector::<Ref<'_>>(n)? };
                    if lendat > 0 {
                        for k in 0..n {
                            r.set(k, xs[src(k)]);
                        }
                    }
                    a.apply(cx, &mut r)?;
                    r.finish().into()
                }
                _ => unreachable!("robigo: matrix() of a non-vector"),
            };
            Ok(r)
        })?;
        // dimnamesgets(ans, dimnames) when dimnames has elements
        let dn = args.root(4);
        let dl = dn.bind(cx).len().unwrap_or(0);
        if dn.bind(cx).sexptype() != NILSXP && dl > 0 {
            dimnamesgets(cx, ansr, dn)?;
        }
        out.set(cx, ansr.bind(cx));
        Ok(())
    })
}

const LENGTHS: Generic = Generic::builtin("lengths");

/// `.Internal(lengths(x, use.names))`: each element's length, or 1 for
/// every element of an atomic vector, with `x`'s dim and, for `use.names`,
/// its names and dimnames; a double vector when a length passes
/// `INT_MAX` (`do_lengths_long`). A classed `x` and classed elements are
/// read through their `[[` and `length` methods (`dispatch_subset2`,
/// `dispatch_xlength`).
// R: array.c:do_lengths, getElementLength, do_lengths_long
pub fn do_lengths(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("lengths").check_arity(cx, call, args)?;
    let use_names = as_logical(cx, args.get(cx, 1));
    if use_names == NA_INTEGER {
        return Err(cx.error("invalid 'use.names' value"));
    }
    let Dispatched::Default(out) = crate::coerce::dispatch_or_eval(cx, &LENGTHS, call, args, env, out)? else {
        return Ok(());
    };
    let x = args.get(cx, 0);
    let is_list = matches!(x.sexptype(), VECSXP | EXPRSXP) || x.is_s4();
    if !is_list && !matches!(x.sexptype(), NILSXP | CHARSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP) {
        return Err(cx.error("'x' must be a list or atomic vector"));
    }
    let x = args.root(0);
    let use_names = use_names != 0;
    // Allocate the result directly into `out` (like GNU R's `allocVector(INTSXP, x_len)`)
    // instead of buffering all lengths in a temporary Rust `Vec<i64>`, which would
    // double peak memory on large lists (e.g. `benchmarks/rt/mem/listgrow.R`).
    // If any element length passes `INT_MAX`, restart from scratch into a double
    // vector (`do_lengths_long` calls the methods again).
    let ans = out.root();
    let n = dispatch_xlength(cx, x, call, env)?;
    if n < 0 {
        return Err(cx.error("negative length vectors are not allowed"));
    }
    let n = n as usize;
    let mut r = cx.alloc_rooted::<i32>(n)?;
    if !is_list {
        r.as_mut_slice().fill(1);
        let c = r.cx();
        out.set(c, r.finish());
    } else {
        let c = r.cx();
        out.set(c, r.finish());
        let mut restart = false;
        for i in 0..n {
            let l = cx.scope(|cx, s| {
                let e = dispatch_subset2(cx, s, x, i, call, env)?;
                dispatch_xlength(cx, e, call, env)
            })?;
            if l > i32::MAX as i64 {
                restart = true;
                break;
            }
            // (int)x_elt_len, NA_INTEGER for a method's NA
            cx.owned_mut::<i32>(ans)?.as_mut_slice()[i] = l as i32;
        }
        if restart {
            // R: array.c:do_lengths_long
            let n = dispatch_xlength(cx, x, call, env)?;
            if n < 0 {
                return Err(cx.error("negative length vectors are not allowed"));
            }
            let n = n as usize;
            let o = ans.reset(cx);
            let r = cx.alloc_rooted::<f64>(n)?;
            let c = r.cx();
            o.set(c, r.finish());
            for i in 0..n {
                let l = cx.scope(|cx, s| {
                    let e = dispatch_subset2(cx, s, x, i, call, env)?;
                    dispatch_xlength(cx, e, call, env)
                })?;
                cx.owned_mut::<f64>(ans)?.as_mut_slice()[i] = l as f64;
            }
        }
    }
    // setAttrib(ans, R_DimSymbol, dim), then with use.names the names and
    // dimnames (a one-dimensional result's names are its dimnames:
    // namesgets, which the dimnames step then replaces)
    let x = args.root(0);
    let mut which: Vec<&[u8]> = vec![b"dim"];
    if use_names {
        which.extend([b"names".as_slice(), b"dimnames"]);
    }
    cx.scope(|cx, s| {
        for name in which {
            let v = s.out(cx);
            let vr = v.root();
            cx.build(v, |cx| Ok(crate::attrib::get_attrib(cx, x.bind(cx), name)?.unwrap_or(cx.nil())))?;
            if vr.bind(cx).sexptype() != NILSXP {
                crate::attrib::set::set_attrib(cx, ans, name, vr)?;
            }
        }
        Ok(())
    })
}

/// C's `(R_xlen_t) d` as GNU R's x86-64 builds compute it (`cvttsd2si`):
/// truncation toward zero, and `INT64_MIN` for NaN or a value outside the
/// 64-bit range (where Rust's `as` would give 0 or saturate).
fn c_double_to_xlen(d: f64) -> i64 {
    // 2^63, exactly representable
    const LIM: f64 = 9_223_372_036_854_775_808.0;
    if d.is_nan() || d >= LIM || d < -LIM { i64::MIN } else { d as i64 }
}

// R: array.c:dispatch_xlength
pub fn dispatch_xlength(cx: &mut Cx, x: Root<'_>, call: Root<'_>, rho: Root<'_>) -> RResult<i64> {
    if x.bind(cx).is_object() {
        static LENGTH: Generic = Generic::builtin("length");
        let r = cx.scope(|cx, s| {
            let a = s.args(cx, &[x.bind(cx)], None);
            let o = s.out(cx);
            let res = o.root();
            match cx.try_dispatch(&LENGTH, call, a, rho, o)? {
                Dispatched::Done => {
                    let v = res.bind(cx);
                    Ok(Some(if v.sexptype() == REALSXP {
                        // (R_xlen_t) REAL(len)[0]
                        c_double_to_xlen(v.as_vector::<f64>().unwrap().get(0))
                    } else {
                        as_integer_warn(cx, res)? as i64
                    }))
                }
                Dispatched::Default(_) => Ok(None),
            }
        })?;
        if let Some(n) = r {
            return Ok(n);
        }
    }
    match crate::builtin::length(cx, x.bind(cx)) {
        Some(n) => Ok(n as i64),
        None => Err(not_yet(cx, Some(call), "lengths() of this environment")),
    }
}

/// `dispatch_subset2(x, i, call, rho)`: element `i` of `x`, through `[[`
/// (its method, else the default) for an object, called as
/// `x[[i + 1]]` with a double index.
// R: subset.c:dispatch_subset2
fn dispatch_subset2<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    x: Root<'_>,
    i: usize,
    call: Root<'_>,
    rho: Root<'_>,
) -> RResult<Root<'s>> {
    if x.bind(cx).is_object() {
        static SUBSET2: Generic = Generic::builtin("[[");
        let idx = s.capture(cx, |cx, o| cx.build_scalar(o, (i + 1) as f64))?;
        let a = s.args(cx, &[x.bind(cx), idx.bind(cx)], None);
        let o = s.out(cx);
        let r = o.root();
        if let Dispatched::Default(o) = cx.try_dispatch(&SUBSET2, call, a, rho, o)? {
            crate::subset::do_subset2_dflt(cx, call, a, rho, o)?;
        }
        Ok(r)
    } else {
        let v = x.bind(cx).as_vector::<Ref<'_>>().expect("robigo: a list").get(i);
        Ok(s.root(cx, v))
    }
}

/// `.Internal(colSums(x, n, p, na.rm))` (`CODE` 0), `colMeans` (1),
/// `rowSums` (2), `rowMeans` (3): over the `n` by `p` matrix in `x`'s
/// first `n * p` elements, in long double (or double under the fast
/// numeric policy).
// R: array.c:do_colsum
pub fn do_colsum<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let row = [
        crate::row!("colSums", true),
        crate::row!("colMeans", true),
        crate::row!("rowSums", true),
        crate::row!("rowMeans", true),
    ][CODE as usize];
    row.check_arity(cx, call, args)?;
    // asVecSize: its errors, and -999 (or a negative size) invalid
    let size = |cx: &mut Cx, i: usize, what: &str| -> RResult<usize> {
        match crate::builtin::as_vec_size(cx, args, i)? {
            Ok(Some(k)) => Ok(k),
            Ok(None) => Err(cx.error(&format!("invalid '{what}' argument"))),
            Err(m) => Err(cx.error(m)),
        }
    };
    let n = size(cx, 1, "n")?;
    let p = size(cx, 2, "p")?;
    let narm = crate::util::as_logical(cx, args.get(cx, 3));
    if narm == i32::MIN {
        return Err(cx.error("invalid 'na.rm' argument"));
    }
    let keep_na = narm == 0;
    let x = args.get(cx, 0);
    let t = x.sexptype();
    if !matches!(t, LGLSXP | INTSXP | REALSXP | CPLXSXP) {
        return Err(cx.error("'x' must be numeric or complex"));
    }
    if (n as f64) * (p as f64) > crate::coerce::xlength(x) as f64 {
        return Err(cx.error("'x' is too short"));
    }
    if x.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "colSums() of a package ALTREP vector"));
    }
    let run_colsum = |cx: &Cx, cancel: Option<&std::sync::atomic::AtomicBool>| -> (Sums, bool) {
        let x = args.get(cx, 0);
        let data = match x.view() {
            View::Real(v) => ColData::Real(v.as_slice().unwrap()),
            View::Int(v) => ColData::Int(v.as_slice().unwrap()),
            View::Lgl(v) => ColData::Lgl(v.as_slice().unwrap()),
            View::Cplx(v) => ColData::Cplx(v.as_slice().unwrap()),
            _ => unreachable!(),
        };
        match cx.numeric_policy() {
            NumericPolicy::Exact => colsums::<LDouble, CODE>(&data, n, p, keep_na, cancel),
            NumericPolicy::Fast => colsums::<f64, CODE>(&data, n, p, keep_na, cancel),
        }
    };
    let (mut sums, cancelled) = run_colsum(cx, cx.interrupt_cancel_flag());
    if cancelled {
        cx.check_user_interrupt()?;
        sums = run_colsum(cx, None).0;
    }
    build_sums(cx, out, sums, t == CPLXSXP)
}

/// [`colsums`]' result: real parts and, for complex data, imaginary parts.
struct Sums {
    re: Vec<f64>,
    im: Vec<f64>,
}

#[inline(always)]
fn build_sums(cx: &mut Cx, out: Out<'_>, sums: Sums, cplx: bool) -> RResult<()> {
    if cplx {
        let z: Vec<Rcomplex> = sums.re.iter().zip(&sums.im).map(|(&r, &i)| Rcomplex { r, i }).collect();
        cx.build(out, |cx| Ok(cx.alloc_copy(&z)?.finish().into()))
    } else {
        cx.build(out, |cx| Ok(cx.alloc_copy(&sums.re)?.finish().into()))
    }
}

enum ColData<'a> {
    Real(&'a [f64]),
    Int(&'a [i32]),
    Lgl(&'a [Lgl]),
    Cplx(&'a [Rcomplex]),
}

/// [`do_colsum`]'s sums of `data` (`n` by `p`), accumulated in `A` (the
/// numeric policy's; GNU R's `LDOUBLE` is exact's), parallelized strictly
/// across independent outputs via `robigo_kernels::colsum`.
// R: array.c:do_colsum
#[inline(always)]
fn colsums<A: Accumulator + Send + Sync, const CODE: i32>(
    data: &ColData<'_>,
    n: usize,
    p: usize,
    keep_na: bool,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> (Sums, bool) {
    use robigo_kernels::colsum as kc;
    let mean = CODE == 1 || CODE == 3;
    let is_col = CODE <= 1;
    let out_len = if is_col { p } else { n };
    let cplx = matches!(data, ColData::Cplx(_));
    let mut re = vec![0.0f64; out_len];
    let mut im = if cplx { vec![0.0f64; out_len] } else { Vec::new() };
    let cancelled = match (is_col, data) {
        (true, ColData::Real(x)) => kc::col_sums_real::<A>(x, n, p, keep_na, mean, &mut re, cancel),
        (false, ColData::Real(x)) => kc::row_sums_real::<A>(x, n, p, keep_na, mean, &mut re, cancel),
        (true, ColData::Int(x)) => kc::col_sums_map_i32::<A, i32>(x, n, p, keep_na, mean, |v| v, &mut re, cancel),
        (false, ColData::Int(x)) => kc::row_sums_map_i32::<A, i32>(x, n, p, keep_na, mean, |v| v, &mut re, cancel),
        (true, ColData::Lgl(x)) => kc::col_sums_map_i32::<A, Lgl>(x, n, p, keep_na, mean, |l| l.0, &mut re, cancel),
        (false, ColData::Lgl(x)) => kc::row_sums_map_i32::<A, Lgl>(x, n, p, keep_na, mean, |l| l.0, &mut re, cancel),
        (true, ColData::Cplx(x)) => {
            kc::col_sums_map_cplx::<A, Rcomplex>(x, n, p, keep_na, mean, |z| (z.r, z.i), &mut re, &mut im, cancel)
        }
        (false, ColData::Cplx(x)) => {
            kc::row_sums_map_cplx::<A, Rcomplex>(x, n, p, keep_na, mean, |z| (z.r, z.i), &mut re, &mut im, cancel)
        }
    };
    (Sums { re, im }, cancelled)
}

/// `DropDims(x)`: `x` (fresh, or a copy) without its extents of length
/// one: a vector with the names of the one extent left (or, for one
/// element, of the only extent with names) when at most one remains, else
/// an array of the extents left with their dimnames and the names of both.
/// The attributes are set through `setAttrib`, as GNU R sets them.
// R: array.c:DropDims
pub fn drop_dims(cx: &mut Cx, x: Root<'_>) -> RResult<()> {
    use crate::attrib::set::set_attrib;
    use crate::attrib::{get_value, names};
    let Some(dim) = get_value(x.bind(cx), b"dim").and_then(|d| d.as_ints()).map(<[i32]>::to_vec) else {
        return Ok(());
    };
    let ndims = dim.len();
    let n = dim.iter().filter(|&&d| d != 1).count();
    if n == ndims {
        return Ok(());
    }
    cx.scope(|cx, s| {
        let dimnames = s.root(cx, get_value(x.bind(cx), b"dimnames").unwrap_or_else(|| cx.nil()));
        let nil = s.root(cx, cx.nil());
        // VECTOR_ELT(dimnames, i)
        fn elt<'g>(cx: &'g Cx, dn: Root<'_>, i: usize) -> Ref<'g> {
            match dn.bind(cx).view() {
                View::List(l) => l.get(i),
                _ => cx.nil(),
            }
        }
        if n <= 1 {
            // a vector: if it has length one it is ambiguous which dimnames
            // to use, so use one only if there is only one
            let newnames = {
                let cx = &*cx;
                if dimnames.bind(cx).sexptype() == NILSXP {
                    cx.nil()
                } else if x.bind(cx).len().unwrap_or(0) != 1 {
                    (0..ndims).find(|&i| dim[i] != 1).map_or_else(|| cx.nil(), |i| elt(cx, dimnames, i))
                } else {
                    let set: Vec<usize> = (0..ndims).filter(|&i| elt(cx, dimnames, i).sexptype() != NILSXP).collect();
                    if set.len() == 1 { elt(cx, dimnames, set[0]) } else { cx.nil() }
                }
            };
            let newnames = s.root(cx, newnames);
            set_attrib(cx, x, b"dimnames", nil)?;
            set_attrib(cx, x, b"dim", nil)?;
            return set_attrib(cx, x, b"names", newnames);
        }
        // a lower dimensional array of the n extents left
        let dnn = s.root(cx, names(dimnames.bind(cx)).unwrap_or_else(|| cx.nil()));
        let kept: Vec<usize> = (0..ndims).filter(|&i| dim[i] != 1).collect();
        let newdims = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let v: Vec<i32> = kept.iter().map(|&i| dim[i]).collect();
                Ok(cx.alloc_copy(&v)?.finish().into())
            })
        })?;
        let dim_names = get_value(x.bind(cx), b"dim").and_then(names);
        if dim_names.is_some() {
            let nms = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let d = get_value(x.bind(cx), b"dim").and_then(names).unwrap();
                    let d = d.as_vector::<Char<'_>>().unwrap();
                    let mut v = cx.alloc_vector::<Char<'_>>(kept.len())?;
                    for (k, &i) in kept.iter().enumerate() {
                        v.set(k, d.get(i));
                    }
                    Ok(v.finish().into())
                })
            })?;
            set_attrib(cx, newdims, b"names", nms)?;
        }
        let havenames =
            dimnames.bind(cx).sexptype() != NILSXP && kept.iter().any(|&i| elt(cx, dimnames, i).sexptype() != NILSXP);
        let newnames = if havenames {
            let l = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut l = cx.alloc_vector::<Ref<'_>>(kept.len())?;
                    for (k, &i) in kept.iter().enumerate() {
                        l.set(k, elt(cx, dimnames, i));
                    }
                    Ok(l.finish().into())
                })
            })?;
            if dnn.bind(cx).sexptype() != NILSXP {
                let nn = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let d = dnn.bind(cx).as_vector::<Char<'_>>();
                        let mut v = cx.alloc_vector::<Char<'_>>(kept.len())?;
                        for (k, &i) in kept.iter().enumerate() {
                            v.set(k, d.map_or_else(|| cx.blank_string(), |d| d.get(i)));
                        }
                        Ok(v.finish().into())
                    })
                })?;
                set_attrib(cx, l, b"names", nn)?;
            }
            Some(l)
        } else {
            None
        };
        set_attrib(cx, x, b"dimnames", nil)?;
        set_attrib(cx, x, b"dim", newdims)?;
        if let Some(l) = newnames {
            set_attrib(cx, x, b"dimnames", l)?;
        }
        Ok(())
    })
}

// R: array.c:do_drop
pub fn do_drop(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("drop", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    let shorten = crate::attrib::get_value(x.bind(cx), b"dim").is_some_and(|d| {
        // INTEGER(xdims): a dim is always an integer vector
        d.as_ints().is_some_and(|v| v.contains(&1))
    });
    if !shorten {
        out.set(cx, x.bind(cx));
        return Ok(());
    }
    cx.scope(|cx, s| {
        let r = if cx.referenced(x.bind(cx)) {
            // R_duplicate_attr: a duplicate here
            s.capture(cx, |cx, o| cx.duplicate(x, o))?
        } else {
            s.root(cx, x.bind(cx))
        };
        drop_dims(cx, r)?;
        out.set(cx, r.bind(cx));
        Ok(())
    })
}

// R: array.c:dim2total
pub fn dim2total(cx: &mut Cx, dims: &[i32]) -> RResult<Option<usize>> {
    if dims.is_empty() {
        return Err(cx.error("'dim' cannot be of length 0"));
    }
    let mut dn = 1f64;
    for &d in dims {
        // (NA_INTEGER is negative: tested first)
        if d == NA_INTEGER {
            return Err(cx.error("the dims contain missing values"));
        }
        if d < 0 {
            return Err(cx.error("the dims contain negative values"));
        }
        dn = if d != 0 { dn * d as f64 } else { 0.0 };
    }
    Ok((dn <= R_XLEN_T_MAX).then_some(dn as usize))
}

#[inline]
fn fill_recycled_slice<T: Copy>(dst: &mut [T], src: &[T], na: T) {
    let n = dst.len();
    if n == 0 {
        return;
    }
    let lendat = src.len();
    if lendat == 0 {
        dst.fill(na);
    } else if lendat == 1 {
        dst.fill(src[0]);
    } else {
        let first = lendat.min(n);
        dst[..first].copy_from_slice(&src[..first]);
        let mut filled = first;
        while filled < n {
            let take = (n - filled).min(filled);
            dst.copy_within(..take, filled);
            filled += take;
        }
    }
}

#[inline]
fn double_fill_within<T: Copy>(dst: &mut [T], first: usize) {
    let n = dst.len();
    let mut filled = first;
    while filled < n {
        let take = (n - filled).min(filled);
        dst.copy_within(..take, filled);
        filled += take;
    }
}

// R: array.c:do_array
pub fn do_array(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("array", true).check_arity(cx, call, args)?;
    let vals = args.root(0);
    let t = vals.bind(cx).sexptype();
    if !matches!(t, LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | EXPRSXP | VECSXP) {
        let msg = format!("'data' must be of a vector type, was '{}'", type_to_char(vals.bind(cx)));
        return Err(cx.error(&msg));
    }
    if vals.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "array() of a package ALTREP vector"));
    }
    cx.scope(|cx, s| {
        let dims = s.capture(cx, |cx, o| crate::coerce::coerce_vector(cx, args.root(1), INTSXP, o))?;
        cx.materialize(dims)?;
        let compact_vals = {
            let v = vals.bind(cx);
            v.is_compact_seq() && !v.own_is_expanded() && matches!(t, INTSXP | REALSXP)
        };
        if !compact_vals {
            cx.materialize(vals)?;
        }
        let d: Vec<i32> = match dims.bind(cx).as_ints() {
            Some(d) => d.to_vec(),
            None => return Err(not_yet(cx, Some(call), "array() with a package ALTREP 'dim'")),
        };
        let Some(nans) = dim2total(cx, &d)? else {
            return Err(cx.error("too many elements specified"));
        };
        let ans = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let v = vals.bind(cx);
                let lendat = v.len().unwrap_or(0);
                if compact_vals {
                    let (clen, first, inc) = v.compact_info();
                    if t == INTSXP {
                        let n1 = first as i32;
                        let step = inc as i32;
                        if nans == 0 {
                            return Ok(cx.alloc_vector::<i32>(0)?.finish().into());
                        } else if clen == 0 {
                            return Ok(cx.alloc_with::<i32>(nans, |_| NA_INTEGER)?.finish().into());
                        } else if clen == 1 {
                            return Ok(cx.alloc_with::<i32>(nans, |_| n1)?.finish().into());
                        } else if clen >= nans {
                            return Ok(cx
                                .alloc_with::<i32>(nans, |i| n1.wrapping_add(step.wrapping_mul(i as i32)))?
                                .finish()
                                .into());
                        } else {
                            let mut r = cx.alloc_vector::<i32>(nans)?;
                            let dst = r.as_mut_slice();
                            for (i, slot) in dst[..clen].iter_mut().enumerate() {
                                *slot = n1.wrapping_add(step.wrapping_mul(i as i32));
                            }
                            double_fill_within(dst, clen);
                            return Ok(r.finish().into());
                        }
                    } else {
                        if nans == 0 {
                            return Ok(cx.alloc_vector::<f64>(0)?.finish().into());
                        } else if clen == 0 {
                            return Ok(cx.alloc_with::<f64>(nans, |_| NA_REAL)?.finish().into());
                        } else if clen == 1 {
                            return Ok(cx.alloc_with::<f64>(nans, |_| first)?.finish().into());
                        } else if clen >= nans {
                            return Ok(cx.alloc_with::<f64>(nans, |i| first + inc * (i as f64))?.finish().into());
                        } else {
                            let mut r = cx.alloc_vector::<f64>(nans)?;
                            let dst = r.as_mut_slice();
                            for (i, slot) in dst[..clen].iter_mut().enumerate() {
                                *slot = first + inc * (i as f64);
                            }
                            double_fill_within(dst, clen);
                            return Ok(r.finish().into());
                        }
                    }
                }
                macro_rules! fill {
                    ($ty:ty, $na:expr) => {{
                        let xs = v.as_vector::<$ty>().unwrap().as_slice().unwrap();
                        let r = if nans == 0 {
                            cx.alloc_vector::<$ty>(0)?
                        } else if lendat == 0 {
                            cx.alloc_with::<$ty>(nans, |_| $na)?
                        } else if lendat == 1 {
                            let val = xs[0];
                            cx.alloc_with::<$ty>(nans, |_| val)?
                        } else if lendat >= nans {
                            cx.alloc_copy(&xs[..nans])?
                        } else {
                            let mut r = cx.alloc_vector::<$ty>(nans)?;
                            fill_recycled_slice(r.as_mut_slice(), xs, $na);
                            r
                        };
                        Ok(r.finish().into())
                    }};
                }
                match t {
                    LGLSXP => fill!(Lgl, Lgl::NA),
                    INTSXP => fill!(i32, NA_INTEGER),
                    REALSXP => fill!(f64, NA_REAL),
                    // (an NA complex here is NA_REAL + 0i)
                    CPLXSXP => fill!(Rcomplex, Rcomplex { r: NA_REAL, i: 0.0 }),
                    RAWSXP => fill!(u8, 0u8),
                    STRSXP => {
                        let xs = v.as_vector::<Char<'_>>().unwrap();
                        let mut r = cx.alloc_vector::<Char<'_>>(nans)?;
                        if lendat == 0 {
                            let na = cx.na_string();
                            for i in 0..nans {
                                r.set(i, na);
                            }
                        } else if lendat == 1 {
                            let elt = xs.get(0);
                            for i in 0..nans {
                                r.set(i, elt);
                            }
                        } else {
                            let mut sidx = 0usize;
                            for i in 0..nans {
                                r.set(i, xs.get(sidx));
                                sidx += 1;
                                if sidx == lendat {
                                    sidx = 0;
                                }
                            }
                        }
                        Ok(r.finish().into())
                    }
                    _ => {
                        let xs = v.as_vector::<Ref<'_>>().unwrap();
                        let mut r =
                            if t == EXPRSXP { cx.alloc_expression(nans)? } else { cx.alloc_vector::<Ref<'_>>(nans)? };
                        if lendat == 1 {
                            let elt = xs.get(0);
                            for i in 0..nans {
                                r.set(i, elt);
                            }
                        } else if lendat > 1 {
                            let mut sidx = 0usize;
                            for i in 0..nans {
                                r.set(i, xs.get(sidx));
                                sidx += 1;
                                if sidx == lendat {
                                    sidx = 0;
                                }
                            }
                        }
                        Ok(r.finish().into())
                    }
                }
            })
        })?;
        crate::attrib::set::dimgets(cx, ans, dims)?;
        let dn = args.root(2);
        if dn.bind(cx).sexptype() != NILSXP && crate::builtin::length_mut(cx, dn)?.unwrap_or(0) > 0 {
            dimnamesgets(cx, ans, dn)?;
        }
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

// ---- aperm, row/col, asplit --------------------------------------------------

fn translated_elt(cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<Vec<u8>> {
    let r = {
        let c = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
        crate::text::to_native(crate::coerce::text(c), cx.locale()).map(|b| b.into_owned())
    };
    r.map_err(|e| cx.error(&e.to_string()))
}

fn gather<'g>(
    cx: &'g Cx,
    x: Ref<'g>,
    n: usize,
    src: impl Fn(usize) -> usize,
) -> Result<Option<Ref<'g>>, robigo_rtcore::NeedGc> {
    macro_rules! plain {
        ($ty:ty) => {{
            let xs = x.as_vector::<$ty>().unwrap();
            Some(cx.alloc_with::<$ty>(n, |i| xs.get(src(i)))?.finish().into())
        }};
    }
    Ok(match x.sexptype() {
        LGLSXP => plain!(Lgl),
        INTSXP => plain!(i32),
        REALSXP => plain!(f64),
        CPLXSXP => plain!(Rcomplex),
        RAWSXP => plain!(u8),
        STRSXP => {
            let xs = x.as_vector::<Char<'_>>().unwrap();
            let mut r = cx.alloc_vector::<Char<'_>>(n)?;
            for i in 0..n {
                r.set(i, xs.get(src(i)));
            }
            Some(r.finish().into())
        }
        VECSXP => {
            let xs = x.as_vector::<Ref<'_>>().unwrap();
            let mut r = cx.alloc_vector::<Ref<'_>>(n)?;
            for i in 0..n {
                r.set(i, xs.get(src(i)));
            }
            Some(r.finish().into())
        }
        _ => None,
    })
}

/// Coalesced permutation plan for `do_aperm`: drops size-1 extents and merges
/// adjacent dimensions that stay adjacent in the permutation so identity
/// permutations become a single copy and e.g. `(200, 200, 100)` with `(3, 1, 2)`
/// becomes a cache-tiled 2D transpose of `(40000, 100)`.
struct ApermPlan {
    out_dims: Vec<usize>,
    perm: Vec<usize>,
    src_strides: Vec<usize>,
    out_strides: Vec<usize>,
}

fn build_aperm_plan(isa: &[i32], pp: &[usize]) -> ApermPlan {
    let mut old_to_compact = vec![None; isa.len()];
    let mut compact_dims = Vec::with_capacity(isa.len());
    for (d, &ext) in isa.iter().enumerate() {
        if ext > 1 {
            old_to_compact[d] = Some(compact_dims.len());
            compact_dims.push(ext as usize);
        }
    }
    if compact_dims.len() <= 1 {
        return ApermPlan { out_dims: Vec::new(), perm: Vec::new(), src_strides: Vec::new(), out_strides: Vec::new() };
    }
    let compact_perm: Vec<usize> = pp.iter().filter_map(|&p| old_to_compact[p]).collect();
    let mut runs: Vec<(usize, usize)> = Vec::with_capacity(compact_perm.len());
    let mut i = 0;
    while i < compact_perm.len() {
        let start = compact_perm[i];
        let mut ext = compact_dims[start];
        let mut prev = start;
        i += 1;
        while i < compact_perm.len() && compact_perm[i] == prev + 1 {
            prev = compact_perm[i];
            ext *= compact_dims[prev];
            i += 1;
        }
        runs.push((start, ext));
    }
    let k = runs.len();
    if k <= 1 {
        return ApermPlan { out_dims: Vec::new(), perm: Vec::new(), src_strides: Vec::new(), out_strides: Vec::new() };
    }
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_unstable_by_key(|&r| runs[r].0);
    let mut in_dims = vec![0usize; k];
    let mut perm = vec![0usize; k];
    for (in_axis, &run_idx) in order.iter().enumerate() {
        in_dims[in_axis] = runs[run_idx].1;
        perm[run_idx] = in_axis;
    }
    let mut in_strides = vec![1usize; k];
    for d in 1..k {
        in_strides[d] = in_strides[d - 1] * in_dims[d - 1];
    }
    let out_dims: Vec<usize> = perm.iter().map(|&p| in_dims[p]).collect();
    let src_strides: Vec<usize> = perm.iter().map(|&p| in_strides[p]).collect();
    let mut out_strides = vec![1usize; k];
    for d in 1..k {
        out_strides[d] = out_strides[d - 1] * out_dims[d - 1];
    }
    ApermPlan { out_dims, perm, src_strides, out_strides }
}

#[inline]
fn transpose_2d_slice<T: Copy>(src: &[T], dst: &mut [T], nrow: usize, ncol: usize) {
    const TILE: usize = 32;
    if nrow >= 16 && ncol >= 16 {
        let mut ii = 0;
        while ii < nrow {
            let i_end = (ii + TILE).min(nrow);
            let mut jj = 0;
            while jj < ncol {
                let j_end = (jj + TILE).min(ncol);
                for j in jj..j_end {
                    let s_col = j * nrow;
                    for i in ii..i_end {
                        dst[i * ncol + j] = src[s_col + i];
                    }
                }
                jj += TILE;
            }
            ii += TILE;
        }
    } else {
        for j in 0..ncol {
            let s_col = j * nrow;
            for i in 0..nrow {
                dst[i * ncol + j] = src[s_col + i];
            }
        }
    }
}

fn permute_plain_slice<T: Copy>(src: &[T], dst: &mut [T], plan: &ApermPlan) {
    let k = plan.out_dims.len();
    debug_assert!(k >= 2);
    if k == 2 {
        // Input is (nrow, ncol) where nrow = out_dims[1], ncol = out_dims[0].
        transpose_2d_slice(src, dst, plan.out_dims[1], plan.out_dims[0]);
        return;
    }
    if plan.perm[0] == 0 {
        // Innermost output axis has input stride 1: copy contiguous chunks.
        let chunk = plan.out_dims[0];
        let mut idx = vec![0usize; k];
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        let total = dst.len();
        while out_pos < total {
            dst[out_pos..out_pos + chunk].copy_from_slice(&src[in_pos..in_pos + chunk]);
            out_pos += chunk;
            for d in 1..k {
                if idx[d] + 1 < plan.out_dims[d] {
                    idx[d] += 1;
                    in_pos += plan.src_strides[d];
                    break;
                }
                in_pos -= idx[d] * plan.src_strides[d];
                idx[d] = 0;
            }
        }
        return;
    }
    // General N-D transpose: tile the 2D plane formed by output axis 0
    // (output stride 1, input stride s0) and output axis m where perm[m] == 0
    // (input stride 1, output stride om), driving all remaining axes with an
    // incremental odometer.
    let m = plan.perm.iter().position(|&p| p == 0).unwrap();
    let e0 = plan.out_dims[0];
    let s0 = plan.src_strides[0];
    let em = plan.out_dims[m];
    let om = plan.out_strides[m];
    let outer_axes: Vec<usize> = (1..k).filter(|&d| d != m).collect();
    let outer_dims: Vec<usize> = outer_axes.iter().map(|&d| plan.out_dims[d]).collect();
    let outer_ss: Vec<usize> = outer_axes.iter().map(|&d| plan.src_strides[d]).collect();
    let outer_os: Vec<usize> = outer_axes.iter().map(|&d| plan.out_strides[d]).collect();
    let outer_count: usize = outer_dims.iter().product();
    let mut oidx = vec![0usize; outer_axes.len()];
    let mut in_base = 0usize;
    let mut out_base = 0usize;
    const TILE: usize = 16;
    for _ in 0..outer_count {
        let mut ii0 = 0;
        while ii0 < e0 {
            let i0_end = (ii0 + TILE).min(e0);
            let mut iim = 0;
            while iim < em {
                let im_end = (iim + TILE).min(em);
                for i0 in ii0..i0_end {
                    let s_row = in_base + i0 * s0;
                    for im in iim..im_end {
                        dst[out_base + im * om + i0] = src[s_row + im];
                    }
                }
                iim += TILE;
            }
            ii0 += TILE;
        }
        for d in 0..outer_axes.len() {
            if oidx[d] + 1 < outer_dims[d] {
                oidx[d] += 1;
                in_base += outer_ss[d];
                out_base += outer_os[d];
                break;
            }
            in_base -= oidx[d] * outer_ss[d];
            out_base -= oidx[d] * outer_os[d];
            oidx[d] = 0;
        }
    }
}

fn permute_object_indices(plan: &ApermPlan, len: usize, mut write: impl FnMut(usize, usize)) {
    if plan.out_dims.is_empty() {
        for i in 0..len {
            write(i, i);
        }
        return;
    }
    let k = plan.out_dims.len();
    let e0 = plan.out_dims[0];
    let s0 = plan.src_strides[0];
    let mut idx = vec![0usize; k];
    let mut in_base = 0usize;
    let mut out_pos = 0usize;
    while out_pos < len {
        let mut in_pos = in_base;
        for _ in 0..e0 {
            write(out_pos, in_pos);
            out_pos += 1;
            in_pos += s0;
        }
        for d in 1..k {
            if idx[d] + 1 < plan.out_dims[d] {
                idx[d] += 1;
                in_base += plan.src_strides[d];
                break;
            }
            in_base -= idx[d] * plan.src_strides[d];
            idx[d] = 0;
        }
    }
}

fn aperm_alloc<'g>(
    cx: &'g Cx,
    x: Ref<'g>,
    len: usize,
    plan: &ApermPlan,
) -> Result<Option<Ref<'g>>, robigo_rtcore::NeedGc> {
    macro_rules! plain {
        ($ty:ty) => {{
            let xs = x.as_vector::<$ty>().unwrap().as_slice().unwrap();
            let r = if len == 0 {
                cx.alloc_vector::<$ty>(0)?
            } else if plan.out_dims.is_empty() {
                cx.alloc_copy(xs)?
            } else {
                let mut r = cx.alloc_vector::<$ty>(len)?;
                permute_plain_slice(xs, r.as_mut_slice(), plan);
                r
            };
            Some(r.finish().into())
        }};
    }
    Ok(match x.sexptype() {
        LGLSXP => plain!(Lgl),
        INTSXP => plain!(i32),
        REALSXP => plain!(f64),
        CPLXSXP => plain!(Rcomplex),
        RAWSXP => plain!(u8),
        STRSXP => {
            let xs = x.as_vector::<Char<'_>>().unwrap();
            let mut r = cx.alloc_vector::<Char<'_>>(len)?;
            if len > 0 {
                permute_object_indices(plan, len, |out_i, in_i| r.set(out_i, xs.get(in_i)));
            }
            Some(r.finish().into())
        }
        VECSXP => {
            let xs = x.as_vector::<Ref<'_>>().unwrap();
            let mut r = cx.alloc_vector::<Ref<'_>>(len)?;
            if len > 0 {
                permute_object_indices(plan, len, |out_i, in_i| r.set(out_i, xs.get(in_i)));
            }
            Some(r.finish().into())
        }
        _ => None,
    })
}

// R: array.c:do_aperm
pub fn do_aperm(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("aperm", true).check_arity(cx, call, args)?;
    let a = args.root(0);
    if !crate::attrib::is_array(a.bind(cx)) {
        return Err(cx.error("invalid first argument, must be an array"));
    }
    if a.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "aperm() of a package ALTREP array"));
    }
    cx.scope(|cx, s| {
        cx.materialize(a)?;
        let dimsa = s.root(cx, crate::attrib::get_value(a.bind(cx), b"dim").unwrap());
        cx.materialize(dimsa)?;
        let isa: Vec<i32> = dimsa.bind(cx).as_ints().unwrap().to_vec();
        let n = isa.len();
        // check the permutation
        let perm = args.root(1);
        let mut pp = vec![0i64; n];
        if crate::coerce::xlength(perm.bind(cx)) == 0 {
            for (i, p) in pp.iter_mut().enumerate() {
                *p = (n - 1 - i) as i64;
            }
        } else {
            // R: array.c:1738: LENGTH(perm) on a non-vector hits R_BadLongVector.
            if !crate::attrib::is_vector(perm.bind(cx)) {
                return Err(cx.error("long vectors not supported yet: array.c:1738"));
            }
            let plen = crate::coerce::xlength(perm.bind(cx));
            if plen != n {
                return Err(cx.error(&format!("'perm' is of wrong length {plen} (!= {n})")));
            }
            if perm.bind(cx).sexptype() == STRSXP {
                let no_names = || "'a' does not have named dimnames";
                let Some(dna) = crate::attrib::get_value(a.bind(cx), b"dimnames") else {
                    return Err(cx.error(no_names()));
                };
                let dna = s.root(cx, dna);
                let Some(dnna) = crate::attrib::get_value(dna.bind(cx), b"names") else {
                    return Err(cx.error(no_names()));
                };
                let dnna = s.root(cx, dnna);
                // translated as the search reaches each name, as GNU R's
                // loop does (stopping at the first match)
                for (i, p) in pp.iter_mut().enumerate() {
                    let this = translated_elt(cx, perm, i)?;
                    let mut found = None;
                    for j in 0..n {
                        if translated_elt(cx, dnna, j)? == this {
                            found = Some(j);
                            break;
                        }
                    }
                    match found {
                        Some(j) => *p = j as i64,
                        None => {
                            let msg = format!("'perm[{}]' does not match a dimension name", i + 1);
                            return Err(cx.error(&msg));
                        }
                    }
                }
            } else {
                let pi = s.capture(cx, |cx, o| crate::coerce::coerce_vector(cx, perm, INTSXP, o))?;
                cx.materialize(pi)?;
                let v = pi.bind(cx).as_ints().unwrap().to_vec();
                for (i, p) in pp.iter_mut().enumerate() {
                    // INTEGER(perm)[i] - 1: NA_INTEGER - 1 in C's int
                    *p = v[i].wrapping_sub(1) as i64;
                }
            }
        }
        let mut iip = vec![0usize; n];
        for &p in &pp {
            if p >= 0 && (p as usize) < n {
                iip[p as usize] += 1;
            } else {
                return Err(cx.error("value out of range in 'perm'"));
            }
        }
        if iip.contains(&0) {
            return Err(cx.error("invalid 'perm' argument"));
        }
        let pp: Vec<usize> = pp.iter().map(|&p| p as usize).collect();
        let isr: Vec<i32> = pp.iter().map(|&p| isa[p]).collect();
        let len = crate::coerce::xlength(a.bind(cx));
        let plan = if len > 0 {
            build_aperm_plan(&isa, &pp)
        } else {
            ApermPlan { out_dims: Vec::new(), perm: Vec::new(), src_strides: Vec::new(), out_strides: Vec::new() }
        };
        let o = s.out(cx);
        let r = o.root();
        let mut ok = true;
        cx.build(o, |cx| match aperm_alloc(cx, a.bind(cx), len, &plan)? {
            Some(v) => Ok(v),
            None => {
                ok = false;
                Ok(cx.nil())
            }
        })?;
        if !ok {
            let msg = format!("unimplemented type '{}' in 'aperm'\n", crate::util::type2char(a.bind(cx).sexptype()));
            return Err(cx.error(&msg));
        }
        // the resize
        let resize = as_logical(cx, args.get(cx, 2));
        if resize == NA_INTEGER {
            return Err(cx.error("'resize' must be TRUE or FALSE"));
        }
        if resize != 0 {
            let dimsr = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&isr)?.finish().into())))?;
            if let Some(nmdm) = crate::attrib::get_value(dimsa.bind(cx), b"names") {
                let nmdm = s.root(cx, nmdm);
                let nm = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let src = nmdm.bind(cx).as_vector::<Char<'_>>().unwrap();
                        let mut v = cx.alloc_vector::<Char<'_>>(n)?;
                        for (i, &p) in pp.iter().enumerate() {
                            v.set(i, src.get(p));
                        }
                        Ok(v.finish().into())
                    })
                })?;
                crate::attrib::set::set_attrib(cx, dimsr, b"names", nm)?;
            }
            crate::attrib::set::dimgets(cx, r, dimsr)?;
            if let Some(dna) = crate::attrib::get_value(a.bind(cx), b"dimnames") {
                let dna = s.root(cx, dna);
                let dnr = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let src = dna.bind(cx).as_vector::<Ref<'_>>().unwrap();
                        let mut v = cx.alloc_vector::<Ref<'_>>(n)?;
                        for (i, &p) in pp.iter().enumerate() {
                            v.set(i, src.get(p));
                        }
                        Ok(v.finish().into())
                    })
                })?;
                if let Some(dnna) = crate::attrib::get_value(dna.bind(cx), b"names") {
                    let dnna = s.root(cx, dnna);
                    let dnnr = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let src = dnna.bind(cx).as_vector::<Char<'_>>().unwrap();
                            let mut v = cx.alloc_vector::<Char<'_>>(n)?;
                            for (i, &p) in pp.iter().enumerate() {
                                v.set(i, src.get(p));
                            }
                            Ok(v.finish().into())
                        })
                    })?;
                    crate::attrib::set::set_attrib(cx, dnr, b"names", dnnr)?;
                }
                crate::attrib::set::set_attrib(cx, r, b"dimnames", dnr)?;
            }
        } else {
            crate::attrib::set::dimgets(cx, r, dimsa)?;
        }
        out.set(cx, r.bind(cx));
        Ok(())
    })
}

/// `.Internal(row(dim))` (`CODE` 1) and `.Internal(col(dim))` (2): the
/// integer matrix of the row or column number of each element.
// R: array.c:do_rowscols, allocMatrix
pub fn do_rowscols<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let name = if CODE == 2 { "col" } else { "row" };
    let def = if CODE == 2 { crate::row!("col", true) } else { crate::row!("row", true) };
    def.check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let d = args.root(0);
        let dim = if d.bind(cx).sexptype() == INTSXP && !crate::attrib::inherits(d.bind(cx), b"factor") {
            d
        } else {
            s.capture(cx, |cx, o| crate::coerce::coerce_vector(cx, d, INTSXP, o))?
        };
        cx.materialize(dim)?;
        if crate::coerce::xlength(dim.bind(cx)) != 2 {
            let msg = format!("a matrix-like object is required as argument to '{name}'");
            return Err(cx.error(&msg));
        }
        let (nr, nc) = {
            let v = dim.bind(cx).as_ints().unwrap();
            (v[0], v[1])
        };
        if nr < 0 || nc < 0 {
            return Err(cx.error("negative extents to matrix"));
        }
        if nr as f64 * nc as f64 > R_XLEN_T_MAX {
            return Err(cx.error("allocMatrix: too many elements specified"));
        }
        let (nr, nc) = (nr as usize, nc as usize);
        let ans = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let v = cx.alloc_with::<i32>(nr * nc, |k| {
                    if CODE == 2 { (k / nr.max(1)) as i32 + 1 } else { (k % nr.max(1)) as i32 + 1 }
                })?;
                Ok(v.finish().into())
            })
        })?;
        let dims =
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[nr as i32, nc as i32])?.finish().into())))?;
        crate::attrib::set::dimgets(cx, ans, dims)?;
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// `.Internal(asplit(x, da, dc, dna, dnc, d1, d2, drop))`: `x` (permuted by
/// base's asplit so that each piece is contiguous) cut into `d2` pieces of
/// `d1` elements, a list with dim `da` (and dimnames `dna`), each piece with
/// dim `dc` (and dimnames `dnc`) unless `drop`.
// R: array.c:do_asplit, ASPLIT_ITERATE
pub fn do_asplit(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("asplit", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "asplit() of a package ALTREP array"));
    }
    let n1 = crate::coerce::vector::as_integer_warn(cx, args.root(5))?;
    let n2 = crate::coerce::vector::as_integer_warn(cx, args.root(6))?;
    let dnc = args.root(4);
    let havednc = dnc.bind(cx).sexptype() != NILSXP && crate::coerce::xlength(dnc.bind(cx)) > 0;
    // !asLogical(drop): NA is true in C
    let keepdim = as_logical(cx, args.get(cx, 7)) == 0;
    cx.scope(|cx, s| {
        cx.materialize(x)?;
        // allocVector(VECSXP, n2): a negative (or NA) length is an error
        if n2 < 0 {
            return Err(cx.error("negative length vectors are not allowed"));
        }
        let n2 = n2 as usize;
        let y = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(n2)?.finish().into())))?;
        crate::attrib::set::dimgets(cx, y, args.root(1))?;
        let dna = args.root(3);
        if dna.bind(cx).sexptype() != NILSXP && crate::coerce::xlength(dna.bind(cx)) > 0 {
            dimnamesgets(cx, y, dna)?;
        }
        // the switch on TYPEOF(x), after y is shaped
        if !matches!(x.bind(cx).sexptype(), LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | VECSXP | RAWSXP) {
            let msg = format!("unimplemented type '{}' in 'asplit'\n", crate::util::type2char(x.bind(cx).sexptype()));
            return Err(cx.error(&msg));
        }
        // each piece's allocVector(TYPEOF(x), n1), inside the loop (none
        // when n2 is 0)
        if n2 > 0 && n1 < 0 {
            return Err(cx.error("negative length vectors are not allowed"));
        }
        let n1 = n1.max(0) as usize;
        if n1 * n2 > crate::coerce::xlength(x.bind(cx)) {
            return Err(not_yet(cx, Some(call), "asplit() past the end of 'x'"));
        }
        for i in 0..n2 {
            let e =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(gather(cx, x.bind(cx), n1, |j| i * n1 + j)?.unwrap())))?;
            if keepdim {
                crate::attrib::set::dimgets(cx, e, args.root(2))?;
                if havednc {
                    dimnamesgets(cx, e, dnc)?;
                }
            }
            // (y is fresh: no other reference sees the write)
            cx.set_vector_elt_shared(y, i, e)?;
        }
        out.set(cx, y.bind(cx));
        Ok(())
    })
}

// R: array.c:do_transpose
pub fn do_transpose(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("t.default", true).check_arity(cx, call, args)?;
    let a = args.root(0);
    let av = a.bind(cx);
    if !crate::attrib::is_vector(av) {
        return Err(cx.error("argument is not a matrix"));
    }
    if av.needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "t() of a package ALTREP vector"));
    }
    let ldim = crate::attrib::dims(av).map_or(0, |d| d.len());
    if ldim > 2 {
        return Err(cx.error("argument is not a matrix"));
    }
    if !matches!(av.sexptype(), LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | VECSXP | RAWSXP) {
        return Err(cx.error("argument is not a matrix"));
    }
    cx.materialize(a)?;
    cx.build(out, |cx| {
        let a = a.bind(cx);
        let len = a.len().unwrap();
        // (nrow, ncol, rnames, cnames, dimnames' names, any dimnames)
        let (nrow, ncol) = match crate::attrib::dims(a) {
            Some(&[r, c]) => (r as usize, c as usize),
            _ => (len, 1),
        };
        let dn = match ldim {
            0 => None,
            _ => crate::attrib::get_value(a, b"dimnames"),
        };
        let dn_list = dn.and_then(|d| match d.view() {
            View::List(l) => Some(l),
            _ => None,
        });
        let (rnames, cnames) = match (ldim, dn_list) {
            (0, _) => (crate::attrib::names(a), None),
            (1, Some(l)) => (Some(l.get(0)), None),
            (2, Some(l)) => (Some(l.get(0)), Some(l.get(1))),
            _ => (None, None),
        };
        let dnn = dn.and_then(crate::attrib::names);
        // !isNull(dimnames): the names of a vector, a 1-d or 2-d array's
        // dimnames
        let any_dimnames = if ldim == 0 { rnames.is_some() } else { dn.is_some() };
        // filling in columnwise, "accessing row-wise"
        // (the element read now, then j += nrow wrapped past len - 1)
        let order = |j: &mut usize| {
            let r = *j;
            *j += nrow;
            if len > 0 && *j > len - 1 {
                *j -= len - 1;
            }
            r
        };
        macro_rules! plain {
            ($t:ty, $v:expr) => {{
                let src = $v.as_slice().unwrap();
                let mut r = cx.alloc_vector::<$t>(len)?;
                let o = r.as_mut_slice();
                if nrow >= 16 && ncol >= 16 {
                    const TILE: usize = 16;
                    let mut ii = 0;
                    while ii < nrow {
                        let i_end = (ii + TILE).min(nrow);
                        let mut jj = 0;
                        while jj < ncol {
                            let j_end = (jj + TILE).min(ncol);
                            for j in jj..j_end {
                                let s_col = j * nrow;
                                for i in ii..i_end {
                                    o[i * ncol + j] = src[s_col + i];
                                }
                            }
                            jj += TILE;
                        }
                        ii += TILE;
                    }
                } else {
                    let mut j = 0;
                    for o in o.iter_mut() {
                        *o = src[order(&mut j)];
                    }
                }
                r
            }};
        }
        let mut at = Attrs::new();
        let dims = cx.alloc_copy(&[ncol as i32, nrow as i32])?.finish().into();
        at.install(Attr { tag: cx.sym(robigo_rtcore::RSym::Dim), value: dims });
        if any_dimnames {
            let mut d = cx.alloc_vector::<Ref<'_>>(2)?;
            d.set(0, cnames.unwrap_or(cx.nil()));
            d.set(1, rnames.unwrap_or(cx.nil()));
            if let Some(dnn) = dnn.and_then(|n| n.as_vector::<Char<'_>>()) {
                let mut nn = cx.alloc_vector::<Char<'_>>(2)?;
                nn.set(1, dnn.get(0));
                nn.set(0, if ldim == 2 { dnn.get(1) } else { cx.blank_string() });
                let mut na = Attrs::new();
                na.install(Attr { tag: cx.sym(robigo_rtcore::RSym::Names), value: nn.finish().into() });
                na.apply(cx, &mut d)?;
            }
            at.install(Attr { tag: cx.sym(robigo_rtcore::RSym::DimNames), value: d.finish().into() });
        }
        at.copy_most(a);
        macro_rules! done {
            ($r:expr) => {{
                let mut r = $r;
                at.apply(cx, &mut r)?;
                Ok(r.finish().into())
            }};
        }
        match a.view() {
            View::Lgl(v) => done!(plain!(Lgl, v)),
            View::Int(v) => done!(plain!(i32, v)),
            View::Real(v) => done!(plain!(f64, v)),
            View::Cplx(v) => done!(plain!(Rcomplex, v)),
            View::Raw(v) => done!(plain!(u8, v)),
            View::Str(v) => {
                let mut r = cx.alloc_vector::<Char<'_>>(len)?;
                let mut j = 0;
                for i in 0..len {
                    r.set(i, v.get(order(&mut j)));
                }
                done!(r)
            }
            View::List(v) => {
                let mut r = cx.alloc_vector::<Ref<'_>>(len)?;
                let mut j = 0;
                for i in 0..len {
                    r.set(i, v.get(order(&mut j)));
                }
                done!(r)
            }
            _ => unreachable!("robigo: t.default's types were checked"),
        }
    })
}

struct MatrixOps<const OP: i32>;

impl<const OP: i32> MatrixOps<OP> {
    const GENERIC: Generic = Generic::group("matrixOps", name(OP));
}

const fn name(op: i32) -> &'static str {
    match op {
        0 => "%*%",
        1 => "crossprod",
        _ => "tcrossprod",
    }
}

/// `mayHaveNaNOrInf(x, n)`: TRUE when x has a NaN or an infinity, and
/// also when two neighbours sum to one (1e308 + 1e308).
// R: array.c:mayHaveNaNOrInf
fn may_have_nan_or_inf(x: &[f64]) -> bool {
    let n = x.len();
    if n & 1 != 0 && !x[0].is_finite() {
        return true;
    }
    let mut i = n & 1;
    while i < n {
        if !(x[i] + x[i + 1]).is_finite() {
            return true;
        }
        i += 2;
    }
    false
}

// R: array.c:cmayHaveNaNOrInf
fn cmay_have_nan_or_inf(x: &[Rcomplex]) -> bool {
    let n = x.len();
    if n & 1 != 0 && (!x[0].r.is_finite() || !x[0].i.is_finite()) {
        return true;
    }
    let mut i = n & 1;
    while i < n {
        if !(x[i].r + x[i].i + x[i + 1].r + x[i + 1].i).is_finite() {
            return true;
        }
        i += 2;
    }
    false
}

/// The C99 `xij * yjk` of the simple complex loops (`CMATPROD_BODY` /
/// `CCROSSPROD_BODY` / `CTCROSSPROD_BODY`), preserving GNU R's NaN payload
/// selection and `__muldc3` infinity recovery.
// R: array.c:simple_cmatprod, simple_ccrossprod, simple_tccrossprod
#[inline]
fn cmul_matprod(a: Rcomplex, b: Rcomplex, reverse: bool) -> Rcomplex {
    // (the hardware's NaNs on x86-64, x86-64's elsewhere: robigo_numerics::sse)
    let re = hw_sub(hw_mul(a.r, b.r), hw_mul(a.i, b.i));
    let im = hw_add(hw_mul(a.r, b.i), hw_mul(a.i, b.r));
    if re.is_nan() && im.is_nan() { cmul_matprod_nonfinite(a, b, reverse) } else { Rcomplex { r: re, i: im } }
}

#[cold]
#[inline(never)]
fn cmul_matprod_nonfinite(a: Rcomplex, b: Rcomplex, reverse: bool) -> Rcomplex {
    let (mut ar, mut ai, mut br, mut bi) = (a.r, a.i, b.r, b.i);
    let products = [hw_mul(ar, br), hw_mul(ai, bi), hw_mul(ar, bi), hw_mul(ai, br)];
    let mut result = Rcomplex { r: hw_sub(products[0], products[1]), i: hw_add(products[2], products[3]) };
    if result.r.is_nan() && result.i.is_nan() {
        if reverse {
            std::mem::swap(&mut ar, &mut br);
            std::mem::swap(&mut ai, &mut bi);
        }
        let mul_b = |x: f64, y: f64| {
            if y.is_nan() { f64::from_bits(y.to_bits() | (1_u64 << 51)) } else { hw_mul(x, y) }
        };
        let ac = mul_b(ar, br);
        let bc = mul_b(ai, br);
        result.r = if ac.is_nan() { ac } else { hw_sub(ac, mul_b(ai, bi)) };
        result.i = if bc.is_nan() { bc } else { hw_add(bc, mul_b(bi, ar)) };
        let mut recover = false;
        let normalize = |v: f64| (if v.is_infinite() { 1.0_f64 } else { 0.0_f64 }).copysign(v);
        let zero_nan = |v: f64| if v.is_nan() { 0.0_f64.copysign(v) } else { v };
        if ar.is_infinite() || ai.is_infinite() {
            ar = normalize(ar);
            ai = normalize(ai);
            br = zero_nan(br);
            bi = zero_nan(bi);
            recover = true;
        }
        if br.is_infinite() || bi.is_infinite() {
            br = normalize(br);
            bi = normalize(bi);
            ar = zero_nan(ar);
            ai = zero_nan(ai);
            recover = true;
        }
        if !recover && products.iter().any(|v| v.is_infinite()) {
            ar = zero_nan(ar);
            ai = zero_nan(ai);
            br = zero_nan(br);
            bi = zero_nan(bi);
            recover = true;
        }
        if recover {
            result = Rcomplex {
                r: hw_mul(f64::INFINITY, hw_sub(hw_mul(ar, br), hw_mul(ai, bi))),
                i: hw_mul(f64::INFINITY, hw_add(hw_mul(ar, bi), hw_mul(ai, br))),
            };
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn simple(
    x: &[f64],
    y: &[f64],
    z: &mut [f64],
    (ni, nk, nj, ldz): (usize, usize, usize, usize),
    xi: impl Fn(usize, usize) -> usize,
    yi: impl Fn(usize, usize) -> usize,
) {
    for i in 0..ni {
        for k in 0..nk {
            let mut sum = 0.0;
            for j in 0..nj {
                sum = add(sum, mul(x[xi(i, j)], y[yi(j, k)]));
            }
            z[i + k * ldz] = sum;
        }
    }
}

fn csimple(
    x: &[Rcomplex],
    y: &[Rcomplex],
    z: &mut [Rcomplex],
    (ni, nk, nj, ldz): (usize, usize, usize, usize),
    reverse: bool,
    xi: impl Fn(usize, usize) -> usize,
    yi: impl Fn(usize, usize) -> usize,
) {
    for i in 0..ni {
        for k in 0..nk {
            let (mut sr, mut si) = (0.0, 0.0);
            for j in 0..nj {
                let p = cmul_matprod(x[xi(i, j)], y[yi(j, k)], reverse);
                sr = add(sr, p.r);
                si = add(si, p.i);
            }
            z[i + k * ldz] = Rcomplex { r: sr, i: si };
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MatprodMode {
    Default(NumericPolicy),
    Internal(NumericPolicy),
    Blas,
}

fn matprod_mode(cx: &mut Cx, s: robigo_rtcore::Scope<'_>) -> RResult<MatprodMode> {
    let opt = crate::options::get_option(cx, s, b"matprod")?;
    Ok(match crate::options::matprod_name(cx, opt.bind(cx)) {
        Some(b"internal") => MatprodMode::Internal(cx.numeric_policy()),
        Some(b"blas") => MatprodMode::Blas,
        _ => MatprodMode::Default(cx.numeric_policy()),
    })
}

// R: array.c:matprod, crossprod, tcrossprod (MATPROD_INTERNAL)
fn simple_matprod<A: Accumulator>(
    x: &[f64],
    y: &[f64],
    z: &mut [f64],
    (ni, nk, nj, ldz): (usize, usize, usize, usize),
    xi: impl Fn(usize, usize) -> usize,
    yi: impl Fn(usize, usize) -> usize,
) {
    for i in 0..ni {
        for k in 0..nk {
            let mut sum = A::from_f64(0.0);
            for j in 0..nj {
                sum += A::from_f64(x[xi(i, j)] * y[yi(j, k)]);
            }
            z[i + k * ldz] = sum.to_f64();
        }
    }
}

// R: array.c:cmatprod, ccrossprod, tccrossprod (MATPROD_INTERNAL)
fn csimple_matprod<A: Accumulator>(
    x: &[Rcomplex],
    y: &[Rcomplex],
    z: &mut [Rcomplex],
    (ni, nk, nj, ldz): (usize, usize, usize, usize),
    xi: impl Fn(usize, usize) -> usize,
    yi: impl Fn(usize, usize) -> usize,
) {
    use crate::kernel::complex::cmul;
    for i in 0..ni {
        for k in 0..nk {
            let mut sr = A::from_f64(0.0);
            let mut si = A::from_f64(0.0);
            for j in 0..nj {
                let p = cmul(x[xi(i, j)], y[yi(j, k)]);
                sr += A::from_f64(p.r);
                si += A::from_f64(p.i);
            }
            z[i + k * ldz] = Rcomplex { r: sr.to_f64(), i: si.to_f64() };
        }
    }
}

// R: array.c:internal_matprod, internal_crossprod, internal_tcrossprod
#[allow(clippy::too_many_arguments)]
fn internal_real<A: Accumulator>(
    op: i32,
    sym: bool,
    x: &[f64],
    nrx: usize,
    ncx: usize,
    y: &[f64],
    nry: usize,
    ncy: usize,
    z: &mut [f64],
) {
    match (op, sym) {
        (0, _) => simple_matprod::<A>(x, y, z, (nrx, ncy, ncx, nrx), |i, j| i + j * nrx, |j, k| j + k * nry),
        (1, true) => simple_matprod::<A>(x, x, z, (ncx, ncx, nrx, ncx), |i, j| j + i * nrx, |j, k| j + k * nrx),
        (1, false) => simple_matprod::<A>(x, y, z, (ncx, ncy, nrx, ncx), |i, j| j + i * nrx, |j, k| j + k * nry),
        (_, true) => simple_matprod::<A>(x, x, z, (nrx, nrx, ncx, nrx), |i, j| i + j * nrx, |j, k| k + j * nrx),
        (_, false) => simple_matprod::<A>(x, y, z, (nrx, nry, ncx, nrx), |i, j| i + j * nrx, |j, k| k + j * nry),
    }
}

// R: array.c:internal_cmatprod, internal_ccrossprod, internal_tccrossprod
#[allow(clippy::too_many_arguments)]
fn internal_complex<A: Accumulator>(
    op: i32,
    x: &[Rcomplex],
    nrx: usize,
    ncx: usize,
    y: &[Rcomplex],
    nry: usize,
    ncy: usize,
    z: &mut [Rcomplex],
) {
    match op {
        0 => csimple_matprod::<A>(x, y, z, (nrx, ncy, ncx, nrx), |i, j| i + j * nrx, |j, k| j + k * nry),
        1 => csimple_matprod::<A>(x, y, z, (ncx, ncy, nrx, ncx), |i, j| j + i * nrx, |j, k| j + k * nry),
        _ => csimple_matprod::<A>(x, y, z, (nrx, nry, ncx, nrx), |i, j| i + j * nrx, |j, k| k + j * nry),
    }
}

/// `matprod`, `crossprod`, `tcrossprod` (and `symcrossprod`,
/// `symtcrossprod` when `sym`) of double matrices into `z`.
/// Returns `true` if cancelled early via `cancel`.
// R: array.c:matprod, crossprod, tcrossprod, symcrossprod, symtcrossprod
#[allow(clippy::too_many_arguments)]
fn real_product(
    mode: MatprodMode,
    op: i32,
    sym: bool,
    x: &[f64],
    nrx: usize,
    ncx: usize,
    y: &[f64],
    nry: usize,
    ncy: usize,
    z: &mut [f64],
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> bool {
    if nrx == 0 || ncx == 0 || nry == 0 || ncy == 0 {
        // zero-extent operations should return zeroes
        z.fill(0.0);
        return false;
    }
    if let MatprodMode::Internal(policy) = mode {
        match policy {
            NumericPolicy::Exact => internal_real::<LDouble>(op, sym, x, nrx, ncx, y, nry, ncy, z),
            NumericPolicy::Fast => internal_real::<f64>(op, sym, x, nrx, ncx, y, nry, ncy, z),
        }
        return false;
    }
    let finite = mode != MatprodMode::Blas;
    let fast_policy = matches!(mode, MatprodMode::Default(NumericPolicy::Fast));
    let nonfinite = finite && (may_have_nan_or_inf(x) || (!sym && may_have_nan_or_inf(y)));
    let blas_mode = if fast_policy {
        blas::BlasMode::Fast
    } else if finite {
        blas::BlasMode::Finite
    } else {
        blas::BlasMode::Full
    };
    let dgemv = if fast_policy {
        blas::dgemv_fast
    } else if finite {
        blas::dgemv_finite
    } else {
        blas::dgemv
    };
    match (op, sym) {
        (0, _) => {
            if nonfinite {
                simple(x, y, z, (nrx, ncy, ncx, nrx), |i, j| i + j * nrx, |j, k| j + k * nry);
            } else if ncy == 1 {
                // matrix-vector or dot product
                dgemv(false, nrx, ncx, x, nrx, y, z);
            } else if nrx == 1 {
                // vector-matrix: (Y^T)(x^T)
                dgemv(true, nry, ncy, y, nry, x, z);
            } else {
                return robigo_kernels::blas::dgemm(
                    blas_mode,
                    Trans::NN,
                    nrx,
                    ncy,
                    ncx,
                    x,
                    nrx,
                    y,
                    nry,
                    z,
                    nrx,
                    cancel,
                );
            }
        }
        (1, true) => {
            let (nr, nc) = (nrx, ncx);
            if nonfinite {
                simple(x, x, z, (nc, nc, nr, nc), |i, j| j + i * nr, |j, k| j + k * nr);
            } else {
                if robigo_kernels::blas::dsyrk_upper(blas_mode, true, nc, nr, x, nr, z, nc, cancel) {
                    return true;
                }
                for i in 1..nc {
                    for j in 0..i {
                        z[i + nc * j] = z[j + nc * i];
                    }
                }
            }
        }
        (1, false) => {
            if nonfinite {
                simple(x, y, z, (ncx, ncy, nrx, ncx), |i, j| j + i * nrx, |j, k| j + k * nry);
            } else if ncy == 1 {
                dgemv(true, nrx, ncx, x, nrx, y, z);
            } else if ncx == 1 {
                // vector-matrix: (Y^T)x
                dgemv(true, nry, ncy, y, nry, x, z);
            } else {
                return robigo_kernels::blas::dgemm(
                    blas_mode,
                    Trans::TN,
                    ncx,
                    ncy,
                    nrx,
                    x,
                    nrx,
                    y,
                    nry,
                    z,
                    ncx,
                    cancel,
                );
            }
        }
        (_, true) => {
            let (nr, nc) = (nrx, ncx);
            if nonfinite {
                simple(x, x, z, (nr, nr, nc, nr), |i, j| i + j * nr, |j, k| k + j * nr);
            } else {
                if robigo_kernels::blas::dsyrk_upper(blas_mode, false, nr, nc, x, nr, z, nr, cancel) {
                    return true;
                }
                for i in 1..nr {
                    for j in 0..i {
                        z[i + nr * j] = z[j + nr * i];
                    }
                }
            }
        }
        (_, false) => {
            if nonfinite {
                simple(x, y, z, (nrx, nry, ncx, nrx), |i, j| i + j * nrx, |j, k| k + j * nry);
            } else if nry == 1 {
                dgemv(false, nrx, ncx, x, nrx, y, z);
            } else if nrx == 1 {
                // vector-matrix: Y(x^T)
                dgemv(false, nry, ncy, y, nry, x, z);
            } else {
                return robigo_kernels::blas::dgemm(
                    blas_mode,
                    Trans::NT,
                    nrx,
                    nry,
                    ncx,
                    x,
                    nrx,
                    y,
                    nry,
                    z,
                    nrx,
                    cancel,
                );
            }
        }
    }
    false
}

// R: array.c:cmatprod, ccrossprod, tccrossprod
#[allow(clippy::too_many_arguments)]
fn complex_product(
    mode: MatprodMode,
    op: i32,
    x: &[Rcomplex],
    nrx: usize,
    ncx: usize,
    y: &[Rcomplex],
    nry: usize,
    ncy: usize,
    z: &mut [Rcomplex],
) {
    if nrx == 0 || ncx == 0 || nry == 0 || ncy == 0 {
        z.fill(Rcomplex { r: 0.0, i: 0.0 });
        return;
    }
    if let MatprodMode::Internal(policy) = mode {
        match policy {
            NumericPolicy::Exact => internal_complex::<LDouble>(op, x, nrx, ncx, y, nry, ncy, z),
            NumericPolicy::Fast => internal_complex::<f64>(op, x, nrx, ncx, y, nry, ncy, z),
        }
        return;
    }
    let finite = mode != MatprodMode::Blas;
    let nonfinite = finite && (cmay_have_nan_or_inf(x) || cmay_have_nan_or_inf(y));
    let call_zgemm = |t, dims, x: &[Rcomplex], nrx, y: &[Rcomplex], nry, z: &mut [Rcomplex], ldz| {
        if finite {
            blas::zgemm_finite(t, dims, x, nrx, y, nry, z, ldz, |c| (c.r, c.i), |r, i| Rcomplex { r, i });
        } else {
            blas::zgemm(t, dims, x, nrx, y, nry, z, ldz, |c| (c.r, c.i), |r, i| Rcomplex { r, i });
        }
    };
    match op {
        0 if nonfinite => csimple(x, y, z, (nrx, ncy, ncx, nrx), false, |i, j| i + j * nrx, |j, k| j + k * nry),
        0 => call_zgemm(Trans::NN, (nrx, ncy, ncx), x, nrx, y, nry, z, nrx),
        1 if nonfinite => csimple(x, y, z, (ncx, ncy, nrx, ncx), false, |i, j| j + i * nrx, |j, k| j + k * nry),
        1 => call_zgemm(Trans::TN, (ncx, ncy, nrx), x, nrx, y, nry, z, ncx),
        _ if nonfinite => csimple(x, y, z, (nrx, nry, ncx, nrx), true, |i, j| i + j * nrx, |j, k| k + j * nry),
        _ => call_zgemm(Trans::NT, (nrx, nry, ncx), x, nrx, y, nry, z, nrx),
    }
}

/// `x %*% y` (`OP` 0), `crossprod(x, y)` (1), `tcrossprod(x, y)` (2).
// R: array.c:do_matprod
pub fn do_matprod<const OP: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    // .Primitive(); may have 1 or 2 args, but some methods have more
    let nargs = args.len().min(2);
    let min_nargs = if OP != 0 { 1 } else { 2 };
    if nargs < min_nargs {
        let s = if nargs == 1 { "" } else { "s" };
        let msg = format!("{nargs} argument{s} passed to '{}' which requires at least {min_nargs}", name(OP));
        return Err(cx.error_call(Some(call), &msg));
    }
    let x0 = args.get(cx, 0);
    let y0 = if args.len() > 1 { args.get(cx, 1) } else { cx.nil() };
    let out = if x0.is_object() || y0.is_object() {
        // Remove argument names to ensure positional matching
        let d = cx.scope(|cx, s| {
            let vals: Vec<Ref<'_>> = (0..args.len()).map(|i| args.get(cx, i)).collect();
            let plain = s.args(cx, &vals, None);
            cx.try_dispatch(&MatrixOps::<OP>::GENERIC, call, plain, env, out)
        })?;
        match d {
            Dispatched::Done => return Ok(()),
            Dispatched::Default(out) => out,
        }
    } else {
        out
    };
    // the default method
    if args.len() > 2 {
        let msg = format!("more than 2 arguments passed to default method of '{}'", name(OP));
        cx.warning_call(Some(call), &msg)?;
    }
    // y = x for crossprod(x) and tcrossprod(x); x %*% NULL is refused below
    let sym = args.len() < 2 || args.get(cx, 1).sexptype() == NILSXP;
    let (xr, yr) = (args.root(0), if sym && OP > 0 { args.root(0) } else { args.root(1) });
    let ok = |v: Ref<'_>| is_numeric(v) || v.sexptype() == CPLXSXP;
    if !ok(xr.bind(cx)) || !ok(yr.bind(cx)) {
        return Err(cx.error_call(Some(call), "requires numeric/complex matrix/vector arguments"));
    }
    if xr.bind(cx).needs_rooted_altrep() || yr.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), &format!("{}() of a package ALTREP vector", name(OP))));
    }
    let shape = |v: Ref<'_>| attrib::dims(v).map(|d| d.to_vec()).unwrap_or_default();
    let (xdims, ydims) = (shape(xr.bind(cx)), shape(yr.bind(cx)));
    let (ldx, ldy) = (xdims.len(), ydims.len());
    let (lx, ly) = (xr.bind(cx).len().unwrap(), yr.bind(cx).len().unwrap());
    let (nrx, ncx, nry, ncy) = dims(OP, &xdims, &ydims, lx, ly);
    match OP {
        // primitive, so use call
        0 if ncx != nry => return Err(cx.error_call(Some(call), "non-conformable arguments")),
        1 if nrx != nry => return Err(cx.error("non-conformable arguments")),
        2 if ncx != ncy => return Err(cx.error("non-conformable arguments")),
        _ => {}
    }
    let complex = args.get(cx, 0).sexptype() == CPLXSXP || (args.len() > 1 && args.get(cx, 1).sexptype() == CPLXSXP);
    let mode = if complex { CPLXSXP } else { REALSXP };
    cx.scope(|cx, s| {
        let x = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, xr, mode, o))?;
        let y = if sym { x } else { s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, yr, mode, o))? };
        cx.materialize(x)?;
        cx.materialize(y)?;
        let (ar, ac) = match OP {
            0 => (nrx, ncy),
            1 => (ncx, ncy),
            _ => (nrx, nry),
        };
        if (ar as f64) * (ac as f64) > R_XLEN_T_MAX {
            return Err(cx.error("allocMatrix: too many elements specified"));
        }
        let mode = matprod_mode(cx, s)?;
        let slot = out.root();
        let mut out = out;
        let mut cancel = cx.interrupt_cancel_flag();
        loop {
            let cancelled = cx.build_with(out, |cx| {
                let (xv, yv) = (x.bind(cx), y.bind(cx));
                let mut a = Attrs::new();
                let d = cx.alloc_copy(&[ar as i32, ac as i32])?.finish().into();
                a.install(Attr { tag: cx.sym(RSym::Dim), value: d });
                if let Some(dn) = dimnames(cx, OP, sym, xv, yv, (ldx, ldy, ncx, nry))? {
                    a.install(Attr { tag: cx.sym(RSym::DimNames), value: dn });
                }
                match (xv.view(), yv.view()) {
                    (View::Real(xs), View::Real(ys)) => {
                        let mut r = cx.alloc_vector::<f64>(ar * ac)?;
                        let (xs, ys) = (xs.as_slice().unwrap(), ys.as_slice().unwrap());
                        let c = real_product(
                            mode,
                            OP,
                            sym && OP != 0,
                            xs,
                            nrx,
                            ncx,
                            ys,
                            nry,
                            ncy,
                            r.as_mut_slice(),
                            cancel,
                        );
                        a.apply(cx, &mut r)?;
                        Ok(Built::done(r.finish()).with(c))
                    }
                    (View::Cplx(xs), View::Cplx(ys)) => {
                        let mut r = cx.alloc_vector::<Rcomplex>(ar * ac)?;
                        let (xs, ys) = (xs.as_slice().unwrap(), ys.as_slice().unwrap());
                        complex_product(mode, OP, xs, nrx, ncx, ys, nry, ncy, r.as_mut_slice());
                        a.apply(cx, &mut r)?;
                        Ok(Built::done(r.finish()).with(false))
                    }
                    _ => unreachable!("robigo: matprod's operands were coerced"),
                }
            })?;
            if !cancelled {
                return Ok(());
            }
            cx.check_user_interrupt()?;
            out = slot.reset(cx);
            cancel = None;
        }
    })
}

/// The extents do_matprod gives x and y: (nrx, ncx, nry, ncy), a vector
/// taking the shape that makes the product conformable where GNU R lets it.
// R: array.c:do_matprod
fn dims(op: i32, xd: &[i32], yd: &[i32], lx: usize, ly: usize) -> (usize, usize, usize, usize) {
    let d = |v: &[i32], i: usize| v[i] as usize;
    if xd.len() != 2 && yd.len() != 2 {
        // x and y non-matrices; for crossprod, allow two cases: n x n ==>
        // (1,n) x (n,1); 1 x n = (n, 1) x (1, n)
        if op == 1 && lx == 1 {
            (1, 1, 1, ly)
        } else {
            let (mut nry, mut ncy) = (ly, 1);
            if op == 0 {
                let ncx = lx;
                if ncx == 1 {
                    // y as row vector
                    ncy = nry;
                    nry = 1;
                }
                (1, ncx, nry, ncy)
            } else {
                (lx, 1, nry, ncy)
            }
        }
    } else if xd.len() != 2 {
        // x not a matrix
        let (nry, ncy) = (d(yd, 0), d(yd, 1));
        let (mut nrx, mut ncx) = (0, 0);
        match op {
            0 => {
                if lx == nry {
                    (nrx, ncx) = (1, nry);
                } else if nry == 1 {
                    (nrx, ncx) = (lx, 1);
                }
            }
            1 => {
                if lx == nry {
                    (nrx, ncx) = (nry, 1);
                }
            }
            _ => {
                if lx == ncy {
                    (nrx, ncx) = (1, ncy);
                } else if ncy == 1 {
                    (nrx, ncx) = (lx, 1);
                }
            }
        }
        (nrx, ncx, nry, ncy)
    } else if yd.len() != 2 {
        // y not a matrix
        let (nrx, ncx) = (d(xd, 0), d(xd, 1));
        let (mut nry, mut ncy) = (0, 0);
        match op {
            0 => {
                if ly == ncx {
                    (nry, ncy) = (ncx, 1);
                } else if ncx == 1 {
                    (nry, ncy) = (1, ly);
                }
            }
            1 => {
                if ly == nrx {
                    (nry, ncy) = (nrx, 1);
                } else if nrx == 1 {
                    (nry, ncy) = (1, ly);
                }
            }
            _ => {
                if nrx == 1 {
                    (nry, ncy) = (1, ly);
                } else {
                    (nry, ncy) = (ly, 1);
                }
            }
        }
        (nrx, ncx, nry, ncy)
    } else {
        (d(xd, 0), d(xd, 1), d(yd, 0), d(yd, 1))
    }
}

/// The product's dimnames (`ALLOC_DIMNAMES_NAMES`, `YDIMS_ET_CETERA`,
/// `SET_DIMNAMES_NAMES`): None when both would be NULL. `x` and `y` are
/// the coerced operands (coerceVector keeps their attributes).
// R: array.c:do_matprod
fn dimnames<'g>(
    cx: &'g Cx,
    op: i32,
    sym: bool,
    x: Ref<'g>,
    y: Ref<'g>,
    (ldx, ldy, ncx, nry): (usize, usize, usize, usize),
) -> Result<Option<Ref<'g>>, robigo_rtcore::NeedGc> {
    let xdims = attrib::get_value(x, b"dimnames");
    let ydims = if sym && op != 0 { xdims } else { attrib::get_value(y, b"dimnames") };
    if xdims.is_none() && ydims.is_none() {
        return Ok(None);
    }
    let elt = |dn: Ref<'g>, i: usize| match dn.view() {
        View::List(l) if i < l.len() => l.get(i),
        _ => cx.nil(),
    };
    let nm = |dn: Ref<'g>, i: usize| -> Option<Char<'g>> {
        attrib::names(dn).and_then(|n| n.as_vector::<Char<'g>>()).map(|n| n.get(i))
    };
    let (mut d0, mut d1) = (cx.nil(), cx.nil());
    let (mut n0, mut n1): (Option<Char<'g>>, Option<Char<'g>>) = (None, None);
    let (mut dnx, mut dny) = (false, false);
    if let Some(xd) = xdims {
        let pick = match op {
            0 if ldx == 2 || ncx == 1 => Some(0),
            1 if ldx == 2 => Some(1),
            2 if ldx == 2 => Some(0),
            _ => None,
        };
        if let Some(i) = pick {
            d0 = elt(xd, i);
            if attrib::names(xd).is_some() {
                dnx = true;
                n0 = nm(xd, i);
            }
        }
    }
    if let Some(yd) = ydims {
        let pick = match op {
            2 if ldy == 2 => Some(0),
            2 => None,
            _ if ldy == 2 => Some(1),
            _ if nry == 1 => Some(0),
            _ => None,
        };
        if let Some(i) = pick {
            d1 = elt(yd, i);
            if attrib::names(yd).is_some() {
                dny = true;
                n1 = nm(yd, i);
            }
        }
    }
    if d0.sexptype() == NILSXP && d1.sexptype() == NILSXP {
        return Ok(None);
    }
    let mut dn = cx.alloc_vector::<Ref<'g>>(2)?;
    dn.set(0, d0);
    dn.set(1, d1);
    if dnx || dny {
        let mut names = cx.alloc_vector::<Char<'g>>(2)?;
        names.set(0, n0.unwrap_or(cx.blank_string()));
        names.set(1, n1.unwrap_or(cx.blank_string()));
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
        a.apply(cx, &mut dn)?;
    }
    Ok(Some(dn.finish().into()))
}

// R: util.c:nrows
fn nrows_of(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    let r = x.bind(cx);
    if attrib::is_vector(r) || matches!(r.sexptype(), NILSXP | LISTSXP) {
        if let Some(d) = attrib::dims(r)
            && !d.is_empty()
        {
            return Ok(d[0]);
        }
        return Ok(r.len().unwrap_or(0) as i32);
    }
    Err(cx.error("object is not a matrix"))
}

// R: util.c:ncols
fn ncols_of(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    let r = x.bind(cx);
    if attrib::is_vector(r) || matches!(r.sexptype(), NILSXP | LISTSXP) {
        if let Some(d) = attrib::dims(r) {
            return Ok(if d.len() >= 2 { d[1] } else { 1 });
        }
        return Ok(1);
    }
    Err(cx.error("object is not a matrix"))
}

// R: array.c:do_diag
pub fn do_diag(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("diag").check_arity(cx, call, args)?;
    let x = args.root(0);
    let nr = as_integer_warn(cx, args.root(1))?;
    if nr == NA_INTEGER {
        return Err(cx.error("invalid 'nrow' value (too large or NA)"));
    }
    if nr < 0 {
        return Err(cx.error("invalid 'nrow' value (< 0)"));
    }
    let nc = as_integer_warn(cx, args.root(2))?;
    if nc == NA_INTEGER {
        return Err(cx.error("invalid 'ncol' value (too large or NA)"));
    }
    if nc < 0 {
        return Err(cx.error("invalid 'ncol' value (< 0)"));
    }
    let mn = nr.min(nc) as usize;
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "diag() of an ALTREP vector"));
    }
    let xlen = x.bind(cx).len().unwrap_or(0);
    if mn > 0 && xlen == 0 {
        return Err(cx.error("'x' must have positive length"));
    }
    if (nr as f64) * (nc as f64) > R_XLEN_T_MAX {
        return Err(cx.error("too many elements specified"));
    }
    let (nr_u, nc_u) = (nr as usize, nc as usize);
    let total = nr_u * nc_u;
    let ans_root = out.root();
    cx.scope(|cx, s| {
        let x_use = match x.bind(cx).sexptype() {
            REALSXP | CPLXSXP | INTSXP | LGLSXP | RAWSXP => x,
            _ => s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, x, REALSXP, o))?,
        };
        let nx = x_use.bind(cx).len().unwrap_or(0);
        match x_use.bind(cx).sexptype() {
            REALSXP => {
                let mut r = cx.alloc_rooted::<f64>(total)?;
                r.as_mut_slice().fill(0.0);
                for i in 0..mn {
                    let v = x_use.bind(r.cx()).as_vector::<f64>().unwrap().get(i % nx);
                    r.as_mut_slice()[i * (nr_u + 1)] = v;
                }
                let c = r.cx();
                out.set(c, r.finish());
            }
            CPLXSXP => {
                let mut r = cx.alloc_rooted::<Rcomplex>(total)?;
                r.as_mut_slice().fill(Rcomplex { r: 0.0, i: 0.0 });
                for i in 0..mn {
                    let v = x_use.bind(r.cx()).as_vector::<Rcomplex>().unwrap().get(i % nx);
                    r.as_mut_slice()[i * (nr_u + 1)] = v;
                }
                let c = r.cx();
                out.set(c, r.finish());
            }
            INTSXP => {
                let mut r = cx.alloc_rooted::<i32>(total)?;
                r.as_mut_slice().fill(0);
                for i in 0..mn {
                    let v = x_use.bind(r.cx()).as_vector::<i32>().unwrap().get(i % nx);
                    r.as_mut_slice()[i * (nr_u + 1)] = v;
                }
                let c = r.cx();
                out.set(c, r.finish());
            }
            LGLSXP => {
                let mut r = cx.alloc_rooted::<Lgl>(total)?;
                r.as_mut_slice().fill(Lgl(0));
                for i in 0..mn {
                    let v = x_use.bind(r.cx()).as_vector::<Lgl>().unwrap().get(i % nx);
                    r.as_mut_slice()[i * (nr_u + 1)] = v;
                }
                let c = r.cx();
                out.set(c, r.finish());
            }
            RAWSXP => {
                let mut r = cx.alloc_rooted::<u8>(total)?;
                r.as_mut_slice().fill(0);
                for i in 0..mn {
                    let v = x_use.bind(r.cx()).as_vector::<u8>().unwrap().get(i % nx);
                    r.as_mut_slice()[i * (nr_u + 1)] = v;
                }
                let c = r.cx();
                out.set(c, r.finish());
            }
            _ => unreachable!("diag coerces every other type to REALSXP"),
        }
        let dim = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[nr, nc])?.finish().into())))?;
        crate::attrib::set::set_attrib(cx, ans_root, b"dim", dim)
    })
}

// reference BLAS: dtrsm.f (unblocked panel / fallback solver)
#[allow(clippy::too_many_arguments)]
fn dtrsm_left_scalar(upper: bool, trans: bool, k: usize, ncb: usize, a: &[f64], lda: usize, b: &mut [f64], ldb: usize) {
    for j in 0..ncb {
        let col = &mut b[j * ldb..j * ldb + k];
        if !trans {
            if upper {
                for kk in (0..k).rev() {
                    if col[kk] != 0.0 {
                        let a_col = &a[kk * lda..kk * lda + kk + 1];
                        col[kk] /= a_col[kk];
                        let t = col[kk];
                        for (ci, &ai) in col[..kk].iter_mut().zip(&a_col[..kk]) {
                            *ci -= t * ai;
                        }
                    }
                }
            } else {
                for kk in 0..k {
                    if col[kk] != 0.0 {
                        let a_col = &a[kk * lda..kk * lda + k];
                        col[kk] /= a_col[kk];
                        let t = col[kk];
                        for (ci, &ai) in col[kk + 1..k].iter_mut().zip(&a_col[kk + 1..k]) {
                            *ci -= t * ai;
                        }
                    }
                }
            }
        } else if upper {
            for ii in 0..k {
                let a_col = &a[ii * lda..ii * lda + ii + 1];
                let mut temp = col[ii];
                for (&ak, &ck) in a_col[..ii].iter().zip(&col[..ii]) {
                    temp -= ak * ck;
                }
                col[ii] = temp / a_col[ii];
            }
        } else {
            for ii in (0..k).rev() {
                let a_col = &a[ii * lda..ii * lda + k];
                let mut temp = col[ii];
                for (&ak, &ck) in a_col[ii + 1..k].iter().zip(&col[ii + 1..k]) {
                    temp -= ak * ck;
                }
                col[ii] = temp / a_col[ii];
            }
        }
    }
}

/// Whether all entries in the active `k x k` triangle of `a` (leading
/// dimension `lda`) are finite. Never reads the unused triangle.
fn dtrsm_tri_is_finite(upper: bool, k: usize, a: &[f64], lda: usize) -> bool {
    let mut ok = true;
    if upper {
        for j in 0..k {
            let col = &a[j * lda..j * lda + j + 1];
            ok &= col.iter().fold(true, |acc, &v| acc & v.is_finite());
        }
    } else {
        for j in 0..k {
            let col = &a[j * lda + j..j * lda + k];
            ok &= col.iter().fold(true, |acc, &v| acc & v.is_finite());
        }
    }
    ok
}

/// Blocked Level-3 `dtrsm_left` backed by `robigo_kernels::blas::dgemm`.
/// Only called when the active triangle of `a` and all entries of `b` are
/// finite; never reads the unused triangle of `a`. Returns `true` if cancelled.
#[allow(clippy::too_many_arguments)]
fn dtrsm_left_blocked(
    upper: bool,
    trans: bool,
    k: usize,
    ncb: usize,
    a: &[f64],
    lda: usize,
    b: &mut [f64],
    ldb: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> bool {
    const NB: usize = 64;
    let mut tmp = vec![0.0f64; k.saturating_sub(NB) * ncb];
    let sub_rows = |b: &mut [f64], row_off: usize, nrows: usize, tmp_slice: &[f64]| {
        for j in 0..ncb {
            let bj = &mut b[j * ldb + row_off..j * ldb + row_off + nrows];
            let tj = &tmp_slice[j * nrows..j * nrows + nrows];
            for (bv, &tv) in bj.iter_mut().zip(tj) {
                *bv -= tv;
            }
        }
    };
    if !trans && upper {
        let mut end = k;
        while end > 0 {
            let bi = end.saturating_sub(NB);
            let bs = end - bi;
            dtrsm_left_scalar(true, false, bs, ncb, &a[bi + bi * lda..], lda, &mut b[bi..], ldb);
            if bi > 0 {
                let tmp_slice = &mut tmp[..bi * ncb];
                if robigo_kernels::blas::dgemm(
                    blas::BlasMode::Finite,
                    Trans::NN,
                    bi,
                    ncb,
                    bs,
                    &a[bi * lda..],
                    lda,
                    &b[bi..],
                    ldb,
                    tmp_slice,
                    bi,
                    cancel,
                ) {
                    return true;
                }
                sub_rows(b, 0, bi, tmp_slice);
            }
            end = bi;
        }
    } else if !trans {
        // !trans && !upper: forward block substitution
        let mut bi = 0;
        while bi < k {
            let bs = (k - bi).min(NB);
            let next = bi + bs;
            dtrsm_left_scalar(false, false, bs, ncb, &a[bi + bi * lda..], lda, &mut b[bi..], ldb);
            let rem = k - next;
            if rem > 0 {
                let tmp_slice = &mut tmp[..rem * ncb];
                if robigo_kernels::blas::dgemm(
                    blas::BlasMode::Finite,
                    Trans::NN,
                    rem,
                    ncb,
                    bs,
                    &a[next + bi * lda..],
                    lda,
                    &b[bi..],
                    ldb,
                    tmp_slice,
                    rem,
                    cancel,
                ) {
                    return true;
                }
                sub_rows(b, next, rem, tmp_slice);
            }
            bi = next;
        }
    } else if upper {
        // trans && upper: U^T * X = B, forward block substitution
        let mut bi = 0;
        while bi < k {
            let bs = (k - bi).min(NB);
            let next = bi + bs;
            dtrsm_left_scalar(true, true, bs, ncb, &a[bi + bi * lda..], lda, &mut b[bi..], ldb);
            let rem = k - next;
            if rem > 0 {
                let tmp_slice = &mut tmp[..rem * ncb];
                if robigo_kernels::blas::dgemm(
                    blas::BlasMode::Finite,
                    Trans::TN,
                    rem,
                    ncb,
                    bs,
                    &a[bi + next * lda..],
                    lda,
                    &b[bi..],
                    ldb,
                    tmp_slice,
                    rem,
                    cancel,
                ) {
                    return true;
                }
                sub_rows(b, next, rem, tmp_slice);
            }
            bi = next;
        }
    } else {
        // trans && !upper: L^T * X = B, backward block substitution
        let mut end = k;
        while end > 0 {
            let bi = end.saturating_sub(NB);
            let bs = end - bi;
            dtrsm_left_scalar(false, true, bs, ncb, &a[bi + bi * lda..], lda, &mut b[bi..], ldb);
            if bi > 0 {
                let tmp_slice = &mut tmp[..bi * ncb];
                if robigo_kernels::blas::dgemm(
                    blas::BlasMode::Finite,
                    Trans::TN,
                    bi,
                    ncb,
                    bs,
                    &a[bi..],
                    lda,
                    &b[bi..],
                    ldb,
                    tmp_slice,
                    bi,
                    cancel,
                ) {
                    return true;
                }
                sub_rows(b, 0, bi, tmp_slice);
            }
            end = bi;
        }
    }
    false
}

#[inline]
fn copy_b_prefix(dst: &mut [f64], bb: &[f64], k: usize, nrb: usize, ncb: usize) {
    if k == nrb {
        dst.copy_from_slice(&bb[..k * ncb]);
    } else {
        for j in 0..ncb {
            dst[j * k..(j + 1) * k].copy_from_slice(&bb[j * nrb..j * nrb + k]);
        }
    }
}

// R: array.c:do_backsolve
pub fn do_backsolve(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("backsolve").check_arity(cx, call, args)?;
    let r = args.root(0);
    let b = args.root(1);
    let nrr = nrows_of(cx, r)?;
    let ncr = ncols_of(cx, r)?;
    let nrb = nrows_of(cx, b)?;
    let ncb = ncols_of(cx, b)?;
    let k = as_integer_warn(cx, args.root(2))?;
    if k == NA_INTEGER || k <= 0 || k > nrr || k > ncr || k > nrb {
        return Err(cx.error("invalid 'k' argument"));
    }
    let upper = as_logical(cx, args.get(cx, 3));
    if upper == NA_INTEGER {
        return Err(cx.error("invalid 'upper.tri' argument"));
    }
    let trans = as_logical(cx, args.get(cx, 4));
    if trans == NA_INTEGER {
        return Err(cx.error("invalid 'transpose' argument"));
    }
    if r.bind(cx).needs_rooted_altrep() || b.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "backsolve() of an ALTREP vector"));
    }
    let (nrr_u, nrb_u, ncb_u, k_u) = (nrr as usize, nrb as usize, ncb.max(0) as usize, k as usize);
    let (upper_b, trans_b) = (upper != 0, trans != 0);
    cx.scope(|cx, s| {
        cx.materialize(r)?;
        cx.materialize(b)?;
        let r_real = if r.bind(cx).sexptype() == REALSXP {
            r
        } else {
            s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, r, REALSXP, o))?
        };
        let b_real = if b.bind(cx).sexptype() == REALSXP {
            b
        } else {
            s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, b, REALSXP, o))?
        };
        {
            let rr = r_real.bind(cx).as_vector::<f64>().unwrap().as_slice().unwrap();
            let incr = nrr_u + 1;
            for i in 0..k_u {
                if rr[i * incr] == 0.0 {
                    return Err(
                        cx.error(&format!("singular matrix in 'backsolve'. First zero in diagonal [{}]", i + 1))
                    );
                }
            }
        }
        let slot = out.root();
        let mut out = out;
        let mut cancel = cx.interrupt_cancel_flag();
        loop {
            let cancelled = cx.build_with(out, |cx| {
                let rr = r_real.bind(cx).as_vector::<f64>().unwrap().as_slice().unwrap();
                let bb = b_real.bind(cx).as_vector::<f64>().unwrap().as_slice().unwrap();
                let mut a = Attrs::new();
                let dim = cx.alloc_copy(&[k, ncb])?.finish().into();
                a.install(Attr { tag: cx.sym(RSym::Dim), value: dim });
                let mut ans = if k_u > 0 && ncb_u > 0 && k_u == nrb_u {
                    cx.alloc_copy(&bb[..k_u * ncb_u])?
                } else {
                    let mut v = cx.alloc_vector::<f64>(k_u * ncb_u)?;
                    if k_u > 0 && ncb_u > 0 {
                        copy_b_prefix(v.as_mut_slice(), bb, k_u, nrb_u, ncb_u);
                    }
                    v
                };
                let mut c = false;
                if k_u > 0 && ncb_u > 0 {
                    let ans_s = ans.as_mut_slice();
                    let use_blocked = k_u >= 64
                        && ncb_u >= 4
                        && ans_s.iter().fold(true, |acc, &v| acc & v.is_finite())
                        && dtrsm_tri_is_finite(upper_b, k_u, rr, nrr_u);
                    if use_blocked {
                        c = dtrsm_left_blocked(upper_b, trans_b, k_u, ncb_u, rr, nrr_u, ans_s, k_u, cancel);
                        // Guard against intermediate overflow to Inf/NaN where
                        // reference dtrsm's `col[kk] != 0.0` guard matters.
                        if !c && !ans_s.iter().fold(true, |acc, &v| acc & v.is_finite()) {
                            copy_b_prefix(ans_s, bb, k_u, nrb_u, ncb_u);
                            dtrsm_left_scalar(upper_b, trans_b, k_u, ncb_u, rr, nrr_u, ans_s, k_u);
                        }
                    } else {
                        dtrsm_left_scalar(upper_b, trans_b, k_u, ncb_u, rr, nrr_u, ans_s, k_u);
                    }
                }
                a.apply(cx, &mut ans)?;
                Ok(Built::done(ans.finish()).with(c))
            })?;
            if !cancelled {
                return Ok(());
            }
            cx.check_user_interrupt()?;
            out = slot.reset(cx);
            cancel = None;
        }
    })
}

// R: array.c:do_maxcol, appl/maxcol.c:R_max_col
pub fn do_maxcol(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("max.col").check_arity(cx, call, args)?;
    let m = args.root(0);
    let method = as_integer_warn(cx, args.root(1))?;
    let nr = nrows_of(cx, m)?;
    let nc = ncols_of(cx, m)?;
    if m.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "max.col() of an ALTREP vector"));
    }
    let (nr_u, nc_u) = (nr.max(0) as usize, nc.max(0) as usize);
    let mat = cx.scope(|cx, s| {
        cx.materialize(m)?;
        let m_real = if m.bind(cx).sexptype() == REALSXP {
            m
        } else {
            s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, m, REALSXP, o))?
        };
        Ok(m_real.bind(cx).as_vector::<f64>().unwrap().as_slice().unwrap().to_vec())
    })?;
    const RELTOL: f64 = 1e-5;
    let do_rand = method == 1;
    let mut used_random = false;
    let mut maxes = vec![0i32; nr_u];
    for (r, slot) in maxes.iter_mut().enumerate() {
        let mut large: f64 = 0.0;
        let mut isna = true;
        for c in 0..nc_u {
            let a = mat[r + c * nr_u];
            if a.is_nan() {
                isna = true;
                break;
            } else if isna {
                isna = false;
            }
            if !a.is_finite() {
                continue;
            }
            if do_rand {
                large = large.max(a.abs());
            }
        }
        if isna {
            *slot = NA_INTEGER;
            continue;
        }
        let mut best = 0usize;
        let mut a = mat[r];
        if do_rand {
            let tol = RELTOL * large;
            let mut ntie = 1i32;
            for c in 1..nc_u {
                let b = mat[r + c * nr_u];
                if b > a + tol {
                    a = b;
                    best = c;
                    ntie = 1;
                } else if b >= a - tol {
                    ntie += 1;
                    if !used_random {
                        crate::rng::get_rng_state(cx)?;
                        used_random = true;
                    }
                    if (ntie as f64) * crate::rng::unif_rand(cx)? < 1.0 {
                        best = c;
                    }
                }
            }
        } else if method == 2 {
            for c in 1..nc_u {
                let b = mat[r + c * nr_u];
                if a < b {
                    a = b;
                    best = c;
                }
            }
        } else if method == 3 {
            for c in 1..nc_u {
                let b = mat[r + c * nr_u];
                if a <= b {
                    a = b;
                    best = c;
                }
            }
        } else {
            return Err(cx.error("invalid 'ties_meth' {should not happen}"));
        }
        *slot = (best + 1) as i32;
    }
    if used_random {
        crate::rng::put_rng_state(cx)?;
    }
    let mut r = cx.alloc_rooted::<i32>(nr_u)?;
    r.as_mut_slice().copy_from_slice(&maxes);
    let c = r.cx();
    out.set(c, r.finish());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiled_row_sums_and_means_match_exact_per_row_order() {
        let n = 2500usize; // crosses 3 tiles of 1024 rows
        let p = 17usize;
        let na = robigo_numerics::NA_REAL;
        let mut real = Vec::with_capacity(n * p);
        for j in 0..p {
            for i in 0..n {
                if (i + j) % 97 == 0 {
                    real.push(na);
                } else {
                    // Non-power-of-two fractions sensitive to accumulation order.
                    real.push(((i as f64) * 0.1 + (j as f64) * 0.3).sin() * 1e3 + 1e-7 * ((i ^ j) as f64));
                }
            }
        }
        let data = ColData::Real(&real);
        for keep_na in [true, false] {
            let (got_sum, _) = colsums::<LDouble, 2>(&data, n, p, keep_na, None);
            let (got_mean, _) = colsums::<LDouble, 3>(&data, n, p, keep_na, None);
            for i in 0..n {
                let mut acc = LDouble::ZERO;
                let mut cnt = 0usize;
                for j in 0..p {
                    let v = real[n * j + i];
                    if keep_na {
                        acc += v;
                    } else if !v.is_nan() {
                        acc += v;
                        cnt += 1;
                    }
                }
                assert_eq!(got_sum.re[i].to_bits(), acc.to_f64().to_bits(), "rowSum mismatch row {i}");
                let d = if keep_na { p as f64 } else { cnt as f64 };
                let exp_mean = (acc / LDouble::from_f64(d)).to_f64();
                assert_eq!(got_mean.re[i].to_bits(), exp_mean.to_bits(), "rowMean mismatch row {i}");
            }
        }
    }
}
