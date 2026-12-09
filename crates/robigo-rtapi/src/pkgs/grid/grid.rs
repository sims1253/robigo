//! Pure-Rust port of GNU R 4.6.2's `grid/src/grid.c` (device management,
//! viewports, display list, conversion functions, and layoutRegion).

use super::clippath::{is_clip_path, resolve_clip_path};
use super::gpar::{GP_FILL, gcontext_from_gpar, init_gcontext, init_gpar, resolve_gpar, update_gcontext};
use super::layout::calc_viewport_location_from_layout;
use super::mask::{is_mask, resolve_mask};
use super::matrix::LTransform;
use super::state::{
    GSS_CURRGROB, GSS_DL, GSS_DLINDEX, GSS_DLON, GSS_ENGINEDLON, GSS_ENGINERECORDING, GSS_GPAR, GSS_GRIDDEVICE,
    GSS_RESOLVINGPATH, GSS_VP, grid_callback_fn, grid_eval_env, grid_register_index, grid_state_element, init_dl,
    set_grid_eval_env, set_grid_register_index, set_grid_state_element,
};
use super::unit::{
    L_NATIVE, L_NPC, make_unit, transform_dimn, transform_height_to_inches, transform_locn, transform_wh_from_inches,
    transform_wh_from_npc, transform_wh_to_npc, transform_width_to_inches, transform_x_to_inches,
    transform_xy_from_inches, transform_xy_from_npc, transform_xy_to_npc, transform_y_to_inches, unit_length,
    unit_unit, unit_value,
};
use super::util::{
    alloc_list_vec, alloc_real, as_logical_scalar, call_grid_fn, duplicate_root, get_list_element, int0, is_null, lgl0,
    mk_string, r_len, real0, scalar_int, scalar_logical, scalar_real, set_list_element, set_real_elt, set_vec_elt,
    shared_logical, vec_elt,
};
use super::viewport::{
    PVP_CHILDREN, PVP_CLIPPATH, PVP_CLIPRECT, PVP_DEVHEIGHTCM, PVP_DEVWIDTHCM, PVP_GPAR, PVP_MASK, PVP_PARENT,
    PVP_PARENTGPAR, VP_GP, VP_NAME, calc_viewport_transform, fill_viewport_context_from_viewport,
    gcontext_from_viewport, init_vp, viewport_children, viewport_clip, viewport_clip_rect, viewport_clip_sxp,
    viewport_height_cm, viewport_layout, viewport_mask, viewport_mask_sxp, viewport_parent, viewport_rotation,
    viewport_transform, viewport_width_cm,
};
use crate::graphics::abi::{GE_INCHES, GEDevDesc, R_GE_GROUP, RGeGcontext};
use crate::graphics::{
    GENewPage, GESetClip, GEdeviceDirty, GEdirtyDevice, current_device_impl, ge_register_system, ge_unregister_system,
    init_display_list_impl, toDeviceHeight, toDeviceWidth, toDeviceX, toDeviceY,
};
use robigo_rtcore::types::PROMSXP;
use robigo_rtcore::{Char, Cx, RResult, Root, Scope, Sexp};

// R: grid/src/grid.c:getDeviceSize
pub(crate) fn get_device_size(cx: &mut Cx, dd: *mut GEDevDesc) -> RResult<(f64, f64)> {
    if dd.is_null() {
        return Ok((0.0, 0.0));
    }
    super::util::with_c_device(cx, move || {
        // SAFETY: live GEDevDesc / DevDesc.
        unsafe {
            let dev = (*dd).dev;
            if dev.is_null() {
                return (0.0, 0.0);
            }
            let (mut left, mut right, mut bottom, mut top) = (0.0, 0.0, 0.0, 0.0);
            if let Some(sz) = (*dev).size {
                sz(&mut left, &mut right, &mut bottom, &mut top, dev);
            }
            let w = (right - left).abs() * (*dev).ipr[0] * 2.54;
            let h = (top - bottom).abs() * (*dev).ipr[1] * 2.54;
            (w, h)
        }
    })
}

// R: grid/src/grid.c:deviceChanged
fn device_changed(cx: &mut Cx, s: Scope<'_>, dev_w: f64, dev_h: f64, currentvp: Root<'_>) -> bool {
    let mut changed = false;
    let pw = vec_elt(cx, s, currentvp, PVP_DEVWIDTHCM);
    if pw.bind(cx).as_vector::<f64>().is_some_and(|rv| (rv.get(0) - dev_w).abs() > 1e-6) {
        changed = true;
        set_real_elt(cx, pw, 0, dev_w);
    }
    let ph = vec_elt(cx, s, currentvp, PVP_DEVHEIGHTCM);
    if ph.bind(cx).as_vector::<f64>().is_some_and(|rv| (rv.get(0) - dev_h).abs() > 1e-6) {
        changed = true;
        set_real_elt(cx, ph, 0, dev_h);
    }
    changed
}

// R: grid/src/grid.c:L_initGrid
#[cold]
pub(crate) fn l_init_grid(cx: &mut Cx, _s: Scope<'_>, eval_env: Root<'_>) -> RResult<Sexp> {
    set_grid_eval_env(cx, eval_env);
    let _ = ge_register_system(cx, grid_callback_fn(), set_grid_register_index)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_killGrid
#[cold]
pub(crate) fn l_kill_grid(cx: &mut Cx, _s: Scope<'_>) -> RResult<Sexp> {
    let reg = grid_register_index(cx);
    ge_unregister_system(cx, reg);
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:getDevice
pub(crate) fn get_device(cx: &mut Cx) -> RResult<*mut GEDevDesc> {
    current_device_impl(cx)
}

// R: grid/src/grid.c:dirtyGridDevice
pub(crate) fn dirty_grid_device(cx: &mut Cx, s: Scope<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    if !lgl0(cx, grid_state_element(cx, s, dd, GSS_GRIDDEVICE)) {
        let t = scalar_logical(cx, s, true)?;
        set_grid_state_element(cx, dd, GSS_GRIDDEVICE, t);
        // SAFETY: live GEDevDesc.
        if unsafe { GEdeviceDirty(dd) } == 0 {
            let currentgp = grid_state_element(cx, s, dd, GSS_GPAR);
            let mut gc = RGeGcontext::zeroed();
            gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;
            let gc_ptr: *const RGeGcontext = &gc;
            super::util::with_c_device(cx, move || {
                // SAFETY: live GEDevDesc and RGeGcontext.
                unsafe {
                    GENewPage(gc_ptr, dd);
                    GEdirtyDevice(dd);
                }
            })?;
        }
        init_vp(cx, s, dd)?;
        init_dl(cx, s, dd)?;
    }
    Ok(())
}

// R: grid/src/grid.c:L_gridDirty
#[cold]
pub(crate) fn l_grid_dirty(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    dirty_grid_device(cx, s, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_currentViewport
#[cold]
pub(crate) fn l_current_viewport(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    Ok(grid_state_element(cx, s, dd, GSS_VP).bind(cx).sexp())
}

fn install_first_str<'s>(cx: &mut Cx, s: Scope<'s>, str_vec: Root<'_>) -> RResult<Root<'s>> {
    let bytes = str_vec
        .bind(cx)
        .as_vector::<Char<'_>>()
        .filter(|v| !v.is_empty())
        .map_or_else(Vec::new, |v| v.get(0).bytes().to_vec());
    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&bytes)?.into())))
}

fn get_var_in_env<'s>(cx: &mut Cx, s: Scope<'s>, sym: Root<'_>, env: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let val = o.root();
    cx.find_var(sym, env, o)?;
    if val.bind(cx).sexptype() == PROMSXP {
        let p = s.root(cx, val.bind(cx));
        let o2 = s.out(cx);
        let r2 = o2.root();
        cx.eval_promise(p, o2)?;
        return Ok(r2);
    }
    Ok(val)
}

// R: grid/src/grid.c:doSetViewport
pub(crate) fn do_set_viewport<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    vp: Root<'s>,
    top_level_vp: bool,
    pushing: bool,
    dd: *mut GEDevDesc,
) -> RResult<Root<'s>> {
    let (dev_w_cm, dev_h_cm) = get_device_size(cx, dd)?;
    if !top_level_vp && pushing {
        let parent = grid_state_element(cx, s, dd, GSS_VP);
        set_vec_elt(cx, vp, PVP_PARENT, parent);
        let name_sxp = vec_elt(cx, s, vp, VP_NAME);
        let sym = install_first_str(cx, s, name_sxp)?;
        let children = vec_elt(cx, s, parent, PVP_CHILDREN);
        cx.define_var(sym, vp, children)?;
    }

    let parent = viewport_parent(cx, s, vp);
    let incremental = !top_level_vp && !device_changed(cx, s, dev_w_cm, dev_h_cm, parent);
    calc_viewport_transform(cx, s, vp, parent, incremental, dd)?;

    // Clipping
    let resolving = lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH));
    let clip_sxp = viewport_clip_sxp(cx, s, vp);
    if resolving {
        if !is_clip_path(cx, clip_sxp) {
            let c = viewport_clip(cx, s, vp);
            if c == robigo_heap::NA_LOGICAL || c != 0 {
                cx.warning("Turning clipping on or off within a (clipping) path is no honoured")?;
            }
        }
    } else if is_clip_path(cx, clip_sxp) {
        let p = viewport_parent(cx, s, vp);
        let parent_clip = viewport_clip_rect(cx, s, p);
        let cur_clip = alloc_real(cx, s, 4)?;
        let vals: [f64; 4] = parent_clip
            .bind(cx)
            .as_vector::<f64>()
            .map_or([0.0; 4], |src| [src.get(0), src.get(1), src.get(2), src.get(3)]);
        for (k, &v) in vals.iter().enumerate() {
            set_real_elt(cx, cur_clip, k, v);
        }
        set_vec_elt(cx, vp, PVP_CLIPRECT, cur_clip);
    } else {
        let c = viewport_clip(cx, s, vp);
        let (xx1, yy1, xx2, yy2) = if c == robigo_heap::NA_LOGICAL {
            super::util::with_c_device(cx, move || {
                // SAFETY: live GEDevDesc.
                unsafe {
                    let x1 = toDeviceX(-0.5 * dev_w_cm / 2.54, GE_INCHES, dd);
                    let y1 = toDeviceY(-0.5 * dev_h_cm / 2.54, GE_INCHES, dd);
                    let x2 = toDeviceX(1.5 * dev_w_cm / 2.54, GE_INCHES, dd);
                    let y2 = toDeviceY(1.5 * dev_h_cm / 2.54, GE_INCHES, dd);
                    GESetClip(x1, y1, x2, y2, dd);
                    (x1, y1, x2, y2)
                }
            })?
        } else if c != 0 {
            let rot_angle = real0(cx, viewport_rotation(cx, s, vp));
            if rot_angle != 0.0 && rot_angle != 90.0 && rot_angle != 270.0 && rot_angle != 360.0 {
                cx.warning("cannot clip to rotated viewport")?;
                let p = viewport_parent(cx, s, vp);
                let pc = viewport_clip_rect(cx, s, p);
                let rv = pc.bind(cx).as_vector::<f64>().unwrap();
                (rv.get(0), rv.get(1), rv.get(2), rv.get(3))
            } else {
                let vp_w_cm = real0(cx, viewport_width_cm(cx, s, vp));
                let vp_h_cm = real0(cx, viewport_height_cm(cx, s, vp));
                let mut transform: LTransform = [[0.0; 3]; 3];
                let vt = viewport_transform(cx, s, vp);
                if let Some(rv) = vt.bind(cx).as_vector::<f64>() {
                    for i in 0..3 {
                        for j in 0..3 {
                            transform[i][j] = rv.get(i + 3 * j);
                        }
                    }
                }
                let (u0, u1) = if !top_level_vp { (0.0, 1.0) } else { (-0.5, 1.5) };
                let x1u = make_unit(cx, s, u0, L_NPC)?;
                let y1u = make_unit(cx, s, u0, L_NPC)?;
                let x2u = make_unit(cx, s, u1, L_NPC)?;
                let y2u = make_unit(cx, s, u1, L_NPC)?;
                let vpc = fill_viewport_context_from_viewport(cx, vp);
                let mut gc = RGeGcontext::zeroed();
                gcontext_from_viewport(cx, s, vp, &mut gc, dd)?;
                let (ix1, iy1) = transform_locn(cx, s, x1u, y1u, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
                let (ix2, iy2) = transform_locn(cx, s, x2u, y2u, 0, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
                super::util::with_c_device(cx, move || {
                    // SAFETY: live GEDevDesc.
                    unsafe {
                        let dx1 = toDeviceX(ix1, GE_INCHES, dd);
                        let dy1 = toDeviceY(iy1, GE_INCHES, dd);
                        let dx2 = toDeviceX(ix2, GE_INCHES, dd);
                        let dy2 = toDeviceY(iy2, GE_INCHES, dd);
                        GESetClip(dx1, dy1, dx2, dy2, dd);
                        (dx1, dy1, dx2, dy2)
                    }
                })?
            }
        } else {
            let p = viewport_parent(cx, s, vp);
            let pc = viewport_clip_rect(cx, s, p);
            let (x1, y1, x2, y2) = {
                let rv = pc.bind(cx).as_vector::<f64>().unwrap();
                (rv.get(0), rv.get(1), rv.get(2), rv.get(3))
            };
            let parent_clip_path = vec_elt(cx, s, p, PVP_CLIPPATH);
            if is_clip_path(cx, parent_clip_path) {
                set_vec_elt(cx, vp, PVP_CLIPPATH, parent_clip_path);
            }
            if !pushing && !is_clip_path(cx, parent_clip_path) {
                super::util::with_c_device(cx, move || {
                    // SAFETY: live GEDevDesc.
                    unsafe { GESetClip(x1, y1, x2, y2, dd) };
                })?;
            }
            (x1, y1, x2, y2)
        };
        let cur_clip = alloc_real(cx, s, 4)?;
        set_real_elt(cx, cur_clip, 0, xx1);
        set_real_elt(cx, cur_clip, 1, yy1);
        set_real_elt(cx, cur_clip, 2, xx2);
        set_real_elt(cx, cur_clip, 3, yy2);
        set_vec_elt(cx, vp, PVP_CLIPRECT, cur_clip);
    }

    // Mask
    let resolving2 = lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH));
    let mask_sxp = viewport_mask_sxp(cx, s, vp);
    if !resolving2 && !is_mask(cx, mask_sxp) {
        if viewport_mask(cx, s, vp)? {
            let p = viewport_parent(cx, s, vp);
            let pm = vec_elt(cx, s, p, PVP_MASK);
            set_vec_elt(cx, vp, PVP_MASK, pm);
        } else {
            let nil = s.root(cx, cx.nil());
            set_vec_elt(cx, vp, PVP_MASK, nil);
            let _ = resolve_mask(cx, s, nil, dd)?;
        }
    }

    let w_cm = scalar_real(cx, s, dev_w_cm)?;
    let h_cm = scalar_real(cx, s, dev_h_cm)?;
    set_vec_elt(cx, vp, PVP_DEVWIDTHCM, w_cm);
    set_vec_elt(cx, vp, PVP_DEVHEIGHTCM, h_cm);
    Ok(vp)
}

// R: grid/src/grid.c:L_setviewport
#[cold]
pub(crate) fn l_setviewport(cx: &mut Cx, s: Scope<'_>, invp: Root<'_>, has_parent: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let vp = duplicate_root(cx, s, invp)?;
    let pushedvp = call_grid_fn(cx, s, b"pushedvp", &[vp])?;
    let top_level = !lgl0(cx, has_parent);
    let pushedvp = do_set_viewport(cx, s, pushedvp, top_level, true, dd)?;
    set_grid_state_element(cx, dd, GSS_VP, pushedvp);

    // Resolve patterns
    let vpgp = vec_elt(cx, s, pushedvp, VP_GP);
    let fill = s.root(cx, get_list_element(cx, vpgp, b"fill"));
    if !is_null(cx, fill) {
        let _ = resolve_gpar(cx, s, vpgp, true)?;
        let new_fill = s.root(cx, get_list_element(cx, vpgp, b"fill"));
        let pvp_gp = vec_elt(cx, s, pushedvp, PVP_GPAR);
        set_vec_elt(cx, pvp_gp, GP_FILL, new_fill);
        set_grid_state_element(cx, dd, GSS_GPAR, pvp_gp);
    }

    // Resolve clipping paths
    let clip = viewport_clip_sxp(cx, s, pushedvp);
    if is_clip_path(cx, clip) {
        if lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH)) {
            cx.warning("Clipping paths within a (clipping) path are not honoured")?;
            let nil = s.root(cx, cx.nil());
            set_vec_elt(cx, pushedvp, PVP_CLIPPATH, nil);
        } else {
            let resolved = resolve_clip_path(cx, s, clip, dd)?;
            set_vec_elt(cx, pushedvp, PVP_CLIPPATH, resolved);
        }
    }

    // Resolve mask
    let mask = viewport_mask_sxp(cx, s, pushedvp);
    if is_mask(cx, mask) {
        if lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH)) {
            cx.warning("Masks within a (clipping) path are not honoured")?;
            let nil = s.root(cx, cx.nil());
            set_vec_elt(cx, pushedvp, PVP_MASK, nil);
        } else {
            let resolved = resolve_mask(cx, s, mask, dd)?;
            set_vec_elt(cx, pushedvp, PVP_MASK, resolved);
        }
    }

    Ok(cx.nil().sexp())
}

fn no_children(cx: &mut Cx, s: Scope<'_>, children: Root<'_>) -> RResult<bool> {
    let res = call_grid_fn(cx, s, b"no.children", &[children])?;
    Ok(as_logical_scalar(cx, res) == 1)
}

fn child_exists(cx: &mut Cx, s: Scope<'_>, name: Root<'_>, children: Root<'_>) -> RResult<bool> {
    let res = call_grid_fn(cx, s, b"child.exists", &[name, children])?;
    Ok(as_logical_scalar(cx, res) == 1)
}

fn child_list<'s>(cx: &mut Cx, s: Scope<'s>, children: Root<'_>) -> RResult<Root<'s>> {
    call_grid_fn(cx, s, b"child.list", &[children])
}

fn find_in_children<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    name: Root<'_>,
    strict: Root<'_>,
    children: Root<'_>,
    depth: i32,
) -> RResult<(i32, Root<'s>)> {
    let childnames = child_list(cx, s, children)?;
    let n = r_len(cx, childnames);
    for count in 0..n {
        let bytes = childnames.bind(cx).as_vector::<Char<'_>>().unwrap().get(count).bytes().to_vec();
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&bytes)?.into())))?;
        let child_vp = get_var_in_env(cx, s, sym, children)?;
        let (d, found_vp) = find_viewport(cx, s, name, strict, child_vp, depth)?;
        if d > 0 {
            return Ok((d, found_vp));
        }
    }
    Ok((0, s.root(cx, cx.nil())))
}

fn find_viewport<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    name: Root<'_>,
    strict: Root<'_>,
    vp: Root<'_>,
    depth: i32,
) -> RResult<(i32, Root<'s>)> {
    let children = viewport_children(cx, s, vp);
    if no_children(cx, s, children)? {
        Ok((0, s.root(cx, cx.nil())))
    } else if child_exists(cx, s, name, children)? {
        let sym = install_first_str(cx, s, name)?;
        let found = get_var_in_env(cx, s, sym, children)?;
        Ok((depth, found))
    } else if lgl0(cx, strict) {
        Ok((0, s.root(cx, cx.nil())))
    } else {
        find_in_children(cx, s, name, strict, children, depth + 1)
    }
}

// R: grid/src/grid.c:L_downviewport
#[cold]
pub(crate) fn l_downviewport(cx: &mut Cx, s: Scope<'_>, name: Root<'_>, strict: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let gvp = grid_state_element(cx, s, dd, GSS_VP);
    let (depth, found_vp) = find_viewport(cx, s, name, strict, gvp, 1)?;
    if depth > 0 {
        let vp = do_set_viewport(cx, s, found_vp, false, false, dd)?;
        set_grid_state_element(cx, dd, GSS_VP, vp);
        let clip = vec_elt(cx, s, vp, PVP_CLIPPATH);
        if is_clip_path(cx, clip) {
            let resolved = resolve_clip_path(cx, s, clip, dd)?;
            set_vec_elt(cx, vp, PVP_CLIPPATH, resolved);
        }
        let mask = vec_elt(cx, s, vp, PVP_MASK);
        if is_mask(cx, mask) {
            let resolved = resolve_mask(cx, s, mask, dd)?;
            set_vec_elt(cx, vp, PVP_MASK, resolved);
        }
        Ok(scalar_int(cx, s, depth)?.bind(cx).sexp())
    } else {
        let nm = name
            .bind(cx)
            .as_vector::<Char<'_>>()
            .map_or_else(String::new, |v| String::from_utf8_lossy(v.get(0).bytes()).into_owned());
        Err(cx.error(&format!("Viewport '{nm}' was not found")))
    }
}

fn path_match(cx: &mut Cx, s: Scope<'_>, path: Root<'_>, pathsofar: Root<'_>, strict: Root<'_>) -> RResult<bool> {
    let res = call_grid_fn(cx, s, b"pathMatch", &[path, pathsofar, strict])?;
    Ok(as_logical_scalar(cx, res) == 1)
}

fn grow_path<'s>(cx: &mut Cx, s: Scope<'s>, pathsofar: Root<'_>, name: Root<'_>) -> RResult<Root<'s>> {
    if is_null(cx, pathsofar) {
        Ok(s.root(cx, name.bind(cx)))
    } else {
        call_grid_fn(cx, s, b"growPath", &[pathsofar, name])
    }
}

#[allow(clippy::too_many_arguments)]
fn find_vppath_in_children<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    path: Root<'_>,
    name: Root<'_>,
    strict: Root<'_>,
    pathsofar: Root<'_>,
    children: Root<'_>,
    depth: i32,
) -> RResult<(i32, Root<'s>)> {
    let childnames = child_list(cx, s, children)?;
    let n = r_len(cx, childnames);
    for count in 0..n {
        let bytes = childnames.bind(cx).as_vector::<Char<'_>>().unwrap().get(count).bytes().to_vec();
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&bytes)?.into())))?;
        let vp = get_var_in_env(cx, s, sym, children)?;
        let vp_name = vec_elt(cx, s, vp, VP_NAME);
        let new_path = grow_path(cx, s, pathsofar, vp_name)?;
        let (d, found_vp) = find_vppath(cx, s, path, name, strict, new_path, vp, depth)?;
        if d > 0 {
            return Ok((d, found_vp));
        }
    }
    Ok((0, s.root(cx, cx.nil())))
}

#[allow(clippy::too_many_arguments)]
fn find_vppath<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    path: Root<'_>,
    name: Root<'_>,
    strict: Root<'_>,
    pathsofar: Root<'_>,
    vp: Root<'_>,
    depth: i32,
) -> RResult<(i32, Root<'s>)> {
    let children = viewport_children(cx, s, vp);
    if no_children(cx, s, children)? {
        Ok((0, s.root(cx, cx.nil())))
    } else if child_exists(cx, s, name, children)? && path_match(cx, s, path, pathsofar, strict)? {
        let sym = install_first_str(cx, s, name)?;
        let found = get_var_in_env(cx, s, sym, children)?;
        Ok((depth, found))
    } else {
        find_vppath_in_children(cx, s, path, name, strict, pathsofar, children, depth + 1)
    }
}

// R: grid/src/grid.c:L_downvppath
#[cold]
pub(crate) fn l_downvppath(
    cx: &mut Cx,
    s: Scope<'_>,
    path: Root<'_>,
    name: Root<'_>,
    strict: Root<'_>,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let gvp = grid_state_element(cx, s, dd, GSS_VP);
    let nil = s.root(cx, cx.nil());
    let (depth, found_vp) = find_vppath(cx, s, path, name, strict, nil, gvp, 1)?;
    if depth > 0 {
        let vp = do_set_viewport(cx, s, found_vp, false, false, dd)?;
        set_grid_state_element(cx, dd, GSS_VP, vp);
        let clip = vec_elt(cx, s, vp, PVP_CLIPPATH);
        if is_clip_path(cx, clip) {
            let resolved = resolve_clip_path(cx, s, clip, dd)?;
            set_vec_elt(cx, vp, PVP_CLIPPATH, resolved);
        }
        let mask = vec_elt(cx, s, vp, PVP_MASK);
        if is_mask(cx, mask) {
            let resolved = resolve_mask(cx, s, mask, dd)?;
            set_vec_elt(cx, vp, PVP_MASK, resolved);
        }
        Ok(scalar_int(cx, s, depth)?.bind(cx).sexp())
    } else {
        let nm = name
            .bind(cx)
            .as_vector::<Char<'_>>()
            .map_or_else(String::new, |v| String::from_utf8_lossy(v.get(0).bytes()).into_owned());
        Err(cx.error(&format!("Viewport '{nm}' was not found")))
    }
}

fn restore_parent_clip_and_mask(cx: &mut Cx, s: Scope<'_>, newvp: Root<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    if !lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH)) {
        let parent_clip = viewport_clip_rect(cx, s, newvp);
        let parent_clip_path = vec_elt(cx, s, newvp, PVP_CLIPPATH);
        if is_clip_path(cx, parent_clip_path) {
            let _ = resolve_clip_path(cx, s, parent_clip_path, dd)?;
        } else {
            let coords = parent_clip.bind(cx).as_vector::<f64>().map(|rv| (rv.get(0), rv.get(1), rv.get(2), rv.get(3)));
            if let Some((x1, y1, x2, y2)) = coords {
                super::util::with_c_device(cx, move || {
                    // SAFETY: live GEDevDesc.
                    unsafe { GESetClip(x1, y1, x2, y2, dd) };
                })?;
            }
        }
    }
    if !lgl0(cx, grid_state_element(cx, s, dd, GSS_RESOLVINGPATH)) {
        let pm = vec_elt(cx, s, newvp, PVP_MASK);
        let _ = resolve_mask(cx, s, pm, dd)?;
    }
    Ok(())
}

// R: grid/src/grid.c:L_unsetviewport
#[cold]
pub(crate) fn l_unsetviewport(cx: &mut Cx, s: Scope<'_>, n: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let mut gvp = grid_state_element(cx, s, dd, GSS_VP);
    let mut newvp = vec_elt(cx, s, gvp, PVP_PARENT);
    if is_null(cx, newvp) {
        return Err(cx.error("cannot pop the top-level viewport ('grid' and 'graphics' output mixed?)"));
    }
    let count = int0(cx, n);
    for _ in 1..count {
        gvp = newvp;
        newvp = vec_elt(cx, s, gvp, PVP_PARENT);
        if is_null(cx, newvp) {
            return Err(cx.error("cannot pop the top-level viewport ('grid' and 'graphics' output mixed?)"));
        }
    }

    // remove(gvp$name, envir = newvp$children, inherits = FALSE)
    let env = grid_eval_env(cx, s)?;
    let false0 = scalar_logical(cx, s, false)?;
    let sym_remove = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"remove")?.into())))?;
    let sym_envir = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"envir")?.into())))?;
    let sym_inherits = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"inherits")?.into())))?;
    let gvp_name = vec_elt(cx, s, gvp, VP_NAME);
    let newvp_children = vec_elt(cx, s, newvp, PVP_CHILDREN);
    let tail3 = s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(false0.bind(cx), cx.nil())))?;
    cx.set_tag(tail3, sym_inherits);
    let tail2 = s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(newvp_children.bind(cx), tail3.bind(cx))))?;
    cx.set_tag(tail2, sym_envir);
    let tail1 = s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(gvp_name.bind(cx), tail2.bind(cx))))?;
    let fcall = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lcons(sym_remove.bind(cx), tail1.bind(cx))))?;
    let o = s.out(cx);
    robigo_rt::eval(cx, fcall, env, o)?;

    let (dev_w, dev_h) = get_device_size(cx, dd)?;
    if device_changed(cx, s, dev_w, dev_h, newvp) {
        let p = viewport_parent(cx, s, newvp);
        calc_viewport_transform(cx, s, newvp, p, true, dd)?;
    }

    let pgp = vec_elt(cx, s, gvp, PVP_PARENTGPAR);
    set_grid_state_element(cx, dd, GSS_GPAR, pgp);
    set_grid_state_element(cx, dd, GSS_VP, newvp);
    restore_parent_clip_and_mask(cx, s, newvp, dd)?;

    let nil = s.root(cx, cx.nil());
    set_vec_elt(cx, gvp, PVP_PARENT, nil);
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_upviewport
#[cold]
pub(crate) fn l_upviewport(cx: &mut Cx, s: Scope<'_>, n: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let mut gvp = grid_state_element(cx, s, dd, GSS_VP);
    let mut newvp = vec_elt(cx, s, gvp, PVP_PARENT);
    if is_null(cx, newvp) {
        return Err(cx.error("cannot pop the top-level viewport ('grid' and 'graphics' output mixed?)"));
    }
    let count = int0(cx, n);
    for _ in 1..count {
        gvp = newvp;
        newvp = vec_elt(cx, s, gvp, PVP_PARENT);
        if is_null(cx, newvp) {
            return Err(cx.error("cannot pop the top-level viewport ('grid' and 'graphics' output mixed?)"));
        }
    }

    let (dev_w, dev_h) = get_device_size(cx, dd)?;
    if device_changed(cx, s, dev_w, dev_h, newvp) {
        let p = viewport_parent(cx, s, newvp);
        calc_viewport_transform(cx, s, newvp, p, true, dd)?;
    }

    let pgp = vec_elt(cx, s, gvp, PVP_PARENTGPAR);
    set_grid_state_element(cx, dd, GSS_GPAR, pgp);
    set_grid_state_element(cx, dd, GSS_VP, newvp);
    restore_parent_clip_and_mask(cx, s, newvp, dd)?;
    Ok(cx.nil().sexp())
}

// ---- Display list & state accessors ----

#[cold]
pub(crate) fn l_get_display_list(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    Ok(grid_state_element(cx, s, dd, GSS_DL).bind(cx).sexp())
}

#[cold]
pub(crate) fn l_set_display_list(cx: &mut Cx, _s: Scope<'_>, dl: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    set_grid_state_element(cx, dd, GSS_DL, dl);
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_get_dl_elt(cx: &mut Cx, s: Scope<'_>, index: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let dl = grid_state_element(cx, s, dd, GSS_DL);
    let idx = int0(cx, index) as usize;
    Ok(vec_elt(cx, s, dl, idx).bind(cx).sexp())
}

#[cold]
pub(crate) fn l_set_dl_elt(cx: &mut Cx, s: Scope<'_>, value: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let dl = grid_state_element(cx, s, dd, GSS_DL);
    let idx = int0(cx, grid_state_element(cx, s, dd, GSS_DLINDEX)) as usize;
    set_vec_elt(cx, dl, idx, value);
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_get_dl_index(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    Ok(grid_state_element(cx, s, dd, GSS_DLINDEX).bind(cx).sexp())
}

#[cold]
pub(crate) fn l_set_dl_index(cx: &mut Cx, _s: Scope<'_>, index: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    set_grid_state_element(cx, dd, GSS_DLINDEX, index);
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_get_dl_on(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    Ok(grid_state_element(cx, s, dd, GSS_DLON).bind(cx).sexp())
}

#[cold]
pub(crate) fn l_set_dl_on(cx: &mut Cx, s: Scope<'_>, value: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let prev = grid_state_element(cx, s, dd, GSS_DLON);
    set_grid_state_element(cx, dd, GSS_DLON, value);
    Ok(prev.bind(cx).sexp())
}

#[cold]
pub(crate) fn l_get_engine_dl_on(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    Ok(grid_state_element(cx, s, dd, GSS_ENGINEDLON).bind(cx).sexp())
}

#[cold]
pub(crate) fn l_set_engine_dl_on(cx: &mut Cx, _s: Scope<'_>, value: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    set_grid_state_element(cx, dd, GSS_ENGINEDLON, value);
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_get_current_grob(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    Ok(grid_state_element(cx, s, dd, GSS_CURRGROB).bind(cx).sexp())
}

#[cold]
pub(crate) fn l_set_current_grob(cx: &mut Cx, _s: Scope<'_>, value: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    set_grid_state_element(cx, dd, GSS_CURRGROB, value);
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_get_engine_recording(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    Ok(grid_state_element(cx, s, dd, GSS_ENGINERECORDING).bind(cx).sexp())
}

#[cold]
pub(crate) fn l_set_engine_recording(cx: &mut Cx, _s: Scope<'_>, value: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    set_grid_state_element(cx, dd, GSS_ENGINERECORDING, value);
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_current_gpar(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    Ok(grid_state_element(cx, s, dd, GSS_GPAR).bind(cx).sexp())
}

// R: grid/src/grid.c:L_newpagerecording
#[cold]
pub(crate) fn l_newpagerecording(cx: &mut Cx, _s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    init_display_list_impl(cx, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_newpage
#[cold]
pub(crate) fn l_newpage(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    // SAFETY: live GEDevDesc.
    let device_dirty = unsafe { GEdeviceDirty(dd) != 0 };
    let device_grid_dirty = as_logical_scalar(cx, grid_state_element(cx, s, dd, GSS_GRIDDEVICE)) == 1;
    if !device_grid_dirty {
        dirty_grid_device(cx, s, dd)?;
    }
    if device_grid_dirty || device_dirty {
        let currentgp = grid_state_element(cx, s, dd, GSS_GPAR);
        let mut gc = RGeGcontext::zeroed();
        gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;
        let gc_ptr: *const RGeGcontext = &gc;
        super::util::with_c_device(cx, move || {
            // SAFETY: live GEDevDesc and RGeGcontext.
            unsafe {
                (*dd).record_graphics = 1;
                GENewPage(gc_ptr, dd);
            }
        })?;
    }
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:L_clearDefinitions
#[cold]
pub(crate) fn l_clear_definitions(cx: &mut Cx, s: Scope<'_>, clear_groups: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let nil = cx.nil().sexp();
    let f = shared_logical(cx, s, false)?;
    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, f);
    let clear_grp = lgl0(cx, clear_groups);
    super::util::with_c_device(cx, move || {
        // SAFETY: live GEDevDesc / DevDesc.
        unsafe {
            let dev = (*dd).dev;
            if !dev.is_null() {
                if let Some(rp) = (*dev).release_pattern {
                    rp(nil, dev);
                }
                if let Some(rc) = (*dev).release_clip_path {
                    rc(nil, dev);
                }
                if let Some(rm) = (*dev).release_mask {
                    rm(nil, dev);
                }
                if clear_grp
                    && (*dev).device_version > R_GE_GROUP
                    && let Some(rg) = (*dev).release_group
                {
                    rg(nil, dev);
                }
            }
        }
    })?;
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_init_gpar(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    init_gpar(cx, s, dd)?;
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_init_viewport_stack(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    init_vp(cx, s, dd)?;
    Ok(cx.nil().sexp())
}

#[cold]
pub(crate) fn l_init_display_list(cx: &mut Cx, s: Scope<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    init_dl(cx, s, dd)?;
    Ok(cx.nil().sexp())
}

// R: grid/src/grid.c:getViewportTransform
pub(crate) fn get_viewport_transform(
    cx: &mut Cx,
    s: Scope<'_>,
    currentvp: Root<'_>,
    dd: *mut GEDevDesc,
) -> RResult<(f64, f64, LTransform, f64)> {
    let (dev_w, dev_h) = get_device_size(cx, dd)?;
    if device_changed(cx, s, dev_w, dev_h, currentvp) {
        let p = viewport_parent(cx, s, currentvp);
        calc_viewport_transform(cx, s, currentvp, p, true, dd)?;
    }
    let mut transform = [[0.0; 3]; 3];
    let vt = viewport_transform(cx, s, currentvp);
    if let Some(rv) = vt.bind(cx).as_vector::<f64>() {
        for i in 0..3 {
            for j in 0..3 {
                transform[i][j] = rv.get(i + 3 * j);
            }
        }
    }
    let rot = real0(cx, viewport_rotation(cx, s, currentvp));
    let w_cm = real0(cx, viewport_width_cm(cx, s, currentvp));
    let h_cm = real0(cx, viewport_height_cm(cx, s, currentvp));
    Ok((w_cm, h_cm, transform, rot))
}

// R: grid/src/grid.c:L_convert
#[cold]
pub(crate) fn l_convert(
    cx: &mut Cx,
    s: Scope<'_>,
    x: Root<'_>,
    whatfrom: Root<'_>,
    whatto: Root<'_>,
    unitto: Root<'_>,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let black = mk_string(cx, s, b"black")?;
    set_list_element(cx, currentgp, b"fill", black);

    let (vp_w_cm, vp_h_cm, _, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);

    let mut gp_is_scalar = [-1i32; 15];
    let mut gc = RGeGcontext::zeroed();
    let mut gc_cache = RGeGcontext::zeroed();
    init_gcontext(cx, s, currentgp, &mut gc, dd, &mut gp_is_scalar, &mut gc_cache)?;

    let nx = unit_length(cx, s, x)?;
    let n_unitto = r_len(cx, unitto);
    if nx > 0 && (n_unitto == 0 || unitto.bind(cx).as_vector::<i32>().is_none()) {
        return Err(cx.error("invalid 'unitTo' argument"));
    }
    let from_axis = int0(cx, whatfrom);
    let to_axis = int0(cx, whatto);
    let answer = alloc_real(cx, s, nx)?;

    for i in 0..nx {
        update_gcontext(cx, s, currentgp, i, &mut gc, dd, &gp_is_scalar, &mut gc_cache)?;
        let to_unit = unitto.bind(cx).as_vector::<i32>().unwrap().get(i % n_unitto);
        let u_from = unit_unit(cx, s, x, i)?;
        let mut rel_convert = (u_from == L_NATIVE || u_from == L_NPC)
            && (to_unit == L_NATIVE || to_unit == L_NPC)
            && (from_axis == to_axis
                || (from_axis == 0 && to_axis == 2)
                || (from_axis == 2 && to_axis == 0)
                || (from_axis == 1 && to_axis == 3)
                || (from_axis == 3 && to_axis == 1));

        let intermediate = match from_axis {
            0 => {
                if rel_convert && vp_w_cm < 1e-6 {
                    let uv = unit_value(cx, s, x, i)?;
                    transform_xy_to_npc(cx, uv, u_from, vpc.xscalemin, vpc.xscalemax)?
                } else {
                    rel_convert = false;
                    transform_x_to_inches(cx, s, x, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?
                }
            }
            1 => {
                if rel_convert && vp_h_cm < 1e-6 {
                    let uv = unit_value(cx, s, x, i)?;
                    transform_xy_to_npc(cx, uv, u_from, vpc.yscalemin, vpc.yscalemax)?
                } else {
                    rel_convert = false;
                    transform_y_to_inches(cx, s, x, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?
                }
            }
            2 => {
                if rel_convert && vp_w_cm < 1e-6 {
                    let uv = unit_value(cx, s, x, i)?;
                    transform_wh_to_npc(cx, uv, u_from, vpc.xscalemin, vpc.xscalemax)?
                } else {
                    rel_convert = false;
                    transform_width_to_inches(cx, s, x, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?
                }
            }
            3 => {
                if rel_convert && vp_h_cm < 1e-6 {
                    let uv = unit_value(cx, s, x, i)?;
                    transform_wh_to_npc(cx, uv, u_from, vpc.yscalemin, vpc.yscalemax)?
                } else {
                    rel_convert = false;
                    transform_height_to_inches(cx, s, x, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd)?
                }
            }
            _ => 0.0,
        };

        let out_val = match to_axis {
            0 => {
                if rel_convert {
                    transform_xy_from_npc(cx, intermediate, to_unit, vpc.xscalemin, vpc.xscalemax)?
                } else {
                    transform_xy_from_inches(
                        cx,
                        s,
                        intermediate,
                        to_unit,
                        vpc.xscalemin,
                        vpc.xscalemax,
                        &gc,
                        vp_w_cm,
                        vp_h_cm,
                        dd,
                    )?
                }
            }
            1 => {
                if rel_convert {
                    transform_xy_from_npc(cx, intermediate, to_unit, vpc.yscalemin, vpc.yscalemax)?
                } else {
                    transform_xy_from_inches(
                        cx,
                        s,
                        intermediate,
                        to_unit,
                        vpc.yscalemin,
                        vpc.yscalemax,
                        &gc,
                        vp_h_cm,
                        vp_w_cm,
                        dd,
                    )?
                }
            }
            2 => {
                if rel_convert {
                    transform_wh_from_npc(cx, intermediate, to_unit, vpc.xscalemin, vpc.xscalemax)?
                } else {
                    transform_wh_from_inches(
                        cx,
                        s,
                        intermediate,
                        to_unit,
                        vpc.xscalemin,
                        vpc.xscalemax,
                        &gc,
                        vp_w_cm,
                        vp_h_cm,
                        dd,
                    )?
                }
            }
            3 => {
                if rel_convert {
                    transform_wh_from_npc(cx, intermediate, to_unit, vpc.yscalemin, vpc.yscalemax)?
                } else {
                    transform_wh_from_inches(
                        cx,
                        s,
                        intermediate,
                        to_unit,
                        vpc.yscalemin,
                        vpc.yscalemax,
                        &gc,
                        vp_h_cm,
                        vp_w_cm,
                        dd,
                    )?
                }
            }
            _ => intermediate,
        };

        set_real_elt(cx, answer, i, out_val);
    }

    Ok(answer.bind(cx).sexp())
}

// R: grid/src/grid.c:L_devLoc
#[cold]
pub(crate) fn l_dev_loc(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, y: Root<'_>, device: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let black = mk_string(cx, s, b"black")?;
    set_list_element(cx, currentgp, b"fill", black);

    let (vp_w_cm, vp_h_cm, transform, _) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gc = RGeGcontext::zeroed();
    gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;

    let maxn = unit_length(cx, s, x)?.max(unit_length(cx, s, y)?);
    let devx = alloc_real(cx, s, maxn)?;
    let devy = alloc_real(cx, s, maxn)?;
    let to_dev = lgl0(cx, device);
    for i in 0..maxn {
        let (mut xx, mut yy) = transform_locn(cx, s, x, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, &transform)?;
        if to_dev {
            // SAFETY: live GEDevDesc.
            unsafe {
                xx = toDeviceX(xx, GE_INCHES, dd);
                yy = toDeviceY(yy, GE_INCHES, dd);
            }
        }
        set_real_elt(cx, devx, i, xx);
        set_real_elt(cx, devy, i, yy);
    }
    let result = alloc_list_vec(cx, s, 2)?;
    set_vec_elt(cx, result, 0, devx);
    set_vec_elt(cx, result, 1, devy);
    Ok(result.bind(cx).sexp())
}

// R: grid/src/grid.c:L_devDim
#[cold]
pub(crate) fn l_dev_dim(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, y: Root<'_>, device: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let gp_orig = grid_state_element(cx, s, dd, GSS_GPAR);
    let currentgp = duplicate_root(cx, s, gp_orig)?;
    let black = mk_string(cx, s, b"black")?;
    set_list_element(cx, currentgp, b"fill", black);

    let (vp_w_cm, vp_h_cm, _, rot_angle) = get_viewport_transform(cx, s, currentvp, dd)?;
    let vpc = fill_viewport_context_from_viewport(cx, currentvp);
    let mut gc = RGeGcontext::zeroed();
    gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;

    let maxn = unit_length(cx, s, x)?.max(unit_length(cx, s, y)?);
    let devx = alloc_real(cx, s, maxn)?;
    let devy = alloc_real(cx, s, maxn)?;
    let to_dev = lgl0(cx, device);
    for i in 0..maxn {
        let (mut xx, mut yy) = transform_dimn(cx, s, x, y, i, &vpc, &gc, vp_w_cm, vp_h_cm, dd, rot_angle)?;
        if to_dev {
            // SAFETY: live GEDevDesc.
            unsafe {
                xx = toDeviceWidth(xx, GE_INCHES, dd);
                yy = toDeviceHeight(yy, GE_INCHES, dd);
            }
        }
        set_real_elt(cx, devx, i, xx);
        set_real_elt(cx, devy, i, yy);
    }
    let result = alloc_list_vec(cx, s, 2)?;
    set_vec_elt(cx, result, 0, devx);
    set_vec_elt(cx, result, 1, devy);
    Ok(result.bind(cx).sexp())
}

// R: grid/src/grid.c:L_layoutRegion
#[cold]
pub(crate) fn l_layout_region(
    cx: &mut Cx,
    s: Scope<'_>,
    layout_pos_row: Root<'_>,
    layout_pos_col: Root<'_>,
) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let currentvp = grid_state_element(cx, s, dd, GSS_VP);
    let _ = get_viewport_transform(cx, s, currentvp, dd)?;
    if is_null(cx, viewport_layout(cx, s, currentvp)) {
        return Err(cx.error("there is no layout defined"));
    }
    let vpl = calc_viewport_location_from_layout(cx, s, layout_pos_row, layout_pos_col, currentvp)?;
    let answer = alloc_real(cx, s, 4)?;
    let v0 = unit_value(cx, s, vpl.x, 0)?;
    let v1 = unit_value(cx, s, vpl.y, 0)?;
    let v2 = unit_value(cx, s, vpl.width, 0)?;
    let v3 = unit_value(cx, s, vpl.height, 0)?;
    set_real_elt(cx, answer, 0, v0);
    set_real_elt(cx, answer, 1, v1);
    set_real_elt(cx, answer, 2, v2);
    set_real_elt(cx, answer, 3, v3);
    Ok(answer.bind(cx).sexp())
}
