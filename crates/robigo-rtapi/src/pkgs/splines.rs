//! Thin C-ABI registration and `entry!` shims for the `splines` base package.
//!
//! Pure-Rust implementation lives in `robigo_stdpkgs::splines`.

use crate::pkgs::call_def;
use crate::rdynload::DllInfo;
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

crate::entry_internal! {
    [5] fn robigo_rtapi_splines_spline_value(
        knots: Sexp,
        coeff: Sexp,
        order: Sexp,
        x: Sexp,
        deriv: Sexp
    ) -> Sexp => |cx, s| {
        robigo_stdpkgs::splines::spline_value(cx, s, knots, coeff, order, x, deriv).map(|r| r.bind(cx).sexp())
    }

    [4] fn robigo_rtapi_splines_spline_basis(
        knots: Sexp,
        order: Sexp,
        xvals: Sexp,
        derivs: Sexp
    ) -> Sexp => |cx, s| {
        robigo_stdpkgs::splines::spline_basis(cx, s, knots, order, xvals, derivs).map(|r| r.bind(cx).sexp())
    }
}
