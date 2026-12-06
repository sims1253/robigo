//! High- and low-level 2D plotting primitives (`plot.c`).
//!
//! Ported from GNU R 4.6.2 `src/library/graphics/src/plot.c`.

use super::engine::{
    g_arrow, g_box, g_check_state, g_circle, g_clip, g_convert, g_convert_x, g_convert_x_units, g_convert_y,
    g_convert_y_units, g_expression_height, g_expression_width, g_line, g_locator, g_map_win2fig, g_math_text,
    g_mmath_text, g_mode, g_mtext, g_new_plot, g_path, g_polygon, g_polyline, g_raster, g_recording, g_rect,
    g_restore_pars, g_save_pars, g_scale, g_set_clip_user, g_set_state, g_str_height, g_str_width, g_symbol, g_text,
    x_npc_to_usr, y_npc_to_usr,
};
use super::gpar::{GUnit, R_NA_REAL, dpptr, gpptr};
use super::helpers::{
    as_cons, as_integer, as_logical, as_real, car_root, cdr_root, coerce_to_lgl, coerce_to_str, fixup_cex, fixup_col,
    fixup_font, fixup_lty, fixup_lwd, fixup_pch, fixup_vfont, is_na_col, is_nil, label_format, list_len, mk_int_root,
    mk_lgl_root, mk_named_list, mk_pairlist, mk_real_root, mk_real_vec, read_f64_vec, read_i32_vec, read_opt_strings,
    rgb_par3, sexp_type, sym_bytes, warn,
};
use super::par::process_inline_pars;
use crate::graphics::abi::{GEDevDesc, R_TRANWHITE, r_transparent};
use crate::graphics::axis_contour::create_at_vector_vals;
use crate::graphics::devices::current_device_impl;
use crate::graphics::engine::{compute_xspline_points, record_graphic_op_impl};
use crate::graphics::state::graphics_state;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Lgl, RResult, Ref, Root, Sexp};
use std::ffi::{c_char, c_int, c_uint};

const CE_ANY: c_int = 99;
const FLT_EPSILON: f64 = f32::EPSILON as f64;

fn char_ce(_ch: Char<'_>) -> c_int {
    0
}

/// Extract `(x: Vec<f64>, y: Vec<f64>)` from `xy` list/pairlist.
fn extract_xy(cx: &mut Cx, sxy: Root<'_>, subname: &str) -> RResult<(Vec<f64>, Vec<f64>)> {
    cx.scope(|cx, s| {
        let (sx, sy) = if sexp_type(sxy.bind(cx)) == VECSXP && sxy.bind(cx).len().unwrap_or(0) >= 2 {
            let lv = sxy.bind(cx).as_vector::<Ref<'_>>().unwrap();
            (s.root(cx, lv.get(0)), s.root(cx, lv.get(1)))
        } else if let Some(c) = as_cons(sxy.bind(cx))
            && let Some(c2) = as_cons(c.cdr())
        {
            (s.root(cx, c.car()), s.root(cx, c2.car()))
        } else {
            return Err(cx.error("invalid plotting structure"));
        };
        if sexp_type(sx.bind(cx)) != REALSXP || sexp_type(sy.bind(cx)) != REALSXP {
            return Err(cx.error("invalid plotting structure"));
        }
        let xv = sx.bind(cx).as_vector::<f64>().unwrap();
        let yv = sy.bind(cx).as_vector::<f64>().unwrap();
        if xv.len() != yv.len() {
            return Err(cx.error(&format!("'x' and 'y' lengths differ in {subname}()")));
        }
        let x = (0..xv.len()).map(|i| xv.get(i)).collect();
        let y = (0..yv.len()).map(|i| yv.get(i)).collect();
        Ok((x, y))
    })
}

/// Extract 4 numeric vectors `(x0, y0, x1, y1)` and max length `n` (with R's zero-length check).
#[allow(clippy::type_complexity)]
fn extract_xypoints(cx: &mut Cx, args: Root<'_>) -> RResult<(Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>, usize)> {
    cx.scope(|cx, s| {
        let mut a = args;
        let mut vecs = Vec::with_capacity(4);
        let names = ["first", "second", "third", "fourth"];
        let mut n = 0usize;
        let mut kmin = usize::MAX;
        for name in names {
            let v = car_root(cx, s, a);
            if !matches!(sexp_type(v.bind(cx)), INTSXP | REALSXP | LGLSXP) {
                return Err(cx.error(&format!("invalid {name} argument")));
            }
            let r = read_f64_vec(cx, v)?;
            n = n.max(r.len());
            kmin = kmin.min(r.len());
            vecs.push(r);
            a = cdr_root(cx, s, a);
        }
        if n > 0 && kmin == 0 {
            return Err(cx.error("cannot mix zero-length and non-zero-length coordinates"));
        }
        let y1 = vecs.pop().unwrap();
        let x1 = vecs.pop().unwrap();
        let y0 = vecs.pop().unwrap();
        let x0 = vecs.pop().unwrap();
        Ok((x0, y0, x1, y1, n))
    })
}

fn compute_padj_value(padj: f64, side: c_int, las: c_int) -> f64 {
    if !padj.is_finite() {
        match las {
            0 => match side {
                1 | 2 => 0.0,
                3 | 4 => 1.0,
                _ => 0.5,
            },
            1 => match side {
                1 => 0.0,
                3 => 1.0,
                2 | 4 => 0.5,
                _ => 0.5,
            },
            2 => 0.5,
            3 => match side {
                1 | 3 => 0.5,
                2 => 0.0,
                4 => 1.0,
                _ => 0.5,
            },
            _ => 0.5,
        }
    } else {
        padj
    }
}

fn compute_adj_value(adj: f64, side: c_int, las: c_int) -> f64 {
    if !adj.is_finite() {
        match las {
            0 => 0.5,
            1 => match side {
                1 | 3 => 0.5,
                2 => 1.0,
                4 => 0.0,
                _ => 0.5,
            },
            2 => match side {
                1 | 2 => 1.0,
                3 | 4 => 0.0,
                _ => 0.5,
            },
            3 => match side {
                1 => 1.0,
                3 => 0.0,
                2 | 4 => 0.5,
                _ => 0.5,
            },
            _ => 0.5,
        }
    } else {
        adj
    }
}

fn compute_at_from_adj(adj: f64, side: c_int, outer: bool, dd: *mut GEDevDesc, cx: &mut Cx) -> RResult<f64> {
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let gp = unsafe { &*gpptr(cx, dd)? };
    Ok(if side % 2 == 0 {
        if outer { adj } else { y_npc_to_usr(adj, gp) }
    } else if outer {
        adj
    } else {
        x_npc_to_usr(adj, gp)
    })
}

fn compute_at_value(
    at: f64,
    adj: f64,
    side: c_int,
    las: c_int,
    outer: bool,
    dd: *mut GEDevDesc,
    cx: &mut Cx,
) -> RResult<f64> {
    if at.is_finite() {
        return Ok(at);
    }
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let gp = unsafe { &*gpptr(cx, dd)? };
    match las {
        0 => compute_at_from_adj(adj, side, outer, dd, cx),
        1 => match side {
            1 | 3 => compute_at_from_adj(adj, side, outer, dd, cx),
            _ => Ok(if outer { 0.5 } else { y_npc_to_usr(0.5, gp) }),
        },
        2 => match side {
            1 | 3 => Ok(if outer { 0.5 } else { x_npc_to_usr(0.5, gp) }),
            _ => Ok(if outer { 0.5 } else { y_npc_to_usr(0.5, gp) }),
        },
        3 => match side {
            1 | 3 => Ok(if outer { 0.5 } else { x_npc_to_usr(0.5, gp) }),
            _ => compute_at_from_adj(adj, side, outer, dd, cx),
        },
        _ => Ok(at),
    }
}

fn get_axis_limits(mut left: f64, mut right: f64, logflag: bool) -> (f64, f64) {
    if logflag {
        left = left.ln();
        right = right.ln();
    }
    if left > right {
        std::mem::swap(&mut left, &mut right);
    }
    let mut eps = right - left;
    if eps == 0.0 {
        eps = 0.5 * FLT_EPSILON;
    } else if eps.is_infinite() {
        eps = right * FLT_EPSILON - left * FLT_EPSILON;
    } else {
        eps *= FLT_EPSILON;
    }
    let mut low = left - eps;
    let mut high = right + eps;
    if logflag {
        low = low.exp();
        high = high.exp();
    }
    (low, high)
}

fn get_x_limits(cx: &mut Cx, dd: *mut GEDevDesc) -> RResult<[f64; 2]> {
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let xpd = unsafe { (*gpptr(cx, dd)?).xpd };
    match xpd {
        0 => {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &*gpptr(cx, dd)? };
            Ok([gp.usr[0], gp.usr[1]])
        }
        1 => {
            Ok([g_convert_x(cx, 0.0, GUnit::Nfc, GUnit::User, dd)?, g_convert_x(cx, 1.0, GUnit::Nfc, GUnit::User, dd)?])
        }
        _ => {
            Ok([g_convert_x(cx, 0.0, GUnit::Ndc, GUnit::User, dd)?, g_convert_x(cx, 1.0, GUnit::Ndc, GUnit::User, dd)?])
        }
    }
}

fn get_y_limits(cx: &mut Cx, dd: *mut GEDevDesc) -> RResult<[f64; 2]> {
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let xpd = unsafe { (*gpptr(cx, dd)?).xpd };
    match xpd {
        0 => {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &*gpptr(cx, dd)? };
            Ok([gp.usr[2], gp.usr[3]])
        }
        1 => {
            Ok([g_convert_y(cx, 0.0, GUnit::Nfc, GUnit::User, dd)?, g_convert_y(cx, 1.0, GUnit::Nfc, GUnit::User, dd)?])
        }
        _ => {
            Ok([g_convert_y(cx, 0.0, GUnit::Ndc, GUnit::User, dd)?, g_convert_y(cx, 1.0, GUnit::Ndc, GUnit::User, dd)?])
        }
    }
}

// R: plot.c:getInlinePar (`isList` is true for both `LISTSXP` and `NILSXP`).
fn get_inline_par<'s>(cx: &Cx, s: robigo_rtcore::Scope<'s>, list: Root<'_>, name: &[u8]) -> Root<'s> {
    let mut cur = list.bind(cx);
    let mut result = cx.nil();
    while let Some(c) = as_cons(cur) {
        let car = c.car();
        let car_type = sexp_type(car);
        if car_type == LISTSXP {
            let sub = get_inline_par(cx, s, s.root(cx, car), name);
            result = sub.bind(cx);
        } else if car_type != NILSXP && sym_bytes(cx, c.tag()) == Some(name) {
            result = car;
        }
        cur = c.cdr();
    }
    s.root(cx, result)
}

/// `plot.c:GetTextArg(spec, pt, pcol, pcex, pfont)`.
fn get_text_arg<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    spec: Root<'_>,
    col: &mut c_uint,
    cex: &mut f64,
    font: &mut c_int,
    dd: *mut GEDevDesc,
) -> RResult<Root<'s>> {
    let mut txt = s.root(cx, spec.bind(cx));
    if sexp_type(spec.bind(cx)) == VECSXP {
        let nms_ref = robigo_rtbuiltins::attrib::names(spec.bind(cx)).unwrap_or_else(|| cx.nil());
        let nms = s.root(cx, nms_ref);
        let lv = spec.bind(cx).as_vector::<Ref<'_>>().unwrap();
        let n = lv.len();
        if n > 0 {
            txt = s.root(cx, lv.get(0));
        }
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let bg = unsafe { (*dpptr(cx, dd)?).bg };
        for i in 1..n {
            let nm_opt =
                nms.bind(cx).as_vector::<Char<'_>>().and_then(|sv| (i < sv.len()).then(|| sv.get(i).bytes().to_vec()));
            let elt = s.root(cx, spec.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
            if let Some(nm) = nm_opt {
                match nm.as_slice() {
                    b"col" => *col = rgb_par3(cx, elt, 0, bg)?,
                    b"cex" => *cex = as_real(cx, elt.bind(cx)),
                    b"font" => *font = as_integer(cx, elt.bind(cx)),
                    _ => {}
                }
            }
        }
    }
    let typ = sexp_type(txt.bind(cx));
    if matches!(typ, LANGSXP | SYMSXP) {
        txt = s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, txt, EXPRSXP, o))?;
    } else if typ != EXPRSXP {
        txt = coerce_to_str(cx, s, txt)?;
    }
    Ok(txt)
}

// ---- C_plot_new -------------------------------------------------------------

/// `plot.c:C_plot_new(call, op, args, rho)`.
// R: plot.c:C_plot_new
pub fn c_plot_new(cx: &mut Cx, call: Root<'_>, op: Root<'_>, args: Root<'_>, _rho: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    let rec = g_recording(cx, call, dd);
    let dd = g_new_plot(cx, rec)?;
    // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
    unsafe {
        (*dpptr(cx, dd)?).xlog = 0;
        (*gpptr(cx, dd)?).xlog = 0;
        (*dpptr(cx, dd)?).ylog = 0;
        (*gpptr(cx, dd)?).ylog = 0;
    }
    g_scale(cx, 0.0, 1.0, 1, dd)?;
    g_scale(cx, 0.0, 1.0, 2, dd)?;
    g_map_win2fig(cx, dd)?;
    g_set_state(cx, 1, dd)?;
    if g_recording(cx, call, dd) {
        record_graphic_op_impl(cx, op, args, dd)?;
    }
    Ok(cx.nil().sexp())
}

// ---- C_plot_window ----------------------------------------------------------

/// `plot.c:C_plot_window(args)`.
// R: plot.c:C_plot_window
pub fn c_plot_window(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 3 {
            return Err(cx.error("at least 3 arguments required"));
        }
        let xlim = car_root(cx, s, a);
        if !matches!(sexp_type(xlim.bind(cx)), INTSXP | REALSXP | LGLSXP) || xlim.bind(cx).len().unwrap_or(0) != 2 {
            return Err(cx.error("invalid 'xlim' value"));
        }
        a = cdr_root(cx, s, a);

        let ylim = car_root(cx, s, a);
        if !matches!(sexp_type(ylim.bind(cx)), INTSXP | REALSXP | LGLSXP) || ylim.bind(cx).len().unwrap_or(0) != 2 {
            return Err(cx.error("invalid 'ylim' value"));
        }
        a = cdr_root(cx, s, a);

        let logarg = car_root(cx, s, a);
        if sexp_type(logarg.bind(cx)) != STRSXP {
            return Err(cx.error("\"log=\" specification must be character"));
        }
        let dd = current_device_impl(cx)?;
        let mut logscale = false;
        let log_bytes = logarg
            .bind(cx)
            .as_vector::<Char<'_>>()
            .and_then(|sv| (!sv.is_empty()).then(|| sv.get(0).bytes().to_vec()))
            .unwrap_or_default();
        for (idx, &b) in log_bytes.iter().enumerate() {
            match b {
                b'x' => {
                    // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                    unsafe {
                        (*dpptr(cx, dd)?).xlog = 1;
                        (*gpptr(cx, dd)?).xlog = 1;
                    }
                    logscale = true;
                }
                b'y' => {
                    // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                    unsafe {
                        (*dpptr(cx, dd)?).ylog = 1;
                        (*gpptr(cx, dd)?).ylog = 1;
                    }
                    logscale = true;
                }
                _ => {
                    let rest = String::from_utf8_lossy(&log_bytes[idx..]);
                    return Err(cx.error(&format!("invalid \"log={rest}\" specification")));
                }
            }
        }
        a = cdr_root(cx, s, a);

        let asp = if logscale { R_NA_REAL } else { as_real(cx, car_root(cx, s, a).bind(cx)) };
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        let (xmin, xmax) = if let Some(iv) = xlim.bind(cx).as_vector::<i32>() {
            let v0 = iv.get(0);
            let v1 = iv.get(1);
            if v0 == robigo_heap::NA_INTEGER || v1 == robigo_heap::NA_INTEGER {
                return Err(cx.error("NAs not allowed in 'xlim'"));
            }
            (v0 as f64, v1 as f64)
        } else {
            let rv = read_f64_vec(cx, xlim)?;
            if !rv[0].is_finite() || !rv[1].is_finite() {
                return Err(cx.error("need finite 'xlim' values"));
            }
            (rv[0], rv[1])
        };

        let (ymin, ymax) = if let Some(iv) = ylim.bind(cx).as_vector::<i32>() {
            let v0 = iv.get(0);
            let v1 = iv.get(1);
            if v0 == robigo_heap::NA_INTEGER || v1 == robigo_heap::NA_INTEGER {
                return Err(cx.error("NAs not allowed in 'ylim'"));
            }
            (v0 as f64, v1 as f64)
        } else {
            let rv = read_f64_vec(cx, ylim)?;
            if !rv[0].is_finite() || !rv[1].is_finite() {
                return Err(cx.error("need finite 'ylim' values"));
            }
            (rv[0], rv[1])
        };

        let (xlog, ylog) = {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &*dpptr(cx, dd)? };
            (dp.xlog != 0, dp.ylog != 0)
        };
        if (xlog && (xmin < 0.0 || xmax < 0.0)) || (ylog && (ymin < 0.0 || ymax < 0.0)) {
            return Err(cx.error("Logarithmic axis must have positive limits"));
        }

        if asp.is_finite() && asp > 0.0 {
            let pin1 = g_convert_x_units(cx, 1.0, GUnit::Npc, GUnit::Inches, dd)?;
            let pin2 = g_convert_y_units(cx, 1.0, GUnit::Npc, GUnit::Inches, dd)?;
            let xdelta = (xmax - xmin).abs() / asp;
            let ydelta = (ymax - ymin).abs();
            let (mut xadd, mut yadd) = if xdelta == 0.0 && ydelta == 0.0 {
                let d = (if xmin == 0.0 { 1.0 } else { 0.4 }) * asp;
                (d * asp, d)
            } else {
                let xscale = pin1 / xdelta;
                let yscale = pin2 / ydelta;
                let scale = xscale.min(yscale);
                (0.5 * (pin1 / scale - xdelta) * asp, 0.5 * (pin2 / scale - ydelta))
            };
            if xmax < xmin {
                xadd = -xadd;
            }
            if ymax < ymin {
                yadd = -yadd;
            }
            g_scale(cx, xmin - xadd, xmax + xadd, 1, dd)?;
            g_scale(cx, ymin - yadd, ymax + yadd, 2, dd)?;
        } else {
            g_scale(cx, xmin, xmax, 1, dd)?;
            g_scale(cx, ymin, ymax, 2, dd)?;
        }
        g_map_win2fig(cx, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

// ---- C_axis -----------------------------------------------------------------

/// `plot.c:C_axis(args)`.
// R: plot.c:C_axis
pub fn c_axis(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 16 {
            return Err(cx.error("too few arguments"));
        }
        g_check_state(cx, dd)?;

        let side = as_integer(cx, car_root(cx, s, a).bind(cx));
        if !(1..=4).contains(&side) {
            return Err(cx.error(&format!("invalid axis number {side}")));
        }
        let x_axis = side == 1 || side == 3;
        a = cdr_root(cx, s, a);

        let at_arg = car_root(cx, s, a);
        a = cdr_root(cx, s, a);

        let mut dolabels = true;
        let lab_raw = car_root(cx, s, a);
        let mut lab = if sexp_type(lab_raw.bind(cx)) == LGLSXP && lab_raw.bind(cx).len().unwrap_or(0) > 0 {
            let v = as_logical(cx, lab_raw.bind(cx));
            if v == 0 || v == robigo_heap::NA_INTEGER {
                dolabels = false;
            }
            s.root(cx, cx.nil())
        } else if matches!(sexp_type(lab_raw.bind(cx)), LANGSXP | SYMSXP) {
            s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, lab_raw, EXPRSXP, o))?
        } else if sexp_type(lab_raw.bind(cx)) == EXPRSXP {
            lab_raw
        } else {
            coerce_to_str(cx, s, lab_raw)?
        };
        a = cdr_root(cx, s, a);

        let tick_arg = as_logical(cx, car_root(cx, s, a).bind(cx));
        let doticks = tick_arg != 0;
        a = cdr_root(cx, s, a);

        let mut line = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);

        let mut pos = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);

        let outer_arg = as_logical(cx, car_root(cx, s, a).bind(cx));
        let outer = if outer_arg == robigo_heap::NA_INTEGER || outer_arg == 0 { GUnit::Npc } else { GUnit::Nic };
        a = cdr_root(cx, s, a);

        let font = fixup_font(cx, car_root(cx, s, a), robigo_heap::NA_INTEGER)?[0];
        a = cdr_root(cx, s, a);

        let lty = fixup_lty(cx, car_root(cx, s, a), 0)?[0];
        a = cdr_root(cx, s, a);

        let lwd = fixup_lwd(cx, car_root(cx, s, a), 1.0)?[0];
        a = cdr_root(cx, s, a);

        let lwdticks = fixup_lwd(cx, car_root(cx, s, a), 1.0)?[0];
        a = cdr_root(cx, s, a);

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let fg = unsafe { (*gpptr(cx, dd)?).fg };
        let col = fixup_col(cx, car_root(cx, s, a), fg)?[0];
        a = cdr_root(cx, s, a);

        let colticks = fixup_col(cx, car_root(cx, s, a), col)?[0];
        a = cdr_root(cx, s, a);

        let hadj_r = car_root(cx, s, a);
        if hadj_r.bind(cx).len().unwrap_or(0) != 1 {
            return Err(cx.error("'hadj' must be of length one"));
        }
        let hadj = as_real(cx, hadj_r.bind(cx));
        a = cdr_root(cx, s, a);

        let padj_vals = read_f64_vec(cx, car_root(cx, s, a))?;
        if padj_vals.is_empty() {
            return Err(cx.error("zero-length 'padj' specified"));
        }
        a = cdr_root(cx, s, a);

        let gap_r = car_root(cx, s, a);
        if gap_r.bind(cx).len().unwrap_or(0) != 1 {
            return Err(cx.error("'gap.axis' must be of length one"));
        }
        let mut gap = as_real(cx, gap_r.bind(cx));
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        unsafe {
            let dp = &*dpptr(cx, dd)?;
            let gp = &mut *gpptr(cx, dd)?;
            gp.xaxp = dp.xaxp;
            gp.yaxp = dp.yaxp;
        }
        process_inline_pars(cx, a, dd)?;

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let las = unsafe { (*gpptr(cx, dd)?).las };
        let perpendicular = if x_axis { las == 2 || las == 3 } else { las == 1 || las == 2 };
        if gap.is_nan() {
            gap = if perpendicular { 0.25 } else { 1.0 };
        } else if !gap.is_finite() {
            return Err(cx.error("'gap.axis' must be NA or a finite number"));
        }

        let (axp, usr, logflag, nint) = {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &*gpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &*dpptr(cx, dd)? };
            if x_axis {
                (gp.xaxp, [dp.usr[0], dp.usr[1]], dp.xlog != 0, dp.lab[0])
            } else {
                (gp.yaxp, [dp.usr[2], dp.usr[3]], dp.ylog != 0, dp.lab[1])
            }
        };

        let mut lineoff = 0.0;
        if !line.is_finite() {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            line = unsafe { (*gpptr(cx, dd)?).mgp[2] };
            lineoff = line;
        }
        if !pos.is_finite() {
            pos = R_NA_REAL;
        } else {
            lineoff = 0.0;
        }

        let create_at = is_nil(at_arg.bind(cx));
        let at_vals: Vec<f64> = if create_at {
            create_at_vector_vals(cx, &axp, Some(usr), nint, logflag)?
        } else {
            read_f64_vec(cx, at_arg)?
        };
        let at_r = mk_real_root(cx, s, &at_vals)?;

        if dolabels {
            if lab.bind(cx).len().unwrap_or(0) == 0 {
                lab = label_format(cx, s, at_r)?;
            } else {
                if create_at {
                    return Err(cx.error("'labels' is supplied and not 'at'"));
                }
                if sexp_type(lab.bind(cx)) != EXPRSXP {
                    lab = label_format(cx, s, lab)?;
                }
            }
            if at_vals.len() != lab.bind(cx).len().unwrap_or(0) {
                return Err(cx.error(&format!(
                    "'at' and 'labels' lengths differ, {} != {}",
                    at_vals.len(),
                    lab.bind(cx).len().unwrap_or(0)
                )));
            }
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let gp = &mut *gpptr(cx, dd)?;
                gp.font = if font == robigo_heap::NA_INTEGER { gp.fontaxis } else { font };
                gp.cex = gp.cexbase * gp.cexaxis;
            }
        }

        let mut pairs: Vec<(f64, usize)> = at_vals.iter().copied().enumerate().map(|(i, v)| (v, i)).collect();
        pairs.sort_by(|a, b| match (a.0.is_finite(), b.0.is_finite()) {
            (true, true) => a.0.total_cmp(&b.0),
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => std::cmp::Ordering::Equal,
        });
        let n_fin = pairs.iter().take_while(|p| p.0.is_finite()).count();
        if !at_vals.is_empty() && n_fin == 0 {
            return Err(cx.error("no locations are finite"));
        }

        let skip = n_fin == 0
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            || (x_axis && unsafe { (*gpptr(cx, dd)?).xaxt == b'n' as c_char })
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            || (!x_axis && unsafe { (*gpptr(cx, dd)?).yaxt == b'n' as c_char });
        if skip {
            g_restore_pars(cx, dd)?;
            return Ok(cx.nil().sexp());
        }

        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        unsafe {
            let gp = &mut *gpptr(cx, dd)?;
            gp.lty = lty;
            gp.lwd = lwd;
        }

        g_mode(cx, 1, dd)?;
        if x_axis {
            let limits = get_x_limits(cx, dd)?;
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            unsafe { (*gpptr(cx, dd)?).xpd = 2 };
            let (low, high) = get_axis_limits(limits[0], limits[1], logflag);
            let axis_low = g_convert_x(cx, pairs[0].0.max(low).min(high), GUnit::User, GUnit::Nfc, dd)?;
            let axis_high = g_convert_x(cx, pairs[n_fin - 1].0.max(low).min(high), GUnit::User, GUnit::Nfc, dd)?;
            let (tck, tcl, mgp1, colaxis) = {
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let gp = unsafe { &*gpptr(cx, dd)? };
                (gp.tck, gp.tcl, gp.mgp[1], gp.colaxis)
            };
            let (axis_base, tck_offset) = if side == 1 {
                let ab = if pos.is_finite() {
                    g_convert_y(cx, pos, GUnit::User, GUnit::Nfc, dd)?
                } else {
                    g_convert_y(cx, 0.0, outer, GUnit::Nfc, dd)?
                        - g_convert_y_units(cx, line, GUnit::Lines, GUnit::Nfc, dd)?
                };
                let to = if tck.is_finite() {
                    if tck > 0.5 {
                        g_convert_y_units(cx, tck, GUnit::Npc, GUnit::Nfc, dd)?
                    } else {
                        let xu = g_convert_x_units(cx, tck, GUnit::Npc, GUnit::Inches, dd)?;
                        let yu = g_convert_y_units(cx, tck, GUnit::Npc, GUnit::Inches, dd)?;
                        let u = if xu.abs() < yu.abs() { xu } else { yu };
                        g_convert_y_units(cx, u, GUnit::Inches, GUnit::Nfc, dd)?
                    }
                } else {
                    g_convert_y_units(cx, tcl, GUnit::Lines, GUnit::Nfc, dd)?
                };
                (ab, to)
            } else {
                let ab = if pos.is_finite() {
                    g_convert_y(cx, pos, GUnit::User, GUnit::Nfc, dd)?
                } else {
                    g_convert_y(cx, 1.0, outer, GUnit::Nfc, dd)?
                        + g_convert_y_units(cx, line, GUnit::Lines, GUnit::Nfc, dd)?
                };
                let to = if tck.is_finite() {
                    if tck > 0.5 {
                        -g_convert_y_units(cx, tck, GUnit::Npc, GUnit::Nfc, dd)?
                    } else {
                        let xu = g_convert_x_units(cx, tck, GUnit::Npc, GUnit::Inches, dd)?;
                        let yu = g_convert_y_units(cx, tck, GUnit::Npc, GUnit::Inches, dd)?;
                        let u = if xu.abs() < yu.abs() { xu } else { yu };
                        -g_convert_y_units(cx, u, GUnit::Inches, GUnit::Nfc, dd)?
                    }
                } else {
                    -g_convert_y_units(cx, tcl, GUnit::Lines, GUnit::Nfc, dd)?
                };
                (ab, to)
            };

            if doticks {
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                unsafe { (*gpptr(cx, dd)?).col = col };
                if lwd > 0.0 {
                    g_line(cx, axis_low, axis_base, axis_high, axis_base, GUnit::Nfc, dd)?;
                }
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    (*gpptr(cx, dd)?).col = colticks;
                    (*gpptr(cx, dd)?).lwd = lwdticks;
                }
                let axis_tick = axis_base + tck_offset;
                if lwdticks > 0.0 {
                    for &(x, _) in &pairs[..n_fin] {
                        if low <= x && x <= high {
                            let xn = g_convert_x(cx, x, GUnit::User, GUnit::Nfc, dd)?;
                            g_line(cx, xn, axis_base, xn, axis_tick, GUnit::Nfc, dd)?;
                        }
                    }
                }
            }

            if dolabels {
                let mut tlast = -1.0f64;
                gap *= if perpendicular {
                    let h = g_str_height(cx, "m", CE_ANY, GUnit::Device, dd)?;
                    g_convert_x_units(cx, h, GUnit::Device, GUnit::Nfc, dd)?
                } else {
                    g_str_width(cx, "m", CE_ANY, GUnit::Nfc, dd)?
                };
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    let gp = &mut *gpptr(cx, dd)?;
                    gp.col = colaxis;
                    gp.adj = if hadj.is_finite() {
                        hadj
                    } else if perpendicular {
                        if side == 1 { 1.0 } else { 0.0 }
                    } else {
                        0.5
                    };
                }
                let axis_lab_nfc = if side == 1 {
                    -axis_base
                        + g_convert_y_units(cx, mgp1 - lineoff, GUnit::Lines, GUnit::Nfc, dd)?
                        + g_convert_y(cx, 0.0, GUnit::Npc, GUnit::Nfc, dd)?
                } else {
                    axis_base + g_convert_y_units(cx, mgp1 - lineoff, GUnit::Lines, GUnit::Nfc, dd)?
                        - g_convert_y(cx, 1.0, GUnit::Npc, GUnit::Nfc, dd)?
                };
                let axis_lab = g_convert_y_units(cx, axis_lab_nfc, GUnit::Nfc, GUnit::Lines, dd)?;
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let rev = unsafe { (*gpptr(cx, dd)?).usr[0] > (*gpptr(cx, dd)?).usr[1] };
                let indices: Vec<usize> = if rev { (0..n_fin).rev().collect() } else { (0..n_fin).collect() };
                for i in indices {
                    let (x, orig_idx) = pairs[i];
                    if !x.is_finite() {
                        continue;
                    }
                    let padjval = compute_padj_value(padj_vals[i % padj_vals.len()], side, las);
                    if low < x && x < high {
                        if sexp_type(lab.bind(cx)) == EXPRSXP {
                            cx.scope(|cx, es| {
                                let expr = es.root(cx, lab.bind(cx).as_vector::<Ref<'_>>().unwrap().get(orig_idx));
                                g_mmath_text(cx, expr, side, axis_lab, false, x, las, padjval, dd)
                            })?;
                        } else if let Some(sv) = lab.bind(cx).as_vector::<Char<'_>>() {
                            let ch = sv.get(orig_idx);
                            if ch != cx.na_string() {
                                let ss = String::from_utf8_lossy(ch.bytes()).into_owned();
                                let enc = char_ce(ch);
                                let temp = g_convert_x(cx, x, GUnit::User, GUnit::Nfc, dd)?;
                                let labw = if perpendicular {
                                    let h = g_str_height(cx, &ss, enc, GUnit::Device, dd)?;
                                    g_convert_x_units(cx, h, GUnit::Device, GUnit::Nfc, dd)?
                                } else {
                                    g_str_width(cx, &ss, enc, GUnit::Nfc, dd)?
                                };
                                let tnew = temp - 0.5 * labw;
                                if tnew - tlast >= gap {
                                    g_mtext(cx, &ss, enc, side, axis_lab, false, x, las, padjval, dd)?;
                                    tlast = temp + 0.5 * labw;
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // y-axis (side == 2 or side == 4)
            let limits = get_y_limits(cx, dd)?;
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            unsafe { (*gpptr(cx, dd)?).xpd = 2 };
            let (low, high) = get_axis_limits(limits[0], limits[1], logflag);
            let axis_low = g_convert_y(cx, pairs[0].0.max(low).min(high), GUnit::User, GUnit::Nfc, dd)?;
            let axis_high = g_convert_y(cx, pairs[n_fin - 1].0.max(low).min(high), GUnit::User, GUnit::Nfc, dd)?;
            let (tck, tcl, mgp1, colaxis) = {
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let gp = unsafe { &*gpptr(cx, dd)? };
                (gp.tck, gp.tcl, gp.mgp[1], gp.colaxis)
            };
            let (axis_base, tck_offset) = if side == 2 {
                let ab = if pos.is_finite() {
                    g_convert_x(cx, pos, GUnit::User, GUnit::Nfc, dd)?
                } else {
                    g_convert_x(cx, 0.0, outer, GUnit::Nfc, dd)?
                        - g_convert_x_units(cx, line, GUnit::Lines, GUnit::Nfc, dd)?
                };
                let to = if tck.is_finite() {
                    if tck > 0.5 {
                        g_convert_x_units(cx, tck, GUnit::Npc, GUnit::Nfc, dd)?
                    } else {
                        let xu = g_convert_x_units(cx, tck, GUnit::Npc, GUnit::Inches, dd)?;
                        let yu = g_convert_y_units(cx, tck, GUnit::Npc, GUnit::Inches, dd)?;
                        let u = if xu.abs() < yu.abs() { xu } else { yu };
                        g_convert_x_units(cx, u, GUnit::Inches, GUnit::Nfc, dd)?
                    }
                } else {
                    g_convert_x_units(cx, tcl, GUnit::Lines, GUnit::Nfc, dd)?
                };
                (ab, to)
            } else {
                let ab = if pos.is_finite() {
                    g_convert_x(cx, pos, GUnit::User, GUnit::Nfc, dd)?
                } else {
                    g_convert_x(cx, 1.0, outer, GUnit::Nfc, dd)?
                        + g_convert_x_units(cx, line, GUnit::Lines, GUnit::Nfc, dd)?
                };
                let to = if tck.is_finite() {
                    if tck > 0.5 {
                        -g_convert_x_units(cx, tck, GUnit::Npc, GUnit::Nfc, dd)?
                    } else {
                        let xu = g_convert_x_units(cx, tck, GUnit::Npc, GUnit::Inches, dd)?;
                        let yu = g_convert_y_units(cx, tck, GUnit::Npc, GUnit::Inches, dd)?;
                        let u = if xu.abs() < yu.abs() { xu } else { yu };
                        -g_convert_x_units(cx, u, GUnit::Inches, GUnit::Nfc, dd)?
                    }
                } else {
                    -g_convert_x_units(cx, tcl, GUnit::Lines, GUnit::Nfc, dd)?
                };
                (ab, to)
            };

            if doticks {
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                unsafe { (*gpptr(cx, dd)?).col = col };
                if lwd > 0.0 {
                    g_line(cx, axis_base, axis_low, axis_base, axis_high, GUnit::Nfc, dd)?;
                }
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    (*gpptr(cx, dd)?).col = colticks;
                    (*gpptr(cx, dd)?).lwd = lwdticks;
                }
                let axis_tick = axis_base + tck_offset;
                if lwdticks > 0.0 {
                    for &(y, _) in &pairs[..n_fin] {
                        if low <= y && y <= high {
                            let yn = g_convert_y(cx, y, GUnit::User, GUnit::Nfc, dd)?;
                            g_line(cx, axis_base, yn, axis_tick, yn, GUnit::Nfc, dd)?;
                        }
                    }
                }
            }

            if dolabels {
                let mut tlast = -1.0f64;
                gap *= if perpendicular {
                    g_str_height(cx, "m", CE_ANY, GUnit::Nfc, dd)?
                } else {
                    let w = g_str_width(cx, "m", CE_ANY, GUnit::Device, dd)?;
                    g_convert_y_units(cx, w, GUnit::Device, GUnit::Nfc, dd)?
                };
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    let gp = &mut *gpptr(cx, dd)?;
                    gp.col = colaxis;
                    gp.adj = if hadj.is_finite() {
                        hadj
                    } else if perpendicular {
                        if side == 2 { 1.0 } else { 0.0 }
                    } else {
                        0.5
                    };
                }
                let axis_lab_nfc = if side == 2 {
                    -axis_base
                        + g_convert_x_units(cx, mgp1 - lineoff, GUnit::Lines, GUnit::Nfc, dd)?
                        + g_convert_x(cx, 0.0, GUnit::Npc, GUnit::Nfc, dd)?
                } else {
                    axis_base + g_convert_x_units(cx, mgp1 - lineoff, GUnit::Lines, GUnit::Nfc, dd)?
                        - g_convert_x(cx, 1.0, GUnit::Npc, GUnit::Nfc, dd)?
                };
                let axis_lab = g_convert_x_units(cx, axis_lab_nfc, GUnit::Nfc, GUnit::Lines, dd)?;
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let rev = unsafe { (*gpptr(cx, dd)?).usr[2] > (*gpptr(cx, dd)?).usr[3] };
                let indices: Vec<usize> = if rev { (0..n_fin).rev().collect() } else { (0..n_fin).collect() };
                for i in indices {
                    let (y, orig_idx) = pairs[i];
                    if !y.is_finite() {
                        continue;
                    }
                    let padjval = compute_padj_value(padj_vals[i % padj_vals.len()], side, las);
                    if low < y && y < high {
                        if sexp_type(lab.bind(cx)) == EXPRSXP {
                            cx.scope(|cx, es| {
                                let expr = es.root(cx, lab.bind(cx).as_vector::<Ref<'_>>().unwrap().get(orig_idx));
                                g_mmath_text(cx, expr, side, axis_lab, false, y, las, padjval, dd)
                            })?;
                        } else if let Some(sv) = lab.bind(cx).as_vector::<Char<'_>>() {
                            let ch = sv.get(orig_idx);
                            if ch != cx.na_string() {
                                let ss = String::from_utf8_lossy(ch.bytes()).into_owned();
                                let enc = char_ce(ch);
                                let temp = g_convert_y(cx, y, GUnit::User, GUnit::Nfc, dd)?;
                                let labw = if perpendicular {
                                    g_str_height(cx, &ss, enc, GUnit::Nfc, dd)?
                                } else {
                                    let w = g_str_width(cx, &ss, enc, GUnit::Device, dd)?;
                                    g_convert_y_units(cx, w, GUnit::Device, GUnit::Nfc, dd)?
                                };
                                let tnew = temp - 0.5 * labw;
                                if tnew - tlast >= gap {
                                    g_mtext(cx, &ss, enc, side, axis_lab, false, y, las, padjval, dd)?;
                                    tlast = temp + 0.5 * labw;
                                }
                            }
                        }
                    }
                }
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(at_r.bind(cx).sexp())
    })
}

// ---- C_plotXY ---------------------------------------------------------------

/// `plot.c:C_plotXY(args)`.
// R: plot.c:C_plotXY
pub fn c_plot_xy(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 7 {
            return Err(cx.error("too few arguments"));
        }
        let (x, y) = extract_xy(cx, car_root(cx, s, a), "plot.xy")?;
        let n = x.len();
        a = cdr_root(cx, s, a);

        let typ_b = car_root(cx, s, a)
            .bind(cx)
            .as_vector::<Char<'_>>()
            .and_then(|sv| (!sv.is_empty()).then(|| sv.get(0).bytes().first().copied().unwrap_or(0)))
            .unwrap_or(0);
        a = cdr_root(cx, s, a);

        let (gp_pch, gp_lty, gp_lwd) = {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &*gpptr(cx, dd)? };
            (gp.pch, gp.lty, gp.lwd)
        };
        let pch = fixup_pch(cx, car_root(cx, s, a), gp_pch)?;
        a = cdr_root(cx, s, a);
        let lty = fixup_lty(cx, car_root(cx, s, a), gp_lty)?;
        a = cdr_root(cx, s, a);
        let col = fixup_col(cx, car_root(cx, s, a), 0)?;
        a = cdr_root(cx, s, a);
        let bg = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        a = cdr_root(cx, s, a);
        let cex = fixup_cex(cx, car_root(cx, s, a), 1.0)?;
        a = cdr_root(cx, s, a);
        let lwd = fixup_lwd(cx, car_root(cx, s, a), gp_lwd)?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        if !lty.is_empty() && lty[0] != robigo_heap::NA_INTEGER {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            unsafe { (*gpptr(cx, dd)?).lty = lty[0] };
        }
        if !lwd.is_empty() && lwd[0].is_finite() {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            unsafe { (*gpptr(cx, dd)?).lwd = lwd[0] };
        }

        g_mode(cx, 1, dd)?;

        match typ_b {
            b'l' | b'o' => {
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                unsafe { (*gpptr(cx, dd)?).col = col[0] };
                let mut xold = R_NA_REAL;
                let mut yold = R_NA_REAL;
                let mut start = 0usize;
                for i in 0..n {
                    let mut xx = x[i];
                    let mut yy = y[i];
                    g_convert(cx, &mut xx, &mut yy, GUnit::User, GUnit::Device, dd)?;
                    let cur_ok = xx.is_finite() && yy.is_finite();
                    let old_ok = xold.is_finite() && yold.is_finite();
                    if cur_ok && !old_ok {
                        start = i;
                    } else if old_ok && !cur_ok {
                        if i - start > 1 {
                            g_polyline(cx, &x[start..i], &y[start..i], GUnit::User, dd)?;
                        }
                    } else if old_ok && i == n - 1 {
                        g_polyline(cx, &x[start..n], &y[start..n], GUnit::User, dd)?;
                    }
                    xold = xx;
                    yold = yy;
                }
            }
            b'b' | b'c' => {
                let d = g_convert_y_units(cx, 0.5, GUnit::Chars, GUnit::Inches, dd)?;
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                unsafe { (*gpptr(cx, dd)?).col = col[0] };
                let mut xold = R_NA_REAL;
                let mut yold = R_NA_REAL;
                for i in 0..n {
                    let mut xx = x[i];
                    let mut yy = y[i];
                    g_convert(cx, &mut xx, &mut yy, GUnit::User, GUnit::Inches, dd)?;
                    if xold.is_finite() && yold.is_finite() && xx.is_finite() && yy.is_finite() {
                        let dist = (xx - xold).hypot(yy - yold);
                        if d < 0.5 * dist {
                            let f = d / dist;
                            g_line(
                                cx,
                                xold + f * (xx - xold),
                                yold + f * (yy - yold),
                                xx + f * (xold - xx),
                                yy + f * (yold - yy),
                                GUnit::Inches,
                                dd,
                            )?;
                        }
                    }
                    xold = xx;
                    yold = yy;
                }
            }
            b's' | b'S' => {
                let mut xtemp = Vec::with_capacity(2 * n);
                let mut ytemp = Vec::with_capacity(2 * n);
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                unsafe { (*gpptr(cx, dd)?).col = col[0] };
                let mut xold = R_NA_REAL;
                let mut yold = R_NA_REAL;
                for i in 0..n {
                    let mut xx = x[i];
                    let mut yy = y[i];
                    g_convert(cx, &mut xx, &mut yy, GUnit::User, GUnit::Device, dd)?;
                    let cur_ok = xx.is_finite() && yy.is_finite();
                    let old_ok = xold.is_finite() && yold.is_finite();
                    if cur_ok && old_ok {
                        if xtemp.is_empty() {
                            xtemp.push(xold);
                            ytemp.push(yold);
                        }
                        if typ_b == b's' {
                            xtemp.push(xx);
                            ytemp.push(yold);
                        } else {
                            xtemp.push(xold);
                            ytemp.push(yy);
                        }
                        xtemp.push(xx);
                        ytemp.push(yy);
                    } else if old_ok && !cur_ok && !xtemp.is_empty() {
                        g_polyline(cx, &xtemp, &ytemp, GUnit::Device, dd)?;
                        xtemp.clear();
                        ytemp.clear();
                    }
                    xold = xx;
                    yold = yy;
                }
                if !xtemp.is_empty() {
                    g_polyline(cx, &xtemp, &ytemp, GUnit::Device, dd)?;
                }
            }
            b'h' => {
                let ybase = {
                    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                    let gp = unsafe { &*gpptr(cx, dd)? };
                    if gp.ylog != 0 { gp.usr[2] } else { 0.0 }
                };
                let yold = g_convert_y(cx, ybase, GUnit::User, GUnit::Device, dd)?;
                for i in 0..n {
                    let mut xx = x[i];
                    let mut yy = y[i];
                    g_convert(cx, &mut xx, &mut yy, GUnit::User, GUnit::Device, dd)?;
                    let thiscol = col[i % col.len()];
                    if xx.is_finite() && yy.is_finite() && !r_transparent(thiscol as c_int) {
                        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                        unsafe { (*gpptr(cx, dd)?).col = thiscol };
                        g_line(cx, xx, yold, xx, yy, GUnit::Device, dd)?;
                    }
                }
            }
            b'p' | b'n' => {}
            _ => {
                g_mode(cx, 0, dd)?;
                g_restore_pars(cx, dd)?;
                return Err(cx.error(&format!("invalid plot type '{}'", typ_b as char)));
            }
        }

        if matches!(typ_b, b'p' | b'b' | b'o') {
            for i in 0..n {
                let mut xx = x[i];
                let mut yy = y[i];
                g_convert(cx, &mut xx, &mut yy, GUnit::User, GUnit::Device, dd)?;
                if xx.is_finite() && yy.is_finite() {
                    let thiscex = cex[i % cex.len()];
                    let thispch = pch[i % pch.len()];
                    if thiscex.is_finite() && thispch != robigo_heap::NA_INTEGER {
                        let thiscol = col[i % col.len()];
                        let thisbg = bg[i % bg.len()];
                        if !(r_transparent(thiscol as c_int) && r_transparent(thisbg as c_int)) {
                            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                            unsafe {
                                let gp = &mut *gpptr(cx, dd)?;
                                gp.cex = thiscex * gp.cexbase;
                                gp.col = thiscol;
                                if lwd.len() > 1 {
                                    let tw = lwd[i % lwd.len()];
                                    if tw.is_finite() {
                                        gp.lwd = tw;
                                    }
                                }
                                gp.bg = thisbg;
                            }
                            g_symbol(cx, xx, yy, GUnit::Device, thispch, dd)?;
                        }
                    }
                }
            }
        }

        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

// ---- C_segments, C_rect, C_path, C_raster, C_arrows, C_polygon --------------

pub fn c_segments(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 4 {
            return Err(cx.error("too few arguments"));
        }
        g_check_state(cx, dd)?;
        let (x0, y0, x1, y1, n) = extract_xypoints(cx, a)?;
        if n == 0 {
            return Ok(cx.nil().sexp());
        }
        for _ in 0..4 {
            a = cdr_root(cx, s, a);
        }
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let (gp_lty, gp_lwd) = unsafe { ((*gpptr(cx, dd)?).lty, (*gpptr(cx, dd)?).lwd) };
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        a = cdr_root(cx, s, a);
        let lty = fixup_lty(cx, car_root(cx, s, a), gp_lty)?;
        a = cdr_root(cx, s, a);
        let lwd = fixup_lwd(cx, car_root(cx, s, a), gp_lwd)?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        g_mode(cx, 1, dd)?;
        for i in 0..n {
            let mut xx0 = x0[i % x0.len()];
            let mut yy0 = y0[i % y0.len()];
            let mut xx1 = x1[i % x1.len()];
            let mut yy1 = y1[i % y1.len()];
            g_convert(cx, &mut xx0, &mut yy0, GUnit::User, GUnit::Device, dd)?;
            g_convert(cx, &mut xx1, &mut yy1, GUnit::User, GUnit::Device, dd)?;
            if xx0.is_finite() && yy0.is_finite() && xx1.is_finite() && yy1.is_finite() {
                let thiscol = col[i % col.len()];
                if !r_transparent(thiscol as c_int) {
                    // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                    unsafe {
                        let gp = &mut *gpptr(cx, dd)?;
                        gp.col = thiscol;
                        gp.lty = lty[i % lty.len()];
                        gp.lwd = lwd[i % lwd.len()];
                    }
                    g_line(cx, xx0, yy0, xx1, yy1, GUnit::Device, dd)?;
                }
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_rect(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 4 {
            return Err(cx.error("too few arguments"));
        }
        g_check_state(cx, dd)?;
        let (xl, yb, xr, yt, n) = extract_xypoints(cx, a)?;
        if n == 0 {
            return Ok(cx.nil().sexp());
        }
        for _ in 0..4 {
            a = cdr_root(cx, s, a);
        }
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let (gp_fg, gp_lty, gp_lwd) = unsafe { ((*gpptr(cx, dd)?).fg, (*gpptr(cx, dd)?).lty, (*gpptr(cx, dd)?).lwd) };
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        a = cdr_root(cx, s, a);
        let border = fixup_col(cx, car_root(cx, s, a), gp_fg)?;
        a = cdr_root(cx, s, a);
        let lty = fixup_lty(cx, car_root(cx, s, a), gp_lty)?;
        a = cdr_root(cx, s, a);
        let lwd = fixup_lwd(cx, car_root(cx, s, a), gp_lwd)?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        g_mode(cx, 1, dd)?;
        for i in 0..n {
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let dp = &*dpptr(cx, dd)?;
                let gp = &mut *gpptr(cx, dd)?;
                gp.lty = if !lty.is_empty() && lty[i % lty.len()] != robigo_heap::NA_INTEGER {
                    lty[i % lty.len()]
                } else {
                    dp.lty
                };
                gp.lwd = if !lwd.is_empty() && lwd[i % lwd.len()].is_finite() { lwd[i % lwd.len()] } else { dp.lwd };
            }
            let mut x0 = xl[i % xl.len()];
            let mut y0 = yb[i % yb.len()];
            let mut x1 = xr[i % xr.len()];
            let mut y1 = yt[i % yt.len()];
            g_convert(cx, &mut x0, &mut y0, GUnit::User, GUnit::Device, dd)?;
            g_convert(cx, &mut x1, &mut y1, GUnit::User, GUnit::Device, dd)?;
            if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                g_rect(cx, x0, y0, x1, y1, GUnit::Device, col[i % col.len()], border[i % border.len()], dd)?;
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_path(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 2 {
            return Err(cx.error("too few arguments"));
        }
        let mut xx = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let mut yy = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let mut nper = read_i32_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let rule = as_integer(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let (gp_fg, gp_lty) = unsafe { ((*gpptr(cx, dd)?).fg, (*gpptr(cx, dd)?).lty) };
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        a = cdr_root(cx, s, a);
        let border = fixup_col(cx, car_root(cx, s, a), gp_fg)?;
        a = cdr_root(cx, s, a);
        let lty = fixup_lty(cx, car_root(cx, s, a), gp_lty)?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        g_mode(cx, 1, dd)?;
        for i in 0..xx.len().min(yy.len()) {
            g_convert(cx, &mut xx[i], &mut yy[i], GUnit::User, GUnit::Device, dd)?;
            if !(xx[i].is_finite() && yy[i].is_finite()) {
                g_mode(cx, 0, dd)?;
                g_restore_pars(cx, dd)?;
                return Err(cx.error("invalid 'x' or 'y' (in 'GPath')"));
            }
        }
        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        unsafe {
            let dp_lty = (*dpptr(cx, dd)?).lty;
            (*gpptr(cx, dd)?).lty = if lty[0] == robigo_heap::NA_INTEGER { dp_lty } else { lty[0] };
        }
        g_path(cx, &mut xx, &mut yy, &mut nper, rule == 1, col[0], border[0], dd)?;
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_raster(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 7 {
            return Err(cx.error("too few arguments"));
        }
        g_check_state(cx, dd)?;
        let raster = car_root(cx, s, a);
        a = cdr_root(cx, s, a);
        let rn = raster.bind(cx).len().unwrap_or(0);
        if rn == 0 {
            return Err(cx.error("Empty raster"));
        }
        let dims: Vec<i32> = robigo_rtbuiltins::attrib::dims(raster.bind(cx)).map(|d| d.to_vec()).unwrap_or_default();
        if dims.len() < 2 {
            return Err(cx.error("invalid raster dim"));
        }
        let mut image: Vec<c_uint> = if sexp_type(raster.bind(cx)) == INTSXP
            && robigo_rtbuiltins::attrib::inherits(raster.bind(cx), b"nativeRaster")
        {
            let iv = raster.bind(cx).as_vector::<i32>().unwrap();
            (0..rn).map(|i| iv.get(i) as c_uint).collect()
        } else {
            let mut v = Vec::with_capacity(rn);
            for i in 0..rn {
                v.push(rgb_par3(cx, raster, i as c_int, R_TRANWHITE)?);
            }
            v
        };

        let (xl, yb, xr, yt, n) = extract_xypoints(cx, a)?;
        if n == 0 {
            return Ok(cx.nil().sexp());
        }
        for _ in 0..4 {
            a = cdr_root(cx, s, a);
        }
        let angles = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let interps = {
            let r = coerce_to_lgl(cx, s, car_root(cx, s, a))?;
            let lv = r.bind(cx).as_vector::<Lgl>().unwrap();
            (0..lv.len()).map(|i| lv.get(i).0 != 0).collect::<Vec<bool>>()
        };
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        g_mode(cx, 1, dd)?;
        for i in 0..n {
            let mut x0 = xl[i % xl.len()];
            let mut y0 = yb[i % yb.len()];
            let mut x1 = xr[i % xr.len()];
            let mut y1 = yt[i % yt.len()];
            g_convert(cx, &mut x0, &mut y0, GUnit::User, GUnit::Device, dd)?;
            g_convert(cx, &mut x1, &mut y1, GUnit::User, GUnit::Device, dd)?;
            if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                g_raster(
                    cx,
                    &mut image,
                    dims[1],
                    dims[0],
                    x0,
                    y0,
                    x1 - x0,
                    y1 - y0,
                    angles[i % angles.len()],
                    interps[i % interps.len()],
                    dd,
                )?;
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_arrows(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 4 {
            return Err(cx.error("too few arguments"));
        }
        g_check_state(cx, dd)?;
        let (x0, y0, x1, y1, n) = extract_xypoints(cx, a)?;
        if n == 0 {
            return Ok(cx.nil().sexp());
        }
        for _ in 0..4 {
            a = cdr_root(cx, s, a);
        }
        let hlength = as_real(cx, car_root(cx, s, a).bind(cx));
        if !hlength.is_finite() || hlength < 0.0 {
            return Err(cx.error("invalid arrow head length"));
        }
        a = cdr_root(cx, s, a);

        let angle = as_real(cx, car_root(cx, s, a).bind(cx));
        if !angle.is_finite() {
            return Err(cx.error("invalid arrow head angle"));
        }
        a = cdr_root(cx, s, a);

        let code = as_integer(cx, car_root(cx, s, a).bind(cx));
        if code == robigo_heap::NA_INTEGER || !(0..=3).contains(&code) {
            return Err(cx.error("invalid arrow head specification"));
        }
        a = cdr_root(cx, s, a);

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let (gp_lty, gp_lwd) = unsafe { ((*gpptr(cx, dd)?).lty, (*gpptr(cx, dd)?).lwd) };
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        a = cdr_root(cx, s, a);
        let lty = fixup_lty(cx, car_root(cx, s, a), gp_lty)?;
        a = cdr_root(cx, s, a);
        let lwd = fixup_lwd(cx, car_root(cx, s, a), gp_lwd)?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        g_mode(cx, 1, dd)?;
        for i in 0..n {
            let mut xx0 = x0[i % x0.len()];
            let mut yy0 = y0[i % y0.len()];
            let mut xx1 = x1[i % x1.len()];
            let mut yy1 = y1[i % y1.len()];
            g_convert(cx, &mut xx0, &mut yy0, GUnit::User, GUnit::Device, dd)?;
            g_convert(cx, &mut xx1, &mut yy1, GUnit::User, GUnit::Device, dd)?;
            let thiscol = col[i % col.len()];
            if xx0.is_finite()
                && yy0.is_finite()
                && xx1.is_finite()
                && yy1.is_finite()
                && !r_transparent(thiscol as c_int)
            {
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    let gp = &mut *gpptr(cx, dd)?;
                    gp.col = thiscol;
                    gp.lty = lty[i % lty.len()];
                    gp.lwd = lwd[i % lwd.len()];
                }
                g_arrow(cx, xx0, yy0, xx1, yy1, GUnit::Device, hlength, angle, code, dd)?;
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_polygon(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 2 {
            return Err(cx.error("too few arguments"));
        }
        let x = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let y = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let nx = x.len().min(y.len());

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let (gp_fg, gp_lty) = unsafe { ((*gpptr(cx, dd)?).fg, (*gpptr(cx, dd)?).lty) };
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        a = cdr_root(cx, s, a);
        let border = fixup_col(cx, car_root(cx, s, a), gp_fg)?;
        a = cdr_root(cx, s, a);
        let lty = fixup_lty(cx, car_root(cx, s, a), gp_lty)?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        g_mode(cx, 1, dd)?;
        let mut xold = R_NA_REAL;
        let mut yold = R_NA_REAL;
        let mut start = 0usize;
        let mut num = 0usize;
        for i in 0..nx {
            let mut xx = x[i];
            let mut yy = y[i];
            g_convert(cx, &mut xx, &mut yy, GUnit::User, GUnit::Device, dd)?;
            let cur_ok = xx.is_finite() && yy.is_finite();
            let old_ok = xold.is_finite() && yold.is_finite();
            if cur_ok && !old_ok {
                start = i;
            } else if old_ok && !cur_ok {
                if i - start > 1 {
                    let l = lty[num % lty.len()];
                    // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                    unsafe {
                        let dp_lty = (*dpptr(cx, dd)?).lty;
                        (*gpptr(cx, dd)?).lty = if l == robigo_heap::NA_INTEGER { dp_lty } else { l };
                    }
                    g_polygon(
                        cx,
                        &x[start..i],
                        &y[start..i],
                        GUnit::User,
                        col[num % col.len()],
                        border[num % border.len()],
                        dd,
                    )?;
                    num += 1;
                }
            } else if old_ok && i == nx - 1 {
                let l = lty[num % lty.len()];
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    let dp_lty = (*dpptr(cx, dd)?).lty;
                    (*gpptr(cx, dd)?).lty = if l == robigo_heap::NA_INTEGER { dp_lty } else { l };
                }
                g_polygon(
                    cx,
                    &x[start..nx],
                    &y[start..nx],
                    GUnit::User,
                    col[num % col.len()],
                    border[num % border.len()],
                    dd,
                )?;
                num += 1;
            }
            xold = xx;
            yold = yy;
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

// ---- C_text, C_mtext, C_title, C_abline, C_box ------------------------------

pub fn c_text(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 3 {
            return Err(cx.error("too few arguments"));
        }
        let (x, y) = extract_xy(cx, car_root(cx, s, a), "text")?;
        let n = x.len();
        a = cdr_root(cx, s, a);

        let txt_raw = car_root(cx, s, a);
        // R: plot.c uses `isSymbol(x) || isLanguage(x)`, and `isLanguage(R_NilValue)`
        // is true (`NILSXP -> expression(NULL)`).
        let txt = if matches!(sexp_type(txt_raw.bind(cx)), SYMSXP | LANGSXP | NILSXP) {
            s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, txt_raw, EXPRSXP, o))?
        } else if sexp_type(txt_raw.bind(cx)) == EXPRSXP {
            txt_raw
        } else {
            coerce_to_str(cx, s, txt_raw)?
        };
        let ntxt = txt.bind(cx).len().unwrap_or(0);
        if ntxt == 0 {
            return Err(cx.error("zero-length 'labels' specified"));
        }
        a = cdr_root(cx, s, a);

        let adj_r = car_root(cx, s, a);
        let (mut adjx, mut adjy) = if is_nil(adj_r.bind(cx))
            || (matches!(sexp_type(adj_r.bind(cx)), INTSXP | REALSXP | LGLSXP)
                && adj_r.bind(cx).len().unwrap_or(0) == 0)
        {
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            (unsafe { (*gpptr(cx, dd)?).adj }, R_NA_REAL)
        } else if matches!(sexp_type(adj_r.bind(cx)), REALSXP | INTSXP) {
            let av = read_f64_vec(cx, adj_r)?;
            if av.len() == 1 { (av[0], R_NA_REAL) } else { (av[0], av[1]) }
        } else {
            return Err(cx.error("invalid 'adj' value"));
        };
        a = cdr_root(cx, s, a);

        let pos = read_i32_vec(cx, car_root(cx, s, a))?;
        for &p in &pos {
            if !(1..=4).contains(&p) {
                return Err(cx.error("invalid 'pos' value"));
            }
        }
        a = cdr_root(cx, s, a);

        let off_raw = as_real(cx, car_root(cx, s, a).bind(cx));
        let offset = g_convert_x_units(cx, off_raw, GUnit::Chars, GUnit::Inches, dd)?;
        a = cdr_root(cx, s, a);

        let vfont = fixup_vfont(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);

        let cex = fixup_cex(cx, car_root(cx, s, a), 1.0)?;
        a = cdr_root(cx, s, a);

        let rawcol = car_root(cx, s, a);
        let col = fixup_col(cx, rawcol, R_TRANWHITE)?;
        a = cdr_root(cx, s, a);

        let font = fixup_font(cx, car_root(cx, s, a), robigo_heap::NA_INTEGER)?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        let mut vector_fonts = false;
        if let Some((tf, _)) = vfont
            && sexp_type(txt.bind(cx)) != EXPRSXP
        {
            let mut fam = [0 as c_char; 201];
            for (i, &b) in b"Hershey ".iter().enumerate() {
                fam[i] = b as c_char;
            }
            fam[7] = tf as c_char;
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            unsafe { (*gpptr(cx, dd)?).family = fam };
            vector_fonts = true;
        }

        g_mode(cx, 1, dd)?;
        if n == 0 && ntxt > 0 {
            g_mode(cx, 0, dd)?;
            g_restore_pars(cx, dd)?;
            return Err(cx.error("no coordinates were supplied"));
        }
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let y_char_off = unsafe { (*(*dd).dev).y_char_offset };
        for i in 0..n.max(ntxt) {
            let mut xx = x[i % n];
            let mut yy = y[i % n];
            g_convert(cx, &mut xx, &mut yy, GUnit::User, GUnit::Inches, dd)?;
            if xx.is_finite() && yy.is_finite() {
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    let dp = &*dpptr(cx, dd)?;
                    let gp = &mut *gpptr(cx, dd)?;
                    gp.col = if !col.is_empty() && !is_na_col(cx, rawcol, i, col.len()) {
                        col[i % col.len()]
                    } else {
                        dp.col
                    };
                    gp.cex = if !cex.is_empty() && cex[i % cex.len()].is_finite() {
                        gp.cexbase * cex[i % cex.len()]
                    } else {
                        gp.cexbase
                    };
                    gp.font = if vector_fonts {
                        vfont.unwrap().1
                    } else if !font.is_empty() && font[i % font.len()] != robigo_heap::NA_INTEGER {
                        font[i % font.len()]
                    } else {
                        dp.font
                    };
                }
                if !pos.is_empty() {
                    match pos[i % pos.len()] {
                        1 => {
                            yy -= offset;
                            adjx = 0.5;
                            adjy = 1.0 - (0.5 - y_char_off);
                        }
                        2 => {
                            xx -= offset;
                            adjx = 1.0;
                            adjy = y_char_off;
                        }
                        3 => {
                            yy += offset;
                            adjx = 0.5;
                            adjy = 0.0;
                        }
                        4 => {
                            xx += offset;
                            adjx = 0.0;
                            adjy = y_char_off;
                        }
                        _ => {}
                    }
                }
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let srt = unsafe { (*gpptr(cx, dd)?).srt };
                if sexp_type(txt.bind(cx)) == EXPRSXP {
                    cx.scope(|cx, es| {
                        let expr = es.root(cx, txt.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i % ntxt));
                        g_math_text(cx, xx, yy, GUnit::Inches, expr, adjx, adjy, srt, dd)
                    })?;
                } else if let Some(sv) = txt.bind(cx).as_vector::<Char<'_>>() {
                    let ch = sv.get(i % ntxt);
                    if ch != cx.na_string() {
                        let ss = String::from_utf8_lossy(ch.bytes()).into_owned();
                        g_text(cx, xx, yy, GUnit::Inches, &ss, char_ce(ch), adjx, adjy, srt, dd)?;
                    }
                }
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_mtext(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 9 {
            return Err(cx.error("too few arguments"));
        }
        let text_raw = car_root(cx, s, a);
        // R: plot.c:C_mtext uses `isSymbol(text) || isLanguage(text)`, and
        // `isLanguage(R_NilValue)` is true (`NILSXP -> expression(NULL)`).
        let text = if matches!(sexp_type(text_raw.bind(cx)), SYMSXP | LANGSXP | NILSXP) {
            s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, text_raw, EXPRSXP, o))?
        } else if sexp_type(text_raw.bind(cx)) == EXPRSXP {
            text_raw
        } else {
            coerce_to_str(cx, s, text_raw)?
        };
        let ntext = text.bind(cx).len().unwrap_or(0);
        if ntext == 0 {
            return Err(cx.error("zero-length 'text' specified"));
        }
        let mut n = ntext;
        a = cdr_root(cx, s, a);

        let side = read_i32_vec(cx, car_root(cx, s, a))?;
        if side.is_empty() {
            return Err(cx.error("zero-length 'side' specified"));
        }
        n = n.max(side.len());
        a = cdr_root(cx, s, a);

        let line = read_f64_vec(cx, car_root(cx, s, a))?;
        if line.is_empty() {
            return Err(cx.error("zero-length 'line' specified"));
        }
        n = n.max(line.len());
        a = cdr_root(cx, s, a);

        let outer = read_i32_vec(cx, car_root(cx, s, a))?;
        if outer.is_empty() {
            return Err(cx.error("zero-length 'outer' specified"));
        }
        n = n.max(outer.len());
        a = cdr_root(cx, s, a);

        let at = read_f64_vec(cx, car_root(cx, s, a))?;
        if at.is_empty() {
            return Err(cx.error("zero-length 'at' specified"));
        }
        n = n.max(at.len());
        a = cdr_root(cx, s, a);

        let adj = read_f64_vec(cx, car_root(cx, s, a))?;
        if adj.is_empty() {
            return Err(cx.error("zero-length 'adj' specified"));
        }
        n = n.max(adj.len());
        a = cdr_root(cx, s, a);

        let padj = read_f64_vec(cx, car_root(cx, s, a))?;
        if padj.is_empty() {
            return Err(cx.error("zero-length 'padj' specified"));
        }
        n = n.max(padj.len());
        a = cdr_root(cx, s, a);

        let cex = fixup_cex(cx, car_root(cx, s, a), 1.0)?;
        if cex.is_empty() {
            return Err(cx.error("zero-length 'cex' specified"));
        }
        n = n.max(cex.len());
        a = cdr_root(cx, s, a);

        let rawcol = car_root(cx, s, a);
        let col = fixup_col(cx, rawcol, R_TRANWHITE)?;
        if col.is_empty() {
            return Err(cx.error("zero-length 'col' specified"));
        }
        n = n.max(col.len());
        a = cdr_root(cx, s, a);

        let font = fixup_font(cx, car_root(cx, s, a), robigo_heap::NA_INTEGER)?;
        if font.is_empty() {
            return Err(cx.error("zero-length 'font' specified"));
        }
        n = n.max(font.len());
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        let (gpnewsave, dpnewsave, cexsave, fontsave, colsave) = unsafe {
            let gp = &mut *gpptr(cx, dd)?;
            let dp = &*dpptr(cx, dd)?;
            if gp.xpd < 1 {
                gp.xpd = 1;
            }
            gp.xpd = 2;
            (gp.new, dp.new, gp.cex, gp.font, gp.col)
        };
        let mut dirtyplot = false;
        g_mode(cx, 1, dd)?;
        for i in 0..n {
            let atval = at[i % at.len()];
            let adjval = adj[i % adj.len()];
            let padjval = padj[i % padj.len()];
            let cexval = cex[i % cex.len()];
            let lineval = line[i % line.len()];
            let mut outerval = outer[i % outer.len()];
            if outerval == robigo_heap::NA_INTEGER {
                outerval = 0;
            }
            let sideval = side[i % side.len()];
            let fontval = font[i % font.len()];
            let colval = col[i % col.len()];

            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let las = unsafe { (*gpptr(cx, dd)?).las };
            let comp_adj = compute_adj_value(adjval, sideval, las);
            let comp_padj = compute_padj_value(padjval, sideval, las);
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let gp = &mut *gpptr(cx, dd)?;
                gp.cex = if cexval.is_finite() { cexval } else { cexsave };
                gp.font = if fontval == robigo_heap::NA_INTEGER { fontsave } else { fontval };
                gp.col = if is_na_col(cx, rawcol, i, col.len()) { colsave } else { colval };
                gp.adj = comp_adj;
            }
            let comp_at = compute_at_value(atval, comp_adj, sideval, las, outerval > 0, dd, cx)?;
            if sexp_type(text.bind(cx)) == EXPRSXP {
                cx.scope(|cx, es| {
                    let expr = es.root(cx, text.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i % ntext));
                    g_mmath_text(cx, expr, sideval, lineval, outerval != 0, comp_at, las, comp_padj, dd)
                })?;
            } else if let Some(sv) = text.bind(cx).as_vector::<Char<'_>>() {
                let ch = sv.get(i % ntext);
                if ch != cx.na_string() {
                    let ss = String::from_utf8_lossy(ch.bytes()).into_owned();
                    g_mtext(cx, &ss, char_ce(ch), sideval, lineval, outerval != 0, comp_at, las, comp_padj, dd)?;
                }
            }
            if outerval == 0 {
                dirtyplot = true;
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        if !dirtyplot {
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                (*gpptr(cx, dd)?).new = gpnewsave;
                (*dpptr(cx, dd)?).new = dpnewsave;
            }
        }
        Ok(cx.nil().sexp())
    })
}

pub fn c_title(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 6 {
            return Err(cx.error("too few arguments"));
        }
        let main_r = car_root(cx, s, a);
        let has_main = !is_nil(main_r.bind(cx)) && main_r.bind(cx).len().unwrap_or(0) > 0;
        a = cdr_root(cx, s, a);
        let sub_r = car_root(cx, s, a);
        let has_sub = !is_nil(sub_r.bind(cx)) && sub_r.bind(cx).len().unwrap_or(0) > 0;
        a = cdr_root(cx, s, a);
        let xlab_r = car_root(cx, s, a);
        let has_xlab = !is_nil(xlab_r.bind(cx)) && xlab_r.bind(cx).len().unwrap_or(0) > 0;
        a = cdr_root(cx, s, a);
        let ylab_r = car_root(cx, s, a);
        let has_ylab = !is_nil(ylab_r.bind(cx)) && ylab_r.bind(cx).len().unwrap_or(0) > 0;
        a = cdr_root(cx, s, a);
        let line = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let outer_i = as_logical(cx, car_root(cx, s, a).bind(cx));
        let outer = outer_i != 0 && outer_i != robigo_heap::NA_INTEGER;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        let adj = unsafe {
            let gp = &mut *gpptr(cx, dd)?;
            if gp.xpd < 1 {
                gp.xpd = 1;
            }
            if outer {
                gp.xpd = 2;
            }
            gp.adj
        };

        g_mode(cx, 1, dd)?;

        if has_main {
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            let (mut cex, mut col, mut font, mar2, oma2) = unsafe {
                let gp = &*gpptr(cx, dd)?;
                (gp.cexmain, gp.colmain, gp.fontmain, gp.mar[2], gp.oma[2])
            };
            let txt = get_text_arg(cx, s, main_r, &mut col, &mut cex, &mut font, dd)?;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let gp = &mut *gpptr(cx, dd)?;
                gp.col = col;
                gp.cex = gp.cexbase * cex;
                gp.font = font;
            }
            let (vpos, adjy, hpos, coords) = if outer {
                let (vp, ay) = if line.is_finite() { (line, 0.0) } else { (0.5 * oma2, 0.5) };
                (vp, ay, adj, GUnit::Oma3)
            } else {
                let (vp, ay) = if line.is_finite() { (line, 0.0) } else { (0.5 * mar2, 0.5) };
                (vp, ay, g_convert_x(cx, adj, GUnit::Npc, GUnit::User, dd)?, GUnit::Mar3)
            };
            if sexp_type(txt.bind(cx)) == EXPRSXP {
                cx.scope(|cx, es| {
                    let expr = es.root(cx, txt.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
                    g_math_text(cx, hpos, vpos, coords, expr, adj, 0.5, 0.0, dd)
                })?;
            } else {
                let strs = read_opt_strings(cx, txt);
                let n = strs.len();
                let offset = 0.5 * (n as f64 - 1.0) + vpos;
                for (i, st) in strs.iter().enumerate() {
                    if let Some(ss) = st {
                        g_text(cx, hpos, offset - i as f64, coords, ss, 0, adj, adjy, 0.0, dd)?;
                    }
                }
            }
        }

        if has_sub {
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            let (mut cex, mut col, mut font, mgp0) = unsafe {
                let gp = &*gpptr(cx, dd)?;
                (gp.cexsub, gp.colsub, gp.fontsub, gp.mgp[0])
            };
            let txt = get_text_arg(cx, s, sub_r, &mut col, &mut cex, &mut font, dd)?;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let gp = &mut *gpptr(cx, dd)?;
                gp.col = col;
                gp.cex = gp.cexbase * cex;
                gp.font = font;
            }
            let vpos = if line.is_finite() { line } else { mgp0 + 1.0 };
            let hpos = if outer { adj } else { g_convert_x(cx, adj, GUnit::Npc, GUnit::User, dd)? };
            if sexp_type(txt.bind(cx)) == EXPRSXP {
                cx.scope(|cx, es| {
                    let expr = es.root(cx, txt.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
                    g_mmath_text(cx, expr, 1, vpos, outer, hpos, 0, 0.0, dd)
                })?;
            } else {
                for ss in read_opt_strings(cx, txt).into_iter().flatten() {
                    g_mtext(cx, &ss, 0, 1, vpos, outer, hpos, 0, 0.0, dd)?;
                }
            }
        }

        if has_xlab {
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            let (mut cex, mut col, mut font, mgp0) = unsafe {
                let gp = &*gpptr(cx, dd)?;
                (gp.cexlab, gp.collab, gp.fontlab, gp.mgp[0])
            };
            let txt = get_text_arg(cx, s, xlab_r, &mut col, &mut cex, &mut font, dd)?;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let gp = &mut *gpptr(cx, dd)?;
                gp.col = col;
                gp.cex = gp.cexbase * cex;
                gp.font = font;
            }
            let vpos = if line.is_finite() { line } else { mgp0 };
            let hpos = if outer { adj } else { g_convert_x(cx, adj, GUnit::Npc, GUnit::User, dd)? };
            if sexp_type(txt.bind(cx)) == EXPRSXP {
                cx.scope(|cx, es| {
                    let expr = es.root(cx, txt.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
                    g_mmath_text(cx, expr, 1, vpos, outer, hpos, 0, 0.0, dd)
                })?;
            } else {
                for (i, st) in read_opt_strings(cx, txt).into_iter().enumerate() {
                    if let Some(ss) = st {
                        g_mtext(cx, &ss, 0, 1, vpos + i as f64, outer, hpos, 0, 0.0, dd)?;
                    }
                }
            }
        }

        if has_ylab {
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            let (mut cex, mut col, mut font, mgp0) = unsafe {
                let gp = &*gpptr(cx, dd)?;
                (gp.cexlab, gp.collab, gp.fontlab, gp.mgp[0])
            };
            let txt = get_text_arg(cx, s, ylab_r, &mut col, &mut cex, &mut font, dd)?;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let gp = &mut *gpptr(cx, dd)?;
                gp.col = col;
                gp.cex = gp.cexbase * cex;
                gp.font = font;
            }
            let vpos = if line.is_finite() { line } else { mgp0 };
            let hpos = if outer { adj } else { g_convert_y(cx, adj, GUnit::Npc, GUnit::User, dd)? };
            if sexp_type(txt.bind(cx)) == EXPRSXP {
                cx.scope(|cx, es| {
                    let expr = es.root(cx, txt.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
                    g_mmath_text(cx, expr, 2, vpos, outer, hpos, 0, 0.0, dd)
                })?;
            } else {
                for (i, st) in read_opt_strings(cx, txt).into_iter().enumerate() {
                    if let Some(ss) = st {
                        g_mtext(cx, &ss, 0, 2, vpos - i as f64, outer, hpos, 0, 0.0, dd)?;
                    }
                }
            }
        }

        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_abline(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 5 {
            return Err(cx.error("too few arguments"));
        }
        let a_r = car_root(cx, s, a);
        let a_vals = if is_nil(a_r.bind(cx)) { None } else { Some(read_f64_vec(cx, a_r)?) };
        a = cdr_root(cx, s, a);

        let b_r = car_root(cx, s, a);
        let b_vals = if is_nil(b_r.bind(cx)) { None } else { Some(read_f64_vec(cx, b_r)?) };
        a = cdr_root(cx, s, a);

        let h_r = car_root(cx, s, a);
        let h_vals = if is_nil(h_r.bind(cx)) { None } else { Some(read_f64_vec(cx, h_r)?) };
        a = cdr_root(cx, s, a);

        let v_r = car_root(cx, s, a);
        let v_vals = if is_nil(v_r.bind(cx)) { None } else { Some(read_f64_vec(cx, v_r)?) };
        a = cdr_root(cx, s, a);

        let untf_r = car_root(cx, s, a);
        let untf = if is_nil(untf_r.bind(cx)) { false } else { as_logical(cx, untf_r.bind(cx)) == 1 };
        a = cdr_root(cx, s, a);

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let (gp_lty, gp_lwd) = unsafe { ((*gpptr(cx, dd)?).lty, (*gpptr(cx, dd)?).lwd) };
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        a = cdr_root(cx, s, a);
        let lty = fixup_lty(cx, car_root(cx, s, a), gp_lty)?;
        a = cdr_root(cx, s, a);
        let lwd = fixup_lwd(cx, car_root(cx, s, a), gp_lwd)?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        g_mode(cx, 1, dd)?;
        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        let (xlog, ylog, usr, logusr) = unsafe {
            let gp = &*gpptr(cx, dd)?;
            (gp.xlog != 0, gp.ylog != 0, gp.usr, gp.logusr)
        };
        let mut nlines = 0usize;

        if let (Some(av), Some(bv)) = (a_vals, b_vals) {
            if av.len() != 1 || bv.len() != 1 {
                return Err(cx.error("invalid a=, b= specification"));
            }
            let aa = av[0];
            let bb = bv[0];
            if aa.is_finite() && bb.is_finite() {
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    let gp = &mut *gpptr(cx, dd)?;
                    gp.col = col[0];
                    gp.lty = lty[0];
                    gp.lwd = lwd[0];
                }
                if !r_transparent(col[0] as c_int) {
                    if untf && (xlog || ylog) {
                        let nseg = 100usize;
                        let mut xs = Vec::with_capacity(nseg + 1);
                        let mut ys = Vec::with_capacity(nseg + 1);
                        let x0 = if xlog { logusr[0] } else { usr[0] };
                        let x1 = if xlog { logusr[1] } else { usr[1] };
                        for i in 0..=nseg {
                            let t = x0 + (i as f64 / nseg as f64) * (x1 - x0);
                            let xv = if xlog { 10.0f64.powf(t) } else { t };
                            let yv = aa + bb * xv;
                            if (!ylog || yv > 0.0) && yv.is_finite() {
                                xs.push(xv);
                                ys.push(yv);
                            }
                        }
                        if xs.len() >= 2 {
                            g_polyline(cx, &xs, &ys, GUnit::User, dd)?;
                        }
                    } else {
                        let xl = get_x_limits(cx, dd)?;
                        let x0 = if xlog { xl[0].log10() } else { xl[0] };
                        let x1 = if xlog { xl[1].log10() } else { xl[1] };
                        let y0 = aa + bb * x0;
                        let y1 = aa + bb * x1;
                        let ux0 = if xlog { 10.0f64.powf(x0) } else { x0 };
                        let ux1 = if xlog { 10.0f64.powf(x1) } else { x1 };
                        let uy0 = if ylog { 10.0f64.powf(y0) } else { y0 };
                        let uy1 = if ylog { 10.0f64.powf(y1) } else { y1 };
                        g_line(cx, ux0, uy0, ux1, uy1, GUnit::User, dd)?;
                    }
                }
                nlines += 1;
            }
        }

        if let Some(hv) = h_vals {
            let xl = get_x_limits(cx, dd)?;
            for (i, &yy) in hv.iter().enumerate() {
                if yy.is_finite() && (!ylog || yy > 0.0) {
                    let c = col[(nlines + i) % col.len()];
                    if !r_transparent(c as c_int) {
                        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                        unsafe {
                            let gp = &mut *gpptr(cx, dd)?;
                            gp.col = c;
                            gp.lty = lty[(nlines + i) % lty.len()];
                            gp.lwd = lwd[(nlines + i) % lwd.len()];
                        }
                        g_line(cx, xl[0], yy, xl[1], yy, GUnit::User, dd)?;
                    }
                }
            }
            nlines += hv.len();
        }

        if let Some(vv) = v_vals {
            let yl = get_y_limits(cx, dd)?;
            for (i, &xx) in vv.iter().enumerate() {
                if xx.is_finite() && (!xlog || xx > 0.0) {
                    let c = col[(nlines + i) % col.len()];
                    if !r_transparent(c as c_int) {
                        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                        unsafe {
                            let gp = &mut *gpptr(cx, dd)?;
                            gp.col = c;
                            gp.lty = lty[(nlines + i) % lty.len()];
                            gp.lwd = lwd[(nlines + i) % lwd.len()];
                        }
                        g_line(cx, xx, yl[0], xx, yl[1], GUnit::User, dd)?;
                    }
                }
            }
        }

        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_box(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    g_save_pars(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        let which = as_integer(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        if !(1..=4).contains(&which) {
            g_restore_pars(cx, dd)?;
            return Err(cx.error("invalid 'which' argument"));
        }
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let col_save = unsafe { (*gpptr(cx, dd)?).col };
        process_inline_pars(cx, a, dd)?;
        let colsxp = get_inline_par(cx, s, a, b"col");
        if is_na_col(cx, colsxp, 0, 1) {
            let fgsxp = get_inline_par(cx, s, a, b"fg");
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let gp = &mut *gpptr(cx, dd)?;
                gp.col = if is_na_col(cx, fgsxp, 0, 1) { col_save } else { gp.fg };
            }
        }
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        unsafe { (*gpptr(cx, dd)?).xpd = 2 };
        g_mode(cx, 1, dd)?;
        g_box(cx, which, dd)?;
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

// ---- C_locator, C_identify --------------------------------------------------

/// `plot.c:drawPointsLines`.
// R: plot.c:drawPointsLines
fn draw_points_lines(
    cx: &mut Cx,
    xp: f64,
    yp: f64,
    xold: f64,
    yold: f64,
    typ: u8,
    first: bool,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    if typ == b'p' || typ == b'o' {
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let pch = unsafe { (*gpptr(cx, dd)?).pch };
        g_symbol(cx, xp, yp, GUnit::Device, pch, dd)?;
    }
    if (typ == b'l' || typ == b'o') && !first {
        g_line(cx, xold, yold, xp, yp, GUnit::Device, dd)?;
    }
    Ok(())
}

/// `plot.c:C_locator(call, op, args, rho)`.
// R: plot.c:C_locator
pub fn c_locator(cx: &mut Cx, call: Root<'_>, op: Root<'_>, args: Root<'_>, _rho: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let name = car_root(cx, s, args);
        let mut a = cdr_root(cx, s, args);
        // If replaying, just draw the points and lines that were recorded
        if is_nil(call.bind(cx)) || graphics_state(cx).replaying.get() {
            let x_arg = car_root(cx, s, a);
            a = cdr_root(cx, s, a);
            let y_arg = car_root(cx, s, a);
            a = cdr_root(cx, s, a);
            let nobs_arg = car_root(cx, s, a);
            a = cdr_root(cx, s, a);
            let stype = car_root(cx, s, a);
            let n = nobs_arg.bind(cx).as_vector::<i32>().and_then(|v| (!v.is_empty()).then(|| v.get(0))).unwrap_or(0);
            let typ = stype
                .bind(cx)
                .as_vector::<Char<'_>>()
                .and_then(|sv| (!sv.is_empty()).then(|| sv.get(0).bytes().first().copied().unwrap_or(b'n')))
                .unwrap_or(b'n');
            if typ != b'n' {
                let xv = read_f64_vec(cx, x_arg)?;
                let yv = read_f64_vec(cx, y_arg)?;
                g_mode(cx, 1, dd)?;
                let mut xold = 0.0;
                let mut yold = 0.0;
                for i in 0..(n.max(0) as usize).min(xv.len()).min(yv.len()) {
                    let mut xp = xv[i];
                    let mut yp = yv[i];
                    g_convert(cx, &mut xp, &mut yp, GUnit::User, GUnit::Device, dd)?;
                    draw_points_lines(cx, xp, yp, xold, yold, typ, i == 0, dd)?;
                    xold = xp;
                    yold = yp;
                }
                g_mode(cx, 0, dd)?;
            }
            return Ok(cx.nil().sexp());
        }

        g_check_state(cx, dd)?;
        let n = as_integer(cx, car_root(cx, s, a).bind(cx));
        if n <= 0 || n == robigo_heap::NA_INTEGER {
            return Err(cx.error("invalid number of points in locator()"));
        }
        a = cdr_root(cx, s, a);
        let stype = car_root(cx, s, a);
        let typ = match stype.bind(cx).as_vector::<Char<'_>>() {
            Some(sv) if sv.len() == 1 => sv.get(0).bytes().first().copied().unwrap_or(0),
            _ => return Err(cx.error("invalid plot type")),
        };

        let n_usize = n as usize;
        let mut xs = vec![R_NA_REAL; n_usize];
        let mut ys = vec![R_NA_REAL; n_usize];
        let mut xold = 0.0;
        let mut yold = 0.0;
        let mut count = 0usize;

        g_mode(cx, 2, dd)?;
        for i in 0..n_usize {
            let Some((ux, uy)) = g_locator(cx, GUnit::User, dd)? else {
                break;
            };
            xs[i] = ux;
            ys[i] = uy;
            if typ != b'n' {
                g_mode(cx, 1, dd)?;
                let mut xp = ux;
                let mut yp = uy;
                g_convert(cx, &mut xp, &mut yp, GUnit::User, GUnit::Device, dd)?;
                draw_points_lines(cx, xp, yp, xold, yold, typ, i == 0, dd)?;
                g_mode(cx, 0, dd)?;
                g_mode(cx, 2, dd)?;
                xold = xp;
                yold = yp;
            }
            count = i + 1;
        }
        g_mode(cx, 0, dd)?;

        let rx = mk_real_root(cx, s, &xs)?;
        let ry = mk_real_root(cx, s, &ys)?;
        let rnobs = mk_int_root(cx, s, &[count as i32])?;
        let ans = mk_pairlist(cx, s, &[rx, ry, rnobs])?;
        if g_recording(cx, call, dd) {
            let saveans = mk_pairlist(cx, s, &[name, rx, ry, rnobs, stype])?;
            record_graphic_op_impl(cx, op, saveans, dd)?;
        }
        Ok(ans.bind(cx).sexp())
    })
}

/// `plot.c:drawLabel`.
// R: plot.c:drawLabel
fn draw_label(cx: &mut Cx, xi: f64, yi: f64, pos: i32, offset: f64, label: &str, dd: *mut GEDevDesc) -> RResult<()> {
    // SAFETY: `dd` and `(*dd).dev` are live.
    let y_char_offset = unsafe { (*(*dd).dev).y_char_offset };
    match pos {
        4 => g_text(cx, xi + offset, yi, GUnit::Inches, label, 0, 0.0, y_char_offset, 0.0, dd),
        2 => g_text(cx, xi - offset, yi, GUnit::Inches, label, 0, 1.0, y_char_offset, 0.0, dd),
        3 => g_text(cx, xi, yi + offset, GUnit::Inches, label, 0, 0.5, 0.0, 0.0, dd),
        1 => g_text(cx, xi, yi - offset, GUnit::Inches, label, 0, 0.5, 1.0 - (0.5 - y_char_offset), 0.0, dd),
        0 => g_text(cx, xi, yi, GUnit::Inches, label, 0, 0.0, 0.0, 0.0, dd),
        _ => Ok(()),
    }
}

/// `plot.c:C_identify(call, op, args, rho)`.
// R: plot.c:C_identify
pub fn c_identify(cx: &mut Cx, call: Root<'_>, op: Root<'_>, args: Root<'_>, _rho: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let name = car_root(cx, s, args);
        let mut a = cdr_root(cx, s, args);
        // Replay mode: redraw labels beside the identified points
        if is_nil(call.bind(cx)) || graphics_state(cx).replaying.get() {
            let ind_arg = car_root(cx, s, a);
            a = cdr_root(cx, s, a);
            let pos_arg = car_root(cx, s, a);
            a = cdr_root(cx, s, a);
            let x_arg = car_root(cx, s, a);
            a = cdr_root(cx, s, a);
            let y_arg = car_root(cx, s, a);
            a = cdr_root(cx, s, a);
            let offset_arg = car_root(cx, s, a);
            a = cdr_root(cx, s, a);
            let l_arg = car_root(cx, s, a);
            a = cdr_root(cx, s, a);
            let draw_arg = car_root(cx, s, a);

            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            unsafe {
                let gp = gpptr(cx, dd)?;
                (*gp).cex = (*gp).cexbase;
            }
            let offset = g_convert_x_units(cx, as_real(cx, offset_arg.bind(cx)), GUnit::Chars, GUnit::Inches, dd)?;
            let draw_flag = draw_arg
                .bind(cx)
                .as_vector::<Lgl>()
                .and_then(|v| (!v.is_empty()).then(|| v.get(0).0 != 0))
                .unwrap_or(false);
            let xv = read_f64_vec(cx, x_arg)?;
            let yv = read_f64_vec(cx, y_arg)?;
            let indv = ind_arg
                .bind(cx)
                .as_vector::<Lgl>()
                .map(|v| (0..v.len()).map(|i| v.get(i).0).collect::<Vec<_>>())
                .unwrap_or_default();
            let posv = pos_arg
                .bind(cx)
                .as_vector::<i32>()
                .map(|v| (0..v.len()).map(|i| v.get(i)).collect::<Vec<_>>())
                .unwrap_or_default();
            let labels = read_opt_strings(cx, l_arg);
            let n = xv.len().min(yv.len()).min(indv.len()).min(posv.len());
            let nl = labels.len();
            if draw_flag && nl > 0 {
                for i in 0..n {
                    if indv[i] != 0 {
                        let mut xi = xv[i];
                        let mut yi = yv[i];
                        g_convert(cx, &mut xi, &mut yi, GUnit::User, GUnit::Inches, dd)?;
                        if let Some(ref lbl) = labels[i % nl] {
                            draw_label(cx, xi, yi, posv[i], offset, lbl, dd)?;
                        }
                    }
                }
            }
            return Ok(cx.nil().sexp());
        }

        g_check_state(cx, dd)?;
        let x_arg = car_root(cx, s, a);
        a = cdr_root(cx, s, a);
        let y_arg = car_root(cx, s, a);
        a = cdr_root(cx, s, a);
        let l_arg = car_root(cx, s, a);
        a = cdr_root(cx, s, a);
        let npts = as_integer(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let plot_flag = as_logical(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let offset_arg = car_root(cx, s, a);
        a = cdr_root(cx, s, a);
        let tol = as_real(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);
        let atpen = as_logical(cx, car_root(cx, s, a).bind(cx));

        if npts <= 0 || npts == robigo_heap::NA_INTEGER {
            return Err(cx.error("invalid number of points in identify()"));
        }
        if sexp_type(x_arg.bind(cx)) != REALSXP
            || sexp_type(y_arg.bind(cx)) != REALSXP
            || sexp_type(l_arg.bind(cx)) != STRSXP
            || sexp_type(offset_arg.bind(cx)) != REALSXP
        {
            return Err(cx.error("incorrect argument type"));
        }
        if tol <= 0.0 || tol.is_nan() {
            return Err(cx.error("invalid 'tolerance' value"));
        }
        if plot_flag == robigo_heap::NA_LOGICAL {
            return Err(cx.error("invalid 'plot' value"));
        }
        if atpen == robigo_heap::NA_LOGICAL {
            return Err(cx.error("invalid 'atpen' value"));
        }
        let labels = read_opt_strings(cx, l_arg);
        let nl = labels.len();
        if nl == 0 {
            return Err(cx.error("zero-length 'labels' specified"));
        }
        let mut xv = read_f64_vec(cx, x_arg)?;
        let mut yv = read_f64_vec(cx, y_arg)?;
        let n = xv.len();
        if n != yv.len() {
            return Err(cx.error("different argument lengths"));
        }
        if nl > n {
            warn(cx, "more 'labels' than points")?;
        }

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        unsafe {
            let gp = gpptr(cx, dd)?;
            (*gp).cex = (*gp).cexbase;
        }
        let offset = g_convert_x_units(cx, as_real(cx, offset_arg.bind(cx)), GUnit::Chars, GUnit::Inches, dd)?;
        let mut ind = vec![Lgl(0); n];
        let mut pos = vec![0i32; n];
        let mut order = vec![0i32; n];
        let mut k = 0i32;

        g_mode(cx, 2, dd)?;
        while k < npts {
            let Some((mut xp, mut yp)) = g_locator(cx, GUnit::Inches, dd)? else {
                break;
            };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            unsafe {
                let gp = gpptr(cx, dd)?;
                (*gp).cex = (*gp).cexbase;
            }
            let mut dmin = f64::MAX;
            let mut imin: Option<usize> = None;
            for i in 0..n {
                let mut xi = xv[i];
                let mut yi = yv[i];
                g_convert(cx, &mut xi, &mut yi, GUnit::User, GUnit::Inches, dd)?;
                if !xi.is_finite() || !yi.is_finite() {
                    continue;
                }
                let d = (xp - xi).hypot(yp - yi);
                if d < dmin {
                    imin = Some(i);
                    dmin = d;
                }
            }
            if dmin > tol {
                cx.write_console_err(format!("warning: no point within {tol:.2} inches\n").as_bytes());
            } else if let Some(im) = imin {
                if ind[im].0 != 0 {
                    cx.write_console_err(b"warning: nearest point already identified\n");
                } else {
                    k += 1;
                    ind[im] = Lgl(1);
                    order[im] = k;
                    let (xi, yi) = if atpen != 0 {
                        let out = (xp, yp);
                        pos[im] = 0;
                        g_convert(cx, &mut xp, &mut yp, GUnit::Inches, GUnit::User, dd)?;
                        xv[im] = xp;
                        yv[im] = yp;
                        out
                    } else {
                        let mut xi = xv[im];
                        let mut yi = yv[im];
                        g_convert(cx, &mut xi, &mut yi, GUnit::User, GUnit::Inches, dd)?;
                        if (xp - xi).abs() >= (yp - yi).abs() {
                            pos[im] = if xp >= xi { 4 } else { 2 };
                        } else {
                            pos[im] = if yp >= yi { 3 } else { 1 };
                        }
                        (xi, yi)
                    };
                    if plot_flag != 0 {
                        if let Some(ref lbl) = labels[im % nl] {
                            draw_label(cx, xi, yi, pos[im], offset, lbl, dd)?;
                        }
                        g_mode(cx, 0, dd)?;
                        g_mode(cx, 2, dd)?;
                    }
                }
            }
        }
        g_mode(cx, 0, dd)?;

        let r_ind = mk_lgl_root(cx, s, &ind)?;
        let r_pos = mk_int_root(cx, s, &pos)?;
        let r_ord = mk_int_root(cx, s, &order)?;
        let ans = mk_pairlist(cx, s, &[r_ind, r_pos, r_ord])?;
        if g_recording(cx, call, dd) {
            let r_x = mk_real_root(cx, s, &xv)?;
            let r_y = mk_real_root(cx, s, &yv)?;
            let r_draw = mk_lgl_root(cx, s, &[Lgl(plot_flag)])?;
            let saveans = mk_pairlist(cx, s, &[name, r_ind, r_pos, r_x, r_y, offset_arg, l_arg, r_draw])?;
            record_graphic_op_impl(cx, op, saveans, dd)?;
        }
        Ok(ans.bind(cx).sexp())
    })
}

// ---- C_strWidth, C_strHeight ------------------------------------------------

fn str_dim(cx: &mut Cx, args: Root<'_>, is_width: bool) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 3 {
            return Err(cx.error("too few arguments"));
        }
        let txt_raw = car_root(cx, s, a);
        // R: plot.c uses `isSymbol(x) || isLanguage(x)`, and `isLanguage(R_NilValue)`
        // is true (`NILSXP -> expression(NULL)`).
        let txt = if matches!(sexp_type(txt_raw.bind(cx)), SYMSXP | LANGSXP | NILSXP) {
            s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::coerce_vector(cx, txt_raw, EXPRSXP, o))?
        } else if sexp_type(txt_raw.bind(cx)) == EXPRSXP {
            txt_raw
        } else {
            coerce_to_str(cx, s, txt_raw)?
        };
        a = cdr_root(cx, s, a);

        let unit_code = as_integer(cx, car_root(cx, s, a).bind(cx));
        let units = match unit_code {
            1 => GUnit::User,
            2 => GUnit::Nfc,
            3 => GUnit::Inches,
            _ => return Err(cx.error("invalid units")),
        };
        a = cdr_root(cx, s, a);

        let cex = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);

        let font = fixup_font(cx, car_root(cx, s, a), robigo_heap::NA_INTEGER)?;
        a = cdr_root(cx, s, a);

        let vfont = fixup_vfont(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        if let Some((tf, fi)) = vfont
            && sexp_type(txt.bind(cx)) != EXPRSXP
        {
            let mut fam = [0 as c_char; 201];
            for (i, &b) in b"Hershey ".iter().enumerate() {
                fam[i] = b as c_char;
            }
            fam[7] = tf as c_char;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                (*gpptr(cx, dd)?).family = fam;
                (*gpptr(cx, dd)?).font = fi;
            }
        }

        let n = txt.bind(cx).len().unwrap_or(0);
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let cexsave = unsafe { (*gpptr(cx, dd)?).cex };
        let mut out = vec![0.0; n];
        for i in 0..n {
            let thiscex = if !cex.is_empty() && cex[i % cex.len()].is_finite() { cex[i % cex.len()] } else { cexsave };
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                let gp = &mut *gpptr(cx, dd)?;
                gp.cex = gp.cexbase * thiscex;
                if vfont.is_none() && !font.is_empty() && font[i % font.len()] != robigo_heap::NA_INTEGER {
                    gp.font = font[i % font.len()];
                }
            }
            out[i] = if sexp_type(txt.bind(cx)) == EXPRSXP {
                cx.scope(|cx, es| {
                    let expr = es.root(cx, txt.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                    if is_width {
                        g_expression_width(cx, expr, units, dd)
                    } else {
                        g_expression_height(cx, expr, units, dd)
                    }
                })?
            } else if let Some(sv) = txt.bind(cx).as_vector::<Char<'_>>() {
                let ch = sv.get(i);
                if ch == cx.na_string() {
                    R_NA_REAL
                } else {
                    let ss = String::from_utf8_lossy(ch.bytes()).into_owned();
                    if is_width {
                        g_str_width(cx, &ss, char_ce(ch), units, dd)?
                    } else {
                        g_str_height(cx, &ss, char_ce(ch), units, dd)?
                    }
                }
            } else {
                R_NA_REAL
            };
        }
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        unsafe { (*gpptr(cx, dd)?).cex = cexsave };
        g_restore_pars(cx, dd)?;
        mk_real_vec(cx, &out)
    })
}

pub fn c_str_width(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    str_dim(cx, args, true)
}

pub fn c_str_height(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    str_dim(cx, args, false)
}

// ---- C_dend, C_dendwindow ---------------------------------------------------

struct DendCtx<'a> {
    lptr: &'a [i32],
    rptr: &'a [i32],
    hght: &'a [f64],
    xpos: &'a [f64],
    hang: f64,
    offset: f64,
}

fn draw_dend(cx: &mut Cx, ctx: &DendCtx<'_>, node: i32, labels: Root<'_>, dd: *mut GEDevDesc) -> RResult<(f64, f64)> {
    let idx = (node - 1) as usize;
    let y = ctx.hght[idx];
    let k_l = ctx.lptr[idx];
    let (xl, yl) = if k_l > 0 {
        draw_dend(cx, ctx, k_l, labels, dd)?
    } else {
        let li = (-k_l - 1) as usize;
        let xl = ctx.xpos[li];
        let yl = if ctx.hang >= 0.0 { y - ctx.hang } else { 0.0 };
        if let Some(sv) = labels.bind(cx).as_vector::<Char<'_>>() {
            let ch = sv.get(li);
            if ch != cx.na_string() {
                let ss = String::from_utf8_lossy(ch.bytes()).into_owned();
                g_text(cx, xl, yl - ctx.offset, GUnit::User, &ss, char_ce(ch), 1.0, 0.3, 90.0, dd)?;
            }
        }
        (xl, yl)
    };
    let k_r = ctx.rptr[idx];
    let (xr, yr) = if k_r > 0 {
        draw_dend(cx, ctx, k_r, labels, dd)?
    } else {
        let ri = (-k_r - 1) as usize;
        let xr = ctx.xpos[ri];
        let yr = if ctx.hang >= 0.0 { y - ctx.hang } else { 0.0 };
        if let Some(sv) = labels.bind(cx).as_vector::<Char<'_>>() {
            let ch = sv.get(ri);
            if ch != cx.na_string() {
                let ss = String::from_utf8_lossy(ch.bytes()).into_owned();
                g_text(cx, xr, yr - ctx.offset, GUnit::User, &ss, char_ce(ch), 1.0, 0.3, 90.0, dd)?;
            }
        }
        (xr, yr)
    };
    g_polyline(cx, &[xl, xl, xr, xr], &[yl, y, y, yr], GUnit::User, dd)?;
    Ok((0.5 * (xl + xr), y))
}

pub fn c_dend(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 6 {
            return Err(cx.error("too few arguments"));
        }
        let n = as_integer(cx, car_root(cx, s, a).bind(cx));
        if n == robigo_heap::NA_INTEGER || n < 2 {
            return Err(cx.error("invalid dendrogram input"));
        }
        let nu = n as usize;
        a = cdr_root(cx, s, a);

        let merge_r = car_root(cx, s, a);
        if sexp_type(merge_r.bind(cx)) != INTSXP || merge_r.bind(cx).len().unwrap_or(0) != 2 * nu {
            return Err(cx.error("invalid dendrogram input"));
        }
        let merge = read_i32_vec(cx, merge_r)?;
        a = cdr_root(cx, s, a);

        let hght_r = car_root(cx, s, a);
        if sexp_type(hght_r.bind(cx)) != REALSXP || hght_r.bind(cx).len().unwrap_or(0) != nu {
            return Err(cx.error("invalid dendrogram input"));
        }
        let hght = read_f64_vec(cx, hght_r)?;
        a = cdr_root(cx, s, a);

        let xpos_r = car_root(cx, s, a);
        if xpos_r.bind(cx).len().unwrap_or(0) != nu + 1 {
            return Err(cx.error("invalid dendrogram input"));
        }
        let xpos = read_f64_vec(cx, xpos_r)?;
        a = cdr_root(cx, s, a);

        let hang_raw = as_real(cx, car_root(cx, s, a).bind(cx));
        if !hang_raw.is_finite() {
            return Err(cx.error("invalid dendrogram input"));
        }
        let hang = hang_raw * (hght[nu - 1] - hght[0]);
        a = cdr_root(cx, s, a);

        let labels = car_root(cx, s, a);
        if sexp_type(labels.bind(cx)) != STRSXP || labels.bind(cx).len().unwrap_or(0) != nu + 1 {
            return Err(cx.error("invalid dendrogram input"));
        }
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;
        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        unsafe {
            let gp = &mut *gpptr(cx, dd)?;
            gp.cex *= gp.cexbase;
            if gp.xpd < 1 {
                gp.xpd = 1;
            }
        }
        let m_in = g_str_width(cx, "m", CE_ANY, GUnit::Inches, dd)?;
        let offset = g_convert_y_units(cx, m_in, GUnit::Inches, GUnit::User, dd)?;
        let dctx = DendCtx { lptr: &merge[..nu], rptr: &merge[nu..], hght: &hght, xpos: &xpos, hang, offset };
        g_mode(cx, 1, dd)?;
        let _ = draw_dend(cx, &dctx, n, labels, dd)?;
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_dendwindow(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 5 {
            return Err(cx.error("too few arguments"));
        }
        let n = as_integer(cx, car_root(cx, s, a).bind(cx));
        if n == robigo_heap::NA_INTEGER || n < 2 {
            return Err(cx.error("invalid dendrogram input"));
        }
        let nu = n as usize;
        a = cdr_root(cx, s, a);

        let merge_r = car_root(cx, s, a);
        if sexp_type(merge_r.bind(cx)) != INTSXP || merge_r.bind(cx).len().unwrap_or(0) != 2 * nu {
            return Err(cx.error("invalid dendrogram input"));
        }
        let merge = read_i32_vec(cx, merge_r)?;
        a = cdr_root(cx, s, a);

        let hght_r = car_root(cx, s, a);
        if sexp_type(hght_r.bind(cx)) != REALSXP || hght_r.bind(cx).len().unwrap_or(0) != nu {
            return Err(cx.error("invalid dendrogram input"));
        }
        let hght = read_f64_vec(cx, hght_r)?;
        a = cdr_root(cx, s, a);

        let hang = as_real(cx, car_root(cx, s, a).bind(cx));
        if !hang.is_finite() {
            return Err(cx.error("invalid dendrogram input"));
        }
        a = cdr_root(cx, s, a);

        let labels = car_root(cx, s, a);
        if sexp_type(labels.bind(cx)) != STRSXP || labels.bind(cx).len().unwrap_or(0) != nu + 1 {
            return Err(cx.error("invalid dendrogram input"));
        }
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;
        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        unsafe {
            let gp = &mut *gpptr(cx, dd)?;
            gp.cex *= gp.cexbase;
        }
        let dnd_offset = g_str_width(cx, "m", CE_ANY, GUnit::Inches, dd)?;
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let pin = unsafe { (*gpptr(cx, dd)?).pin[1] };

        let mut ymax = hght[0];
        let mut ymin = hght[0];
        for &m in &hght[1..] {
            if m > ymax {
                ymax = m;
            } else if m < ymin {
                ymin = m;
            }
        }
        let mut ll = vec![0.0; nu + 1];
        for (i, st) in read_opt_strings(cx, labels).into_iter().enumerate().take(nu + 1) {
            if let Some(ss) = st {
                ll[i] = g_str_width(cx, &ss, 0, GUnit::Inches, dd)? + dnd_offset;
            }
        }

        let mut imax = 0usize;
        let mut yval = -f64::MAX;
        let yrange;
        if hang >= 0.0 {
            ymin = ymax - (1.0 + hang) * (ymax - ymin);
            yrange = ymax - ymin;
            let mut y = vec![0.0; nu + 1];
            for i in 0..nu {
                if merge[i] < 0 {
                    y[(-merge[i] - 1) as usize] = hght[i];
                }
                if merge[nu + i] < 0 {
                    y[(-merge[nu + i] - 1) as usize] = hght[i];
                }
            }
            for i in 0..=nu {
                let tmp = ((ymax - y[i]) / yrange) * pin + ll[i];
                if tmp > yval {
                    yval = tmp;
                    imax = i;
                }
            }
        } else {
            yrange = ymax;
            for i in 0..=nu {
                let tmp = pin + ll[i];
                if tmp > yval {
                    yval = tmp;
                    imax = i;
                }
            }
        }
        ymin = ymax - (pin / (pin - ll[imax])) * yrange;
        g_scale(cx, 1.0, (n + 1) as f64, 1, dd)?;
        g_scale(cx, ymin, ymax, 2, dd)?;
        g_map_win2fig(cx, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

// ---- C_erase, C_symbols, C_xspline, C_clip, C_convertX, C_convertY ----------

pub fn c_erase(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let a = cdr_root(cx, s, args);
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        g_save_pars(cx, dd)?;
        g_mode(cx, 1, dd)?;
        g_rect(cx, 0.0, 0.0, 1.0, 1.0, GUnit::Ndc, col[0], R_TRANWHITE, dd)?;
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_symbols(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 7 {
            return Err(cx.error("too few arguments"));
        }
        let x = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let y = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        if x.is_empty() || y.is_empty() {
            return Err(cx.error("invalid symbol coordinates"));
        }
        let stype = as_integer(cx, car_root(cx, s, a).bind(cx));
        a = cdr_root(cx, s, a);

        let p_r = car_root(cx, s, a);
        let p = read_f64_vec(cx, p_r)?;
        let (nr, nc) = match robigo_rtbuiltins::attrib::dims(p_r.bind(cx)) {
            None => (p.len(), 1usize),
            Some(dv) => match dv.len() {
                1 => (dv[0].max(0) as usize, 1),
                2 => (dv[0].max(0) as usize, dv[1].max(0) as usize),
                _ => (0, 0),
            },
        };
        if nr == 0 || nc == 0 {
            return Err(cx.error("invalid symbol parameter vector"));
        }
        a = cdr_root(cx, s, a);

        let inches_r = car_root(cx, s, a);
        let inches: f64 = if sexp_type(inches_r.bind(cx)) == LGLSXP {
            let v = as_logical(cx, inches_r.bind(cx));
            if v == 1 { 1.0 } else { 0.0 }
        } else {
            as_real(cx, inches_r.bind(cx))
        };
        a = cdr_root(cx, s, a);

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let gp_fg = unsafe { (*gpptr(cx, dd)?).fg };
        let bg = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        a = cdr_root(cx, s, a);
        let fg = fixup_col(cx, car_root(cx, s, a), gp_fg)?;
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        let pmax = p.iter().copied().filter(|v| v.is_finite()).fold(0.0f64, f64::max);
        let scale_in = if inches > 0.0 && pmax > 0.0 { inches / pmax } else { 0.0 };

        g_mode(cx, 1, dd)?;
        for i in 0..x.len().min(y.len()).min(nr) {
            let mut xx = x[i];
            let mut yy = y[i];
            g_convert(cx, &mut xx, &mut yy, GUnit::User, GUnit::Inches, dd)?;
            if !xx.is_finite() || !yy.is_finite() {
                continue;
            }
            let c_bg = bg[i % bg.len()];
            let c_fg = fg[i % fg.len()];
            match stype {
                1 => {
                    // circles
                    let r = p[i];
                    if r.is_finite() && r >= 0.0 {
                        let rad = if inches > 0.0 {
                            r * scale_in
                        } else {
                            g_convert_x_units(cx, r, GUnit::User, GUnit::Inches, dd)?.abs()
                        };
                        g_circle(cx, xx, yy, GUnit::Inches, rad, c_bg, c_fg, dd)?;
                    }
                }
                2 => {
                    // squares
                    let s_v = p[i];
                    if s_v.is_finite() && s_v >= 0.0 {
                        let w = if inches > 0.0 {
                            0.5 * s_v * scale_in
                        } else {
                            0.5 * g_convert_x_units(cx, s_v, GUnit::User, GUnit::Inches, dd)?.abs()
                        };
                        g_rect(cx, xx - w, yy - w, xx + w, yy + w, GUnit::Inches, c_bg, c_fg, dd)?;
                    }
                }
                3 => {
                    // rectangles (nc == 2)
                    if nc >= 2 {
                        let w0 = p[i];
                        let h0 = p[i + nr];
                        if w0.is_finite() && h0.is_finite() && w0 >= 0.0 && h0 >= 0.0 {
                            let (w, h) = if inches > 0.0 {
                                (0.5 * w0 * scale_in, 0.5 * h0 * scale_in)
                            } else {
                                (
                                    0.5 * g_convert_x_units(cx, w0, GUnit::User, GUnit::Inches, dd)?.abs(),
                                    0.5 * g_convert_y_units(cx, h0, GUnit::User, GUnit::Inches, dd)?.abs(),
                                )
                            };
                            g_rect(cx, xx - w, yy - h, xx + w, yy + h, GUnit::Inches, c_bg, c_fg, dd)?;
                        }
                    }
                }
                4 => {
                    // stars
                    let mut sx = Vec::with_capacity(nc);
                    let mut sy = Vec::with_capacity(nc);
                    let mut ok = true;
                    for j in 0..nc {
                        let val = p[i + j * nr];
                        if !val.is_finite() || val < 0.0 {
                            ok = false;
                            break;
                        }
                        let r = if inches > 0.0 { val * scale_in } else { val };
                        let ang = 2.0 * std::f64::consts::PI * (j as f64) / (nc as f64);
                        sx.push(xx + r * ang.cos());
                        sy.push(yy + r * ang.sin());
                    }
                    if ok && sx.len() >= 3 {
                        g_polygon(cx, &sx, &sy, GUnit::Inches, c_bg, c_fg, dd)?;
                    }
                }
                5 => {
                    // thermometers (nc == 3 or 4)
                    if nc >= 3 {
                        let w0 = p[i];
                        let h0 = p[i + nr];
                        let p2 = p[i + 2 * nr];
                        if w0.is_finite() && h0.is_finite() && p2.is_finite() {
                            let (w, h) = if inches > 0.0 {
                                (0.5 * w0 * scale_in, 0.5 * h0 * scale_in)
                            } else {
                                (
                                    0.5 * g_convert_x_units(cx, w0, GUnit::User, GUnit::Inches, dd)?.abs(),
                                    0.5 * g_convert_y_units(cx, h0, GUnit::User, GUnit::Inches, dd)?.abs(),
                                )
                            };
                            g_rect(cx, xx - w, yy - h, xx + w, yy + h, GUnit::Inches, R_TRANWHITE, c_fg, dd)?;
                            let (lo_f, hi_f) = if nc == 4 { (p2, p[i + 3 * nr]) } else { (0.0, p2) };
                            if lo_f.is_finite() && hi_f.is_finite() {
                                g_rect(
                                    cx,
                                    xx - w,
                                    yy - h + 2.0 * h * lo_f,
                                    xx + w,
                                    yy - h + 2.0 * h * hi_f,
                                    GUnit::Inches,
                                    c_bg,
                                    c_fg,
                                    dd,
                                )?;
                            }
                        }
                    }
                }
                6 => {
                    // boxplots (nc == 5)
                    if nc >= 5 {
                        let w0 = p[i];
                        let h0 = p[i + nr];
                        let lo = p[i + 2 * nr];
                        let hi = p[i + 3 * nr];
                        let med = p[i + 4 * nr];
                        if w0.is_finite() && h0.is_finite() && lo.is_finite() && hi.is_finite() && med.is_finite() {
                            let s = if inches > 0.0 { scale_in } else { 1.0 };
                            let w = 0.5 * w0 * s;
                            let h = 0.5 * h0 * s;
                            g_rect(cx, xx - w, yy - h, xx + w, yy + h, GUnit::Inches, c_bg, c_fg, dd)?;
                            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                            unsafe { (*gpptr(cx, dd)?).col = c_fg };
                            g_line(cx, xx, yy - h, xx, yy - h - lo * s, GUnit::Inches, dd)?;
                            g_line(cx, xx, yy + h, xx, yy + h + hi * s, GUnit::Inches, dd)?;
                            let ym = yy - h + 2.0 * h * med;
                            g_line(cx, xx - w, ym, xx + w, ym, GUnit::Inches, dd)?;
                        }
                    }
                }
                _ => {}
            }
        }
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

pub fn c_xspline(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    g_check_state(cx, dd)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        if list_len(cx, a) < 6 {
            return Err(cx.error("too few arguments"));
        }
        let x = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let y = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let ss = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let open = as_logical(cx, car_root(cx, s, a).bind(cx)) != 0;
        a = cdr_root(cx, s, a);
        let rep_ends = as_logical(cx, car_root(cx, s, a).bind(cx)) != 0;
        a = cdr_root(cx, s, a);
        let draw = as_logical(cx, car_root(cx, s, a).bind(cx)) != 0;
        a = cdr_root(cx, s, a);

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let gp_fg = unsafe { (*gpptr(cx, dd)?).fg };
        let col = fixup_col(cx, car_root(cx, s, a), R_TRANWHITE)?;
        if col.is_empty() {
            return Err(cx.error("incorrect length for 'col' argument"));
        }
        if col.len() > 1 {
            warn(cx, "incorrect length for 'col' argument")?;
        }
        a = cdr_root(cx, s, a);
        let border = fixup_col(cx, car_root(cx, s, a), gp_fg)?;
        if border.is_empty() {
            return Err(cx.error("incorrect length for 'border' argument"));
        }
        if border.len() > 1 {
            warn(cx, "incorrect length for 'border' argument")?;
        }
        a = cdr_root(cx, s, a);

        g_save_pars(cx, dd)?;
        process_inline_pars(cx, a, dd)?;

        g_mode(cx, 1, dd)?;
        let nx = x.len().min(y.len());
        let mut xx = vec![0.0; nx];
        let mut yy = vec![0.0; nx];
        for i in 0..nx {
            let mut xi = x[i];
            let mut yi = y[i];
            g_convert(cx, &mut xi, &mut yi, GUnit::User, GUnit::Device, dd)?;
            xx[i] = xi;
            yy[i] = yi;
        }
        g_clip(cx, dd)?;
        let (mut ox, mut oy) = compute_xspline_points(cx, &xx, &yy, &ss, open, rep_ends, dd)?;
        let ans_root = if draw {
            if !ox.is_empty() {
                if open {
                    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                    unsafe { (*gpptr(cx, dd)?).col = border[0] };
                    g_polyline(cx, &ox, &oy, GUnit::Device, dd)?;
                } else {
                    g_polygon(cx, &ox, &oy, GUnit::Device, col[0], border[0], dd)?;
                }
            }
            s.root(cx, cx.nil())
        } else {
            for i in 0..ox.len() {
                g_convert(cx, &mut ox[i], &mut oy[i], GUnit::Device, GUnit::User, dd)?;
            }
            let rx = mk_real_root(cx, s, &ox)?;
            let ry = mk_real_root(cx, s, &oy)?;
            mk_named_list(cx, s, &[(b"x", rx), (b"y", ry)])?
        };
        g_mode(cx, 0, dd)?;
        g_restore_pars(cx, dd)?;
        Ok(ans_root.bind(cx).sexp())
    })
}

pub fn c_clip(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        let x1 = as_real(cx, car_root(cx, s, a).bind(cx));
        if !x1.is_finite() {
            return Err(cx.error("invalid 'x1' argument"));
        }
        a = cdr_root(cx, s, a);
        let x2 = as_real(cx, car_root(cx, s, a).bind(cx));
        if !x2.is_finite() {
            return Err(cx.error("invalid 'x2' argument"));
        }
        a = cdr_root(cx, s, a);
        let y1 = as_real(cx, car_root(cx, s, a).bind(cx));
        if !y1.is_finite() {
            return Err(cx.error("invalid 'y1' argument"));
        }
        a = cdr_root(cx, s, a);
        let y2 = as_real(cx, car_root(cx, s, a).bind(cx));
        if !y2.is_finite() {
            return Err(cx.error("invalid 'y2' argument"));
        }
        g_set_clip_user(cx, x1, x2, y1, y2, dd)?;
        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        unsafe {
            let gp = &mut *gpptr(cx, dd)?;
            gp.oldxpd = gp.xpd;
        }
        Ok(cx.nil().sexp())
    })
}

pub fn c_convert_x(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        let x_r = car_root(cx, s, a);
        if sexp_type(x_r.bind(cx)) != REALSXP {
            return Err(cx.error("invalid 'x' argument"));
        }
        let mut vals = read_f64_vec(cx, x_r)?;
        a = cdr_root(cx, s, a);
        let from_i = as_integer(cx, car_root(cx, s, a).bind(cx));
        if from_i == robigo_heap::NA_INTEGER || !(1..=17).contains(&from_i) {
            return Err(cx.error("invalid 'from' argument"));
        }
        a = cdr_root(cx, s, a);
        let to_i = as_integer(cx, car_root(cx, s, a).bind(cx));
        if to_i == robigo_heap::NA_INTEGER || !(1..=17).contains(&to_i) {
            return Err(cx.error("invalid 'to' argument"));
        }
        let from = GUnit::from_c_int(from_i - 1).unwrap();
        let to = GUnit::from_c_int(to_i - 1).unwrap();
        for v in &mut vals {
            *v = g_convert_x(cx, *v, from, to, dd)?;
        }
        mk_real_vec(cx, &vals)
    })
}

pub fn c_convert_y(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        let x_r = car_root(cx, s, a);
        if sexp_type(x_r.bind(cx)) != REALSXP {
            return Err(cx.error("invalid 'x' argument"));
        }
        let mut vals = read_f64_vec(cx, x_r)?;
        a = cdr_root(cx, s, a);
        let from_i = as_integer(cx, car_root(cx, s, a).bind(cx));
        if from_i == robigo_heap::NA_INTEGER || !(1..=17).contains(&from_i) {
            return Err(cx.error("invalid 'from' argument"));
        }
        a = cdr_root(cx, s, a);
        let to_i = as_integer(cx, car_root(cx, s, a).bind(cx));
        if to_i == robigo_heap::NA_INTEGER || !(1..=17).contains(&to_i) {
            return Err(cx.error("invalid 'to' argument"));
        }
        let from = GUnit::from_c_int(from_i - 1).unwrap();
        let to = GUnit::from_c_int(to_i - 1).unwrap();
        for v in &mut vals {
            *v = g_convert_y(cx, *v, from, to, dd)?;
        }
        mk_real_vec(cx, &vals)
    })
}
