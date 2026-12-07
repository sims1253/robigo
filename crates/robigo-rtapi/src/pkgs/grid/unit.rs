//! Pure-Rust port of GNU R 4.6.2's `grid/src/unit.c`.

use super::gpar::gcontext_from_gpar;
use super::grid::get_viewport_transform;
use super::matrix::{inv_transform, location, location_x, location_y, rotation, trans};
use super::state::{GSS_CURRGROB, GSS_GPAR, GSS_SCALE, GSS_VP, grid_state_element, set_grid_state_element};
use super::util::{
    alloc_int, alloc_list_vec, alloc_real, alloc_str, call_grid_fn, duplicate_root, get_list_element, inherits, int0,
    is_null, is_string, r_len, real0, scalar_int, scalar_real, set_int_elt, set_real_elt, set_str_elt, set_vec_elt,
    vec_elt,
};
use super::viewport::{LViewportContext, fill_viewport_context_from_viewport};
use crate::graphics::abi::{GE_INCHES, GEDevDesc, RGeGcontext};
use crate::graphics::{
    GEExpressionHeight, GEExpressionMetric, GEExpressionWidth, GEStrHeight, GEStrMetric, GEStrWidth, fromDeviceHeight,
    fromDeviceWidth,
};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Ref, Root, Scope, Sexp};

// LNullArithmeticMode
pub(crate) const L_ADDING: i32 = 1;
pub(crate) const L_SUBTRACTING: i32 = 2;
pub(crate) const L_SUMMING: i32 = 3;
pub(crate) const L_PLAIN: i32 = 4;
pub(crate) const L_MAXIMISING: i32 = 5;
pub(crate) const L_MINIMISING: i32 = 6;
pub(crate) const L_MULTIPLYING: i32 = 7;

// LUnit
pub(crate) const L_NPC: i32 = 0;
pub(crate) const L_CM: i32 = 1;
pub(crate) const L_INCHES: i32 = 2;
pub(crate) const L_LINES: i32 = 3;
pub(crate) const L_NATIVE: i32 = 4;
pub(crate) const L_NULL: i32 = 5;
pub(crate) const L_SNPC: i32 = 6;
pub(crate) const L_MM: i32 = 7;
pub(crate) const L_POINTS: i32 = 8;
pub(crate) const L_PICAS: i32 = 9;
pub(crate) const L_BIGPOINTS: i32 = 10;
pub(crate) const L_DIDA: i32 = 11;
pub(crate) const L_CICERO: i32 = 12;
pub(crate) const L_SCALEDPOINTS: i32 = 13;
pub(crate) const L_STRINGWIDTH: i32 = 14;
pub(crate) const L_STRINGHEIGHT: i32 = 15;
pub(crate) const L_STRINGASCENT: i32 = 16;
pub(crate) const L_STRINGDESCENT: i32 = 17;
pub(crate) const L_CHAR: i32 = 18;
pub(crate) const L_GROBX: i32 = 19;
pub(crate) const L_GROBY: i32 = 20;
pub(crate) const L_GROBWIDTH: i32 = 21;
pub(crate) const L_GROBHEIGHT: i32 = 22;
pub(crate) const L_GROBASCENT: i32 = 23;
pub(crate) const L_GROBDESCENT: i32 = 24;
pub(crate) const L_MYLINES: i32 = 103;
pub(crate) const L_MYCHAR: i32 = 104;
pub(crate) const L_MYSTRINGWIDTH: i32 = 105;
pub(crate) const L_MYSTRINGHEIGHT: i32 = 106;
pub(crate) const L_SUM: i32 = 201;
pub(crate) const L_MIN: i32 = 202;
pub(crate) const L_MAX: i32 = 203;

#[inline]
fn is_absolute(x: i32) -> bool {
    x > 1000
        || (L_MYLINES..=L_MYSTRINGHEIGHT).contains(&x)
        || (x < L_GROBX && x > L_NPC && x != L_NATIVE && x != L_SNPC)
}

#[inline]
fn is_arith(x: i32) -> bool {
    (L_SUM..=L_MAX).contains(&x)
}

#[inline]
fn is_string_unit(x: i32) -> bool {
    (L_STRINGWIDTH..=L_STRINGDESCENT).contains(&x)
}

#[inline]
fn is_grob_unit(x: i32) -> bool {
    (L_GROBX..=L_GROBDESCENT).contains(&x)
}

fn set_unit_v2_class(cx: &mut Cx, s: Scope<'_>, x: Root<'_>) -> RResult<()> {
    let cl = alloc_str(cx, s, 2)?;
    set_str_elt(cx, s, cl, 0, b"unit")?;
    set_str_elt(cx, s, cl, 1, b"unit_v2")?;
    robigo_rtbuiltins::attrib::set::set_attrib(cx, x, b"class", cl)
}

fn make_simple_unit(cx: &mut Cx, s: Scope<'_>, values: Root<'_>, unit: Root<'_>) -> RResult<()> {
    robigo_rtbuiltins::attrib::set::set_attrib(cx, values, b"unit", unit)?;
    let classes = alloc_str(cx, s, 3)?;
    set_str_elt(cx, s, classes, 0, b"simpleUnit")?;
    set_str_elt(cx, s, classes, 1, b"unit")?;
    set_str_elt(cx, s, classes, 2, b"unit_v2")?;
    robigo_rtbuiltins::attrib::set::set_attrib(cx, values, b"class", classes)
}

// R: grid/src/unit.c:unit
pub(crate) fn make_unit<'s>(cx: &mut Cx, s: Scope<'s>, value: f64, unit_code: i32) -> RResult<Root<'s>> {
    let units = alloc_list_vec(cx, s, 1)?;
    let u = alloc_list_vec(cx, s, 3)?;
    let v = scalar_real(cx, s, value)?;
    let nil = s.root(cx, cx.nil());
    let uc = scalar_int(cx, s, unit_code)?;
    set_vec_elt(cx, u, 0, v);
    set_vec_elt(cx, u, 1, nil);
    set_vec_elt(cx, u, 2, uc);
    set_vec_elt(cx, units, 0, u);
    set_unit_v2_class(cx, s, units)?;
    Ok(units)
}

#[inline]
fn is_simple_unit(cx: &Cx, u: Root<'_>) -> bool {
    inherits(cx, u, b"simpleUnit")
}

#[inline]
fn is_new_unit(cx: &Cx, u: Root<'_>) -> bool {
    inherits(cx, u, b"unit_v2")
}

fn upgrade_unit<'s>(cx: &mut Cx, s: Scope<'s>, u: Root<'_>) -> RResult<Root<'s>> {
    call_grid_fn(cx, s, b"upgradeUnit", &[u])
}

fn simple_unit_code(cx: &Cx, u: Root<'_>) -> i32 {
    robigo_rtbuiltins::attrib::get_value(u.bind(cx), b"unit")
        .and_then(|v| v.as_vector::<i32>())
        .map_or(0, |iv| iv.get(0))
}

// R: grid/src/unit.c:unitScalar
fn unit_scalar<'s>(cx: &mut Cx, s: Scope<'s>, u: Root<'_>, index: usize) -> RResult<Root<'s>> {
    let l = r_len(cx, u);
    if l == 0 {
        return Err(cx.error("Cannot create unit scalar from 0-length unit vector"));
    }
    let i = index % l;
    if is_simple_unit(cx, u) {
        let val = u.bind(cx).as_vector::<f64>().map_or(0.0, |v| v.get(i));
        let uc = simple_unit_code(cx, u);
        let new_u = alloc_list_vec(cx, s, 3)?;
        let rv = scalar_real(cx, s, val)?;
        let nil = s.root(cx, cx.nil());
        let iv = scalar_int(cx, s, uc)?;
        set_vec_elt(cx, new_u, 0, rv);
        set_vec_elt(cx, new_u, 1, nil);
        set_vec_elt(cx, new_u, 2, iv);
        return Ok(new_u);
    }
    if is_new_unit(cx, u) {
        return Ok(vec_elt(cx, s, u, i));
    }
    let u2 = upgrade_unit(cx, s, u)?;
    unit_scalar(cx, s, u2, i)
}

#[inline]
fn u_value(cx: &Cx, s: Scope<'_>, u: Root<'_>) -> f64 {
    real0(cx, vec_elt(cx, s, u, 0))
}

#[inline]
fn u_data<'s>(cx: &Cx, s: Scope<'s>, u: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, u, 1)
}

#[inline]
fn u_unit(cx: &Cx, s: Scope<'_>, u: Root<'_>) -> i32 {
    int0(cx, vec_elt(cx, s, u, 2))
}

pub(crate) fn unit_value(cx: &mut Cx, s: Scope<'_>, u: Root<'_>, index: usize) -> RResult<f64> {
    if is_simple_unit(cx, u) {
        let l = r_len(cx, u);
        return Ok(u.bind(cx).as_vector::<f64>().map_or(0.0, |v| v.get(index % l)));
    }
    let sc = unit_scalar(cx, s, u, index)?;
    Ok(u_value(cx, s, sc))
}

pub(crate) fn unit_unit(cx: &mut Cx, s: Scope<'_>, u: Root<'_>, index: usize) -> RResult<i32> {
    if is_simple_unit(cx, u) {
        return Ok(simple_unit_code(cx, u));
    }
    let sc = unit_scalar(cx, s, u, index)?;
    Ok(u_unit(cx, s, sc))
}

pub(crate) fn unit_data<'s>(cx: &mut Cx, s: Scope<'s>, u: Root<'_>, index: usize) -> RResult<Root<'s>> {
    if is_simple_unit(cx, u) {
        return Ok(s.root(cx, cx.nil()));
    }
    let sc = unit_scalar(cx, s, u, index)?;
    Ok(u_data(cx, s, sc))
}

pub(crate) fn unit_length(cx: &mut Cx, s: Scope<'_>, u: Root<'_>) -> RResult<usize> {
    if is_new_unit(cx, u) {
        return Ok(r_len(cx, u));
    }
    let u2 = upgrade_unit(cx, s, u)?;
    Ok(r_len(cx, u2))
}

fn evaluate_null_unit(value: f64, this_cm: f64, null_layout_mode: i32, null_arith_mode: i32) -> f64 {
    if null_layout_mode == 0 {
        match null_arith_mode {
            L_PLAIN | L_ADDING | L_SUBTRACTING | L_SUMMING | L_MULTIPLYING | L_MAXIMISING => 0.0,
            L_MINIMISING => this_cm,
            _ => value,
        }
    } else {
        value
    }
}

// R: grid/src/unit.c:pureNullUnitValue
pub(crate) fn pure_null_unit_value(cx: &mut Cx, s: Scope<'_>, u: Root<'_>, index: usize) -> RResult<f64> {
    let unit_code = unit_unit(cx, s, u, index)?;
    let value = unit_value(cx, s, u, index)?;
    match unit_code {
        L_SUM => {
            let data = unit_data(cx, s, u, index)?;
            let n = unit_length(cx, s, data)?;
            let mut result = 0.0;
            for i in 0..n {
                result += pure_null_unit_value(cx, s, data, i)?;
            }
            Ok(result * value)
        }
        L_MIN => {
            let data = unit_data(cx, s, u, index)?;
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MAX;
            for i in 0..n {
                let temp = pure_null_unit_value(cx, s, data, i)?;
                if temp < result {
                    result = temp;
                }
            }
            Ok(result * value)
        }
        L_MAX => {
            let data = unit_data(cx, s, u, index)?;
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MIN_POSITIVE; // C DBL_MIN
            for i in 0..n {
                let temp = pure_null_unit_value(cx, s, data, i)?;
                if temp > result {
                    result = temp;
                }
            }
            Ok(result * value)
        }
        _ => Ok(value),
    }
}

fn resolve_grob_path<'s>(cx: &mut Cx, s: Scope<'s>, grob: Root<'_>, savedgrob: Root<'_>) -> RResult<Root<'s>> {
    if !inherits(cx, grob, b"gPath") {
        return Ok(s.root(cx, grob.bind(cx)));
    }
    let name = s.root(cx, get_list_element(cx, grob, b"name"));
    if is_null(cx, savedgrob) {
        call_grid_fn(cx, s, b"findGrobinDL", &[name])
    } else {
        let children = s.root(cx, get_list_element(cx, savedgrob, b"children"));
        call_grid_fn(cx, s, b"findGrobinChildren", &[name, children])
    }
}

// R: grid/src/unit.c:pureNullUnit
pub(crate) fn pure_null_unit(cx: &mut Cx, s: Scope<'_>, u: Root<'_>, index: usize, dd: *mut GEDevDesc) -> RResult<i32> {
    let unit_code = unit_unit(cx, s, u, index)?;
    if is_arith(unit_code) {
        let data = unit_data(cx, s, u, index)?;
        let n = unit_length(cx, s, data)?;
        let mut result = 1;
        let mut i = 0;
        while result != 0 && i < n {
            result = i32::from(result != 0 && pure_null_unit(cx, s, data, i, dd)? != 0);
            i += 1;
        }
        return Ok(result);
    }
    if unit_code == L_GROBWIDTH || unit_code == L_GROBHEIGHT {
        let grob_raw = unit_data(cx, s, u, index)?;
        let savedgpar = grid_state_element(cx, s, dd, GSS_GPAR);
        let savedgrob = grid_state_element(cx, s, dd, GSS_CURRGROB);
        let res = (|| -> RResult<i32> {
            let grob = resolve_grob_path(cx, s, grob_raw, savedgrob)?;
            let updated = call_grid_fn(cx, s, b"preDraw", &[grob])?;
            let dim_fn: &[u8] = if unit_code == L_GROBWIDTH { b"width" } else { b"height" };
            let dim_res = call_grid_fn(cx, s, dim_fn, &[updated]);
            let result = match dim_res {
                Ok(dim) => pure_null_unit(cx, s, dim, 0, dd),
                Err(e) => Err(e),
            };
            let post_res = call_grid_fn(cx, s, b"postDraw", &[updated]);
            let val = result?;
            post_res?;
            Ok(val)
        })();
        set_grid_state_element(cx, dd, GSS_GPAR, savedgpar);
        set_grid_state_element(cx, dd, GSS_CURRGROB, savedgrob);
        return res;
    }
    Ok(i32::from(unit_code == L_NULL))
}

// R: grid/src/unit.c:evaluateGrobUnit
#[allow(clippy::too_many_arguments)]
fn evaluate_grob_unit(
    cx: &mut Cx,
    s: Scope<'_>,
    value: f64,
    grob_raw: Root<'_>,
    null_l_mode: i32,
    null_a_mode: i32,
    eval_type: i32,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    // SAFETY: live GEDevDesc.
    let record = unsafe {
        let r = (*dd).record_graphics;
        (*dd).record_graphics = 0;
        r
    };
    let inner = (|| -> RResult<f64> {
        let currentvp = grid_state_element(cx, s, dd, GSS_VP);
        let (_, _, saved_transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
        let savedgpar = grid_state_element(cx, s, dd, GSS_GPAR);
        let savedgrob = grid_state_element(cx, s, dd, GSS_CURRGROB);
        let grob_res = (|| -> RResult<f64> {
            let grob = resolve_grob_path(cx, s, grob_raw, savedgrob)?;
            let updated = call_grid_fn(cx, s, b"preDraw", &[grob])?;
            let eval_res = (|| -> RResult<f64> {
                let cur_vp = grid_state_element(cx, s, dd, GSS_VP);
                let cur_gp = grid_state_element(cx, s, dd, GSS_GPAR);
                let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, cur_vp, dd)?;
                let vpc = fill_viewport_context_from_viewport(cx, cur_vp);

                let mut unitx = s.root(cx, cx.nil());
                let mut unity = s.root(cx, cx.nil());
                match eval_type {
                    0 | 1 => {
                        let val = scalar_real(cx, s, value)?;
                        unitx = call_grid_fn(cx, s, b"xDetails", &[updated, val])?;
                        unity = call_grid_fn(cx, s, b"yDetails", &[updated, val])?;
                    }
                    2 => {
                        unitx = call_grid_fn(cx, s, b"width", &[updated])?;
                    }
                    3 => {
                        unity = call_grid_fn(cx, s, b"height", &[updated])?;
                    }
                    4 => {
                        unity = call_grid_fn(cx, s, b"ascentDetails", &[updated])?;
                    }
                    5 => {
                        unity = call_grid_fn(cx, s, b"descentDetails", &[updated])?;
                    }
                    _ => {}
                }

                let mut gc = RGeGcontext::zeroed();
                gcontext_from_gpar(cx, s, cur_gp, 0, &mut gc, dd)?;

                let result = match eval_type {
                    0 | 1 => {
                        if eval_type != 0 && pure_null_unit(cx, s, unity, 0, dd)? != 0 {
                            evaluate_null_unit(
                                pure_null_unit_value(cx, s, unity, 0)?,
                                vp_w_cm,
                                null_l_mode,
                                null_a_mode,
                            )
                        } else if pure_null_unit(cx, s, unitx, 0, dd)? != 0 {
                            evaluate_null_unit(
                                pure_null_unit_value(cx, s, unitx, 0)?,
                                vp_w_cm,
                                null_l_mode,
                                null_a_mode,
                            )
                        } else {
                            let invt = inv_transform(cx, &saved_transform)?;
                            let (xx, yy) =
                                transform_locn(cx, s, unitx, unity, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
                            let lout = trans(location(xx, yy), &invt);
                            if eval_type != 0 { location_y(lout) } else { location_x(lout) }
                        }
                    }
                    2 => {
                        if pure_null_unit(cx, s, unitx, 0, dd)? != 0 {
                            evaluate_null_unit(
                                pure_null_unit_value(cx, s, unitx, 0)?,
                                vp_w_cm,
                                null_l_mode,
                                null_a_mode,
                            )
                        } else {
                            transform_width_to_inches(cx, s, unitx, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?
                        }
                    }
                    3..=5 => {
                        if pure_null_unit(cx, s, unity, 0, dd)? != 0 {
                            evaluate_null_unit(
                                pure_null_unit_value(cx, s, unity, 0)?,
                                vp_w_cm,
                                null_l_mode,
                                null_a_mode,
                            )
                        } else {
                            transform_height_to_inches(cx, s, unity, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?
                        }
                    }
                    _ => 0.0,
                };
                Ok(result)
            })();
            let post_res = call_grid_fn(cx, s, b"postDraw", &[updated]);
            let val = eval_res?;
            post_res?;
            Ok(val)
        })();
        set_grid_state_element(cx, dd, GSS_GPAR, savedgpar);
        set_grid_state_element(cx, dd, GSS_CURRGROB, savedgrob);
        grob_res
    })();
    // SAFETY: live GEDevDesc.
    unsafe { (*dd).record_graphics = record };
    inner
}

fn char_ce(enc: Encoding) -> i32 {
    match enc {
        Encoding::Utf8 => 1,
        Encoding::Latin1 => 2,
        Encoding::Bytes => 3,
        Encoding::Native => 0,
    }
}

// R: grid/src/unit.c:transform
#[allow(clippy::too_many_arguments)]
fn transform_val(
    cx: &mut Cx,
    s: Scope<'_>,
    value: f64,
    unit_code: i32,
    data: Root<'_>,
    gc: &RGeGcontext,
    this_cm: f64,
    other_cm: f64,
    null_l_mode: i32,
    null_a_mode: i32,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let mut result = match unit_code {
        L_NPC => (value * this_cm) / 2.54,
        L_CM => value / 2.54,
        L_INCHES => value,
        L_CHAR | L_MYCHAR => (value * gc.ps * gc.cex) / 72.0,
        L_LINES | L_MYLINES => (value * gc.ps * gc.cex * gc.lineheight) / 72.0,
        L_SNPC => {
            if this_cm <= other_cm {
                (value * this_cm) / 2.54
            } else {
                (value * other_cm) / 2.54
            }
        }
        L_MM => (value / 10.0) / 2.54,
        L_POINTS => value / 72.27,
        L_PICAS => (value * 12.0) / 72.27,
        L_BIGPOINTS => value / 72.0,
        L_DIDA => value / 1157.0 * 1238.0 / 72.27,
        L_CICERO => value * 12.0 / 1157.0 * 1238.0 / 72.27,
        L_SCALEDPOINTS => value / 65536.0 / 72.27,
        L_STRINGWIDTH | L_MYSTRINGWIDTH => {
            let is_expr = data.bind(cx).sexptype() == EXPRSXP;
            let gc_ptr: *const RGeGcontext = gc;
            if is_expr {
                let expr_r = s.root(cx, data.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
                let expr = expr_r.bind(cx).sexp();
                let w = super::util::with_c_device_roots(cx, &[data, expr_r], move || {
                    // SAFETY: live GEDevDesc, RGeGcontext, and pinned Sexp.
                    unsafe { fromDeviceWidth(GEExpressionWidth(expr, gc_ptr, dd), GE_INCHES, dd) }
                })?;
                value * w
            } else {
                let (cstr, enc) = {
                    let ch = data.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
                    let enc = char_ce(ch.enc());
                    let cstr = super::util::cstr_trunc_nul(ch.bytes());
                    (cstr, enc)
                };
                let cptr = cstr.as_ptr();
                let w = super::util::with_c_device(cx, move || {
                    // SAFETY: live GEDevDesc, RGeGcontext, and NUL-terminated string.
                    unsafe { fromDeviceWidth(GEStrWidth(cptr, enc, gc_ptr, dd), GE_INCHES, dd) }
                })?;
                value * w
            }
        }
        L_STRINGHEIGHT | L_MYSTRINGHEIGHT => {
            let is_expr = data.bind(cx).sexptype() == EXPRSXP;
            let gc_ptr: *const RGeGcontext = gc;
            if is_expr {
                let expr_r = s.root(cx, data.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
                let expr = expr_r.bind(cx).sexp();
                let h = super::util::with_c_device_roots(cx, &[data, expr_r], move || {
                    // SAFETY: live GEDevDesc, RGeGcontext, and pinned Sexp.
                    unsafe { fromDeviceHeight(GEExpressionHeight(expr, gc_ptr, dd), GE_INCHES, dd) }
                })?;
                value * h
            } else {
                let (cstr, enc) = {
                    let ch = data.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
                    let enc = char_ce(ch.enc());
                    let cstr = super::util::cstr_trunc_nul(ch.bytes());
                    (cstr, enc)
                };
                let cptr = cstr.as_ptr();
                let h = super::util::with_c_device(cx, move || {
                    // SAFETY: live GEDevDesc, RGeGcontext, and NUL-terminated string.
                    unsafe { fromDeviceHeight(GEStrHeight(cptr, enc, gc_ptr, dd), GE_INCHES, dd) }
                })?;
                value * h
            }
        }
        L_STRINGASCENT | L_STRINGDESCENT => {
            let is_expr = data.bind(cx).sexptype() == EXPRSXP;
            let gc_ptr: *const RGeGcontext = gc;
            let (asc, dsc) = if is_expr {
                let expr_r = s.root(cx, data.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
                let expr = expr_r.bind(cx).sexp();
                super::util::with_c_device_roots(cx, &[data, expr_r], move || {
                    let (mut asc, mut dsc, mut wid) = (0.0f64, 0.0f64, 0.0f64);
                    // SAFETY: live GEDevDesc, RGeGcontext, and pinned Sexp.
                    unsafe { GEExpressionMetric(expr, gc_ptr, &mut asc, &mut dsc, &mut wid, dd) };
                    (asc, dsc)
                })?
            } else {
                let (cstr, enc) = {
                    let ch = data.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
                    let enc = char_ce(ch.enc());
                    let cstr = super::util::cstr_trunc_nul(ch.bytes());
                    (cstr, enc)
                };
                let cptr = cstr.as_ptr();
                super::util::with_c_device(cx, move || {
                    let (mut asc, mut dsc, mut wid) = (0.0f64, 0.0f64, 0.0f64);
                    // SAFETY: live GEDevDesc, RGeGcontext, and NUL-terminated string.
                    unsafe { GEStrMetric(cptr, enc, gc_ptr, &mut asc, &mut dsc, &mut wid, dd) };
                    (asc, dsc)
                })?
            };
            let metric = if unit_code == L_STRINGASCENT { asc } else { dsc };
            // SAFETY: live GEDevDesc.
            value * unsafe { fromDeviceHeight(metric, GE_INCHES, dd) }
        }
        L_GROBX => evaluate_grob_unit(cx, s, value, data, null_l_mode, null_a_mode, 0, dd)?,
        L_GROBY => evaluate_grob_unit(cx, s, value, data, null_l_mode, null_a_mode, 1, dd)?,
        L_GROBWIDTH => value * evaluate_grob_unit(cx, s, 1.0, data, null_l_mode, null_a_mode, 2, dd)?,
        L_GROBHEIGHT => value * evaluate_grob_unit(cx, s, 1.0, data, null_l_mode, null_a_mode, 3, dd)?,
        L_GROBASCENT => value * evaluate_grob_unit(cx, s, 1.0, data, null_l_mode, null_a_mode, 4, dd)?,
        L_GROBDESCENT => value * evaluate_grob_unit(cx, s, 1.0, data, null_l_mode, null_a_mode, 5, dd)?,
        L_NULL => evaluate_null_unit(value, this_cm, null_l_mode, null_a_mode),
        _ => return Err(cx.error("invalid unit or unit not yet implemented")),
    };

    if matches!(
        unit_code,
        L_INCHES | L_CM | L_MM | L_POINTS | L_PICAS | L_BIGPOINTS | L_DIDA | L_CICERO | L_SCALEDPOINTS
    ) {
        result *= real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn transform_location(
    cx: &mut Cx,
    s: Scope<'_>,
    loc: f64,
    unit_code: i32,
    data: Root<'_>,
    scalemin: f64,
    scalemax: f64,
    gc: &RGeGcontext,
    this_cm: f64,
    other_cm: f64,
    null_l_mode: i32,
    null_a_mode: i32,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    if unit_code == L_NATIVE {
        Ok(((loc - scalemin) / (scalemax - scalemin)) * this_cm / 2.54)
    } else {
        transform_val(cx, s, loc, unit_code, data, gc, this_cm, other_cm, null_l_mode, null_a_mode, dd)
    }
}

#[allow(clippy::too_many_arguments)]
fn transform_dimension(
    cx: &mut Cx,
    s: Scope<'_>,
    dim: f64,
    unit_code: i32,
    data: Root<'_>,
    scalemin: f64,
    scalemax: f64,
    gc: &RGeGcontext,
    this_cm: f64,
    other_cm: f64,
    null_l_mode: i32,
    null_a_mode: i32,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    if unit_code == L_NATIVE {
        Ok((dim / (scalemax - scalemin)) * this_cm / 2.54)
    } else {
        transform_val(cx, s, dim, unit_code, data, gc, this_cm, other_cm, null_l_mode, null_a_mode, dd)
    }
}

// R: grid/src/unit.c:transformX
#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_x(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    null_l_mode: i32,
    null_a_mode: i32,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let unit_code = unit_unit(cx, s, x, index)?;
    let value = unit_value(cx, s, x, index)?;
    let data = unit_data(cx, s, x, index)?;
    match unit_code {
        L_SUM => {
            let n = unit_length(cx, s, data)?;
            let mut result = 0.0;
            for i in 0..n {
                result += transform_x(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_SUMMING, dd)?;
            }
            Ok(result * value)
        }
        L_MIN => {
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MAX;
            for i in 0..n {
                let t = transform_x(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_MINIMISING, dd)?;
                if t < result {
                    result = t;
                }
            }
            Ok(result * value)
        }
        L_MAX => {
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MIN_POSITIVE;
            for i in 0..n {
                let t = transform_x(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_MAXIMISING, dd)?;
                if t > result {
                    result = t;
                }
            }
            Ok(result * value)
        }
        _ => {
            let am = if null_a_mode != 0 { null_a_mode } else { L_PLAIN };
            transform_location(
                cx,
                s,
                value,
                unit_code,
                data,
                vpc.xscalemin,
                vpc.xscalemax,
                gc,
                width_cm,
                height_cm,
                null_l_mode,
                am,
                dd,
            )
        }
    }
}

// R: grid/src/unit.c:transformY
#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_y(
    cx: &mut Cx,
    s: Scope<'_>,
    y: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    null_l_mode: i32,
    null_a_mode: i32,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let unit_code = unit_unit(cx, s, y, index)?;
    let value = unit_value(cx, s, y, index)?;
    let data = unit_data(cx, s, y, index)?;
    match unit_code {
        L_SUM => {
            let n = unit_length(cx, s, data)?;
            let mut result = 0.0;
            for i in 0..n {
                result += transform_y(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_SUMMING, dd)?;
            }
            Ok(result * value)
        }
        L_MIN => {
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MAX;
            for i in 0..n {
                let t = transform_y(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_MINIMISING, dd)?;
                if t < result {
                    result = t;
                }
            }
            Ok(result * value)
        }
        L_MAX => {
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MIN_POSITIVE;
            for i in 0..n {
                let t = transform_y(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_MAXIMISING, dd)?;
                if t > result {
                    result = t;
                }
            }
            Ok(result * value)
        }
        _ => {
            let am = if null_a_mode != 0 { null_a_mode } else { L_PLAIN };
            transform_location(
                cx,
                s,
                value,
                unit_code,
                data,
                vpc.yscalemin,
                vpc.yscalemax,
                gc,
                height_cm,
                width_cm,
                null_l_mode,
                am,
                dd,
            )
        }
    }
}

// R: grid/src/unit.c:transformWidth
#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_width(
    cx: &mut Cx,
    s: Scope<'_>,
    width: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    null_l_mode: i32,
    null_a_mode: i32,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let unit_code = unit_unit(cx, s, width, index)?;
    let value = unit_value(cx, s, width, index)?;
    let data = unit_data(cx, s, width, index)?;
    match unit_code {
        L_SUM => {
            let n = unit_length(cx, s, data)?;
            let mut result = 0.0;
            for i in 0..n {
                result += transform_width(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_SUMMING, dd)?;
            }
            Ok(result * value)
        }
        L_MIN => {
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MAX;
            for i in 0..n {
                let t = transform_width(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_MINIMISING, dd)?;
                if t < result {
                    result = t;
                }
            }
            Ok(result * value)
        }
        L_MAX => {
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MIN_POSITIVE;
            for i in 0..n {
                let t = transform_width(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_MAXIMISING, dd)?;
                if t > result {
                    result = t;
                }
            }
            Ok(result * value)
        }
        _ => {
            let am = if null_a_mode != 0 { null_a_mode } else { L_PLAIN };
            transform_dimension(
                cx,
                s,
                value,
                unit_code,
                data,
                vpc.xscalemin,
                vpc.xscalemax,
                gc,
                width_cm,
                height_cm,
                null_l_mode,
                am,
                dd,
            )
        }
    }
}

// R: grid/src/unit.c:transformHeight
#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_height(
    cx: &mut Cx,
    s: Scope<'_>,
    height: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    null_l_mode: i32,
    null_a_mode: i32,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let unit_code = unit_unit(cx, s, height, index)?;
    let value = unit_value(cx, s, height, index)?;
    let data = unit_data(cx, s, height, index)?;
    match unit_code {
        L_SUM => {
            let n = unit_length(cx, s, data)?;
            let mut result = 0.0;
            for i in 0..n {
                result += transform_height(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_SUMMING, dd)?;
            }
            Ok(result * value)
        }
        L_MIN => {
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MAX;
            for i in 0..n {
                let t = transform_height(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_MINIMISING, dd)?;
                if t < result {
                    result = t;
                }
            }
            Ok(result * value)
        }
        L_MAX => {
            let n = unit_length(cx, s, data)?;
            let mut result = f64::MIN_POSITIVE;
            for i in 0..n {
                let t = transform_height(cx, s, data, i, vpc, gc, width_cm, height_cm, null_l_mode, L_MAXIMISING, dd)?;
                if t > result {
                    result = t;
                }
            }
            Ok(result * value)
        }
        _ => {
            let am = if null_a_mode != 0 { null_a_mode } else { L_PLAIN };
            transform_dimension(
                cx,
                s,
                value,
                unit_code,
                data,
                vpc.yscalemin,
                vpc.yscalemax,
                gc,
                height_cm,
                width_cm,
                null_l_mode,
                am,
                dd,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_x_to_inches(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    transform_x(cx, s, x, index, vpc, gc, width_cm, height_cm, 0, 0, dd)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_y_to_inches(
    cx: &mut Cx,
    s: Scope<'_>,
    y: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    transform_y(cx, s, y, index, vpc, gc, width_cm, height_cm, 0, 0, dd)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_locn(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    dd: *mut GEDevDesc,
    t: &super::matrix::LTransform,
) -> RResult<(f64, f64)> {
    let xx = transform_x_to_inches(cx, s, x, index, vpc, gc, width_cm, height_cm, dd)?;
    let yy = transform_y_to_inches(cx, s, y, index, vpc, gc, width_cm, height_cm, dd)?;
    let lout = trans(location(xx, yy), t);
    Ok((location_x(lout), location_y(lout)))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_width_to_inches(
    cx: &mut Cx,
    s: Scope<'_>,
    w: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    transform_width(cx, s, w, index, vpc, gc, width_cm, height_cm, 0, 0, dd)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_height_to_inches(
    cx: &mut Cx,
    s: Scope<'_>,
    h: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    transform_height(cx, s, h, index, vpc, gc, width_cm, height_cm, 0, 0, dd)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_dimn(
    cx: &mut Cx,
    s: Scope<'_>,
    w: Root<'_>,
    h: Root<'_>,
    index: usize,
    vpc: &LViewportContext,
    gc: &RGeGcontext,
    width_cm: f64,
    height_cm: f64,
    dd: *mut GEDevDesc,
    rotation_angle: f64,
) -> RResult<(f64, f64)> {
    let ww = transform_width_to_inches(cx, s, w, index, vpc, gc, width_cm, height_cm, dd)?;
    let hh = transform_height_to_inches(cx, s, h, index, vpc, gc, width_cm, height_cm, dd)?;
    let r = rotation(rotation_angle);
    let dout = trans(location(ww, hh), &r);
    Ok((location_x(dout), location_y(dout)))
}

// R: grid/src/unit.c:transformFromINCHES
#[allow(clippy::too_many_arguments)]
fn transform_from_inches(
    cx: &mut Cx,
    s: Scope<'_>,
    value: f64,
    unit_code: i32,
    gc: &RGeGcontext,
    this_cm: f64,
    other_cm: f64,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let mut result = match unit_code {
        L_NPC => value / (this_cm / 2.54),
        L_CM => value * 2.54,
        L_INCHES => value,
        L_CHAR => (value * 72.0) / (gc.ps * gc.cex),
        L_LINES => (value * 72.0) / (gc.ps * gc.cex * gc.lineheight),
        L_SNPC => {
            if this_cm < 1e-6 || other_cm < 1e-6 {
                if value != 0.0 {
                    return Err(cx.error("Viewport has zero dimension(s)"));
                }
                value
            } else if this_cm <= other_cm {
                value / (this_cm / 2.54)
            } else {
                value / (other_cm / 2.54)
            }
        }
        L_MM => value * 2.54 * 10.0,
        L_POINTS => value * 72.27,
        L_PICAS => value / 12.0 * 72.27,
        L_BIGPOINTS => value * 72.0,
        L_DIDA => value / 1238.0 * 1157.0 * 72.27,
        L_CICERO => value / 1238.0 * 1157.0 * 72.27 / 12.0,
        L_SCALEDPOINTS => value * 65536.0 * 72.27,
        _ => return Err(cx.error("invalid unit or unit not yet implemented")),
    };
    if matches!(
        unit_code,
        L_INCHES | L_CM | L_MM | L_POINTS | L_PICAS | L_BIGPOINTS | L_DIDA | L_CICERO | L_SCALEDPOINTS
    ) {
        result /= real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_xy_from_inches(
    cx: &mut Cx,
    s: Scope<'_>,
    loc: f64,
    unit_code: i32,
    scalemin: f64,
    scalemax: f64,
    gc: &RGeGcontext,
    this_cm: f64,
    other_cm: f64,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    if (unit_code == L_NATIVE || unit_code == L_NPC) && this_cm < 1e-6 {
        if loc != 0.0 {
            return Err(cx.error("Viewport has zero dimension(s)"));
        }
        return Ok(loc);
    }
    if unit_code == L_NATIVE {
        Ok(scalemin + (loc / (this_cm / 2.54)) * (scalemax - scalemin))
    } else {
        transform_from_inches(cx, s, loc, unit_code, gc, this_cm, other_cm, dd)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn transform_wh_from_inches(
    cx: &mut Cx,
    s: Scope<'_>,
    dim: f64,
    unit_code: i32,
    scalemin: f64,
    scalemax: f64,
    gc: &RGeGcontext,
    this_cm: f64,
    other_cm: f64,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    if (unit_code == L_NATIVE || unit_code == L_NPC) && this_cm < 1e-6 {
        if dim != 0.0 {
            return Err(cx.error("Viewport has zero dimension(s)"));
        }
        return Ok(dim);
    }
    if unit_code == L_NATIVE {
        Ok((dim / (this_cm / 2.54)) * (scalemax - scalemin))
    } else {
        transform_from_inches(cx, s, dim, unit_code, gc, this_cm, other_cm, dd)
    }
}

pub(crate) fn transform_xy_to_npc(cx: &mut Cx, x: f64, from: i32, min: f64, max: f64) -> RResult<f64> {
    match from {
        L_NPC => Ok(x),
        L_NATIVE => Ok((x - min) / (max - min)),
        _ => Err(cx.error("Unsupported unit conversion")),
    }
}

pub(crate) fn transform_wh_to_npc(cx: &mut Cx, x: f64, from: i32, min: f64, max: f64) -> RResult<f64> {
    match from {
        L_NPC => Ok(x),
        L_NATIVE => Ok(x / (max - min)),
        _ => Err(cx.error("Unsupported unit conversion")),
    }
}

pub(crate) fn transform_xy_from_npc(cx: &mut Cx, x: f64, to: i32, min: f64, max: f64) -> RResult<f64> {
    match to {
        L_NPC => Ok(x),
        L_NATIVE => Ok(min + x * (max - min)),
        _ => Err(cx.error("Unsupported unit conversion")),
    }
}

pub(crate) fn transform_wh_from_npc(cx: &mut Cx, x: f64, to: i32, min: f64, max: f64) -> RResult<f64> {
    match to {
        L_NPC => Ok(x),
        L_NATIVE => Ok(x * (max - min)),
        _ => Err(cx.error("Unsupported unit conversion")),
    }
}

static UNIT_TABLE: &[(&[u8], i32)] = &[
    (b"npc", 0),
    (b"cm", 1),
    (b"inches", 2),
    (b"lines", 3),
    (b"native", 4),
    (b"null", 5),
    (b"snpc", 6),
    (b"mm", 7),
    (b"points", 8),
    (b"picas", 9),
    (b"bigpts", 10),
    (b"dida", 11),
    (b"cicero", 12),
    (b"scaledpts", 13),
    (b"strwidth", 14),
    (b"strheight", 15),
    (b"strascent", 16),
    (b"strdescent", 17),
    (b"char", 18),
    (b"grobx", 19),
    (b"groby", 20),
    (b"grobwidth", 21),
    (b"grobheight", 22),
    (b"grobascent", 23),
    (b"grobdescent", 24),
    (b"mylines", 103),
    (b"mychar", 104),
    (b"mystrwidth", 105),
    (b"mystrheight", 106),
    (b"sum", 201),
    (b"min", 202),
    (b"max", 203),
    (b"centimetre", 1001),
    (b"centimetres", 1001),
    (b"centimeter", 1001),
    (b"centimeters", 1001),
    (b"in", 1002),
    (b"inch", 1002),
    (b"line", 1003),
    (b"millimetre", 1007),
    (b"millimetres", 1007),
    (b"millimeter", 1007),
    (b"millimeters", 1007),
    (b"point", 1008),
    (b"pt", 1008),
];

fn convert_unit_name(cx: &mut Cx, unit: Root<'_>, index: usize) -> RResult<i32> {
    let found = {
        let sv = unit.bind(cx).as_vector::<Char<'_>>().unwrap();
        let bytes = sv.get(index).bytes();
        UNIT_TABLE.iter().find(|&&(nm, _)| nm == bytes).map(|&(_, code)| if code > 1000 { code - 1000 } else { code })
    };
    found.ok_or_else(|| cx.error("Invalid unit"))
}

// R: grid/src/unit.c:validUnits
#[cold]
pub(crate) fn valid_units_root<'s>(cx: &mut Cx, s: Scope<'s>, units: Root<'_>) -> RResult<Root<'s>> {
    let n = r_len(cx, units);
    if n == 0 {
        return Err(cx.error("'units' must be of length > 0"));
    }
    if !is_string(cx, units) {
        return Err(cx.error("'units' must be character"));
    }
    let answer = alloc_int(cx, s, n)?;
    for i in 0..n {
        let code = convert_unit_name(cx, units, i)?;
        set_int_elt(cx, answer, i, code);
    }
    Ok(answer)
}

#[cold]
pub(crate) fn valid_units(cx: &mut Cx, s: Scope<'_>, units: Root<'_>) -> RResult<Sexp> {
    Ok(valid_units_root(cx, s, units)?.bind(cx).sexp())
}

// R: grid/src/unit.c:validData
fn valid_data<'s>(cx: &mut Cx, s: Scope<'s>, mut data: Root<'s>, val_units: Root<'_>, n: usize) -> RResult<Root<'s>> {
    let n_data = r_len(cx, data);
    let n_unit = r_len(cx, val_units);
    if n_data != 1 && n_data < n {
        return Err(cx.error("data must be either NULL, have length 1, or match the length of the final unit vector"));
    }
    let mut data_copied = false;
    for i in 0..n_unit {
        let mut single_data = vec_elt(cx, s, data, i % n_data);
        let single_unit = val_units.bind(cx).as_vector::<i32>().unwrap().get(i % n_unit);
        let u_is_str = is_string_unit(single_unit);
        let u_is_grob = is_grob_unit(single_unit);
        if u_is_str && !is_string(cx, single_data) && single_data.bind(cx).sexptype() != EXPRSXP {
            return Err(cx.error("no string supplied for 'strwidth/height' unit"));
        }
        if u_is_grob {
            if !inherits(cx, single_data, b"grob")
                && !inherits(cx, single_data, b"gPath")
                && !is_string(cx, single_data)
            {
                return Err(cx.error("no 'grob' supplied for 'grobwidth/height' unit"));
            }
            if is_string(cx, single_data) {
                if !data_copied {
                    let o = s.out(cx);
                    let dup = o.root();
                    cx.shallow_duplicate(data, o)?;
                    data = dup;
                    data_copied = true;
                }
                single_data = call_grid_fn(cx, s, b"gPath", &[single_data])?;
                set_vec_elt(cx, data, i % n_data, single_data);
            }
            if inherits(cx, single_data, b"gPath") {
                let depth = call_grid_fn(cx, s, b"depth", &[single_data])?;
                if int0(cx, depth) > 1 {
                    return Err(cx.error("'gPath' must have depth 1 in 'grobwidth/height' units"));
                }
            }
        }
        if !u_is_str && !u_is_grob && !is_null(cx, single_data) {
            return Err(cx.error("non-NULL value supplied for plain unit"));
        }
    }
    Ok(data)
}

// R: grid/src/unit.c:constructUnits
#[cold]
pub(crate) fn construct_units(
    cx: &mut Cx,
    s: Scope<'_>,
    amount: Root<'_>,
    data: Root<'_>,
    unit: Root<'_>,
) -> RResult<Sexp> {
    let n_amount = r_len(cx, amount);
    let n_data = r_len(cx, data);
    let n_unit = r_len(cx, unit);
    let val_units = valid_units_root(cx, s, unit)?;
    if n_unit == 1 {
        let u = int0(cx, val_units);
        if !(is_string_unit(u) || is_grob_unit(u)) {
            let amt = duplicate_root(cx, s, amount)?;
            make_simple_unit(cx, s, amt, val_units)?;
            return Ok(amt.bind(cx).sexp());
        }
    }
    let n = n_amount.max(n_unit);
    if n > 0 && (n_amount == 0 || n_unit == 0 || n_data == 0) {
        return Err(cx.error("zero-length 'amount', 'unit', or 'data'"));
    }
    let units = alloc_list_vec(cx, s, n)?;
    let data = valid_data(cx, s, s.root(cx, data.bind(cx)), val_units, n)?;
    for i in 0..n {
        let amt = super::util::numeric(cx, amount, (i % n_amount) as isize);
        let ucode = val_units.bind(cx).as_vector::<i32>().unwrap().get(i % n_unit);
        let d_elt = vec_elt(cx, s, data, i % n_data);
        let u_elt = alloc_list_vec(cx, s, 3)?;
        let rv = scalar_real(cx, s, amt)?;
        let iv = scalar_int(cx, s, ucode)?;
        set_vec_elt(cx, u_elt, 0, rv);
        set_vec_elt(cx, u_elt, 1, d_elt);
        set_vec_elt(cx, u_elt, 2, iv);
        set_vec_elt(cx, units, i, u_elt);
    }
    set_unit_v2_class(cx, s, units)?;
    Ok(units.bind(cx).sexp())
}

// R: grid/src/unit.c:asUnit
#[cold]
pub(crate) fn as_unit(cx: &mut Cx, s: Scope<'_>, simple_unit: Root<'_>) -> RResult<Sexp> {
    if inherits(cx, simple_unit, b"unit") {
        if !inherits(cx, simple_unit, b"unit_v2") {
            return Err(cx.error("old version of unit class is no longer allowed"));
        }
        if !inherits(cx, simple_unit, b"simpleUnit") {
            return Ok(simple_unit.bind(cx).sexp());
        }
    } else {
        return Err(cx.error("object is not coercible to a unit"));
    }
    let n = r_len(cx, simple_unit);
    let units = alloc_list_vec(cx, s, n)?;
    let val_unit =
        s.root(cx, robigo_rtbuiltins::attrib::get_value(simple_unit.bind(cx), b"unit").unwrap_or_else(|| cx.nil()));
    let nil = s.root(cx, cx.nil());
    for i in 0..n {
        let amt = simple_unit.bind(cx).as_vector::<f64>().unwrap().get(i);
        let u_elt = alloc_list_vec(cx, s, 3)?;
        let rv = scalar_real(cx, s, amt)?;
        set_vec_elt(cx, u_elt, 0, rv);
        set_vec_elt(cx, u_elt, 1, nil);
        set_vec_elt(cx, u_elt, 2, val_unit);
        set_vec_elt(cx, units, i, u_elt);
    }
    set_unit_v2_class(cx, s, units)?;
    Ok(units.bind(cx).sexp())
}

// R: grid/src/unit.c:conformingUnits
#[cold]
pub(crate) fn conforming_units(cx: &mut Cx, s: Scope<'_>, unit_list: Root<'_>) -> RResult<Sexp> {
    let n = r_len(cx, unit_list);
    let mut unit_type = -1i32;
    for i in 0..n {
        let u = vec_elt(cx, s, unit_list, i);
        if !inherits(cx, u, b"unit") {
            return Err(cx.error("object is not a unit"));
        }
        if !inherits(cx, u, b"unit_v2") {
            return Err(cx.error("old version of unit class is no longer allowed"));
        }
        if !inherits(cx, u, b"simpleUnit") {
            return Ok(cx.nil().sexp());
        }
        let temp = simple_unit_code(cx, u);
        if i == 0 {
            unit_type = temp;
        } else if unit_type != temp {
            return Ok(cx.nil().sexp());
        }
    }
    if unit_type < 0 { Ok(cx.nil().sexp()) } else { Ok(scalar_int(cx, s, unit_type)?.bind(cx).sexp()) }
}

// R: grid/src/unit.c:matchUnit
#[cold]
pub(crate) fn match_unit(cx: &mut Cx, s: Scope<'_>, units: Root<'_>, unit: Root<'_>) -> RResult<Sexp> {
    let n = unit_length(cx, s, units)?;
    let unit_int = int0(cx, unit);
    let mut matches = Vec::new();
    for i in 0..n {
        if unit_unit(cx, s, units, i)? == unit_int {
            matches.push((i + 1) as i32);
        }
    }
    let out = alloc_int(cx, s, matches.len())?;
    for (i, &m) in matches.iter().enumerate() {
        set_int_elt(cx, out, i, m);
    }
    Ok(out.bind(cx).sexp())
}

fn all_absolute(cx: &mut Cx, s: Scope<'_>, units: Root<'_>) -> RResult<bool> {
    let n = unit_length(cx, s, units)?;
    for i in 0..n {
        let u = unit_unit(cx, s, units, i)?;
        let abs = if is_arith(u) {
            let d = unit_data(cx, s, units, i)?;
            all_absolute(cx, s, d)?
        } else {
            is_absolute(u)
        };
        if !abs {
            return Ok(false);
        }
    }
    Ok(true)
}

// R: grid/src/unit.c:absoluteUnits
#[cold]
pub(crate) fn absolute_units_root<'s>(cx: &mut Cx, s: Scope<'s>, units: Root<'_>) -> RResult<Root<'s>> {
    if !inherits(cx, units, b"unit_v2") {
        return Err(cx.error("old version of unit class is no longer allowed"));
    }
    let n = unit_length(cx, s, units)?;
    if is_simple_unit(cx, units) {
        if is_absolute(simple_unit_code(cx, units)) {
            return Ok(s.root(cx, units.bind(cx)));
        }
        let out = alloc_real(cx, s, n)?;
        for i in 0..n {
            set_real_elt(cx, out, i, 1.0);
        }
        let null_code = scalar_int(cx, s, L_NULL)?;
        make_simple_unit(cx, s, out, null_code)?;
        return Ok(out);
    }
    let mut unit_is_abs = vec![false; n];
    let mut all_abs = true;
    for i in 0..n {
        let u = unit_unit(cx, s, units, i)?;
        unit_is_abs[i] = if is_arith(u) {
            let d = unit_data(cx, s, units, i)?;
            all_absolute(cx, s, d)?
        } else {
            is_absolute(u)
        };
        if !unit_is_abs[i] {
            all_abs = false;
        }
    }
    if all_abs {
        return Ok(s.root(cx, units.bind(cx)));
    }
    let absolutes = alloc_list_vec(cx, s, n)?;
    let null_unit = alloc_list_vec(cx, s, 3)?;
    let one = scalar_real(cx, s, 1.0)?;
    let nil = s.root(cx, cx.nil());
    let five = scalar_int(cx, s, L_NULL)?;
    set_vec_elt(cx, null_unit, 0, one);
    set_vec_elt(cx, null_unit, 1, nil);
    set_vec_elt(cx, null_unit, 2, five);

    for i in 0..n {
        let u_elt = if unit_is_abs[i] {
            let sc = unit_scalar(cx, s, units, i)?;
            let o = s.out(cx);
            let dup = o.root();
            cx.shallow_duplicate(sc, o)?;
            dup
        } else if is_arith(unit_unit(cx, s, units, i)?) {
            let u_new = alloc_list_vec(cx, s, 3)?;
            let orig = vec_elt(cx, s, units, i);
            let e0 = vec_elt(cx, s, orig, 0);
            let d = unit_data(cx, s, units, i)?;
            let e1 = absolute_units_root(cx, s, d)?;
            let e2 = vec_elt(cx, s, orig, 2);
            set_vec_elt(cx, u_new, 0, e0);
            set_vec_elt(cx, u_new, 1, e1);
            set_vec_elt(cx, u_new, 2, e2);
            u_new
        } else {
            let o = s.out(cx);
            let dup = o.root();
            cx.shallow_duplicate(null_unit, o)?;
            dup
        };
        set_vec_elt(cx, absolutes, i, u_elt);
    }
    set_unit_v2_class(cx, s, absolutes)?;
    Ok(absolutes)
}

#[cold]
pub(crate) fn absolute_units(cx: &mut Cx, s: Scope<'_>, units: Root<'_>) -> RResult<Sexp> {
    Ok(absolute_units_root(cx, s, units)?.bind(cx).sexp())
}

fn mult_unit<'s>(cx: &mut Cx, s: Scope<'s>, u: Root<'_>, value: f64) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let mult = o.root();
    cx.shallow_duplicate(u, o)?;
    let prod = value * u_value(cx, s, mult);
    let new_val = scalar_real(cx, s, prod)?;
    set_vec_elt(cx, mult, 0, new_val);
    Ok(mult)
}

// R: grid/src/unit.c:multUnits
#[cold]
pub(crate) fn mult_units(cx: &mut Cx, s: Scope<'_>, units: Root<'_>, values: Root<'_>) -> RResult<Sexp> {
    let n_values = r_len(cx, values);
    let n = r_len(cx, units).max(n_values);
    if n > 0 && n_values == 0 {
        return Err(cx.error("zero-length multiplier in multUnits"));
    }
    let multiplied = alloc_list_vec(cx, s, n)?;
    let t = values.bind(cx).sexptype();
    if t == REALSXP {
        for i in 0..n {
            let v = values.bind(cx).as_vector::<f64>().unwrap().get(i % n_values);
            let sc = unit_scalar(cx, s, units, i)?;
            let mu = mult_unit(cx, s, sc, v)?;
            set_vec_elt(cx, multiplied, i, mu);
        }
    } else if t == INTSXP {
        for i in 0..n {
            let v = values.bind(cx).as_vector::<i32>().unwrap().get(i % n_values) as f64;
            let sc = unit_scalar(cx, s, units, i)?;
            let mu = mult_unit(cx, s, sc, v)?;
            set_vec_elt(cx, multiplied, i, mu);
        }
    } else {
        return Err(cx.error("units can only be multiplied with numerics and integers"));
    }
    set_unit_v2_class(cx, s, multiplied)?;
    Ok(multiplied.bind(cx).sexp())
}

fn identical_15(cx: &mut Cx, x: Root<'_>, y: Root<'_>) -> bool {
    robigo_rtbuiltins::identical::compute_identical(cx, x.bind(cx), y.bind(cx), 15).unwrap_or(false)
}

// R: grid/src/unit.c:addUnit
fn add_unit<'s>(cx: &mut Cx, s: Scope<'s>, u1: Root<'_>, u2: Root<'_>) -> RResult<Root<'s>> {
    let result = alloc_list_vec(cx, s, 3)?;
    let amount1 = u_value(cx, s, u1);
    let amount2 = u_value(cx, s, u2);
    let type1 = u_unit(cx, s, u1);
    let type2 = u_unit(cx, s, u2);
    let data1 = u_data(cx, s, u1);
    let data2 = u_data(cx, s, u2);

    if type1 == type2 && identical_15(cx, data1, data2) {
        let sum = scalar_real(cx, s, amount1 + amount2)?;
        let tc = scalar_int(cx, s, type1)?;
        set_vec_elt(cx, result, 0, sum);
        set_vec_elt(cx, result, 1, data1);
        set_vec_elt(cx, result, 2, tc);
        return Ok(result);
    }

    let one = scalar_real(cx, s, 1.0)?;
    let sum_code = scalar_int(cx, s, L_SUM)?;
    set_vec_elt(cx, result, 0, one);
    set_vec_elt(cx, result, 2, sum_code);

    let is_sum1 = type1 == L_SUM;
    let is_sum2 = type2 == L_SUM;
    let len1 = if is_sum1 { r_len(cx, data1) } else { 1 };
    let len2 = if is_sum2 { r_len(cx, data2) } else { 1 };
    let data = alloc_list_vec(cx, s, len1 + len2)?;
    set_vec_elt(cx, result, 1, data);

    if is_sum1 {
        if amount1 == 1.0 {
            for j in 0..len1 {
                let sc = unit_scalar(cx, s, data1, j)?;
                set_vec_elt(cx, data, j, sc);
            }
        } else {
            for j in 0..len1 {
                let sc = unit_scalar(cx, s, data1, j)?;
                let mu = mult_unit(cx, s, sc, amount1)?;
                set_vec_elt(cx, data, j, mu);
            }
        }
    } else {
        set_vec_elt(cx, data, 0, u1);
    }

    if is_sum2 {
        if amount2 == 1.0 {
            for j in 0..len2 {
                let sc = unit_scalar(cx, s, data2, j)?;
                set_vec_elt(cx, data, j + len1, sc);
            }
        } else {
            for j in 0..len2 {
                let sc = unit_scalar(cx, s, data2, j)?;
                let mu = mult_unit(cx, s, sc, amount2)?;
                set_vec_elt(cx, data, j + len1, mu);
            }
        }
    } else {
        set_vec_elt(cx, data, len1, u2);
    }

    set_unit_v2_class(cx, s, data)?;
    Ok(result)
}

// R: grid/src/unit.c:addUnits
#[cold]
pub(crate) fn add_units(cx: &mut Cx, s: Scope<'_>, u1: Root<'_>, u2: Root<'_>) -> RResult<Sexp> {
    let n = r_len(cx, u1).max(r_len(cx, u2));
    let added = alloc_list_vec(cx, s, n)?;
    for i in 0..n {
        let sc1 = unit_scalar(cx, s, u1, i)?;
        let sc2 = unit_scalar(cx, s, u2, i)?;
        let au = add_unit(cx, s, sc1, sc2)?;
        set_vec_elt(cx, added, i, au);
    }
    set_unit_v2_class(cx, s, added)?;
    Ok(added.bind(cx).sexp())
}

// R: grid/src/unit.c:flipUnits
#[cold]
pub(crate) fn flip_units(cx: &mut Cx, s: Scope<'_>, units: Root<'_>) -> RResult<Sexp> {
    let mone = scalar_real(cx, s, -1.0)?;
    mult_units(cx, s, units, mone)
}

// R: grid/src/unit.c:summaryUnits
#[cold]
pub(crate) fn summary_units(cx: &mut Cx, s: Scope<'_>, units: Root<'_>, op_type: Root<'_>) -> RResult<Sexp> {
    let m = r_len(cx, units);
    let mut n = 0usize;
    for i in 0..m {
        let ui = vec_elt(cx, s, units, i);
        n = n.max(r_len(cx, ui));
    }
    let op = int0(cx, op_type);
    let out = alloc_list_vec(cx, s, n)?;
    let mut is_type = vec![false; m.max(1)];
    let mut all_type = true;

    for i in 0..n {
        let mut k = 0usize;
        let mut first_type = -1i32;
        let mut current_type = 0i32;
        let unit_elt = alloc_list_vec(cx, s, 3)?;
        set_vec_elt(cx, out, i, unit_elt);
        let mut first_data = s.root(cx, cx.nil());
        for j in 0..m {
            let uj = vec_elt(cx, s, units, j);
            let unit_temp = unit_scalar(cx, s, uj, i)?;
            current_type = u_unit(cx, s, unit_temp);
            let d_temp = u_data(cx, s, unit_temp);
            if j == 0 {
                first_type = current_type;
                first_data = d_temp;
            }
            is_type[j] = current_type == op;
            all_type = all_type && (j == 0 || (current_type == first_type && identical_15(cx, d_temp, first_data)));
            k += if is_type[j] { r_len(cx, d_temp) } else { 1 };
        }
        if all_type {
            let u0 = vec_elt(cx, s, units, 0);
            let mut amount = unit_value(cx, s, u0, i)?;
            for j in 0..m {
                let uj = vec_elt(cx, s, units, j);
                let amount_temp = unit_value(cx, s, uj, i)?;
                match op {
                    L_SUM => amount += amount_temp,
                    L_MIN => amount = amount.min(amount_temp),
                    L_MAX => amount = amount.max(amount_temp),
                    _ => {}
                }
            }
            let rv = scalar_real(cx, s, amount)?;
            let d0 = unit_data(cx, s, u0, i)?;
            let iv = scalar_int(cx, s, current_type)?;
            set_vec_elt(cx, unit_elt, 0, rv);
            set_vec_elt(cx, unit_elt, 1, d0);
            set_vec_elt(cx, unit_elt, 2, iv);
            continue;
        }
        let one = scalar_real(cx, s, 1.0)?;
        let op_i = scalar_int(cx, s, op)?;
        set_vec_elt(cx, unit_elt, 0, one);
        set_vec_elt(cx, unit_elt, 2, op_i);
        let data = alloc_list_vec(cx, s, k)?;
        set_vec_elt(cx, unit_elt, 1, data);
        k = 0;
        for j in 0..m {
            let uj = vec_elt(cx, s, units, j);
            let unit_temp = unit_scalar(cx, s, uj, i)?;
            if is_type[j] {
                let cur_data = u_data(cx, s, unit_temp);
                let amount = u_value(cx, s, unit_temp);
                let cd_len = r_len(cx, cur_data);
                for jj in 0..cd_len {
                    let orig = vec_elt(cx, s, cur_data, jj);
                    let o = s.out(cx);
                    let inner_data = o.root();
                    cx.shallow_duplicate(orig, o)?;
                    let prod = amount * u_value(cx, s, inner_data);
                    let new_v = scalar_real(cx, s, prod)?;
                    set_vec_elt(cx, inner_data, 0, new_v);
                    set_vec_elt(cx, data, jj + k, inner_data);
                }
                k += cd_len;
            } else {
                set_vec_elt(cx, data, k, unit_temp);
                k += 1;
            }
        }
        set_unit_v2_class(cx, s, data)?;
    }
    set_unit_v2_class(cx, s, out)?;
    Ok(out.bind(cx).sexp())
}
