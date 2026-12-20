//! Pure-Rust port of GNU R 4.6.2's `grid/src/path.c`.

use super::gpar::{gcontext_from_gpar, resolve_gpar};
use super::grid::get_device;
use super::state::{GSS_GPAR, GSS_RESOLVINGPATH, grid_state_element, set_grid_state_element};
use super::util::{duplicate_root, get_list_element, inherits, int0, is_null, scalar_logical};
use crate::ge::{GContext, ge_host};
use robigo_rtcore::{Cx, RResult, Root, Scope, Sexp};

// R: grid/src/path.c:L_stroke
#[cold]
pub fn l_stroke(cx: &mut Cx, s: Scope<'_>, path: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentgp = grid_state_element(cx, s, dd, GSS_GPAR);
    let mut gc = GContext::default();
    gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;

    ge_host(cx).ge_mode(cx, 1, dd)?;
    let t = scalar_logical(cx, s, true)?;
    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, t);
    let res = ge_host(cx).ge_stroke(cx, path, &gc, dd);
    let f = scalar_logical(cx, s, false)?;
    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, f);
    ge_host(cx).ge_mode(cx, 0, dd)?;
    res?;
    Ok(cx.nil().sexp())
}

// R: grid/src/path.c:L_fill
#[cold]
pub fn l_fill(cx: &mut Cx, s: Scope<'_>, path: Root<'_>, rule: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let resolved_fill = resolve_gpar(cx, s, currentgp, false)?;
    let mut gc = GContext::default();
    gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;

    ge_host(cx).ge_mode(cx, 1, dd)?;
    let t = scalar_logical(cx, s, true)?;
    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, t);
    let rule_i = int0(cx, rule);
    let res = ge_host(cx).ge_fill(cx, path, rule_i, &gc, dd);
    let f = scalar_logical(cx, s, false)?;
    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, f);

    if !is_null(cx, resolved_fill) && inherits(cx, resolved_fill, b"GridGrobPattern") {
        let pat_r = s.root(cx, get_list_element(cx, resolved_fill, b"index"));
        ge_host(cx).release_pattern_ref(cx, dd, pat_r)?;
    }
    ge_host(cx).ge_mode(cx, 0, dd)?;
    res?;
    Ok(cx.nil().sexp())
}

// R: grid/src/path.c:L_fillStroke
#[cold]
pub fn l_fill_stroke(cx: &mut Cx, s: Scope<'_>, path: Root<'_>, rule: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let resolved_fill = resolve_gpar(cx, s, currentgp, false)?;
    let mut gc = GContext::default();
    gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;

    ge_host(cx).ge_mode(cx, 1, dd)?;
    let t = scalar_logical(cx, s, true)?;
    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, t);
    let rule_i = int0(cx, rule);
    let res = ge_host(cx).ge_fill_stroke(cx, path, rule_i, &gc, dd);
    let f = scalar_logical(cx, s, false)?;
    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, f);

    if !is_null(cx, resolved_fill) && inherits(cx, resolved_fill, b"GridGrobPattern") {
        let pat_r = s.root(cx, get_list_element(cx, resolved_fill, b"index"));
        ge_host(cx).release_pattern_ref(cx, dd, pat_r)?;
    }
    ge_host(cx).ge_mode(cx, 0, dd)?;
    res?;
    Ok(cx.nil().sexp())
}
