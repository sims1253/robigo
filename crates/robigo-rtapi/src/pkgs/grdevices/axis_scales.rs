//! Axis tick calculation wrappers (`R_CreateAtVector`, `R_GAxisPars`).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/axis_scales.c`.

use super::run_native;
use robigo_rtcore::{CSexp, Char, Encoding, RSym, Ref};
use std::ffi::{c_double, c_int};

/// `.Call(C_R_CreateAtVector, axp, usr, nint, is_log)`.
// R: axis_scales.c:R_CreateAtVector
pub(super) extern "C" fn r_create_at_vector(axp: CSexp, usr: CSexp, nint: CSexp, is_log: CSexp) -> CSexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let axp_r = s.root(cx, Ref::from_sexp(axp.into_sexp(), cx));
                let usr_r = s.root(cx, Ref::from_sexp(usr.into_sexp(), cx));
                let nint_r = s.root(cx, Ref::from_sexp(nint.into_sexp(), cx));
                let log_r = s.root(cx, Ref::from_sexp(is_log.into_sexp(), cx));

                let nint_v = robigo_rtbuiltins::coerce::vector::as_integer(cx, nint_r.bind(cx))
                    .map_err(|m| cx.error_bytes(&m))?
                    .0;
                let logflag = robigo_rtbuiltins::util::as_logical(cx, log_r.bind(cx));

                let axp_v = s.capture(cx, |cx, o| {
                    robigo_rtbuiltins::coerce::coerce_vector(cx, axp_r, robigo_rtcore::types::REALSXP, o)
                })?;
                let usr_v = s.capture(cx, |cx, o| {
                    robigo_rtbuiltins::coerce::coerce_vector(cx, usr_r, robigo_rtcore::types::REALSXP, o)
                })?;

                let axp_slice: [c_double; 3] = match axp_v.bind(cx).as_vector::<f64>() {
                    Some(v) if v.len() == 3 => [v.get(0), v.get(1), v.get(2)],
                    _ => return Err(cx.error("'axp' must be numeric of length 3")),
                };
                let usr_slice: [c_double; 2] = match usr_v.bind(cx).as_vector::<f64>() {
                    Some(v) if v.len() == 2 => [v.get(0), v.get(1)],
                    _ => return Err(cx.error("'usr' must be numeric of length 2")),
                };

                let mut axp_arr = axp_slice;
                let mut usr_arr = usr_slice;
                crate::graphics::axis_contour::create_at_vector_impl(
                    cx,
                    s,
                    axp_arr.as_mut_ptr(),
                    usr_arr.as_mut_ptr(),
                    nint_v,
                    logflag,
                )
            })
        })
    }
}

/// `.Call(C_R_GAxisPars, usr, is_log, nintLog)`.
// R: axis_scales.c:R_GAxisPars
pub(super) extern "C" fn r_gaxis_pars(usr: CSexp, is_log: CSexp, nint_log: CSexp) -> CSexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let usr_r = s.root(cx, Ref::from_sexp(usr.into_sexp(), cx));
                let log_r = s.root(cx, Ref::from_sexp(is_log.into_sexp(), cx));
                let nint_r = s.root(cx, Ref::from_sexp(nint_log.into_sexp(), cx));

                let usr_v = s.capture(cx, |cx, o| {
                    robigo_rtbuiltins::coerce::coerce_vector(cx, usr_r, robigo_rtcore::types::REALSXP, o)
                })?;

                let (mut min, mut max) = match usr_v.bind(cx).as_vector::<f64>() {
                    Some(v) if v.len() == 2 => (v.get(0), v.get(1)),
                    _ => return Err(cx.error("'usr' must be numeric of length 2")),
                };

                let logflag = robigo_rtbuiltins::util::as_logical(cx, log_r.bind(cx));
                let mut n: c_int = robigo_rtbuiltins::coerce::vector::as_integer(cx, nint_r.bind(cx))
                    .map_err(|m| cx.error_bytes(&m))?
                    .0;

                crate::graphics::axis_contour::gaxis_pars_impl(cx, &mut min, &mut max, &mut n, logflag, 0)?;

                let out = s.out(cx);
                let out_r = out.root();
                cx.build(out, |cx| {
                    let axp = cx.alloc_copy(&[min, max])?.finish();
                    let nv = cx.alloc_copy(&[n])?.finish();
                    let mut nms = cx.alloc_vector::<Char<'_>>(2)?;
                    nms.set(0, cx.mk_char(b"axp", Encoding::Native)?);
                    nms.set(1, cx.mk_char(b"n", Encoding::Native)?);
                    let nms_ref: Ref<'_> = nms.finish().into();
                    let mut list = cx.alloc_vector::<Ref<'_>>(2)?;
                    list.set(0, axp.into());
                    list.set(1, nv.into());
                    let attrs = cx.cons_tagged(nms_ref, cx.nil(), cx.sym(RSym::Names))?;
                    list.set_attrib(attrs);
                    Ok(list.finish().into())
                })?;
                Ok(out_r.bind(cx).sexp())
            })
        })
    }
}
