//! Pure-Rust implementation of the `splines` base package's native routines
//! (`spline_basis`, `spline_value`).
//!
//! Ported directly from GNU R 4.6.2 `src/library/splines/src/splines.c`.

use crate::pkgs::{call_def, copy_vec};
use crate::rdynload::DllInfo;
use robigo_heap::NA_INTEGER;
use robigo_rtcore::types::{INTSXP, REALSXP};
use robigo_rtcore::{Cx, RResult, Sexp};
use std::ffi::c_void;

/// Populate the in-process `DllInfo` for `splines` matching `splines/src/splines.c`.
// R: splines/src/splines.c:R_init_splines
#[cold]
#[inline(never)]
pub(crate) fn init(_cx: &mut Cx, dll: &DllInfo) -> RResult<()> {
    dll.set_builtin_tables(
        Box::default(),
        Box::new([
            call_def(b"spline_basis", robigo_rtapi_splines_spline_basis as *const c_void, 4),
            call_def(b"spline_value", robigo_rtapi_splines_spline_value as *const c_void, 5),
        ]),
        Box::default(),
        Box::default(),
    );
    Ok(())
}

/// Scratch state for B-spline evaluation (`struct spl_struct`).
// R: splines/src/splines.c:spl_struct
struct SplineState<'a> {
    order: usize,
    ordm1: usize,
    knots: &'a [f64],
    curs: isize,
    boundary: bool,
    ldel: Vec<f64>,
    rdel: Vec<f64>,
    a: Vec<f64>,
}

impl<'a> SplineState<'a> {
    fn new(order: usize, knots: &'a [f64]) -> Self {
        let ordm1 = order.saturating_sub(1);
        SplineState {
            order,
            ordm1,
            knots,
            curs: -1,
            boundary: false,
            ldel: vec![0.0; ordm1],
            rdel: vec![0.0; ordm1],
            a: vec![0.0; order],
        }
    }

    /// Set `self.curs` to the index of the first knot position > `x`.
    /// Special handling for `x == knots[nknots - order]`.
    // R: splines/src/splines.c:set_cursor
    fn set_cursor(&mut self, x: f64) -> isize {
        let nk = self.knots.len();
        self.curs = -1;
        self.boundary = false;
        for (i, &k) in self.knots.iter().enumerate() {
            if k >= x {
                self.curs = i as isize;
            }
            if k > x {
                break;
            }
        }
        let last_legit = nk as isize - self.order as isize;
        if self.curs > last_legit && last_legit >= 0 && x == self.knots[last_legit as usize] {
            self.boundary = true;
            self.curs = last_legit;
        }
        self.curs
    }

    // R: splines/src/splines.c:diff_table
    fn diff_table(&mut self, x: f64, ndiff: usize) {
        debug_assert!(self.curs >= 0);
        let curs = self.curs as usize;
        for i in 0..ndiff {
            self.rdel[i] = self.knots.get(curs + i).copied().unwrap_or(f64::NAN) - x;
            self.ldel[i] = x - self.knots.get(curs.wrapping_sub(i + 1)).copied().unwrap_or(f64::NAN);
        }
    }

    /// Fast evaluation of B-spline basis functions.
    // R: splines/src/splines.c:basis_funcs
    fn basis_funcs(&mut self, x: f64, b: &mut [f64]) {
        self.diff_table(x, self.ordm1);
        b[0] = 1.0;
        for j in 1..=self.ordm1 {
            let mut saved = 0.0;
            for r in 0..j {
                let den = self.rdel[r] + self.ldel[j - 1 - r];
                if den != 0.0 {
                    let term = b[r] / den;
                    b[r] = saved + self.rdel[r] * term;
                    saved = self.ldel[j - 1 - r] * term;
                } else {
                    if r != 0 || self.rdel[r] != 0.0 {
                        b[r] = saved;
                    }
                    saved = 0.0;
                }
            }
            b[j] = saved;
        }
    }

    /// "Slow" evaluation of (derivative of) B-spline basis functions / values.
    // R: splines/src/splines.c:evaluate
    fn evaluate(&mut self, x: f64, nder: usize) -> f64 {
        let mut outer = self.ordm1;
        if self.boundary && nder == self.ordm1 {
            return 0.0;
        }
        debug_assert!(self.curs >= 0);
        let curs = self.curs as usize;
        for _ in 0..nder {
            if outer == 0 {
                return 0.0;
            }
            let lstart = curs.wrapping_sub(outer);
            for k in 0..outer {
                let hi = self.knots.get(lstart.wrapping_add(k + outer)).copied().unwrap_or(f64::NAN);
                let lo = self.knots.get(lstart.wrapping_add(k)).copied().unwrap_or(f64::NAN);
                self.a[k] = (outer as f64) * (self.a[k + 1] - self.a[k]) / (hi - lo);
            }
            outer -= 1;
        }
        self.diff_table(x, outer);
        while outer > 0 {
            outer -= 1;
            for k in 0..=outer {
                let l = self.ldel[outer - k];
                let r = self.rdel[k];
                self.a[k] = (self.a[k + 1] * l + self.a[k] * r) / (r + l);
            }
        }
        self.a[0]
    }
}

crate::entry! {
    /// `spline_value(knots, coeff, order, x, deriv)` called from `predict.bSpline()` and `predict.pbSpline()`.
    // R: splines/src/splines.c:spline_value
    [5] fn robigo_rtapi_splines_spline_value(
        knots: Sexp,
        coeff: Sexp,
        order: Sexp,
        x: Sexp,
        deriv: Sexp
    ) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        let knots_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, knots, REALSXP, o))?;
        let coeff_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, coeff, REALSXP, o))?;
        let x_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, x, REALSXP, o))?;

        let ord = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, order)?;
        let der = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, deriv)?;
        if ord == NA_INTEGER || ord <= 0 {
            return Err(cx.error("'ord' must be a positive integer"));
        }
        if der == NA_INTEGER || der < 0 || der >= ord {
            return Err(cx.error(&format!("'deriv' = {der} must be in {{0,..,ord-1}} (ord = {ord})")));
        }
        let ord_u = ord as usize;
        let der_u = der as usize;

        let Some(kk) = knots_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'knots'"));
        };
        let Some(cc) = coeff_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'coeff'"));
        };
        let Some(xx) = x_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'x'"));
        };
        let nk = kk.len();
        let n = xx.len();

        let mut sp = SplineState::new(ord_u, &kk);
        let mut rval = vec![0.0f64; n];
        for i in 0..n {
            sp.set_cursor(xx[i]);
            if sp.curs < ord as isize || sp.curs > (nk as isize - ord as isize) {
                rval[i] = f64::NAN;
            } else {
                let start = (sp.curs - ord as isize) as usize;
                if start + ord_u <= cc.len() {
                    sp.a.copy_from_slice(&cc[start..start + ord_u]);
                } else {
                    sp.a.fill(0.0);
                    if start < cc.len() {
                        let avail = cc.len() - start;
                        sp.a[..avail].copy_from_slice(&cc[start..]);
                    }
                }
                rval[i] = sp.evaluate(xx[i], der_u);
            }
        }

        let res = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&rval)?.finish().into())))?;
        Ok(res.bind(cx).sexp())
    }

    /// `spline_basis(knots, order, xvals, derivs)` called from `splineDesign()`.
    // R: splines/src/splines.c:spline_basis
    [4] fn robigo_rtapi_splines_spline_basis(
        knots: Sexp,
        order: Sexp,
        xvals: Sexp,
        derivs: Sexp
    ) -> Sexp => |cx, s| {
        crate::memory::safepoint(cx)?;
        let knots_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, knots, REALSXP, o))?;
        let ord = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, order)?;
        let xvals_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, xvals, REALSXP, o))?;
        let derivs_r = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, derivs, INTSXP, o))?;

        if ord == NA_INTEGER || ord <= 0 {
            return Err(cx.error("'ord' must be a positive integer"));
        }
        let ord_u = ord as usize;

        let Some(kk) = knots_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'knots'"));
        };
        let Some(xx) = xvals_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'xvals'"));
        };
        let Some(ders) = derivs_r.bind(cx).as_vector::<i32>().map(copy_vec) else {
            return Err(cx.error("invalid 'derivs'"));
        };
        let nk = kk.len();
        let nx = xx.len();
        let nd = ders.len();

        let mut sp = SplineState::new(ord_u, &kk);
        let mut val_m = vec![0.0f64; ord_u * nx];
        let mut ioff = vec![0i32; nx];

        for i in 0..nx {
            sp.set_cursor(xx[i]);
            let io = sp.curs - ord as isize;
            ioff[i] = io as i32;
            let der_i = if nd > 0 { ders[i % nd] } else { 0 };
            if io < 0 || io > nk as isize {
                for j in 0..ord_u {
                    val_m[i * ord_u + j] = f64::NAN;
                }
            } else if der_i > 0 {
                if der_i >= ord {
                    if nd == 1 {
                        return Err(cx.error(&format!(
                            "derivs = {der_i} >= ord = {ord}, but should be in {{0,..,ord-1}}"
                        )));
                    } else {
                        return Err(cx.error(&format!(
                            "derivs[{}] = {der_i} >= ord = {ord}, but should be in {{0,..,ord-1}}",
                            i + 1
                        )));
                    }
                }
                for ii in 0..ord_u {
                    sp.a.fill(0.0);
                    sp.a[ii] = 1.0;
                    val_m[i * ord_u + ii] = sp.evaluate(xx[i], der_i as usize);
                }
            } else {
                sp.basis_funcs(xx[i], &mut val_m[i * ord_u..(i + 1) * ord_u]);
            }
        }

        let val = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&val_m)?.finish().into())))?;
        let dim = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[ord, nx as i32])?.finish().into())))?;
        robigo_rtbuiltins::attrib::set::set_attrib(cx, val, b"dim", dim)?;
        let offsets = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&ioff)?.finish().into())))?;
        robigo_rtbuiltins::attrib::set::set_attrib(cx, val, b"Offsets", offsets)?;
        Ok(val.bind(cx).sexp())
    }
}
