//! Pure-Rust port of GNU R 4.6.2's `grid/src/layout.c`.

use super::unit::{L_CM, make_unit, pure_null_unit, pure_null_unit_value, transform_height, transform_width};
use super::util::{alloc_real, int0, is_null, real0, set_real_elt, set_vec_elt, vec_elt};
use super::viewport::{
    LViewportContext, LViewportLocation, PVP_HEIGHTS, PVP_WIDTHS, viewport_height_cm, viewport_layout,
    viewport_layout_heights, viewport_layout_pos_col, viewport_layout_pos_row, viewport_layout_widths,
    viewport_width_cm,
};
use crate::graphics::abi::{GEDevDesc, RGeGcontext};
use robigo_rtcore::{Cx, RResult, Root, Scope};

pub(crate) const LAYOUT_NROW: usize = 0;
pub(crate) const LAYOUT_NCOL: usize = 1;
pub(crate) const LAYOUT_WIDTHS: usize = 2;
pub(crate) const LAYOUT_HEIGHTS: usize = 3;
pub(crate) const LAYOUT_VRESPECT: usize = 5;
pub(crate) const LAYOUT_MRESPECT: usize = 6;
pub(crate) const LAYOUT_VJUST: usize = 8;

fn layout_nrow(cx: &mut Cx, s: Scope<'_>, l: Root<'_>) -> usize {
    int0(cx, vec_elt(cx, s, l, LAYOUT_NROW)).max(0) as usize
}

fn layout_ncol(cx: &mut Cx, s: Scope<'_>, l: Root<'_>) -> usize {
    int0(cx, vec_elt(cx, s, l, LAYOUT_NCOL)).max(0) as usize
}

fn layout_widths<'s>(cx: &mut Cx, s: Scope<'s>, l: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, l, LAYOUT_WIDTHS)
}

fn layout_heights<'s>(cx: &mut Cx, s: Scope<'s>, l: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, l, LAYOUT_HEIGHTS)
}

fn layout_respect(cx: &mut Cx, s: Scope<'_>, l: Root<'_>) -> i32 {
    int0(cx, vec_elt(cx, s, l, LAYOUT_VRESPECT))
}

fn layout_hjust(cx: &mut Cx, s: Scope<'_>, l: Root<'_>) -> f64 {
    let vj = vec_elt(cx, s, l, LAYOUT_VJUST);
    vj.bind(cx).as_vector::<f64>().map_or(0.5, |v| v.get(0))
}

fn layout_vjust(cx: &mut Cx, s: Scope<'_>, l: Root<'_>) -> f64 {
    let vj = vec_elt(cx, s, l, LAYOUT_VJUST);
    vj.bind(cx).as_vector::<f64>().map_or(0.5, |v| v.get(1))
}

fn col_respected(cx: &mut Cx, s: Scope<'_>, col: usize, layout: Root<'_>) -> bool {
    let respect = layout_respect(cx, s, layout);
    if respect == 1 {
        return true;
    }
    let nrow = layout_nrow(cx, s, layout);
    let mresp = vec_elt(cx, s, layout, LAYOUT_MRESPECT);
    if let Some(iv) = mresp.bind(cx).as_vector::<i32>() {
        for i in 0..nrow {
            if iv.get(col * nrow + i) != 0 {
                return true;
            }
        }
    }
    false
}

fn row_respected(cx: &mut Cx, s: Scope<'_>, row: usize, layout: Root<'_>) -> bool {
    let respect = layout_respect(cx, s, layout);
    if respect == 1 {
        return true;
    }
    let nrow = layout_nrow(cx, s, layout);
    let ncol = layout_ncol(cx, s, layout);
    let mresp = vec_elt(cx, s, layout, LAYOUT_MRESPECT);
    if let Some(iv) = mresp.bind(cx).as_vector::<i32>() {
        for i in 0..ncol {
            if iv.get(i * nrow + row) != 0 {
                return true;
            }
        }
    }
    false
}

fn total_width(
    cx: &mut Cx,
    s: Scope<'_>,
    layout: Root<'_>,
    rel_widths: &[bool],
    parent_ctx: &LViewportContext,
    parent_gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let widths = layout_widths(cx, s, layout);
    let ncol = layout_ncol(cx, s, layout);
    let mut total = 0.0;
    for i in 0..ncol {
        if rel_widths[i] {
            total += transform_width(cx, s, widths, i, parent_ctx, parent_gc, 0.0, 0.0, 1, 0, dd)?;
        }
    }
    Ok(total)
}

fn total_height(
    cx: &mut Cx,
    s: Scope<'_>,
    layout: Root<'_>,
    rel_heights: &[bool],
    parent_ctx: &LViewportContext,
    parent_gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let heights = layout_heights(cx, s, layout);
    let nrow = layout_nrow(cx, s, layout);
    let mut total = 0.0;
    for i in 0..nrow {
        if rel_heights[i] {
            total += transform_height(cx, s, heights, i, parent_ctx, parent_gc, 0.0, 0.0, 1, 0, dd)?;
        }
    }
    Ok(total)
}

fn total_unrespected_width(
    cx: &mut Cx,
    s: Scope<'_>,
    layout: Root<'_>,
    rel_widths: &[bool],
    parent_ctx: &LViewportContext,
    parent_gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let widths = layout_widths(cx, s, layout);
    let ncol = layout_ncol(cx, s, layout);
    let mut total = 0.0;
    for i in 0..ncol {
        if rel_widths[i] && !col_respected(cx, s, i, layout) {
            total += transform_width(cx, s, widths, i, parent_ctx, parent_gc, 0.0, 0.0, 1, 0, dd)?;
        }
    }
    Ok(total)
}

fn total_unrespected_height(
    cx: &mut Cx,
    s: Scope<'_>,
    layout: Root<'_>,
    rel_heights: &[bool],
    parent_ctx: &LViewportContext,
    parent_gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<f64> {
    let heights = layout_heights(cx, s, layout);
    let nrow = layout_nrow(cx, s, layout);
    let mut total = 0.0;
    for i in 0..nrow {
        if rel_heights[i] && !row_respected(cx, s, i, layout) {
            total += transform_height(cx, s, heights, i, parent_ctx, parent_gc, 0.0, 0.0, 1, 0, dd)?;
        }
    }
    Ok(total)
}

fn sum_dims(dims: &[f64], from: usize, to: isize) -> f64 {
    if to < from as isize {
        return 0.0;
    }
    let mut s = 0.0;
    for i in from..=(to as usize) {
        s += dims[i];
    }
    s
}

#[allow(clippy::too_many_arguments)]
fn sub_region(
    cx: &mut Cx,
    s: Scope<'_>,
    layout: Root<'_>,
    minrow: usize,
    maxrow: usize,
    mincol: usize,
    maxcol: usize,
    widths: &[f64],
    heights: &[f64],
    parent_width_cm: f64,
    parent_height_cm: f64,
) -> (f64, f64, f64, f64) {
    let hjust = layout_hjust(cx, s, layout);
    let vjust = layout_vjust(cx, s, layout);
    let ncol = layout_ncol(cx, s, layout);
    let nrow = layout_nrow(cx, s, layout);
    let total_w = sum_dims(widths, 0, ncol as isize - 1);
    let total_h = sum_dims(heights, 0, nrow as isize - 1);
    let width = sum_dims(widths, mincol, maxcol as isize);
    let height = sum_dims(heights, minrow, maxrow as isize);
    let left = parent_width_cm * hjust - total_w * hjust + sum_dims(widths, 0, mincol as isize - 1);
    let bottom = parent_height_cm * vjust + (1.0 - vjust) * total_h - sum_dims(heights, 0, maxrow as isize);
    (left, bottom, width, height)
}

fn allocation_remaining(initial: f64, remaining: f64) -> bool {
    if initial == 0.0 {
        true
    } else if initial > 0.0 {
        remaining > 0.0
    } else {
        remaining < 0.0
    }
}

// R: grid/src/layout.c:calcViewportLayout
#[allow(clippy::too_many_arguments)]
pub(crate) fn calc_viewport_layout(
    cx: &mut Cx,
    s: Scope<'_>,
    viewport: Root<'_>,
    parent_width_cm: f64,
    parent_height_cm: f64,
    parent_ctx: &LViewportContext,
    parent_gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let layout = viewport_layout(cx, s, viewport);
    let ncol = layout_ncol(cx, s, layout);
    let nrow = layout_nrow(cx, s, layout);
    let widths = layout_widths(cx, s, layout);
    let heights = layout_heights(cx, s, layout);

    let mut npc_widths = vec![0.0f64; ncol];
    let mut npc_heights = vec![0.0f64; nrow];
    let mut rel_widths = vec![false; ncol];
    let mut rel_heights = vec![false; nrow];

    for i in 0..ncol {
        rel_widths[i] = pure_null_unit(cx, s, widths, i, dd)? != 0;
    }
    for i in 0..nrow {
        rel_heights[i] = pure_null_unit(cx, s, heights, i, dd)? != 0;
    }

    let mut reduced_w = parent_width_cm;
    let mut reduced_h = parent_height_cm;
    for i in 0..ncol {
        if !rel_widths[i] {
            npc_widths[i] =
                transform_width(cx, s, widths, i, parent_ctx, parent_gc, parent_width_cm, parent_height_cm, 0, 0, dd)?
                    * 2.54;
            reduced_w -= npc_widths[i];
        }
    }
    for i in 0..nrow {
        if !rel_heights[i] {
            npc_heights[i] = transform_height(
                cx,
                s,
                heights,
                i,
                parent_ctx,
                parent_gc,
                parent_width_cm,
                parent_height_cm,
                0,
                0,
                dd,
            )? * 2.54;
            reduced_h -= npc_heights[i];
        }
    }

    // Allocate respected
    if allocation_remaining(parent_width_cm, reduced_w) || allocation_remaining(parent_height_cm, reduced_h) {
        let respect = layout_respect(cx, s, layout);
        if respect > 0 {
            let sum_w = total_width(cx, s, layout, &rel_widths, parent_ctx, parent_gc, dd)?;
            let sum_h = total_height(cx, s, layout, &rel_heights, parent_ctx, parent_gc, dd)?;
            let temp_w = reduced_w;
            let temp_h = reduced_h;
            let (mut denom, mut mult) = if temp_h * sum_w > sum_h * temp_w { (sum_w, temp_w) } else { (sum_h, temp_h) };
            for i in 0..ncol {
                if rel_widths[i] && col_respected(cx, s, i, layout) {
                    if sum_h == 0.0 {
                        denom = sum_w;
                        mult = temp_w;
                    }
                    npc_widths[i] = pure_null_unit_value(cx, s, widths, i)? / denom * mult;
                    reduced_w -= npc_widths[i];
                }
            }
            for i in 0..nrow {
                if rel_heights[i] && row_respected(cx, s, i, layout) {
                    if sum_w == 0.0 {
                        denom = sum_h;
                        mult = temp_h;
                    }
                    npc_heights[i] = pure_null_unit_value(cx, s, heights, i)? / denom * mult;
                    reduced_h -= npc_heights[i];
                }
            }
        }
    } else {
        for i in 0..ncol {
            if rel_widths[i] && col_respected(cx, s, i, layout) {
                npc_widths[i] = 0.0;
            }
        }
        for i in 0..nrow {
            if rel_heights[i] && row_respected(cx, s, i, layout) {
                npc_heights[i] = 0.0;
            }
        }
    }

    // Allocate remaining widths
    if allocation_remaining(parent_width_cm, reduced_w) {
        let sum_w = total_unrespected_width(cx, s, layout, &rel_widths, parent_ctx, parent_gc, dd)?;
        if sum_w > 0.0 {
            for i in 0..ncol {
                if rel_widths[i] && !col_respected(cx, s, i, layout) {
                    npc_widths[i] = reduced_w
                        * transform_width(cx, s, widths, i, parent_ctx, parent_gc, 0.0, 0.0, 1, 0, dd)?
                        / sum_w;
                }
            }
        } else {
            for i in 0..ncol {
                if rel_widths[i] && !col_respected(cx, s, i, layout) {
                    npc_widths[i] = 0.0;
                }
            }
        }
    } else {
        for i in 0..ncol {
            if rel_widths[i] && !col_respected(cx, s, i, layout) {
                npc_widths[i] = 0.0;
            }
        }
    }

    // Allocate remaining heights
    if allocation_remaining(parent_height_cm, reduced_h) {
        let sum_h = total_unrespected_height(cx, s, layout, &rel_heights, parent_ctx, parent_gc, dd)?;
        if sum_h > 0.0 {
            for i in 0..nrow {
                if rel_heights[i] && !row_respected(cx, s, i, layout) {
                    npc_heights[i] = reduced_h
                        * transform_height(cx, s, heights, i, parent_ctx, parent_gc, 0.0, 0.0, 1, 0, dd)?
                        / sum_h;
                }
            }
        } else {
            for i in 0..nrow {
                if rel_heights[i] && !row_respected(cx, s, i, layout) {
                    npc_heights[i] = 0.0;
                }
            }
        }
    } else {
        for i in 0..nrow {
            if rel_heights[i] && !row_respected(cx, s, i, layout) {
                npc_heights[i] = 0.0;
            }
        }
    }

    let cur_w = alloc_real(cx, s, ncol)?;
    for (i, &w) in npc_widths.iter().enumerate() {
        set_real_elt(cx, cur_w, i, w);
    }
    let cur_h = alloc_real(cx, s, nrow)?;
    for (i, &h) in npc_heights.iter().enumerate() {
        set_real_elt(cx, cur_h, i, h);
    }
    set_vec_elt(cx, viewport, PVP_WIDTHS, cur_w);
    set_vec_elt(cx, viewport, PVP_HEIGHTS, cur_h);
    Ok(())
}

// R: grid/src/layout.c:checkPosRowPosCol
pub(crate) fn check_pos_row_pos_col(cx: &mut Cx, s: Scope<'_>, vp: Root<'_>, parent: Root<'_>) -> RResult<()> {
    let playout = viewport_layout(cx, s, parent);
    let ncol = layout_ncol(cx, s, playout) as i32;
    let nrow = layout_nrow(cx, s, playout) as i32;
    let lrow = viewport_layout_pos_row(cx, s, vp);
    if !is_null(cx, lrow)
        && let Some(iv) = lrow.bind(cx).as_vector::<i32>()
        && (iv.get(0) < 1 || iv.get(1) > nrow)
    {
        return Err(cx.error("invalid 'layout.pos.row'"));
    }
    let lcol = viewport_layout_pos_col(cx, s, vp);
    if !is_null(cx, lcol)
        && let Some(iv) = lcol.bind(cx).as_vector::<i32>()
        && (iv.get(0) < 1 || iv.get(1) > ncol)
    {
        return Err(cx.error("invalid 'layout.pos.col'"));
    }
    Ok(())
}

// R: grid/src/layout.c:calcViewportLocationFromLayout
pub(crate) fn calc_viewport_location_from_layout<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    layout_pos_row: Root<'_>,
    layout_pos_col: Root<'_>,
    parent: Root<'_>,
) -> RResult<LViewportLocation<'s>> {
    let layout = viewport_layout(cx, s, parent);
    let nrow = layout_nrow(cx, s, layout);
    let ncol = layout_ncol(cx, s, layout);
    let (minrow, maxrow) = if is_null(cx, layout_pos_row) {
        if nrow == 0 {
            return Err(cx.error("invalid 'layout.pos.row'"));
        }
        (0, nrow - 1)
    } else {
        let Some(iv) = layout_pos_row.bind(cx).as_vector::<i32>().filter(|v| v.len() >= 2) else {
            return Err(cx.error("invalid 'layout.pos.row'"));
        };
        let (r0, r1) = (iv.get(0), iv.get(1));
        if r0 < 1 || r1 < r0 || (r1 as usize) > nrow {
            return Err(cx.error("invalid 'layout.pos.row'"));
        }
        ((r0 - 1) as usize, (r1 - 1) as usize)
    };
    let (mincol, maxcol) = if is_null(cx, layout_pos_col) {
        if ncol == 0 {
            return Err(cx.error("invalid 'layout.pos.col'"));
        }
        (0, ncol - 1)
    } else {
        let Some(iv) = layout_pos_col.bind(cx).as_vector::<i32>().filter(|v| v.len() >= 2) else {
            return Err(cx.error("invalid 'layout.pos.col'"));
        };
        let (c0, c1) = (iv.get(0), iv.get(1));
        if c0 < 1 || c1 < c0 || (c1 as usize) > ncol {
            return Err(cx.error("invalid 'layout.pos.col'"));
        }
        ((c0 - 1) as usize, (c1 - 1) as usize)
    };
    let lw = viewport_layout_widths(cx, s, parent);
    let lh = viewport_layout_heights(cx, s, parent);
    let w_slice = lw.bind(cx).as_vector::<f64>().and_then(|v| v.as_slice()).unwrap_or(&[]).to_vec();
    let h_slice = lh.bind(cx).as_vector::<f64>().and_then(|v| v.as_slice()).unwrap_or(&[]).to_vec();
    let pw_cm = real0(cx, viewport_width_cm(cx, s, parent));
    let ph_cm = real0(cx, viewport_height_cm(cx, s, parent));
    let (x, y, width, height) =
        sub_region(cx, s, layout, minrow, maxrow, mincol, maxcol, &w_slice, &h_slice, pw_cm, ph_cm);
    Ok(LViewportLocation {
        x: make_unit(cx, s, x, L_CM)?,
        y: make_unit(cx, s, y, L_CM)?,
        width: make_unit(cx, s, width, L_CM)?,
        height: make_unit(cx, s, height, L_CM)?,
        hjust: 0.0,
        vjust: 0.0,
    })
}
