//! Graphics parameters (`par()`, `layout()`, `ProcessInlinePars`).
//!
//! Ported from GNU R 4.6.2 `src/library/graphics/src/{par.c, par-common.c}`.

use super::engine::{
    current_figure_location, g_convert_x_units, g_convert_y_units, g_force_clip, g_map_win2fig, g_recording, g_reset,
    g_setup_axis, r_log10,
};
use super::gpar::{GUnit, MAX_LAYOUT_CELLS, MAX_LAYOUT_COLS, MAX_LAYOUT_ROWS, R_NA_REAL, dpptr, gpptr};
use super::helpers::{
    as_cons, as_integer, as_logical, as_real, car_root, cdr_root, coerce_to_str, col2name_string, mk_int_vec,
    mk_lgl_scalar, mk_real_vec, mk_str_vec, mk_string, read_f64_vec, read_i32_vec, rgb_par3, sexp_type, sym_bytes,
    warn,
};
use crate::graphics::abi::GEDevDesc;
use crate::graphics::devices::current_device_impl;
use crate::graphics::engine::{
    ge_lend_get_impl, ge_lend_par_impl, ge_ljoin_get_impl, ge_ljoin_par_impl, ge_lty_get_impl, ge_lty_par_impl,
    ge_string_to_pch_impl, record_graphic_op_impl,
};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, RResult, Ref, Root, Sexp};
use std::ffi::{CStr, c_char, c_int};

fn par_code(what: &str) -> i32 {
    match what {
        "adj" | "ann" | "bg" | "bty" | "cex" | "cex.axis" | "cex.lab" | "cex.main" | "cex.sub" | "col" | "col.axis"
        | "col.lab" | "col.main" | "col.sub" | "crt" | "csy" | "err" | "family" | "fg" | "font" | "font.axis"
        | "font.lab" | "font.main" | "font.sub" | "lab" | "las" | "lend" | "ljoin" | "lmitre" | "lty" | "lwd"
        | "mgp" | "mkh" | "pch" | "smo" | "srt" | "tck" | "tcl" | "xaxp" | "xaxs" | "xaxt" | "xpd" | "yaxp"
        | "yaxs" | "yaxt" => 0,
        "ask" | "fig" | "fin" | "lheight" | "mai" | "mar" | "mex" | "mfcol" | "mfg" | "mfrow" | "new" | "oma"
        | "omd" | "omi" | "pin" | "plt" | "ps" | "pty" | "usr" | "xlog" | "ylbias" | "ylog" => 1,
        "cin" | "cra" | "csi" | "cxy" | "din" | "page" => 2,
        "gamma" | "type" | "tmag" => -2,
        "asp" | "main" | "sub" | "xlab" | "ylab" | "xlim" | "ylim" => -3,
        _ => -1,
    }
}

fn par_error(cx: &mut Cx, what: &str) -> robigo_rtcore::RError {
    cx.error(&format!("invalid value specified for graphical parameter \"{what}\""))
}

fn length_check(cx: &mut Cx, what: &str, v: Root<'_>, n: usize) -> RResult<()> {
    if v.bind(cx).len().unwrap_or(0) != n {
        return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
    }
    Ok(())
}

fn nonneg_int_check(cx: &mut Cx, x: i32, s: &str) -> RResult<()> {
    if x == robigo_heap::NA_INTEGER || x < 0 {
        return Err(par_error(cx, s));
    }
    Ok(())
}

fn pos_int_check(cx: &mut Cx, x: i32, s: &str) -> RResult<()> {
    if x == robigo_heap::NA_INTEGER || x <= 0 {
        return Err(par_error(cx, s));
    }
    Ok(())
}

fn na_real_check(cx: &mut Cx, x: f64, s: &str) -> RResult<()> {
    if !x.is_finite() {
        return Err(par_error(cx, s));
    }
    Ok(())
}

fn pos_real_check(cx: &mut Cx, x: f64, s: &str) -> RResult<()> {
    if !x.is_finite() || x <= 0.0 {
        return Err(par_error(cx, s));
    }
    Ok(())
}

fn nonneg_real_check(cx: &mut Cx, x: f64, s: &str) -> RResult<()> {
    if !x.is_finite() || x < 0.0 {
        return Err(par_error(cx, s));
    }
    Ok(())
}

fn bounds_check(cx: &mut Cx, x: f64, lo: f64, hi: f64, s: &str) -> RResult<()> {
    if !x.is_finite() || x < lo || x > hi {
        return Err(par_error(cx, s));
    }
    Ok(())
}

fn log_axp_check(cx: &mut Cx, x: i32, s: &str) -> RResult<()> {
    if x == robigo_heap::NA_INTEGER || x == 0 || x > 3 {
        return Err(par_error(cx, s));
    }
    Ok(())
}

fn is_vector_nonempty(cx: &Cx, v: Root<'_>) -> bool {
    let r = v.bind(cx);
    r.len().unwrap_or(0) >= 1
        && matches!(sexp_type(r), LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP | EXPRSXP)
}

fn is_numeric_sexp(cx: &Cx, v: Root<'_>) -> bool {
    matches!(sexp_type(v.bind(cx)), INTSXP | REALSXP | LGLSXP)
}

/// Shared parameter setter (`par-common.c`): when `for_par` is true, writes both `dp` and `gp`;
/// when false (inline), writes only `gp`. Returns `Ok(true)` if handled.
fn specify_common(cx: &mut Cx, what: &str, value: Root<'_>, dd: *mut GEDevDesc, for_par: bool) -> RResult<bool> {
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let bg_default = unsafe { (*dpptr(cx, dd)?).bg };
    macro_rules! set_dev {
        ($field:ident, $val:expr) => {{
            let v = $val;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                (*gpptr(cx, dd)?).$field = v;
                if for_par {
                    (*dpptr(cx, dd)?).$field = v;
                }
            }
        }};
    }

    match what {
        "adj" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            bounds_check(cx, x, 0.0, 1.0, what)?;
            set_dev!(adj, x);
        }
        "ann" => {
            length_check(cx, what, value, 1)?;
            let ix = as_logical(cx, value.bind(cx));
            set_dev!(ann, (ix != 0) as c_int);
        }
        "bg" => {
            if for_par {
                length_check(cx, what, value, 1)?;
            } else if !is_vector_nonempty(cx, value) {
                return Err(par_error(cx, what));
            }
            let c = rgb_par3(cx, value, 0, bg_default)?;
            set_dev!(bg, c);
            if for_par {
                set_dev!(new, 0);
            }
        }
        "bty" => {
            length_check(cx, what, value, 1)?;
            let r = value.bind(cx);
            let Some(sv) = r.as_vector::<Char<'_>>() else {
                return Err(par_error(cx, what));
            };
            let b = sv.get(0).bytes().first().copied().unwrap_or(0);
            match b {
                b'o' | b'O' | b'l' | b'L' | b'7' | b'c' | b'C' | b'[' | b']' | b'u' | b'U' | b'n' => {
                    set_dev!(bty, b as c_char);
                }
                _ => return Err(par_error(cx, what)),
            }
        }
        "cex" => {
            if for_par {
                length_check(cx, what, value, 1)?;
            }
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            if for_par {
                set_dev!(cex, 1.0);
                set_dev!(cexbase, x);
            } else {
                set_dev!(cex, x);
            }
        }
        "cex.main" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            set_dev!(cexmain, x);
        }
        "cex.lab" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            set_dev!(cexlab, x);
        }
        "cex.sub" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            set_dev!(cexsub, x);
        }
        "cex.axis" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            set_dev!(cexaxis, x);
        }
        "col" => {
            if for_par {
                length_check(cx, what, value, 1)?;
            } else if !is_vector_nonempty(cx, value) {
                return Err(par_error(cx, what));
            }
            let c = rgb_par3(cx, value, 0, bg_default)?;
            set_dev!(col, c);
        }
        "col.main" => {
            length_check(cx, what, value, 1)?;
            let c = rgb_par3(cx, value, 0, bg_default)?;
            set_dev!(colmain, c);
        }
        "col.lab" => {
            length_check(cx, what, value, 1)?;
            let c = rgb_par3(cx, value, 0, bg_default)?;
            set_dev!(collab, c);
        }
        "col.sub" => {
            length_check(cx, what, value, 1)?;
            let c = rgb_par3(cx, value, 0, bg_default)?;
            set_dev!(colsub, c);
        }
        "col.axis" => {
            length_check(cx, what, value, 1)?;
            let c = rgb_par3(cx, value, 0, bg_default)?;
            set_dev!(colaxis, c);
        }
        "crt" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            na_real_check(cx, x, what)?;
            set_dev!(crt, x);
        }
        "err" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value.bind(cx));
            if ix == 0 || ix == -1 {
                set_dev!(err, ix);
            } else {
                return Err(par_error(cx, what));
            }
        }
        "family" => {
            let bytes: Vec<u8> = cx.scope(|cx, s| -> RResult<Vec<u8>> {
                let sv_r = coerce_to_str(cx, s, value)?;
                length_check(cx, what, sv_r, 1)?;
                let sv = sv_r.bind(cx).as_vector::<Char<'_>>().expect("str");
                let ch = sv.get(0);
                if ch == cx.na_string() { Ok(Vec::new()) } else { Ok(ch.bytes().to_vec()) }
            })?;
            if bytes.len() > 200 {
                return Err(cx.error("graphical parameter 'family' has a maximum length of 200 bytes"));
            }
            let mut buf = [0 as c_char; 201];
            for (i, &b) in bytes.iter().enumerate() {
                buf[i] = b as c_char;
            }
            set_dev!(family, buf);
        }
        "fg" => {
            length_check(cx, what, value, 1)?;
            let c = rgb_par3(cx, value, 0, bg_default)?;
            if for_par {
                set_dev!(col, c);
            }
            set_dev!(fg, c);
        }
        "font" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value.bind(cx));
            pos_int_check(cx, ix, what)?;
            set_dev!(font, ix);
        }
        "font.main" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value.bind(cx));
            pos_int_check(cx, ix, what)?;
            set_dev!(fontmain, ix);
        }
        "font.lab" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value.bind(cx));
            pos_int_check(cx, ix, what)?;
            set_dev!(fontlab, ix);
        }
        "font.sub" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value.bind(cx));
            pos_int_check(cx, ix, what)?;
            set_dev!(fontsub, ix);
        }
        "font.axis" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value.bind(cx));
            pos_int_check(cx, ix, what)?;
            set_dev!(fontaxis, ix);
        }
        "lab" => {
            let vals = read_i32_vec(cx, value)?;
            if vals.len() != 3 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            pos_int_check(cx, vals[0], what)?;
            pos_int_check(cx, vals[1], what)?;
            nonneg_int_check(cx, vals[2], what)?;
            set_dev!(lab, [vals[0], vals[1], vals[2]]);
        }
        "las" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value.bind(cx));
            if (0..=3).contains(&ix) {
                set_dev!(las, ix);
            } else {
                return Err(par_error(cx, what));
            }
        }
        "lend" => {
            length_check(cx, what, value, 1)?;
            let v = ge_lend_par_impl(cx, value, 0)?;
            set_dev!(lend, v);
        }
        "ljoin" => {
            length_check(cx, what, value, 1)?;
            let v = ge_ljoin_par_impl(cx, value, 0)?;
            set_dev!(ljoin, v);
        }
        "lmitre" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            if x < 1.0 {
                return Err(par_error(cx, what));
            }
            set_dev!(lmitre, x);
        }
        "lty" => {
            if for_par {
                length_check(cx, what, value, 1)?;
            } else if !is_vector_nonempty(cx, value) {
                return Err(par_error(cx, what));
            }
            let v = ge_lty_par_impl(cx, value, 0)?;
            set_dev!(lty, v);
        }
        "lwd" => {
            if for_par {
                length_check(cx, what, value, 1)?;
            } else if !is_vector_nonempty(cx, value) {
                return Err(par_error(cx, what));
            }
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            set_dev!(lwd, x);
        }
        "mgp" => {
            let vals = read_f64_vec(cx, value)?;
            if vals.len() != 3 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            na_real_check(cx, vals[0], what)?;
            na_real_check(cx, vals[1], what)?;
            na_real_check(cx, vals[2], what)?;
            if vals[0] * vals[1] < 0.0 || vals[0] * vals[2] < 0.0 {
                warn(cx, "`mgp[1:3]' are of differing sign")?;
            }
            set_dev!(mgp, [vals[0], vals[1], vals[2]]);
        }
        "mkh" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            set_dev!(mkh, x);
        }
        "pch" => {
            if for_par {
                length_check(cx, what, value, 1)?;
            } else if !is_vector_nonempty(cx, value) {
                return Err(par_error(cx, what));
            }
            let ix = if sexp_type(value.bind(cx)) == STRSXP {
                cx.scope(|cx, s| {
                    let ch = value.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
                    let r = s.root(cx, ch);
                    ge_string_to_pch_impl(cx, r)
                })?
            } else if is_numeric_sexp(cx, value) {
                as_integer(cx, value.bind(cx))
            } else {
                return Err(par_error(cx, what));
            };
            if ix == robigo_heap::NA_INTEGER {
                return Err(par_error(cx, what));
            }
            set_dev!(pch, ix);
        }
        "smo" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            nonneg_real_check(cx, x, what)?;
            set_dev!(smo, x as c_int);
        }
        "srt" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            na_real_check(cx, x, what)?;
            set_dev!(srt, x);
        }
        "tck" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            set_dev!(tck, x);
            if x.is_finite() {
                set_dev!(tcl, R_NA_REAL);
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            } else if !unsafe { (*dpptr(cx, dd)?).tcl }.is_finite() {
                set_dev!(tcl, -0.5);
            }
        }
        "tcl" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            set_dev!(tcl, x);
            if x.is_finite() {
                set_dev!(tck, R_NA_REAL);
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            } else if !unsafe { (*dpptr(cx, dd)?).tck }.is_finite() {
                set_dev!(tck, -0.01);
            }
        }
        "xaxp" => {
            let vals = read_f64_vec(cx, value)?;
            if vals.len() != 3 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            na_real_check(cx, vals[0], what)?;
            na_real_check(cx, vals[1], what)?;
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let xlog = unsafe { (*gpptr(cx, dd)?).xlog != 0 };
            if xlog {
                log_axp_check(cx, vals[2] as i32, what)?;
            } else {
                pos_int_check(cx, vals[2] as i32, what)?;
            }
            set_dev!(xaxp, [vals[0], vals[1], (vals[2] as i32) as f64]);
        }
        "xaxs" => {
            let r = value.bind(cx);
            let Some(sv) = r.as_vector::<Char<'_>>() else {
                return Err(par_error(cx, what));
            };
            if sv.is_empty() {
                return Err(par_error(cx, what));
            }
            let b = sv.get(0).bytes().first().copied().unwrap_or(0);
            if matches!(b, b's' | b'e' | b'i' | b'r' | b'd') {
                set_dev!(xaxs, b as c_char);
            } else {
                return Err(par_error(cx, what));
            }
        }
        "xaxt" => {
            let r = value.bind(cx);
            let Some(sv) = r.as_vector::<Char<'_>>() else {
                return Err(par_error(cx, what));
            };
            if sv.is_empty() {
                return Err(par_error(cx, what));
            }
            let b = sv.get(0).bytes().first().copied().unwrap_or(0);
            if matches!(b, b's' | b'l' | b't' | b'n') {
                set_dev!(xaxt, b as c_char);
            } else {
                return Err(par_error(cx, what));
            }
        }
        "xpd" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value.bind(cx));
            let v = if ix == robigo_heap::NA_INTEGER { 2 } else { (ix != 0) as c_int };
            set_dev!(xpd, v);
        }
        "yaxp" => {
            let vals = read_f64_vec(cx, value)?;
            if vals.len() != 3 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            na_real_check(cx, vals[0], what)?;
            na_real_check(cx, vals[1], what)?;
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let ylog = unsafe { (*gpptr(cx, dd)?).ylog != 0 };
            if ylog {
                log_axp_check(cx, vals[2] as i32, what)?;
            } else {
                pos_int_check(cx, vals[2] as i32, what)?;
            }
            set_dev!(yaxp, [vals[0], vals[1], (vals[2] as i32) as f64]);
        }
        "yaxs" => {
            let r = value.bind(cx);
            let Some(sv) = r.as_vector::<Char<'_>>() else {
                return Err(par_error(cx, what));
            };
            if sv.is_empty() {
                return Err(par_error(cx, what));
            }
            let b = sv.get(0).bytes().first().copied().unwrap_or(0);
            if matches!(b, b's' | b'e' | b'i' | b'r' | b'd') {
                set_dev!(yaxs, b as c_char);
            } else {
                return Err(par_error(cx, what));
            }
        }
        "yaxt" => {
            let r = value.bind(cx);
            let Some(sv) = r.as_vector::<Char<'_>>() else {
                return Err(par_error(cx, what));
            };
            if sv.is_empty() {
                return Err(par_error(cx, what));
            }
            let b = sv.get(0).bytes().first().copied().unwrap_or(0);
            if matches!(b, b's' | b'l' | b't' | b'n') {
                set_dev!(yaxt, b as c_char);
            } else {
                return Err(par_error(cx, what));
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// `par.c:Specify(what, value, dd)`.
fn specify(cx: &mut Cx, what: &str, value: Root<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    if par_code(what) == 2 {
        warn(cx, &format!("graphical parameter \"{what}\" cannot be set"))?;
        return Ok(());
    }
    if specify_common(cx, what, value, dd, true)? {
        return Ok(());
    }
    match what {
        "ask" => {
            length_check(cx, what, value, 1)?;
            let ix = as_logical(cx, value.bind(cx));
            // SAFETY: `dd` is live.
            unsafe {
                (*dd).ask = (ix == 1) as c_int;
            }
        }
        "fig" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            if 0.0 <= v[0] && v[0] < v[1] && v[1] <= 1.0 && 0.0 <= v[2] && v[2] < v[3] && v[3] <= 1.0 {
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let dp = unsafe { &mut *dpptr(cx, dd)? };
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let gp = unsafe { &mut *gpptr(cx, dd)? };
                for p in [&mut *dp, &mut *gp] {
                    p.default_figure = 0;
                    p.f_units = GUnit::Nic;
                    p.numrows = 1;
                    p.numcols = 1;
                    p.heights[0] = 1.0;
                    p.widths[0] = 1.0;
                    p.cm_heights[0] = 0;
                    p.cm_widths[0] = 0;
                    p.order[0] = 1;
                    p.current_figure = 1;
                    p.last_figure = 1;
                    p.rspct = 0;
                    p.fig = [v[0], v[1], v[2], v[3]];
                }
                g_reset(cx, dd)?;
            } else {
                return Err(par_error(cx, what));
            }
        }
        "fin" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 2 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.default_figure = 0;
                p.f_units = GUnit::Inches;
                p.numrows = 1;
                p.numcols = 1;
                p.heights[0] = 1.0;
                p.widths[0] = 1.0;
                p.cm_heights[0] = 0;
                p.cm_widths[0] = 0;
                p.order[0] = 1;
                p.current_figure = 1;
                p.last_figure = 1;
                p.rspct = 0;
                p.fin = [v[0], v[1]];
            }
            g_reset(cx, dd)?;
        }
        "lheight" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                (*dpptr(cx, dd)?).lheight = x;
                (*gpptr(cx, dd)?).lheight = x;
            }
        }
        "mai" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            for &x in &v {
                nonneg_real_check(cx, x, what)?;
            }
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.mai = [v[0], v[1], v[2], v[3]];
                p.m_units = GUnit::Inches;
                p.default_plot = 1;
            }
            g_reset(cx, dd)?;
        }
        "mar" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            for &x in &v {
                nonneg_real_check(cx, x, what)?;
            }
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.mar = [v[0], v[1], v[2], v[3]];
                p.m_units = GUnit::Lines;
                p.default_plot = 1;
            }
            g_reset(cx, dd)?;
        }
        "mex" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            pos_real_check(cx, x, what)?;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                (*dpptr(cx, dd)?).mex = x;
                (*gpptr(cx, dd)?).mex = x;
            }
            g_reset(cx, dd)?;
        }
        "mfrow" | "mfcol" => {
            let v = read_i32_vec(cx, value)?;
            if v.len() != 2 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            pos_int_check(cx, v[0], what)?;
            pos_int_check(cx, v[1], what)?;
            let nrow = v[0];
            let ncol = v[1];
            let mfind = if what == "mfcol" { 1 } else { 0 };
            let cexbase = if nrow > 2 || ncol > 2 {
                0.66
            } else if nrow == 2 && ncol == 2 {
                0.83
            } else {
                1.0
            };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.numrows = nrow;
                p.numcols = ncol;
                p.current_figure = nrow * ncol;
                p.last_figure = nrow * ncol;
                p.default_figure = 1;
                p.layout = 0;
                p.cexbase = cexbase;
                p.mex = 1.0;
                p.mfind = mfind;
            }
            g_reset(cx, dd)?;
        }
        "mfg" => {
            let v = read_i32_vec(cx, value)?;
            if v.len() != 2 && v.len() != 4 {
                return Err(cx.error("parameter \"mfg\" has the wrong length"));
            }
            pos_int_check(cx, v[0], what)?;
            pos_int_check(cx, v[1], what)?;
            let row = v[0];
            let col = v[1];
            let (nrow, ncol, mfind) = {
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let dp = unsafe { &*dpptr(cx, dd)? };
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let gp = unsafe { &*gpptr(cx, dd)? };
                (dp.numrows, dp.numcols, gp.mfind)
            };
            if row <= 0 || row > nrow {
                return Err(cx.error("parameter \"i\" in \"mfg\" is out of range"));
            }
            if col <= 0 || col > ncol {
                return Err(cx.error("parameter \"j\" in \"mfg\" is out of range"));
            }
            if v.len() == 4 {
                pos_int_check(cx, v[2], what)?;
                pos_int_check(cx, v[3], what)?;
                if nrow != v[2] {
                    warn(cx, "value of 'nr' in \"mfg\" is wrong and will be ignored")?;
                }
                if ncol != v[3] {
                    warn(cx, "value of 'nc' in \"mfg\" is wrong and will be ignored")?;
                }
            }
            let cur_fig = if mfind != 0 { (col - 1) * nrow + row } else { (row - 1) * ncol + col };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.last_figure = nrow * ncol;
                p.current_figure = cur_fig;
                p.new = 1;
            }
            g_reset(cx, dd)?;
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            if unsafe { (*(*dd).dev).can_clip != 0 } {
                g_force_clip(cx, dd)?;
            }
        }
        "new" => {
            length_check(cx, what, value, 1)?;
            let ix = as_logical(cx, value.bind(cx));
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let state = unsafe { (*gpptr(cx, dd)?).state };
            if state == 0 {
                if ix != 0 {
                    warn(cx, "calling par(new=TRUE) with no plot")?;
                }
            } else {
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    (*dpptr(cx, dd)?).new = (ix != 0) as c_int;
                    (*gpptr(cx, dd)?).new = (ix != 0) as c_int;
                }
            }
        }
        "oma" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            for &x in &v {
                nonneg_real_check(cx, x, what)?;
            }
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let lf = unsafe { (*gpptr(cx, dd)?).last_figure };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.oma = [v[0], v[1], v[2], v[3]];
                p.o_units = GUnit::Lines;
                p.current_figure = lf;
            }
            g_reset(cx, dd)?;
        }
        "omd" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            for &x in &v {
                bounds_check(cx, x, 0.0, 1.0, what)?;
            }
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let lf = unsafe { (*gpptr(cx, dd)?).last_figure };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.omd = [v[0], v[1], v[2], v[3]];
                p.o_units = GUnit::Ndc;
                p.current_figure = lf;
            }
            g_reset(cx, dd)?;
        }
        "omi" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            for &x in &v {
                nonneg_real_check(cx, x, what)?;
            }
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let lf = unsafe { (*gpptr(cx, dd)?).last_figure };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.omi = [v[0], v[1], v[2], v[3]];
                p.o_units = GUnit::Inches;
                p.current_figure = lf;
            }
            g_reset(cx, dd)?;
        }
        "pin" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 2 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            nonneg_real_check(cx, v[0], what)?;
            nonneg_real_check(cx, v[1], what)?;
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.pin = [v[0], v[1]];
                p.p_units = GUnit::Inches;
                p.default_plot = 0;
            }
            g_reset(cx, dd)?;
        }
        "plt" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            for &x in &v {
                nonneg_real_check(cx, x, what)?;
            }
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                p.plt = [v[0], v[1], v[2], v[3]];
                p.p_units = GUnit::Nfc;
                p.default_plot = 0;
            }
            g_reset(cx, dd)?;
        }
        "ps" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value.bind(cx));
            nonneg_int_check(cx, ix, what)?;
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                (*dpptr(cx, dd)?).ps = ix as f64;
                (*gpptr(cx, dd)?).ps = ix as f64;
            }
        }
        "pty" => {
            let r = value.bind(cx);
            let Some(sv) = r.as_vector::<Char<'_>>() else {
                return Err(par_error(cx, what));
            };
            if sv.is_empty() {
                return Err(par_error(cx, what));
            }
            let b = sv.get(0).bytes().first().copied().unwrap_or(0);
            if b == b'm' || b == b's' {
                // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
                unsafe {
                    (*dpptr(cx, dd)?).pty = b as c_char;
                    (*gpptr(cx, dd)?).pty = b as c_char;
                    (*dpptr(cx, dd)?).default_plot = 1;
                    (*gpptr(cx, dd)?).default_plot = 1;
                }
            } else {
                return Err(par_error(cx, what));
            }
        }
        "usr" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            for &x in &v {
                na_real_check(cx, x, what)?;
            }
            if v[0] == v[1] || v[2] == v[3] {
                return Err(par_error(cx, what));
            }
            let (xlog, ylog) = {
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                let gp = unsafe { &*gpptr(cx, dd)? };
                (gp.xlog != 0, gp.ylog != 0)
            };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let dp = unsafe { &mut *dpptr(cx, dd)? };
            // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
            let gp = unsafe { &mut *gpptr(cx, dd)? };
            for p in [&mut *dp, &mut *gp] {
                if xlog {
                    p.logusr[0] = v[0];
                    p.logusr[1] = v[1];
                    p.usr[0] = 10.0f64.powf(v[0]);
                    p.usr[1] = 10.0f64.powf(v[1]);
                } else {
                    p.usr[0] = v[0];
                    p.usr[1] = v[1];
                    p.logusr[0] = r_log10(v[0]);
                    p.logusr[1] = r_log10(v[1]);
                }
                if ylog {
                    p.logusr[2] = v[2];
                    p.logusr[3] = v[3];
                    p.usr[2] = 10.0f64.powf(v[2]);
                    p.usr[3] = 10.0f64.powf(v[3]);
                } else {
                    p.usr[2] = v[2];
                    p.usr[3] = v[3];
                    p.logusr[2] = r_log10(v[2]);
                    p.logusr[3] = r_log10(v[3]);
                }
            }
            g_map_win2fig(cx, dd)?;
            g_setup_axis(cx, 1, dd)?;
            g_setup_axis(cx, 2, dd)?;
        }
        "xlog" => {
            length_check(cx, what, value, 1)?;
            let ix = as_logical(cx, value.bind(cx));
            if ix == robigo_heap::NA_INTEGER {
                return Err(par_error(cx, what));
            }
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                (*dpptr(cx, dd)?).xlog = (ix != 0) as c_int;
                (*gpptr(cx, dd)?).xlog = (ix != 0) as c_int;
            }
        }
        "ylog" => {
            length_check(cx, what, value, 1)?;
            let ix = as_logical(cx, value.bind(cx));
            if ix == robigo_heap::NA_INTEGER {
                return Err(par_error(cx, what));
            }
            // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
            unsafe {
                (*dpptr(cx, dd)?).ylog = (ix != 0) as c_int;
                (*gpptr(cx, dd)?).ylog = (ix != 0) as c_int;
            }
        }
        "ylbias" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value.bind(cx));
            // SAFETY: `dd` and `dd->dev` are live.
            unsafe {
                (*(*dd).dev).y_line_bias = x;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `par.c:Specify2(what, value, dd)` for inline parameters.
fn specify2(cx: &mut Cx, what: &str, value: Root<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    let ptype = par_code(what);
    if ptype == 1 || ptype == -3 {
        return Ok(());
    }
    if ptype == -2 {
        warn(cx, &format!("graphical parameter \"{what}\" is obsolete"))?;
        return Ok(());
    }
    if ptype < 0 {
        warn(cx, &format!("\"{what}\" is not a graphical parameter"))?;
        return Ok(());
    }
    if ptype == 2 {
        warn(cx, &format!("graphical parameter \"{what}\" cannot be set"))?;
        return Ok(());
    }
    let _ = specify_common(cx, what, value, dd, false)?;
    Ok(())
}

/// `par.c:Query(what, dd)`.
fn query(cx: &mut Cx, what: &str, dd: *mut GEDevDesc) -> RResult<Sexp> {
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let dp = unsafe { *dpptr(cx, dd)? };
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let gp = unsafe { *gpptr(cx, dd)? };
    // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
    let dev = unsafe { &*(*dd).dev };
    match what {
        "adj" => mk_real_vec(cx, &[dp.adj]),
        "ann" => mk_lgl_scalar(cx, dp.ann),
        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        "ask" => mk_lgl_scalar(cx, unsafe { (*dd).ask }),
        "bg" => {
            let name = col2name_string(cx, dp.bg)?;
            mk_string(cx, name.as_bytes())
        }
        "bty" => mk_string(cx, &[dp.bty as u8]),
        "cex" => mk_real_vec(cx, &[dp.cexbase]),
        "cex.main" => mk_real_vec(cx, &[dp.cexmain]),
        "cex.lab" => mk_real_vec(cx, &[dp.cexlab]),
        "cex.sub" => mk_real_vec(cx, &[dp.cexsub]),
        "cex.axis" => mk_real_vec(cx, &[dp.cexaxis]),
        "cin" => mk_real_vec(cx, &[dev.cra[0] * dev.ipr[0], dev.cra[1] * dev.ipr[1]]),
        "col" => {
            let name = col2name_string(cx, dp.col)?;
            mk_string(cx, name.as_bytes())
        }
        "col.main" => {
            let name = col2name_string(cx, dp.colmain)?;
            mk_string(cx, name.as_bytes())
        }
        "col.lab" => {
            let name = col2name_string(cx, dp.collab)?;
            mk_string(cx, name.as_bytes())
        }
        "col.sub" => {
            let name = col2name_string(cx, dp.colsub)?;
            mk_string(cx, name.as_bytes())
        }
        "col.axis" => {
            let name = col2name_string(cx, dp.colaxis)?;
            mk_string(cx, name.as_bytes())
        }
        "cra" => mk_real_vec(cx, &[dev.cra[0], dev.cra[1]]),
        "crt" => mk_real_vec(cx, &[dp.crt]),
        "csi" => {
            let v = g_convert_y_units(cx, 1.0, GUnit::Chars, GUnit::Inches, dd)?;
            mk_real_vec(cx, &[v])
        }
        "cxy" => {
            let w = g_convert_x_units(cx, 1.0, GUnit::Chars, GUnit::User, dd)?;
            let h = g_convert_y_units(cx, 1.0, GUnit::Chars, GUnit::User, dd)?;
            mk_real_vec(cx, &[w, h])
        }
        "din" => {
            let w = g_convert_x_units(cx, 1.0, GUnit::Ndc, GUnit::Inches, dd)?;
            let h = g_convert_y_units(cx, 1.0, GUnit::Ndc, GUnit::Inches, dd)?;
            mk_real_vec(cx, &[w, h])
        }
        "err" => mk_int_vec(cx, &[dp.err]),
        "family" => {
            // SAFETY: `dp.family` is NUL-terminated.
            let s = unsafe { CStr::from_ptr(dp.family.as_ptr()) };
            mk_string(cx, s.to_bytes())
        }
        "fg" => {
            let name = col2name_string(cx, dp.fg)?;
            mk_string(cx, name.as_bytes())
        }
        "fig" => mk_real_vec(cx, &dp.fig),
        "fin" => mk_real_vec(cx, &dp.fin),
        "font" => mk_int_vec(cx, &[dp.font]),
        "font.main" => mk_int_vec(cx, &[dp.fontmain]),
        "font.lab" => mk_int_vec(cx, &[dp.fontlab]),
        "font.sub" => mk_int_vec(cx, &[dp.fontsub]),
        "font.axis" => mk_int_vec(cx, &[dp.fontaxis]),
        "lab" => mk_int_vec(cx, &dp.lab),
        "las" => mk_int_vec(cx, &[dp.las]),
        "lend" => ge_lend_get_impl(cx, dp.lend),
        "lheight" => mk_real_vec(cx, &[dp.lheight]),
        "ljoin" => ge_ljoin_get_impl(cx, dp.ljoin),
        "lmitre" => mk_real_vec(cx, &[dp.lmitre]),
        "lty" => ge_lty_get_impl(cx, dp.lty),
        "lwd" => mk_real_vec(cx, &[dp.lwd]),
        "mai" => mk_real_vec(cx, &dp.mai),
        "mar" => mk_real_vec(cx, &dp.mar),
        "mex" => mk_real_vec(cx, &[dp.mex]),
        "mfrow" | "mfcol" => mk_int_vec(cx, &[dp.numrows, dp.numcols]),
        "mfg" => {
            let (row, col) = current_figure_location(cx, dd)?;
            mk_int_vec(cx, &[row + 1, col + 1, dp.numrows, dp.numcols])
        }
        "mgp" => mk_real_vec(cx, &dp.mgp),
        "mkh" => mk_real_vec(cx, &[dp.mkh]),
        "new" => mk_lgl_scalar(cx, dp.new),
        "oma" => mk_real_vec(cx, &dp.oma),
        "omd" => mk_real_vec(cx, &dp.omd),
        "omi" => mk_real_vec(cx, &dp.omi),
        "page" => {
            let p = if dp.new != 0 { dp.state == 0 } else { dp.current_figure >= dp.last_figure };
            mk_lgl_scalar(cx, p as i32)
        }
        "pch" => {
            let val = dp.pch;
            if (32..=127).contains(&val) { mk_string(cx, &[val as u8]) } else { mk_int_vec(cx, &[val]) }
        }
        "pin" => mk_real_vec(cx, &dp.pin),
        "plt" => mk_real_vec(cx, &dp.plt),
        "ps" => mk_int_vec(cx, &[(dp.ps * dp.scale) as i32]),
        "pty" => mk_string(cx, &[dp.pty as u8]),
        "smo" => mk_real_vec(cx, &[dp.smo as f64]),
        "srt" => mk_real_vec(cx, &[dp.srt]),
        "tck" => mk_real_vec(cx, &[dp.tck]),
        "tcl" => mk_real_vec(cx, &[dp.tcl]),
        "usr" => {
            let u0 = if gp.xlog != 0 { gp.logusr[0] } else { dp.usr[0] };
            let u1 = if gp.xlog != 0 { gp.logusr[1] } else { dp.usr[1] };
            let u2 = if gp.ylog != 0 { gp.logusr[2] } else { dp.usr[2] };
            let u3 = if gp.ylog != 0 { gp.logusr[3] } else { dp.usr[3] };
            mk_real_vec(cx, &[u0, u1, u2, u3])
        }
        "xaxp" => mk_real_vec(cx, &dp.xaxp),
        "xaxs" => mk_string(cx, &[dp.xaxs as u8]),
        "xaxt" => mk_string(cx, &[dp.xaxt as u8]),
        "xlog" => mk_lgl_scalar(cx, dp.xlog),
        "xpd" => mk_lgl_scalar(cx, if dp.xpd == 2 { robigo_heap::NA_INTEGER } else { dp.xpd }),
        "yaxp" => mk_real_vec(cx, &dp.yaxp),
        "yaxs" => mk_string(cx, &[dp.yaxs as u8]),
        "yaxt" => mk_string(cx, &[dp.yaxt as u8]),
        "ylbias" => mk_real_vec(cx, &[dev.y_line_bias]),
        "ylog" => mk_lgl_scalar(cx, dp.ylog),
        _ => {
            if par_code(what) == -2 {
                warn(cx, &format!("graphical parameter \"{what}\" is obsolete"))?;
            } else {
                warn(cx, &format!("\"{what}\" is not a graphical parameter"))?;
            }
            Ok(cx.nil().sexp())
        }
    }
}

/// `par.c:C_par(call, op, args, rho)`.
// R: par.c:C_par
pub fn c_par(cx: &mut Cx, call: Root<'_>, op: Root<'_>, args: Root<'_>, _rho: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let rest = cdr_root(cx, s, args);
        let par_list = car_root(cx, s, rest);
        if sexp_type(par_list.bind(cx)) != VECSXP {
            return Err(cx.error("invalid argument passed to par()"));
        }
        let nargs = par_list.bind(cx).len().unwrap_or(0);
        let oldnames_ref = robigo_rtbuiltins::attrib::names(par_list.bind(cx)).unwrap_or_else(|| cx.nil());
        let oldnames = s.root(cx, oldnames_ref);

        let mut out_vals: Vec<Root<'_>> = Vec::with_capacity(nargs);
        let mut out_names: Vec<Vec<u8>> = Vec::with_capacity(nargs);

        let mut new_spec = false;
        for i in 0..nargs {
            let tag_bytes: Option<Vec<u8>> = oldnames
                .bind(cx)
                .as_vector::<Char<'_>>()
                .and_then(|sv| (i < sv.len()).then(|| sv.get(i).bytes().to_vec()));
            let val_r = s.root(cx, par_list.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));

            if let Some(tb) = tag_bytes
                && !tb.is_empty()
            {
                new_spec = true;
                let what = String::from_utf8_lossy(&tb).into_owned();
                let q = query(cx, &what, dd)?;
                // SAFETY: freshly allocated live SEXP of this isolate.
                let qr = s.root(cx, unsafe { Ref::from_sexp(q, cx) });
                out_vals.push(qr);
                out_names.push(tb);
                specify(cx, &what, val_r, dd)?;
            } else if let Some(sv) = val_r.bind(cx).as_vector::<Char<'_>>()
                && !sv.is_empty()
            {
                let tb = sv.get(0).bytes().to_vec();
                if !tb.is_empty() {
                    let what = String::from_utf8_lossy(&tb).into_owned();
                    let q = query(cx, &what, dd)?;
                    // SAFETY: freshly allocated live SEXP of this isolate.
                    let qr = s.root(cx, unsafe { Ref::from_sexp(q, cx) });
                    out_vals.push(qr);
                    out_names.push(tb);
                } else {
                    out_vals.push(s.root(cx, cx.nil()));
                    out_names.push(Vec::new());
                }
            } else {
                warn(cx, &format!("argument {} does not name a graphical parameter", i + 1))?;
                out_vals.push(s.root(cx, cx.nil()));
                out_names.push(Vec::new());
            }
        }
        let value = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut lv = cx.alloc_vector::<Ref<'_>>(out_vals.len())?;
                for (i, r) in out_vals.iter().enumerate() {
                    lv.set(i, r.bind(cx));
                }
                Ok(lv.finish().into())
            })
        })?;
        let name_opts: Vec<Option<&[u8]>> = out_names.iter().map(|b| Some(b.as_slice())).collect();
        let newnames = mk_str_vec(cx, s, &name_opts)?;
        robigo_rtbuiltins::attrib::set::set_attrib(cx, value, b"names", newnames)?;
        if new_spec && g_recording(cx, call, dd) {
            record_graphic_op_impl(cx, op, args, dd)?;
        }
        Ok(value.bind(cx).sexp())
    })
}

/// `par.c:C_layout(args)`.
// R: par.c:C_layout
pub fn c_layout(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = current_device_impl(cx)?;
    cx.scope(|cx, s| {
        let mut a = cdr_root(cx, s, args);
        let nrow = read_i32_vec(cx, car_root(cx, s, a))?[0];
        if nrow as usize > MAX_LAYOUT_ROWS {
            return Err(cx.error(&format!("too many rows in layout, limit {MAX_LAYOUT_ROWS}")));
        }
        a = cdr_root(cx, s, a);
        let ncol = read_i32_vec(cx, car_root(cx, s, a))?[0];
        if ncol as usize > MAX_LAYOUT_COLS {
            return Err(cx.error(&format!("too many columns in layout, limit {MAX_LAYOUT_COLS}")));
        }
        if (nrow as usize).saturating_mul(ncol as usize) > MAX_LAYOUT_CELLS {
            return Err(cx.error(&format!("too many cells in layout, limit {MAX_LAYOUT_CELLS}")));
        }
        a = cdr_root(cx, s, a);
        let mat = read_i32_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let nfig = read_i32_vec(cx, car_root(cx, s, a))?[0];
        a = cdr_root(cx, s, a);
        let widths = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let heights = read_f64_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let cm_w = read_i32_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let cm_h = read_i32_vec(cx, car_root(cx, s, a))?;
        a = cdr_root(cx, s, a);
        let rspct = read_i32_vec(cx, car_root(cx, s, a))?[0];
        a = cdr_root(cx, s, a);
        let rmat = read_i32_vec(cx, car_root(cx, s, a))?;

        let cexbase = if nrow > 2 || ncol > 2 {
            0.66
        } else if nrow == 2 && ncol == 2 {
            0.83
        } else {
            1.0
        };

        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let dp = unsafe { &mut *dpptr(cx, dd)? };
        // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
        let gp = unsafe { &mut *gpptr(cx, dd)? };
        let nr = nrow.max(0) as usize;
        let nc = ncol.max(0) as usize;
        for p in [&mut *dp, &mut *gp] {
            p.numrows = nrow;
            p.numcols = ncol;
            for i in 0..(nr * nc).min(mat.len()) {
                p.order[i] = mat[i] as u16;
            }
            p.current_figure = nfig;
            p.last_figure = nfig;
            let nw = nc.min(widths.len());
            p.widths[..nw].copy_from_slice(&widths[..nw]);
            let nh = nr.min(heights.len());
            p.heights[..nh].copy_from_slice(&heights[..nh]);
            for j in 0..nc {
                p.cm_widths[j] = 0;
            }
            for &idx in &cm_w {
                if idx >= 1 && (idx as usize) <= nc {
                    p.cm_widths[(idx - 1) as usize] = 1;
                }
            }
            for i in 0..nr {
                p.cm_heights[i] = 0;
            }
            for &idx in &cm_h {
                if idx >= 1 && (idx as usize) <= nr {
                    p.cm_heights[(idx - 1) as usize] = 1;
                }
            }
            p.rspct = rspct;
            for i in 0..(nr * nc).min(rmat.len()) {
                p.respect[i] = rmat[i] as u8;
            }
            p.cexbase = cexbase;
            p.mex = 1.0;
            p.default_figure = 1;
            p.layout = 1;
        }
        g_reset(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

/// `par.c:ProcessInlinePars(SEXP s, pGEDevDesc dd)`.
// R: par.c:ProcessInlinePars
pub fn process_inline_pars(cx: &mut Cx, list: Root<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    cx.scope(|cx, s| {
        let mut cur = s.root(cx, list.bind(cx));
        while let Some(c) = as_cons(cur.bind(cx)) {
            let (car, tag_opt, next) =
                (s.root(cx, c.car()), sym_bytes(cx, c.tag()).map(|b| b.to_vec()), s.root(cx, c.cdr()));
            // R: par.c:ProcessInlinePars uses `isList(CAR(s))` which is true for
            // both `LISTSXP` and `NILSXP` (skipping `NULL` inline par values such
            // as `yaxs = pars$yaxs` when `pars$yaxs` is `NULL`).
            let car_type = sexp_type(car.bind(cx));
            if car_type == LISTSXP {
                process_inline_pars(cx, car, dd)?;
            } else if car_type == NILSXP {
                // no-op: `ProcessInlinePars(R_NilValue, dd)`
            } else if let Some(tb) = tag_opt {
                let what = String::from_utf8_lossy(&tb).into_owned();
                specify2(cx, &what, car, dd)?;
            }
            cur = next;
        }
        Ok(())
    })
}
