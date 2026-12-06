//! Graphics Engine core (`R-4.6.2/src/main/engine.c`):
//! system registration, display list recording/replay, snapshots,
//! drawing primitives, line styles, `pch` symbols, X-splines, and raster
//! interpolation.

use super::abi::{
    GE_BEVEL_JOIN, GE_BUTT_CAP, GE_COPY_STATE, GE_FINALISE_STATE, GE_INIT_STATE, GE_MITRE_JOIN,
    GE_RESTORE_SNAPSHOT_STATE, GE_RESTORE_STATE, GE_ROUND_CAP, GE_ROUND_JOIN, GE_SAVE_SNAPSHOT_STATE, GE_SAVE_STATE,
    GE_SQUARE_CAP, GEDevDesc, GESystemDesc, GEcallback, LTY_BLANK, LTY_DASHED, LTY_DOTDASH, LTY_DOTTED, LTY_LONGDASH,
    LTY_SOLID, LTY_TWODASH, MAX_GRAPHICS_SYSTEMS, R_GE_VERSION, R_MAX_DEVICES, RGeGcontext, r_transparent,
};
use super::devices::current_device_impl;
use super::state::{graphics_state, sync_device_roots};
use crate::entry;
use robigo_rtcore::{Char, Cons, Cx, Encoding, Native6, RResult, Ref, Ret6, Root, Sexp, View};
use std::ffi::{CStr, CString, c_char, c_double, c_int, c_uint, c_void};

fn as_cons(r: Ref<'_>) -> Option<Cons<'_>> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => Some(c),
        _ => None,
    }
}

/// `baseRegisterIndex` getter (L6: isolate-local `Cell<c_int>`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_baseRegisterIndex() -> *mut c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| graphics_state(cx).base_register_index.as_ptr()) }
}

/// Call a registered graphics system's callback safely via `call_native6`.
fn call_sys_cb(cx: &mut Cx, cb: GEcallback, event: c_int, dd: *mut GEDevDesc, data: Sexp) -> RResult<Sexp> {
    // SAFETY: C graphics system callback.
    let res = unsafe {
        cx.call_native6(
            cb as *const c_void,
            [event as usize, dd as usize, data.as_ptr() as usize, 0, 0, 0],
            1 << 2,
            Ret6::Word,
        )?
    };
    match res {
        // SAFETY: `w` is a live SEXP returned by the callback.
        Native6::Word(w) => Ok(unsafe { Sexp::from_ptr(w as *mut u8) }),
        _ => unreachable!(),
    }
}

/// `GEinitDisplayList(dd)`.
// R: engine.c:GEinitDisplayList
pub(crate) fn init_display_list_impl(cx: &mut Cx, dd: *mut GEDevDesc) -> RResult<()> {
    if dd.is_null() {
        return Ok(());
    }
    let nil = cx.nil().sexp();
    for i in 0..MAX_GRAPHICS_SYSTEMS {
        // SAFETY: live GEDevDesc.
        let sd = unsafe { (*dd).gesd[i] };
        if !sd.is_null() {
            // SAFETY: valid GESystemDesc.
            if let Some(cb) = unsafe { (*sd).callback } {
                let _ = call_sys_cb(cx, cb, GE_SAVE_STATE, dd, nil)?;
            }
        }
    }
    // SAFETY: live GEDevDesc.
    unsafe {
        (*dd).display_list = nil;
        (*dd).dl_last_elt = nil;
    }
    sync_device_roots(cx, dd);
    Ok(())
}

/// `GErecordGraphicOperation(op, args, dd)`.
// R: engine.c:GErecordGraphicOperation
pub(crate) fn record_graphic_op_impl(cx: &mut Cx, op: Root<'_>, args: Root<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    if dd.is_null() {
        return Ok(());
    }
    let nil = cx.nil().sexp();
    // SAFETY: live GEDevDesc.
    let (dl_on, rec, dl_head, last_elt) =
        unsafe { ((*dd).display_list_on, (*dd).record_graphics, (*dd).display_list, (*dd).dl_last_elt) };
    if dl_on == 0 || rec == 0 {
        return Ok(());
    }
    let new_elt = cx.scope(|cx, s| {
        // GNU R's `GErecordGraphicOperation`: each entry is `list2(op, args)`
        // = `CONS(op, CONS(args, R_NilValue))`.
        let entry = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let tail = cx.cons(args.bind(cx), cx.nil())?;
                cx.cons(op.bind(cx), tail)
            })
        })?;
        let node = s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(entry.bind(cx), cx.nil())))?;
        if !dl_head.is_null() && dl_head != nil && !last_elt.is_null() && last_elt != nil {
            // SAFETY: `last_elt` is a live pairlist node rooted in `DeviceSlot`.
            let last_root = s.root(cx, unsafe { Ref::from_sexp(last_elt, cx) });
            cx.set_cdr(last_root, node);
        }
        Ok(node.bind(cx).sexp())
    })?;
    // SAFETY: live GEDevDesc.
    unsafe {
        if dl_head.is_null() || dl_head == nil {
            (*dd).display_list = new_elt;
        }
        (*dd).dl_last_elt = new_elt;
    }
    sync_device_roots(cx, dd);
    Ok(())
}

/// `GEplayDisplayList(dd)`.
// R: engine.c:GEplayDisplayList
pub(crate) fn play_display_list_impl(cx: &mut Cx, dd: *mut GEDevDesc) -> RResult<()> {
    if dd.is_null() {
        return Ok(());
    }
    // SAFETY: live GEDevDesc.
    let saved_rec = unsafe { (*dd).record_graphics };
    // SAFETY: live GEDevDesc.
    unsafe {
        (*dd).record_graphics = 0;
    }
    let prev_replaying = graphics_state(cx).replaying.replace(true);
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> RResult<()> {
        let nil = cx.nil().sexp();
        for i in 0..MAX_GRAPHICS_SYSTEMS {
            // SAFETY: live GEDevDesc.
            let sd = unsafe { (*dd).gesd[i] };
            if !sd.is_null()
                // SAFETY: valid GESystemDesc.
                && let Some(cb) = unsafe { (*sd).callback }
            {
                let _ = call_sys_cb(cx, cb, GE_RESTORE_STATE, dd, nil)?;
            }
        }
        // SAFETY: live GEDevDesc.
        let dl_head = unsafe { (*dd).display_list };
        if dl_head.is_null() || dl_head == nil {
            return Ok(());
        }
        // Snapshot the list elements so replay cannot be invalidated by mutation.
        cx.scope(|cx, s| {
            // SAFETY: `dl_head` is rooted in `DeviceSlot`.
            let mut cur = unsafe { Ref::from_sexp(dl_head, cx) };
            let mut ops: Vec<Root<'_>> = Vec::new();
            while let Some(p) = as_cons(cur) {
                ops.push(s.root(cx, p.car()));
                cur = p.cdr();
            }
            let base_env = s.root(cx, cx.base_env());
            let quote_sym = s.root(cx, cx.sym(robigo_rtcore::RSym::Quote));
            let internal_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b".Internal")?.into())))?;
            let rec_gr_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"recordGraphics")?.into())))?;
            let rec_gr_op = robigo_rt::prims::internal(cx, "recordGraphics").map(|r| r.sexp());
            for item in ops {
                // Stop replay if a previous operation closed `dd`.
                if super::state::find_device_index(graphics_state(cx), dd) == 0 {
                    break;
                }
                // Entry is `list2(op, args)` = `CONS(op, CONS(args, R_NilValue))`.
                let Some((op_r, args_r)) = ({
                    let r = item.bind(cx);
                    as_cons(r).and_then(|p| as_cons(p.cdr()).map(|p2| (s.root(cx, p.car()), s.root(cx, p2.car()))))
                }) else {
                    continue;
                };
                // Wrap each already-evaluated argument in `quote(arg)` so replay
                // passes the exact recorded values without re-evaluating them.
                let mut arg_list: Vec<(Option<Root<'_>>, Root<'_>)> = Vec::new();
                {
                    let mut acur = args_r.bind(cx);
                    while let Some(ap) = as_cons(acur) {
                        let tag = ap.tag().as_sym().map(|t| s.root(cx, t));
                        arg_list.push((tag, s.root(cx, ap.car())));
                        acur = ap.cdr();
                    }
                }
                let mut quoted_args = s.root(cx, cx.nil());
                for (tag, val) in arg_list.into_iter().rev() {
                    let qval = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let tail = cx.cons(val.bind(cx), cx.nil())?;
                            cx.lcons(quote_sym.bind(cx), tail)
                        })
                    })?;
                    quoted_args = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| match tag {
                            Some(t) => {
                                cx.cons_tagged(qval.bind(cx), quoted_args.bind(cx), t.bind(cx).as_sym().unwrap())
                            }
                            None => cx.cons(qval.bind(cx), quoted_args.bind(cx)),
                        })
                    })?;
                }
                let is_record_graphics = rec_gr_op.is_some_and(|op_s| op_r.bind(cx).sexp() == op_s);
                let call_expr = if is_record_graphics {
                    let inner =
                        s.capture(cx, |cx, o| cx.build(o, |cx| cx.lcons(rec_gr_sym.bind(cx), quoted_args.bind(cx))))?;
                    s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let tail = cx.cons(inner.bind(cx), cx.nil())?;
                            cx.lcons(internal_sym.bind(cx), tail)
                        })
                    })?
                } else {
                    s.capture(cx, |cx, o| cx.build(o, |cx| cx.lcons(op_r.bind(cx), quoted_args.bind(cx))))?
                };
                let _ = s.capture(cx, |cx, o| robigo_rt::eval(cx, call_expr, base_env, o))?;
            }
            Ok(())
        })
    }));
    graphics_state(cx).replaying.set(prev_replaying);
    if super::state::find_device_index(graphics_state(cx), dd) != 0 {
        // SAFETY: verified `dd` is still in the live device table.
        unsafe {
            (*dd).record_graphics = saved_rec;
        }
    }
    match unwind {
        Ok(res) => res,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// `GEcreateSnapshot(dd)`.
// R: engine.c:GEcreateSnapshot
fn create_snapshot_impl<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, dd: *mut GEDevDesc) -> RResult<Root<'s>> {
    let n_sys = graphics_state(cx).num_systems.get() as usize;
    let total = 1 + n_sys;
    let nil = cx.nil().sexp();
    let dl_copy = {
        // SAFETY: live GEDevDesc.
        let dl = unsafe { (*dd).display_list };
        if dl.is_null() || dl == nil {
            s.root(cx, cx.nil())
        } else {
            // SAFETY: `dl` is a live SEXP rooted in `DeviceSlot`.
            let dl_r = s.root(cx, unsafe { Ref::from_sexp(dl, cx) });
            s.capture(cx, |cx, o| cx.duplicate(dl_r, o))?
        }
    };
    let mut states: Vec<Root<'s>> = Vec::with_capacity(n_sys);
    for i in 0..MAX_GRAPHICS_SYSTEMS {
        if states.len() >= n_sys {
            break;
        }
        // SAFETY: live GEDevDesc.
        let sd = unsafe { (*dd).gesd[i] };
        if !sd.is_null()
            // SAFETY: valid GESystemDesc.
            && let Some(cb) = unsafe { (*sd).callback }
        {
            let st = call_sys_cb(cx, cb, GE_SAVE_SNAPSHOT_STATE, dd, nil)?;
            let r = if st.is_null() {
                s.root(cx, cx.nil())
            } else {
                // SAFETY: returned SEXP from callback.
                s.root(cx, unsafe { Ref::from_sexp(st, cx) })
            };
            states.push(r);
        }
    }
    let ver_val = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[R_GE_VERSION])?.finish().into())))?;
    let snap = s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let mut v = cx.alloc_vector::<Ref<'_>>(total)?;
            v.set(0, dl_copy.bind(cx));
            for (idx, st) in states.iter().enumerate() {
                if idx + 1 < total {
                    v.set(idx + 1, st.bind(cx));
                }
            }
            Ok(v.finish().into())
        })
    })?;
    robigo_rtbuiltins::attrib::set::set_attrib(cx, snap, b"engineVersion", ver_val)?;
    Ok(snap)
}

/// `GEplaySnapshot(snapshot, dd)`.
// R: engine.c:GEplaySnapshot
fn play_snapshot_impl(cx: &mut Cx, snapshot: Root<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    let dl_copy = cx.scope(|cx, s| {
        let dl_r = {
            let Some(lv) = snapshot.bind(cx).as_vector::<Ref<'_>>() else {
                return Err(cx.error("invalid snapshot"));
            };
            if lv.is_empty() {
                return Err(cx.error("invalid snapshot"));
            }
            s.root(cx, lv.get(0))
        };
        let dup = s.capture(cx, |cx, o| cx.duplicate(dl_r, o))?;
        let snap_sexp = snapshot.bind(cx).sexp();
        // Restore each graphics system's state from snapshot (passing the whole snapshot list,
        // matching GNU R's `GEplaySnapshot` -> `callback(GE_RestoreSnapshotState, dd, snapshot)`).
        for i in 0..MAX_GRAPHICS_SYSTEMS {
            // SAFETY: live GEDevDesc.
            let sd = unsafe { (*dd).gesd[i] };
            if !sd.is_null()
                // SAFETY: valid GESystemDesc.
                && let Some(cb) = unsafe { (*sd).callback }
            {
                let _ = call_sys_cb(cx, cb, GE_RESTORE_SNAPSHOT_STATE, dd, snap_sexp)?;
            }
        }
        Ok(dup.bind(cx).sexp())
    })?;
    // Find last element of `dl_copy`.
    let last_elt = {
        let mut cur = dl_copy;
        let nil = cx.nil().sexp();
        while !cur.is_null() && cur != nil {
            // SAFETY: live pairlist node.
            let r = unsafe { Ref::from_sexp(cur, cx) };
            let Some(p) = as_cons(r) else { break };
            let next = p.cdr().sexp();
            if next == nil {
                break;
            }
            cur = next;
        }
        cur
    };
    // SAFETY: live GEDevDesc.
    unsafe {
        (*dd).display_list = dl_copy;
        (*dd).dl_last_elt = last_elt;
    }
    sync_device_roots(cx, dd);
    play_display_list_impl(cx, dd)
}

// ---- Line end, line join, line type, pch tables -----------------------------

const LINE_ENDS: &[(&str, c_int)] = &[("round", GE_ROUND_CAP), ("butt", GE_BUTT_CAP), ("square", GE_SQUARE_CAP)];

const LINE_JOINS: &[(&str, c_int)] = &[("round", GE_ROUND_JOIN), ("mitre", GE_MITRE_JOIN), ("bevel", GE_BEVEL_JOIN)];

const LINE_TYPES: &[(&str, c_int)] = &[
    ("blank", LTY_BLANK),
    ("solid", LTY_SOLID),
    ("dashed", LTY_DASHED),
    ("dotted", LTY_DOTTED),
    ("dotdash", LTY_DOTDASH),
    ("longdash", LTY_LONGDASH),
    ("twodash", LTY_TWODASH),
];

// ---- Drawing primitives (plain extern "C" to preserve C scan segment) -------

/// `R_GE_checkVersionOrDie(version)`.
// R: engine.c:R_GE_checkVersionOrDie
#[unsafe(no_mangle)]
pub extern "C" fn R_GE_checkVersionOrDie(version: c_int) {
    if version != R_GE_VERSION {
        unsafe extern "C" {
            fn robigo_rtapi_error(msg: *const c_char) -> !;
        }
        let msg = CString::new(format!(
            "Graphics API version mismatch (device version {version}, engine version {R_GE_VERSION})"
        ))
        .unwrap();
        // SAFETY: diverges via R error.
        unsafe { robigo_rtapi_error(msg.as_ptr()) };
    }
}

/// `GEdirtyDevice(dd)`: mark `dd->dirty = TRUE`.
// R: engine.c:GEdirtyDevice
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEdirtyDevice(dd: *mut GEDevDesc) {
    if !dd.is_null() {
        // SAFETY: live GEDevDesc.
        unsafe { (*dd).dirty = 1 };
    }
}

/// `GErecording(call, dd)`: whether display list recording is currently active.
// R: engine.c:GErecording
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GErecording(_call: Sexp, dd: *mut GEDevDesc) -> c_int {
    if dd.is_null() {
        return 0;
    }
    // SAFETY: live GEDevDesc.
    unsafe { ((*dd).record_graphics != 0 && (*dd).display_list_on != 0) as c_int }
}

/// `GEMode(mode, dd)`.
// R: engine.c:GEMode
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEMode(mode: c_int, dd: *mut GEDevDesc) {
    if dd.is_null() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if !dev.is_null()
            && let Some(f) = (*dev).mode
        {
            f(mode, dev);
        }
    }
}

/// `GENewPage(gc, dd)`.
// R: engine.c:GENewPage
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GENewPage(gc: *const RGeGcontext, dd: *mut GEDevDesc) {
    if dd.is_null() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if !dev.is_null()
            && let Some(f) = (*dev).new_page
        {
            f(gc, dev);
        }
    }
}

/// `GESetClip(x1, y1, x2, y2, dd)`.
// R: engine.c:GESetClip
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GESetClip(x1: c_double, y1: c_double, x2: c_double, y2: c_double, dd: *mut GEDevDesc) {
    if dd.is_null() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if !dev.is_null() {
            (*dev).clip_left = x1.min(x2);
            (*dev).clip_right = x1.max(x2);
            (*dev).clip_bottom = y1.min(y2);
            (*dev).clip_top = y1.max(y2);
            if let Some(f) = (*dev).clip {
                f(x1, x2, y1, y2, dev);
            }
        }
    }
}

/// `GECircle(x, y, radius, gc, dd)`.
// R: engine.c:GECircle
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GECircle(
    x: c_double,
    y: c_double,
    radius: c_double,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || !x.is_finite() || !y.is_finite() || !radius.is_finite() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if !dev.is_null()
            && let Some(f) = (*dev).circle
        {
            f(x, y, radius, gc, dev);
        }
    }
}

/// `GELine(x1, y1, x2, y2, gc, dd)`.
// R: engine.c:GELine
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GELine(
    x1: c_double,
    y1: c_double,
    x2: c_double,
    y2: c_double,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        if !gc.is_null() && ((*gc).lty == LTY_BLANK || (*gc).lwd <= 0.0 || r_transparent((*gc).col)) {
            return;
        }
        let dev = (*dd).dev;
        if !dev.is_null()
            && let Some(f) = (*dev).line
        {
            f(x1, y1, x2, y2, gc, dev);
        }
    }
}

/// `GERect(x0, y0, x1, y1, gc, dd)`.
// R: engine.c:GERect
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GERect(
    x0: c_double,
    y0: c_double,
    x1: c_double,
    y1: c_double,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if !dev.is_null()
            && let Some(f) = (*dev).rect
        {
            f(x0, y0, x1, y1, gc, dev);
        }
    }
}

/// `GEPolygon(n, x, y, gc, dd)`.
// R: engine.c:GEPolygon
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEPolygon(
    n: c_int,
    x: *mut c_double,
    y: *mut c_double,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || n < 2 || x.is_null() || y.is_null() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if !dev.is_null()
            && let Some(f) = (*dev).polygon
        {
            f(n, x, y, gc, dev);
        }
    }
}

/// `GEPolyline(n, x, y, gc, dd)`.
// R: engine.c:GEPolyline
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEPolyline(
    n: c_int,
    x: *mut c_double,
    y: *mut c_double,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || n < 2 || x.is_null() || y.is_null() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        if !gc.is_null() && ((*gc).lty == LTY_BLANK || (*gc).lwd <= 0.0 || r_transparent((*gc).col)) {
            return;
        }
        let dev = (*dd).dev;
        if !dev.is_null()
            && let Some(f) = (*dev).polyline
        {
            f(n, x, y, gc, dev);
        }
    }
}

/// `GEPath(x, y, npoly, nper, winding, gc, dd)`.
// R: engine.c:GEPath
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEPath(
    x: *mut c_double,
    y: *mut c_double,
    npoly: c_int,
    nper: *mut c_int,
    winding: c_int,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || npoly <= 0 || x.is_null() || y.is_null() || nper.is_null() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if !dev.is_null()
            && let Some(f) = (*dev).path
        {
            f(x, y, npoly, nper, winding, gc, dev);
        }
    }
}

/// `GERaster(raster, w, h, x, y, width, height, angle, interpolate, gc, dd)`.
// R: engine.c:GERaster
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn GERaster(
    raster: *mut c_uint,
    w: c_int,
    h: c_int,
    x: c_double,
    y: c_double,
    width: c_double,
    height: c_double,
    angle: c_double,
    interpolate: c_int,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || raster.is_null() || w <= 0 || h <= 0 {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if !dev.is_null()
            && let Some(f) = (*dev).raster
        {
            f(raster, w, h, x, y, width, height, angle, interpolate, gc, dev);
        }
    }
}

/// `GECap(dd)`: capture raster from device (returns `R_NilValue` if unsupported).
// R: engine.c:GECap
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GECap(dd: *mut GEDevDesc) -> Sexp {
    if !dd.is_null() {
        // SAFETY: live GEDevDesc / DevDesc.
        unsafe {
            let dev = (*dd).dev;
            if !dev.is_null()
                && let Some(f) = (*dev).cap
            {
                return f(dev);
            }
        }
    }
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.nil().sexp()) }
}

/// Copy `bytes` into a NUL-terminated stack buffer (no heap allocation / no `Drop`
/// so a C device callback raising an R error via `longjmp` cannot leak or skip destructors).
#[inline]
fn copy_to_stack_cstr<const N: usize>(bytes: &[u8], buf: &mut [u8; N]) -> *const c_char {
    let len = bytes.len().min(N - 1);
    buf[..len].copy_from_slice(&bytes[..len]);
    buf[len] = 0;
    buf.as_ptr().cast()
}

/// `GEStrWidth(str, enc, gc, dd)`.
// R: engine.c:GEStrWidth
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEStrWidth(
    str_ptr: *const c_char,
    _enc: c_int,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) -> c_double {
    if dd.is_null() || str_ptr.is_null() {
        return 0.0;
    }
    // SAFETY: live GEDevDesc / DevDesc and NUL-terminated string; no Drop types live across C callbacks.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return 0.0;
        }
        let s = CStr::from_ptr(str_ptr).to_bytes();
        // Fast single-line path: pass `str_ptr` directly with zero copy or truncation.
        if !s.contains(&b'\n') {
            return if (*dev).has_text_utf8 != 0
                && let Some(f) = (*dev).str_width_utf8
            {
                f(str_ptr, gc, dev)
            } else if let Some(f) = (*dev).str_width {
                f(str_ptr, gc, dev)
            } else {
                (s.len() as f64) * (*dev).cra[0] * if !gc.is_null() { (*gc).cex } else { 1.0 }
            };
        }
        let mut max_w = 0.0f64;
        let mut line_buf = [0u8; 4096];
        for line in s.split(|&b| b == b'\n') {
            let ptr = copy_to_stack_cstr(line, &mut line_buf);
            let w = if (*dev).has_text_utf8 != 0
                && let Some(f) = (*dev).str_width_utf8
            {
                f(ptr, gc, dev)
            } else if let Some(f) = (*dev).str_width {
                f(ptr, gc, dev)
            } else {
                (line.len() as f64) * (*dev).cra[0] * if !gc.is_null() { (*gc).cex } else { 1.0 }
            };
            if w > max_w {
                max_w = w;
            }
        }
        max_w
    }
}

/// `GEStrHeight(str, enc, gc, dd)`.
// R: engine.c:GEStrHeight
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEStrHeight(
    str_ptr: *const c_char,
    _enc: c_int,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) -> c_double {
    if dd.is_null() || str_ptr.is_null() {
        return 0.0;
    }
    // SAFETY: live GEDevDesc / DevDesc and NUL-terminated string.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return 0.0;
        }
        let s = CStr::from_ptr(str_ptr).to_bytes();
        let nlines = s.iter().filter(|&&b| b == b'\n').count() + 1;
        let cex = if !gc.is_null() { (*gc).cex } else { 1.0 };
        let lheight = if !gc.is_null() { (*gc).lineheight } else { 1.2 };
        let ps = if !gc.is_null() && (*gc).ps > 0.0 { (*gc).ps } else { (*dev).startps.max(12.0) };
        let mut asc = 0.0f64;
        let mut desc = 0.0f64;
        let mut wid = 0.0f64;
        if let Some(mi) = (*dev).metric_info {
            mi(b'M' as c_int, gc, &mut asc, &mut desc, &mut wid, dev);
        }
        let char_h = if asc > 0.0 { asc } else { (*dev).cra[1] * cex * (ps / (*dev).startps.max(1.0)) };
        if nlines == 1 { char_h } else { char_h + ((nlines - 1) as f64) * (*dev).cra[1] * cex * lheight }
    }
}

/// `GEText(x, y, str, enc, x_adjust, y_adjust, rot, gc, dd)`.
// R: engine.c:GEText
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn GEText(
    x: c_double,
    y: c_double,
    str_ptr: *const c_char,
    enc: c_int,
    x_adjust: c_double,
    y_adjust: c_double,
    rot: c_double,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || str_ptr.is_null() || !x.is_finite() || !y.is_finite() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc and NUL-terminated string.
    unsafe {
        if !gc.is_null() && r_transparent((*gc).col) {
            return;
        }
        let dev = (*dd).dev;
        if dev.is_null() {
            return;
        }
        let text_fn =
            if (*dev).has_text_utf8 != 0 && (*dev).text_utf8.is_some() { (*dev).text_utf8 } else { (*dev).text };
        let Some(f) = text_fn else {
            return;
        };
        let s = CStr::from_ptr(str_ptr).to_bytes();
        let hadj = if x_adjust.is_finite() { x_adjust } else { 0.5 };
        let vadj = if y_adjust.is_finite() { y_adjust } else { 0.5 };
        let rad = rot * std::f64::consts::PI / 180.0;
        let cos_r = rad.cos();
        let sin_r = rad.sin();
        let cex = if !gc.is_null() { (*gc).cex } else { 1.0 };
        let lheight = if !gc.is_null() { (*gc).lineheight } else { 1.2 };
        let line_step = (*dev).cra[1] * cex * lheight;
        let total_h = GEStrHeight(str_ptr, enc, gc, dd);
        // Fast single-line path: pass `str_ptr` directly with zero copy or truncation.
        if !s.contains(&b'\n') {
            let y_off = (1.0 - vadj) * total_h - line_step + (*dev).y_char_offset * line_step;
            let lx = x - y_off * sin_r;
            let ly = y + y_off * cos_r;
            let dev_hadj = if (*dev).can_h_adj == 2 {
                hadj
            } else if (*dev).can_h_adj == 1 && (hadj == 0.0 || hadj == 0.5 || hadj == 1.0) {
                hadj
            } else {
                0.0
            };
            let (adj_x, adj_y) = if dev_hadj == hadj {
                (lx, ly)
            } else {
                let w = GEStrWidth(str_ptr, enc, gc, dd);
                (lx - hadj * w * cos_r, ly - hadj * w * sin_r)
            };
            f(adj_x, adj_y, str_ptr, rot, dev_hadj, gc, dev);
            return;
        }
        // Multi-line path: stack buffer has no `Drop` across C device callback `f(...)`.
        let mut line_buf = [0u8; 4096];
        for (idx, line) in s.split(|&b| b == b'\n').enumerate() {
            let ptr = copy_to_stack_cstr(line, &mut line_buf);
            let y_off = (1.0 - vadj) * total_h - ((idx + 1) as f64) * line_step + (*dev).y_char_offset * line_step;
            let lx = x - y_off * sin_r;
            let ly = y + y_off * cos_r;
            let dev_hadj = if (*dev).can_h_adj == 2 {
                hadj
            } else if (*dev).can_h_adj == 1 && (hadj == 0.0 || hadj == 0.5 || hadj == 1.0) {
                hadj
            } else {
                0.0
            };
            let adj_x = if dev_hadj == hadj {
                lx
            } else {
                let w = GEStrWidth(ptr, enc, gc, dd);
                lx - hadj * w * cos_r
            };
            let adj_y = if dev_hadj == hadj {
                ly
            } else {
                let w = GEStrWidth(ptr, enc, gc, dd);
                ly - hadj * w * sin_r
            };
            f(adj_x, adj_y, ptr, rot, dev_hadj, gc, dev);
        }
    }
}

/// `GESymbol(x, y, pch, size, gc, dd)`: draws R's 26 standard plotting symbols
/// (`pch = 0..25`) or a single character (`pch >= 32` or `pch < 0`).
// R: engine.c:GESymbol
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GESymbol(
    x: c_double,
    y: c_double,
    pch: c_int,
    size: c_double,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || gc.is_null() || pch == i32::MIN || !x.is_finite() || !y.is_finite() || !size.is_finite() {
        return;
    }
    let r = 0.375 * size;
    let r_tri = r * std::f64::consts::SQRT_2;
    // SAFETY: `gc` is non-null.
    let mut gc_local = unsafe { *gc };
    // Character symbol (no heap allocations live across C callback)
    if !(0..32).contains(&pch) {
        let ch = if pch < 0 { char::from_u32((-pch) as u32).unwrap_or('?') } else { (pch as u8) as char };
        let mut utf8 = [0u8; 8];
        let s = ch.encode_utf8(&mut utf8);
        let mut cbuf = [0u8; 16];
        let ptr = copy_to_stack_cstr(s.as_bytes(), &mut cbuf);
        // SAFETY: live GEDevDesc.
        unsafe { GEText(x, y, ptr, 1, 0.5, 0.5, 0.0, gc, dd) };
        return;
    }
    if !(0..=25).contains(&pch) {
        return;
    }
    let no_fill = 0i32; // transparent
    let draw_poly = |xs: &mut [f64], ys: &mut [f64], g: *const RGeGcontext| {
        // SAFETY: live GEDevDesc and valid slices.
        unsafe { GEPolygon(xs.len() as c_int, xs.as_mut_ptr(), ys.as_mut_ptr(), g, dd) };
    };
    // SAFETY: live GEDevDesc and valid `gc`.
    unsafe {
        match pch {
            0 => {
                gc_local.fill = no_fill;
                GERect(x - r, y - r, x + r, y + r, &gc_local, dd);
            }
            1 => {
                gc_local.fill = no_fill;
                GECircle(x, y, r, &gc_local, dd);
            }
            2 => {
                gc_local.fill = no_fill;
                let mut xs = [x, x - r_tri, x + r_tri];
                let mut ys = [y + r_tri, y - r_tri * 0.5, y - r_tri * 0.5];
                draw_poly(&mut xs, &mut ys, &gc_local);
            }
            3 => {
                GELine(x - r_tri, y, x + r_tri, y, gc, dd);
                GELine(x, y - r_tri, x, y + r_tri, gc, dd);
            }
            4 => {
                GELine(x - r, y - r, x + r, y + r, gc, dd);
                GELine(x - r, y + r, x + r, y - r, gc, dd);
            }
            5 => {
                gc_local.fill = no_fill;
                let mut xs = [x - r_tri, x, x + r_tri, x];
                let mut ys = [y, y + r_tri, y, y - r_tri];
                draw_poly(&mut xs, &mut ys, &gc_local);
            }
            6 => {
                gc_local.fill = no_fill;
                let mut xs = [x, x - r_tri, x + r_tri];
                let mut ys = [y - r_tri, y + r_tri * 0.5, y + r_tri * 0.5];
                draw_poly(&mut xs, &mut ys, &gc_local);
            }
            7 => {
                gc_local.fill = no_fill;
                GERect(x - r, y - r, x + r, y + r, &gc_local, dd);
                GELine(x - r, y - r, x + r, y + r, gc, dd);
                GELine(x - r, y + r, x + r, y - r, gc, dd);
            }
            8 => {
                GELine(x - r, y - r, x + r, y + r, gc, dd);
                GELine(x - r, y + r, x + r, y - r, gc, dd);
                GELine(x - r_tri, y, x + r_tri, y, gc, dd);
                GELine(x, y - r_tri, x, y + r_tri, gc, dd);
            }
            9 => {
                gc_local.fill = no_fill;
                let mut xs = [x - r_tri, x, x + r_tri, x];
                let mut ys = [y, y + r_tri, y, y - r_tri];
                draw_poly(&mut xs, &mut ys, &gc_local);
                GELine(x - r_tri, y, x + r_tri, y, gc, dd);
                GELine(x, y - r_tri, x, y + r_tri, gc, dd);
            }
            10 => {
                gc_local.fill = no_fill;
                GECircle(x, y, r, &gc_local, dd);
                GELine(x - r, y, x + r, y, gc, dd);
                GELine(x, y - r, x, y + r, gc, dd);
            }
            11 => {
                gc_local.fill = no_fill;
                let mut xs1 = [x, x - r_tri, x + r_tri];
                let mut ys1 = [y + r_tri, y - r_tri * 0.5, y - r_tri * 0.5];
                draw_poly(&mut xs1, &mut ys1, &gc_local);
                let mut xs2 = [x, x - r_tri, x + r_tri];
                let mut ys2 = [y - r_tri, y + r_tri * 0.5, y + r_tri * 0.5];
                draw_poly(&mut xs2, &mut ys2, &gc_local);
            }
            12 => {
                gc_local.fill = no_fill;
                GERect(x - r, y - r, x + r, y + r, &gc_local, dd);
                GELine(x - r, y, x + r, y, gc, dd);
                GELine(x, y - r, x, y + r, gc, dd);
            }
            13 => {
                gc_local.fill = no_fill;
                GECircle(x, y, r, &gc_local, dd);
                GELine(x - r, y - r, x + r, y + r, gc, dd);
                GELine(x - r, y + r, x + r, y - r, gc, dd);
            }
            14 => {
                gc_local.fill = no_fill;
                GERect(x - r, y - r, x + r, y + r, &gc_local, dd);
                GELine(x - r, y - r, x, y + r, gc, dd);
                GELine(x + r, y - r, x, y + r, gc, dd);
            }
            15 => {
                gc_local.fill = gc_local.col;
                gc_local.col = no_fill;
                GERect(x - r, y - r, x + r, y + r, &gc_local, dd);
            }
            16 => {
                gc_local.fill = gc_local.col;
                gc_local.col = no_fill;
                GECircle(x, y, r, &gc_local, dd);
            }
            17 => {
                gc_local.fill = gc_local.col;
                gc_local.col = no_fill;
                let mut xs = [x, x - r_tri, x + r_tri];
                let mut ys = [y + r_tri, y - r_tri * 0.5, y - r_tri * 0.5];
                draw_poly(&mut xs, &mut ys, &gc_local);
            }
            18 => {
                gc_local.fill = gc_local.col;
                gc_local.col = no_fill;
                let mut xs = [x - r_tri, x, x + r_tri, x];
                let mut ys = [y, y + r_tri, y, y - r_tri];
                draw_poly(&mut xs, &mut ys, &gc_local);
            }
            19 => {
                gc_local.fill = gc_local.col;
                GECircle(x, y, r, &gc_local, dd);
            }
            20 => {
                gc_local.fill = gc_local.col;
                GECircle(x, y, r * (2.0 / 3.0), &gc_local, dd);
            }
            21 => {
                GECircle(x, y, r, gc, dd);
            }
            22 => {
                GERect(x - r, y - r, x + r, y + r, gc, dd);
            }
            23 => {
                let mut xs = [x - r_tri, x, x + r_tri, x];
                let mut ys = [y, y + r_tri, y, y - r_tri];
                draw_poly(&mut xs, &mut ys, gc);
            }
            24 => {
                let mut xs = [x, x - r_tri, x + r_tri];
                let mut ys = [y + r_tri, y - r_tri * 0.5, y - r_tri * 0.5];
                draw_poly(&mut xs, &mut ys, gc);
            }
            25 => {
                let mut xs = [x, x - r_tri, x + r_tri];
                let mut ys = [y - r_tri, y + r_tri * 0.5, y + r_tri * 0.5];
                draw_poly(&mut xs, &mut ys, gc);
            }
            _ => {}
        }
    }
}

/// Arguments packed by `api.c:GEXspline` for `robigo_rtapi_ge_xspline`.
#[repr(C)]
pub struct XsplineArgs {
    pub n: c_int,
    pub x: *mut c_double,
    pub y: *mut c_double,
    pub s: *mut c_double,
    pub open: c_int,
    pub rep_ends: c_int,
    pub draw: c_int,
    pub gc: *const RGeGcontext,
    pub dd: *mut GEDevDesc,
}

/// Blanc-Schlick X-spline basis blending function `f(u, p)` (R: `engine.c:f_blend`).
const XSPLINE_MAXNUMPTS: usize = 25000;
const XSPLINE_LOW_PRECISION: f64 = 1.0;
const XSPLINE_MAX_STEP: f64 = 0.2;

fn xspline_f_blend(numerator: f64, denominator: f64) -> f64 {
    let p = 2.0 * denominator * denominator;
    let u = numerator / denominator;
    let u2 = u * u;
    u * u2 * (10.0 - p + (2.0 * p - 15.0) * u + (6.0 - p) * u2)
}

fn xspline_g_blend(u: f64, q: f64) -> f64 {
    u * (q + u * (2.0 * q + u * (8.0 - 12.0 * q + u * (14.0 * q - 11.0 + u * (4.0 - 5.0 * q)))))
}

fn xspline_h_blend(u: f64, q: f64) -> f64 {
    let u2 = u * u;
    u * (q + u * (2.0 * q + u2 * (-2.0 * q - u * q)))
}

fn xspline_neg_s1(t: f64, s1: f64) -> (f64, f64) {
    (xspline_h_blend(-t, -s1), xspline_g_blend(t, -s1))
}

fn xspline_neg_s2(t: f64, s2: f64) -> (f64, f64) {
    (xspline_g_blend(1.0 - t, -s2), xspline_h_blend(t - 1.0, -s2))
}

fn xspline_pos_s1(k: f64, t: f64, s1: f64) -> (f64, f64) {
    let tk0 = k + 1.0 + s1;
    let a0 = if t + k + 1.0 < tk0 { xspline_f_blend(t + k + 1.0 - tk0, k - tk0) } else { 0.0 };
    let tk2 = k + 1.0 - s1;
    let a2 = xspline_f_blend(t + k + 1.0 - tk2, k + 2.0 - tk2);
    (a0, a2)
}

fn xspline_pos_s2(k: f64, t: f64, s2: f64) -> (f64, f64) {
    let tk1 = k + 2.0 + s2;
    let a1 = xspline_f_blend(t + k + 1.0 - tk1, k + 1.0 - tk1);
    let tk3 = k + 2.0 - s2;
    let a3 = if t + k + 1.0 > tk3 { xspline_f_blend(t + k + 1.0 - tk3, k + 3.0 - tk3) } else { 0.0 };
    (a1, a3)
}

fn xspline_point_computing(a: &[f64; 4], px: &[f64; 4], py: &[f64; 4]) -> (f64, f64) {
    let w = a[0] + a[1] + a[2] + a[3];
    (
        (a[0] * px[0] + a[1] * px[1] + a[2] * px[2] + a[3] * px[3]) / w,
        (a[0] * py[0] + a[1] * py[1] + a[2] * py[2] + a[3] * py[3]) / w,
    )
}

struct XsplineDevGeom {
    left: f64,
    right: f64,
    bottom: f64,
    top: f64,
    ipr: [f64; 2],
}

impl XsplineDevGeom {
    fn from_dd(dd: *mut GEDevDesc) -> Self {
        if dd.is_null() {
            return Self { left: 0.0, right: 1.0, bottom: 0.0, top: 1.0, ipr: [1.0, 1.0] };
        }
        // SAFETY: `dd` is a live `GEDevDesc`.
        let dev = unsafe { (*dd).dev };
        if dev.is_null() {
            return Self { left: 0.0, right: 1.0, bottom: 0.0, top: 1.0, ipr: [1.0, 1.0] };
        }
        // SAFETY: `dev` is a live `DevDesc`.
        unsafe {
            Self { left: (*dev).left, right: (*dev).right, bottom: (*dev).bottom, top: (*dev).top, ipr: (*dev).ipr }
        }
    }

    fn from_dev_x_inches(&self, v: f64) -> f64 {
        (v - self.left) / (self.right - self.left) * (self.right - self.left).abs() * self.ipr[0]
    }

    fn from_dev_y_inches(&self, v: f64) -> f64 {
        (v - self.bottom) / (self.top - self.bottom) * (self.top - self.bottom).abs() * self.ipr[1]
    }

    fn to_dev_x_inches(&self, v: f64) -> f64 {
        let ndc = (v / self.ipr[0]) / (self.right - self.left).abs();
        self.left + ndc * (self.right - self.left)
    }

    fn to_dev_y_inches(&self, v: f64) -> f64 {
        let ndc = (v / self.ipr[1]) / (self.top - self.bottom).abs();
        self.bottom + ndc * (self.top - self.bottom)
    }

    fn dev_diag_1200(&self) -> f64 {
        let w = (self.right - self.left) * self.ipr[0] * 1200.0;
        let h = (self.top - self.bottom) * self.ipr[1] * 1200.0;
        (w * w + h * h).sqrt()
    }
}

fn xspline_add_point(
    cx: &mut Cx,
    x: f64,
    y: f64,
    geom: &XsplineDevGeom,
    xpoints: &mut Vec<f64>,
    ypoints: &mut Vec<f64>,
) -> RResult<()> {
    if xpoints.len() >= XSPLINE_MAXNUMPTS {
        let tmp_n = xpoints.len() + 200;
        return Err(cx.error(&format!("add_point - reached MAXNUMPTS ({tmp_n})")));
    }
    if let (Some(&lx), Some(&ly)) = (xpoints.last(), ypoints.last())
        && lx == x
        && ly == y
    {
        return Ok(());
    }
    xpoints.push(geom.to_dev_x_inches(x / 1200.0));
    ypoints.push(geom.to_dev_y_inches(y / 1200.0));
    Ok(())
}

fn xspline_step_computing(
    k: i32,
    px: &[f64; 4],
    py: &[f64; 4],
    s1: f64,
    s2: f64,
    precision: f64,
    geom: &XsplineDevGeom,
) -> f64 {
    if s1 == 0.0 && s2 == 0.0 {
        return 1.0;
    }
    let kf = k as f64;
    let (xstart, ystart) = if s1 > 0.0 {
        let (a0, a2) = xspline_pos_s1(kf, 0.0, s1);
        let (a1, a3) = if s2 < 0.0 { xspline_neg_s2(0.0, s2) } else { xspline_pos_s2(kf, 0.0, s2) };
        xspline_point_computing(&[a0, a1, a2, a3], px, py)
    } else {
        (px[1], py[1])
    };
    let (xend, yend) = if s2 > 0.0 {
        let (a0, a2) = if s1 < 0.0 { xspline_neg_s1(1.0, s1) } else { xspline_pos_s1(kf, 1.0, s1) };
        let (a1, a3) = xspline_pos_s2(kf, 1.0, s2);
        xspline_point_computing(&[a0, a1, a2, a3], px, py)
    } else {
        (px[2], py[2])
    };
    let (a0, a2, a1, a3) = if s2 > 0.0 {
        let (a0, a2) = if s1 < 0.0 { xspline_neg_s1(0.5, s1) } else { xspline_pos_s1(kf, 0.5, s1) };
        let (a1, a3) = xspline_pos_s2(kf, 0.5, s2);
        (a0, a2, a1, a3)
    } else if s1 < 0.0 {
        let (a0, a2) = xspline_neg_s1(0.5, s1);
        let (a1, a3) = xspline_neg_s2(0.5, s2);
        (a0, a2, a1, a3)
    } else {
        let (a0, a2) = xspline_pos_s1(kf, 0.5, s1);
        let (a1, a3) = xspline_neg_s2(0.5, s2);
        (a0, a2, a1, a3)
    };
    let (xmid, ymid) = xspline_point_computing(&[a0, a1, a2, a3], px, py);

    let xv1 = xstart - xmid;
    let yv1 = ystart - ymid;
    let xv2 = xend - xmid;
    let yv2 = yend - ymid;
    let scal_prod = xv1 * xv2 + yv1 * yv2;
    let sides_length_prod = ((xv1 * xv1 + yv1 * yv1) * (xv2 * xv2 + yv2 * yv2)).sqrt();
    let angle_cos = if sides_length_prod == 0.0 { 0.0 } else { scal_prod / sides_length_prod };

    let xlength = xend - xstart;
    let ylength = yend - ystart;
    let mut start_to_end_dist = (xlength * xlength + ylength * ylength).sqrt();
    let dev_diag = geom.dev_diag_1200();
    if start_to_end_dist > dev_diag {
        start_to_end_dist = dev_diag;
    }
    let mut number_of_steps = start_to_end_dist.sqrt() / 2.0;
    number_of_steps += ((1.0 + angle_cos) * 10.0) as i32 as f64;
    let mut step = if number_of_steps == 0.0 { 1.0 } else { precision / number_of_steps };
    if step > XSPLINE_MAX_STEP || step == 0.0 {
        step = XSPLINE_MAX_STEP;
    }
    step
}

#[allow(clippy::too_many_arguments)]
fn xspline_segment_computing(
    cx: &mut Cx,
    step: f64,
    k: i32,
    px: &[f64; 4],
    py: &[f64; 4],
    s1: f64,
    s2: f64,
    geom: &XsplineDevGeom,
    xpoints: &mut Vec<f64>,
    ypoints: &mut Vec<f64>,
) -> RResult<()> {
    let kf = k as f64;
    let mut t = 0.0;
    while t < 1.0 {
        let (a0, a2) = if s1 < 0.0 { xspline_neg_s1(t, s1) } else { xspline_pos_s1(kf, t, s1) };
        let (a1, a3) = if s2 < 0.0 { xspline_neg_s2(t, s2) } else { xspline_pos_s2(kf, t, s2) };
        let (nx, ny) = xspline_point_computing(&[a0, a1, a2, a3], px, py);
        xspline_add_point(cx, nx, ny, geom, xpoints, ypoints)?;
        t += step;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn xspline_last_segment_computing(
    cx: &mut Cx,
    k: i32,
    px: &[f64; 4],
    py: &[f64; 4],
    s1: f64,
    s2: f64,
    geom: &XsplineDevGeom,
    xpoints: &mut Vec<f64>,
    ypoints: &mut Vec<f64>,
) -> RResult<()> {
    let kf = k as f64;
    let t = 1.0;
    let (a0, a2) = if s1 < 0.0 { xspline_neg_s1(t, s1) } else { xspline_pos_s1(kf, t, s1) };
    let (a1, a3) = if s2 < 0.0 { xspline_neg_s2(t, s2) } else { xspline_pos_s2(kf, t, s2) };
    let (nx, ny) = xspline_point_computing(&[a0, a1, a2, a3], px, py);
    xspline_add_point(cx, nx, ny, geom, xpoints, ypoints)
}

/// Evaluate Blanc-Schlick X-spline curve through control points `(x, y)` with
/// shape parameters `s`, `open`, and `rep_ends` (R: `engine.c:GEXspline` + `xspline.c`).
// R: engine.c:GEXspline, xspline.c:compute_open_spline, xspline.c:compute_closed_spline
fn compute_xspline(
    cx: &mut Cx,
    x: &[f64],
    y: &[f64],
    s: &[f64],
    open: bool,
    rep_ends: bool,
    dd: *mut GEDevDesc,
) -> RResult<(Vec<f64>, Vec<f64>)> {
    let n = x.len();
    let geom = XsplineDevGeom::from_dd(dd);
    let asp = if geom.ipr[1] != 0.0 { geom.ipr[0] / geom.ipr[1] } else { 1.0 };
    let ys: Vec<f64> = y.iter().map(|&v| v * asp).collect();

    let copy_cp = |pi: usize, idx: usize, px: &mut [f64; 4], py: &mut [f64; 4], ps: &mut [f64; 4]| {
        let j = idx % n;
        px[pi] = geom.from_dev_x_inches(x[j]) * 1200.0;
        py[pi] = geom.from_dev_y_inches(ys[j]) * 1200.0;
        ps[pi] = s[j];
    };

    let mut xpoints = Vec::new();
    let mut ypoints = Vec::new();
    let mut px = [0.0f64; 4];
    let mut py = [0.0f64; 4];
    let mut ps = [0.0f64; 4];

    if open {
        if rep_ends && n < 2 {
            return Err(cx.error("there must be at least two control points"));
        }
        if !rep_ends && n < 4 {
            return Err(cx.error("there must be at least four control points"));
        }
        if rep_ends {
            copy_cp(0, 0, &mut px, &mut py, &mut ps);
            copy_cp(1, 0, &mut px, &mut py, &mut ps);
            copy_cp(2, 1, &mut px, &mut py, &mut ps);
            if n == 2 {
                copy_cp(3, 1, &mut px, &mut py, &mut ps);
            } else {
                copy_cp(3, 2, &mut px, &mut py, &mut ps);
            }
            let mut k = 0i32;
            loop {
                let step = xspline_step_computing(k, &px, &py, ps[1], ps[2], XSPLINE_LOW_PRECISION, &geom);
                xspline_segment_computing(cx, step, k, &px, &py, ps[1], ps[2], &geom, &mut xpoints, &mut ypoints)?;
                if (k as usize) + 3 >= n {
                    break;
                }
                let ku = k as usize;
                copy_cp(0, ku, &mut px, &mut py, &mut ps);
                copy_cp(1, ku + 1, &mut px, &mut py, &mut ps);
                copy_cp(2, ku + 2, &mut px, &mut py, &mut ps);
                copy_cp(3, ku + 3, &mut px, &mut py, &mut ps);
                k += 1;
            }
            if n == 2 {
                copy_cp(0, n - 2, &mut px, &mut py, &mut ps);
            } else {
                copy_cp(0, n - 3, &mut px, &mut py, &mut ps);
            }
            copy_cp(1, n - 2, &mut px, &mut py, &mut ps);
            copy_cp(2, n - 1, &mut px, &mut py, &mut ps);
            copy_cp(3, n - 1, &mut px, &mut py, &mut ps);
            let step = xspline_step_computing(k, &px, &py, ps[1], ps[2], XSPLINE_LOW_PRECISION, &geom);
            xspline_segment_computing(cx, step, k, &px, &py, ps[1], ps[2], &geom, &mut xpoints, &mut ypoints)?;
            xspline_add_point(cx, px[3], py[3], &geom, &mut xpoints, &mut ypoints)?;
        } else {
            let mut k = 0usize;
            while k + 3 < n {
                copy_cp(0, k, &mut px, &mut py, &mut ps);
                copy_cp(1, k + 1, &mut px, &mut py, &mut ps);
                copy_cp(2, k + 2, &mut px, &mut py, &mut ps);
                copy_cp(3, k + 3, &mut px, &mut py, &mut ps);
                let step = xspline_step_computing(k as i32, &px, &py, ps[1], ps[2], XSPLINE_LOW_PRECISION, &geom);
                xspline_segment_computing(
                    cx,
                    step,
                    k as i32,
                    &px,
                    &py,
                    ps[1],
                    ps[2],
                    &geom,
                    &mut xpoints,
                    &mut ypoints,
                )?;
                k += 1;
            }
            xspline_last_segment_computing(
                cx,
                (n - 4) as i32,
                &px,
                &py,
                ps[1],
                ps[2],
                &geom,
                &mut xpoints,
                &mut ypoints,
            )?;
        }
    } else {
        if n < 3 {
            return Err(cx.error("There must be at least three control points"));
        }
        copy_cp(0, n - 1, &mut px, &mut py, &mut ps);
        copy_cp(1, 0, &mut px, &mut py, &mut ps);
        copy_cp(2, 1, &mut px, &mut py, &mut ps);
        copy_cp(3, 2, &mut px, &mut py, &mut ps);
        for k in 0..n {
            let step = xspline_step_computing(k as i32, &px, &py, ps[1], ps[2], XSPLINE_LOW_PRECISION, &geom);
            xspline_segment_computing(cx, step, k as i32, &px, &py, ps[1], ps[2], &geom, &mut xpoints, &mut ypoints)?;
            copy_cp(0, k, &mut px, &mut py, &mut ps);
            copy_cp(1, k + 1, &mut px, &mut py, &mut ps);
            copy_cp(2, k + 2, &mut px, &mut py, &mut ps);
            copy_cp(3, k + 3, &mut px, &mut py, &mut ps);
        }
    }

    if asp != 0.0 && asp != 1.0 {
        for v in &mut ypoints {
            *v /= asp;
        }
    }
    Ok((xpoints, ypoints))
}

/// `R_GE_rasterInterpolate(sraster, swidth, sheight, draster, dwidth, dheight)`:
/// bilinear interpolation of an RGBA raster.
// R: engine.c:R_GE_rasterInterpolate
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_GE_rasterInterpolate(
    sraster: *mut c_uint,
    swidth: c_int,
    sheight: c_int,
    draster: *mut c_uint,
    dwidth: c_int,
    dheight: c_int,
) {
    if sraster.is_null() || draster.is_null() || swidth <= 0 || sheight <= 0 || dwidth <= 0 || dheight <= 0 {
        return;
    }
    let sw = swidth as usize;
    let sh = sheight as usize;
    let dw = dwidth as usize;
    let dh = dheight as usize;
    // SAFETY: caller guarantees valid raster buffers.
    let src = unsafe { std::slice::from_raw_parts(sraster, sw * sh) };
    // SAFETY: caller guarantees valid raster buffers.
    let dst = unsafe { std::slice::from_raw_parts_mut(draster, dw * dh) };
    let x_scale = if dw > 1 { (sw - 1) as f64 / (dw - 1) as f64 } else { 0.0 };
    let y_scale = if dh > 1 { (sh - 1) as f64 / (dh - 1) as f64 } else { 0.0 };
    for dy in 0..dh {
        let sy = dy as f64 * y_scale;
        let y0 = (sy.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f64;
        for dx in 0..dw {
            let sx = dx as f64 * x_scale;
            let x0 = (sx.floor() as usize).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx - x0 as f64;
            let c00 = src[y0 * sw + x0];
            let c10 = src[y0 * sw + x1];
            let c01 = src[y1 * sw + x0];
            let c11 = src[y1 * sw + x1];
            let mut out = 0u32;
            for shift in [0u32, 8, 16, 24] {
                let v00 = ((c00 >> shift) & 0xff) as f64;
                let v10 = ((c10 >> shift) & 0xff) as f64;
                let v01 = ((c01 >> shift) & 0xff) as f64;
                let v11 = ((c11 >> shift) & 0xff) as f64;
                let v = (1.0 - fy) * ((1.0 - fx) * v00 + fx * v10) + fy * ((1.0 - fx) * v01 + fx * v11);
                out |= ((v.round().clamp(0.0, 255.0)) as u32) << shift;
            }
            dst[dy * dw + dx] = out;
        }
    }
}

// ---- Entry exports (allocate, evaluate R, or signal R errors) ---------------

pub(crate) fn register_system_impl(cx: &mut Cx, cb: GEcallback, system_register_index: *mut c_int) -> RResult<()> {
    let idx = {
        let gs = graphics_state(cx);
        let mut systems = gs.systems.borrow_mut();
        let slot = (0..MAX_GRAPHICS_SYSTEMS).find(|&i| systems[i].is_none());
        if let Some(i) = slot {
            systems[i] = Some(cb);
            gs.num_systems.set(gs.num_systems.get() + 1);
        }
        slot
    };
    let Some(idx) = idx else {
        return Err(cx.error("too many graphics systems registered"));
    };
    if !system_register_index.is_null() {
        // SAFETY: caller's output pointer.
        unsafe { *system_register_index = idx as c_int };
    }
    // Initialise the newly registered system on every open device.
    let open_dds: Vec<*mut GEDevDesc> = {
        let gs = graphics_state(cx);
        let devs = gs.devices.borrow();
        devs.iter().skip(1).flatten().map(|s| s.dd).collect()
    };
    let nil = cx.nil().sexp();
    for dd in open_dds {
        if dd.is_null() {
            continue;
        }
        // SAFETY: calloc'd GESystemDesc, freed on unregister or device kill.
        let sd = unsafe { libc::calloc(1, std::mem::size_of::<GESystemDesc>()).cast::<GESystemDesc>() };
        if sd.is_null() {
            let _ = unregister_system_impl(cx, idx as c_int);
            if !system_register_index.is_null() {
                // SAFETY: caller's output pointer.
                unsafe { *system_register_index = -1 };
            }
            return Err(cx.error("unable to allocate memory (in GEregisterSystem)"));
        }
        // SAFETY: live GEDevDesc.
        unsafe {
            (*sd).callback = Some(cb);
            (*dd).gesd[idx] = sd;
        }
        if let Err(err) = call_sys_cb(cx, cb, GE_INIT_STATE, dd, nil) {
            let _ = unregister_system_impl(cx, idx as c_int);
            if !system_register_index.is_null() {
                // SAFETY: caller's output pointer.
                unsafe { *system_register_index = -1 };
            }
            return Err(err);
        }
    }
    Ok(())
}

pub(crate) fn unregister_system_impl(cx: &mut Cx, register_index: c_int) -> RResult<()> {
    if register_index < 0 || (register_index as usize) >= MAX_GRAPHICS_SYSTEMS {
        return Ok(());
    }
    let idx = register_index as usize;
    let open_dds: Vec<*mut GEDevDesc> = {
        let gs = graphics_state(cx);
        let devs = gs.devices.borrow();
        devs.iter().skip(1).flatten().map(|s| s.dd).collect()
    };
    let nil = cx.nil().sexp();
    for dd in open_dds {
        if dd.is_null() {
            continue;
        }
        // SAFETY: live GEDevDesc.
        let sd = unsafe { (*dd).gesd[idx] };
        if !sd.is_null() {
            // SAFETY: valid GESystemDesc.
            if let Some(cb) = unsafe { (*sd).callback } {
                let _ = call_sys_cb(cx, cb, GE_FINALISE_STATE, dd, nil);
            }
            // SAFETY: `sd` was calloc'd.
            unsafe {
                libc::free(sd.cast());
                (*dd).gesd[idx] = std::ptr::null_mut();
            }
        }
    }
    let gs = graphics_state(cx);
    let mut systems = gs.systems.borrow_mut();
    if systems[idx].take().is_some() {
        gs.num_systems.set((gs.num_systems.get() - 1).max(0));
    }
    Ok(())
}

pub(crate) fn ge_lend_par_impl(cx: &mut Cx, value: Root<'_>, ind: c_int) -> RResult<c_int> {
    let v = value.bind(cx);
    let idx = ind as usize;
    if let Some(sv) = v.as_vector::<Char<'_>>() {
        let s = sv.get(idx).bytes();
        for &(name, code) in LINE_ENDS {
            if s == name.as_bytes() {
                return Ok(code);
            }
        }
        return Err(cx.error("invalid line end"));
    }
    if let Some(iv) = v.as_vector::<i32>() {
        let code = iv.get(idx);
        if code == robigo_heap::NA_INTEGER || code < 0 {
            return Err(cx.error("invalid line end"));
        }
        let c = if code > 0 { (code - 1) as usize % LINE_ENDS.len() } else { 0 };
        return Ok(LINE_ENDS[c].1);
    }
    if let Some(rv) = v.as_vector::<f64>() {
        let r = rv.get(idx);
        if !r.is_finite() || r < 0.0 {
            return Err(cx.error("invalid line end"));
        }
        let code = r as i32;
        let c = if code > 0 { (code - 1) as usize % LINE_ENDS.len() } else { 0 };
        return Ok(LINE_ENDS[c].1);
    }
    Err(cx.error("invalid line end"))
}

pub(crate) fn ge_lend_get_impl(cx: &mut Cx, lend: c_int) -> RResult<Sexp> {
    for &(name, code) in LINE_ENDS {
        if code == lend {
            return cx.scope(|cx, s| {
                let res = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(name.as_bytes(), Encoding::Native)))?;
                Ok(res.bind(cx).sexp())
            });
        }
    }
    Err(cx.error("invalid line end"))
}

pub(crate) fn ge_ljoin_par_impl(cx: &mut Cx, value: Root<'_>, ind: c_int) -> RResult<c_int> {
    let v = value.bind(cx);
    let idx = ind as usize;
    if let Some(sv) = v.as_vector::<Char<'_>>() {
        let s = sv.get(idx).bytes();
        for &(name, code) in LINE_JOINS {
            if s == name.as_bytes() {
                return Ok(code);
            }
        }
        return Err(cx.error("invalid line join"));
    }
    if let Some(iv) = v.as_vector::<i32>() {
        let code = iv.get(idx);
        if code == robigo_heap::NA_INTEGER || code < 0 {
            return Err(cx.error("invalid line join"));
        }
        let c = if code > 0 { (code - 1) as usize % LINE_JOINS.len() } else { 0 };
        return Ok(LINE_JOINS[c].1);
    }
    if let Some(rv) = v.as_vector::<f64>() {
        let r = rv.get(idx);
        if !r.is_finite() || r < 0.0 {
            return Err(cx.error("invalid line join"));
        }
        let code = r as i32;
        let c = if code > 0 { (code - 1) as usize % LINE_JOINS.len() } else { 0 };
        return Ok(LINE_JOINS[c].1);
    }
    Err(cx.error("invalid line join"))
}

pub(crate) fn ge_ljoin_get_impl(cx: &mut Cx, ljoin: c_int) -> RResult<Sexp> {
    for &(name, code) in LINE_JOINS {
        if code == ljoin {
            return cx.scope(|cx, s| {
                let res = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(name.as_bytes(), Encoding::Native)))?;
                Ok(res.bind(cx).sexp())
            });
        }
    }
    Err(cx.error("invalid line join"))
}

pub(crate) fn ge_lty_par_impl(cx: &mut Cx, value: Root<'_>, ind: c_int) -> RResult<c_int> {
    let v = value.bind(cx);
    let idx = ind as usize;
    if let Some(sv) = v.as_vector::<Char<'_>>() {
        let s = sv.get(idx).bytes();
        for &(name, pat) in LINE_TYPES {
            if s == name.as_bytes() {
                return Ok(pat);
            }
        }
        if s.len() < 2 || s.len() > 8 || s.len() % 2 == 1 {
            return Err(cx.error("invalid line type: must be length 2, 4, 6 or 8"));
        }
        let mut code = 0i32;
        for (i, &b) in s.iter().enumerate() {
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as i32,
                b'a'..=b'f' => (b - b'a' + 10) as i32,
                b'A'..=b'F' => (b - b'A' + 10) as i32,
                _ => return Err(cx.error("invalid hex digit in 'color' or 'lty'")),
            };
            if digit == 0 {
                return Err(cx.error("invalid line type: zeroes are not allowed"));
            }
            code |= digit << (i * 4);
        }
        return Ok(code);
    }
    if let Some(iv) = v.as_vector::<i32>() {
        let code = iv.get(idx);
        if code == robigo_heap::NA_INTEGER || code < 0 {
            return Err(cx.error("invalid line type"));
        }
        let c = if code > 0 { ((code - 1) as usize % 6) + 1 } else { 0 };
        return Ok(LINE_TYPES[c].1);
    }
    if let Some(rv) = v.as_vector::<f64>() {
        let r = rv.get(idx);
        if !r.is_finite() || r < 0.0 {
            return Err(cx.error("invalid line type"));
        }
        let code = r as i32;
        let c = if code > 0 { ((code - 1) as usize % 6) + 1 } else { 0 };
        return Ok(LINE_TYPES[c].1);
    }
    Err(cx.error("invalid line type"))
}

pub(crate) fn ge_lty_get_impl(cx: &mut Cx, lty: c_int) -> RResult<Sexp> {
    for &(name, pat) in LINE_TYPES {
        if pat == lty {
            return cx.scope(|cx, s| {
                let res = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(name.as_bytes(), Encoding::Native)))?;
                Ok(res.bind(cx).sexp())
            });
        }
    }
    let mut hex = String::new();
    let mut x = lty as u32;
    while x != 0 {
        let d = x & 0xf;
        hex.push(char::from_digit(d, 16).unwrap_or('1'));
        x >>= 4;
    }
    cx.scope(|cx, s| {
        let res = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(hex.as_bytes(), Encoding::Native)))?;
        Ok(res.bind(cx).sexp())
    })
}

pub(crate) fn ge_string_to_pch_impl(cx: &mut Cx, pch: Root<'_>) -> RResult<c_int> {
    let r = pch.bind(cx);
    let Some(c) = r.as_char() else {
        return Ok(robigo_heap::NA_INTEGER);
    };
    if c == cx.na_string() || c.bytes().is_empty() {
        return Ok(robigo_heap::NA_INTEGER);
    }
    let bytes = c.bytes();
    if bytes[0] < 128 {
        return Ok(bytes[0] as c_int);
    }
    if let Ok(st) = std::str::from_utf8(bytes)
        && let Some(ch) = st.chars().next()
    {
        return Ok(-(ch as c_int));
    }
    Err(cx.error("invalid multibyte char in pch=\"c\""))
}

pub(crate) fn compute_xspline_points(
    cx: &mut Cx,
    x: &[f64],
    y: &[f64],
    s: &[f64],
    open: bool,
    rep_ends: bool,
    dd: *mut GEDevDesc,
) -> RResult<(Vec<f64>, Vec<f64>)> {
    compute_xspline(cx, x, y, s, open, rep_ends, dd)
}

entry! {
    /// `GEregisterSystem(callback, systemRegisterIndex)`.
    // R: engine.c:GEregisterSystem
    [2] fn GEregisterSystem(callback: *mut c_void, system_register_index: *mut c_int) -> () => |cx, _s| {
        // SAFETY: `callback` is a valid C `GEcallback` function pointer.
        let cb: GEcallback = unsafe { std::mem::transmute(callback) };
        register_system_impl(cx, cb, system_register_index)
    }

    /// `GEunregisterSystem(registerIndex)`.
    // R: engine.c:GEunregisterSystem
    [1] fn GEunregisterSystem(register_index: c_int) -> () => |cx, _s| {
        unregister_system_impl(cx, register_index)
    }

    /// `GEinitDisplayList(dd)`.
    // R: engine.c:GEinitDisplayList
    [1] fn GEinitDisplayList(dd: *mut c_void) -> () => |cx, _s| {
        init_display_list_impl(cx, dd.cast())
    }

    /// `GErecordGraphicOperation(op, args, dd)`.
    // R: engine.c:GErecordGraphicOperation
    [3] fn GErecordGraphicOperation(op: Sexp, args: Sexp, dd: *mut c_void) -> () => |cx, _s| {
        record_graphic_op_impl(cx, op, args, dd.cast())
    }

    /// `GEcopyDisplayList(fromDevice)`: copy display list from `fromDevice` to current device.
    // R: engine.c:GEcopyDisplayList
    [1] fn GEcopyDisplayList(from_device: c_int) -> () => |cx, _s| {
        if from_device <= 0 || (from_device as usize) >= R_MAX_DEVICES {
            return Err(cx.error("invalid device number"));
        }
        let from_dd = graphics_state(cx).devices.borrow()[from_device as usize]
            .as_ref()
            .map_or(std::ptr::null_mut(), |s| s.dd);
        if from_dd.is_null() {
            return Err(cx.error("invalid device"));
        }
        let to_dd = current_device_impl(cx)?;
        let nil = cx.nil().sexp();
        for i in 0..MAX_GRAPHICS_SYSTEMS {
            // SAFETY: live GEDevDesc.
            let sd = unsafe { (*from_dd).gesd[i] };
            if !sd.is_null()
                // SAFETY: valid GESystemDesc.
                && let Some(cb) = unsafe { (*sd).callback }
            {
                let _ = call_sys_cb(cx, cb, GE_COPY_STATE, from_dd, nil)?;
            }
        }
        let dl_copy = cx.scope(|cx, s| {
            // SAFETY: live GEDevDesc.
            let dl = unsafe { (*from_dd).display_list };
            if dl.is_null() || dl == nil {
                Ok(nil)
            } else {
                // SAFETY: `dl` is a live SEXP rooted in `DeviceSlot`.
                let r = s.root(cx, unsafe { Ref::from_sexp(dl, cx) });
                let dup = s.capture(cx, |cx, o| cx.duplicate(r, o))?;
                Ok(dup.bind(cx).sexp())
            }
        })?;
        // Find the actual tail of `dl_copy` so subsequent recorded operations append at the end.
        let mut last_elt = dl_copy;
        while !last_elt.is_null() && last_elt != nil {
            // SAFETY: `last_elt` is a live pairlist node in `dl_copy`.
            let r = unsafe { Ref::from_sexp(last_elt, cx) };
            let Some(p) = as_cons(r) else { break };
            let next = p.cdr().sexp();
            if next == nil {
                break;
            }
            last_elt = next;
        }
        // SAFETY: live GEDevDesc.
        unsafe {
            (*to_dd).display_list = dl_copy;
            (*to_dd).dl_last_elt = last_elt;
        }
        sync_device_roots(cx, to_dd);
        play_display_list_impl(cx, to_dd)?;
        if crate::graphics::state::find_device_index(graphics_state(cx), to_dd) == 0 {
            return Ok(());
        }
        // SAFETY: live GEDevDesc; clear display list after replay if target has recording disabled.
        let clear = unsafe { (*to_dd).display_list_on == 0 };
        if clear {
            // SAFETY: live GEDevDesc.
            unsafe {
                (*to_dd).display_list = nil;
                (*to_dd).dl_last_elt = nil;
            }
            sync_device_roots(cx, to_dd);
        }
        Ok(())
    }

    /// `robigo_rtapi_ge_xspline(args)`: allocating `entry!` behind `api.c:GEXspline`.
    // R: engine.c:GEXspline
    [1] fn robigo_rtapi_ge_xspline(args_ptr: *const c_void) -> Sexp => |cx, s| {
        if args_ptr.is_null() {
            return Ok(cx.nil().sexp());
        }
        // SAFETY: stack struct constructed by `api.c:GEXspline`.
        let a = unsafe { &*args_ptr.cast::<XsplineArgs>() };
        if a.n <= 0 || a.x.is_null() || a.y.is_null() || a.s.is_null() {
            return Ok(cx.nil().sexp());
        }
        let n = a.n as usize;
        // SAFETY: caller guarantees `x`, `y`, `s` have `n` elements.
        let (xs, ys, ss) = unsafe {
            (
                std::slice::from_raw_parts(a.x, n),
                std::slice::from_raw_parts(a.y, n),
                std::slice::from_raw_parts(a.s, n),
            )
        };
        let (mut ox, mut oy) = compute_xspline(cx, xs, ys, ss, a.open != 0, a.rep_ends != 0, a.dd)?;
        if a.draw != 0 {
            if ox.len() >= 2 && !a.dd.is_null() {
                // SAFETY: live GEDevDesc.
                let dev = unsafe { (*a.dd).dev };
                if !dev.is_null() {
                    if a.open != 0 {
                        // SAFETY: live DevDesc.
                        if let Some(f) = unsafe { (*dev).polyline } {
                            // SAFETY: calling device polyline via `call_native6`.
                            let _ = unsafe {
                                cx.call_native6(
                                    f as *const c_void,
                                    [
                                        ox.len(),
                                        ox.as_mut_ptr() as usize,
                                        oy.as_mut_ptr() as usize,
                                        a.gc as usize,
                                        dev as usize,
                                        0,
                                    ],
                                    0,
                                    Ret6::Word,
                                )?
                            };
                        }
                    } else {
                        // SAFETY: live DevDesc.
                        if let Some(f) = unsafe { (*dev).polygon } {
                            // SAFETY: calling device polygon via `call_native6`.
                            let _ = unsafe {
                                cx.call_native6(
                                    f as *const c_void,
                                    [
                                        ox.len(),
                                        ox.as_mut_ptr() as usize,
                                        oy.as_mut_ptr() as usize,
                                        a.gc as usize,
                                        dev as usize,
                                        0,
                                    ],
                                    0,
                                    Ret6::Word,
                                )?
                            };
                        }
                    }
                }
            }
            return Ok(cx.nil().sexp());
        }
        let res = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let xv: Ref<'_> = cx.alloc_copy(&ox)?.finish().into();
                let yv: Ref<'_> = cx.alloc_copy(&oy)?.finish().into();
                let mut lst = cx.alloc_vector::<Ref<'_>>(2)?;
                lst.set(0, xv);
                lst.set(1, yv);
                let mut nms = cx.alloc_vector::<Char<'_>>(2)?;
                nms.set(0, cx.mk_char(b"x", Encoding::Native)?);
                nms.set(1, cx.mk_char(b"y", Encoding::Native)?);
                let attr = cx.cons_tagged(nms.finish().into(), cx.nil(), cx.sym(robigo_rtcore::RSym::Names))?;
                lst.set_attrib(attr);
                Ok(lst.finish().into())
            })
        })?;
        Ok(res.bind(cx).sexp())
    }

    /// `Rf_eval_with_gd(e, rho, dd)`: evaluate `e` in `rho` with graphics device `dd`.
    // R: engine.c:Rf_eval_with_gd
    [3] fn Rf_eval_with_gd(e: Sexp, rho: Sexp, _dd: *mut c_void) -> Sexp => |cx, s| {
        let res = s.capture(cx, |cx, o| robigo_rt::eval(cx, e, rho, o))?;
        Ok(res.bind(cx).sexp())
    }

    /// `do_getSnapshot(call, op, args, env)`.
    // R: engine.c:do_getSnapshot
    [4] fn do_getSnapshot(_call: Sexp, _op: Sexp, _args: Sexp, _env: Sexp) -> Sexp => |cx, s| {
        let dd = current_device_impl(cx)?;
        let snap = create_snapshot_impl(cx, s, dd)?;
        Ok(snap.bind(cx).sexp())
    }

    /// `do_playSnapshot(call, op, args, env)`.
    // R: engine.c:do_playSnapshot
    [4] fn do_playSnapshot(_call: Sexp, _op: Sexp, args: Sexp, _env: Sexp) -> Sexp => |cx, s| {
        let snap = as_cons(args.bind(cx)).map(|p| s.root(cx, p.car()));
        let Some(snap) = snap else {
            return Err(cx.error("invalid snapshot"));
        };
        let dd = current_device_impl(cx)?;
        play_snapshot_impl(cx, snap, dd)?;
        Ok(cx.nil().sexp())
    }

    /// `GE_LENDpar(value, ind)`.
    // R: engine.c:GE_LENDpar
    [2] fn GE_LENDpar(value: Sexp, ind: c_int) -> c_int => |cx, _s| {
        ge_lend_par_impl(cx, value, ind)
    }

    /// `GE_LENDget(lend)`.
    // R: engine.c:GE_LENDget
    [1] fn GE_LENDget(lend: c_int) -> Sexp => |cx, _s| {
        ge_lend_get_impl(cx, lend)
    }

    /// `GE_LJOINpar(value, ind)`.
    // R: engine.c:GE_LJOINpar
    [2] fn GE_LJOINpar(value: Sexp, ind: c_int) -> c_int => |cx, _s| {
        ge_ljoin_par_impl(cx, value, ind)
    }

    /// `GE_LJOINget(ljoin)`.
    // R: engine.c:GE_LJOINget
    [1] fn GE_LJOINget(ljoin: c_int) -> Sexp => |cx, _s| {
        ge_ljoin_get_impl(cx, ljoin)
    }

    /// `GE_LTYpar(value, ind)`.
    // R: engine.c:GE_LTYpar
    [2] fn GE_LTYpar(value: Sexp, ind: c_int) -> c_int => |cx, _s| {
        ge_lty_par_impl(cx, value, ind)
    }

    /// `GE_LTYget(lty)`.
    // R: engine.c:GE_LTYget
    [1] fn GE_LTYget(lty: c_int) -> Sexp => |cx, _s| {
        ge_lty_get_impl(cx, lty)
    }

    /// `GEstring_to_pch(pch)`: convert a `CHARSXP` to an integer `pch` code.
    // R: engine.c:GEstring_to_pch
    [1] fn GEstring_to_pch(pch: Sexp) -> c_int => |cx, _s| {
        ge_string_to_pch_impl(cx, pch)
    }
}
