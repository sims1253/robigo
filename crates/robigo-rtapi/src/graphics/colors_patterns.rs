//! Colors, patterns, clip paths, masks, and glyph font PS names
//! (R: `src/main/{colors.c, patterns.c, clippath.c, mask.c}` and
//! `src/main/engine.c:R_GE_glyphFontPSname`).

use super::abi::R_TRANWHITE;
use super::state::{FnCol2Name, FnRgbPar3, FnSavePalette, FnStr2Col, graphics_state};
use crate::entry;
use robigo_heap::types::{EXPRSXP, NILSXP, REALSXP, STRSXP, VECSXP, WEAKREFSXP};
use robigo_rtcore::{Cx, Native6, RResult, Ref, Root, Scope, Sexp};
use std::ffi::{c_char, c_double, c_int, c_uint};

const R_GE_LINEAR_GRADIENT_PATTERN: c_int = 1;
const R_GE_RADIAL_GRADIENT_PATTERN: c_int = 2;
const R_GE_TILING_PATTERN: c_int = 3;

const GLYPH_INFO_GLYPHS: usize = 0;
const GLYPH_INFO_FONTS: usize = 1;

const GLYPH_ID: usize = 0;
const GLYPH_X: usize = 1;
const GLYPH_Y: usize = 2;
const GLYPH_FONT: usize = 3;
const GLYPH_SIZE: usize = 4;
const GLYPH_COLOUR: usize = 5;
const GLYPH_ROTATION: usize = 6;

const GLYPH_FONT_PSNAME: usize = 5;
const GLYPH_FONT_VAR: usize = 6;

// R: colors.c:Rg_set_col_ptrs
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rg_set_col_ptrs(
    f1: Option<FnRgbPar3>,
    f2: Option<FnCol2Name>,
    f3: Option<FnStr2Col>,
    f4: Option<FnSavePalette>,
) {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let gs = graphics_state(cx);
            gs.ptr_rgb_par3.set(f1);
            gs.ptr_col2name.set(f2);
            gs.ptr_str2col.set(f3);
            gs.ptr_save_palette.set(f4);
        });
    }
}

fn vec_elt_int(cx: &mut Cx, pattern: Root<'_>, idx: usize) -> RResult<c_int> {
    let v = pattern.bind(cx).as_vector::<Ref<'_>>().and_then(|lv| {
        if idx >= lv.len() {
            return None;
        }
        lv.get(idx).as_vector::<i32>().and_then(|iv| (!iv.is_empty()).then(|| iv.get(0)))
    });
    match v {
        Some(x) => Ok(x),
        None => Err(cx.error("invalid pattern object")),
    }
}

fn vec_elt_real(cx: &mut Cx, pattern: Root<'_>, idx: usize, pos: usize) -> RResult<c_double> {
    let v = pattern.bind(cx).as_vector::<Ref<'_>>().and_then(|lv| {
        if idx >= lv.len() {
            return None;
        }
        lv.get(idx).as_vector::<f64>().and_then(|rv| (pos < rv.len()).then(|| rv.get(pos)))
    });
    match v {
        Some(x) => Ok(x),
        None => Err(cx.error("invalid pattern object")),
    }
}

fn vec_elt_len(cx: &mut Cx, pattern: Root<'_>, idx: usize) -> RResult<c_int> {
    let v = pattern
        .bind(cx)
        .as_vector::<Ref<'_>>()
        .and_then(|lv| (idx < lv.len()).then(|| lv.get(idx).len().unwrap_or(0) as c_int));
    match v {
        Some(n) => Ok(n),
        None => Err(cx.error("invalid pattern object")),
    }
}

fn vec_elt_sexp(cx: &mut Cx, pattern: Root<'_>, idx: usize) -> RResult<Sexp> {
    let v = pattern.bind(cx).as_vector::<Ref<'_>>().and_then(|lv| (idx < lv.len()).then(|| lv.get(idx).sexp()));
    match v {
        Some(x) => Ok(x),
        None => Err(cx.error("invalid pattern object")),
    }
}

fn check_pattern_type(cx: &mut Cx, pattern: Root<'_>, want: c_int, msg: &str) -> RResult<()> {
    if vec_elt_int(cx, pattern, 0)? != want {
        return Err(cx.error(msg));
    }
    Ok(())
}

pub(crate) fn call_rgb_par3(cx: &mut Cx, x: Sexp, i: c_int, bg: c_uint) -> RResult<c_uint> {
    let Some(f) = graphics_state(cx).ptr_rgb_par3.get() else {
        return Err(cx.error("package grDevices must be loaded"));
    };
    // SAFETY: `f` is `inRGBpar3` registered by `grDevices`.
    let res = unsafe { cx.call_c(f, [x.as_ptr() as usize, i as usize, bg as usize], 1 << 0)? };
    match res {
        Native6::Word(w) => Ok(w as c_uint),
        _ => unreachable!(),
    }
}

pub(crate) fn call_col2name(cx: &mut Cx, col: c_uint) -> RResult<*const c_char> {
    let Some(f) = graphics_state(cx).ptr_col2name.get() else {
        return Err(cx.error("package grDevices must be loaded"));
    };
    // SAFETY: `f` is `incol2name` registered by `grDevices`.
    let res = unsafe { cx.call_c(f, [col as usize], 0)? };
    match res {
        Native6::Word(w) => Ok(w as *const c_char),
        _ => unreachable!(),
    }
}

pub(crate) fn call_str2col(cx: &mut Cx, s: *const c_char) -> RResult<c_uint> {
    let Some(f) = graphics_state(cx).ptr_str2col.get() else {
        return Err(cx.error("package grDevices must be loaded"));
    };
    // SAFETY: `f` is `inR_GE_str2col` registered by `grDevices`.
    let res = unsafe { cx.call_c(f, [s as usize], 0)? };
    match res {
        Native6::Word(w) => Ok(w as c_uint),
        _ => unreachable!(),
    }
}

pub(crate) fn call_str2col_str(cx: &mut Cx, s: &str) -> RResult<c_uint> {
    let cs = std::ffi::CString::new(s).map_err(|_| cx.error("embedded nul in color string"))?;
    call_str2col(cx, cs.as_ptr())
}

entry! {
    // R: colors.c:RGBpar
    [2] fn Rf_RGBpar(x: Sexp, i: c_int) -> c_uint => |cx, _s| {
        call_rgb_par3(cx, x.bind(cx).sexp(), i, 0xFFFF_FFFF)
    }

    // R: colors.c:RGBpar3
    [3] fn Rf_RGBpar3(x: Sexp, i: c_int, bg: c_uint) -> c_uint => |cx, _s| {
        let xs = x.bind(cx).sexp();
        call_rgb_par3(cx, xs, i, bg)
    }

    // R: colors.c:col2name
    [1] fn Rf_col2name(col: c_uint) -> *const c_char => |cx, _s| {
        call_col2name(cx, col)
    }

    // R: colors.c:R_GE_str2col
    [1] fn R_GE_str2col(s: *const c_char) -> c_uint => |cx, _s| {
        call_str2col(cx, s)
    }

    // ---- patterns.c ---------------------------------------------------------

    // R: patterns.c:R_GE_patternType
    [1] fn R_GE_patternType(pattern: Sexp) -> c_int => |cx, _s| {
        vec_elt_int(cx, pattern, 0)
    }

    // R: patterns.c:R_GE_linearGradientX1
    [1] fn R_GE_linearGradientX1(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_LINEAR_GRADIENT_PATTERN, "pattern is not a linear gradient")?;
        vec_elt_real(cx, pattern, 1, 0)
    }

    // R: patterns.c:R_GE_linearGradientY1
    [1] fn R_GE_linearGradientY1(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_LINEAR_GRADIENT_PATTERN, "pattern is not a linear gradient")?;
        vec_elt_real(cx, pattern, 2, 0)
    }

    // R: patterns.c:R_GE_linearGradientX2
    [1] fn R_GE_linearGradientX2(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_LINEAR_GRADIENT_PATTERN, "pattern is not a linear gradient")?;
        vec_elt_real(cx, pattern, 3, 0)
    }

    // R: patterns.c:R_GE_linearGradientY2
    [1] fn R_GE_linearGradientY2(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_LINEAR_GRADIENT_PATTERN, "pattern is not a linear gradient")?;
        vec_elt_real(cx, pattern, 4, 0)
    }

    // R: patterns.c:R_GE_linearGradientNumStops
    [1] fn R_GE_linearGradientNumStops(pattern: Sexp) -> c_int => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_LINEAR_GRADIENT_PATTERN, "pattern is not a linear gradient")?;
        vec_elt_len(cx, pattern, 5)
    }

    // R: patterns.c:R_GE_linearGradientStop
    [2] fn R_GE_linearGradientStop(pattern: Sexp, i: c_int) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_LINEAR_GRADIENT_PATTERN, "pattern is not a linear gradient")?;
        let Ok(pos) = usize::try_from(i) else {
            return Err(cx.error("invalid pattern object"));
        };
        vec_elt_real(cx, pattern, 5, pos)
    }

    // R: patterns.c:R_GE_linearGradientColour
    [2] fn R_GE_linearGradientColour(pattern: Sexp, i: c_int) -> c_uint => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_LINEAR_GRADIENT_PATTERN, "pattern is not a linear gradient")?;
        let cols = vec_elt_sexp(cx, pattern, 6)?;
        call_rgb_par3(cx, cols, i, R_TRANWHITE)
    }

    // R: patterns.c:R_GE_linearGradientExtend
    [1] fn R_GE_linearGradientExtend(pattern: Sexp) -> c_int => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_LINEAR_GRADIENT_PATTERN, "pattern is not a linear gradient")?;
        vec_elt_int(cx, pattern, 7)
    }

    // R: patterns.c:R_GE_radialGradientCX1
    [1] fn R_GE_radialGradientCX1(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        vec_elt_real(cx, pattern, 1, 0)
    }

    // R: patterns.c:R_GE_radialGradientCY1
    [1] fn R_GE_radialGradientCY1(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        vec_elt_real(cx, pattern, 2, 0)
    }

    // R: patterns.c:R_GE_radialGradientR1
    [1] fn R_GE_radialGradientR1(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        vec_elt_real(cx, pattern, 3, 0)
    }

    // R: patterns.c:R_GE_radialGradientCX2
    [1] fn R_GE_radialGradientCX2(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        vec_elt_real(cx, pattern, 4, 0)
    }

    // R: patterns.c:R_GE_radialGradientCY2
    [1] fn R_GE_radialGradientCY2(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        vec_elt_real(cx, pattern, 5, 0)
    }

    // R: patterns.c:R_GE_radialGradientR2
    [1] fn R_GE_radialGradientR2(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        vec_elt_real(cx, pattern, 6, 0)
    }

    // R: patterns.c:R_GE_radialGradientNumStops
    [1] fn R_GE_radialGradientNumStops(pattern: Sexp) -> c_int => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        vec_elt_len(cx, pattern, 7)
    }

    // R: patterns.c:R_GE_radialGradientStop
    [2] fn R_GE_radialGradientStop(pattern: Sexp, i: c_int) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        let Ok(pos) = usize::try_from(i) else {
            return Err(cx.error("invalid pattern object"));
        };
        vec_elt_real(cx, pattern, 7, pos)
    }

    // R: patterns.c:R_GE_radialGradientColour
    [2] fn R_GE_radialGradientColour(pattern: Sexp, i: c_int) -> c_uint => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        let cols = vec_elt_sexp(cx, pattern, 8)?;
        call_rgb_par3(cx, cols, i, R_TRANWHITE)
    }

    // R: patterns.c:R_GE_radialGradientExtend
    [1] fn R_GE_radialGradientExtend(pattern: Sexp) -> c_int => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_RADIAL_GRADIENT_PATTERN, "pattern is not a radial gradient")?;
        vec_elt_int(cx, pattern, 9)
    }

    // R: patterns.c:R_GE_tilingPatternFunction
    [1] fn R_GE_tilingPatternFunction(pattern: Sexp) -> Sexp => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_TILING_PATTERN, "pattern is not a tiling pattern")?;
        vec_elt_sexp(cx, pattern, 1)
    }

    // R: patterns.c:R_GE_tilingPatternX
    [1] fn R_GE_tilingPatternX(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_TILING_PATTERN, "pattern is not a tiling pattern")?;
        vec_elt_real(cx, pattern, 2, 0)
    }

    // R: patterns.c:R_GE_tilingPatternY
    [1] fn R_GE_tilingPatternY(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_TILING_PATTERN, "pattern is not a tiling pattern")?;
        vec_elt_real(cx, pattern, 3, 0)
    }

    // R: patterns.c:R_GE_tilingPatternWidth
    [1] fn R_GE_tilingPatternWidth(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_TILING_PATTERN, "pattern is not a tiling pattern")?;
        vec_elt_real(cx, pattern, 4, 0)
    }

    // R: patterns.c:R_GE_tilingPatternHeight
    [1] fn R_GE_tilingPatternHeight(pattern: Sexp) -> c_double => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_TILING_PATTERN, "pattern is not a tiling pattern")?;
        vec_elt_real(cx, pattern, 5, 0)
    }

    // R: patterns.c:R_GE_tilingPatternExtend
    [1] fn R_GE_tilingPatternExtend(pattern: Sexp) -> c_int => |cx, _s| {
        check_pattern_type(cx, pattern, R_GE_TILING_PATTERN, "pattern is not a tiling pattern")?;
        vec_elt_int(cx, pattern, 6)
    }

    // ---- clippath.c, mask.c, engine.c:R_GE_glyphFontPSname ------------------

    // R: clippath.c:R_GE_clipPathFillRule
    [1] fn R_GE_clipPathFillRule(path: Sexp) -> c_int => |cx, s| {
        let attr = s.capture(cx, |cx, o| {
            cx.build(o, |cx| Ok(robigo_rtbuiltins::attrib::get_attrib(cx, path.bind(cx), b"rule")?.unwrap_or_else(|| cx.nil())))
        })?;
        let v = attr.bind(cx).as_vector::<i32>().and_then(|iv| (!iv.is_empty()).then(|| iv.get(0)));
        match v {
            Some(x) => Ok(x),
            None => Err(cx.error("invalid clipPath rule")),
        }
    }

    // R: mask.c:R_GE_maskType
    [1] fn R_GE_maskType(mask: Sexp) -> c_int => |cx, s| {
        let attr = s.capture(cx, |cx, o| {
            cx.build(o, |cx| Ok(robigo_rtbuiltins::attrib::get_attrib(cx, mask.bind(cx), b"type")?.unwrap_or_else(|| cx.nil())))
        })?;
        let v = attr.bind(cx).as_vector::<i32>().and_then(|iv| (!iv.is_empty()).then(|| iv.get(0)));
        match v {
            Some(x) => Ok(x),
            None => Err(cx.error("invalid mask type")),
        }
    }

    // R: engine.c:R_GE_glyphInfoGlyphs
    [1] fn R_GE_glyphInfoGlyphs(glyph_info: Sexp) -> Sexp => |cx, s| {
        glyph_vector_elt(cx, s, glyph_info, GLYPH_INFO_GLYPHS)
    }

    // R: engine.c:R_GE_glyphInfoFonts
    [1] fn R_GE_glyphInfoFonts(glyph_info: Sexp) -> Sexp => |cx, s| {
        glyph_vector_elt(cx, s, glyph_info, GLYPH_INFO_FONTS)
    }

    // R: engine.c:R_GE_glyphID
    [1] fn R_GE_glyphID(glyphs: Sexp) -> Sexp => |cx, s| {
        glyph_vector_elt(cx, s, glyphs, GLYPH_ID)
    }

    // R: engine.c:R_GE_glyphX
    [1] fn R_GE_glyphX(glyphs: Sexp) -> Sexp => |cx, s| {
        glyph_vector_elt(cx, s, glyphs, GLYPH_X)
    }

    // R: engine.c:R_GE_glyphY
    [1] fn R_GE_glyphY(glyphs: Sexp) -> Sexp => |cx, s| {
        glyph_vector_elt(cx, s, glyphs, GLYPH_Y)
    }

    // R: engine.c:R_GE_glyphFont
    [1] fn R_GE_glyphFont(glyphs: Sexp) -> Sexp => |cx, s| {
        glyph_vector_elt(cx, s, glyphs, GLYPH_FONT)
    }

    // R: engine.c:R_GE_glyphSize
    [1] fn R_GE_glyphSize(glyphs: Sexp) -> Sexp => |cx, s| {
        glyph_vector_elt(cx, s, glyphs, GLYPH_SIZE)
    }

    // R: engine.c:R_GE_glyphColour
    [1] fn R_GE_glyphColour(glyphs: Sexp) -> Sexp => |cx, s| {
        glyph_vector_elt(cx, s, glyphs, GLYPH_COLOUR)
    }

    // R: engine.c:R_GE_glyphRotation
    [1] fn R_GE_glyphRotation(glyphs: Sexp) -> Sexp => |cx, s| {
        glyph_vector_elt(cx, s, glyphs, GLYPH_ROTATION)
    }

    // R: engine.c:R_GE_hasGlyphRotation
    [1] fn R_GE_hasGlyphRotation(glyphs: Sexp) -> c_int => |cx, _s| {
        Ok(c_int::from(r_length(cx, glyphs)? > GLYPH_ROTATION as c_int))
    }

    // R: engine.c:R_GE_glyphFontFile
    [1] fn R_GE_glyphFontFile(glyph_font: Sexp) -> *const c_char => |cx, _s| {
        glyph_font_str(cx, glyph_font, 0, "file")
    }

    // R: engine.c:R_GE_glyphFontIndex
    [1] fn R_GE_glyphFontIndex(glyph_font: Sexp) -> c_int => |cx, _s| {
        vec_elt_int(cx, glyph_font, 1)
    }

    // R: engine.c:R_GE_glyphFontFamily
    [1] fn R_GE_glyphFontFamily(glyph_font: Sexp) -> *const c_char => |cx, _s| {
        glyph_font_str(cx, glyph_font, 2, "family")
    }

    // R: engine.c:R_GE_glyphFontWeight
    [1] fn R_GE_glyphFontWeight(glyph_font: Sexp) -> c_double => |cx, _s| {
        vec_elt_real(cx, glyph_font, 3, 0)
    }

    // R: engine.c:R_GE_glyphFontStyle
    [1] fn R_GE_glyphFontStyle(glyph_font: Sexp) -> c_int => |cx, _s| {
        vec_elt_int(cx, glyph_font, 4)
    }

    // R: engine.c:R_GE_glyphFontPSname
    [1] fn R_GE_glyphFontPSname(glyph_font: Sexp) -> *const c_char => |cx, _s| {
        glyph_font_str(cx, glyph_font, GLYPH_FONT_PSNAME, "PSname")
    }

    // R: engine.c:R_GE_glyphFontNumVar
    [1] fn R_GE_glyphFontNumVar(glyph_font: Sexp) -> c_int => |cx, s| {
        let fv = glyph_vector_elt_root(cx, s, glyph_font, GLYPH_FONT_VAR)?;
        r_length(cx, fv)
    }

    // R: engine.c:R_GE_glyphFontVarAxis
    [2] fn R_GE_glyphFontVarAxis(glyph_font: Sexp, index: c_int) -> *const c_char => |cx, s| {
        let fv_root = glyph_vector_elt_root(cx, s, glyph_font, GLYPH_FONT_VAR)?;
        let n = r_length(cx, fv_root)?;
        if index < 0 || index >= n {
            return Err(cx.error("Index out of bounds"));
        }
        let names = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                Ok(robigo_rtbuiltins::attrib::get_attrib(cx, fv_root.bind(cx), b"names")?
                    .unwrap_or_else(|| cx.nil()))
            })
        })?;
        glyph_string_elt_cstr(cx, s, names, index as usize)
    }

    // R: engine.c:R_GE_glyphFontVarValue
    [2] fn R_GE_glyphFontVarValue(glyph_font: Sexp, index: c_int) -> c_double => |cx, s| {
        let fv_root = glyph_vector_elt_root(cx, s, glyph_font, GLYPH_FONT_VAR)?;
        let n = r_length(cx, fv_root)?;
        if index < 0 || index >= n {
            return Err(cx.error("Index out of bounds"));
        }
        let fv = fv_root.bind(cx);
        if let Some(rv) = fv.as_vector::<f64>() {
            return Ok(rv.get(index as usize));
        }
        if fv.sexptype() == REALSXP && fv.is_altrep() {
            return cx.altreal_elt(fv_root, index as usize);
        }
        let ty = crate::errors::r_type_to_char(fv);
        Err(cx.error(&format!("REAL() can only be applied to a 'numeric', not a '{ty}'")))
    }

    // R: engine.c:R_GE_glyphFontVarFormatted
    [2] fn R_GE_glyphFontVarFormatted(glyph_font: Sexp, index: c_int) -> *const c_char => |cx, s| {
        let fv_root = glyph_vector_elt_root(cx, s, glyph_font, GLYPH_FONT_VAR)?;
        let n = r_length(cx, fv_root)?;
        if index < 0 || index >= n {
            return Err(cx.error("Index out of bounds"));
        }
        let attr = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                Ok(robigo_rtbuiltins::attrib::get_attrib(cx, fv_root.bind(cx), b"formatted")?
                    .unwrap_or_else(|| cx.nil()))
            })
        })?;
        glyph_string_elt_cstr(cx, s, attr, index as usize)
    }
}

// R: memory.c:LENGTH, memory.c:CHK2
fn r_length(cx: &mut Cx, x: Root<'_>) -> RResult<c_int> {
    let r = x.bind(cx);
    let t = r.sexptype();
    if t == NILSXP {
        return Ok(0);
    }
    if robigo_heap::is_vector_type(t) {
        let n = match r.len() {
            Some(n) => n,
            None => cx.altrep_length(x)?,
        };
        return Ok(n as c_int);
    }
    let ty = crate::errors::r_type_to_char(r);
    Err(cx.error(&format!("LENGTH or similar applied to {ty} object")))
}

// R: memory.c:VECTOR_ELT
fn glyph_vector_elt_root<'s>(cx: &mut Cx, s: Scope<'s>, x: Root<'_>, idx: usize) -> RResult<Root<'s>> {
    let r = x.bind(cx);
    let t = r.sexptype();
    if !matches!(t, VECSXP | EXPRSXP | WEAKREFSXP) {
        let ty = crate::errors::r_type_to_char(r);
        return Err(cx.error(&format!("VECTOR_ELT() can only be applied to a 'list', not a '{ty}'")));
    }
    if r.is_altrep() {
        let n = cx.altrep_length(x)?;
        if idx >= n {
            return Err(cx.error(&format!("attempt access index {idx}/{n} in VECTOR_ELT")));
        }
        return s.capture(cx, |cx, o| cx.altlist_elt(x, idx, o));
    }
    if let Some(lv) = r.as_vector::<Ref<'_>>() {
        let n = lv.len();
        if idx >= n {
            return Err(cx.error(&format!("attempt access index {idx}/{n} in VECTOR_ELT")));
        }
        return Ok(s.root(cx, lv.get(idx)));
    }
    // `WEAKREFSXP`: standard 4-element SEXP vector (`[key, value, finalizer, next]`).
    let sx = r.sexp();
    // SAFETY: `sx` is a live non-ALTREP WEAKREFSXP of this isolate, whose payload is
    // `std_len()` live `Sexp` words (same layout as `VECSXP`/`EXPRSXP`).
    let elt = unsafe {
        let n = sx.std_len() as usize;
        if idx >= n {
            return Err(cx.error(&format!("attempt access index {idx}/{n} in VECTOR_ELT")));
        }
        let p = (sx.std_data() as *const Sexp).add(idx).read();
        Ref::from_sexp(p, cx)
    };
    Ok(s.root(cx, elt))
}

fn glyph_vector_elt(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, idx: usize) -> RResult<Sexp> {
    let elt = glyph_vector_elt_root(cx, s, x, idx)?;
    Ok(elt.bind(cx).sexp())
}

// R: memory.c:STRING_ELT, memory.c:R_CHAR
fn glyph_string_elt_cstr(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, idx: usize) -> RResult<*const c_char> {
    let r = x.bind(cx);
    if r.sexptype() != STRSXP {
        let ty = crate::errors::r_type_to_char(r);
        return Err(cx.error(&format!("STRING_ELT() can only be applied to a 'character vector', not a '{ty}'")));
    }
    if let Some(sv) = r.as_vector::<robigo_rtcore::Char<'_>>() {
        let n = sv.len();
        if idx >= n {
            return Err(cx.error(&format!("attempt access index {idx}/{n} in STRING_ELT")));
        }
        return Ok(sv.get(idx).bytes().as_ptr().cast::<c_char>());
    }
    let n = cx.altrep_length(x)?;
    if idx >= n {
        return Err(cx.error(&format!("attempt access index {idx}/{n} in STRING_ELT")));
    }
    let ch = s.capture(cx, |cx, o| cx.altstring_elt_root(x, idx, o))?;
    let ch_r = ch.bind(cx);
    let Some(c) = ch_r.as_char() else {
        let ty = crate::errors::r_type_to_char(ch_r);
        return Err(cx.error(&format!("CHAR() can only be applied to a 'CHARSXP', not a '{ty}'")));
    };
    Ok(c.bytes().as_ptr().cast::<c_char>())
}

fn glyph_font_str(cx: &mut Cx, glyph_font: Root<'_>, slot: usize, label: &str) -> RResult<*const c_char> {
    let p = glyph_font
        .bind(cx)
        .as_vector::<Ref<'_>>()
        .and_then(|lv| (slot < lv.len()).then(|| lv.get(slot)))
        .and_then(|elt| elt.as_vector::<robigo_rtcore::Char<'_>>())
        .and_then(|sv| (!sv.is_empty()).then(|| sv.get(0).bytes().as_ptr().cast::<c_char>()));
    match p {
        Some(ptr) => Ok(ptr),
        None => Err(cx.error(&format!("invalid glyphFont {label}"))),
    }
}
