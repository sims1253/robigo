//! complex.c: `complex`, `Re`, `Im`, `Mod`, `Arg`, `Conj`, `polyroot`.

mod cpoly;

use crate::attrib::Attrs;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Cx, Dispatched, Generic, Out, RResult, Rcomplex, Root, View};

const G_RE: Generic = Generic::group("Complex", "Re");
const G_IM: Generic = Generic::group("Complex", "Im");
const G_MOD: Generic = Generic::group("Complex", "Mod");
const G_ARG: Generic = Generic::group("Complex", "Arg");
const G_CONJ: Generic = Generic::group("Complex", "Conj");

/// `Re`, `Im`, `Mod`, `Arg`, `Conj` (`complex.c:do_cmathfuns`).
/// `OP`: 1=Re, 2=Im, 3=Mod, 4=Arg, 5=Conj.
// R: complex.c:do_cmathfuns
pub fn do_cmathfuns<const OP: u8>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let (row, generic) = match OP {
        1 => (crate::row!("Re", false), &G_RE),
        2 => (crate::row!("Im", false), &G_IM),
        3 => (crate::row!("Mod", false), &G_MOD),
        4 => (crate::row!("Arg", false), &G_ARG),
        5 => (crate::row!("Conj", false), &G_CONJ),
        _ => unreachable!(),
    };
    row.check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "z")?;
    let out = if args.get(cx, 0).is_object() {
        match cx.try_dispatch(generic, call, args, env, out)? {
            Dispatched::Done => return Ok(()),
            Dispatched::Default(o) => o,
        }
    } else {
        out
    };

    let x = args.root(0);
    let xt = x.bind(cx).sexptype();
    if xt == CPLXSXP {
        let n = x.bind(cx).as_vector::<Rcomplex>().unwrap().len();
        return cx.build(out, |cx| {
            let xv = x.bind(cx);
            let px = xv.as_vector::<Rcomplex>().unwrap();
            let mut a = Attrs::new();
            a.copy_all(xv);
            if OP == 5 {
                let mut r = cx.alloc_vector::<Rcomplex>(n)?;
                let dst = r.as_mut_slice();
                for (i, slot) in dst.iter_mut().enumerate() {
                    let z = px.get(i);
                    *slot = Rcomplex { r: z.r, i: -z.i };
                }
                a.apply(cx, &mut r)?;
                Ok(r.finish().into())
            } else {
                let mut r = cx.alloc_vector::<f64>(n)?;
                let dst = r.as_mut_slice();
                for (i, slot) in dst.iter_mut().enumerate() {
                    let z = px.get(i);
                    *slot = match OP {
                        1 => z.r,
                        2 => z.i,
                        3 => z.r.hypot(z.i),
                        4 => z.i.atan2(z.r),
                        _ => unreachable!(),
                    };
                }
                a.apply(cx, &mut r)?;
                Ok(r.finish().into())
            }
        });
    }

    if crate::util::is_numeric(x.bind(cx)) {
        return cx.scope(|cx, s| {
            let xr = if xt == REALSXP {
                x
            } else {
                s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, x, REALSXP, o))?
            };
            let n = xr.bind(cx).as_vector::<f64>().unwrap().len();
            cx.build(out, |cx| {
                let xv = xr.bind(cx);
                let px = xv.as_vector::<f64>().unwrap();
                let mut a = Attrs::new();
                a.copy_all(xv);
                let mut r = cx.alloc_vector::<f64>(n)?;
                let dst = r.as_mut_slice();
                for (i, slot) in dst.iter_mut().enumerate() {
                    let d = px.get(i);
                    *slot = match OP {
                        1 | 5 => d,
                        2 => 0.0,
                        3 => d.abs(),
                        4 => {
                            if d.is_nan() {
                                d
                            } else if d >= 0.0 {
                                0.0
                            } else {
                                std::f64::consts::PI
                            }
                        }
                        _ => unreachable!(),
                    };
                }
                a.apply(cx, &mut r)?;
                Ok(r.finish().into())
            })
        });
    }

    Err(cx.error_call(Some(call), "non-numeric argument to function"))
}

/// `.Internal(polyroot(z))`: Jenkins-Traub complex polynomial root finder.
// R: complex.c:do_polyroot
pub fn do_polyroot(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("polyroot", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let z = args.root(0);
        let z = match z.bind(cx).sexptype() {
            CPLXSXP => z,
            REALSXP | INTSXP | LGLSXP => {
                s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, z, CPLXSXP, o))?
            }
            t => {
                let name = crate::util::type2char(t);
                return Err(cx.error(&format!("unimplemented type '{name}' in 'polyroot'\n")));
            }
        };
        let n = match z.bind(cx).view() {
            View::Cplx(v) => v.len(),
            _ => unreachable!(),
        };
        if n > i32::MAX as usize {
            return Err(cx.error("long vectors are not supported"));
        }
        let mut degree = 0usize;
        {
            let pz = z.bind(cx).as_vector::<Rcomplex>().unwrap();
            for i in 0..n {
                let c = pz.get(i);
                if c.r != 0.0 || c.i != 0.0 {
                    degree = i;
                }
            }
        }
        let m = degree + 1;
        if degree < 1 {
            return cx.build(out, |cx| Ok(cx.alloc_vector::<Rcomplex>(0)?.finish().into()));
        }
        let mut opr = vec![0.0; m];
        let mut opi = vec![0.0; m];
        {
            let pz = z.bind(cx).as_vector::<Rcomplex>().unwrap();
            for i in 0..m {
                let c = pz.get(i);
                if !c.r.is_finite() || !c.i.is_finite() {
                    return Err(cx.error("invalid polynomial coefficient"));
                }
                opr[degree - i] = c.r;
                opi[degree - i] = c.i;
            }
        }
        let mut zeror = vec![0.0; m];
        let mut zeroi = vec![0.0; m];
        let mut relstp = cx.cpoly_relstp();
        let failed = cpoly::cpolyroot(&opr, &opi, degree, &mut zeror, &mut zeroi, &mut relstp);
        cx.set_cpoly_relstp(relstp);
        if failed {
            return Err(cx.error("root finding code failed"));
        }
        let mut dst = cx.alloc_rooted::<Rcomplex>(degree)?;
        for (k, slot) in dst.as_mut_slice().iter_mut().enumerate() {
            *slot = Rcomplex { r: zeror[k], i: zeroi[k] };
        }
        let c = dst.cx();
        out.set(c, dst.finish());
        Ok(())
    })
}

/// `.Internal(complex(length.out, real, imaginary))`: as long as the
/// longest of the three, the parts recycled, zero where a part is empty.
// R: complex.c:do_complex
pub fn do_complex(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("complex", true).check_arity(cx, call, args)?;
    let (na, _) = crate::coerce::vector::as_integer(cx, args.get(cx, 0)).map_err(|m| cx.error_bytes(&m))?;
    if na == i32::MIN || na < 0 {
        return Err(cx.error("invalid length"));
    }
    let re = reals(cx, args.root(1))?;
    let im = reals(cx, args.root(2))?;
    let n = (na as usize).max(re.len()).max(im.len());
    let mut z = vec![Rcomplex { r: 0.0, i: 0.0 }; n];
    if n > 0 && !re.is_empty() {
        for (k, c) in z.iter_mut().enumerate() {
            c.r = re[k % re.len()];
        }
    }
    if n > 0 && !im.is_empty() {
        for (k, c) in z.iter_mut().enumerate() {
            c.i = im[k % im.len()];
        }
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&z)?.finish().into()))
}

/// `coerceVector(x, REALSXP)`'s values, its warnings given.
fn reals(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<f64>> {
    let (v, w) = cx.scope(|cx, s| {
        let o = s.out(cx);
        let r = o.root();
        let w = cx.build_with(o, |cx| crate::coerce::vector::coerce(cx, x.bind(cx), REALSXP, false))?;
        let v = r.bind(cx).as_vector::<f64>().map(|v| v.as_slice().unwrap_or(&[]).to_vec()).unwrap_or_default();
        Ok((v, w))
    })?;
    w.signal(cx)?;
    Ok(v)
}
