//! Graphics parameters (`par()`, `layout()`, `ProcessInlinePars`).
//!
//! Ported from GNU R 4.6.2 `src/library/graphics/src/{par.c, par-common.c}`.

use super::engine::{
    current_figure_location, g_convert_x_units, g_convert_y_units, g_force_clip, g_map_win2fig, g_recording, g_reset,
    g_setup_axis, r_log10,
};
use super::gpar::{
    GUnit, MAX_LAYOUT_CELLS, MAX_LAYOUT_COLS, MAX_LAYOUT_ROWS, R_NA_REAL, with_bss, with_dp, with_dp_gp_mut, with_gp,
};
use super::helpers::{
    as_cons, as_integer, as_logical, as_real, car_root, cdr_root, coerce_to_str, col2name_string, mk_int_root,
    mk_lgl_root, mk_real_root, mk_str_vec, mk_string_root, read_f64_vec, read_i32_vec, rgb_par3, sexp_type, sym_bytes,
    warn,
};
use crate::ge::{GeDevice, ge_host};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Lgl, RResult, Ref, Root, Scope, Sexp};
use std::ffi::{c_char, c_int};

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
fn specify_common(cx: &mut Cx, what: &str, value: Root<'_>, dd: GeDevice, for_par: bool) -> RResult<bool> {
    let bg_default = with_dp(cx, dd, |dp| dp.bg)?;
    macro_rules! set_dev {
        ($field:ident, $val:expr) => {{
            let v = $val;
            with_dp_gp_mut(cx, dd, |dp, gp| {
                gp.$field = v;
                if for_par {
                    dp.$field = v;
                }
            })?;
        }};
    }

    match what {
        "adj" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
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
            let x = as_real(cx, value)?;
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
            let x = as_real(cx, value)?;
            pos_real_check(cx, x, what)?;
            set_dev!(cexmain, x);
        }
        "cex.lab" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
            pos_real_check(cx, x, what)?;
            set_dev!(cexlab, x);
        }
        "cex.sub" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
            pos_real_check(cx, x, what)?;
            set_dev!(cexsub, x);
        }
        "cex.axis" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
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
            let x = as_real(cx, value)?;
            na_real_check(cx, x, what)?;
            set_dev!(crt, x);
        }
        "err" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value)?;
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
            let ix = as_integer(cx, value)?;
            pos_int_check(cx, ix, what)?;
            set_dev!(font, ix);
        }
        "font.main" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value)?;
            pos_int_check(cx, ix, what)?;
            set_dev!(fontmain, ix);
        }
        "font.lab" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value)?;
            pos_int_check(cx, ix, what)?;
            set_dev!(fontlab, ix);
        }
        "font.sub" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value)?;
            pos_int_check(cx, ix, what)?;
            set_dev!(fontsub, ix);
        }
        "font.axis" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value)?;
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
            let ix = as_integer(cx, value)?;
            if (0..=3).contains(&ix) {
                set_dev!(las, ix);
            } else {
                return Err(par_error(cx, what));
            }
        }
        "lend" => {
            length_check(cx, what, value, 1)?;
            let v = ge_host(cx).ge_lend_par(cx, value, 0)?;
            set_dev!(lend, v);
        }
        "ljoin" => {
            length_check(cx, what, value, 1)?;
            let v = ge_host(cx).ge_ljoin_par(cx, value, 0)?;
            set_dev!(ljoin, v);
        }
        "lmitre" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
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
            let v = ge_host(cx).ge_lty_par(cx, value, 0)?;
            set_dev!(lty, v);
        }
        "lwd" => {
            if for_par {
                length_check(cx, what, value, 1)?;
            } else if !is_vector_nonempty(cx, value) {
                return Err(par_error(cx, what));
            }
            let x = as_real(cx, value)?;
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
            let x = as_real(cx, value)?;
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
                    ge_host(cx).ge_string_to_pch(cx, r)
                })?
            } else if is_numeric_sexp(cx, value) {
                as_integer(cx, value)?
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
            let x = as_real(cx, value)?;
            nonneg_real_check(cx, x, what)?;
            set_dev!(smo, x as c_int);
        }
        "srt" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
            na_real_check(cx, x, what)?;
            set_dev!(srt, x);
        }
        "tck" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
            set_dev!(tck, x);
            if x.is_finite() {
                set_dev!(tcl, R_NA_REAL);
            } else if !with_dp(cx, dd, |dp| dp.tcl)?.is_finite() {
                set_dev!(tcl, -0.5);
            }
        }
        "tcl" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
            set_dev!(tcl, x);
            if x.is_finite() {
                set_dev!(tck, R_NA_REAL);
            } else if !with_dp(cx, dd, |dp| dp.tck)?.is_finite() {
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
            let xlog = with_gp(cx, dd, |gp| gp.xlog != 0)?;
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
            let ix = as_integer(cx, value)?;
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
            let ylog = with_gp(cx, dd, |gp| gp.ylog != 0)?;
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
fn specify(cx: &mut Cx, what: &str, value: Root<'_>, dd: GeDevice) -> RResult<()> {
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
            ge_host(cx).set_dev_ask(cx, dd, ix == 1);
        }
        "fig" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            if 0.0 <= v[0] && v[0] < v[1] && v[1] <= 1.0 && 0.0 <= v[2] && v[2] < v[3] && v[3] <= 1.0 {
                with_dp_gp_mut(cx, dd, |dp, gp| {
                    for p in [dp, gp] {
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
                })?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                for p in [dp, gp] {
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
            })?;
            g_reset(cx, dd)?;
        }
        "lheight" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
            pos_real_check(cx, x, what)?;
            with_dp_gp_mut(cx, dd, |dp, gp| {
                dp.lheight = x;
                gp.lheight = x;
            })?;
        }
        "mai" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 4 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            for &x in &v {
                nonneg_real_check(cx, x, what)?;
            }
            with_dp_gp_mut(cx, dd, |dp, gp| {
                for p in [dp, gp] {
                    p.mai = [v[0], v[1], v[2], v[3]];
                    p.m_units = GUnit::Inches;
                    p.default_plot = 1;
                }
            })?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                for p in [dp, gp] {
                    p.mar = [v[0], v[1], v[2], v[3]];
                    p.m_units = GUnit::Lines;
                    p.default_plot = 1;
                }
            })?;
            g_reset(cx, dd)?;
        }
        "mex" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
            pos_real_check(cx, x, what)?;
            with_dp_gp_mut(cx, dd, |dp, gp| {
                dp.mex = x;
                gp.mex = x;
            })?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                for p in [dp, gp] {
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
            })?;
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
            let (nrow, ncol, mfind) = with_bss(cx, dd, |bss| (bss.dp.numrows, bss.dp.numcols, bss.gp.mfind))?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                for p in [dp, gp] {
                    p.last_figure = nrow * ncol;
                    p.current_figure = cur_fig;
                    p.new = 1;
                }
            })?;
            g_reset(cx, dd)?;
            if ge_host(cx).dev_metrics(cx, dd).can_clip {
                g_force_clip(cx, dd)?;
            }
        }
        "new" => {
            length_check(cx, what, value, 1)?;
            let ix = as_logical(cx, value.bind(cx));
            let state = with_gp(cx, dd, |gp| gp.state)?;
            if state == 0 {
                if ix != 0 {
                    warn(cx, "calling par(new=TRUE) with no plot")?;
                }
            } else {
                with_dp_gp_mut(cx, dd, |dp, gp| {
                    dp.new = (ix != 0) as c_int;
                    gp.new = (ix != 0) as c_int;
                })?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                let lf = gp.last_figure;
                for p in [dp, gp] {
                    p.oma = [v[0], v[1], v[2], v[3]];
                    p.o_units = GUnit::Lines;
                    p.current_figure = lf;
                }
            })?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                let lf = gp.last_figure;
                for p in [dp, gp] {
                    p.omd = [v[0], v[1], v[2], v[3]];
                    p.o_units = GUnit::Ndc;
                    p.current_figure = lf;
                }
            })?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                let lf = gp.last_figure;
                for p in [dp, gp] {
                    p.omi = [v[0], v[1], v[2], v[3]];
                    p.o_units = GUnit::Inches;
                    p.current_figure = lf;
                }
            })?;
            g_reset(cx, dd)?;
        }
        "pin" => {
            let v = read_f64_vec(cx, value)?;
            if v.len() != 2 {
                return Err(cx.error(&format!("graphical parameter \"{what}\" has the wrong length")));
            }
            nonneg_real_check(cx, v[0], what)?;
            nonneg_real_check(cx, v[1], what)?;
            with_dp_gp_mut(cx, dd, |dp, gp| {
                for p in [dp, gp] {
                    p.pin = [v[0], v[1]];
                    p.p_units = GUnit::Inches;
                    p.default_plot = 0;
                }
            })?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                for p in [dp, gp] {
                    p.plt = [v[0], v[1], v[2], v[3]];
                    p.p_units = GUnit::Nfc;
                    p.default_plot = 0;
                }
            })?;
            g_reset(cx, dd)?;
        }
        "ps" => {
            length_check(cx, what, value, 1)?;
            let ix = as_integer(cx, value)?;
            nonneg_int_check(cx, ix, what)?;
            with_dp_gp_mut(cx, dd, |dp, gp| {
                dp.ps = ix as f64;
                gp.ps = ix as f64;
            })?;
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
                with_dp_gp_mut(cx, dd, |dp, gp| {
                    dp.pty = b as c_char;
                    gp.pty = b as c_char;
                    dp.default_plot = 1;
                    gp.default_plot = 1;
                })?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                let xlog = gp.xlog != 0;
                let ylog = gp.ylog != 0;
                for p in [dp, gp] {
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
            })?;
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
            with_dp_gp_mut(cx, dd, |dp, gp| {
                dp.xlog = (ix != 0) as c_int;
                gp.xlog = (ix != 0) as c_int;
            })?;
        }
        "ylog" => {
            length_check(cx, what, value, 1)?;
            let ix = as_logical(cx, value.bind(cx));
            if ix == robigo_heap::NA_INTEGER {
                return Err(par_error(cx, what));
            }
            with_dp_gp_mut(cx, dd, |dp, gp| {
                dp.ylog = (ix != 0) as c_int;
                gp.ylog = (ix != 0) as c_int;
            })?;
        }
        "ylbias" => {
            length_check(cx, what, value, 1)?;
            let x = as_real(cx, value)?;
            ge_host(cx).set_dev_y_line_bias(cx, dd, x);
        }
        _ => {}
    }
    Ok(())
}

/// `par.c:Specify2(what, value, dd)` for inline parameters.
fn specify2(cx: &mut Cx, what: &str, value: Root<'_>, dd: GeDevice) -> RResult<()> {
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
fn query<'s>(cx: &mut Cx, s: Scope<'s>, what: &str, dd: GeDevice) -> RResult<Root<'s>> {
    let dev = ge_host(cx).dev_metrics(cx, dd);
    match what {
        "adj" => {
            let v = with_dp(cx, dd, |dp| dp.adj)?;
            mk_real_root(cx, s, &[v])
        }
        "ann" => {
            let v = with_dp(cx, dd, |dp| dp.ann)?;
            mk_lgl_root(cx, s, &[Lgl(v)])
        }
        "ask" => mk_lgl_root(cx, s, &[Lgl(dev.ask as i32)]),
        "bg" => {
            let c = with_dp(cx, dd, |dp| dp.bg)?;
            let name = col2name_string(cx, c)?;
            mk_string_root(cx, s, name.as_bytes())
        }
        "bty" => {
            let v = with_dp(cx, dd, |dp| dp.bty as u8)?;
            mk_string_root(cx, s, &[v])
        }
        "cex" => {
            let v = with_dp(cx, dd, |dp| dp.cexbase)?;
            mk_real_root(cx, s, &[v])
        }
        "cex.main" => {
            let v = with_dp(cx, dd, |dp| dp.cexmain)?;
            mk_real_root(cx, s, &[v])
        }
        "cex.lab" => {
            let v = with_dp(cx, dd, |dp| dp.cexlab)?;
            mk_real_root(cx, s, &[v])
        }
        "cex.sub" => {
            let v = with_dp(cx, dd, |dp| dp.cexsub)?;
            mk_real_root(cx, s, &[v])
        }
        "cex.axis" => {
            let v = with_dp(cx, dd, |dp| dp.cexaxis)?;
            mk_real_root(cx, s, &[v])
        }
        "cin" => mk_real_root(cx, s, &[dev.cra[0] * dev.ipr[0], dev.cra[1] * dev.ipr[1]]),
        "col" => {
            let c = with_dp(cx, dd, |dp| dp.col)?;
            let name = col2name_string(cx, c)?;
            mk_string_root(cx, s, name.as_bytes())
        }
        "col.main" => {
            let c = with_dp(cx, dd, |dp| dp.colmain)?;
            let name = col2name_string(cx, c)?;
            mk_string_root(cx, s, name.as_bytes())
        }
        "col.lab" => {
            let c = with_dp(cx, dd, |dp| dp.collab)?;
            let name = col2name_string(cx, c)?;
            mk_string_root(cx, s, name.as_bytes())
        }
        "col.sub" => {
            let c = with_dp(cx, dd, |dp| dp.colsub)?;
            let name = col2name_string(cx, c)?;
            mk_string_root(cx, s, name.as_bytes())
        }
        "col.axis" => {
            let c = with_dp(cx, dd, |dp| dp.colaxis)?;
            let name = col2name_string(cx, c)?;
            mk_string_root(cx, s, name.as_bytes())
        }
        "cra" => mk_real_root(cx, s, &[dev.cra[0], dev.cra[1]]),
        "crt" => {
            let v = with_dp(cx, dd, |dp| dp.crt)?;
            mk_real_root(cx, s, &[v])
        }
        "csi" => {
            let v = g_convert_y_units(cx, 1.0, GUnit::Chars, GUnit::Inches, dd)?;
            mk_real_root(cx, s, &[v])
        }
        "cxy" => {
            let w = g_convert_x_units(cx, 1.0, GUnit::Chars, GUnit::User, dd)?;
            let h = g_convert_y_units(cx, 1.0, GUnit::Chars, GUnit::User, dd)?;
            mk_real_root(cx, s, &[w, h])
        }
        "din" => {
            let w = g_convert_x_units(cx, 1.0, GUnit::Ndc, GUnit::Inches, dd)?;
            let h = g_convert_y_units(cx, 1.0, GUnit::Ndc, GUnit::Inches, dd)?;
            mk_real_root(cx, s, &[w, h])
        }
        "err" => {
            let v = with_dp(cx, dd, |dp| dp.err)?;
            mk_int_root(cx, s, &[v])
        }
        "family" => {
            let bytes: Vec<u8> =
                with_dp(cx, dd, |dp| dp.family.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect())?;
            mk_string_root(cx, s, &bytes)
        }
        "fg" => {
            let c = with_dp(cx, dd, |dp| dp.fg)?;
            let name = col2name_string(cx, c)?;
            mk_string_root(cx, s, name.as_bytes())
        }
        "fig" => {
            let v = with_dp(cx, dd, |dp| dp.fig)?;
            mk_real_root(cx, s, &v)
        }
        "fin" => {
            let v = with_dp(cx, dd, |dp| dp.fin)?;
            mk_real_root(cx, s, &v)
        }
        "font" => {
            let v = with_dp(cx, dd, |dp| dp.font)?;
            mk_int_root(cx, s, &[v])
        }
        "font.main" => {
            let v = with_dp(cx, dd, |dp| dp.fontmain)?;
            mk_int_root(cx, s, &[v])
        }
        "font.lab" => {
            let v = with_dp(cx, dd, |dp| dp.fontlab)?;
            mk_int_root(cx, s, &[v])
        }
        "font.sub" => {
            let v = with_dp(cx, dd, |dp| dp.fontsub)?;
            mk_int_root(cx, s, &[v])
        }
        "font.axis" => {
            let v = with_dp(cx, dd, |dp| dp.fontaxis)?;
            mk_int_root(cx, s, &[v])
        }
        "lab" => {
            let v = with_dp(cx, dd, |dp| dp.lab)?;
            mk_int_root(cx, s, &v)
        }
        "las" => {
            let v = with_dp(cx, dd, |dp| dp.las)?;
            mk_int_root(cx, s, &[v])
        }
        "lend" => {
            let v = with_dp(cx, dd, |dp| dp.lend)?;
            let st = ge_host(cx).ge_lend_get(cx, v)?;
            mk_string_root(cx, s, st.as_bytes())
        }
        "lheight" => {
            let v = with_dp(cx, dd, |dp| dp.lheight)?;
            mk_real_root(cx, s, &[v])
        }
        "ljoin" => {
            let v = with_dp(cx, dd, |dp| dp.ljoin)?;
            let st = ge_host(cx).ge_ljoin_get(cx, v)?;
            mk_string_root(cx, s, st.as_bytes())
        }
        "lmitre" => {
            let v = with_dp(cx, dd, |dp| dp.lmitre)?;
            mk_real_root(cx, s, &[v])
        }
        "lty" => {
            let v = with_dp(cx, dd, |dp| dp.lty)?;
            let st = ge_host(cx).ge_lty_get(cx, v)?;
            mk_string_root(cx, s, st.as_bytes())
        }
        "lwd" => {
            let v = with_dp(cx, dd, |dp| dp.lwd)?;
            mk_real_root(cx, s, &[v])
        }
        "mai" => {
            let v = with_dp(cx, dd, |dp| dp.mai)?;
            mk_real_root(cx, s, &v)
        }
        "mar" => {
            let v = with_dp(cx, dd, |dp| dp.mar)?;
            mk_real_root(cx, s, &v)
        }
        "mex" => {
            let v = with_dp(cx, dd, |dp| dp.mex)?;
            mk_real_root(cx, s, &[v])
        }
        "mfrow" | "mfcol" => {
            let (nr, nc) = with_dp(cx, dd, |dp| (dp.numrows, dp.numcols))?;
            mk_int_root(cx, s, &[nr, nc])
        }
        "mfg" => {
            let (row, col) = current_figure_location(cx, dd)?;
            let (nr, nc) = with_dp(cx, dd, |dp| (dp.numrows, dp.numcols))?;
            mk_int_root(cx, s, &[row + 1, col + 1, nr, nc])
        }
        "mgp" => {
            let v = with_dp(cx, dd, |dp| dp.mgp)?;
            mk_real_root(cx, s, &v)
        }
        "mkh" => {
            let v = with_dp(cx, dd, |dp| dp.mkh)?;
            mk_real_root(cx, s, &[v])
        }
        "new" => {
            let v = with_dp(cx, dd, |dp| dp.new)?;
            mk_lgl_root(cx, s, &[Lgl(v)])
        }
        "oma" => {
            let v = with_dp(cx, dd, |dp| dp.oma)?;
            mk_real_root(cx, s, &v)
        }
        "omd" => {
            let v = with_dp(cx, dd, |dp| dp.omd)?;
            mk_real_root(cx, s, &v)
        }
        "omi" => {
            let v = with_dp(cx, dd, |dp| dp.omi)?;
            mk_real_root(cx, s, &v)
        }
        "page" => {
            let p =
                with_dp(cx, dd, |dp| if dp.new != 0 { dp.state == 0 } else { dp.current_figure >= dp.last_figure })?;
            mk_lgl_root(cx, s, &[Lgl(p as i32)])
        }
        "pch" => {
            let val = with_dp(cx, dd, |dp| dp.pch)?;
            if (32..=127).contains(&val) { mk_string_root(cx, s, &[val as u8]) } else { mk_int_root(cx, s, &[val]) }
        }
        "pin" => {
            let v = with_dp(cx, dd, |dp| dp.pin)?;
            mk_real_root(cx, s, &v)
        }
        "plt" => {
            let v = with_dp(cx, dd, |dp| dp.plt)?;
            mk_real_root(cx, s, &v)
        }
        "ps" => {
            let v = with_dp(cx, dd, |dp| (dp.ps * dp.scale) as i32)?;
            mk_int_root(cx, s, &[v])
        }
        "pty" => {
            let v = with_dp(cx, dd, |dp| dp.pty as u8)?;
            mk_string_root(cx, s, &[v])
        }
        "smo" => {
            let v = with_dp(cx, dd, |dp| dp.smo as f64)?;
            mk_real_root(cx, s, &[v])
        }
        "srt" => {
            let v = with_dp(cx, dd, |dp| dp.srt)?;
            mk_real_root(cx, s, &[v])
        }
        "tck" => {
            let v = with_dp(cx, dd, |dp| dp.tck)?;
            mk_real_root(cx, s, &[v])
        }
        "tcl" => {
            let v = with_dp(cx, dd, |dp| dp.tcl)?;
            mk_real_root(cx, s, &[v])
        }
        "usr" => {
            let vals = with_bss(cx, dd, |bss| {
                let dp = &bss.dp;
                let gp = &bss.gp;
                [
                    if gp.xlog != 0 { gp.logusr[0] } else { dp.usr[0] },
                    if gp.xlog != 0 { gp.logusr[1] } else { dp.usr[1] },
                    if gp.ylog != 0 { gp.logusr[2] } else { dp.usr[2] },
                    if gp.ylog != 0 { gp.logusr[3] } else { dp.usr[3] },
                ]
            })?;
            mk_real_root(cx, s, &vals)
        }
        "xaxp" => {
            let v = with_dp(cx, dd, |dp| dp.xaxp)?;
            mk_real_root(cx, s, &v)
        }
        "xaxs" => {
            let v = with_dp(cx, dd, |dp| dp.xaxs as u8)?;
            mk_string_root(cx, s, &[v])
        }
        "xaxt" => {
            let v = with_dp(cx, dd, |dp| dp.xaxt as u8)?;
            mk_string_root(cx, s, &[v])
        }
        "xlog" => {
            let v = with_dp(cx, dd, |dp| dp.xlog)?;
            mk_lgl_root(cx, s, &[Lgl(v)])
        }
        "xpd" => {
            let v = with_dp(cx, dd, |dp| if dp.xpd == 2 { robigo_heap::NA_INTEGER } else { dp.xpd })?;
            mk_lgl_root(cx, s, &[Lgl(v)])
        }
        "yaxp" => {
            let v = with_dp(cx, dd, |dp| dp.yaxp)?;
            mk_real_root(cx, s, &v)
        }
        "yaxs" => {
            let v = with_dp(cx, dd, |dp| dp.yaxs as u8)?;
            mk_string_root(cx, s, &[v])
        }
        "yaxt" => {
            let v = with_dp(cx, dd, |dp| dp.yaxt as u8)?;
            mk_string_root(cx, s, &[v])
        }
        "ylbias" => mk_real_root(cx, s, &[dev.y_line_bias]),
        "ylog" => {
            let v = with_dp(cx, dd, |dp| dp.ylog)?;
            mk_lgl_root(cx, s, &[Lgl(v)])
        }
        _ => {
            if par_code(what) == -2 {
                warn(cx, &format!("graphical parameter \"{what}\" is obsolete"))?;
            } else {
                warn(cx, &format!("\"{what}\" is not a graphical parameter"))?;
            }
            Ok(s.root(cx, cx.nil()))
        }
    }
}

/// `par.c:C_par(call, op, args, rho)`.
// R: par.c:C_par
pub fn c_par(cx: &mut Cx, call: Root<'_>, op: Root<'_>, args: Root<'_>, _rho: Root<'_>) -> RResult<Sexp> {
    let dd = ge_host(cx).current_device(cx)?;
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
                let qr = query(cx, s, &what, dd)?;
                out_vals.push(qr);
                out_names.push(tb);
                specify(cx, &what, val_r, dd)?;
            } else if let Some(sv) = val_r.bind(cx).as_vector::<Char<'_>>()
                && !sv.is_empty()
            {
                let tb = sv.get(0).bytes().to_vec();
                if !tb.is_empty() {
                    let what = String::from_utf8_lossy(&tb).into_owned();
                    let qr = query(cx, s, &what, dd)?;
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
            ge_host(cx).record_graphic_op(cx, op, args, dd)?;
        }
        Ok(value.bind(cx).sexp())
    })
}

/// `par.c:C_layout(args)`.
// R: par.c:C_layout
pub fn c_layout(cx: &mut Cx, args: Root<'_>) -> RResult<Sexp> {
    let dd = ge_host(cx).current_device(cx)?;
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

        let nr = nrow.max(0) as usize;
        let nc = ncol.max(0) as usize;
        with_dp_gp_mut(cx, dd, |dp, gp| {
            for p in [dp, gp] {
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
        })?;
        g_reset(cx, dd)?;
        Ok(cx.nil().sexp())
    })
}

/// `par.c:ProcessInlinePars(SEXP s, pGEDevDesc dd)`.
// R: par.c:ProcessInlinePars
pub fn process_inline_pars(cx: &mut Cx, list: Root<'_>, dd: GeDevice) -> RResult<()> {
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
