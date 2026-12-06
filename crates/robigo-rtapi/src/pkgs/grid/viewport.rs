//! Pure-Rust port of GNU R 4.6.2's `grid/src/viewport.c`.

use super::gpar::gcontext_from_gpar;
use super::grid::{do_set_viewport, get_device_size};
use super::just::justification;
use super::layout::{calc_viewport_layout, calc_viewport_location_from_layout, check_pos_row_pos_col};
use super::matrix::{LTransform, identity, multiply, rotation, translation};
use super::state::{GSS_GPAR, GSS_VP, grid_state_element, set_grid_state_element};
use super::unit::{
    transform_height_to_inches, transform_width_to_inches, transform_x_to_inches, transform_y_to_inches,
};
use super::util::{
    alloc_int, alloc_real, call_grid_fn, is_null, numeric, real0, scalar_real, set_int_elt, set_real_elt, set_vec_elt,
    vec_elt,
};
use crate::graphics::abi::{GEDevDesc, RGeGcontext};
use robigo_rtcore::types::LGLSXP;
use robigo_rtcore::{Cx, RResult, Root, Scope};

// Viewport slot indices (grid.h)
pub(crate) const VP_X: usize = 0;
pub(crate) const VP_Y: usize = 1;
pub(crate) const VP_WIDTH: usize = 2;
pub(crate) const VP_HEIGHT: usize = 3;
pub(crate) const VP_GP: usize = 5;
pub(crate) const VP_CLIP: usize = 6;
pub(crate) const VP_XSCALE: usize = 7;
pub(crate) const VP_YSCALE: usize = 8;
pub(crate) const VP_ANGLE: usize = 9;
pub(crate) const VP_LAYOUT: usize = 10;
pub(crate) const VP_VALIDJUST: usize = 13;
pub(crate) const VP_VALIDLPOSROW: usize = 14;
pub(crate) const VP_VALIDLPOSCOL: usize = 15;
pub(crate) const VP_NAME: usize = 16;
pub(crate) const VP_MASK: usize = 31;

// Additional pushedvp slot indices
pub(crate) const PVP_PARENTGPAR: usize = 17;
pub(crate) const PVP_GPAR: usize = 18;
pub(crate) const PVP_TRANS: usize = 19;
pub(crate) const PVP_WIDTHS: usize = 20;
pub(crate) const PVP_HEIGHTS: usize = 21;
pub(crate) const PVP_WIDTHCM: usize = 22;
pub(crate) const PVP_HEIGHTCM: usize = 23;
pub(crate) const PVP_ROTATION: usize = 24;
pub(crate) const PVP_CLIPRECT: usize = 25;
pub(crate) const PVP_PARENT: usize = 26;
pub(crate) const PVP_CHILDREN: usize = 27;
pub(crate) const PVP_DEVWIDTHCM: usize = 28;
pub(crate) const PVP_DEVHEIGHTCM: usize = 29;
pub(crate) const PVP_CLIPPATH: usize = 30;
pub(crate) const PVP_MASK: usize = 32;

#[derive(Clone, Copy)]
pub(crate) struct LViewportLocation<'s> {
    pub(crate) x: Root<'s>,
    pub(crate) y: Root<'s>,
    pub(crate) width: Root<'s>,
    pub(crate) height: Root<'s>,
    pub(crate) hjust: f64,
    pub(crate) vjust: f64,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct LViewportContext {
    pub(crate) xscalemin: f64,
    pub(crate) xscalemax: f64,
    pub(crate) yscalemin: f64,
    pub(crate) yscalemax: f64,
}

pub(crate) fn viewport_x<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, VP_X)
}
pub(crate) fn viewport_y<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, VP_Y)
}
pub(crate) fn viewport_width<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, VP_WIDTH)
}
pub(crate) fn viewport_height<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, VP_HEIGHT)
}
pub(crate) fn viewport_clip_sxp<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, VP_CLIP)
}
pub(crate) fn viewport_clip(cx: &Cx, s: Scope<'_>, vp: Root<'_>) -> i32 {
    let c = vec_elt(cx, s, vp, VP_CLIP);
    c.bind(cx).as_vector::<robigo_rtcore::Lgl>().map_or(0, |v| v.get(0).0)
}
pub(crate) fn viewport_mask_sxp<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, VP_MASK)
}
pub(crate) fn viewport_mask(cx: &mut Cx, s: Scope<'_>, vp: Root<'_>) -> RResult<bool> {
    let mask = viewport_mask_sxp(cx, s, vp);
    if mask.bind(cx).sexptype() != LGLSXP {
        return Err(cx.error("Mask is not logical value ('none' or 'inherit')"));
    }
    let v = robigo_rtbuiltins::util::as_logical(cx, mask.bind(cx));
    Ok(v == 1)
}
pub(crate) fn viewport_xscale_min(cx: &Cx, vp: Root<'_>) -> f64 {
    let r = vp.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().get(VP_XSCALE);
    if let Some(rv) = r.as_vector::<f64>() {
        rv.get(0)
    } else if let Some(iv) = r.as_vector::<i32>() {
        let v = iv.get(0);
        if v == robigo_heap::NA_INTEGER { robigo_heap::NA_REAL } else { v as f64 }
    } else {
        robigo_heap::NA_REAL
    }
}
pub(crate) fn viewport_xscale_max(cx: &Cx, vp: Root<'_>) -> f64 {
    let r = vp.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().get(VP_XSCALE);
    if let Some(rv) = r.as_vector::<f64>() {
        rv.get(1)
    } else if let Some(iv) = r.as_vector::<i32>() {
        let v = iv.get(1);
        if v == robigo_heap::NA_INTEGER { robigo_heap::NA_REAL } else { v as f64 }
    } else {
        robigo_heap::NA_REAL
    }
}
pub(crate) fn viewport_yscale_min(cx: &Cx, vp: Root<'_>) -> f64 {
    let r = vp.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().get(VP_YSCALE);
    if let Some(rv) = r.as_vector::<f64>() {
        rv.get(0)
    } else if let Some(iv) = r.as_vector::<i32>() {
        let v = iv.get(0);
        if v == robigo_heap::NA_INTEGER { robigo_heap::NA_REAL } else { v as f64 }
    } else {
        robigo_heap::NA_REAL
    }
}
pub(crate) fn viewport_yscale_max(cx: &Cx, vp: Root<'_>) -> f64 {
    let r = vp.bind(cx).as_vector::<robigo_rtcore::Ref<'_>>().unwrap().get(VP_YSCALE);
    if let Some(rv) = r.as_vector::<f64>() {
        rv.get(1)
    } else if let Some(iv) = r.as_vector::<i32>() {
        let v = iv.get(1);
        if v == robigo_heap::NA_INTEGER { robigo_heap::NA_REAL } else { v as f64 }
    } else {
        robigo_heap::NA_REAL
    }
}
pub(crate) fn viewport_angle(cx: &mut Cx, s: Scope<'_>, vp: Root<'_>) -> f64 {
    let a = vec_elt(cx, s, vp, VP_ANGLE);
    numeric(cx, a, 0)
}
pub(crate) fn viewport_layout<'s>(cx: &Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, VP_LAYOUT)
}
pub(crate) fn viewport_hjust(cx: &mut Cx, s: Scope<'_>, vp: Root<'_>) -> f64 {
    let vj = vec_elt(cx, s, vp, VP_VALIDJUST);
    vj.bind(cx).as_vector::<f64>().map_or(0.5, |v| v.get(0))
}
pub(crate) fn viewport_vjust(cx: &mut Cx, s: Scope<'_>, vp: Root<'_>) -> f64 {
    let vj = vec_elt(cx, s, vp, VP_VALIDJUST);
    vj.bind(cx).as_vector::<f64>().map_or(0.5, |v| v.get(1))
}
pub(crate) fn viewport_layout_pos_row<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, VP_VALIDLPOSROW)
}
pub(crate) fn viewport_layout_pos_col<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, VP_VALIDLPOSCOL)
}
pub(crate) fn viewport_gpar<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_GPAR)
}
pub(crate) fn viewport_transform<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_TRANS)
}
pub(crate) fn viewport_layout_widths<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_WIDTHS)
}
pub(crate) fn viewport_layout_heights<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_HEIGHTS)
}
pub(crate) fn viewport_width_cm<'s>(cx: &Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_WIDTHCM)
}
pub(crate) fn viewport_height_cm<'s>(cx: &Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_HEIGHTCM)
}
pub(crate) fn viewport_rotation<'s>(cx: &Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_ROTATION)
}
pub(crate) fn viewport_clip_rect<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_CLIPRECT)
}
pub(crate) fn viewport_parent<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_PARENT)
}
pub(crate) fn viewport_children<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_CHILDREN)
}
pub(crate) fn viewport_parent_gpar<'s>(cx: &mut Cx, s: Scope<'s>, vp: Root<'_>) -> Root<'s> {
    vec_elt(cx, s, vp, PVP_PARENTGPAR)
}

pub(crate) fn fill_viewport_location_from_viewport<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    vp: Root<'_>,
) -> LViewportLocation<'s> {
    LViewportLocation {
        x: viewport_x(cx, s, vp),
        y: viewport_y(cx, s, vp),
        width: viewport_width(cx, s, vp),
        height: viewport_height(cx, s, vp),
        hjust: viewport_hjust(cx, s, vp),
        vjust: viewport_vjust(cx, s, vp),
    }
}

pub(crate) fn fill_viewport_context_from_viewport(cx: &Cx, vp: Root<'_>) -> LViewportContext {
    LViewportContext {
        xscalemin: viewport_xscale_min(cx, vp),
        xscalemax: viewport_xscale_max(cx, vp),
        yscalemin: viewport_yscale_min(cx, vp),
        yscalemax: viewport_yscale_max(cx, vp),
    }
}

pub(crate) fn gcontext_from_viewport(
    cx: &mut Cx,
    s: Scope<'_>,
    vp: Root<'_>,
    gc: &mut RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let gp = viewport_gpar(cx, s, vp);
    gcontext_from_gpar(cx, s, gp, 0, gc, dd)
}

// R: grid/src/viewport.c:calcViewportTransform
pub(crate) fn calc_viewport_transform(
    cx: &mut Cx,
    s: Scope<'_>,
    vp: Root<'_>,
    parent: Root<'_>,
    incremental: bool,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let parent_width_cm: f64;
    let parent_height_cm: f64;
    let parent_angle: f64;
    let mut parent_transform: LTransform = identity();
    let parent_context: LViewportContext;
    let mut parent_gc = RGeGcontext::zeroed();
    let vpl: LViewportLocation<'_>;

    if is_null(cx, parent) {
        let (pw, ph) = get_device_size(cx, dd)?;
        parent_width_cm = pw;
        parent_height_cm = ph;
        parent_context = LViewportContext { xscalemin: 0.0, xscalemax: 1.0, yscalemin: 0.0, yscalemax: 1.0 };
        parent_gc.ps = 10.0;
        parent_gc.lineheight = 1.2;
        parent_gc.cex = 1.0;
        parent_gc.fontface = 1;
        parent_gc.fontfamily[0] = 0;
        parent_angle = 0.0;
        vpl = fill_viewport_location_from_viewport(cx, s, vp);
    } else {
        if !incremental {
            let grand = viewport_parent(cx, s, parent);
            calc_viewport_transform(cx, s, parent, grand, false, dd)?;
        }
        parent_width_cm = real0(cx, viewport_width_cm(cx, s, parent));
        parent_height_cm = real0(cx, viewport_height_cm(cx, s, parent));
        parent_angle = real0(cx, viewport_rotation(cx, s, parent));
        let pt = viewport_transform(cx, s, parent);
        if let Some(rv) = pt.bind(cx).as_vector::<f64>() {
            for i in 0..3 {
                for j in 0..3 {
                    parent_transform[i][j] = rv.get(i + 3 * j);
                }
            }
        }
        parent_context = fill_viewport_context_from_viewport(cx, parent);
        let pgp = viewport_parent_gpar(cx, s, vp);
        gcontext_from_gpar(cx, s, pgp, 0, &mut parent_gc, dd)?;

        let lpos_row = viewport_layout_pos_row(cx, s, vp);
        let lpos_col = viewport_layout_pos_col(cx, s, vp);
        let playout = viewport_layout(cx, s, parent);
        if (is_null(cx, lpos_row) && is_null(cx, lpos_col)) || is_null(cx, playout) {
            vpl = fill_viewport_location_from_viewport(cx, s, vp);
        } else {
            check_pos_row_pos_col(cx, s, vp, parent)?;
            vpl = calc_viewport_location_from_layout(cx, s, lpos_row, lpos_col, parent)?;
        }
    }

    let x_inches =
        transform_x_to_inches(cx, s, vpl.x, 0, &parent_context, &parent_gc, parent_width_cm, parent_height_cm, dd)?;
    let y_inches =
        transform_y_to_inches(cx, s, vpl.y, 0, &parent_context, &parent_gc, parent_width_cm, parent_height_cm, dd)?;
    let vp_width_cm = transform_width_to_inches(
        cx,
        s,
        vpl.width,
        0,
        &parent_context,
        &parent_gc,
        parent_width_cm,
        parent_height_cm,
        dd,
    )? * 2.54;
    let vp_height_cm = transform_height_to_inches(
        cx,
        s,
        vpl.height,
        0,
        &parent_context,
        &parent_gc,
        parent_width_cm,
        parent_height_cm,
        dd,
    )? * 2.54;

    if !x_inches.is_finite() || !y_inches.is_finite() || !vp_width_cm.is_finite() || !vp_height_cm.is_finite() {
        return Err(cx.error("non-finite location and/or size for viewport"));
    }

    let (xadj, yadj) = justification(vp_width_cm, vp_height_cm, vpl.hjust, vpl.vjust);
    let this_loc = translation(x_inches, y_inches);
    let angle = viewport_angle(cx, s, vp);
    let this_rot = if angle != 0.0 { rotation(angle) } else { identity() };
    let this_just = translation(xadj / 2.54, yadj / 2.54);
    let temp = multiply(&this_just, &this_rot);
    let this_trans = multiply(&temp, &this_loc);
    let transform = multiply(&this_trans, &parent_transform);
    let rotation_angle = parent_angle + angle;

    if !is_null(cx, viewport_layout(cx, s, vp)) {
        let vpc = fill_viewport_context_from_viewport(cx, vp);
        let mut gc = RGeGcontext::zeroed();
        gcontext_from_viewport(cx, s, vp, &mut gc, dd)?;
        calc_viewport_layout(cx, s, vp, vp_width_cm, vp_height_cm, &vpc, &gc, dd)?;
    }

    let cur_w = scalar_real(cx, s, vp_width_cm)?;
    let cur_h = scalar_real(cx, s, vp_height_cm)?;
    let cur_r = scalar_real(cx, s, rotation_angle)?;
    let cur_t = alloc_real(cx, s, 9)?;
    for i in 0..3 {
        for j in 0..3 {
            set_real_elt(cx, cur_t, i + 3 * j, transform[i][j]);
        }
    }
    let dims = alloc_int(cx, s, 2)?;
    set_int_elt(cx, dims, 0, 3);
    set_int_elt(cx, dims, 1, 3);
    robigo_rtbuiltins::attrib::set::set_attrib(cx, cur_t, b"dim", dims)?;

    set_vec_elt(cx, vp, PVP_WIDTHCM, cur_w);
    set_vec_elt(cx, vp, PVP_HEIGHTCM, cur_h);
    set_vec_elt(cx, vp, PVP_ROTATION, cur_r);
    set_vec_elt(cx, vp, PVP_TRANS, cur_t);
    Ok(())
}

// R: grid/src/viewport.c:initVP
pub(crate) fn init_vp(cx: &mut Cx, s: Scope<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    let currentgp = grid_state_element(cx, s, dd, GSS_GPAR);
    let vp = call_grid_fn(cx, s, b"grid.top.level.vp", &[])?;
    // SAFETY: live GEDevDesc / DevDesc.
    let (left, right, bottom, top) = unsafe {
        let dev = (*dd).dev;
        ((*dev).left, (*dev).right, (*dev).bottom, (*dev).top)
    };
    let xscale = alloc_real(cx, s, 2)?;
    set_real_elt(cx, xscale, 0, left);
    set_real_elt(cx, xscale, 1, right);
    set_vec_elt(cx, vp, VP_XSCALE, xscale);

    let yscale = alloc_real(cx, s, 2)?;
    set_real_elt(cx, yscale, 0, bottom);
    set_real_elt(cx, yscale, 1, top);
    set_vec_elt(cx, vp, VP_YSCALE, yscale);
    set_vec_elt(cx, vp, PVP_GPAR, currentgp);

    let vp = do_set_viewport(cx, s, vp, true, true, dd)?;
    set_grid_state_element(cx, dd, GSS_VP, vp);
    Ok(())
}
