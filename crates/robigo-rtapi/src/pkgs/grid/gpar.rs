//! Pure-Rust port of GNU R 4.6.2's `grid/src/gpar.c`.

use super::grid::get_device;
use super::state::{GSS_GPAR, GSS_SCALE, grid_state_element, set_grid_state_element};
use super::util::{
    alloc_list_vec, alloc_str, call_grid_fn, get_list_element, inherits, is_null, mk_string, r_len, real0, scalar_int,
    scalar_real, set_class, set_list_element, set_names, set_str_elt, set_vec_elt, vec_elt,
};
use crate::graphics::abi::{GEDevDesc, R_TRANWHITE, RGeGcontext, r_alpha};
use crate::graphics::{call_col2name, call_rgb_par3, ge_lend_par, ge_ljoin_par, ge_lty_get_str, ge_lty_par};
use robigo_rtcore::{Char, Cx, RResult, Root, Scope, Sexp};
use std::ffi::{CStr, c_char, c_int};

pub(crate) const GP_FILL: usize = 0;
pub(crate) const GP_COL: usize = 1;
pub(crate) const GP_GAMMA: usize = 2;
pub(crate) const GP_LTY: usize = 3;
pub(crate) const GP_LWD: usize = 4;
pub(crate) const GP_CEX: usize = 5;
pub(crate) const GP_FONTSIZE: usize = 6;
pub(crate) const GP_LINEHEIGHT: usize = 7;
pub(crate) const GP_FONT: usize = 8;
pub(crate) const GP_FONTFAMILY: usize = 9;
pub(crate) const GP_ALPHA: usize = 10;
pub(crate) const GP_LINEEND: usize = 11;
pub(crate) const GP_LINEJOIN: usize = 12;
pub(crate) const GP_LINEMITRE: usize = 13;
pub(crate) const GP_LEX: usize = 14;
// GP_FONTFACE = 15 (never used in C code)

#[inline]
fn r_red(col: c_int) -> u32 {
    (col as u32) & 0xff
}
#[inline]
fn r_green(col: c_int) -> u32 {
    ((col as u32) >> 8) & 0xff
}
#[inline]
fn r_blue(col: c_int) -> u32 {
    ((col as u32) >> 16) & 0xff
}
#[inline]
fn r_rgba(r: u32, g: u32, b: u32, a: u32) -> c_int {
    ((r & 0xff) | ((g & 0xff) << 8) | ((b & 0xff) << 16) | ((a & 0xff) << 24)) as c_int
}

#[inline]
fn combine_alpha(alpha: f64, col: c_int) -> c_int {
    let new_alpha = (alpha * (r_alpha(col) as f64 / 255.0) * 255.0) as u32;
    r_rgba(r_red(col), r_green(col), r_blue(col), new_alpha)
}

fn copy_fontfamily(dst: &mut [c_char; 201], src: &[u8]) {
    dst.fill(0);
    let n = src.len().min(200);
    for (i, &b) in src[..n].iter().enumerate() {
        dst[i] = b as c_char;
    }
}

pub(crate) fn gp_fontsize(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> f64 {
    let fs = vec_elt(cx, s, gp, GP_FONTSIZE);
    fs.bind(cx).as_vector::<f64>().map_or(12.0, |v| v.get(i % v.len()))
}

fn gp_fontsize2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> f64 {
    let fs = vec_elt(cx, s, gp, GP_FONTSIZE);
    scalar[GP_FONTSIZE] = (r_len(cx, fs) == 1) as i32;
    fs.bind(cx).as_vector::<f64>().map_or(12.0, |v| v.get(i % v.len()))
}

pub(crate) fn gp_lineheight(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> f64 {
    let lh = vec_elt(cx, s, gp, GP_LINEHEIGHT);
    lh.bind(cx).as_vector::<f64>().map_or(1.2, |v| v.get(i % v.len()))
}

fn gp_lineheight2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> f64 {
    let lh = vec_elt(cx, s, gp, GP_LINEHEIGHT);
    scalar[GP_LINEHEIGHT] = (r_len(cx, lh) == 1) as i32;
    lh.bind(cx).as_vector::<f64>().map_or(1.2, |v| v.get(i % v.len()))
}

pub(crate) fn gp_col(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> RResult<c_int> {
    let col = vec_elt(cx, s, gp, GP_COL);
    if is_null(cx, col) {
        return Ok(R_TRANWHITE as c_int);
    }
    let len = r_len(cx, col);
    let c = call_rgb_par3(cx, col.bind(cx).sexp(), (i % len) as c_int, R_TRANWHITE)?;
    Ok(c as c_int)
}

fn gp_col2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> RResult<c_int> {
    let col = vec_elt(cx, s, gp, GP_COL);
    let len = r_len(cx, col);
    scalar[GP_COL] = (len == 1) as i32;
    if is_null(cx, col) {
        return Ok(R_TRANWHITE as c_int);
    }
    let c = call_rgb_par3(cx, col.bind(cx).sexp(), (i % len) as c_int, R_TRANWHITE)?;
    Ok(c as c_int)
}

pub(crate) fn gp_fill(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> RResult<c_int> {
    let fill = vec_elt(cx, s, gp, GP_FILL);
    if is_null(cx, fill) {
        return Ok(R_TRANWHITE as c_int);
    }
    let len = r_len(cx, fill);
    let c = call_rgb_par3(cx, fill.bind(cx).sexp(), (i % len) as c_int, R_TRANWHITE)?;
    Ok(c as c_int)
}

fn gp_fill2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> RResult<c_int> {
    let fill = vec_elt(cx, s, gp, GP_FILL);
    let len = r_len(cx, fill);
    scalar[GP_FILL] = (len == 1) as i32;
    if is_null(cx, fill) {
        return Ok(R_TRANWHITE as c_int);
    }
    let c = call_rgb_par3(cx, fill.bind(cx).sexp(), (i % len) as c_int, R_TRANWHITE)?;
    Ok(c as c_int)
}

fn gp_gamma(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> f64 {
    let g = vec_elt(cx, s, gp, GP_GAMMA);
    g.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

fn gp_gamma2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> f64 {
    let g = vec_elt(cx, s, gp, GP_GAMMA);
    scalar[GP_GAMMA] = (r_len(cx, g) == 1) as i32;
    g.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

fn gp_linetype(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> RResult<c_int> {
    let lty = vec_elt(cx, s, gp, GP_LTY);
    let len = r_len(cx, lty);
    ge_lty_par(cx, lty, i % len)
}

fn gp_linetype2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> RResult<c_int> {
    let lty = vec_elt(cx, s, gp, GP_LTY);
    let len = r_len(cx, lty);
    scalar[GP_LTY] = (len == 1) as i32;
    ge_lty_par(cx, lty, i % len)
}

fn gp_linewidth(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> f64 {
    let lwd = vec_elt(cx, s, gp, GP_LWD);
    lwd.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

fn gp_linewidth2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> f64 {
    let lwd = vec_elt(cx, s, gp, GP_LWD);
    scalar[GP_LWD] = (r_len(cx, lwd) == 1) as i32;
    lwd.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

pub(crate) fn gp_cex(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> f64 {
    let cex = vec_elt(cx, s, gp, GP_CEX);
    cex.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

fn gp_cex2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> f64 {
    let cex = vec_elt(cx, s, gp, GP_CEX);
    scalar[GP_CEX] = (r_len(cx, cex) == 1) as i32;
    cex.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

pub(crate) fn gp_font(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> c_int {
    let font = vec_elt(cx, s, gp, GP_FONT);
    font.bind(cx).as_vector::<i32>().map_or(1, |v| v.get(i % v.len()))
}

fn gp_font2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> c_int {
    let font = vec_elt(cx, s, gp, GP_FONT);
    scalar[GP_FONT] = (r_len(cx, font) == 1) as i32;
    font.bind(cx).as_vector::<i32>().map_or(1, |v| v.get(i % v.len()))
}

fn gp_fontfamily_bytes(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> Vec<u8> {
    let ff = vec_elt(cx, s, gp, GP_FONTFAMILY);
    ff.bind(cx).as_vector::<Char<'_>>().map_or_else(Vec::new, |v| v.get(i % v.len()).bytes().to_vec())
}

fn gp_fontfamily2_bytes(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> Vec<u8> {
    let ff = vec_elt(cx, s, gp, GP_FONTFAMILY);
    scalar[GP_FONTFAMILY] = (r_len(cx, ff) == 1) as i32;
    ff.bind(cx).as_vector::<Char<'_>>().map_or_else(Vec::new, |v| v.get(i % v.len()).bytes().to_vec())
}

fn gp_alpha(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> f64 {
    let a = vec_elt(cx, s, gp, GP_ALPHA);
    a.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

fn gp_alpha2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> f64 {
    let a = vec_elt(cx, s, gp, GP_ALPHA);
    scalar[GP_ALPHA] = (r_len(cx, a) == 1) as i32;
    a.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

fn gp_lineend(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> RResult<c_int> {
    let le = vec_elt(cx, s, gp, GP_LINEEND);
    let len = r_len(cx, le);
    ge_lend_par(cx, le, i % len)
}

fn gp_lineend2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> RResult<c_int> {
    let le = vec_elt(cx, s, gp, GP_LINEEND);
    let len = r_len(cx, le);
    scalar[GP_LINEEND] = (len == 1) as i32;
    ge_lend_par(cx, le, i % len)
}

fn gp_linejoin(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> RResult<c_int> {
    let lj = vec_elt(cx, s, gp, GP_LINEJOIN);
    let len = r_len(cx, lj);
    ge_ljoin_par(cx, lj, i % len)
}

fn gp_linejoin2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> RResult<c_int> {
    let lj = vec_elt(cx, s, gp, GP_LINEJOIN);
    let len = r_len(cx, lj);
    scalar[GP_LINEJOIN] = (len == 1) as i32;
    ge_ljoin_par(cx, lj, i % len)
}

fn gp_linemitre(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> f64 {
    let lm = vec_elt(cx, s, gp, GP_LINEMITRE);
    lm.bind(cx).as_vector::<f64>().map_or(10.0, |v| v.get(i % v.len()))
}

fn gp_linemitre2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> f64 {
    let lm = vec_elt(cx, s, gp, GP_LINEMITRE);
    scalar[GP_LINEMITRE] = (r_len(cx, lm) == 1) as i32;
    lm.bind(cx).as_vector::<f64>().map_or(10.0, |v| v.get(i % v.len()))
}

fn gp_lex(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize) -> f64 {
    let lex = vec_elt(cx, s, gp, GP_LEX);
    lex.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

fn gp_lex2(cx: &mut Cx, s: Scope<'_>, gp: Root<'_>, i: usize, scalar: &mut [i32; 15]) -> f64 {
    let lex = vec_elt(cx, s, gp, GP_LEX);
    scalar[GP_LEX] = (r_len(cx, lex) == 1) as i32;
    lex.bind(cx).as_vector::<f64>().map_or(1.0, |v| v.get(i % v.len()))
}

// R: grid/src/gpar.c:resolveFill
fn resolve_fill<'s>(cx: &mut Cx, s: Scope<'s>, pattern: Root<'_>, i: usize) -> RResult<Root<'s>> {
    let idx = scalar_int(cx, s, (i + 1) as i32)?;
    call_grid_fn(cx, s, b"resolveFill", &[pattern, idx])
}

// R: grid/src/gpar.c:unresolveFill
fn unresolve_fill<'s>(cx: &mut Cx, s: Scope<'s>, pattern: Root<'_>) -> RResult<Root<'s>> {
    call_grid_fn(cx, s, b"unresolveFill", &[pattern])
}

// R: grid/src/gpar.c:resolveGPar
pub(crate) fn resolve_gpar<'s>(cx: &mut Cx, s: Scope<'s>, gp: Root<'_>, by_name: bool) -> RResult<Root<'s>> {
    let fill = if by_name {
        let f = get_list_element(cx, gp, b"fill");
        s.root(cx, f)
    } else {
        vec_elt(cx, s, gp, GP_FILL)
    };
    if inherits(cx, fill, b"GridPattern") || inherits(cx, fill, b"GridPatternList") {
        let resolved = resolve_fill(cx, s, fill, 0)?;
        if by_name {
            set_list_element(cx, gp, b"fill", resolved);
        } else {
            set_vec_elt(cx, gp, GP_FILL, resolved);
        }
        return Ok(resolved);
    }
    Ok(s.root(cx, cx.nil()))
}

// R: grid/src/gpar.c:gcontextFromgpar
pub(crate) fn gcontext_from_gpar(
    cx: &mut Cx,
    s: Scope<'_>,
    gp: Root<'_>,
    i: usize,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let col = gp_col(cx, s, gp, i)?;
    gc.col = combine_alpha(gp_alpha(cx, s, gp, i), col);

    let fill_sxp = vec_elt(cx, s, gp, GP_FILL);
    if inherits(cx, fill_sxp, b"GridPattern") {
        if inherits(cx, fill_sxp, b"GridResolvedPattern") {
            let fill_ref = get_list_element(cx, fill_sxp, b"ref").sexp();
            gc.fill = R_TRANWHITE as c_int;
            gc.pattern_fill = fill_ref;
        } else {
            gc.fill = R_TRANWHITE as c_int;
            gc.pattern_fill = cx.nil().sexp();
        }
    } else if inherits(cx, fill_sxp, b"GridPatternList") {
        if inherits(cx, fill_sxp, b"GridResolvedPatternList") {
            let len = r_len(cx, fill_sxp);
            let f = vec_elt(cx, s, fill_sxp, i % len);
            let fill_ref = get_list_element(cx, f, b"ref").sexp();
            gc.fill = R_TRANWHITE as c_int;
            gc.pattern_fill = fill_ref;
        } else {
            gc.fill = R_TRANWHITE as c_int;
            gc.pattern_fill = cx.nil().sexp();
        }
    } else {
        let fill_col = gp_fill(cx, s, gp, i)?;
        gc.fill = combine_alpha(gp_alpha(cx, s, gp, i), fill_col);
        gc.pattern_fill = cx.nil().sexp();
    }

    let scale = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
    gc.gamma = gp_gamma(cx, s, gp, i);
    gc.lwd = gp_linewidth(cx, s, gp, i) * gp_lex(cx, s, gp, i) * scale;
    gc.lty = gp_linetype(cx, s, gp, i)?;
    gc.lend = gp_lineend(cx, s, gp, i)?;
    gc.ljoin = gp_linejoin(cx, s, gp, i)?;
    gc.lmitre = gp_linemitre(cx, s, gp, i);
    gc.cex = gp_cex(cx, s, gp, i);
    gc.ps = gp_fontsize(cx, s, gp, i) * scale;
    gc.lineheight = gp_lineheight(cx, s, gp, i);
    gc.fontface = gp_font(cx, s, gp, i);
    let ff = gp_fontfamily_bytes(cx, s, gp, i);
    copy_fontfamily(&mut gc.fontfamily, &ff);
    Ok(())
}

// R: grid/src/gpar.c:L_setGPar
#[cold]
pub(crate) fn l_set_gpar(cx: &mut Cx, _s: Scope<'_>, gpars: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    set_grid_state_element(cx, dd, GSS_GPAR, gpars);
    Ok(cx.nil().sexp())
}

// R: grid/src/gpar.c:L_getGPar
#[cold]
pub(crate) fn l_get_gpar(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    Ok(grid_state_element(cx, s, dd, GSS_GPAR).bind(cx).sexp())
}

// R: grid/src/gpar.c:initGPar
pub(crate) fn init_gpar(cx: &mut Cx, s: Scope<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    // SAFETY: live GEDevDesc / DevDesc.
    let (startfill, startcol, startgamma, startlty, startps, startfont) = unsafe {
        let dev = (*dd).dev;
        (
            (*dev).startfill as u32,
            (*dev).startcol as u32,
            (*dev).startgamma,
            (*dev).startlty,
            (*dev).startps,
            (*dev).startfont,
        )
    };
    let gpar = alloc_list_vec(cx, s, 15)?;
    let gparnames = alloc_str(cx, s, 15)?;
    let names: [&[u8]; 15] = [
        b"fill",
        b"col",
        b"gamma",
        b"lty",
        b"lwd",
        b"cex",
        b"fontsize",
        b"lineheight",
        b"font",
        b"fontfamily",
        b"alpha",
        b"lineend",
        b"linejoin",
        b"linemitre",
        b"lex",
    ];
    for (idx, nm) in names.iter().enumerate() {
        set_str_elt(cx, s, gparnames, idx, nm)?;
    }
    set_names(cx, gpar, gparnames)?;

    let fill_ptr = call_col2name(cx, startfill)?;
    // SAFETY: NUL-terminated color name from col2name.
    let fill_bytes = unsafe { CStr::from_ptr(fill_ptr) }.to_bytes();
    let gpfill = mk_string(cx, s, fill_bytes)?;
    set_vec_elt(cx, gpar, GP_FILL, gpfill);

    let col_ptr = call_col2name(cx, startcol)?;
    // SAFETY: NUL-terminated color name from col2name.
    let col_bytes = unsafe { CStr::from_ptr(col_ptr) }.to_bytes();
    let gpcol = mk_string(cx, s, col_bytes)?;
    set_vec_elt(cx, gpar, GP_COL, gpcol);

    let gpgamma = scalar_real(cx, s, startgamma)?;
    set_vec_elt(cx, gpar, GP_GAMMA, gpgamma);

    let lty_str = ge_lty_get_str(startlty);
    let gplty = mk_string(cx, s, lty_str.as_bytes())?;
    set_vec_elt(cx, gpar, GP_LTY, gplty);

    let gplwd = scalar_real(cx, s, 1.0)?;
    set_vec_elt(cx, gpar, GP_LWD, gplwd);

    let gpcex = scalar_real(cx, s, 1.0)?;
    set_vec_elt(cx, gpar, GP_CEX, gpcex);

    let gpfs = scalar_real(cx, s, startps)?;
    set_vec_elt(cx, gpar, GP_FONTSIZE, gpfs);

    let gplh = scalar_real(cx, s, 1.2)?;
    set_vec_elt(cx, gpar, GP_LINEHEIGHT, gplh);

    let gpfont = scalar_int(cx, s, startfont)?;
    set_vec_elt(cx, gpar, GP_FONT, gpfont);

    let gpfontfamily = mk_string(cx, s, b"")?;
    set_vec_elt(cx, gpar, GP_FONTFAMILY, gpfontfamily);

    let gpalpha = scalar_real(cx, s, 1.0)?;
    set_vec_elt(cx, gpar, GP_ALPHA, gpalpha);

    let gplineend = mk_string(cx, s, b"round")?;
    set_vec_elt(cx, gpar, GP_LINEEND, gplineend);

    let gplinejoin = mk_string(cx, s, b"round")?;
    set_vec_elt(cx, gpar, GP_LINEJOIN, gplinejoin);

    let gplinemitre = scalar_real(cx, s, 10.0)?;
    set_vec_elt(cx, gpar, GP_LINEMITRE, gplinemitre);

    let gplex = scalar_real(cx, s, 1.0)?;
    set_vec_elt(cx, gpar, GP_LEX, gplex);

    set_class(cx, s, gpar, b"gpar")?;
    set_grid_state_element(cx, dd, GSS_GPAR, gpar);
    Ok(())
}

// R: grid/src/gpar.c:initGContext
pub(crate) fn init_gcontext(
    cx: &mut Cx,
    s: Scope<'_>,
    gp: Root<'_>,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
    gp_is_scalar: &mut [i32; 15],
    gc_cache: &mut RGeGcontext,
) -> RResult<()> {
    let i = 0usize;
    let alpha = gp_alpha2(cx, s, gp, i, gp_is_scalar);
    let col = gp_col2(cx, s, gp, i, gp_is_scalar)?;
    gc.col = combine_alpha(alpha, col);
    gc_cache.col = gc.col;

    let fill_sxp = vec_elt(cx, s, gp, GP_FILL);
    if inherits(cx, fill_sxp, b"GridPattern") {
        if inherits(cx, fill_sxp, b"GridResolvedPattern") {
            let fill_ref = get_list_element(cx, fill_sxp, b"ref").sexp();
            gc.fill = R_TRANWHITE as c_int;
            gc_cache.fill = gc.fill;
            gc.pattern_fill = fill_ref;
            gc_cache.pattern_fill = fill_ref;
            gp_is_scalar[GP_FILL] = 1;
        } else {
            let grp = get_list_element(cx, fill_sxp, b"group");
            let is_group = grp.as_vector::<robigo_rtcore::Lgl>().is_some_and(|v| !v.is_empty() && v.get(0).0 != 0);
            if !is_group {
                gp_is_scalar[GP_FILL] = 0;
            } else if inherits(cx, fill_sxp, b"GridGrobPattern") {
                let resolved = resolve_fill(cx, s, fill_sxp, 0)?;
                if inherits(cx, resolved, b"GridResolvedPattern") {
                    let fill_ref = get_list_element(cx, resolved, b"ref").sexp();
                    gc.fill = R_TRANWHITE as c_int;
                    gc_cache.fill = gc.fill;
                    gc.pattern_fill = fill_ref;
                    gc_cache.pattern_fill = fill_ref;
                    set_vec_elt(cx, gp, GP_FILL, resolved);
                } else {
                    gc.fill = R_TRANWHITE as c_int;
                    gc_cache.fill = gc.fill;
                    gc.pattern_fill = cx.nil().sexp();
                    gc_cache.pattern_fill = gc.pattern_fill;
                }
                gp_is_scalar[GP_FILL] = 1;
            } else {
                gc.fill = R_TRANWHITE as c_int;
                gc_cache.fill = gc.fill;
                gc.pattern_fill = cx.nil().sexp();
                gc_cache.pattern_fill = gc.pattern_fill;
                gp_is_scalar[GP_FILL] = 1;
            }
        }
    } else if inherits(cx, fill_sxp, b"GridPatternList") {
        if inherits(cx, fill_sxp, b"GridResolvedPatternList") {
            let f = vec_elt(cx, s, fill_sxp, 0);
            let fill_ref = get_list_element(cx, f, b"ref").sexp();
            gc.fill = R_TRANWHITE as c_int;
            gc_cache.fill = gc.fill;
            gc.pattern_fill = fill_ref;
            gc_cache.pattern_fill = fill_ref;
        } else {
            let resolved = resolve_fill(cx, s, fill_sxp, 0)?;
            if inherits(cx, resolved, b"GridResolvedPatternList") {
                let f = vec_elt(cx, s, resolved, 0);
                let fill_ref = get_list_element(cx, f, b"ref").sexp();
                gc.fill = R_TRANWHITE as c_int;
                gc_cache.fill = gc.fill;
                gc.pattern_fill = fill_ref;
                gc_cache.pattern_fill = fill_ref;
                set_vec_elt(cx, gp, GP_FILL, resolved);
            } else {
                gc.fill = R_TRANWHITE as c_int;
                gc_cache.fill = gc.fill;
                gc.pattern_fill = cx.nil().sexp();
                gc_cache.pattern_fill = gc.pattern_fill;
            }
        }
        gp_is_scalar[GP_FILL] = 0;
    } else {
        let fc = gp_fill2(cx, s, gp, i, gp_is_scalar)?;
        gc.fill = combine_alpha(gp_alpha(cx, s, gp, i), fc);
        gc_cache.fill = gc.fill;
        gc.pattern_fill = cx.nil().sexp();
        gc_cache.pattern_fill = gc.pattern_fill;
    }

    let scale = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
    gc.gamma = gp_gamma2(cx, s, gp, i, gp_is_scalar);
    gc_cache.gamma = gc.gamma;
    gc.lwd = gp_linewidth2(cx, s, gp, i, gp_is_scalar) * gp_lex2(cx, s, gp, i, gp_is_scalar) * scale;
    gc_cache.lwd = gc.lwd;
    gc.lty = gp_linetype2(cx, s, gp, i, gp_is_scalar)?;
    gc_cache.lty = gc.lty;
    gc.lend = gp_lineend2(cx, s, gp, i, gp_is_scalar)?;
    gc_cache.lend = gc.lend;
    gc.ljoin = gp_linejoin2(cx, s, gp, i, gp_is_scalar)?;
    gc_cache.ljoin = gc.ljoin;
    gc.lmitre = gp_linemitre2(cx, s, gp, i, gp_is_scalar);
    gc_cache.lmitre = gc.lmitre;
    gc.cex = gp_cex2(cx, s, gp, i, gp_is_scalar);
    gc_cache.cex = gc.cex;
    gc.ps = gp_fontsize2(cx, s, gp, i, gp_is_scalar) * scale;
    gc_cache.ps = gc.ps;
    gc.lineheight = gp_lineheight2(cx, s, gp, i, gp_is_scalar);
    gc_cache.lineheight = gc.lineheight;
    gc.fontface = gp_font2(cx, s, gp, i, gp_is_scalar);
    gc_cache.fontface = gc.fontface;
    let ff = gp_fontfamily2_bytes(cx, s, gp, i, gp_is_scalar);
    copy_fontfamily(&mut gc.fontfamily, &ff);
    gc_cache.fontfamily = gc.fontfamily;
    Ok(())
}

// R: grid/src/gpar.c:updateGContext
pub(crate) fn update_gcontext(
    cx: &mut Cx,
    s: Scope<'_>,
    gp: Root<'_>,
    i: usize,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
    gp_is_scalar: &[i32; 15],
    gc_cache: &mut RGeGcontext,
) -> RResult<()> {
    if gp_is_scalar[0] == -1 {
        return Err(cx.error("updateGContext must only be called after initGContext"));
    }
    if !(gp_is_scalar[GP_ALPHA] != 0 && gp_is_scalar[GP_COL] != 0) {
        let alpha = gp_alpha(cx, s, gp, i);
        let c = gp_col(cx, s, gp, i)?;
        gc.col = if alpha == 1.0 { c } else { combine_alpha(alpha, c) };
    } else {
        gc.col = gc_cache.col;
    }

    let fill_sxp = vec_elt(cx, s, gp, GP_FILL);
    if inherits(cx, fill_sxp, b"GridPattern") {
        if gp_is_scalar[GP_FILL] != 0 {
            gc.fill = gc_cache.fill;
            gc.pattern_fill = gc_cache.pattern_fill;
        } else {
            let grp = get_list_element(cx, fill_sxp, b"group");
            let is_group = grp.as_vector::<robigo_rtcore::Lgl>().is_some_and(|v| !v.is_empty() && v.get(0).0 != 0);
            if !is_group {
                let unresolved = unresolve_fill(cx, s, fill_sxp)?;
                set_vec_elt(cx, gp, GP_FILL, unresolved);
            }
            let cur_fill = vec_elt(cx, s, gp, GP_FILL);
            let resolved = resolve_fill(cx, s, cur_fill, i)?;
            if inherits(cx, resolved, b"GridResolvedPattern") {
                let fill_ref = get_list_element(cx, resolved, b"ref").sexp();
                gc.fill = R_TRANWHITE as c_int;
                gc_cache.fill = gc.fill;
                gc.pattern_fill = fill_ref;
                gc_cache.pattern_fill = fill_ref;
                set_vec_elt(cx, gp, GP_FILL, resolved);
            } else {
                gc.fill = R_TRANWHITE as c_int;
                gc_cache.fill = gc.fill;
                gc.pattern_fill = cx.nil().sexp();
                gc_cache.pattern_fill = gc.pattern_fill;
            }
        }
    } else if inherits(cx, fill_sxp, b"GridPatternList") {
        if inherits(cx, fill_sxp, b"GridResolvedPatternList") {
            let len = r_len(cx, fill_sxp);
            let f = vec_elt(cx, s, fill_sxp, i % len);
            let fill_ref = get_list_element(cx, f, b"ref").sexp();
            gc.fill = R_TRANWHITE as c_int;
            gc_cache.fill = gc.fill;
            gc.pattern_fill = fill_ref;
            gc_cache.pattern_fill = fill_ref;
        } else {
            let resolved = resolve_fill(cx, s, fill_sxp, i)?;
            if inherits(cx, resolved, b"GridResolvedPatternList") {
                let len = r_len(cx, resolved);
                let f = vec_elt(cx, s, resolved, i % len);
                let fill_ref = get_list_element(cx, f, b"ref").sexp();
                gc.fill = R_TRANWHITE as c_int;
                gc_cache.fill = gc.fill;
                gc.pattern_fill = fill_ref;
                gc_cache.pattern_fill = fill_ref;
                set_vec_elt(cx, gp, GP_FILL, resolved);
            } else {
                gc.fill = R_TRANWHITE as c_int;
                gc_cache.fill = gc.fill;
                gc.pattern_fill = cx.nil().sexp();
                gc_cache.pattern_fill = gc.pattern_fill;
            }
        }
    } else {
        if !(gp_is_scalar[GP_ALPHA] != 0 && gp_is_scalar[GP_FILL] != 0) {
            let alpha = gp_alpha(cx, s, gp, i);
            let f = gp_fill(cx, s, gp, i)?;
            gc.fill = if alpha == 1.0 { f } else { combine_alpha(alpha, f) };
        } else {
            gc.fill = gc_cache.fill;
        }
        gc.pattern_fill = gc_cache.pattern_fill;
    }

    let scale = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
    gc.gamma = if gp_is_scalar[GP_GAMMA] != 0 { gc_cache.gamma } else { gp_gamma(cx, s, gp, i) };
    gc.lwd = if gp_is_scalar[GP_LWD] != 0 && gp_is_scalar[GP_LEX] != 0 {
        gc_cache.lwd
    } else {
        gp_linewidth(cx, s, gp, i) * gp_lex(cx, s, gp, i) * scale
    };
    gc.lty = if gp_is_scalar[GP_LTY] != 0 { gc_cache.lty } else { gp_linetype(cx, s, gp, i)? };
    gc.lend = if gp_is_scalar[GP_LINEEND] != 0 { gc_cache.lend } else { gp_lineend(cx, s, gp, i)? };
    gc.ljoin = if gp_is_scalar[GP_LINEJOIN] != 0 { gc_cache.ljoin } else { gp_linejoin(cx, s, gp, i)? };
    gc.lmitre = if gp_is_scalar[GP_LINEMITRE] != 0 { gc_cache.lmitre } else { gp_linemitre(cx, s, gp, i) };
    gc.cex = if gp_is_scalar[GP_CEX] != 0 { gc_cache.cex } else { gp_cex(cx, s, gp, i) };
    gc.ps = if gp_is_scalar[GP_FONTSIZE] != 0 { gc_cache.ps } else { gp_fontsize(cx, s, gp, i) * scale };
    gc.lineheight = if gp_is_scalar[GP_LINEHEIGHT] != 0 { gc_cache.lineheight } else { gp_lineheight(cx, s, gp, i) };
    gc.fontface = if gp_is_scalar[GP_FONT] != 0 { gc_cache.fontface } else { gp_font(cx, s, gp, i) };
    if gp_is_scalar[GP_FONTFAMILY] != 0 {
        gc.fontfamily = gc_cache.fontfamily;
    } else {
        let ff = gp_fontfamily_bytes(cx, s, gp, i);
        copy_fontfamily(&mut gc.fontfamily, &ff);
    }
    Ok(())
}
