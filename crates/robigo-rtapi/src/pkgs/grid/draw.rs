//! Pure-Rust port of GNU R 4.6.2's `grid/src/grid.c` (edge detection, arrows,
//! drawing primitives, bounds, clip, pretty, locator, stringMetric).

use super::gpar::{GP_FILL, gcontext_from_gpar, init_gcontext, resolve_gpar, update_gcontext};
use super::grid::{get_device, get_viewport_transform};
use super::just::{justification, justify_x, justify_y};
use super::state::{GSS_CURRLOC, GSS_GPAR, GSS_PREVLOC, GSS_RESOLVINGPATH, GSS_SCALE, GSS_VP, grid_state_element};
use super::unit::{
    L_INCHES, make_unit, transform_dimn, transform_height_to_inches, transform_locn, transform_width_to_inches,
    transform_x_to_inches, transform_y_to_inches, unit_length,
};
use super::util::{
    LRect, alloc_int, alloc_list_vec, alloc_real, alloc_str, as_logical_scalar, call_grid_fn, duplicate_root, ge_cap,
    ge_circle, ge_line, ge_math_text, ge_mode, ge_path, ge_polygon, ge_polyline, ge_raster, ge_rect, ge_set_clip,
    ge_text, inherits, intersect, is_null, lgl0, mk_string, numeric, r_len, real0, scalar_int, scalar_logical,
    set_int_elt, set_list_element, set_real_elt, set_str_elt, set_vec_elt, text_rect, vec_elt, with_c_device,
    with_c_device_roots,
};
use super::viewport::{LViewportContext, PVP_CLIPRECT, fill_viewport_context_from_viewport};
use crate::graphics::abi::{GE_INCHES, GEDevDesc, R_TRANWHITE, RGeGcontext};
use crate::graphics::{
    GEExpressionMetric, GEStrMetric, call_col2name, call_rgb_par3, compute_xspline, fromDeviceHeight, fromDeviceWidth,
    fromDeviceX, fromDeviceY, ge_pretty, toDeviceHeight, toDeviceWidth, toDeviceX, toDeviceY,
};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Ref, Root, Scope, Sexp};
use std::ffi::{CStr, CString, c_double, c_int};

const GRID_ARROWANGLE: usize = 0;
const GRID_ARROWLENGTH: usize = 1;
const GRID_ARROWENDS: usize = 2;
const GRID_ARROWTYPE: usize = 3;
const DEG2RAD: f64 = std::f64::consts::PI / 180.0;

// ---- Edge detection ----

// R: grid/src/grid.c:rectEdge
fn rect_edge(xmin: f64, ymin: f64, xmax: f64, ymax: f64, theta: f64) -> (f64, f64) {
    let xm = (xmin + xmax) / 2.0;
    let ym = (ymin + ymax) / 2.0;
    let dx = (xmax - xmin) / 2.0;
    let dy = (ymax - ymin) / 2.0;
    if theta == 0.0 {
        (xmax, ym)
    } else if theta == 270.0 {
        (xm, ymin)
    } else if theta == 180.0 {
        (xmin, ym)
    } else if theta == 90.0 {
        (xm, ymax)
    } else {
        let cutoff = dy / dx;
        let angle = theta / 180.0 * std::f64::consts::PI;
        let tan_t = angle.tan();
        let cos_t = angle.cos();
        let sin_t = angle.sin();
        if tan_t.abs() < cutoff {
            if cos_t > 0.0 { (xmax, ym + tan_t * dx) } else { (xmin, ym - tan_t * dx) }
        } else if sin_t > 0.0 {
            (xm + dy / tan_t, ymax)
        } else {
            (xm - dy / tan_t, ymin)
        }
    }
}

// R: grid/src/grid.c:circleEdge
fn circle_edge(x: f64, y: f64, r: f64, theta: f64) -> (f64, f64) {
    let angle = theta / 180.0 * std::f64::consts::PI;
    (x + r * angle.cos(), y + r * angle.sin())
}

// R: grid/src/grid.c:polygonEdge
fn polygon_edge(cx: &mut Cx, x: &[f64], y: &[f64], theta: f64) -> RResult<(f64, f64)> {
    let n = x.len();
    let mut xmin = f64::MAX;
    let mut xmax = -f64::MAX;
    let mut ymin = f64::MAX;
    let mut ymax = -f64::MAX;
    for i in 0..n {
        if x[i] < xmin {
            xmin = x[i];
        }
        if x[i] > xmax {
            xmax = x[i];
        }
        if y[i] < ymin {
            ymin = y[i];
        }
        if y[i] > ymax {
            ymax = y[i];
        }
    }
    let xm = (xmin + xmax) / 2.0;
    let ym = (ymin + ymax) / 2.0;
    if (xmin - xmax).abs() < 1e-6 || (ymin - ymax).abs() / (xmin - xmax).abs() > 1000.0 {
        let ey = if theta == 90.0 {
            ymax
        } else if theta == 270.0 {
            ymin
        } else {
            ym
        };
        return Ok((xmin, ey));
    }
    if (ymin - ymax).abs() < 1e-6 || (xmin - xmax).abs() / (ymin - ymax).abs() > 1000.0 {
        let ex = if theta == 0.0 {
            xmax
        } else if theta == 180.0 {
            xmin
        } else {
            xm
        };
        return Ok((ex, ymin));
    }

    let angle = theta / 180.0 * std::f64::consts::PI;
    let two_pi = 2.0 * std::f64::consts::PI;
    let mut found = None;
    for i in 0..n {
        let v1 = i;
        let v2 = if i + 1 == n { 0 } else { i + 1 };
        let mut va1 = (y[v1] - ym).atan2(x[v1] - xm);
        if va1 < 0.0 {
            va1 += two_pi;
        }
        let mut va2 = (y[v2] - ym).atan2(x[v2] - xm);
        if va2 < 0.0 {
            va2 += two_pi;
        }
        if (va1 >= va2 && va1 >= angle && va2 <= angle)
            || (va1 < va2 && ((va1 >= angle && 0.0 <= angle) || (va2 <= angle && two_pi >= angle)))
        {
            found = Some((v1, v2));
            break;
        }
    }
    let Some((v1, v2)) = found else {
        return Err(cx.error("polygon edge not found"));
    };
    let (x2, y2) = rect_edge(xmin, ymin, xmax, ymax, theta);
    let x1 = xm;
    let y1 = ym;
    let x3 = x[v1];
    let y3 = y[v1];
    let x4 = x[v2];
    let y4 = y[v2];
    let numa = (x4 - x3) * (y1 - y3) - (y4 - y3) * (x1 - x3);
    let denom = (y4 - y3) * (x2 - x1) - (x4 - x3) * (y2 - y1);
    let ua = numa / denom;
    if !ua.is_finite() {
        return Err(cx.error("polygon edge not found (zero-width or zero-height?)"));
    }
    Ok((x1 + ua * (x2 - x1), y1 + ua * (y2 - y1)))
}

// R: grid/src/grid.c:hullEdge
fn hull_edge(cx: &mut Cx, s: Scope<'_>, x: &[f64], y: &[f64], theta: f64) -> RResult<(f64, f64)> {
    let mut xkeep = Vec::with_capacity(x.len());
    let mut ykeep = Vec::with_capacity(y.len());
    for (&xi, &yi) in x.iter().zip(y.iter()) {
        if xi.is_finite() && yi.is_finite() {
            xkeep.push(xi);
            ykeep.push(yi);
        }
    }
    let n = xkeep.len();
    let xin = alloc_real(cx, s, n)?;
    let yin = alloc_real(cx, s, n)?;
    for i in 0..n {
        set_real_elt(cx, xin, i, xkeep[i]);
        set_real_elt(cx, yin, i, ykeep[i]);
    }
    let hull = call_grid_fn(cx, s, b"chull", &[xin, yin])?;
    let nh = r_len(cx, hull);
    let mut hx = Vec::with_capacity(nh);
    let mut hy = Vec::with_capacity(nh);
    if let Some(iv) = hull.bind(cx).as_vector::<i32>() {
        for i in 0..nh {
            let raw = iv.get(i);
            if raw < 1 || (raw as usize) > n {
                return Err(cx.error("invalid convex hull index"));
            }
            let idx = (raw - 1) as usize;
            hx.push(xkeep[idx]);
            hy.push(ykeep[idx]);
        }
    }
    polygon_edge(cx, &hx, &hy, theta)
}

// ---- Arrows ----

fn draw_arrow(
    cx: &mut Cx,
    x: &mut [f64; 3],
    y: &mut [f64; 3],
    arrow_type: Root<'_>,
    i: usize,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let nt = r_len(cx, arrow_type);
    if nt == 0 {
        return Err(cx.error("zero-length arrow 'type'"));
    }
    let t = arrow_type.bind(cx).as_vector::<i32>().map_or(1, |v| v.get(i % nt));
    match t {
        1 => ge_polyline(cx, x, y, gc, dd)?,
        2 => ge_polygon(cx, x, y, gc, dd)?,
        _ => {}
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn calc_arrow(
    cx: &mut Cx,
    s: Scope<'_>,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    angle: Root<'_>,
    length: Root<'_>,
    i: usize,
    vpc: &LViewportContext,
    vp_w_cm: f64,
    vp_h_cm: f64,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<([f64; 3], [f64; 3])> {
    let na = r_len(cx, angle);
    let nl = unit_length(cx, s, length)?;
    if na == 0 || nl == 0 {
        return Err(cx.error("zero-length arrow 'angle' or 'length'"));
    }
    let l1 = transform_width_to_inches(cx, s, length, i % nl, vpc, gc, vp_w_cm, vp_h_cm, dd)?;
    let l2 = transform_height_to_inches(cx, s, length, i % nl, vpc, gc, vp_w_cm, vp_h_cm, dd)?;
    let l = l1.min(l2);
    let a = DEG2RAD * numeric(cx, angle, (i % na) as isize);
    let rot = (y2 - y1).atan2(x2 - x1);
    // SAFETY: live GEDevDesc.
    unsafe {
        let vx = [
            toDeviceX(x1 + l * (rot + a).cos(), GE_INCHES, dd),
            toDeviceX(x1, GE_INCHES, dd),
            toDeviceX(x1 + l * (rot - a).cos(), GE_INCHES, dd),
        ];
        let vy = [
            toDeviceY(y1 + l * (rot + a).sin(), GE_INCHES, dd),
            toDeviceY(y1, GE_INCHES, dd),
            toDeviceY(y1 + l * (rot - a).sin(), GE_INCHES, dd),
        ];
        Ok((vx, vy))
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_arrows(
    cx: &mut Cx,
    s: Scope<'_>,
    x: &[f64],
    y: &[f64],
    arrow: Root<'_>,
    i: usize,
    start: bool,
    end: bool,
    vpc: &LViewportContext,
    vp_w_cm: f64,
    vp_h_cm: f64,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let n = x.len();
    if n < 2 {
        return Err(cx.error("require at least two points to draw arrow"));
    }
    let ends = vec_elt(cx, s, arrow, GRID_ARROWENDS);
    let ne = r_len(cx, ends);
    if ne == 0 {
        return Err(cx.error("zero-length arrow 'ends'"));
    }
    let ends_v = ends.bind(cx).as_vector::<i32>().map_or(3, |v| v.get(i % ne));
    let first = ends_v != 2;
    let last = ends_v != 1;
    let angle = vec_elt(cx, s, arrow, GRID_ARROWANGLE);
    let length = vec_elt(cx, s, arrow, GRID_ARROWLENGTH);
    let atype = vec_elt(cx, s, arrow, GRID_ARROWTYPE);

    if first && start {
        // SAFETY: live GEDevDesc.
        let (x0, y0, x1, y1) = unsafe {
            (
                fromDeviceX(x[0], GE_INCHES, dd),
                fromDeviceY(y[0], GE_INCHES, dd),
                fromDeviceX(x[1], GE_INCHES, dd),
                fromDeviceY(y[1], GE_INCHES, dd),
            )
        };
        let (mut vx, mut vy) = calc_arrow(cx, s, x0, y0, x1, y1, angle, length, i, vpc, vp_w_cm, vp_h_cm, gc, dd)?;
        draw_arrow(cx, &mut vx, &mut vy, atype, i, gc, dd)?;
    }
    if last && end {
        // SAFETY: live GEDevDesc.
        let (xn1, yn1, xn2, yn2) = unsafe {
            (
                fromDeviceX(x[n - 1], GE_INCHES, dd),
                fromDeviceY(y[n - 1], GE_INCHES, dd),
                fromDeviceX(x[n - 2], GE_INCHES, dd),
                fromDeviceY(y[n - 2], GE_INCHES, dd),
            )
        };
        let (mut vx, mut vy) = calc_arrow(cx, s, xn1, yn1, xn2, yn2, angle, length, i, vpc, vp_w_cm, vp_h_cm, gc, dd)?;
        draw_arrow(cx, &mut vx, &mut vy, atype, i, gc, dd)?;
    }
    Ok(())
}

fn disallow_pattern_fill(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>) -> RResult<()> {
    let f = vec_elt(cx, s, gp, GP_FILL);
    if inherits(cx, f, b"GridPattern") || inherits(cx, f, b"GridPatternList") {
        let transp = mk_string(cx, s, b"transparent")?;
        set_vec_elt(cx, gp, GP_FILL, transp);
    }
    Ok(())
}

// ---- Drawing primitives ----

// R: grid/src/grid.c:L_moveTo
#[cold]
pub(crate) fn l_move_to(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, y: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let transp = mk_string(cx, s, b"transparent")?;
    set_vec_elt(cx, currentgp, GP_FILL, transp);
    let prevloc = grid_state_element(cx, s, dd, GSS_PREVLOC);
    let devloc = grid_state_element(cx, s, dd, GSS_CURRLOC);

    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gc = RGeGcontext::zeroed();
    gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;
    let (xx, yy) = transform_locn(cx, s, x, y, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;

    let (old_x, old_y) = devloc
        .bind(cx)
        .as_vector::<f64>()
        .map_or((robigo_heap::NA_REAL, robigo_heap::NA_REAL), |v| (v.get(0), v.get(1)));
    set_real_elt(cx, prevloc, 0, old_x);
    set_real_elt(cx, prevloc, 1, old_y);
    set_real_elt(cx, devloc, 0, xx);
    set_real_elt(cx, devloc, 1, yy);
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_lineTo
#[cold]
pub(crate) fn l_line_to(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, y: Root<'_>, arrow: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    disallow_pattern_fill(cx, s, currentgp)?;
    let prevloc = grid_state_element(cx, s, dd, GSS_PREVLOC);
    let devloc = grid_state_element(cx, s, dd, GSS_CURRLOC);

    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gc = RGeGcontext::zeroed();
    gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;
    let (xx, yy) = transform_locn(cx, s, x, y, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;

    let (old_x, old_y) = devloc
        .bind(cx)
        .as_vector::<f64>()
        .map_or((robigo_heap::NA_REAL, robigo_heap::NA_REAL), |v| (v.get(0), v.get(1)));
    set_real_elt(cx, prevloc, 0, old_x);
    set_real_elt(cx, prevloc, 1, old_y);
    set_real_elt(cx, devloc, 0, xx);
    set_real_elt(cx, devloc, 1, yy);
    // SAFETY: live GEDevDesc.
    let (xx0, yy0, xx1, yy1) = unsafe {
        (
            toDeviceX(old_x, GE_INCHES, dd),
            toDeviceY(old_y, GE_INCHES, dd),
            toDeviceX(xx, GE_INCHES, dd),
            toDeviceY(yy, GE_INCHES, dd),
        )
    };
    if xx0.is_finite() && yy0.is_finite() && xx1.is_finite() && yy1.is_finite() {
        ge_mode(cx, 1, dd)?;
        ge_line(cx, xx0, yy0, xx1, yy1, &gc, dd)?;
        if !is_null(cx, arrow) {
            draw_arrows(cx, s, &[xx0, xx1], &[yy0, yy1], arrow, 0, true, true, &vpc, vp_w_cm, vp_h_cm, &gc, dd)?;
        }
        ge_mode(cx, 0, dd)?;
    }
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_lines
#[cold]
pub(crate) fn l_lines(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    index: Root<'_>,
    arrow: Root<'_>,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    disallow_pattern_fill(cx, s, currentgp)?;
    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    // SAFETY: live GEDevDesc.
    ge_mode(cx, 1, dd)?;
    let nl = r_len(cx, index);
    for j in 0..nl {
        let indices = vec_elt(cx, s, index, j);
        update_gcontext(cx, s, currentgp, j, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let nx = r_len(cx, indices);
        let mut xx = vec![0.0f64; nx];
        let mut yy = vec![0.0f64; nx];
        let mut xold = robigo_heap::NA_REAL;
        let mut yold = robigo_heap::NA_REAL;
        let mut start = 0usize;
        for i in 0..nx {
            let idx = (indices.bind(cx).as_vector::<i32>().unwrap().get(i) - 1) as usize;
            let (tx, ty) = transform_locn(cx, s, x, y, idx, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
            // SAFETY: live GEDevDesc.
            unsafe {
                xx[i] = toDeviceX(tx, GE_INCHES, dd);
                yy[i] = toDeviceY(ty, GE_INCHES, dd);
            }
            let cur_fin = xx[i].is_finite() && yy[i].is_finite();
            let old_fin = xold.is_finite() && yold.is_finite();
            if cur_fin && !old_fin {
                start = i;
            } else if old_fin && !cur_fin {
                if i - start > 1 {
                    // SAFETY: live GEDevDesc and valid slices.
                    ge_polyline(cx, &mut xx[start..i], &mut yy[start..i], &gc, dd)?;
                    if !is_null(cx, arrow) {
                        draw_arrows(
                            cx,
                            s,
                            &xx[start..i],
                            &yy[start..i],
                            arrow,
                            j,
                            start == 0,
                            false,
                            &vpc,
                            vp_w_cm,
                            vp_h_cm,
                            &gc,
                            dd,
                        )?;
                    }
                }
            } else if old_fin && i == nx - 1 {
                // SAFETY: live GEDevDesc and valid slices.
                ge_polyline(cx, &mut xx[start..nx], &mut yy[start..nx], &gc, dd)?;
                if !is_null(cx, arrow) {
                    draw_arrows(
                        cx,
                        s,
                        &xx[start..nx],
                        &yy[start..nx],
                        arrow,
                        j,
                        start == 0,
                        true,
                        &vpc,
                        vp_w_cm,
                        vp_h_cm,
                        &gc,
                        dd,
                    )?;
                }
            }
            xold = xx[i];
            yold = yy[i];
        }
    }
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 0, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:gridXspline
#[allow(clippy::too_many_arguments)]
fn grid_xspline(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    shape: Root<'_>,
    open_r: Root<'_>,
    arrow: Root<'_>,
    rep_r: Root<'_>,
    index: Root<'_>,
    theta: f64,
    draw: bool,
    trace: bool,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    if !draw || lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH)) {
        let black = mk_string(cx, s, b"black")?;
        set_vec_elt(cx, currentgp, GP_FILL, black);
    }
    let open = lgl0(cx, open_r);
    let rep_ends = lgl0(cx, rep_r);
    if open {
        disallow_pattern_fill(cx, s, currentgp)?;
    }

    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let np = r_len(cx, index);
    let trace_pts = alloc_list_vec(cx, s, np)?;
    let mut nloc = 0usize;
    let mut xmin = f64::MAX;
    let mut xmax = -f64::MAX;
    let mut ymin = f64::MAX;
    let mut ymax = -f64::MAX;
    let mut edgex = 0.0;
    let mut edgey = 0.0;
    let shape_len = r_len(cx, shape);

    for i in 0..np {
        let indices = vec_elt(cx, s, index, i);
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let nx = r_len(cx, indices);
        if nx > 0 && shape_len == 0 {
            return Err(cx.error("zero-length xspline 'shape'"));
        }
        if draw {
            // SAFETY: live GEDevDesc.
            ge_mode(cx, 1, dd)?;
        }
        let mut xx = vec![0.0f64; nx];
        let mut yy = vec![0.0f64; nx];
        let mut ss = vec![0.0f64; nx];
        for j in 0..nx {
            let idx = (indices.bind(cx).as_vector::<i32>().unwrap().get(j) - 1) as usize;
            ss[j] = numeric(cx, shape, (idx % shape_len) as isize);
            let (tx, ty) = if draw {
                transform_locn(cx, s, x, y, idx, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?
            } else {
                (
                    transform_x_to_inches(cx, s, x, idx, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?,
                    transform_y_to_inches(cx, s, y, idx, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?,
                )
            };
            // SAFETY: live GEDevDesc.
            unsafe {
                xx[j] = toDeviceX(tx, GE_INCHES, dd);
                yy[j] = toDeviceY(ty, GE_INCHES, dd);
            }
            if !(xx[j].is_finite() && yy[j].is_finite()) {
                if draw {
                    // SAFETY: live GEDevDesc.
                    ge_mode(cx, 0, dd)?;
                }
                return Err(cx.error("non-finite control point in Xspline"));
            }
        }
        let (px, py) = match compute_xspline(cx, &xx, &yy, &ss, open, rep_ends, draw, &gc, dd) {
            Ok(pts) => pts,
            Err(e) => {
                if draw {
                    let _ = ge_mode(cx, 0, dd);
                }
                return Err(e);
            }
        };

        let mut count = px.len();
        let mut start = 0usize;
        let mut end = count.saturating_sub(1);
        while count > 1 && px[start] == px[start + 1] && py[start] == py[start + 1] {
            start += 1;
            count -= 1;
        }
        while count > 1 && px[end] == px[end - 1] && py[end] == py[end - 1] {
            end -= 1;
            count -= 1;
        }

        if trace {
            let cnt = if px.is_empty() { 0 } else { end - start + 1 };
            let keep_pts = alloc_list_vec(cx, s, 2)?;
            let keep_x = alloc_real(cx, s, cnt)?;
            let keep_y = alloc_real(cx, s, cnt)?;
            for k in 0..cnt {
                // SAFETY: live GEDevDesc.
                let (kx, ky) =
                    unsafe { (fromDeviceX(px[start + k], GE_INCHES, dd), fromDeviceY(py[start + k], GE_INCHES, dd)) };
                set_real_elt(cx, keep_x, k, kx);
                set_real_elt(cx, keep_y, k, ky);
            }
            set_vec_elt(cx, keep_pts, 0, keep_x);
            set_vec_elt(cx, keep_pts, 1, keep_y);
            set_vec_elt(cx, trace_pts, i, keep_pts);
        }
        if draw && !is_null(cx, arrow) && !px.is_empty() {
            draw_arrows(
                cx,
                s,
                &px[start..=end],
                &py[start..=end],
                arrow,
                i,
                true,
                true,
                &vpc,
                vp_w_cm,
                vp_h_cm,
                &gc,
                dd,
            )?;
        }
        if !draw && !trace && !px.is_empty() {
            let mut pxx = Vec::with_capacity(px.len());
            let mut pyy = Vec::with_capacity(py.len());
            for (&vx, &vy) in px.iter().zip(py.iter()) {
                // SAFETY: live GEDevDesc.
                let (ix, iy) = unsafe { (fromDeviceX(vx, GE_INCHES, dd), fromDeviceY(vy, GE_INCHES, dd)) };
                pxx.push(ix);
                pyy.push(iy);
                if ix.is_finite() && iy.is_finite() {
                    if ix < xmin {
                        xmin = ix;
                    }
                    if ix > xmax {
                        xmax = ix;
                    }
                    if iy < ymin {
                        ymin = iy;
                    }
                    if iy > ymax {
                        ymax = iy;
                    }
                    nloc += 1;
                }
            }
            let (ex, ey) = hull_edge(cx, s, &pxx, &pyy, theta)?;
            edgex = ex;
            edgey = ey;
        }
        if draw {
            // SAFETY: live GEDevDesc.
            ge_mode(cx, 0, dd)?;
        }
    }

    if !draw && !trace && nloc > 0 {
        if np > 1 {
            let (ex, ey) = rect_edge(xmin, ymin, xmax, ymax, theta);
            edgex = ex;
            edgey = ey;
        }
        let scale = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
        let res = alloc_real(cx, s, 4)?;
        set_real_elt(cx, res, 0, edgex / scale);
        set_real_elt(cx, res, 1, edgey / scale);
        set_real_elt(cx, res, 2, (xmax - xmin) / scale);
        set_real_elt(cx, res, 3, (ymax - ymin) / scale);
        return Ok(res.bind(cx).sexp());
    }
    if trace {
        return Ok(trace_pts.bind(cx).sexp());
    }
    Ok(cx.nil().sexp())
}

#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) fn l_xspline(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    shape: Root<'_>,
    o: Root<'_>,
    a: Root<'_>,
    rep: Root<'_>,
    index: Root<'_>,
) -> RResult<Sexp> {
    let _ = grid_xspline(cx, s, x, y, shape, o, a, rep, index, 0.0, true, false)?;
    Ok(cx.nil().sexp())
}

#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) fn l_xspline_bounds(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    shape: Root<'_>,
    o: Root<'_>,
    a: Root<'_>,
    rep: Root<'_>,
    index: Root<'_>,
    theta: Root<'_>,
) -> RResult<Sexp> {
    grid_xspline(cx, s, x, y, shape, o, a, rep, index, real0(cx, theta), false, false)
}

#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) fn l_xspline_points(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    shape: Root<'_>,
    o: Root<'_>,
    a: Root<'_>,
    rep: Root<'_>,
    index: Root<'_>,
    theta: Root<'_>,
) -> RResult<Sexp> {
    grid_xspline(cx, s, x, y, shape, o, a, rep, index, real0(cx, theta), false, true)
}

// R: grid/src/grid.c:L_segments
#[cold]
pub(crate) fn l_segments(
    cx: &mut Cx,
    s: Scope<'_>,
    x0: Root<'_>,
    y0: Root<'_>,
    x1: Root<'_>,
    y1: Root<'_>,
    arrow: Root<'_>,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    disallow_pattern_fill(cx, s, currentgp)?;
    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let maxn =
        unit_length(cx, s, x0)?.max(unit_length(cx, s, y0)?).max(unit_length(cx, s, x1)?).max(unit_length(cx, s, y1)?);

    // SAFETY: live GEDevDesc.
    ge_mode(cx, 1, dd)?;
    for i in 0..maxn {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let (ix0, iy0) = transform_locn(cx, s, x0, y0, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
        let (ix1, iy1) = transform_locn(cx, s, x1, y1, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
        // SAFETY: live GEDevDesc.
        let (dx0, dy0, dx1, dy1) = unsafe {
            (
                toDeviceX(ix0, GE_INCHES, dd),
                toDeviceY(iy0, GE_INCHES, dd),
                toDeviceX(ix1, GE_INCHES, dd),
                toDeviceY(iy1, GE_INCHES, dd),
            )
        };
        if dx0.is_finite() && dy0.is_finite() && dx1.is_finite() && dy1.is_finite() {
            // SAFETY: live GEDevDesc.
            ge_line(cx, dx0, dy0, dx1, dy1, &gc, dd)?;
            if !is_null(cx, arrow) {
                draw_arrows(cx, s, &[dx0, dx1], &[dy0, dy1], arrow, i, true, true, &vpc, vp_w_cm, vp_h_cm, &gc, dd)?;
            }
        }
    }
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 0, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_arrows
#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) fn l_arrows(
    cx: &mut Cx,
    s: Scope<'_>,
    x1: Root<'_>,
    x2: Root<'_>,
    xnm1: Root<'_>,
    xn: Root<'_>,
    y1: Root<'_>,
    y2: Root<'_>,
    ynm1: Root<'_>,
    yn: Root<'_>,
    angle: Root<'_>,
    length: Root<'_>,
    ends: Root<'_>,
    atype: Root<'_>,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    disallow_pattern_fill(cx, s, currentgp)?;
    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);

    let mut maxn = 0usize;
    if !is_null(cx, y1) {
        maxn = maxn.max(unit_length(cx, s, y1)?);
    }
    maxn = maxn.max(unit_length(cx, s, x2)?);
    maxn = maxn.max(unit_length(cx, s, y2)?);
    if !is_null(cx, xnm1) {
        maxn = maxn.max(unit_length(cx, s, xnm1)?);
    }
    if !is_null(cx, ynm1) {
        maxn = maxn.max(unit_length(cx, s, ynm1)?);
    }
    maxn = maxn.max(unit_length(cx, s, xn)?);
    maxn = maxn.max(unit_length(cx, s, yn)?);

    let ne = r_len(cx, ends);
    if maxn > 0 && ne == 0 {
        return Err(cx.error("zero-length arrow 'ends'"));
    }
    let _ = resolve_gpar(cx, s, currentgp, false)?;
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    // SAFETY: live GEDevDesc.
    ge_mode(cx, 1, dd)?;
    for i in 0..maxn {
        let ev = ends.bind(cx).as_vector::<i32>().map_or(3, |v| v.get(i % ne));
        let first = ev != 2;
        let last = ev != 1;
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let devloc = if is_null(cx, x1) { Some(grid_state_element(cx, s, dd, GSS_CURRLOC)) } else { None };
        if first {
            let (xx1, yy1) = if let Some(dl) = devloc {
                let rv = dl.bind(cx).as_vector::<f64>().unwrap();
                (rv.get(0), rv.get(1))
            } else {
                transform_locn(cx, s, x1, y1, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?
            };
            let (xx2, yy2) = transform_locn(cx, s, x2, y2, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
            let (mut vx, mut vy) =
                calc_arrow(cx, s, xx1, yy1, xx2, yy2, angle, length, i, &vpc, vp_w_cm, vp_h_cm, &gc, dd)?;
            // SAFETY: live GEDevDesc.
            let ok = unsafe {
                toDeviceX(xx2, GE_INCHES, dd).is_finite()
                    && toDeviceY(yy2, GE_INCHES, dd).is_finite()
                    && vx[1].is_finite()
                    && vy[1].is_finite()
            };
            if ok {
                draw_arrow(cx, &mut vx, &mut vy, atype, i, &gc, dd)?;
            }
        }
        if last {
            let (xxnm1, yynm1) = if is_null(cx, xnm1) {
                let dl = devloc.unwrap_or_else(|| grid_state_element(cx, s, dd, GSS_CURRLOC));
                let rv = dl.bind(cx).as_vector::<f64>().unwrap();
                (rv.get(0), rv.get(1))
            } else {
                transform_locn(cx, s, xnm1, ynm1, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?
            };
            let (xxn, yyn) = transform_locn(cx, s, xn, yn, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
            let (mut vx, mut vy) =
                calc_arrow(cx, s, xxn, yyn, xxnm1, yynm1, angle, length, i, &vpc, vp_w_cm, vp_h_cm, &gc, dd)?;
            // SAFETY: live GEDevDesc.
            let ok = unsafe {
                toDeviceX(xxnm1, GE_INCHES, dd).is_finite()
                    && toDeviceY(yynm1, GE_INCHES, dd).is_finite()
                    && vx[1].is_finite()
                    && vy[1].is_finite()
            };
            if ok {
                draw_arrow(cx, &mut vx, &mut vy, atype, i, &gc, dd)?;
            }
        }
    }
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 0, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_polygon
#[cold]
pub(crate) fn l_polygon(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, y: Root<'_>, index: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    if lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH)) {
        let black = mk_string(cx, s, b"black")?;
        set_vec_elt(cx, currentgp, GP_FILL, black);
    }
    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    // SAFETY: live GEDevDesc.
    ge_mode(cx, 1, dd)?;
    let np = r_len(cx, index);
    for i in 0..np {
        let indices = vec_elt(cx, s, index, i);
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let nx = r_len(cx, indices);
        let mut xx = vec![0.0f64; nx + 1];
        let mut yy = vec![0.0f64; nx + 1];
        let mut xold = robigo_heap::NA_REAL;
        let mut yold = robigo_heap::NA_REAL;
        let mut start = 0usize;
        for j in 0..nx {
            let idx = (indices.bind(cx).as_vector::<i32>().unwrap().get(j) - 1) as usize;
            let (tx, ty) = transform_locn(cx, s, x, y, idx, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
            // SAFETY: live GEDevDesc.
            unsafe {
                xx[j] = toDeviceX(tx, GE_INCHES, dd);
                yy[j] = toDeviceY(ty, GE_INCHES, dd);
            }
            let cur_fin = xx[j].is_finite() && yy[j].is_finite();
            let old_fin = xold.is_finite() && yold.is_finite();
            if cur_fin && !old_fin {
                start = j;
            } else if old_fin && !cur_fin {
                if j - start > 1 {
                    // SAFETY: live GEDevDesc and valid slices.
                    ge_polygon(cx, &mut xx[start..j], &mut yy[start..j], &gc, dd)?;
                }
            } else if old_fin && j == nx - 1 {
                // SAFETY: live GEDevDesc and valid slices.
                ge_polygon(cx, &mut xx[start..nx], &mut yy[start..nx], &gc, dd)?;
            }
            xold = xx[j];
            yold = yy[j];
        }
    }
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 0, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:gridCircle
fn grid_circle(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    r: Root<'_>,
    theta: f64,
    draw: bool,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    if !draw || lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH)) {
        let black = mk_string(cx, s, b"black")?;
        set_vec_elt(cx, currentgp, GP_FILL, black);
    }
    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let nr = unit_length(cx, s, r)?;
    let nx = unit_length(cx, s, x)?.max(unit_length(cx, s, y)?).max(nr);
    if draw {
        // SAFETY: live GEDevDesc.
        ge_mode(cx, 1, dd)?;
    }
    let mut ncirc = 0usize;
    let mut xmin = f64::MAX;
    let mut xmax = -f64::MAX;
    let mut ymin = f64::MAX;
    let mut ymax = -f64::MAX;
    let mut last_xx = 0.0;
    let mut last_yy = 0.0;
    let mut last_rr = 0.0;

    if nx > 0 && nr == 0 {
        return Err(cx.error("zero-length circle radius"));
    }
    for i in 0..nx {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let (xx, yy) = if draw {
            transform_locn(cx, s, x, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?
        } else {
            (
                transform_x_to_inches(cx, s, x, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?,
                transform_y_to_inches(cx, s, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?,
            )
        };
        let rr1 = transform_width_to_inches(cx, s, r, i % nr, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        let rr2 = transform_height_to_inches(cx, s, r, i % nr, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        let rr = rr1.abs().min(rr2.abs());
        last_xx = xx;
        last_yy = yy;
        last_rr = rr;
        if xx.is_finite() && yy.is_finite() && rr.is_finite() {
            if draw {
                // SAFETY: live GEDevDesc.
                let (dx, dy, dr) = unsafe {
                    (toDeviceX(xx, GE_INCHES, dd), toDeviceY(yy, GE_INCHES, dd), toDeviceWidth(rr, GE_INCHES, dd))
                };
                ge_circle(cx, dx, dy, dr, &gc, dd)?;
            } else {
                xmin = xmin.min(xx + rr).min(xx - rr);
                xmax = xmax.max(xx + rr).max(xx - rr);
                ymin = ymin.min(yy + rr).min(yy - rr);
                ymax = ymax.max(yy + rr).max(yy - rr);
                ncirc += 1;
            }
        }
    }

    if draw {
        // SAFETY: live GEDevDesc.
        ge_mode(cx, 0, dd)?;
        return Ok(cx.nil().sexp());
    }
    if ncirc > 0 {
        let (edgex, edgey) = if ncirc == 1 {
            circle_edge(last_xx, last_yy, last_rr, theta)
        } else {
            rect_edge(xmin, ymin, xmax, ymax, theta)
        };
        let scale = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
        let res = alloc_real(cx, s, 4)?;
        set_real_elt(cx, res, 0, edgex / scale);
        set_real_elt(cx, res, 1, edgey / scale);
        set_real_elt(cx, res, 2, (xmax - xmin) / scale);
        set_real_elt(cx, res, 3, (ymax - ymin) / scale);
        return Ok(res.bind(cx).sexp());
    }
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_circle(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, y: Root<'_>, r: Root<'_>) -> RResult<Sexp> {
    let _ = grid_circle(cx, s, x, y, r, 0.0, true)?;
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_circle_bounds(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    r: Root<'_>,
    theta: Root<'_>,
) -> RResult<Sexp> {
    grid_circle(cx, s, x, y, r, real0(cx, theta), false)
}

// R: grid/src/grid.c:gridRect
#[allow(clippy::too_many_arguments)]
fn grid_rect(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    w: Root<'_>,
    h: Root<'_>,
    hjust: Root<'_>,
    vjust: Root<'_>,
    theta: f64,
    draw: bool,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    if !draw || lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH)) {
        let black = mk_string(cx, s, b"black")?;
        set_vec_elt(cx, currentgp, GP_FILL, black);
    }
    let (vp_w_cm, vp_h_cm, transform, rot_angle) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let maxn =
        unit_length(cx, s, x)?.max(unit_length(cx, s, y)?).max(unit_length(cx, s, w)?).max(unit_length(cx, s, h)?);
    let nhj = r_len(cx, hjust);
    let nvj = r_len(cx, vjust);
    if draw {
        // SAFETY: live GEDevDesc.
        ge_mode(cx, 1, dd)?;
    }
    let mut nrect = 0usize;
    let mut xmin = f64::MAX;
    let mut xmax = -f64::MAX;
    let mut ymin = f64::MAX;
    let mut ymax = -f64::MAX;
    let mut edgex = 0.0;
    let mut edgey = 0.0;

    if maxn > 0 && (nhj == 0 || nvj == 0) {
        return Err(cx.error("zero-length justification"));
    }
    for i in 0..maxn {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let (xx, yy) = if draw {
            transform_locn(cx, s, x, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?
        } else {
            (
                transform_x_to_inches(cx, s, x, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?,
                transform_y_to_inches(cx, s, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?,
            )
        };
        let ww = transform_width_to_inches(cx, s, w, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        let hh = transform_height_to_inches(cx, s, h, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        let hj = numeric(cx, hjust, (i % nhj) as isize);
        let vj = numeric(cx, vjust, (i % nvj) as isize);

        if draw {
            if rot_angle == 0.0 {
                let jx = justify_x(xx, ww, hj);
                let jy = justify_y(yy, hh, vj);
                // SAFETY: live GEDevDesc.
                let (dx, dy, dw, dh) = unsafe {
                    (
                        toDeviceX(jx, GE_INCHES, dd),
                        toDeviceY(jy, GE_INCHES, dd),
                        toDeviceWidth(ww, GE_INCHES, dd),
                        toDeviceHeight(hh, GE_INCHES, dd),
                    )
                };
                if dx.is_finite() && dy.is_finite() && dw.is_finite() && dh.is_finite() {
                    ge_rect(cx, dx, dy, dx + dw, dy + dh, &gc, dd)?;
                }
            } else {
                let zero_in = make_unit(cx, s, 0.0, L_INCHES)?;
                let (xadj, yadj) = justification(ww, hh, hj, vj);
                let xadj_in = make_unit(cx, s, xadj, L_INCHES)?;
                let yadj_in = make_unit(cx, s, yadj, L_INCHES)?;
                let (dw0, dh0) =
                    transform_dimn(cx, s, xadj_in, yadj_in, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, rot_angle)?;
                let mut xxx = [0.0f64; 5];
                let mut yyy = [0.0f64; 5];
                xxx[0] = xx + dw0;
                yyy[0] = yy + dh0;
                let hh_in = make_unit(cx, s, hh, L_INCHES)?;
                let (dw1, dh1) = transform_dimn(cx, s, zero_in, hh_in, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, rot_angle)?;
                xxx[1] = xxx[0] + dw1;
                yyy[1] = yyy[0] + dh1;
                let ww_in = make_unit(cx, s, ww, L_INCHES)?;
                let (dw2, dh2) = transform_dimn(cx, s, ww_in, hh_in, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, rot_angle)?;
                xxx[2] = xxx[0] + dw2;
                yyy[2] = yyy[0] + dh2;
                let (dw3, dh3) = transform_dimn(cx, s, ww_in, zero_in, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, rot_angle)?;
                xxx[3] = xxx[0] + dw3;
                yyy[3] = yyy[0] + dh3;
                if xxx[..4].iter().all(|v| v.is_finite()) && yyy[..4].iter().all(|v| v.is_finite()) {
                    // SAFETY: live GEDevDesc.
                    unsafe {
                        for k in 0..4 {
                            xxx[k] = toDeviceX(xxx[k], GE_INCHES, dd);
                            yyy[k] = toDeviceY(yyy[k], GE_INCHES, dd);
                        }
                    }
                    xxx[4] = xxx[0];
                    yyy[4] = yyy[0];
                    let tmpcol = gc.col;
                    gc.col = R_TRANWHITE as c_int;
                    ge_polygon(cx, &mut xxx, &mut yyy, &gc, dd)?;
                    gc.col = tmpcol;
                    gc.fill = R_TRANWHITE as c_int;
                    ge_polygon(cx, &mut xxx, &mut yyy, &gc, dd)?;
                }
            }
        } else {
            let jx = justify_x(xx, ww, hj);
            let jy = justify_y(yy, hh, vj);
            if jx.is_finite() && jy.is_finite() && ww.is_finite() && hh.is_finite() {
                xmin = xmin.min(jx).min(jx + ww);
                xmax = xmax.max(jx).max(jx + ww);
                ymin = ymin.min(jy).min(jy + hh);
                ymax = ymax.max(jy).max(jy + hh);
                let (ex, ey) = rect_edge(jx, jy, jx + ww, jy + hh, theta);
                edgex = ex;
                edgey = ey;
                nrect += 1;
            }
        }
    }

    if draw {
        // SAFETY: live GEDevDesc.
        ge_mode(cx, 0, dd)?;
    }
    if nrect > 0 {
        if nrect > 1 {
            let (ex, ey) = rect_edge(xmin, ymin, xmax, ymax, theta);
            edgex = ex;
            edgey = ey;
        }
        let scale = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
        let res = alloc_real(cx, s, 4)?;
        set_real_elt(cx, res, 0, edgex / scale);
        set_real_elt(cx, res, 1, edgey / scale);
        set_real_elt(cx, res, 2, (xmax - xmin) / scale);
        set_real_elt(cx, res, 3, (ymax - ymin) / scale);
        return Ok(res.bind(cx).sexp());
    }
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_rect(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    w: Root<'_>,
    h: Root<'_>,
    hjust: Root<'_>,
    vjust: Root<'_>,
) -> RResult<Sexp> {
    let _ = grid_rect(cx, s, x, y, w, h, hjust, vjust, 0.0, true)?;
    Ok(cx.nil().sexp())
}

#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) fn l_rect_bounds(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    w: Root<'_>,
    h: Root<'_>,
    hjust: Root<'_>,
    vjust: Root<'_>,
    theta: Root<'_>,
) -> RResult<Sexp> {
    grid_rect(cx, s, x, y, w, h, hjust, vjust, real0(cx, theta), false)
}

// R: grid/src/grid.c:L_path
#[cold]
pub(crate) fn l_path(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    index: Root<'_>,
    rule: Root<'_>,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    if lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH)) {
        let black = mk_string(cx, s, b"black")?;
        set_vec_elt(cx, currentgp, GP_FILL, black);
    }
    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let winding = as_logical_scalar(cx, rule);
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 1, dd)?;
    let npaths = r_len(cx, index);
    for h in 0..npaths {
        let poly_ind = vec_elt(cx, s, index, h);
        let npoly = r_len(cx, poly_ind);
        let mut nper = Vec::with_capacity(npoly);
        let mut ntot = 0usize;
        for i in 0..npoly {
            let len = r_len(cx, vec_elt(cx, s, poly_ind, i));
            nper.push(len as c_int);
            ntot += len;
        }
        let mut xx = Vec::with_capacity(ntot);
        let mut yy = Vec::with_capacity(ntot);
        for i in 0..npoly {
            let pi = vec_elt(cx, s, poly_ind, i);
            let n = nper[i] as usize;
            for j in 0..n {
                let idx = (pi.bind(cx).as_vector::<i32>().unwrap().get(j) - 1) as usize;
                let (tx, ty) = transform_locn(cx, s, x, y, idx, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
                // SAFETY: live GEDevDesc.
                let (dx, dy) = unsafe { (toDeviceX(tx, GE_INCHES, dd), toDeviceY(ty, GE_INCHES, dd)) };
                if !dx.is_finite() || !dy.is_finite() {
                    // SAFETY: live GEDevDesc.
                    ge_mode(cx, 0, dd)?;
                    return Err(cx.error("non-finite x or y in graphics path"));
                }
                xx.push(dx);
                yy.push(dy);
            }
        }
        update_gcontext(cx, s, currentgp, h, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        // SAFETY: live GEDevDesc and valid slices.
        ge_path(cx, &mut xx, &mut yy, npoly as c_int, &mut nper, winding, &gc, dd)?;
    }
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 0, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_raster
#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) fn l_raster(
    cx: &mut Cx,
    s: Scope<'_>,
    raster: Root<'_>,
    x: Root<'_>,
    y: Root<'_>,
    w: Root<'_>,
    h: Root<'_>,
    hjust: Root<'_>,
    vjust: Root<'_>,
    interpolate: Root<'_>,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let transp = mk_string(cx, s, b"transparent")?;
    set_vec_elt(cx, currentgp, GP_FILL, transp);
    let (vp_w_cm, vp_h_cm, transform, rot_angle) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let n = r_len(cx, raster);
    if n == 0 {
        return Err(cx.error("Empty raster"));
    }
    let mut image: Vec<u32> = if inherits(cx, raster, b"nativeRaster") && raster.bind(cx).sexptype() == INTSXP {
        raster.bind(cx).as_vector::<i32>().unwrap().elements().iter().map(|&v| v as u32).collect()
    } else {
        let mut img = Vec::with_capacity(n);
        for i in 0..n {
            let c = call_rgb_par3(cx, raster.bind(cx).sexp(), i as c_int, R_TRANWHITE)?;
            img.push(c);
        }
        img
    };

    let (dim0, dim1) = robigo_rtbuiltins::attrib::get_value(raster.bind(cx), b"dim")
        .and_then(|d| d.as_vector::<i32>())
        .filter(|iv| iv.len() >= 2)
        .map_or((1, n as i32), |iv| (iv.get(0), iv.get(1)));

    let maxn =
        unit_length(cx, s, x)?.max(unit_length(cx, s, y)?).max(unit_length(cx, s, w)?).max(unit_length(cx, s, h)?);
    let nhj = r_len(cx, hjust);
    let nvj = r_len(cx, vjust);
    let ninterp = r_len(cx, interpolate);
    if maxn > 0 && (nhj == 0 || nvj == 0 || ninterp == 0) {
        return Err(cx.error("zero-length raster justification or interpolate"));
    }

    // SAFETY: live GEDevDesc.
    ge_mode(cx, 1, dd)?;
    for i in 0..maxn {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let (xx, yy) = transform_locn(cx, s, x, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
        let ww = transform_width_to_inches(cx, s, w, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        let hh = transform_height_to_inches(cx, s, h, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        let hj = numeric(cx, hjust, (i % nhj) as isize);
        let vj = numeric(cx, vjust, (i % nvj) as isize);
        let interp = interpolate.bind(cx).as_vector::<robigo_rtcore::Lgl>().map_or(0, |v| v.get(i % ninterp).0);

        if rot_angle == 0.0 {
            let jx = justify_x(xx, ww, hj);
            let jy = justify_y(yy, hh, vj);
            // SAFETY: live GEDevDesc.
            let (dx, dy, dw, dh) = unsafe {
                (
                    toDeviceX(jx, GE_INCHES, dd),
                    toDeviceY(jy, GE_INCHES, dd),
                    toDeviceWidth(ww, GE_INCHES, dd),
                    toDeviceHeight(hh, GE_INCHES, dd),
                )
            };
            if dx.is_finite() && dy.is_finite() && dw.is_finite() && dh.is_finite() {
                ge_raster(cx, &mut image, dim1, dim0, dx, dy, dw, dh, rot_angle, interp, &gc, dd)?;
            }
        } else {
            let (xadj, yadj) = justification(ww, hh, hj, vj);
            let xadj_in = make_unit(cx, s, xadj, L_INCHES)?;
            let yadj_in = make_unit(cx, s, yadj, L_INCHES)?;
            let (dw0, dh0) = transform_dimn(cx, s, xadj_in, yadj_in, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, rot_angle)?;
            // SAFETY: live GEDevDesc.
            let (xbl, ybl, dw, dh) = unsafe {
                (
                    toDeviceX(xx + dw0, GE_INCHES, dd),
                    toDeviceY(yy + dh0, GE_INCHES, dd),
                    toDeviceWidth(ww, GE_INCHES, dd),
                    toDeviceHeight(hh, GE_INCHES, dd),
                )
            };
            if xbl.is_finite() && ybl.is_finite() && dw.is_finite() && dh.is_finite() {
                ge_raster(cx, &mut image, dim1, dim0, xbl, ybl, dw, dh, rot_angle, interp, &gc, dd)?;
            }
        }
    }
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 0, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_cap
#[cold]
pub(crate) fn l_cap(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    // SAFETY: live GEDevDesc.
    let raster_sexp = ge_cap(cx, dd)?;
    if raster_sexp.is_null() {
        return Ok(cx.nil().sexp());
    }
    // SAFETY: live Sexp returned by GECap.
    let raster = s.root(cx, unsafe { Ref::from_sexp(raster_sexp, cx) });
    if is_null(cx, raster) {
        return Ok(cx.nil().sexp());
    }
    let size = r_len(cx, raster);
    let (nrow, ncol) = robigo_rtbuiltins::attrib::get_value(raster.bind(cx), b"dim")
        .and_then(|d| d.as_vector::<i32>())
        .map_or((1, size as i32), |iv| (iv.get(0), iv.get(1)));
    let nrow_u = nrow as usize;
    let ncol_u = ncol as usize;
    let image = alloc_str(cx, s, size)?;
    for i in 0..size {
        let col = i % ncol_u + 1;
        let row = i / ncol_u + 1;
        let color = raster.bind(cx).as_vector::<i32>().unwrap().get(i) as u32;
        let cname_ptr = call_col2name(cx, color)?;
        // SAFETY: NUL-terminated string from col2name.
        let bytes = unsafe { CStr::from_ptr(cname_ptr) }.to_bytes();
        set_str_elt(cx, s, image, (col - 1) * nrow_u + row - 1, bytes)?;
    }
    let idim = alloc_int(cx, s, 2)?;
    set_int_elt(cx, idim, 0, nrow);
    set_int_elt(cx, idim, 1, ncol);
    robigo_rtbuiltins::attrib::set::set_attrib(cx, image, b"dim", idim)?;
    Ok(image.bind(cx).sexp())
}

fn coerce_text_label<'s>(cx: &mut Cx, s: Scope<'s>, label: Root<'_>) -> RResult<Root<'s>> {
    let t = label.bind(cx).sexptype();
    if t == EXPRSXP || t == STRSXP {
        return Ok(s.root(cx, label.bind(cx)));
    }
    let target = if t == SYMSXP || t == LANGSXP { EXPRSXP } else { STRSXP };
    let o = s.out(cx);
    let r = o.root();
    robigo_rtbuiltins::coerce::coerce_vector(cx, label, target, o)?;
    Ok(r)
}

// R: grid/src/grid.c:gridText
#[allow(clippy::too_many_arguments)]
fn grid_text(
    cx: &mut Cx,
    s: Scope<'_>,
    label: Root<'_>,
    x: Root<'_>,
    y: Root<'_>,
    hjust: Root<'_>,
    vjust: Root<'_>,
    rot: Root<'_>,
    check_overlap: Root<'_>,
    theta: f64,
    draw: bool,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let transp = mk_string(cx, s, b"transparent")?;
    set_vec_elt(cx, currentgp, GP_FILL, transp);
    let (vp_w_cm, vp_h_cm, transform, rot_angle) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let nx = unit_length(cx, s, x)?.max(unit_length(cx, s, y)?);
    let mut xx = vec![0.0f64; nx];
    let mut yy = vec![0.0f64; nx];
    for i in 0..nx {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        if draw {
            let (tx, ty) = transform_locn(cx, s, x, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
            xx[i] = tx;
            yy[i] = ty;
        } else {
            xx[i] = transform_x_to_inches(cx, s, x, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
            yy[i] = transform_y_to_inches(cx, s, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        }
    }

    let txt = coerce_text_label(cx, s, label)?;
    let overlap_checking = lgl0(cx, check_overlap);
    let mut bounds: Vec<LRect> = Vec::new();
    let ntxt_len = r_len(cx, txt);
    let nhj = r_len(cx, hjust);
    let nvj = r_len(cx, vjust);
    let nrot = r_len(cx, rot);

    let mut edgex = 0.0;
    let mut edgey = 0.0;
    let mut xmin = f64::MAX;
    let mut xmax = -f64::MAX;
    let mut ymin = f64::MAX;
    let mut ymax = -f64::MAX;

    if ntxt_len > 0 {
        if nx > 0 && (nhj == 0 || nvj == 0 || nrot == 0) {
            return Err(cx.error("zero-length text justification or rotation"));
        }
        let mut ntxt = 0usize;
        if draw {
            // SAFETY: live GEDevDesc.
            ge_mode(cx, 1, dd)?;
        }
        for i in 0..nx {
            let mut do_drawing = true;
            update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
            let hj = numeric(cx, hjust, (i % nhj) as isize);
            let vj = numeric(cx, vjust, (i % nvj) as isize);
            let r_val = numeric(cx, rot, (i % nrot) as isize);
            let mut trect = LRect::default();
            if overlap_checking || !draw {
                trect = text_rect(cx, xx[i], yy[i], txt, i, &gc, hj, vj, r_val, dd)?;
                for b in &bounds {
                    if intersect(trect, *b) {
                        do_drawing = false;
                        break;
                    }
                }
                if do_drawing {
                    bounds.push(trect);
                }
            }
            if draw && do_drawing {
                // SAFETY: live GEDevDesc.
                unsafe {
                    xx[i] = toDeviceX(xx[i], GE_INCHES, dd);
                    yy[i] = toDeviceY(yy[i], GE_INCHES, dd);
                }
                if xx[i].is_finite() && yy[i].is_finite() {
                    update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
                    if txt.bind(cx).sexptype() == EXPRSXP {
                        let expr_r = s.root(cx, txt.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i % ntxt_len));
                        ge_math_text(cx, xx[i], yy[i], expr_r, hj, vj, r_val + rot_angle, &gc, dd)?;
                    } else {
                        let (cstr, enc) = {
                            let ch = txt.bind(cx).as_vector::<Char<'_>>().unwrap().get(i % ntxt_len);
                            let enc = if gc.fontface == 5 {
                                5 // CE_SYMBOL (Rinternals.h)
                            } else {
                                match ch.enc() {
                                    Encoding::Utf8 => 1,
                                    Encoding::Latin1 => 2,
                                    Encoding::Bytes => 3,
                                    Encoding::Native => 0,
                                }
                            };
                            let cstr = CString::new(ch.bytes()).unwrap_or_else(|_| CString::new("").unwrap());
                            (cstr, enc)
                        };
                        ge_text(cx, xx[i], yy[i], cstr.as_ptr(), enc, hj, vj, r_val + rot_angle, &gc, dd)?;
                    }
                }
            }
            if !draw && xx[i].is_finite() && yy[i].is_finite() {
                xmin = xmin.min(trect.x1.min(trect.x2).min(trect.x3).min(trect.x4));
                xmax = xmax.max(trect.x1.max(trect.x2).max(trect.x3).max(trect.x4));
                ymin = ymin.min(trect.y1.min(trect.y2).min(trect.y3).min(trect.y4));
                ymax = ymax.max(trect.y1.max(trect.y2).max(trect.y3).max(trect.y4));
                if theta.is_finite() {
                    let xxx = [trect.x4, trect.x3, trect.x2, trect.x1];
                    let yyy = [trect.y4, trect.y3, trect.y2, trect.y1];
                    let (ex, ey) = polygon_edge(cx, &xxx, &yyy, theta)?;
                    edgex = ex;
                    edgey = ey;
                }
                ntxt += 1;
            }
        }
        if draw {
            // SAFETY: live GEDevDesc.
            ge_mode(cx, 0, dd)?;
        }
        if ntxt > 0 {
            if ntxt > 1 && theta.is_finite() {
                let (ex, ey) = rect_edge(xmin, ymin, xmax, ymax, theta);
                edgex = ex;
                edgey = ey;
            }
            let scale = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
            let res = alloc_real(cx, s, 6)?;
            set_real_elt(cx, res, 0, edgex / scale);
            set_real_elt(cx, res, 1, edgey / scale);
            set_real_elt(cx, res, 2, (xmax - xmin) / scale);
            set_real_elt(cx, res, 3, (ymax - ymin) / scale);
            set_real_elt(cx, res, 4, xmin / scale);
            set_real_elt(cx, res, 5, ymin / scale);
            return Ok(res.bind(cx).sexp());
        }
    }
    Ok(cx.nil().sexp())
}

#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) fn l_text(
    cx: &mut Cx,
    s: Scope<'_>,
    label: Root<'_>,
    x: Root<'_>,
    y: Root<'_>,
    hjust: Root<'_>,
    vjust: Root<'_>,
    rot: Root<'_>,
    check_overlap: Root<'_>,
) -> RResult<Sexp> {
    let _ = grid_text(cx, s, label, x, y, hjust, vjust, rot, check_overlap, 0.0, true)?;
    Ok(cx.nil().sexp())
}

#[cold]
#[allow(clippy::too_many_arguments)]
pub(crate) fn l_text_bounds(
    cx: &mut Cx,
    s: Scope<'_>,
    label: Root<'_>,
    x: Root<'_>,
    y: Root<'_>,
    hjust: Root<'_>,
    vjust: Root<'_>,
    rot: Root<'_>,
    theta: Root<'_>,
) -> RResult<Sexp> {
    let check_overlap = scalar_logical(cx, s, false)?;
    grid_text(cx, s, label, x, y, hjust, vjust, rot, check_overlap, real0(cx, theta), false)
}

// R: grid/src/grid.c:L_clip
#[cold]
pub(crate) fn l_clip(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    w: Root<'_>,
    h: Root<'_>,
    hjust: Root<'_>,
    vjust: Root<'_>,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let currentgp = grid_state_element(cx, s, dd, GSS_GPAR);
    let (vp_w_cm, vp_h_cm, transform, rot_angle) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 1, dd)?;
    let mut gc = RGeGcontext::zeroed();
    gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;
    let (xx, yy) = transform_locn(cx, s, x, y, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
    let ww = transform_width_to_inches(cx, s, w, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
    let hh = transform_height_to_inches(cx, s, h, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
    if rot_angle == 0.0 {
        let jx = justify_x(xx, ww, real0(cx, hjust));
        let jy = justify_y(yy, hh, real0(cx, vjust));
        // SAFETY: live GEDevDesc.
        let (dx, dy, dw, dh) = unsafe {
            (
                toDeviceX(jx, GE_INCHES, dd),
                toDeviceY(jy, GE_INCHES, dd),
                toDeviceWidth(ww, GE_INCHES, dd),
                toDeviceHeight(hh, GE_INCHES, dd),
            )
        };
        if dx.is_finite() && dy.is_finite() && dw.is_finite() && dh.is_finite() {
            // SAFETY: live GEDevDesc.
            ge_set_clip(cx, dx, dy, dx + dw, dy + dh, dd)?;
            let cur_clip = alloc_real(cx, s, 4)?;
            set_real_elt(cx, cur_clip, 0, dx);
            set_real_elt(cx, cur_clip, 1, dy);
            set_real_elt(cx, cur_clip, 2, dx + dw);
            set_real_elt(cx, cur_clip, 3, dy + dh);
            set_vec_elt(cx, currentvp, PVP_CLIPRECT, cur_clip);
        }
    } else {
        cx.warning("unable to clip to rotated rectangle")?;
    }
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 0, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_pretty & L_pretty2
#[cold]
pub(crate) fn l_pretty(cx: &mut Cx, s: Scope<'_>, scale: Root<'_>) -> RResult<Sexp> {
    let five = scalar_int(cx, s, 5)?;
    l_pretty2(cx, s, scale, five)
}

#[cold]
pub(crate) fn l_pretty2(cx: &mut Cx, s: Scope<'_>, scale: Root<'_>, n_arg: Root<'_>) -> RResult<Sexp> {
    let mut min = numeric(cx, scale, 0);
    let mut max = numeric(cx, scale, 1);
    let mut n = {
        let r = n_arg.bind(cx);
        if let Some(iv) = r.as_vector::<i32>() {
            if iv.is_empty() { robigo_heap::NA_INTEGER } else { iv.get(0) }
        } else if let Some(rv) = r.as_vector::<f64>() {
            if rv.is_empty() || !rv.get(0).is_finite() { robigo_heap::NA_INTEGER } else { rv.get(0) as i32 }
        } else if let Some(lv) = r.as_vector::<robigo_rtcore::Lgl>() {
            if lv.is_empty() { robigo_heap::NA_INTEGER } else { lv.get(0).0 }
        } else {
            robigo_heap::NA_INTEGER
        }
    };
    let swap = min > max;
    if swap {
        std::mem::swap(&mut min, &mut max);
    }
    ge_pretty(cx, &mut min, &mut max, &mut n)?;
    if swap {
        std::mem::swap(&mut min, &mut max);
    }
    // CreateAtVector with logflag = FALSE
    let nn = (n.abs() as f64 + 0.25) as usize;
    let dn = nn.max(1) as f64;
    let rng = max - min;
    let out = alloc_real(cx, s, nn + 1)?;
    if !rng.is_finite() {
        let r_step = max / dn - min / dn;
        let small = r_step.abs() / 100.0;
        for i in 0..=nn {
            let a_i = min + (i as f64) * r_step;
            set_real_elt(cx, out, i, if a_i.abs() < small { 0.0 } else { a_i });
        }
    } else {
        let small = rng.abs() / 100.0 / dn;
        for i in 0..=nn {
            let a_i = min + (i as f64 / dn) * rng;
            set_real_elt(cx, out, i, if a_i.abs() < small { 0.0 } else { a_i });
        }
    }
    Ok(out.bind(cx).sexp())
}

// R: grid/src/grid.c:L_locator
#[cold]
pub(crate) fn l_locator(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 2, dd)?;
    let answer = alloc_real(cx, s, 2)?;
    let (ok, x, y) = with_c_device(cx, move || {
        let mut x: c_double = 0.0;
        let mut y: c_double = 0.0;
        // SAFETY: live GEDevDesc / DevDesc.
        let ok = unsafe {
            let dev = (*dd).dev;
            !dev.is_null() && (*dev).locator.is_some_and(|loc| loc(&mut x, &mut y, dev) != 0)
        };
        (ok, x, y)
    })?;
    if ok {
        // SAFETY: live GEDevDesc.
        let (fx, fy) = unsafe { (fromDeviceX(x, GE_INCHES, dd), fromDeviceY(y, GE_INCHES, dd)) };
        set_real_elt(cx, answer, 0, fx);
        set_real_elt(cx, answer, 1, fy);
    } else {
        set_real_elt(cx, answer, 0, robigo_heap::NA_REAL);
        set_real_elt(cx, answer, 1, robigo_heap::NA_REAL);
    }
    // SAFETY: live GEDevDesc.
    ge_mode(cx, 0, dd)?;
    Ok(answer.bind(cx).sexp())
}

// R: grid/src/grid.c:L_locnBounds
#[cold]
pub(crate) fn l_locn_bounds(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, y: Root<'_>, theta: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let nil = s.root(cx, cx.nil());
    set_list_element(cx, currentgp, b"fill", nil);
    let (vp_w_cm, vp_h_cm, _, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let nx = unit_length(cx, s, x)?.max(unit_length(cx, s, y)?);
    let mut xx = vec![0.0f64; nx];
    let mut yy = vec![0.0f64; nx];
    let mut nloc = 0usize;
    let mut xmin = f64::MAX;
    let mut xmax = -f64::MAX;
    let mut ymin = f64::MAX;
    let mut ymax = -f64::MAX;
    for i in 0..nx {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        xx[i] = transform_x_to_inches(cx, s, x, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        yy[i] = transform_y_to_inches(cx, s, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        if xx[i].is_finite() && yy[i].is_finite() {
            xmin = xmin.min(xx[i]);
            xmax = xmax.max(xx[i]);
            ymin = ymin.min(yy[i]);
            ymax = ymax.max(yy[i]);
            nloc += 1;
        }
    }
    if nloc > 0 {
        let (edgex, edgey) = hull_edge(cx, s, &xx, &yy, real0(cx, theta))?;
        let scale = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
        let res = alloc_real(cx, s, 6)?;
        set_real_elt(cx, res, 0, edgex / scale);
        set_real_elt(cx, res, 1, edgey / scale);
        set_real_elt(cx, res, 2, (xmax - xmin) / scale);
        set_real_elt(cx, res, 3, (ymax - ymin) / scale);
        set_real_elt(cx, res, 4, xmin / scale);
        set_real_elt(cx, res, 5, ymin / scale);
        return Ok(res.bind(cx).sexp());
    }
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_stringMetric
#[cold]
pub(crate) fn l_string_metric(cx: &mut Cx, s: Scope<'_>, label: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let nil = s.root(cx, cx.nil());
    set_list_element(cx, currentgp, b"fill", nil);
    let _ = get_viewport_transform(cx, s, currentvp, dd)?;
    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let txt = coerce_text_label(cx, s, label)?;
    let n = r_len(cx, txt);
    let ascent = alloc_real(cx, s, n)?;
    let descent = alloc_real(cx, s, n)?;
    let width = alloc_real(cx, s, n)?;
    let scale = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));

    for i in 0..n {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let gc_ptr: *const RGeGcontext = &gc;
        let (asc, dsc, wid) = if txt.bind(cx).sexptype() == EXPRSXP {
            let expr_r = s.root(cx, txt.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i % n));
            let expr = expr_r.bind(cx).sexp();
            with_c_device_roots(cx, &[txt, expr_r], move || {
                let (mut asc, mut dsc, mut wid) = (0.0, 0.0, 0.0);
                // SAFETY: live GEDevDesc, RGeGcontext, and pinned Sexp.
                unsafe { GEExpressionMetric(expr, gc_ptr, &mut asc, &mut dsc, &mut wid, dd) };
                (asc, dsc, wid)
            })?
        } else {
            let (cstr, enc) = {
                let ch = txt.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
                let enc = match ch.enc() {
                    Encoding::Utf8 => 1,
                    Encoding::Latin1 => 2,
                    Encoding::Bytes => 3,
                    Encoding::Native => 0,
                };
                let cstr = CString::new(ch.bytes()).unwrap_or_else(|_| CString::new("").unwrap());
                (cstr, enc)
            };
            let cptr = cstr.as_ptr();
            with_c_device(cx, move || {
                let (mut asc, mut dsc, mut wid) = (0.0, 0.0, 0.0);
                // SAFETY: live GEDevDesc, RGeGcontext, and NUL-terminated string.
                unsafe { GEStrMetric(cptr, enc, gc_ptr, &mut asc, &mut dsc, &mut wid, dd) };
                (asc, dsc, wid)
            })?
        };
        // SAFETY: live GEDevDesc.
        let (fa, fd, fw) = unsafe {
            (
                fromDeviceHeight(asc, GE_INCHES, dd) / scale,
                fromDeviceHeight(dsc, GE_INCHES, dd) / scale,
                fromDeviceWidth(wid, GE_INCHES, dd) / scale,
            )
        };
        set_real_elt(cx, ascent, i, fa);
        set_real_elt(cx, descent, i, fd);
        set_real_elt(cx, width, i, fw);
    }

    let result = alloc_list_vec(cx, s, 3)?;
    set_vec_elt(cx, result, 0, ascent);
    set_vec_elt(cx, result, 1, descent);
    set_vec_elt(cx, result, 2, width);
    Ok(result.bind(cx).sexp())
}
