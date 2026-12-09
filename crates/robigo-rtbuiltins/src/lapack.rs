//! `src/modules/lapack/Lapack.c`: GNU R 4.6.2's LAPACK `.Internal`s,
//! ported in safe Rust (`#![forbid(unsafe_code)]`) over `robigo_rtcore::lapack`.

use crate::attrib::{self, Attr, Attrs};
use crate::coerce::vector::{as_integer_warn, as_real_warn, coerce_vector, coerce_vector_with};
use crate::util::{as_logical, not_yet};
use robigo_rtcore::lapack as la;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Out, RResult, RSym, Rcomplex, Ref, Root, Scope, View};
use robigo_text::printf::Spec;

const NA_LOGICAL: i32 = i32::MIN;
const NA_INTEGER: i32 = i32::MIN;
/// `R_AccuracyInfo.eps` (IEEE 754 binary64 machine epsilon, 2^-52).
const DBL_EPSILON: f64 = f64::EPSILON;

#[inline]
fn la_err(cx: &mut Cx, msg: &str) -> robigo_rtcore::RError {
    cx.error(msg)
}

/// R's interposed `xerbla` report (`BLAS/LAPACK routine '%6s' gave error code
/// %d`) for an argument LAPACK rejects. Checked before the call so Debian's
/// Fortran `xerbla` (which STOPs the process) is never reached.
fn xerbla(cx: &mut Cx, routine: &str, info: i32) -> robigo_rtcore::RError {
    cx.error(&format!("BLAS/LAPACK routine '{routine}' gave error code {info}"))
}

fn fmt_g(x: f64) -> String {
    let spec = Spec::parse(b"%g").expect("valid %g spec");
    let mut buf = Vec::with_capacity(24);
    spec.double(&mut buf, x);
    String::from_utf8_lossy(&buf).into_owned()
}

fn is_matrix(x: Ref<'_>) -> bool {
    attrib::is_vector(x) && matches!(attrib::dims(x), Some(d) if d.len() == 2)
}

fn is_numeric_matrix(x: Ref<'_>) -> bool {
    is_matrix(x) && matches!(x.sexptype(), REALSXP | INTSXP | LGLSXP)
}

fn is_complex_matrix(x: Ref<'_>) -> bool {
    is_matrix(x) && x.sexptype() == CPLXSXP
}

/// Read `dim(x)` as `(nrow, ncol)`, coercing to integer if needed (matching
/// `INTEGER(coerceVector(getAttrib(x, R_DimSymbol), INTSXP))`).
fn dims2(cx: &mut Cx, x: Root<'_>) -> RResult<(usize, usize)> {
    if let Some(d) = attrib::dims(x.bind(cx))
        && d.len() >= 2
    {
        if d[0] < 0 || d[1] < 0 {
            return Err(cx.error("negative extents to matrix"));
        }
        return Ok((d[0] as usize, d[1] as usize));
    }
    cx.scope(|cx, s| {
        let dim = s.out(cx);
        let dimr = dim.root();
        cx.build(dim, |cx| Ok(attrib::get_attrib(cx, x.bind(cx), b"dim")?.unwrap_or(cx.nil())))?;
        if dimr.bind(cx).sexptype() == NILSXP {
            return Err(cx.error("argument is not a matrix"));
        }
        let dim_int = s.capture(cx, |cx, o| coerce_vector(cx, dimr, INTSXP, o))?;
        let Some(d) = dim_int.bind(cx).as_ints() else {
            return Err(cx.error("non-integer dims"));
        };
        let (d0, d1) = if d.len() >= 2 {
            (d[0], d[1])
        } else {
            return Err(cx.error("argument is not a matrix"));
        };
        if d0 < 0 || d1 < 0 {
            return Err(cx.error("negative extents to matrix"));
        }
        Ok((d0 as usize, d1 as usize))
    })
}

fn square_order(cx: &mut Cx, a: Root<'_>) -> RResult<usize> {
    let (n, n2) = dims2(cx, a)?;
    if n != n2 {
        return Err(cx.error("'A' must be a *square* matrix"));
    }
    Ok(n)
}

/// Copy `x` as a `Vec<f64>`, coercing to `REALSXP` (with warnings) if needed.
fn to_reals(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<f64>> {
    if x.bind(cx).is_package_altrep() {
        return Err(not_yet(cx, None, "LAPACK on a package ALTREP vector"));
    }
    cx.materialize(x)?;
    let r = x.bind(cx);
    if r.sexptype() == REALSXP {
        let v = r.as_vector::<f64>().unwrap();
        return Ok(v.as_slice().unwrap().to_vec());
    }
    cx.scope(|cx, s| {
        let c = s.capture(cx, |cx, o| coerce_vector(cx, x, REALSXP, o))?;
        Ok(c.bind(cx).as_vector::<f64>().unwrap().as_slice().unwrap().to_vec())
    })
}

/// Copy `x` as a `Vec<Rcomplex>`, coercing to `CPLXSXP` (with warnings) if needed.
fn to_cplxs(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<Rcomplex>> {
    if x.bind(cx).is_package_altrep() {
        return Err(not_yet(cx, None, "LAPACK on a package ALTREP vector"));
    }
    cx.materialize(x)?;
    let r = x.bind(cx);
    if r.sexptype() == CPLXSXP {
        let v = r.as_vector::<Rcomplex>().unwrap();
        return Ok(v.as_slice().unwrap().to_vec());
    }
    cx.scope(|cx, s| {
        let c = s.capture(cx, |cx, o| coerce_vector(cx, x, CPLXSXP, o))?;
        Ok(c.bind(cx).as_vector::<Rcomplex>().unwrap().as_slice().unwrap().to_vec())
    })
}

/// `isString(v)` then `CHAR(asChar(v))` as UTF-8 string.
fn la_string(cx: &mut Cx, v: Root<'_>, what: &str) -> RResult<String> {
    let r = v.bind(cx);
    if r.sexptype() != STRSXP {
        return Err(cx.error(&format!("'{what}' must be a character string")));
    }
    if r.is_package_altrep() {
        return Err(not_yet(cx, None, "LAPACK on a package ALTREP string"));
    }
    let sv = r.as_vector::<Char<'_>>().unwrap();
    if sv.is_empty() {
        return Ok("NA".to_string());
    }
    let c = sv.get(0);
    if c == cx.na_string() {
        return Ok("NA".to_string());
    }
    Ok(String::from_utf8_lossy(c.bytes()).into_owned())
}

fn la_check_len1(cx: &mut Cx, typstr: &str) -> RResult<u8> {
    if typstr.len() != 1 {
        return Err(cx.error(&format!("argument type[1]='{typstr}' must be a character string of string length 1")));
    }
    Ok(typstr.as_bytes()[0].to_ascii_uppercase())
}

// R: Lapack.c:La_norm_type
fn la_norm_type(cx: &mut Cx, typstr: &str) -> RResult<u8> {
    match la_check_len1(cx, typstr)? {
        b'1' => Ok(b'O'),
        b'E' => Ok(b'F'),
        c @ (b'M' | b'O' | b'I' | b'F') => Ok(c),
        _ => Err(cx.error(&format!("argument type[1]='{typstr}' must be one of 'M','1','O','I','F' or 'E'"))),
    }
}

// R: Lapack.c:La_rcond_type
fn la_rcond_type(cx: &mut Cx, typstr: &str) -> RResult<u8> {
    match la_check_len1(cx, typstr)? {
        b'1' => Ok(b'O'),
        c @ (b'O' | b'I') => Ok(c),
        _ => Err(cx.error(&format!("argument type[1]='{typstr}' must be one of '1','O', or 'I'"))),
    }
}

// R: Lapack.c:La_valid_uplo
fn la_valid_uplo(cx: &mut Cx, uplostr: &str) -> RResult<u8> {
    if uplostr.len() != 1 {
        return Err(cx.error(&format!("argument type[1]='{uplostr}' must be a character string of string length 1")));
    }
    match uplostr.as_bytes()[0].to_ascii_uppercase() {
        c @ (b'U' | b'L') => Ok(c),
        _ => Err(cx.error(&format!("argument type[1]='{uplostr}' must be 'U' or 'L'"))),
    }
}

fn set_dim2(cx: &mut Cx, target: Root<'_>, nr: usize, nc: usize) -> RResult<()> {
    cx.scope(|cx, s| {
        let dim =
            s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[nr as i32, nc as i32])?.finish().into())))?;
        attrib::set::set_attrib(cx, target, b"dim", dim)
    })
}

fn write_real_vec(cx: &mut Cx, data: &[f64], out: Out<'_>) -> RResult<()> {
    let mut r = cx.alloc_rooted::<f64>(data.len())?;
    r.as_mut_slice().copy_from_slice(data);
    let c = r.cx();
    out.set(c, r.finish());
    Ok(())
}

fn write_real_matrix(cx: &mut Cx, data: &[f64], nr: usize, nc: usize, out: Out<'_>) -> RResult<()> {
    let ans = out.root();
    write_real_vec(cx, data, out)?;
    set_dim2(cx, ans, nr, nc)
}

fn write_cplx_vec(cx: &mut Cx, data: &[Rcomplex], out: Out<'_>) -> RResult<()> {
    let mut r = cx.alloc_rooted::<Rcomplex>(data.len())?;
    r.as_mut_slice().copy_from_slice(data);
    let c = r.cx();
    out.set(c, r.finish());
    Ok(())
}

fn write_cplx_matrix(cx: &mut Cx, data: &[Rcomplex], nr: usize, nc: usize, out: Out<'_>) -> RResult<()> {
    let ans = out.root();
    write_cplx_vec(cx, data, out)?;
    set_dim2(cx, ans, nr, nc)
}

fn write_int_vec(cx: &mut Cx, data: &[i32], out: Out<'_>) -> RResult<()> {
    let mut r = cx.alloc_rooted::<i32>(data.len())?;
    r.as_mut_slice().copy_from_slice(data);
    let c = r.cx();
    out.set(c, r.finish());
    Ok(())
}

fn build_named_list(cx: &mut Cx, items: &[(&str, Root<'_>)], out: Out<'_>) -> RResult<()> {
    cx.build(out, |cx| {
        let mut list = cx.alloc_vector::<Ref<'_>>(items.len())?;
        let mut nm = cx.alloc_vector::<Char<'_>>(items.len())?;
        for (idx, &(name, val)) in items.iter().enumerate() {
            list.set(idx, val.bind(cx));
            nm.set(idx, cx.mk_char(name.as_bytes(), Encoding::Native)?);
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
        a.apply(cx, &mut list)?;
        Ok(list.finish().into())
    })
}

fn list_elt<'s>(cx: &mut Cx, s: Scope<'s>, v: Root<'_>, i: usize) -> Root<'s> {
    let r = match v.bind(cx).view() {
        View::List(l) if i < l.len() => l.get(i),
        _ => cx.nil(),
    };
    s.root(cx, r)
}

/// Read `getAttrib(x, R_DimNamesSymbol)` into a root (NULL if absent).
fn get_dimnames<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(attrib::get_attrib(cx, x.bind(cx), b"dimnames")?.unwrap_or(cx.nil()))))
}

/// Pivot the column names (`dn[[2]]`) of `target` according to 1-based `jpvt`.
fn pivot_dimnames(cx: &mut Cx, target: Root<'_>, adn: Root<'_>, jpvt: &[i32]) -> RResult<()> {
    if adn.bind(cx).sexptype() == NILSXP {
        return Ok(());
    }
    cx.scope(|cx, s| {
        let dn2 = s.capture(cx, |cx, o| cx.duplicate(adn, o))?;
        let has_cn = match dn2.bind(cx).view() {
            View::List(l) if l.len() >= 2 => l.get(1).sexptype() == STRSXP,
            _ => false,
        };
        if has_cn {
            let cn = list_elt(cx, s, adn, 1);
            let cn2 = list_elt(cx, s, dn2, 1);
            let cn_len = cn.bind(cx).as_vector::<Char<'_>>().map(|v| v.len()).unwrap_or(0);
            if cn_len >= jpvt.len() {
                let mut dst = cx.owned_list(cn2)?;
                for (j, &p) in jpvt.iter().enumerate() {
                    let idx = (p as usize).wrapping_sub(1);
                    if idx < cn_len {
                        dst.copy_from(j, cn, idx);
                    }
                }
            }
        }
        attrib::set::set_attrib(cx, target, b"dimnames", dn2)
    })
}

/// `dgesdd`/`zgesdd`'s own argument checks for `LDU`/`LDVT`, in its order:
/// `LDU < 1`, or `(A|S and LDU < M)`, or `(O and M < N and LDU < M)` → -8;
/// `LDVT < 1`, or `(A and LDVT < N)`, or `(S and LDVT < MINMN)`, or
/// `(O and M >= N and LDVT < N)` → -10.
fn svd_ldu_info(job: u8, n: usize, p: usize, ldu: usize, ldvt: usize) -> i32 {
    if ldu < 1 {
        return -8;
    }
    if ((job == b'A' || job == b'S') || (job == b'O' && n < p)) && ldu < n {
        return -8;
    }
    if ldvt < 1 {
        return -10;
    }
    if ((job == b'A' || (job == b'O' && n >= p)) && ldvt < p) || (job == b'S' && ldvt < n.min(p)) {
        return -10;
    }
    0
}

/// Elements `dgesdd`/`zgesdd` writes into `u` and `vt` for `job`.
fn svd_writes(job: u8, n: usize, p: usize, ldu: usize, ldvt: usize) -> (usize, usize) {
    let extent = |rows: usize, cols: usize, ld: usize| {
        if rows == 0 || cols == 0 { 0 } else { (cols - 1) * ld + rows }
    };
    let k = n.min(p);
    match job {
        b'A' => (extent(n, n, ldu), extent(p, p, ldvt)),
        b'S' => (extent(n, k, ldu), extent(k, p, ldvt)),
        b'O' if n >= p => (0, extent(p, p, ldvt)),
        b'O' => (extent(n, n, ldu), 0),
        _ => (0, 0),
    }
}

/// `ZUNMQR`/`DORMQR` argument checks for `Q B` / `Q^H B` from the left.
fn unmqr_check(cx: &mut Cx, routine: &str, nq: usize, k: usize, qr_len: usize) -> RResult<()> {
    if k > nq {
        return Err(xerbla(cx, routine, -5));
    }
    if nq == 0 {
        return Err(xerbla(cx, routine, -7));
    }
    if qr_len < nq * k {
        return Err(cx.error("robigo: the 'qr' factor has fewer columns than 'qraux' has elements"));
    }
    Ok(())
}

// ----------------------------------------------------------------------
// The 27 LAPACK / QR / determinant `.Internal`s

/// `.Internal(La_svd(jobu, x, s, u, vt))`
// R: Lapack.c:La_svd
pub fn do_la_svd(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_svd").check_arity(cx, call, args)?;
    let ju = la_string(cx, args.root(0), "jobu")?;
    let x = args.root(1);
    let (n, p) = dims2(cx, x)?;
    let mut a = to_reals(cx, x)?;
    let s_arg = args.root(2);
    let u_arg = args.root(3);
    let vt_arg = args.root(4);
    let ldu = match attrib::dims(u_arg.bind(cx)) {
        Some(d) if !d.is_empty() => d[0].max(0) as usize,
        _ => return Err(cx.error("non-integer dim(u)")),
    };
    let ldvt = match attrib::dims(vt_arg.bind(cx)) {
        Some(d) if !d.is_empty() => d[0].max(0) as usize,
        _ => return Err(cx.error("non-integer dim(vt)")),
    };
    let job = ju.as_bytes().first().copied().unwrap_or(0).to_ascii_uppercase();
    if job != b'A' && job != b'S' && job != b'N' && job != b'O' {
        return Err(xerbla(cx, "DGESDD", -1));
    }
    if n == 0 {
        return Err(xerbla(cx, "DGESDD", -5));
    }
    let ld_info = svd_ldu_info(job, n, p, ldu, ldvt);
    if ld_info != 0 {
        return Err(xerbla(cx, "DGESDD", ld_info));
    }
    if s_arg.bind(cx).sexptype() != REALSXP
        || u_arg.bind(cx).sexptype() != REALSXP
        || vt_arg.bind(cx).sexptype() != REALSXP
    {
        return Err(cx.error("robigo: non-real SVD output buffers are not supported"));
    }
    let k = n.min(p);
    let (u_need, vt_need) = svd_writes(job, n, p, ldu, ldvt);
    let mut d = to_reals(cx, s_arg)?;
    let mut ud = to_reals(cx, u_arg)?;
    let mut vd = to_reals(cx, vt_arg)?;
    if d.len() < k || ud.len() < u_need || vd.len() < vt_need {
        return Err(cx.error("robigo: undersized SVD output buffers are not supported"));
    }
    let info = la::dgesdd(job, n, p, &mut a, &mut d, &mut ud, ldu, &mut vd, ldvt).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'dgesdd'")));
    }
    for (i, &v) in d[..k].iter().enumerate() {
        cx.set_plain_shared(s_arg, i, v)?;
    }
    for (i, &v) in ud[..u_need].iter().enumerate() {
        cx.set_plain_shared(u_arg, i, v)?;
    }
    for (i, &v) in vd[..vt_need].iter().enumerate() {
        cx.set_plain_shared(vt_arg, i, v)?;
    }
    build_named_list(cx, &[("d", s_arg), ("u", u_arg), ("vt", vt_arg)], out)
}

/// `.Internal(La_svd_cmplx(jobu, x, s, u, vt))`
// R: Lapack.c:La_svd_cmplx
pub fn do_la_svd_cmplx(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_svd_cmplx").check_arity(cx, call, args)?;
    let jz = la_string(cx, args.root(0), "jobu")?;
    let x = args.root(1);
    let (n, p) = dims2(cx, x)?;
    if (n as f64) * (p as f64) > i32::MAX as f64 {
        return Err(cx.error("matrices of 2^31 or more elements are not supported"));
    }
    let mut a = to_cplxs(cx, x)?;
    let s_arg = args.root(2);
    let u_arg = args.root(3);
    let vt_arg = args.root(4);
    let ldu = match attrib::dims(u_arg.bind(cx)) {
        Some(d) if !d.is_empty() => d[0].max(0) as usize,
        _ => return Err(cx.error("non-integer dims")),
    };
    let ldvt = match attrib::dims(vt_arg.bind(cx)) {
        Some(d) if !d.is_empty() => d[0].max(0) as usize,
        _ => return Err(cx.error("non-integer dims")),
    };
    let job = jz.as_bytes().first().copied().unwrap_or(0).to_ascii_uppercase();
    if job != b'A' && job != b'S' && job != b'N' && job != b'O' {
        return Err(xerbla(cx, "ZGESDD", -1));
    }
    if n == 0 {
        return Err(xerbla(cx, "ZGESDD", -5));
    }
    let ld_info = svd_ldu_info(job, n, p, ldu, ldvt);
    if ld_info != 0 {
        return Err(xerbla(cx, "ZGESDD", ld_info));
    }
    if s_arg.bind(cx).sexptype() != REALSXP
        || u_arg.bind(cx).sexptype() != CPLXSXP
        || vt_arg.bind(cx).sexptype() != CPLXSXP
    {
        return Err(cx.error("robigo: unexpected SVD output buffer types"));
    }
    let k = n.min(p);
    let (u_need, vt_need) = svd_writes(job, n, p, ldu, ldvt);
    let mut d = to_reals(cx, s_arg)?;
    let mut ud = to_cplxs(cx, u_arg)?;
    let mut vd = to_cplxs(cx, vt_arg)?;
    if d.len() < k || ud.len() < u_need || vd.len() < vt_need {
        return Err(cx.error("robigo: undersized SVD output buffers are not supported"));
    }
    let info = la::zgesdd(job, n, p, &mut a, &mut d, &mut ud, ldu, &mut vd, ldvt).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'zgesdd'")));
    }
    for (i, &v) in d[..k].iter().enumerate() {
        cx.set_plain_shared(s_arg, i, v)?;
    }
    for (i, &v) in ud[..u_need].iter().enumerate() {
        cx.set_plain_shared(u_arg, i, v)?;
    }
    for (i, &v) in vd[..vt_need].iter().enumerate() {
        cx.set_plain_shared(vt_arg, i, v)?;
    }
    build_named_list(cx, &[("d", s_arg), ("u", u_arg), ("vt", vt_arg)], out)
}

/// `.Internal(La_rs(x, only.values))`
// R: Lapack.c:La_rs
pub fn do_la_rs(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_rs").check_arity(cx, call, args)?;
    let x = args.root(0);
    let (n, n2) = dims2(cx, x)?;
    if n != n2 {
        return Err(cx.error("'x' must be a square numeric matrix"));
    }
    let ov = as_logical(cx, args.get(cx, 1));
    if ov == NA_LOGICAL {
        return Err(cx.error("invalid 'only.values' argument"));
    }
    if n == 0 {
        return Err(xerbla(cx, "DSYEVR", -6));
    }
    let mut rx = to_reals(cx, x)?;
    let mut values = vec![0.0f64; n];
    let mut z = if ov == 0 { Some(vec![0.0f64; n * n]) } else { None };
    let jobv = if ov != 0 { b'N' } else { b'V' };
    let info = la::dsyevr(jobv, n, &mut rx, &mut values, z.as_deref_mut()).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'dsyevr'")));
    }
    cx.scope(|cx, s| {
        let vals = s.capture(cx, |cx, o| write_real_vec(cx, &values, o))?;
        if let Some(z) = z {
            let vecs = s.capture(cx, |cx, o| write_real_matrix(cx, &z, n, n, o))?;
            build_named_list(cx, &[("values", vals), ("vectors", vecs)], out)
        } else {
            build_named_list(cx, &[("values", vals)], out)
        }
    })
}

/// `.Internal(La_rs_cmplx(x, only.values))`
// R: Lapack.c:La_rs_cmplx
pub fn do_la_rs_cmplx(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_rs_cmplx").check_arity(cx, call, args)?;
    let xin = args.root(0);
    let (n, n2) = dims2(cx, xin)?;
    if n != n2 {
        return Err(cx.error("'x' must be a square complex matrix"));
    }
    let ov = as_logical(cx, args.get(cx, 1));
    if ov == NA_LOGICAL {
        return Err(cx.error("invalid 'only.values' argument"));
    }
    if n == 0 {
        return Err(xerbla(cx, "ZHEEV ", -5));
    }
    let mut rx = to_cplxs(cx, xin)?;
    let mut values = vec![0.0f64; n];
    let jobv = if ov != 0 { b'N' } else { b'V' };
    let info = la::zheev(jobv, n, &mut rx, &mut values).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'zheev'")));
    }
    cx.scope(|cx, s| {
        let vals = s.capture(cx, |cx, o| write_real_vec(cx, &values, o))?;
        if ov == 0 {
            let vecs = s.capture(cx, |cx, o| write_cplx_matrix(cx, &rx, n, n, o))?;
            build_named_list(cx, &[("values", vals), ("vectors", vecs)], out)
        } else {
            build_named_list(cx, &[("values", vals)], out)
        }
    })
}

// R: Lapack.c:unscramble
fn unscramble(imaginary: &[f64], n: usize, vecs: &[f64]) -> Vec<Rcomplex> {
    let mut s = vec![Rcomplex { r: 0.0, i: 0.0 }; n * n];
    let mut j = 0;
    while j < n {
        if imaginary[j] != 0.0 {
            let j1 = j + 1;
            for i in 0..n {
                s[i + n * j].r = vecs[i + j * n];
                s[i + n * j1].r = vecs[i + j * n];
                s[i + n * j].i = vecs[i + j1 * n];
                s[i + n * j1].i = -vecs[i + j1 * n];
            }
            j = j1;
        } else {
            for i in 0..n {
                s[i + n * j].r = vecs[i + j * n];
                s[i + n * j].i = 0.0;
            }
        }
        j += 1;
    }
    s
}

/// `.Internal(La_rg(x, only.values))`
// R: Lapack.c:La_rg
pub fn do_la_rg(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_rg").check_arity(cx, call, args)?;
    let x = args.root(0);
    let (n, n2) = dims2(cx, x)?;
    if n != n2 {
        return Err(cx.error("'x' must be a square numeric matrix"));
    }
    let mut xvals = to_reals(cx, x)?;
    let ov = as_logical(cx, args.get(cx, 1));
    if ov == NA_LOGICAL {
        return Err(cx.error("invalid 'only.values' argument"));
    }
    if n == 0 {
        return Err(xerbla(cx, "DGEEV ", -5));
    }
    let vectors = ov == 0;
    let jobvr = if vectors { b'V' } else { b'N' };
    let mut wr = vec![0.0f64; n];
    let mut wi = vec![0.0f64; n];
    let mut right = if vectors { Some(vec![0.0f64; n * n]) } else { None };
    let info = la::dgeev(jobvr, n, &mut xvals, &mut wr, &mut wi, right.as_deref_mut()).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'dgeev'")));
    }
    let complex_values = (0..n).any(|i| wi[i].abs() > 10.0 * DBL_EPSILON * wr[i].abs());
    cx.scope(|cx, s| {
        let nil = s.root(cx, cx.nil());
        if complex_values {
            let cvals: Vec<Rcomplex> = (0..n).map(|i| Rcomplex { r: wr[i], i: wi[i] }).collect();
            let vals = s.capture(cx, |cx, o| write_cplx_vec(cx, &cvals, o))?;
            let vecs = if let Some(ref right) = right {
                let u = unscramble(&wi, n, right);
                s.capture(cx, |cx, o| write_cplx_matrix(cx, &u, n, n, o))?
            } else {
                nil
            };
            build_named_list(cx, &[("values", vals), ("vectors", vecs)], out)
        } else {
            let vals = s.capture(cx, |cx, o| write_real_vec(cx, &wr, o))?;
            let vecs = if let Some(ref right) = right {
                s.capture(cx, |cx, o| write_real_matrix(cx, right, n, n, o))?
            } else {
                nil
            };
            build_named_list(cx, &[("values", vals), ("vectors", vecs)], out)
        }
    })
}

/// `.Internal(La_rg_cmplx(x, only.values))`
// R: Lapack.c:La_rg_cmplx
pub fn do_la_rg_cmplx(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_rg_cmplx").check_arity(cx, call, args)?;
    let x = args.root(0);
    let (n, n2) = dims2(cx, x)?;
    if n != n2 {
        return Err(cx.error("'x' must be a square numeric matrix"));
    }
    let mut xvals = to_cplxs(cx, x)?;
    let ov = as_logical(cx, args.get(cx, 1));
    if ov == NA_LOGICAL {
        return Err(cx.error("invalid 'only.values' argument"));
    }
    if n == 0 {
        return Err(xerbla(cx, "ZGEEV ", -5));
    }
    let vectors = ov == 0;
    let jobvr = if vectors { b'V' } else { b'N' };
    let mut values = vec![Rcomplex::default(); n];
    let mut right = if vectors { Some(vec![Rcomplex::default(); n * n]) } else { None };
    let info = la::zgeev(jobvr, n, &mut xvals, &mut values, right.as_deref_mut()).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'zgeev'")));
    }
    cx.scope(|cx, s| {
        let vals = s.capture(cx, |cx, o| write_cplx_vec(cx, &values, o))?;
        if let Some(ref right) = right {
            let vecs = s.capture(cx, |cx, o| write_cplx_matrix(cx, right, n, n, o))?;
            build_named_list(cx, &[("values", vals), ("vectors", vecs)], out)
        } else {
            build_named_list(cx, &[("values", vals)], out)
        }
    })
}

/// `.Internal(La_dlange(A, type))`
// R: Lapack.c:La_dlange
pub fn do_la_dlange(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_dlange").check_arity(cx, call, args)?;
    let a = args.root(0);
    if !is_matrix(a.bind(cx)) {
        return Err(cx.error("'A' must be a numeric matrix"));
    }
    let typstr = la_string(cx, args.root(1), "type")?;
    let x = to_reals(cx, a)?;
    let (m, n) = dims2(cx, a)?;
    let typ = la_norm_type(cx, &typstr)?;
    let val = la::dlange(typ, m, n, &x).map_err(|e| la_err(cx, e))?;
    cx.build_scalar(out, val)
}

/// `.Internal(La_dgecon(A, norm))`
// R: Lapack.c:La_dgecon
pub fn do_la_dgecon(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_dgecon").check_arity(cx, call, args)?;
    let a = args.root(0);
    if !is_matrix(a.bind(cx)) {
        return Err(cx.error("'A' must be a numeric matrix"));
    }
    let normstr = la_string(cx, args.root(1), "norm")?;
    let mut x = to_reals(cx, a)?;
    let (m, n) = dims2(cx, a)?;
    let norm = la_rcond_type(cx, &normstr)?;
    let anorm = la::dlange(norm, m, n, &x).map_err(|e| la_err(cx, e))?;
    if m == 0 {
        return Err(xerbla(cx, "DGETRF", -4));
    }
    if m < n {
        return Err(cx.error(
            "robigo: La_dgecon() of a matrix with fewer rows than columns is not implemented (GNU R reads past the matrix)",
        ));
    }
    let mut ipiv = vec![0i32; m.max(1)];
    let info = la::dgetrf(m, n, &mut x, &mut ipiv).map_err(|e| la_err(cx, e))?;
    if info < 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'dgetrf()'")));
    }
    if info > 0 {
        return cx.build_scalar(out, 0.0f64);
    }
    if n == 0 {
        return Err(xerbla(cx, "DGECON", -4));
    }
    let (rcond, info) = la::dgecon(norm, n, &x[..n * n], anorm).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'dgecon()'")));
    }
    cx.build_scalar(out, rcond)
}

/// `.Internal(La_dtrcon(A, norm))`
// R: Lapack.c:La_dtrcon
pub fn do_la_dtrcon(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_dtrcon").check_arity(cx, call, args)?;
    let a = args.root(0);
    if !is_matrix(a.bind(cx)) {
        return Err(cx.error("'A' must be a numeric matrix"));
    }
    let normstr = la_string(cx, args.root(1), "norm")?;
    let x = to_reals(cx, a)?;
    let n = square_order(cx, a)?;
    let norm = la_rcond_type(cx, &normstr)?;
    if n == 0 {
        return Err(xerbla(cx, "DTRCON", -6));
    }
    let (rcond, info) = la::dtrcon(norm, b'U', n, &x).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'dtrcon()'")));
    }
    cx.build_scalar(out, rcond)
}

/// `.Internal(La_dtrcon3(A, norm, uplo))`
// R: Lapack.c:La_dtrcon3
pub fn do_la_dtrcon3(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_dtrcon3").check_arity(cx, call, args)?;
    let a = args.root(0);
    if !is_matrix(a.bind(cx)) {
        return Err(cx.error("'A' must be a numeric matrix"));
    }
    let normstr = la_string(cx, args.root(1), "norm")?;
    let uplostr = la_string(cx, args.root(2), "uplo")?;
    let x = to_reals(cx, a)?;
    let n = square_order(cx, a)?;
    let norm = la_rcond_type(cx, &normstr)?;
    let uplo = la_valid_uplo(cx, &uplostr)?;
    if n == 0 {
        return Err(xerbla(cx, "DTRCON", -6));
    }
    let (rcond, info) = la::dtrcon(norm, uplo, n, &x).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error [{info}] from Lapack 'dtrcon()'")));
    }
    cx.build_scalar(out, rcond)
}

/// `.Internal(La_zlange(A, type))`
// R: Lapack.c:La_zlange
pub fn do_la_zlange(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_zlange").check_arity(cx, call, args)?;
    let a = args.root(0);
    if !is_complex_matrix(a.bind(cx)) {
        return Err(cx.error("'A' must be a complex matrix"));
    }
    let typstr = la_string(cx, args.root(1), "type")?;
    let (m, n) = dims2(cx, a)?;
    let typ = la_norm_type(cx, &typstr)?;
    let x = to_cplxs(cx, a)?;
    let val = la::zlange(typ, m, n, &x).map_err(|e| la_err(cx, e))?;
    cx.build_scalar(out, val)
}

/// `.Internal(La_zgecon(A, norm))`
// R: Lapack.c:La_zgecon
pub fn do_la_zgecon(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_zgecon").check_arity(cx, call, args)?;
    let a = args.root(0);
    let normstr = la_string(cx, args.root(1), "norm")?;
    if !is_complex_matrix(a.bind(cx)) {
        return Err(cx.error("'A' must be a complex matrix"));
    }
    let n = square_order(cx, a)?;
    let norm = la_rcond_type(cx, &normstr)?;
    let mut avals = to_cplxs(cx, a)?;
    let anorm = la::zlange(norm, n, n, &avals).map_err(|e| la_err(cx, e))?;
    if n == 0 {
        return Err(xerbla(cx, "ZGETRF", -4));
    }
    let mut ipiv = vec![0i32; n];
    let info = la::zgetrf(n, n, &mut avals, &mut ipiv).map_err(|e| la_err(cx, e))?;
    if info < 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'zgetrf()'")));
    }
    if info > 0 {
        return cx.build_scalar(out, 0.0f64);
    }
    let (rcond, info) = la::zgecon(norm, n, &avals, anorm).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'zgecon()'")));
    }
    cx.build_scalar(out, rcond)
}

/// `.Internal(La_ztrcon(A, norm))`
// R: Lapack.c:La_ztrcon
pub fn do_la_ztrcon(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_ztrcon").check_arity(cx, call, args)?;
    let a = args.root(0);
    let normstr = la_string(cx, args.root(1), "norm")?;
    if !is_complex_matrix(a.bind(cx)) {
        return Err(cx.error("'A' must be a complex matrix"));
    }
    let n = square_order(cx, a)?;
    let norm = la_rcond_type(cx, &normstr)?;
    if n == 0 {
        return Err(xerbla(cx, "ZTRCON", -6));
    }
    let x = to_cplxs(cx, a)?;
    let (rcond, info) = la::ztrcon(norm, b'U', n, &x).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'ztrcon()'")));
    }
    cx.build_scalar(out, rcond)
}

/// `.Internal(La_ztrcon3(A, norm, uplo))`
// R: Lapack.c:La_ztrcon3
pub fn do_la_ztrcon3(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_ztrcon3").check_arity(cx, call, args)?;
    let a = args.root(0);
    if !is_complex_matrix(a.bind(cx)) {
        return Err(cx.error("'A' must be a complex matrix"));
    }
    let normstr = la_string(cx, args.root(1), "norm")?;
    let uplostr = la_string(cx, args.root(2), "uplo")?;
    let n = square_order(cx, a)?;
    let norm = la_rcond_type(cx, &normstr)?;
    let uplo = la_valid_uplo(cx, &uplostr)?;
    if n == 0 {
        return Err(xerbla(cx, "ZTRCON", -6));
    }
    let x = to_cplxs(cx, a)?;
    let (rcond, info) = la::ztrcon(norm, uplo, n, &x).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error [{info}] from Lapack 'ztrcon()'")));
    }
    cx.build_scalar(out, rcond)
}

/// `.Internal(La_solve(a, b, tol))`
// R: Lapack.c:La_solve
pub fn do_la_solve(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_solve").check_arity(cx, call, args)?;
    let a = args.root(0);
    let bin = args.root(1);
    let tol = as_real_warn(cx, args.root(2))?;
    if !is_numeric_matrix(a.bind(cx)) {
        return Err(cx.error("'a' must be a numeric matrix"));
    }
    let (n, n2) = dims2(cx, a)?;
    if n == 0 {
        return Err(cx.error("'a' is 0-diml"));
    }
    if n2 != n {
        return Err(cx.error(&format!("'a' ({n} x {n2}) must be square")));
    }
    let b_is_matrix = is_matrix(bin.bind(cx));
    let p: usize = if b_is_matrix {
        let (p2, pp) = dims2(cx, bin)?;
        if pp == 0 {
            return Err(cx.error("no right-hand side in 'b'"));
        }
        if p2 != n {
            return Err(cx.error(&format!("'b' ({p2} x {pp}) must be compatible with 'a' ({n} x {n})")));
        }
        pp
    } else {
        let blen = bin.bind(cx).len().unwrap_or(0);
        if blen != n {
            return Err(cx.error(&format!("'b' ({blen} x 1) must be compatible with 'a' ({n} x {n})")));
        }
        1
    };
    let mut b = to_reals(cx, bin)?;
    b.truncate(n * p);
    let a_was_real = a.bind(cx).sexptype() == REALSXP;
    let aorig = to_reals(cx, a)?;
    let mut avals = aorig.clone();
    let mut ipiv = vec![0i32; n];
    let info = la::dgesv(n, p, &mut avals, &mut ipiv, &mut b).map_err(|e| la_err(cx, e))?;
    if info < 0 {
        return Err(cx.error(&format!("argument {} of Lapack routine dgesv had invalid value", -info)));
    }
    if info > 0 {
        return Err(cx.error(&format!("Lapack routine dgesv: system is exactly singular: U[{info},{info}] = 0")));
    }
    let ok = avals.iter().all(|v| v.is_finite());
    if ok && tol > 0.0 {
        // Mirror Lapack.c:La_solve aliasing: REAL(A) is original if real,
        // factored buffer if coerced.
        let anorm_src = if a_was_real { &aorig } else { &avals };
        let anorm = la::dlange(b'1', n, n, anorm_src).map_err(|e| la_err(cx, e))?;
        let (rcond, _) = la::dgecon(b'1', n, &avals, anorm).map_err(|e| la_err(cx, e))?;
        if rcond < tol {
            return Err(cx.error(&format!(
                "system is computationally singular: reciprocal condition number = {}",
                fmt_g(rcond)
            )));
        }
    }
    let ans = out.root();
    if b_is_matrix {
        write_real_matrix(cx, &b, n, p, out)?;
    } else {
        write_real_vec(cx, &b, out)?;
    }
    cx.scope(|cx, s| {
        let adn = get_dimnames(cx, s, a)?;
        if b_is_matrix {
            let bindn = get_dimnames(cx, s, bin)?;
            if adn.bind(cx).sexptype() != NILSXP || bindn.bind(cx).sexptype() != NILSXP {
                let d0 = if adn.bind(cx).sexptype() != NILSXP { list_elt(cx, s, adn, 1) } else { s.root(cx, cx.nil()) };
                let d1 =
                    if bindn.bind(cx).sexptype() != NILSXP { list_elt(cx, s, bindn, 1) } else { s.root(cx, cx.nil()) };
                if d0.bind(cx).sexptype() != NILSXP || d1.bind(cx).sexptype() != NILSXP {
                    let bdn = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let mut l = cx.alloc_vector::<Ref<'_>>(2)?;
                            l.set(0, d0.bind(cx));
                            l.set(1, d1.bind(cx));
                            Ok(l.finish().into())
                        })
                    })?;
                    attrib::set::set_attrib(cx, ans, b"dimnames", bdn)?;
                }
            }
        } else if adn.bind(cx).sexptype() != NILSXP {
            let nm = list_elt(cx, s, adn, 1);
            if nm.bind(cx).sexptype() != NILSXP {
                attrib::set::set_attrib(cx, ans, b"names", nm)?;
            }
        }
        Ok(())
    })
}

/// `.Internal(La_solve_cmplx(a, b, tol))`
// R: Lapack.c:La_solve_cmplx
pub fn do_la_solve_cmplx(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_solve_cmplx").check_arity(cx, call, args)?;
    let a = args.root(0);
    let bin = args.root(1);
    let tolin = args.root(2);
    if !is_matrix(a.bind(cx)) {
        return Err(cx.error("'a' must be a complex matrix"));
    }
    let (n, n2) = dims2(cx, a)?;
    if n == 0 {
        return Err(cx.error("'a' is 0-diml"));
    }
    if n2 != n {
        return Err(cx.error(&format!("'a' ({n} x {n2}) must be square")));
    }
    let b_is_matrix = is_matrix(bin.bind(cx));
    let p: usize = if b_is_matrix {
        let (p2, pp) = dims2(cx, bin)?;
        if pp == 0 {
            return Err(cx.error("no right-hand side in 'b'"));
        }
        if p2 != n {
            return Err(cx.error(&format!("'b' ({p2} x {pp}) must be compatible with 'a' ({n} x {n})")));
        }
        pp
    } else {
        let blen = bin.bind(cx).len().unwrap_or(0);
        if blen != n {
            return Err(cx.error(&format!("'b' ({blen} x 1) must be compatible with 'a' ({n} x {n})")));
        }
        1
    };
    let mut b = to_cplxs(cx, bin)?;
    b.truncate(n * p);
    let a_was_cplx = a.bind(cx).sexptype() == CPLXSXP;
    let aorig = to_cplxs(cx, a)?;
    let mut avals = aorig.clone();
    let mut ipiv = vec![0i32; n];
    let info = la::zgesv(n, p, &mut avals, &mut ipiv, &mut b).map_err(|e| la_err(cx, e))?;
    if info < 0 {
        return Err(cx.error(&format!("argument {} of Lapack routine zgesv had invalid value", -info)));
    }
    if info > 0 {
        return Err(cx.error(&format!("Lapack routine zgesv: system is exactly singular: U[{info},{info}] = 0")));
    }
    let ok = avals.iter().all(|z| z.r.is_finite() && z.i.is_finite());
    let tol = as_real_warn(cx, tolin)?;
    if ok && tol > 0.0 {
        let anorm_src = if a_was_cplx { &aorig } else { &avals };
        let anorm = la::zlange(b'1', n, n, anorm_src).map_err(|e| la_err(cx, e))?;
        let (rcond, _) = la::zgecon(b'1', n, &avals, anorm).map_err(|e| la_err(cx, e))?;
        if rcond < tol {
            return Err(cx.error(&format!(
                "system is computationally singular: reciprocal condition number = {}",
                fmt_g(rcond)
            )));
        }
    }
    let ans = out.root();
    if b_is_matrix {
        write_cplx_matrix(cx, &b, n, p, out)?;
    } else {
        write_cplx_vec(cx, &b, out)?;
    }
    cx.scope(|cx, s| {
        let adn = get_dimnames(cx, s, a)?;
        if b_is_matrix {
            let bindn = get_dimnames(cx, s, bin)?;
            if adn.bind(cx).sexptype() != NILSXP || bindn.bind(cx).sexptype() != NILSXP {
                let d0 = if adn.bind(cx).sexptype() != NILSXP { list_elt(cx, s, adn, 1) } else { s.root(cx, cx.nil()) };
                let d1 =
                    if bindn.bind(cx).sexptype() != NILSXP { list_elt(cx, s, bindn, 1) } else { s.root(cx, cx.nil()) };
                // R: Lapack.c:689 sets dimnames only when BOTH parts exist.
                if d0.bind(cx).sexptype() != NILSXP && d1.bind(cx).sexptype() != NILSXP {
                    let bdn = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let mut l = cx.alloc_vector::<Ref<'_>>(2)?;
                            l.set(0, d0.bind(cx));
                            l.set(1, d1.bind(cx));
                            Ok(l.finish().into())
                        })
                    })?;
                    attrib::set::set_attrib(cx, ans, b"dimnames", bdn)?;
                }
            }
        } else if adn.bind(cx).sexptype() != NILSXP {
            let nm = list_elt(cx, s, adn, 1);
            if nm.bind(cx).sexptype() != NILSXP {
                attrib::set::set_attrib(cx, ans, b"names", nm)?;
            }
        }
        Ok(())
    })
}

/// `.Internal(La_qr(a))`
// R: Lapack.c:La_qr
pub fn do_la_qr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_qr").check_arity(cx, call, args)?;
    let ain = args.root(0);
    if !is_matrix(ain.bind(cx)) {
        return Err(cx.error("'a' must be a numeric matrix"));
    }
    let (m, n) = dims2(cx, ain)?;
    let mut avals = to_reals(cx, ain)?;
    let k = m.min(n);
    let mut jpvt = vec![0i32; n];
    let mut tau = vec![0.0f64; k];
    if m == 0 {
        return Err(xerbla(cx, "DGEQP3", -4));
    }
    let info = la::dgeqp3(m, n, &mut avals, &mut jpvt, &mut tau).map_err(|e| la_err(cx, e))?;
    if info < 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'dgeqp3'")));
    }
    cx.scope(|cx, s| {
        let adn = get_dimnames(cx, s, ain)?;
        let qr = s.capture(cx, |cx, o| write_real_matrix(cx, &avals, m, n, o))?;
        pivot_dimnames(cx, qr, adn, &jpvt)?;
        let rank = s.capture(cx, |cx, o| cx.build_scalar(o, k as i32))?;
        let qraux = s.capture(cx, |cx, o| write_real_vec(cx, &tau, o))?;
        let pivot = s.capture(cx, |cx, o| write_int_vec(cx, &jpvt, o))?;
        build_named_list(cx, &[("qr", qr), ("rank", rank), ("qraux", qraux), ("pivot", pivot)], out)
    })
}

/// `.Internal(La_qr_cmplx(a))`
// R: Lapack.c:La_qr_cmplx
pub fn do_la_qr_cmplx(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_qr_cmplx").check_arity(cx, call, args)?;
    let ain = args.root(0);
    if !is_complex_matrix(ain.bind(cx)) {
        return Err(cx.error("'a' must be a complex matrix"));
    }
    let (m, n) = dims2(cx, ain)?;
    if m == 0 {
        return Err(xerbla(cx, "ZGEQP3", -4));
    }
    let mut avals = to_cplxs(cx, ain)?;
    let k = m.min(n);
    let mut jpvt = vec![0i32; n];
    let mut tau = vec![Rcomplex::default(); k];
    let info = la::zgeqp3(m, n, &mut avals, &mut jpvt, &mut tau).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'zgeqp3'")));
    }
    cx.scope(|cx, s| {
        let adn = get_dimnames(cx, s, ain)?;
        let qr = s.capture(cx, |cx, o| write_cplx_matrix(cx, &avals, m, n, o))?;
        pivot_dimnames(cx, qr, adn, &jpvt)?;
        let rank = s.capture(cx, |cx, o| cx.build_scalar(o, k as i32))?;
        let qraux = s.capture(cx, |cx, o| write_cplx_vec(cx, &tau, o))?;
        let pivot = s.capture(cx, |cx, o| write_int_vec(cx, &jpvt, o))?;
        build_named_list(cx, &[("qr", qr), ("rank", rank), ("qraux", qraux), ("pivot", pivot)], out)
    })
}

/// `.Internal(qr_coef_real(q, b))`
// R: Lapack.c:qr_coef_real
pub fn do_qr_coef_real(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("qr_coef_real").check_arity(cx, call, args)?;
    let q = args.root(0);
    let bin = args.root(1);
    if !is_matrix(bin.bind(cx)) {
        return Err(cx.error("'b' must be a numeric matrix"));
    }
    cx.scope(|cx, s| {
        let qr = list_elt(cx, s, q, 0);
        let tau = list_elt(cx, s, q, 2);
        let k = tau.bind(cx).len().unwrap_or(0);
        let (n, _) = dims2(cx, qr)?;
        let b_obj = if bin.bind(cx).sexptype() == REALSXP {
            s.capture(cx, |cx, o| cx.duplicate(bin, o))?
        } else {
            s.capture(cx, |cx, o| coerce_vector_with(cx, bin, REALSXP, true, o))?
        };
        let (brows, nrhs) = dims2(cx, b_obj)?;
        if brows != n {
            return Err(cx.error(&format!("right-hand side should have {n} not {brows} rows")));
        }
        let qrv = to_reals(cx, qr)?;
        let tauv = to_reals(cx, tau)?;
        let mut b = to_reals(cx, b_obj)?;
        unmqr_check(cx, "DORMQR", n, k, qrv.len())?;
        let (info, is_tmp) = la::dormqr_left(b'T', n, nrhs, k, &qrv, &tauv, &mut b).map_err(|e| la_err(cx, e))?;
        if info != 0 {
            let tag = if is_tmp { "dormqr [tmp]" } else { "dormqr [work]" };
            return Err(cx.error(&format!("error code {info} from Lapack routine '{tag}'")));
        }
        let info = la::dtrtrs_upper(k, nrhs, &qrv, n, &mut b, n).map_err(|e| la_err(cx, e))?;
        if info != 0 {
            return Err(cx.error(&format!("error code {info} from Lapack routine 'dtrtrs'")));
        }
        cx.owned_mut::<f64>(b_obj)?.as_mut_slice().copy_from_slice(&b);
        out.set(cx, b_obj.bind(cx));
        Ok(())
    })
}

/// `.Internal(qr_coef_cmplx(q, b))`
// R: Lapack.c:qr_coef_cmplx
pub fn do_qr_coef_cmplx(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("qr_coef_cmplx").check_arity(cx, call, args)?;
    let q = args.root(0);
    let bin = args.root(1);
    if !is_matrix(bin.bind(cx)) {
        return Err(cx.error("'b' must be a complex matrix"));
    }
    cx.scope(|cx, s| {
        let qr = list_elt(cx, s, q, 0);
        let tau = list_elt(cx, s, q, 2);
        let k = tau.bind(cx).len().unwrap_or(0);
        let (n, _) = dims2(cx, qr)?;
        let b_obj = if bin.bind(cx).sexptype() == CPLXSXP {
            s.capture(cx, |cx, o| cx.duplicate(bin, o))?
        } else {
            s.capture(cx, |cx, o| coerce_vector_with(cx, bin, CPLXSXP, true, o))?
        };
        let (brows, nrhs) = dims2(cx, bin)?;
        if brows != n {
            return Err(cx.error(&format!("right-hand side should have {n} not {brows} rows")));
        }
        let qrv = to_cplxs(cx, qr)?;
        let tauv = to_cplxs(cx, tau)?;
        let mut b = to_cplxs(cx, b_obj)?;
        unmqr_check(cx, "ZUNMQR", n, k, qrv.len())?;
        let info = la::zunmqr_left(b'C', n, nrhs, k, &qrv, &tauv, &mut b).map_err(|e| la_err(cx, e))?;
        if info != 0 {
            return Err(cx.error(&format!("error code {info} from Lapack routine 'zunmqr'")));
        }
        let info = la::ztrtrs_upper(k, nrhs, &qrv, n, &mut b, n).map_err(|e| la_err(cx, e))?;
        if info != 0 {
            return Err(cx.error(&format!("error code {info} from Lapack routine 'ztrtrs'")));
        }
        cx.owned_mut::<Rcomplex>(b_obj)?.as_mut_slice().copy_from_slice(&b);
        out.set(cx, b_obj.bind(cx));
        Ok(())
    })
}

/// `.Internal(qr_qy_real(q, b, trans))`
// R: Lapack.c:qr_qy_real
pub fn do_qr_qy_real(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("qr_qy_real").check_arity(cx, call, args)?;
    let q = args.root(0);
    let bin = args.root(1);
    if !is_matrix(bin.bind(cx)) {
        return Err(cx.error("'b' must be a numeric matrix"));
    }
    let tr = as_logical(cx, args.get(cx, 2));
    if tr == NA_LOGICAL {
        return Err(cx.error("invalid 'trans' argument"));
    }
    cx.scope(|cx, s| {
        let qr = list_elt(cx, s, q, 0);
        let tau = list_elt(cx, s, q, 2);
        let k = tau.bind(cx).len().unwrap_or(0);
        let (n, _) = dims2(cx, qr)?;
        let b_obj = if bin.bind(cx).sexptype() == REALSXP {
            s.capture(cx, |cx, o| cx.duplicate(bin, o))?
        } else {
            s.capture(cx, |cx, o| coerce_vector_with(cx, bin, REALSXP, true, o))?
        };
        let (brows, nrhs) = dims2(cx, b_obj)?;
        if brows != n {
            return Err(cx.error(&format!("right-hand side should have {n} not {brows} rows")));
        }
        let qrv = to_reals(cx, qr)?;
        let tauv = to_reals(cx, tau)?;
        let mut b = to_reals(cx, b_obj)?;
        unmqr_check(cx, "DORMQR", n, k, qrv.len())?;
        let trans = if tr != 0 { b'T' } else { b'N' };
        let (info, _) = la::dormqr_left(trans, n, nrhs, k, &qrv, &tauv, &mut b).map_err(|e| la_err(cx, e))?;
        if info != 0 {
            return Err(cx.error(&format!("error code {info} from Lapack routine 'dormqr'")));
        }
        cx.owned_mut::<f64>(b_obj)?.as_mut_slice().copy_from_slice(&b);
        out.set(cx, b_obj.bind(cx));
        Ok(())
    })
}

/// `.Internal(qr_qy_cmplx(q, b, trans))`
// R: Lapack.c:qr_qy_cmplx
pub fn do_qr_qy_cmplx(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("qr_qy_cmplx").check_arity(cx, call, args)?;
    let q = args.root(0);
    let bin = args.root(1);
    if !is_complex_matrix(bin.bind(cx)) {
        return Err(cx.error("'b' must be a complex matrix"));
    }
    let tr = as_logical(cx, args.get(cx, 2));
    if tr == NA_LOGICAL {
        return Err(cx.error("invalid 'trans' argument"));
    }
    cx.scope(|cx, s| {
        let qr = list_elt(cx, s, q, 0);
        let tau = list_elt(cx, s, q, 2);
        let k = tau.bind(cx).len().unwrap_or(0);
        let (n, _) = dims2(cx, qr)?;
        let (brows, nrhs) = dims2(cx, bin)?;
        if brows != n {
            return Err(cx.error(&format!("right-hand side should have {n} not {brows} rows")));
        }
        let qrv = to_cplxs(cx, qr)?;
        let tauv = to_cplxs(cx, tau)?;
        let mut b = to_cplxs(cx, bin)?;
        unmqr_check(cx, "ZUNMQR", n, k, qrv.len())?;
        let trans = if tr != 0 { b'C' } else { b'N' };
        let info = la::zunmqr_left(trans, n, nrhs, k, &qrv, &tauv, &mut b).map_err(|e| la_err(cx, e))?;
        if info != 0 {
            return Err(cx.error(&format!("error code {info} from Lapack routine 'zunmqr'")));
        }
        // R: Lapack.c:865 calls coerceVector(Bin, CPLXSXP) which returns Bin
        // itself, so zunmqr overwrites Bin in place.
        for (i, &v) in b.iter().enumerate() {
            cx.set_plain_shared(bin, i, v)?;
        }
        out.set(cx, bin.bind(cx));
        Ok(())
    })
}

/// `.Internal(La_chol(a, pivot, tol))`
// R: Lapack.c:La_chol
pub fn do_la_chol(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_chol").check_arity(cx, call, args)?;
    let a = args.root(0);
    if !is_matrix(a.bind(cx)) {
        return Err(cx.error("'a' must be a numeric matrix"));
    }
    cx.scope(|cx, s| {
        let ans = if a.bind(cx).sexptype() == REALSXP {
            s.capture(cx, |cx, o| cx.duplicate(a, o))?
        } else {
            s.capture(cx, |cx, o| coerce_vector_with(cx, a, REALSXP, true, o))?
        };
        let Some(adims) = attrib::dims(a.bind(cx)) else {
            return Err(cx.error("non-integer dims"));
        };
        if adims.len() < 2 {
            return Err(cx.error("non-integer dims"));
        }
        let (m, n) = (adims[0], adims[1]);
        if m != n {
            return Err(cx.error("'a' must be a square matrix"));
        }
        if m <= 0 {
            return Err(cx.error("'a' must have dims > 0"));
        }
        let n = n as usize;
        let mut data = to_reals(cx, ans)?;
        // zero the lower triangle
        for j in 0..n {
            for i in (j + 1)..n {
                data[i + n * j] = 0.0;
            }
        }
        let piv = as_integer_warn(cx, args.root(1))?;
        if piv != 0 && piv != 1 {
            return Err(cx.error("invalid 'pivot' value"));
        }
        if piv == 0 {
            let info = la::dpotrf_upper(n, &mut data).map_err(|e| la_err(cx, e))?;
            if info != 0 {
                if info > 0 {
                    return Err(cx.error(&format!("the leading minor of order {info} is not positive")));
                }
                return Err(cx.error(&format!("argument {} of Lapack routine dpotrf had invalid value", -info)));
            }
            cx.owned_mut::<f64>(ans)?.as_mut_slice().copy_from_slice(&data);
            out.set(cx, ans.bind(cx));
            return Ok(());
        }
        let tol = as_real_warn(cx, args.root(2))?;
        let mut ip = vec![0i32; n];
        let (rank, info) = la::dpstrf_upper(n, &mut data, &mut ip, tol).map_err(|e| la_err(cx, e))?;
        if info != 0 {
            if info > 0 {
                cx.warning("the matrix is either rank-deficient or not positive definite")?;
            } else {
                return Err(cx.error(&format!("argument {} of Lapack routine dpstrf had invalid value", -info)));
            }
        }
        // R: Lapack.c:1121-1124 zero remaining upper triangle if rank < m
        let r = rank.max(0) as usize;
        for j in r..n {
            for i in r..=j {
                data[i + n * j] = 0.0;
            }
        }
        cx.owned_mut::<f64>(ans)?.as_mut_slice().copy_from_slice(&data);
        let piv_r = s.capture(cx, |cx, o| write_int_vec(cx, &ip, o))?;
        attrib::set::set_attrib(cx, ans, b"pivot", piv_r)?;
        let rank_r = s.capture(cx, |cx, o| cx.build_scalar(o, rank))?;
        attrib::set::set_attrib(cx, ans, b"rank", rank_r)?;
        let dn = get_dimnames(cx, s, ans)?;
        if dn.bind(cx).sexptype() != NILSXP {
            pivot_dimnames(cx, ans, dn, &ip)?;
        }
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// `.Internal(La_chol2inv(a, size))`
// R: Lapack.c:La_chol2inv
pub fn do_la_chol2inv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_chol2inv").check_arity(cx, call, args)?;
    let a = args.root(0);
    let sz = as_integer_warn(cx, args.root(1))?;
    if sz == NA_INTEGER || sz < 1 {
        return Err(cx.error("'size' argument must be a positive integer"));
    }
    let sz = sz as usize;
    let is_mat = is_matrix(a.bind(cx));
    let (m, n) = if sz == 1 && !is_mat && a.bind(cx).sexptype() == REALSXP && a.bind(cx).len().unwrap_or(0) >= 1 {
        (1, 1)
    } else if is_mat {
        if attrib::dims(a.bind(cx)).is_none() {
            return Err(cx.error("non-integer dims"));
        }
        dims2(cx, a)?
    } else {
        return Err(cx.error("'a' must be a numeric matrix"));
    };
    let av = to_reals(cx, a)?;
    if sz > n {
        return Err(cx.error(&format!("'size' cannot exceed ncol(x) = {n}")));
    }
    if sz > m {
        return Err(cx.error(&format!("'size' cannot exceed nrow(x) = {m}")));
    }
    let mut ans = vec![0.0f64; sz * sz];
    for j in 0..sz {
        for i in 0..=j {
            ans[i + j * sz] = av[i + j * m];
        }
    }
    let info = la::dpotri_upper(sz, &mut ans).map_err(|e| la_err(cx, e))?;
    if info != 0 {
        if info > 0 {
            return Err(cx.error(&format!("element ({info}, {info}) is zero, so the inverse cannot be computed")));
        }
        return Err(cx.error(&format!("argument {} of Lapack routine dpotri had invalid value", -info)));
    }
    for j in 0..sz {
        for i in (j + 1)..sz {
            ans[i + j * sz] = ans[j + i * sz];
        }
    }
    write_real_matrix(cx, &ans, sz, sz, out)
}

/// `.Internal(det_ge_real(a, logarithm))`
// R: Lapack.c:det_ge_real
pub fn do_det_ge_real(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("det_ge_real").check_arity(cx, call, args)?;
    let ain = args.root(0);
    let use_log = as_logical(cx, args.get(cx, 1));
    if !is_matrix(ain.bind(cx)) {
        return Err(cx.error("'a' must be a numeric matrix"));
    }
    if use_log == NA_LOGICAL {
        return Err(cx.error("argument 'logarithm' must be logical"));
    }
    let mut a = to_reals(cx, ain)?;
    let (n, n2) = dims2(cx, ain)?;
    if n2 != n {
        return Err(cx.error("'a' must be a square matrix"));
    }
    let mut sign: i32 = 1;
    let modulus: f64;
    if n == 0 {
        return Err(xerbla(cx, "DGETRF", -4));
    }
    let mut jpvt = vec![0i32; n];
    let info = la::dgetrf(n, n, &mut a, &mut jpvt).map_err(|e| la_err(cx, e))?;
    if info < 0 {
        return Err(cx.error(&format!("error code {info} from Lapack routine 'dgetrf'")));
    } else if info > 0 {
        modulus = if use_log != 0 { f64::NEG_INFINITY } else { 0.0 };
    } else {
        for (i, &p) in jpvt.iter().enumerate() {
            if p != (i as i32 + 1) {
                sign = -sign;
            }
        }
        if use_log != 0 {
            let mut m = 0.0;
            for i in 0..n {
                let dii = a[i * (n + 1)];
                m += dii.abs().ln();
                if dii < 0.0 {
                    sign = -sign;
                }
            }
            modulus = m;
        } else {
            let mut m = 1.0;
            for i in 0..n {
                m *= a[i * (n + 1)];
            }
            if m < 0.0 {
                m = -m;
                sign = -sign;
            }
            modulus = m;
        }
    }
    cx.build(out, |cx| {
        let mut md = cx.alloc_copy(&[modulus])?;
        // ScalarLogical(useLog): the shared value
        let log_v = cx.logical_value((use_log != 0) as i32);
        let mut md_a = Attrs::new();
        md_a.install(Attr { tag: cx.install(b"logarithm")?, value: log_v });
        md_a.apply(cx, &mut md)?;
        let sign_v = cx.alloc_copy(&[sign])?.finish();

        let mut val = cx.alloc_vector::<Ref<'_>>(2)?;
        val.set(0, md.finish().into());
        val.set(1, sign_v.into());
        let mut nm = cx.alloc_vector::<Char<'_>>(2)?;
        nm.set(0, cx.mk_char(b"modulus", Encoding::Native)?);
        nm.set(1, cx.mk_char(b"sign", Encoding::Native)?);
        let cls = cx.mk_string(b"det", Encoding::Native)?;
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
        a.install(Attr { tag: cx.sym(RSym::Class), value: cls });
        a.apply(cx, &mut val)?;
        Ok(val.finish().into())
    })
}

/// `.Internal(La_version())`
// R: Lapack.c:mod_do_lapack case 1000
pub fn do_la_version(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_version").check_arity(cx, call, args)?;
    let (major, minor, patch) = la::ilaver().map_err(|e| la_err(cx, e))?;
    let s = format!("{major}.{minor}.{patch}");
    cx.build(out, |cx| cx.mk_string(s.as_bytes(), Encoding::Native))
}

/// `.Internal(La_library())`
// R: Lapack.c:mod_do_lapack case 1001
pub fn do_la_library(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("La_library").check_arity(cx, call, args)?;
    let path = la::library_path().map_err(|e| la_err(cx, e))?;
    cx.build(out, |cx| cx.mk_string(path.as_bytes(), Encoding::Native))
}
