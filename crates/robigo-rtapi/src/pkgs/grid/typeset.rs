//! Pure-Rust port of GNU R 4.6.2's `grid/src/typeset.c`.

use super::gpar::{GP_FILL, gcontext_from_gpar};
use super::grid::{get_device, get_viewport_transform};
use super::state::{GSS_GPAR, GSS_VP, grid_state_element};
use super::unit::transform_locn;
use super::util::{duplicate_root, mk_string, r_len, set_vec_elt, vec_elt};
use super::viewport::fill_viewport_context_from_viewport;
use crate::graphics::abi::{GE_INCHES, RGeGcontext};
use crate::graphics::{GEGlyph, GEMode, call_str2col, toDeviceX, toDeviceY};
use robigo_rtcore::{Char, Cx, RResult, Root, Scope, Sexp};
use std::ffi::{CString, c_int};

// R: grid/src/typeset.c:renderGlyphs
fn render_glyphs(
    cx: &mut Cx,
    s: Scope<'_>,
    runs: Root<'_>,
    glyph_info: Root<'_>,
    x: Root<'_>,
    y: Root<'_>,
    draw: bool,
) -> RResult<()> {
    let nruns = r_len(cx, runs);
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let mut gc = RGeGcontext::zeroed();
    gcontext_from_gpar(cx, s, gp_orig, 0, &mut gc, dd)?;
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let black = mk_string(cx, s, b"black")?;
    set_vec_elt(cx, currentgp, GP_FILL, black);

    let (vp_width_cm, vp_height_cm, transform, rotation_angle) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);

    if draw {
        super::util::with_c_device(cx, move || {
            // SAFETY: live GEDevDesc.
            unsafe { GEMode(1, dd) };
        })?;
    }

    let glyphs = vec_elt(cx, s, glyph_info, 0); // glyph_info_glyphs
    let fonts = vec_elt(cx, s, glyph_info, 1); // glyph_info_fonts
    let id_vec = vec_elt(cx, s, glyphs, 0); // glyph_id
    let n = r_len(cx, id_vec);
    let mut ids: Vec<c_int> = id_vec.bind(cx).as_vector::<i32>().and_then(|v| v.as_slice()).unwrap_or(&[]).to_vec();
    let mut gx = vec![0.0f64; n];
    let mut gy = vec![0.0f64; n];

    for i in 0..n {
        let (xx, yy) = transform_locn(cx, s, x, y, i, &vpc, &gc, vp_width_cm, vp_height_cm, dd, &transform)?;
        // SAFETY: live GEDevDesc.
        unsafe {
            gx[i] = toDeviceX(xx, GE_INCHES, dd);
            gy[i] = toDeviceY(yy, GE_INCHES, dd);
        }
    }

    let glyph_font_vec = vec_elt(cx, s, glyphs, 3); // glyph_font
    let glyph_size_vec = vec_elt(cx, s, glyphs, 4); // glyph_size
    let glyph_col_vec = vec_elt(cx, s, glyphs, 5); // glyph_colour
    let has_rot = r_len(cx, glyphs) > 6;
    let glyph_rot_vec = if has_rot { Some(vec_elt(cx, s, glyphs, 6)) } else { None };

    let n_fonts = r_len(cx, fonts);
    let mut offset = 0usize;
    for i in 0..nruns {
        let run_raw = runs
            .bind(cx)
            .as_vector::<i32>()
            .and_then(|v| (i < v.len()).then(|| v.get(i)))
            .ok_or_else(|| cx.error("invalid glyph run length"))?;
        if run_raw < 0 || run_raw == robigo_heap::NA_INTEGER {
            return Err(cx.error("invalid glyph run length"));
        }
        let run_length = run_raw as usize;
        if offset.checked_add(run_length).is_none_or(|end| end > ids.len() || end > n) {
            return Err(cx.error("invalid glyph run length"));
        }
        if run_length == 0 {
            continue;
        }
        let font_raw = glyph_font_vec
            .bind(cx)
            .as_vector::<i32>()
            .and_then(|v| (offset < v.len()).then(|| v.get(offset)))
            .ok_or_else(|| cx.error("invalid glyph font index"))?;
        if font_raw < 1 || font_raw == robigo_heap::NA_INTEGER || (font_raw as usize) > n_fonts {
            return Err(cx.error("invalid glyph font index"));
        }
        let font_idx = (font_raw - 1) as usize;
        let font_r = vec_elt(cx, s, fonts, font_idx);
        let font = font_r.bind(cx).sexp();
        let size = glyph_size_vec
            .bind(cx)
            .as_vector::<f64>()
            .and_then(|v| (offset < v.len()).then(|| v.get(offset)))
            .unwrap_or(12.0);
        let glyph_rot = glyph_rot_vec
            .and_then(|rv| rv.bind(cx).as_vector::<f64>().and_then(|v| (offset < v.len()).then(|| v.get(offset))))
            .unwrap_or(0.0);
        let final_rot = rotation_angle + glyph_rot;
        let col_bytes = glyph_col_vec
            .bind(cx)
            .as_vector::<Char<'_>>()
            .and_then(|v| (offset < v.len()).then(|| v.get(offset).bytes()))
            .unwrap_or(b"black");
        let trunc = &col_bytes[..col_bytes.len().min(50)];
        let cstr = CString::new(trunc).unwrap_or_else(|_| CString::new("black").unwrap());
        let colour = call_str2col(cx, cstr.as_ptr())? as c_int;
        let ids_ptr = ids.as_mut_ptr();
        let gx_ptr = gx.as_mut_ptr();
        let gy_ptr = gy.as_mut_ptr();
        super::util::with_c_device_roots(cx, &[font_r], move || {
            // SAFETY: live GEDevDesc, `offset + run_length <= ids.len() == gx.len() == gy.len()`,
            // and pinned font Sexp.
            unsafe {
                GEGlyph(
                    run_length as c_int,
                    ids_ptr.add(offset),
                    gx_ptr.add(offset),
                    gy_ptr.add(offset),
                    font,
                    size,
                    colour,
                    final_rot,
                    dd,
                );
            }
        })?;
        offset += run_length;
    }

    if draw {
        super::util::with_c_device(cx, move || {
            // SAFETY: live GEDevDesc.
            unsafe { GEMode(0, dd) };
        })?;
    }
    Ok(())
}

// R: grid/src/typeset.c:L_glyph
#[cold]
pub(crate) fn l_glyph(
    cx: &mut Cx,
    s: Scope<'_>,
    runs: Root<'_>,
    glyph_info: Root<'_>,
    x: Root<'_>,
    y: Root<'_>,
) -> RResult<Sexp> {
    render_glyphs(cx, s, runs, glyph_info, x, y, true)?;
    Ok(cx.nil().sexp())
}
