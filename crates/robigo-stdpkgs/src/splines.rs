use crate::util::{copy_vec, safepoint, try_int_slice, try_real_slice};
use robigo_heap::NA_INTEGER;
use robigo_rtcore::types::{INTSXP, REALSXP};
use robigo_rtcore::{Cx, RResult, Root, Scope};

// R: splines/src/splines.c:spl_struct
struct SplineState<'a> {
    order: usize,
    ordm1: usize,
    knots: &'a [f64],
    knots_sorted: bool,
    curs: isize,
    boundary: bool,
    ldel: Vec<f64>,
    rdel: Vec<f64>,
    a: Vec<f64>,
}

impl<'a> SplineState<'a> {
    fn new(order: usize, knots: &'a [f64]) -> Self {
        let ordm1 = order.saturating_sub(1);
        // `w[0] <= w[1]` is also false whenever either knot is NaN, forcing
        // the exact linear fallback in `set_cursor`.
        let knots_sorted = knots.windows(2).all(|w| w[0] <= w[1]) && knots.first().is_none_or(|k| !k.is_nan());
        SplineState {
            order,
            ordm1,
            knots,
            knots_sorted,
            curs: -1,
            boundary: false,
            ldel: vec![0.0; ordm1],
            rdel: vec![0.0; ordm1],
            a: vec![0.0; order],
        }
    }

    // R: splines/src/splines.c:set_cursor
    #[inline]
    fn set_cursor(&mut self, x: f64) -> isize {
        let nk = self.knots.len();
        self.boundary = false;
        if self.knots_sorted {
            if nk == 0 || x.is_nan() {
                self.curs = -1;
                return -1;
            }
            // O(1) hint check when x is sorted/clustered, falling back to
            // O(log nk) binary search (`partition_point`).
            let c = self.curs;
            let p = if c > 0 && (c as usize) < nk && self.knots[c as usize - 1] <= x && x < self.knots[c as usize] {
                c as usize
            } else if c >= 0 && (c as usize) + 1 < nk && self.knots[c as usize] <= x && x < self.knots[c as usize + 1] {
                c as usize + 1
            } else {
                self.knots.partition_point(|&k| k <= x)
            };
            self.curs = if p < nk {
                p as isize
            } else if self.knots[nk - 1] == x {
                (nk - 1) as isize
            } else {
                -1
            };
        } else {
            self.curs = -1;
            for (i, &k) in self.knots.iter().enumerate() {
                if k >= x {
                    self.curs = i as isize;
                }
                if k > x {
                    break;
                }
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
    #[inline]
    fn diff_table(&mut self, x: f64, ndiff: usize) {
        debug_assert!(self.curs >= 0);
        let curs = self.curs as usize;
        for i in 0..ndiff {
            self.rdel[i] = self.knots.get(curs + i).copied().unwrap_or(f64::NAN) - x;
            self.ldel[i] = x - self.knots.get(curs.wrapping_sub(i + 1)).copied().unwrap_or(f64::NAN);
        }
    }

    // R: splines/src/splines.c:basis_funcs
    #[inline]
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

// R: splines/src/splines.c:spline_value
pub fn spline_value<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    knots: Root<'_>,
    coeff: Root<'_>,
    order: Root<'_>,
    x: Root<'_>,
    deriv: Root<'_>,
) -> RResult<Root<'s>> {
    safepoint(cx)?;
    let knots_r = if knots.bind(cx).sexptype() == REALSXP {
        knots
    } else {
        s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, knots, REALSXP, o))?
    };
    let coeff_r = if coeff.bind(cx).sexptype() == REALSXP {
        coeff
    } else {
        s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, coeff, REALSXP, o))?
    };
    let x_r = if x.bind(cx).sexptype() == REALSXP {
        x
    } else {
        s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, x, REALSXP, o))?
    };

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

    let kk_owned = if try_real_slice(cx, knots_r).is_none() {
        let Some(v) = knots_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'knots'"));
        };
        Some(v)
    } else {
        None
    };
    let cc_owned = if try_real_slice(cx, coeff_r).is_none() {
        let Some(v) = coeff_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'coeff'"));
        };
        Some(v)
    } else {
        None
    };
    let xx_owned = if try_real_slice(cx, x_r).is_none() {
        let Some(v) = x_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'x'"));
        };
        Some(v)
    } else {
        None
    };

    let rval = {
        let kk = kk_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, knots_r).unwrap());
        let cc = cc_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, coeff_r).unwrap());
        let xx = xx_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, x_r).unwrap());
        let nk = kk.len();
        let n = xx.len();

        let mut sp = SplineState::new(ord_u, kk);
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
        rval
    };

    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&rval)?.finish().into())))
}

// R: splines/src/splines.c:spline_basis
pub fn spline_basis<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    knots: Root<'_>,
    order: Root<'_>,
    xvals: Root<'_>,
    derivs: Root<'_>,
) -> RResult<Root<'s>> {
    safepoint(cx)?;
    let knots_r = if knots.bind(cx).sexptype() == REALSXP {
        knots
    } else {
        s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, knots, REALSXP, o))?
    };
    let ord = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, order)?;
    let xvals_r = if xvals.bind(cx).sexptype() == REALSXP {
        xvals
    } else {
        s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, xvals, REALSXP, o))?
    };
    let derivs_r = if derivs.bind(cx).sexptype() == INTSXP {
        derivs
    } else {
        s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, derivs, INTSXP, o))?
    };

    if ord == NA_INTEGER || ord <= 0 {
        return Err(cx.error("'ord' must be a positive integer"));
    }
    let ord_u = ord as usize;

    let kk_owned = if try_real_slice(cx, knots_r).is_none() {
        let Some(v) = knots_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'knots'"));
        };
        Some(v)
    } else {
        None
    };
    let xx_owned = if try_real_slice(cx, xvals_r).is_none() {
        let Some(v) = xvals_r.bind(cx).as_vector::<f64>().map(copy_vec) else {
            return Err(cx.error("invalid 'xvals'"));
        };
        Some(v)
    } else {
        None
    };
    let ders_owned = if try_int_slice(cx, derivs_r).is_none() {
        let Some(v) = derivs_r.bind(cx).as_vector::<i32>().map(copy_vec) else {
            return Err(cx.error("invalid 'derivs'"));
        };
        Some(v)
    } else {
        None
    };

    let compute_res: Result<(Vec<f64>, Vec<i32>, usize), (usize, i32, usize)> = {
        let kk = kk_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, knots_r).unwrap());
        let xx = xx_owned.as_deref().unwrap_or_else(|| try_real_slice(cx, xvals_r).unwrap());
        let ders = ders_owned.as_deref().unwrap_or_else(|| try_int_slice(cx, derivs_r).unwrap());
        let nk = kk.len();
        let nx = xx.len();
        let nd = ders.len();

        let mut sp = SplineState::new(ord_u, kk);
        let mut val_m = vec![0.0f64; ord_u * nx];
        let mut ioff = vec![0i32; nx];
        let mut err = None;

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
                    err = Some((i, der_i, nd));
                    break;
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
        match err {
            Some(e) => Err(e),
            None => Ok((val_m, ioff, nx)),
        }
    };

    let (val_m, ioff, nx) = match compute_res {
        Ok(v) => v,
        Err((i, der_i, nd)) => {
            if nd == 1 {
                return Err(cx.error(&format!("derivs = {der_i} >= ord = {ord}, but should be in {{0,..,ord-1}}")));
            } else {
                return Err(
                    cx.error(&format!("derivs[{}] = {der_i} >= ord = {ord}, but should be in {{0,..,ord-1}}", i + 1))
                );
            }
        }
    };

    let val = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&val_m)?.finish().into())))?;
    let dim = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[ord, nx as i32])?.finish().into())))?;
    robigo_rtbuiltins::attrib::set_attrib(cx, val, b"dim", dim)?;
    let offsets = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&ioff)?.finish().into())))?;
    robigo_rtbuiltins::attrib::set_attrib(cx, val, b"Offsets", offsets)?;
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_cursor_linear(knots: &[f64], order: usize, x: f64) -> (isize, bool) {
        let nk = knots.len();
        let mut curs = -1isize;
        let mut boundary = false;
        for (i, &k) in knots.iter().enumerate() {
            if k >= x {
                curs = i as isize;
            }
            if k > x {
                break;
            }
        }
        let last_legit = nk as isize - order as isize;
        if curs > last_legit && last_legit >= 0 && x == knots[last_legit as usize] {
            boundary = true;
            curs = last_legit;
        }
        (curs, boundary)
    }

    #[test]
    fn set_cursor_matches_linear_on_all_edge_cases() {
        let knot_sets: &[&[f64]] = &[
            &[],
            &[0.0],
            &[0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
            &[0.0, 0.0, 0.0, 0.5, 0.5, 1.0, 1.0, 1.0],
            &[0.0, 0.0, 0.0, 0.0, 0.5, 1.0, 1.0, 1.0],
            &[-2.0, -1.0, 0.0, 0.0, 0.25, 0.5, 0.75, 1.0, 2.0],
            &[1.0, 0.0, 2.0, 1.5], // unsorted
            &[0.0, f64::NAN, 1.0], // NaN knot
        ];
        let xs = [
            f64::NEG_INFINITY,
            -3.0,
            -2.0,
            -0.5,
            -0.0,
            0.0,
            0.25,
            0.5,
            0.75,
            1.0,
            1.5,
            2.0,
            3.0,
            f64::INFINITY,
            f64::NAN,
        ];
        for &knots in knot_sets {
            for ord in 1..=5 {
                let mut sp = SplineState::new(ord, knots);
                // Forward, reverse, and interleaved order to stress cursor hints
                for &x in xs.iter().chain(xs.iter().rev()) {
                    let got_curs = sp.set_cursor(x);
                    let (exp_curs, exp_bnd) = set_cursor_linear(knots, ord, x);
                    assert_eq!((got_curs, sp.boundary), (exp_curs, exp_bnd), "knots={knots:?}, ord={ord}, x={x}");
                }
            }
        }
    }
}
