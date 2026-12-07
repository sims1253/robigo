//! Pure-Rust port of GNU R 4.6.2's `grid/src/grid.c` (`symbolCoords`,
//! `symbolNumCoords`, `gridSymbol`, `gridPoints`, `L_points`, `L_pointsPoints`).

use super::gpar::{GP_CEX, GP_FILL, GP_FONTSIZE, GP_LINEHEIGHT, gp_cex, init_gcontext, update_gcontext};
use super::grid::{get_device, get_viewport_transform};
use super::state::{GSS_GPAR, GSS_RESOLVINGPATH, GSS_VP, grid_state_element};
use super::unit::{
    transform_locn, transform_width_to_inches, transform_x_to_inches, transform_y_to_inches, unit_length,
};
use super::util::{
    alloc_int, alloc_list_vec, alloc_real, as_logical_scalar, duplicate_root, ge_circle, ge_line, ge_mode, ge_polygon,
    ge_rect, ge_text, lgl0, mk_string, r_len, set_int_elt, set_real_elt, set_vec_elt, vec_elt,
};
use super::viewport::fill_viewport_context_from_viewport;
use crate::graphics::abi::{GE_INCHES, GEDevDesc, R_TRANWHITE, RGeGcontext};
use crate::graphics::{fromDeviceWidth, toDeviceHeight, toDeviceWidth, toDeviceX, toDeviceY};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, RResult, Root, Scope, Sexp};
use std::ffi::{CString, c_int};

const SMALL: f64 = 0.25;
const RADIUS: f64 = 0.375;
const SQRC: f64 = 0.886_226_925_452_758; // sqrt(pi / 4)
const DMDC: f64 = 1.253_314_137_315_500_3; // sqrt(pi / 4) * sqrt(2)
const TRC0: f64 = 1.555_120_301_556_214_2; // sqrt(4 * pi / (3 * sqrt(3)))
const TRC1: f64 = 1.346_773_687_088_598_3; // TRC0 * sqrt(3) / 2
const TRC2: f64 = 0.777_560_150_778_107_1; // TRC0 / 2

fn symbol_coords<'s>(cx: &mut Cx, s: Scope<'s>, x: &[f64], y: &[f64]) -> RResult<Root<'s>> {
    let n = x.len();
    let res = alloc_list_vec(cx, s, 2)?;
    let xs = alloc_real(cx, s, n)?;
    let ys = alloc_real(cx, s, n)?;
    for i in 0..n {
        set_real_elt(cx, xs, i, x[i]);
        set_real_elt(cx, ys, i, y[i]);
    }
    set_vec_elt(cx, res, 0, xs);
    set_vec_elt(cx, res, 1, ys);
    Ok(res)
}

fn circle_coords<'s>(cx: &mut Cx, s: Scope<'s>, x: f64, y: f64, r: f64) -> RResult<Root<'s>> {
    let mut cx_v = [0.0f64; 100];
    let mut cy_v = [0.0f64; 100];
    for i in 0..100 {
        let a = (i as f64) / 100.0 * 2.0 * std::f64::consts::PI;
        cx_v[i] = x + r * a.cos();
        cy_v[i] = y + r * a.sin();
    }
    symbol_coords(cx, s, &cx_v, &cy_v)
}

fn symbol_num_coords(pch: i32, closed: bool) -> usize {
    match pch {
        3 | 4 => {
            if !closed {
                2
            } else {
                1
            }
        }
        7 | 9 | 10 | 12 | 13 => {
            if closed {
                1
            } else {
                2
            }
        }
        8 => {
            if !closed {
                4
            } else {
                1
            }
        }
        11 | 14 if closed => 2,
        _ => 1,
    }
}

// R: grid/src/grid.c:gridSymbol
#[allow(clippy::too_many_arguments)]
fn grid_symbol<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    x: f64,
    y: f64,
    pch: i32,
    size: f64,
    draw: bool,
    closed: bool,
    num_coords: usize,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<Root<'s>> {
    let result = if draw { s.root(cx, cx.nil()) } else { alloc_list_vec(cx, s, num_coords)? };
    let maxchar: i32 = if gc.fontface != 5 { 127 } else { 255 };
    let nil_sexp = cx.nil().sexp();

    if pch == robigo_heap::NA_INTEGER {
        return Ok(result);
    } else if pch < 0 {
        if gc.fontface == 5 {
            return Err(cx.error("use of negative pch with symbol font is invalid"));
        }
        let ch = char::from_u32((-pch) as u32).ok_or_else(|| cx.error("invalid Unicode code point in pch"))?;
        let mut buf = [0u8; 8];
        let st = ch.encode_utf8(&mut buf);
        let cstr = CString::new(st.as_bytes()).unwrap();
        if draw {
            // SAFETY: live GEDevDesc, RGeGcontext, NUL-terminated UTF-8 string.
            ge_text(cx, x, y, cstr.as_ptr(), 1, robigo_heap::NA_REAL, robigo_heap::NA_REAL, 0.0, gc, dd)?;
        } else {
            cx.warning("Coordinates for text pch not yet supported")?;
        }
        return Ok(result);
    } else if (b' ' as i32..=maxchar).contains(&pch) {
        if pch == b'.' as i32 {
            gc.fill = gc.col;
            gc.col = R_TRANWHITE as c_int;
            gc.pattern_fill = nil_sexp;
            if draw {
                // SAFETY: live GEDevDesc.
                let (mut xc, mut yc) = unsafe {
                    (
                        size * toDeviceWidth(0.005, GE_INCHES, dd).abs(),
                        size * toDeviceHeight(0.005, GE_INCHES, dd).abs(),
                    )
                };
                if size > 0.0 && xc < 0.5 {
                    xc = 0.5;
                }
                if size > 0.0 && yc < 0.5 {
                    yc = 0.5;
                }
                ge_rect(cx, x - xc, y - yc, x + xc, y + yc, gc, dd)?;
            } else if closed {
                let xc = size * 0.005;
                let yc = size * 0.005;
                let c = symbol_coords(cx, s, &[x - xc, x - xc, x + xc, x + xc], &[y - yc, y + yc, y + yc, y - yc])?;
                set_vec_elt(cx, result, 0, c);
            }
        } else {
            let cstr = CString::new([pch as u8]).unwrap();
            if draw {
                let enc = if gc.fontface == 5 { 6 } else { 0 };
                // SAFETY: live GEDevDesc, RGeGcontext, NUL-terminated string.
                ge_text(cx, x, y, cstr.as_ptr(), enc, robigo_heap::NA_REAL, robigo_heap::NA_REAL, 0.0, gc, dd)?;
            } else {
                cx.warning("Coordinates for text pch not yet supported")?;
            }
        }
        return Ok(result);
    } else if pch > maxchar {
        cx.warning(&format!("pch value '{pch}' is invalid in this locale"))?;
        return Ok(result);
    }

    // SAFETY: live GEDevDesc.
    let gstr_0 = if draw { unsafe { fromDeviceWidth(size, GE_INCHES, dd) } } else { size };
    let to_w = |v: f64| -> f64 {
        if draw {
            // SAFETY: live GEDevDesc.
            unsafe { toDeviceWidth(v, GE_INCHES, dd) }
        } else {
            v
        }
    };
    let to_h = |v: f64| -> f64 {
        if draw {
            // SAFETY: live GEDevDesc.
            unsafe { toDeviceHeight(v, GE_INCHES, dd) }
        } else {
            v
        }
    };

    match pch {
        0 => {
            let xc = to_w(RADIUS * gstr_0);
            let yc = to_h(RADIUS * gstr_0);
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_rect(cx, x - xc, y - yc, x + xc, y + yc, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &[x - xc, x - xc, x + xc, x + xc], &[y - yc, y + yc, y + yc, y - yc])?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        1 => {
            let xc = RADIUS * size;
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_circle(cx, x, y, xc, gc, dd)?;
            } else if closed {
                let c = circle_coords(cx, s, x, y, xc)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        2 => {
            let base = RADIUS * gstr_0;
            let r = to_h(TRC0 * base);
            let yc = to_h(TRC2 * base);
            let xc = to_w(TRC1 * base);
            let mut xx = [x, x + xc, x - xc];
            let mut yy = [y + r, y - yc, y - yc];
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        3 => {
            let xc = to_w(std::f64::consts::SQRT_2 * RADIUS * gstr_0);
            let yc = to_h(std::f64::consts::SQRT_2 * RADIUS * gstr_0);
            if draw {
                ge_line(cx, x - xc, y, x + xc, y, gc, dd)?;
                ge_line(cx, x, y - yc, x, y + yc, gc, dd)?;
            } else if !closed {
                let h = symbol_coords(cx, s, &[x - xc, x + xc], &[y, y])?;
                let v = symbol_coords(cx, s, &[x, x], &[y - yc, y + yc])?;
                set_vec_elt(cx, result, 0, h);
                set_vec_elt(cx, result, 1, v);
            }
        }
        4 => {
            let xc = to_w(RADIUS * gstr_0);
            let yc = to_h(RADIUS * gstr_0);
            if draw {
                ge_line(cx, x - xc, y - yc, x + xc, y + yc, gc, dd)?;
                ge_line(cx, x - xc, y + yc, x + xc, y - yc, gc, dd)?;
            } else if !closed {
                let u = symbol_coords(cx, s, &[x - xc, x + xc], &[y - yc, y + yc])?;
                let d = symbol_coords(cx, s, &[x - xc, x + xc], &[y + yc, y - yc])?;
                set_vec_elt(cx, result, 0, u);
                set_vec_elt(cx, result, 1, d);
            }
        }
        5 => {
            let xc = to_w(std::f64::consts::SQRT_2 * RADIUS * gstr_0);
            let yc = to_h(std::f64::consts::SQRT_2 * RADIUS * gstr_0);
            let mut xx = [x - xc, x, x + xc, x];
            let mut yy = [y, y + yc, y, y - yc];
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        6 => {
            let base = RADIUS * gstr_0;
            let r = to_h(TRC0 * base);
            let yc = to_h(TRC2 * base);
            let xc = to_w(TRC1 * base);
            let mut xx = [x, x + xc, x - xc];
            let mut yy = [y - r, y + yc, y + yc];
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        7 => {
            let xc = to_w(RADIUS * gstr_0);
            let yc = to_h(RADIUS * gstr_0);
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                ge_rect(cx, x - xc, y - yc, x + xc, y + yc, gc, dd)?;
                ge_line(cx, x - xc, y - yc, x + xc, y + yc, gc, dd)?;
                ge_line(cx, x - xc, y + yc, x + xc, y - yc, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &[x - xc, x - xc, x + xc, x + xc], &[y - yc, y + yc, y + yc, y - yc])?;
                set_vec_elt(cx, result, 0, c);
            } else {
                let u = symbol_coords(cx, s, &[x - xc, x + xc], &[y - yc, y + yc])?;
                let d = symbol_coords(cx, s, &[x - xc, x + xc], &[y + yc, y - yc])?;
                set_vec_elt(cx, result, 0, u);
                set_vec_elt(cx, result, 1, d);
            }
        }
        8 => {
            let xc1 = to_w(RADIUS * gstr_0);
            let yc1 = to_h(RADIUS * gstr_0);
            let xc2 = to_w(std::f64::consts::SQRT_2 * RADIUS * gstr_0);
            let yc2 = to_h(std::f64::consts::SQRT_2 * RADIUS * gstr_0);
            if draw {
                ge_line(cx, x - xc1, y - yc1, x + xc1, y + yc1, gc, dd)?;
                ge_line(cx, x - xc1, y + yc1, x + xc1, y - yc1, gc, dd)?;
                ge_line(cx, x - xc2, y, x + xc2, y, gc, dd)?;
                ge_line(cx, x, y - yc2, x, y + yc2, gc, dd)?;
            } else if !closed {
                let u = symbol_coords(cx, s, &[x - xc1, x + xc1], &[y - yc1, y + yc1])?;
                let d = symbol_coords(cx, s, &[x - xc1, x + xc1], &[y + yc1, y - yc1])?;
                let h = symbol_coords(cx, s, &[x - xc2, x + xc2], &[y, y])?;
                let v = symbol_coords(cx, s, &[x, x], &[y - yc2, y + yc2])?;
                set_vec_elt(cx, result, 0, u);
                set_vec_elt(cx, result, 1, d);
                set_vec_elt(cx, result, 2, h);
                set_vec_elt(cx, result, 3, v);
            }
        }
        9 => {
            let xc = to_w(std::f64::consts::SQRT_2 * RADIUS * gstr_0);
            let yc = to_h(std::f64::consts::SQRT_2 * RADIUS * gstr_0);
            let mut xx = [x - xc, x, x + xc, x];
            let mut yy = [y, y + yc, y, y - yc];
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                ge_line(cx, x - xc, y, x + xc, y, gc, dd)?;
                ge_line(cx, x, y - yc, x, y + yc, gc, dd)?;
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            } else {
                let h = symbol_coords(cx, s, &[x - xc, x + xc], &[y, y])?;
                let v = symbol_coords(cx, s, &[x, x], &[y - yc, y + yc])?;
                set_vec_elt(cx, result, 0, h);
                set_vec_elt(cx, result, 1, v);
            }
        }
        10 => {
            let xc = to_w(RADIUS * gstr_0);
            let yc = to_h(RADIUS * gstr_0);
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                ge_circle(cx, x, y, xc, gc, dd)?;
                ge_line(cx, x - xc, y, x + xc, y, gc, dd)?;
                ge_line(cx, x, y - yc, x, y + yc, gc, dd)?;
            } else if closed {
                let c = circle_coords(cx, s, x, y, xc)?;
                set_vec_elt(cx, result, 0, c);
            } else {
                let h = symbol_coords(cx, s, &[x - xc, x + xc], &[y, y])?;
                let v = symbol_coords(cx, s, &[x, x], &[y - yc, y + yc])?;
                set_vec_elt(cx, result, 0, h);
                set_vec_elt(cx, result, 1, v);
            }
        }
        11 => {
            let base = RADIUS * gstr_0;
            let r = to_h(TRC0 * base);
            let mut yc = to_h(TRC2 * base);
            let xc = to_w(TRC1 * base);
            yc = 0.5 * (yc + r);
            let mut xx1 = [x, x + xc, x - xc];
            let mut yy1 = [y - r, y + yc, y + yc];
            let mut xx2 = [x, x + xc, x - xc];
            let mut yy2 = [y + r, y - yc, y - yc];
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                ge_polygon(cx, &mut xx1, &mut yy1, gc, dd)?;
                ge_polygon(cx, &mut xx2, &mut yy2, gc, dd)?;
            } else if closed {
                let c1 = symbol_coords(cx, s, &xx1, &yy1)?;
                let c2 = symbol_coords(cx, s, &xx2, &yy2)?;
                set_vec_elt(cx, result, 0, c1);
                set_vec_elt(cx, result, 1, c2);
            }
        }
        12 => {
            let xc = to_w(RADIUS * gstr_0);
            let yc = to_h(RADIUS * gstr_0);
            if draw {
                ge_line(cx, x - xc, y, x + xc, y, gc, dd)?;
                ge_line(cx, x, y - yc, x, y + yc, gc, dd)?;
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_rect(cx, x - xc, y - yc, x + xc, y + yc, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &[x - xc, x - xc, x + xc, x + xc], &[y - yc, y + yc, y + yc, y - yc])?;
                set_vec_elt(cx, result, 0, c);
            } else {
                let h = symbol_coords(cx, s, &[x - xc, x + xc], &[y, y])?;
                let v = symbol_coords(cx, s, &[x, x], &[y - yc, y + yc])?;
                set_vec_elt(cx, result, 0, h);
                set_vec_elt(cx, result, 1, v);
            }
        }
        13 => {
            let rc = RADIUS * size;
            let xc = to_w(RADIUS * gstr_0);
            let yc = to_h(RADIUS * gstr_0);
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                ge_circle(cx, x, y, rc, gc, dd)?;
                ge_line(cx, x - xc, y - yc, x + xc, y + yc, gc, dd)?;
                ge_line(cx, x - xc, y + yc, x + xc, y - yc, gc, dd)?;
            } else if closed {
                let c = circle_coords(cx, s, x, y, rc)?;
                set_vec_elt(cx, result, 0, c);
            } else {
                let u = symbol_coords(cx, s, &[x - xc, x + xc], &[y - yc, y + yc])?;
                let d = symbol_coords(cx, s, &[x - xc, x + xc], &[y + yc, y - yc])?;
                set_vec_elt(cx, result, 0, u);
                set_vec_elt(cx, result, 1, d);
            }
        }
        14 => {
            let xc = to_w(RADIUS * gstr_0);
            let yc = to_h(RADIUS * gstr_0);
            let mut tx = [x, x + xc, x - xc];
            let mut ty = [y + yc, y - yc, y - yc];
            if draw {
                gc.fill = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                ge_polygon(cx, &mut tx, &mut ty, gc, dd)?;
                ge_rect(cx, x - xc, y - yc, x + xc, y + yc, gc, dd)?;
            } else if closed {
                let c1 = symbol_coords(cx, s, &[x - xc, x - xc, x + xc, x + xc], &[y - yc, y + yc, y + yc, y - yc])?;
                let c2 = symbol_coords(cx, s, &tx, &ty)?;
                set_vec_elt(cx, result, 0, c1);
                set_vec_elt(cx, result, 1, c2);
            }
        }
        15 => {
            let xc = to_w(RADIUS * gstr_0);
            let yc = to_h(RADIUS * gstr_0);
            let mut xx = [x - xc, x + xc, x + xc, x - xc];
            let mut yy = [y - yc, y - yc, y + yc, y + yc];
            if draw {
                gc.fill = gc.col;
                gc.col = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        16 => {
            let xc = RADIUS * size;
            if draw {
                gc.fill = gc.col;
                gc.col = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_circle(cx, x, y, xc, gc, dd)?;
            } else if closed {
                let c = circle_coords(cx, s, x, y, xc)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        17 => {
            let base = RADIUS * gstr_0;
            let r = to_h(TRC0 * base);
            let yc = to_h(TRC2 * base);
            let xc = to_w(TRC1 * base);
            let mut xx = [x, x + xc, x - xc];
            let mut yy = [y + r, y - yc, y - yc];
            if draw {
                gc.fill = gc.col;
                gc.col = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        18 => {
            let xc = to_w(RADIUS * gstr_0);
            let yc = to_h(RADIUS * gstr_0);
            let mut xx = [x - xc, x, x + xc, x];
            let mut yy = [y, y + yc, y, y - yc];
            if draw {
                gc.fill = gc.col;
                gc.col = R_TRANWHITE as c_int;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        19 => {
            let xc = RADIUS * size;
            if draw {
                gc.fill = gc.col;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_circle(cx, x, y, xc, gc, dd)?;
            } else if closed {
                let c = circle_coords(cx, s, x, y, xc)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        20 => {
            let xc = SMALL * size;
            if draw {
                gc.fill = gc.col;
                gc.pattern_fill = nil_sexp;
                // SAFETY: live GEDevDesc.
                ge_circle(cx, x, y, xc, gc, dd)?;
            } else if closed {
                let c = circle_coords(cx, s, x, y, xc)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        21 => {
            let xc = RADIUS * size;
            if draw {
                // SAFETY: live GEDevDesc.
                ge_circle(cx, x, y, xc, gc, dd)?;
            } else if closed {
                let c = circle_coords(cx, s, x, y, xc)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        22 => {
            let xc = to_w(RADIUS * SQRC * gstr_0);
            let yc = to_h(RADIUS * SQRC * gstr_0);
            if draw {
                // SAFETY: live GEDevDesc.
                ge_rect(cx, x - xc, y - yc, x + xc, y + yc, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &[x - xc, x - xc, x + xc, x + xc], &[y - yc, y + yc, y + yc, y - yc])?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        23 => {
            let xc = to_w(RADIUS * DMDC * gstr_0);
            let yc = to_h(RADIUS * DMDC * gstr_0);
            let mut xx = [x, x + xc, x, x - xc];
            let mut yy = [y - yc, y, y + yc, y];
            if draw {
                // SAFETY: live GEDevDesc.
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        24 => {
            let base = RADIUS * gstr_0;
            let r = to_h(TRC0 * base);
            let yc = to_h(TRC2 * base);
            let xc = to_w(TRC1 * base);
            let mut xx = [x, x + xc, x - xc];
            let mut yy = [y + r, y - yc, y - yc];
            if draw {
                // SAFETY: live GEDevDesc.
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        25 => {
            let base = RADIUS * gstr_0;
            let r = to_h(TRC0 * base);
            let yc = to_h(TRC2 * base);
            let xc = to_w(TRC1 * base);
            let mut xx = [x, x + xc, x - xc];
            let mut yy = [y - r, y + yc, y + yc];
            if draw {
                // SAFETY: live GEDevDesc.
                ge_polygon(cx, &mut xx, &mut yy, gc, dd)?;
            } else if closed {
                let c = symbol_coords(cx, s, &xx, &yy)?;
                set_vec_elt(cx, result, 0, c);
            }
        }
        _ => {
            cx.warning(&format!("unimplemented pch value '{pch}'"))?;
        }
    }
    Ok(result)
}

// R: grid/src/grid.c:gridPoints
fn grid_points(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    pch: Root<'_>,
    size: Root<'_>,
    draw: bool,
    closed: bool,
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

    let nx = unit_length(cx, s, x)?;
    let npch = r_len(cx, pch);
    let nss_raw = unit_length(cx, s, size)?
        .saturating_mul(r_len(cx, vec_elt(cx, s, currentgp, GP_FONTSIZE)))
        .saturating_mul(r_len(cx, vec_elt(cx, s, currentgp, GP_CEX)))
        .saturating_mul(r_len(cx, vec_elt(cx, s, currentgp, GP_LINEHEIGHT)));
    let nss = nss_raw.min(nx);
    if nx > 0 && (nss == 0 || npch == 0) {
        return Err(cx.error("zero-length pch or size"));
    }

    let saved_fill = if draw {
        let f = duplicate_root(cx, s, vec_elt(cx, s, currentgp, GP_FILL))?;
        let black = mk_string(cx, s, b"black")?;
        set_vec_elt(cx, currentgp, GP_FILL, black);
        Some(f)
    } else {
        None
    };

    let mut xx = vec![0.0f64; nx];
    let mut yy = vec![0.0f64; nx];
    for i in 0..nx {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        if draw {
            let (tx, ty) = transform_locn(cx, s, x, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
            // SAFETY: live GEDevDesc.
            unsafe {
                xx[i] = toDeviceX(tx, GE_INCHES, dd);
                yy[i] = toDeviceY(ty, GE_INCHES, dd);
            }
        } else {
            xx[i] = transform_x_to_inches(cx, s, x, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
            yy[i] = transform_y_to_inches(cx, s, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        }
    }

    let mut ss = vec![0.0f64; nss];
    for i in 0..nss {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let mut sz = transform_width_to_inches(cx, s, size, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?;
        if draw {
            // SAFETY: live GEDevDesc.
            sz = unsafe { toDeviceWidth(sz, GE_INCHES, dd) };
        }
        ss[i] = sz;
    }

    let ptype = match pch.bind(cx).sexptype() {
        STRSXP => 0,
        INTSXP => 1,
        REALSXP => 2,
        _ => 3,
    };
    let mut ps = vec![robigo_heap::NA_INTEGER; npch];
    for i in 0..npch {
        ps[i] = match ptype {
            0 => {
                let bytes_opt = {
                    let ch = pch.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
                    if ch == cx.na_string() || ch.bytes().is_empty() { None } else { Some(ch.bytes().to_vec()) }
                };
                match bytes_opt {
                    None => robigo_heap::NA_INTEGER,
                    Some(b) if b[0] < 128 => b[0] as i32,
                    Some(b) => {
                        if let Ok(st) = std::str::from_utf8(&b)
                            && let Some(c) = st.chars().next()
                        {
                            -(c as i32)
                        } else {
                            return Err(cx.error("invalid multibyte char in pch=\"c\""));
                        }
                    }
                }
            }
            1 => pch.bind(cx).as_vector::<i32>().unwrap().get(i),
            2 => {
                let v = pch.bind(cx).as_vector::<f64>().unwrap().get(i);
                if v.is_finite() { v as i32 } else { robigo_heap::NA_INTEGER }
            }
            _ => robigo_heap::NA_INTEGER,
        };
    }

    let (result, result_names) = if draw {
        // SAFETY: live GEDevDesc.
        ge_mode(cx, 1, dd)?;
        if let Some(f) = saved_fill {
            set_vec_elt(cx, currentgp, GP_FILL, f);
        }
        (s.root(cx, cx.nil()), s.root(cx, cx.nil()))
    } else {
        let mut ncoords = 0usize;
        for i in 0..nx {
            ncoords += symbol_num_coords(ps[i % npch], closed);
        }
        (alloc_list_vec(cx, s, ncoords)?, alloc_int(cx, s, ncoords)?)
    };

    let mut coord_index = 0usize;
    for i in 0..nx {
        if xx[i].is_finite() && yy[i].is_finite() {
            update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
            let mut sym_size = ss[i % nss];
            if sym_size.is_finite() {
                if ptype == 3 {
                    if draw {
                        // SAFETY: live GEDevDesc.
                        ge_mode(cx, 0, dd)?;
                    }
                    return Err(cx.error("invalid plotting symbol"));
                }
                let ipch = ps[i % npch];
                if ipch == 46 {
                    sym_size = gp_cex(cx, s, currentgp, i);
                }
                if draw {
                    let _ = grid_symbol(cx, s, xx[i], yy[i], ipch, sym_size, true, closed, 0, &mut gc, dd)?;
                } else {
                    let nc = symbol_num_coords(ipch, closed);
                    let coords = grid_symbol(cx, s, xx[i], yy[i], ipch, sym_size, false, closed, nc, &mut gc, dd)?;
                    for j in 0..nc {
                        set_int_elt(cx, result_names, coord_index, (i + 1) as i32);
                        let cj = vec_elt(cx, s, coords, j);
                        set_vec_elt(cx, result, coord_index, cj);
                        coord_index += 1;
                    }
                }
            }
        }
    }

    if draw {
        // SAFETY: live GEDevDesc.
        ge_mode(cx, 0, dd)?;
    } else {
        robigo_rtbuiltins::attrib::set::set_attrib(cx, result, b"coordNames", result_names)?;
    }
    Ok(result.bind(cx).sexp())
}

// R: grid/src/grid.c:L_points
#[cold]
pub(crate) fn l_points(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    pch: Root<'_>,
    size: Root<'_>,
) -> RResult<Sexp> {
    grid_points(cx, s, x, y, pch, size, true, false)
}

// R: grid/src/grid.c:L_pointsPoints
#[cold]
pub(crate) fn l_points_points(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    y: Root<'_>,
    pch: Root<'_>,
    size: Root<'_>,
    closed: Root<'_>,
) -> RResult<Sexp> {
    let cl = as_logical_scalar(cx, closed) == 1;
    grid_points(cx, s, x, y, pch, size, false, cl)
}
