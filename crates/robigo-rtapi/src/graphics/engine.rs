use super::abi::{
    GE_BEVEL_JOIN, GE_BUTT_CAP, GE_COPY_STATE, GE_FINALISE_STATE, GE_INCHES, GE_INIT_STATE, GE_MITRE_JOIN, GE_NDC,
    GE_RESTORE_SNAPSHOT_STATE, GE_RESTORE_STATE, GE_ROUND_CAP, GE_ROUND_JOIN, GE_SAVE_SNAPSHOT_STATE, GE_SAVE_STATE,
    GE_SQUARE_CAP, GEDevDesc, GESystemDesc, GEcallback, LTY_BLANK, LTY_DASHED, LTY_DOTDASH, LTY_DOTTED, LTY_LONGDASH,
    LTY_SOLID, LTY_TWODASH, MAX_GRAPHICS_SYSTEMS, R_GE_VERSION, R_MAX_DEVICES, RGeGcontext, r_transparent,
};
use super::devices::current_device_impl;
use super::state::{graphics_state, sync_device_roots};
use crate::entry;
use crate::memory::{R_alloc, vmaxget, vmaxset};
use crate::sysutils::Rf_reEnc;
use robigo_rtcore::{Char, Cons, Cx, Encoding, Native6, RResult, Ref, Root, Sexp, View};
use std::ffi::{CStr, CString, c_char, c_double, c_int, c_uint, c_void};

fn as_cons(r: Ref<'_>) -> Option<Cons<'_>> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => Some(c),
        _ => None,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn robigo_rtapi_baseRegisterIndex() -> *mut c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| graphics_state(cx).base_register_index.as_ptr()) }
}

fn call_sys_cb(cx: &mut Cx, cb: GEcallback, event: c_int, dd: *mut GEDevDesc, data: Sexp) -> RResult<Sexp> {
    // SAFETY: C graphics system callback.
    let res = unsafe { cx.call_c(cb, [event as usize, dd as usize, data.as_ptr() as usize], 1 << 2)? };
    match res {
        // SAFETY: `w` is a live SEXP returned by the callback.
        Native6::Word(w) => Ok(unsafe { Sexp::from_ptr(w as *mut u8) }),
        _ => unreachable!(),
    }
}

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
        // SAFETY: live GEDevDesc.
        let dl_head = unsafe { (*dd).display_list };
        let dl_arg = if dl_head.is_null() { nil } else { dl_head };
        for i in 0..MAX_GRAPHICS_SYSTEMS {
            // SAFETY: live GEDevDesc.
            let sd = unsafe { (*dd).gesd[i] };
            if !sd.is_null()
                // SAFETY: valid GESystemDesc.
                && let Some(cb) = unsafe { (*sd).callback }
            {
                let _ = call_sys_cb(cx, cb, GE_RESTORE_STATE, dd, dl_arg)?;
            }
        }
        // SAFETY: live GEDevDesc (re-read in case a callback updated it).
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

// R: engine.c:R_GE_getVersion
#[unsafe(no_mangle)]
pub extern "C" fn R_GE_getVersion() -> c_int {
    R_GE_VERSION
}

// R: engine.c:R_GE_checkVersionOrDie
#[unsafe(no_mangle)]
pub extern "C" fn R_GE_checkVersionOrDie(version: c_int) {
    if version != R_GE_VERSION {
        let msg = CString::new(format!(
            "Graphics API version mismatch (device version {version}, engine version {R_GE_VERSION})"
        ))
        .unwrap();
        // SAFETY: diverges via R error.
        unsafe { crate::errors::robigo_rtapi_error(msg.as_ptr()) };
        unreachable!();
    }
}

// R: engine.c:fromDeviceX
#[allow(non_snake_case)]
pub unsafe extern "C" fn fromDeviceX(value: c_double, to: c_int, dd: *mut GEDevDesc) -> c_double {
    if dd.is_null() {
        return value;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return value;
        }
        match to {
            super::abi::GE_DEVICE => value,
            super::abi::GE_NDC => (value - (*dev).left) / ((*dev).right - (*dev).left),
            super::abi::GE_INCHES => {
                (value - (*dev).left) / ((*dev).right - (*dev).left)
                    * ((*dev).right - (*dev).left).abs()
                    * (*dev).ipr[0]
            }
            super::abi::GE_CM => {
                (value - (*dev).left) / ((*dev).right - (*dev).left)
                    * ((*dev).right - (*dev).left).abs()
                    * (*dev).ipr[0]
                    * 2.54
            }
            _ => value,
        }
    }
}

// R: engine.c:toDeviceX
#[allow(non_snake_case)]
pub unsafe extern "C" fn toDeviceX(value: c_double, from: c_int, dd: *mut GEDevDesc) -> c_double {
    if dd.is_null() {
        return value;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return value;
        }
        let mut result = value;
        if from == super::abi::GE_CM {
            result /= 2.54;
        }
        if from == super::abi::GE_CM || from == super::abi::GE_INCHES {
            result = (result / (*dev).ipr[0]) / ((*dev).right - (*dev).left).abs();
        }
        if from == super::abi::GE_CM || from == super::abi::GE_INCHES || from == super::abi::GE_NDC {
            result = (*dev).left + result * ((*dev).right - (*dev).left);
        }
        result
    }
}

// R: engine.c:fromDeviceY
#[allow(non_snake_case)]
pub unsafe extern "C" fn fromDeviceY(value: c_double, to: c_int, dd: *mut GEDevDesc) -> c_double {
    if dd.is_null() {
        return value;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return value;
        }
        match to {
            super::abi::GE_DEVICE => value,
            super::abi::GE_NDC => (value - (*dev).bottom) / ((*dev).top - (*dev).bottom),
            super::abi::GE_INCHES => {
                (value - (*dev).bottom) / ((*dev).top - (*dev).bottom)
                    * ((*dev).top - (*dev).bottom).abs()
                    * (*dev).ipr[1]
            }
            super::abi::GE_CM => {
                (value - (*dev).bottom) / ((*dev).top - (*dev).bottom)
                    * ((*dev).top - (*dev).bottom).abs()
                    * (*dev).ipr[1]
                    * 2.54
            }
            _ => value,
        }
    }
}

// R: engine.c:toDeviceY
#[allow(non_snake_case)]
pub unsafe extern "C" fn toDeviceY(value: c_double, from: c_int, dd: *mut GEDevDesc) -> c_double {
    if dd.is_null() {
        return value;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return value;
        }
        let mut result = value;
        if from == super::abi::GE_CM {
            result /= 2.54;
        }
        if from == super::abi::GE_CM || from == super::abi::GE_INCHES {
            result = (result / (*dev).ipr[1]) / ((*dev).top - (*dev).bottom).abs();
        }
        if from == super::abi::GE_CM || from == super::abi::GE_INCHES || from == super::abi::GE_NDC {
            result = (*dev).bottom + result * ((*dev).top - (*dev).bottom);
        }
        result
    }
}

// R: engine.c:fromDeviceWidth
#[allow(non_snake_case)]
pub unsafe extern "C" fn fromDeviceWidth(value: c_double, to: c_int, dd: *mut GEDevDesc) -> c_double {
    if dd.is_null() {
        return value;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return value;
        }
        match to {
            super::abi::GE_DEVICE => value,
            super::abi::GE_NDC => value / ((*dev).right - (*dev).left),
            super::abi::GE_INCHES => value * (*dev).ipr[0],
            super::abi::GE_CM => value * (*dev).ipr[0] * 2.54,
            _ => value,
        }
    }
}

// R: engine.c:toDeviceWidth
#[allow(non_snake_case)]
pub unsafe extern "C" fn toDeviceWidth(value: c_double, from: c_int, dd: *mut GEDevDesc) -> c_double {
    if dd.is_null() {
        return value;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return value;
        }
        let mut result = value;
        if from == super::abi::GE_CM {
            result /= 2.54;
        }
        if from == super::abi::GE_CM || from == super::abi::GE_INCHES {
            result = (result / (*dev).ipr[0]) / ((*dev).right - (*dev).left).abs();
        }
        if from == super::abi::GE_CM || from == super::abi::GE_INCHES || from == super::abi::GE_NDC {
            result *= (*dev).right - (*dev).left;
        }
        result
    }
}

// R: engine.c:fromDeviceHeight
#[allow(non_snake_case)]
pub unsafe extern "C" fn fromDeviceHeight(value: c_double, to: c_int, dd: *mut GEDevDesc) -> c_double {
    if dd.is_null() {
        return value;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return value;
        }
        match to {
            super::abi::GE_DEVICE => value,
            super::abi::GE_NDC => value / ((*dev).top - (*dev).bottom),
            super::abi::GE_INCHES => value * (*dev).ipr[1],
            super::abi::GE_CM => value * (*dev).ipr[1] * 2.54,
            _ => value,
        }
    }
}

// R: engine.c:toDeviceHeight
#[allow(non_snake_case)]
pub unsafe extern "C" fn toDeviceHeight(value: c_double, from: c_int, dd: *mut GEDevDesc) -> c_double {
    if dd.is_null() {
        return value;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return value;
        }
        let mut result = value;
        if from == super::abi::GE_CM {
            result /= 2.54;
        }
        if from == super::abi::GE_CM || from == super::abi::GE_INCHES {
            result = (result / (*dev).ipr[1]) / ((*dev).top - (*dev).bottom).abs();
        }
        if from == super::abi::GE_CM || from == super::abi::GE_INCHES || from == super::abi::GE_NDC {
            result *= (*dev).top - (*dev).bottom;
        }
        result
    }
}

// R: engine.c:GEdeviceDirty
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEdeviceDirty(dd: *mut GEDevDesc) -> c_int {
    if dd.is_null() {
        return 0;
    }
    // SAFETY: live GEDevDesc.
    unsafe { (*dd).dirty }
}

// R: engine.c:GEdirtyDevice
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEdirtyDevice(dd: *mut GEDevDesc) {
    if !dd.is_null() {
        // SAFETY: live GEDevDesc.
        unsafe { (*dd).dirty = 1 };
    }
}

// R: engine.c:GErecording
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GErecording(_call: Sexp, dd: *mut GEDevDesc) -> c_int {
    if dd.is_null() {
        return 0;
    }
    // SAFETY: live GEDevDesc.
    unsafe { ((*dd).record_graphics != 0 && (*dd).display_list_on != 0) as c_int }
}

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

const CE_NATIVE: c_int = 0;
const CE_UTF8: c_int = 1;
const CE_LATIN1: c_int = 2;
const CE_SYMBOL: c_int = 5;
const R_GE_DEVICE_CLIP: c_int = 14;

// R: fmin2.c:fmin2
#[inline]
fn fmin2(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        x + y
    } else if x < y {
        x
    } else {
        y
    }
}

// R: fmax2.c:fmax2
#[inline]
fn fmax2(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        x + y
    } else if x < y {
        y
    } else {
        x
    }
}

// R: engine.c:getClipRect
unsafe fn get_clip_rect(dd: *mut GEDevDesc) -> (f64, f64, f64, f64) {
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        let (cl, cr, cb, ct) = ((*dev).clip_left, (*dev).clip_right, (*dev).clip_bottom, (*dev).clip_top);
        let (x1, x2) = if cl < cr { (cl, cr) } else { (cr, cl) };
        let (y1, y2) = if cb < ct { (cb, ct) } else { (ct, cb) };
        (x1, y1, x2, y2)
    }
}

// R: engine.c:getClipRectToDevice
unsafe fn get_clip_rect_to_device(dd: *mut GEDevDesc) -> (f64, f64, f64, f64) {
    const FACTOR: f64 = 4.0;
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        let (left, right, bottom, top) = ((*dev).left, (*dev).right, (*dev).bottom, (*dev).top);
        let (x1, x2) = if left < right { (left, right) } else { (right, left) };
        let (y1, y2) = if bottom < top { (bottom, top) } else { (top, bottom) };
        let dx = FACTOR * (x2 - x1);
        let dy = FACTOR * (y2 - y1);
        let d = if dx > dy { dx } else { dy };
        (x1 - d, y1 - d, x2 + d, y2 + d)
    }
}

// R: engine.c:clipRectCode
unsafe fn clip_rect_code(x0: f64, y0: f64, x1: f64, y1: f64, to_device: bool, dd: *mut GEDevDesc) -> c_int {
    // SAFETY: live GEDevDesc.
    let (xmin, ymin, xmax, ymax) = unsafe { if to_device { get_clip_rect_to_device(dd) } else { get_clip_rect(dd) } };
    if (x0 < xmin && x1 < xmin) || (x0 > xmax && x1 > xmax) || (y0 < ymin && y1 < ymin) || (y0 > ymax && y1 > ymax) {
        0
    } else if (x0 > xmin && x0 < xmax)
        && (x1 > xmin && x1 < xmax)
        && (y0 > ymin && y0 < ymax)
        && (y1 > ymin && y1 < ymax)
    {
        1
    } else {
        2
    }
}

// R: engine.c:clipTextCode
#[allow(clippy::too_many_arguments)]
unsafe fn clip_text_code(
    x: f64,
    y: f64,
    str_ptr: *const c_char,
    enc: c_int,
    mut width: f64,
    mut height: f64,
    rot: f64,
    hadj: f64,
    gc: *const RGeGcontext,
    to_device: bool,
    dd: *mut GEDevDesc,
) -> c_int {
    let angle = rot.to_radians();
    let theta1 = std::f64::consts::FRAC_PI_2 - angle;
    // SAFETY: live GEDevDesc, valid string and gc.
    unsafe {
        if !width.is_finite() {
            width = GEStrWidth(str_ptr, enc, gc, dd);
        }
        if !height.is_finite() {
            height = GEStrHeight(str_ptr, enc, gc, dd);
        }
        let width_inches = fromDeviceWidth(width, GE_INCHES, dd);
        let height_inches = fromDeviceHeight(height, GE_INCHES, dd);
        let x_inches = fromDeviceX(x, GE_INCHES, dd);
        let y_inches = fromDeviceY(y, GE_INCHES, dd);

        let length = width_inches.hypot(height_inches);
        let theta2 = angle + height_inches.atan2(width_inches);

        let bx = x_inches - hadj * width_inches * angle.cos();
        let by = y_inches - hadj * width_inches * angle.sin();
        let x0 = bx + height_inches * theta1.cos();
        let x1 = bx;
        let x2 = bx + length * theta2.cos();
        let x3 = bx + width_inches * angle.cos();
        let y0 = by + height_inches * theta1.sin();
        let y1 = by;
        let y2 = by + length * theta2.sin();
        let y3 = by + width_inches * angle.sin();
        let left = fmin2(fmin2(x0, x1), fmin2(x2, x3));
        let right = fmax2(fmax2(x0, x1), fmax2(x2, x3));
        let bottom = fmin2(fmin2(y0, y1), fmin2(y2, y3));
        let top = fmax2(fmax2(y0, y1), fmax2(y2, y3));
        clip_rect_code(
            toDeviceX(left, GE_INCHES, dd),
            toDeviceY(bottom, GE_INCHES, dd),
            toDeviceX(right, GE_INCHES, dd),
            toDeviceY(top, GE_INCHES, dd),
            to_device,
            dd,
        )
    }
}

// R: engine.c:clipText
#[allow(clippy::too_many_arguments)]
unsafe fn clip_text(
    x: f64,
    y: f64,
    str_ptr: *const c_char,
    enc: c_int,
    width: f64,
    height: f64,
    rot: f64,
    hadj: f64,
    gc: *const RGeGcontext,
    to_device: bool,
    dd: *mut GEDevDesc,
) {
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        let text_fn =
            if (*dev).has_text_utf8 == 1 && enc == CE_UTF8 { (*dev).text_utf8.or((*dev).text) } else { (*dev).text };
        let Some(f) = text_fn else {
            return;
        };
        if (*dev).device_version >= R_GE_DEVICE_CLIP && (*dev).device_clip != 0 {
            f(x, y, str_ptr, rot, hadj, gc, dev);
        } else {
            let result = clip_text_code(x, y, str_ptr, enc, width, height, rot, hadj, gc, to_device, dd);
            match result {
                0 => {}
                1 => f(x, y, str_ptr, rot, hadj, gc, dev),
                2 if to_device => f(x, y, str_ptr, rot, hadj, gc, dev),
                _ => {}
            }
        }
    }
}

// R: engine.c:GESetClip
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GESetClip(
    mut x1: c_double,
    mut y1: c_double,
    mut x2: c_double,
    mut y2: c_double,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return;
        }
        let (dx1, dx2, dy1, dy2) = ((*dev).left, (*dev).right, (*dev).bottom, (*dev).top);
        // Clip to device region, preserving device coordinate orientation.
        if dx1 <= dx2 {
            x1 = fmax2(x1, dx1);
            x2 = fmin2(x2, dx2);
        } else {
            x1 = fmin2(x1, dx1);
            x2 = fmax2(x2, dx2);
        }
        if dy1 <= dy2 {
            y1 = fmax2(y1, dy1);
            y2 = fmin2(y2, dy2);
        } else {
            y1 = fmin2(y1, dy1);
            y2 = fmax2(y2, dy2);
        }
        if let Some(f) = (*dev).clip {
            f(x1, x2, y1, y2, dev);
        }
        (*dev).clip_left = fmin2(x1, x2);
        (*dev).clip_right = fmax2(x1, x2);
        (*dev).clip_top = fmax2(y1, y2);
        (*dev).clip_bottom = fmin2(y1, y2);
    }
}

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
            if !gc.is_null() && (*gc).lty == LTY_BLANK {
                let mut gc2 = *gc;
                gc2.col = super::abi::R_TRANWHITE as c_int;
                f(n, x, y, &gc2, dev);
            } else {
                f(n, x, y, gc, dev);
            }
        }
    }
}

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

// R: engine.c:GECap
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GECap(dd: *mut GEDevDesc) -> robigo_rtcore::CSexp {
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
    unsafe { robigo_rtcore::enter_leaf(|cx| cx.nil().sexp().to_c()) }
}

/// Copy `line` + trailing NUL into an `R_alloc`'d buffer (no Rust `Drop` types live across C callbacks).
#[inline]
unsafe fn copy_line_nul(line: &[u8], sbuf: *mut u8) -> *const c_char {
    // SAFETY: caller allocated at least `line.len() + 1` bytes at `sbuf` via `R_alloc`.
    unsafe {
        if !line.is_empty() {
            std::ptr::copy_nonoverlapping(line.as_ptr(), sbuf, line.len());
        }
        *sbuf.add(line.len()) = 0;
        sbuf.cast()
    }
}

// R: engine.c:GEStrWidth
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEStrWidth(
    str_ptr: *const c_char,
    enc: c_int,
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
        if s.is_empty() {
            return 0.0;
        }
        let vmax = vmaxget();
        let mut enc2 = if !gc.is_null() && (*gc).fontface == 5 { CE_SYMBOL } else { enc };
        if enc2 != CE_SYMBOL {
            enc2 = if (*dev).has_text_utf8 == 1 { CE_UTF8 } else { CE_NATIVE };
        } else if (*dev).want_symbol_utf8 == 1 {
            enc2 = CE_UTF8;
        }
        let use_utf8 = (*dev).has_text_utf8 == 1 && enc2 == CE_UTF8;
        // Fast single-line path: pass `str_ptr` straight to `Rf_reEnc` without copying.
        if !s.contains(&b'\n') {
            let ptr = Rf_reEnc(str_ptr, enc, enc2, 2);
            let w = if use_utf8 && let Some(f) = (*dev).str_width_utf8 {
                f(ptr, gc, dev)
            } else if let Some(f) = (*dev).str_width {
                f(ptr, gc, dev)
            } else {
                let len = CStr::from_ptr(ptr).to_bytes().len();
                (len as f64) * (*dev).cra[0] * if !gc.is_null() { (*gc).cex } else { 1.0 }
            };
            vmaxset(vmax);
            return w;
        }
        let sbuf = R_alloc(s.len() + 1, 1).cast::<u8>();
        let mut max_w = 0.0f64;
        let mut start = 0usize;
        loop {
            let mut end = start;
            while end < s.len() && s[end] != b'\n' {
                end += 1;
            }
            let raw_ptr = copy_line_nul(&s[start..end], sbuf);
            let ptr = Rf_reEnc(raw_ptr, enc, enc2, 2);
            let w = if use_utf8 && let Some(f) = (*dev).str_width_utf8 {
                f(ptr, gc, dev)
            } else if let Some(f) = (*dev).str_width {
                f(ptr, gc, dev)
            } else {
                let len = CStr::from_ptr(ptr).to_bytes().len();
                (len as f64) * (*dev).cra[0] * if !gc.is_null() { (*gc).cex } else { 1.0 }
            };
            if w > max_w {
                max_w = w;
            }
            if end >= s.len() {
                break;
            }
            start = end + 1;
        }
        vmaxset(vmax);
        max_w
    }
}

// R: engine.c:GEStrHeight
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEStrHeight(
    str_ptr: *const c_char,
    _enc: c_int,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) -> c_double {
    if dd.is_null() || str_ptr.is_null() || gc.is_null() {
        return 0.0;
    }
    // SAFETY: live GEDevDesc / DevDesc, valid `gc`, and NUL-terminated string.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return 0.0;
        }
        let s = CStr::from_ptr(str_ptr).to_bytes();
        // Count the lines of text minus one (number of '\n').
        let n = s.iter().filter(|&&b| b == b'\n').count();
        // `cra` is based on the font pointsize at device creation; adjust by `gc->ps / dev->startps`.
        let mut h = (n as f64) * (*gc).lineheight * (*gc).cex * (*dev).cra[1] * (*gc).ps / (*dev).startps;
        // Add in the ascent of 'M', if font metric info is available.
        let mut asc = 0.0f64;
        let mut dsc = 0.0f64;
        let mut wid = 0.0f64;
        if let Some(mi) = (*dev).metric_info {
            mi(b'M' as c_int, gc, &mut asc, &mut dsc, &mut wid, dev);
        }
        if asc == 0.0 && dsc == 0.0 && wid == 0.0 {
            asc = (*gc).lineheight * (*gc).cex * (*dev).cra[1] * (*gc).ps / (*dev).startps;
        }
        h += asc;
        h
    }
}

// R: engine.c:GEStrMetric
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEStrMetric(
    str_ptr: *const c_char,
    enc: c_int,
    gc: *const RGeGcontext,
    ascent: *mut c_double,
    descent: *mut c_double,
    width: *mut c_double,
    dd: *mut GEDevDesc,
) {
    // SAFETY: caller's output pointers and live GEDevDesc/DevDesc.
    unsafe {
        if !ascent.is_null() {
            *ascent = 0.0;
        }
        if !descent.is_null() {
            *descent = 0.0;
        }
        if !width.is_null() {
            *width = 0.0;
        }
        if dd.is_null() || str_ptr.is_null() || gc.is_null() {
            return;
        }
        let dev = (*dd).dev;
        if dev.is_null() {
            return;
        }
        let s = CStr::from_ptr(str_ptr).to_bytes();
        let lineheight = (*gc).lineheight * (*gc).cex * (*dev).cra[1] * (*gc).ps / (*dev).startps;
        let mut asc = 0.0f64;
        let mut dsc = 0.0f64;
        let mut wid = 0.0f64;
        if let Some(mi) = (*dev).metric_info {
            mi(b'M' as c_int, gc, &mut asc, &mut dsc, &mut wid, dev);
        }
        let no_metric_info = asc == 0.0 && dsc == 0.0 && wid == 0.0;

        let first_end = s.iter().position(|&b| b == b'\n').unwrap_or(s.len());
        let first_line = &s[..first_end];
        let mut out_asc = 0.0f64;
        if no_metric_info {
            let vmax = vmaxget();
            let sbuf = R_alloc(first_line.len() + 1, 1).cast::<u8>();
            let ptr = copy_line_nul(first_line, sbuf);
            out_asc = GEStrHeight(ptr, enc, gc, dd);
            vmaxset(vmax);
        } else if let Some(mi) = (*dev).metric_info {
            if let Ok(text) = std::str::from_utf8(first_line) {
                for ch in text.chars() {
                    let code = if ch.is_ascii() { ch as c_int } else { -(ch as c_int) };
                    mi(code, gc, &mut asc, &mut dsc, &mut wid, dev);
                    if asc > out_asc {
                        out_asc = asc;
                    }
                }
            } else {
                for &b in first_line {
                    mi(b as c_int, gc, &mut asc, &mut dsc, &mut wid, dev);
                    if asc > out_asc {
                        out_asc = asc;
                    }
                }
            }
        }

        let n_newlines = s.iter().filter(|&&b| b == b'\n').count();
        let h = (n_newlines as f64) * lineheight;
        let last_start = s.iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
        let last_line = &s[last_start..];
        let mut out_dsc = 0.0f64;
        if !no_metric_info && let Some(mi) = (*dev).metric_info {
            if let Ok(text) = std::str::from_utf8(last_line) {
                for ch in text.chars() {
                    let code = if ch.is_ascii() { ch as c_int } else { -(ch as c_int) };
                    mi(code, gc, &mut asc, &mut dsc, &mut wid, dev);
                    if dsc > out_dsc {
                        out_dsc = dsc;
                    }
                }
            } else {
                for &b in last_line {
                    mi(b as c_int, gc, &mut asc, &mut dsc, &mut wid, dev);
                    if dsc > out_dsc {
                        out_dsc = dsc;
                    }
                }
            }
        }

        if !ascent.is_null() {
            *ascent = out_asc + h;
        }
        if !descent.is_null() {
            *descent = out_dsc;
        }
        if !width.is_null() {
            *width = GEStrWidth(str_ptr, enc, gc, dd);
        }
    }
}

// R: engine.c:GEGlyph
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn GEGlyph(
    n: c_int,
    glyphs: *mut c_int,
    x: *mut c_double,
    y: *mut c_double,
    font: robigo_rtcore::CSexp,
    size: c_double,
    colour: c_int,
    rot: c_double,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc.
    unsafe {
        let dev = (*dd).dev;
        if !dev.is_null()
            && (*dev).device_version >= super::abi::R_GE_GLYPHS
            && let Some(f) = (*dev).glyph
        {
            f(n, glyphs, x, y, font, size, colour, rot, dev);
        }
    }
}

// R: engine.c:GEStroke
pub(crate) fn ge_stroke(cx: &mut Cx, path: Sexp, gc: &RGeGcontext, dd: *mut GEDevDesc) -> RResult<()> {
    if dd.is_null() {
        return Ok(());
    }
    // SAFETY: live GEDevDesc / DevDesc.
    let (dev, f, appending) = unsafe {
        let dev = (*dd).dev;
        if dev.is_null() || (*dev).device_version < super::abi::R_GE_GROUP {
            return Ok(());
        }
        (dev, (*dev).stroke, (*dd).appending)
    };
    if appending != 0 {
        cx.warning("Stroke ignored (device is appending path)")?;
    } else if let Some(f) = f {
        // SAFETY: live GEDevDesc.
        unsafe { (*dd).appending = 1 };
        // SAFETY: live GEDevDesc / DevDesc; `path` is a live Sexp pinned by `objects = 1`.
        let res =
            unsafe { cx.call_c(f, [path.as_ptr() as usize, (gc as *const RGeGcontext) as usize, dev as usize], 1) };
        // SAFETY: live GEDevDesc.
        unsafe { (*dd).appending = 0 };
        res?;
    }
    Ok(())
}

// R: engine.c:GEFill
pub(crate) fn ge_fill(cx: &mut Cx, path: Sexp, rule: c_int, gc: &RGeGcontext, dd: *mut GEDevDesc) -> RResult<()> {
    if dd.is_null() {
        return Ok(());
    }
    // SAFETY: live GEDevDesc / DevDesc.
    let (dev, f, appending) = unsafe {
        let dev = (*dd).dev;
        if dev.is_null() || (*dev).device_version < super::abi::R_GE_GROUP {
            return Ok(());
        }
        (dev, (*dev).fill, (*dd).appending)
    };
    if appending != 0 {
        cx.warning("Fill ignored (device is appending path)")?;
    } else if let Some(f) = f {
        // SAFETY: live GEDevDesc.
        unsafe { (*dd).appending = 1 };
        // SAFETY: live GEDevDesc / DevDesc; `path` is a live Sexp pinned by `objects = 1`.
        let res = unsafe {
            cx.call_c(f, [path.as_ptr() as usize, rule as usize, (gc as *const RGeGcontext) as usize, dev as usize], 1)
        };
        // SAFETY: live GEDevDesc.
        unsafe { (*dd).appending = 0 };
        res?;
    }
    Ok(())
}

// R: engine.c:GEFillStroke
pub(crate) fn ge_fill_stroke(
    cx: &mut Cx,
    path: Sexp,
    rule: c_int,
    gc: &RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    if dd.is_null() {
        return Ok(());
    }
    // SAFETY: live GEDevDesc / DevDesc.
    let (dev, f, appending) = unsafe {
        let dev = (*dd).dev;
        if dev.is_null() || (*dev).device_version < super::abi::R_GE_GROUP {
            return Ok(());
        }
        (dev, (*dev).fill_stroke, (*dd).appending)
    };
    if appending != 0 {
        cx.warning("FillStroke ignored (device is appending path)")?;
    } else if let Some(f) = f {
        // SAFETY: live GEDevDesc.
        unsafe { (*dd).appending = 1 };
        // SAFETY: live GEDevDesc / DevDesc; `path` is a live Sexp pinned by `objects = 1`.
        let res = unsafe {
            cx.call_c(f, [path.as_ptr() as usize, rule as usize, (gc as *const RGeGcontext) as usize, dev as usize], 1)
        };
        // SAFETY: live GEDevDesc.
        unsafe { (*dd).appending = 0 };
        res?;
    }
    Ok(())
}

// R: engine.c:GEText
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn GEText(
    x: c_double,
    y: c_double,
    str_ptr: *const c_char,
    mut enc: c_int,
    mut xc: c_double,
    mut yc: c_double,
    rot: c_double,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) {
    if dd.is_null() || str_ptr.is_null() || gc.is_null() || !x.is_finite() || !y.is_finite() {
        return;
    }
    // SAFETY: live GEDevDesc / DevDesc, valid `gc`, and NUL-terminated string; no Drop types live across C callbacks.
    unsafe {
        let dev = (*dd).dev;
        if dev.is_null() {
            return;
        }
        let s = CStr::from_ptr(str_ptr).to_bytes();
        if s.is_empty() {
            return;
        }

        let vmax = vmaxget();
        let mut enc2 = if (*gc).fontface == 5 { CE_SYMBOL } else { enc };
        if enc2 != CE_SYMBOL {
            enc2 = if (*dev).has_text_utf8 == 1 { CE_UTF8 } else { CE_NATIVE };
        } else if (*dev).want_symbol_utf8 == 1 {
            enc2 = CE_UTF8;
        } else if (*dev).want_symbol_utf8 == robigo_heap::NA_LOGICAL {
            enc = CE_LATIN1;
            enc2 = CE_UTF8;
        }

        // Work in GE_INCHES, matching GNU R engine.c:GEText.
        let x_in = fromDeviceX(x, GE_INCHES, dd);
        let y_in = fromDeviceY(y, GE_INCHES, dd);

        let n = s.iter().filter(|&&b| b == b'\n').count() + 1;
        let sbuf = if n > 1 { R_alloc(s.len() + 1, 1).cast::<u8>() } else { std::ptr::null_mut() };
        let rad = rot.to_radians();
        let cos_rot = rad.cos();
        let sin_rot = rad.sin();
        let mut no_metric_info: c_int = -1;
        let mut i = 0usize;
        let mut start = 0usize;

        loop {
            let mut end = start;
            while end < s.len() && s[end] != b'\n' {
                end += 1;
            }
            let mut w = f64::NAN;
            let mut h = f64::NAN;
            let raw_ptr = if n == 1 { str_ptr } else { copy_line_nul(&s[start..end], sbuf) };
            let line_ptr = Rf_reEnc(raw_ptr, enc, enc2, 2);
            let line_bytes = CStr::from_ptr(line_ptr).to_bytes();

            let (xoff, yoff) = if n > 1 {
                // First determine location of THIS line.
                if !xc.is_finite() {
                    xc = 0.5;
                }
                if !yc.is_finite() {
                    yc = 0.5;
                }
                let line_yoff = (1.0 - yc) * ((n - 1) as f64) - (i as f64);
                let line_yoff = fromDeviceHeight(
                    line_yoff * (*gc).lineheight * (*gc).cex * (*dev).cra[1] * (*gc).ps / (*dev).startps,
                    GE_INCHES,
                    dd,
                );
                (x_in - line_yoff * sin_rot, y_in + line_yoff * cos_rot)
            } else {
                (x_in, y_in)
            };

            // Now determine bottom-left for THIS line.
            let (xleft, ybottom, hadj) = if xc != 0.0 || yc != 0.0 {
                w = GEStrWidth(line_ptr, enc2, gc, dd);
                let width = fromDeviceWidth(w, GE_INCHES, dd);
                if !xc.is_finite() {
                    xc = 0.5;
                }
                let height = if !yc.is_finite() {
                    // "Exact" vertical centering: if font metric info is available AND
                    // there is only one line, use metricInfo & yc = 0.5;
                    // otherwise use GEStrHeight and dev->yCharOffset.
                    let (mut mh, mut md, mut mw) = (0.0f64, 0.0f64, 0.0f64);
                    if no_metric_info < 0 {
                        if let Some(mi) = (*dev).metric_info {
                            mi(b'M' as c_int, gc, &mut mh, &mut md, &mut mw, dev);
                        }
                        no_metric_info = i32::from(mh == 0.0 && md == 0.0 && mw == 0.0);
                    }
                    if n > 1 || no_metric_info != 0 {
                        let sh = GEStrHeight(line_ptr, enc2, gc, dd);
                        yc = (*dev).y_char_offset;
                        fromDeviceHeight(sh, GE_INCHES, dd)
                    } else {
                        let mut max_height = 0.0f64;
                        let mut max_depth = 0.0f64;
                        let mut char_num = 0usize;
                        let mi = (*dev).metric_info;
                        let mut update = |code: c_int| {
                            let (mut ch, mut cd, mut cw) = (0.0f64, 0.0f64, 0.0f64);
                            if let Some(f) = mi {
                                f(code, gc, &mut ch, &mut cd, &mut cw, dev);
                            }
                            let ch = fromDeviceHeight(ch, GE_INCHES, dd);
                            let cd = fromDeviceHeight(cd, GE_INCHES, dd);
                            if char_num == 0 {
                                max_height = ch;
                                max_depth = cd;
                            } else {
                                if ch > max_height {
                                    max_height = ch;
                                }
                                if cd > max_depth {
                                    max_depth = cd;
                                }
                            }
                            char_num += 1;
                        };
                        // Symbol fonts are not encoded in MBCS ever.
                        if enc2 != CE_SYMBOL && !line_bytes.is_ascii() && enc2 == CE_UTF8 {
                            if let Ok(text) = std::str::from_utf8(line_bytes) {
                                for ch in text.chars() {
                                    update(-(ch as c_int));
                                }
                            } else {
                                for &b in line_bytes {
                                    update(b as c_int);
                                }
                            }
                        } else if enc2 != CE_SYMBOL && !line_bytes.is_ascii() && enc2 == CE_NATIVE {
                            if let Ok(text) = std::str::from_utf8(line_bytes) {
                                for ch in text.chars() {
                                    update(ch as c_int);
                                }
                            } else {
                                for &b in line_bytes {
                                    update(b as c_int);
                                }
                            }
                        } else {
                            for &b in line_bytes {
                                update(b as c_int);
                            }
                        }
                        yc = 0.5;
                        max_height - max_depth
                    }
                } else {
                    h = GEStrHeight(line_ptr, CE_NATIVE, gc, dd);
                    fromDeviceHeight(h, GE_INCHES, dd)
                };
                let hadj = if (*dev).can_h_adj == 2 {
                    xc
                } else if (*dev).can_h_adj == 1 {
                    let v = 0.5 * (2.0 * xc + 0.5).floor();
                    v.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let xleft = xoff - (xc - hadj) * width * cos_rot + yc * height * sin_rot;
                let ybottom = yoff - (xc - hadj) * width * sin_rot - yc * height * cos_rot;
                (xleft, ybottom, hadj)
            } else {
                (xoff, yoff, 0.0)
            };

            // Convert GE_INCHES back to device coordinates.
            let xleft = toDeviceX(xleft, GE_INCHES, dd);
            let ybottom = toDeviceY(ybottom, GE_INCHES, dd);
            clip_text(xleft, ybottom, line_ptr, enc2, w, h, rot, hadj, gc, (*dev).can_clip != 0, dd);
            i += 1;
            if end >= s.len() {
                break;
            }
            start = end + 1;
        }
        vmaxset(vmax);
    }
}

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
        let mut cbuf = [0u8; 8];
        let len = ch.encode_utf8(&mut cbuf[..4]).len();
        cbuf[len] = 0;
        let ptr: *const c_char = cbuf.as_ptr().cast();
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

// R: xspline.c:f_blend
fn xspline_f_blend(numerator: f64, denominator: f64) -> f64 {
    let p = 2.0 * denominator * denominator;
    let u = numerator / denominator;
    let u2 = u * u;
    u * u2 * (10.0 - p + (2.0 * p - 15.0) * u + (6.0 - p) * u2)
}

// R: xspline.c:g_blend
fn xspline_g_blend(u: f64, q: f64) -> f64 {
    u * (q + u * (2.0 * q + u * (8.0 - 12.0 * q + u * (14.0 * q - 11.0 + u * (4.0 - 5.0 * q)))))
}

// R: xspline.c:h_blend
fn xspline_h_blend(u: f64, q: f64) -> f64 {
    let u2 = u * u;
    u * (q + u * (2.0 * q + u2 * (-2.0 * q - u * q)))
}

// R: xspline.c:negative_s1_influence
fn xspline_neg_s1(t: f64, s1: f64) -> (f64, f64) {
    let q = -s1;
    (xspline_h_blend(-t, q), xspline_g_blend(t, q))
}

// R: xspline.c:negative_s2_influence
fn xspline_neg_s2(t: f64, s2: f64) -> (f64, f64) {
    let q = -s2;
    (xspline_g_blend(1.0 - t, q), xspline_h_blend(t - 1.0, q))
}

// R: xspline.c:positive_s1_influence
fn xspline_pos_s1(k: f64, t: f64, s1: f64) -> (f64, f64) {
    let tk0 = k + 1.0 + s1;
    let a0 = if t + k + 1.0 < tk0 { xspline_f_blend(t + k + 1.0 - tk0, k - tk0) } else { 0.0 };
    let tk2 = k + 1.0 - s1;
    let a2 = xspline_f_blend(t + k + 1.0 - tk2, k + 2.0 - tk2);
    (a0, a2)
}

// R: xspline.c:positive_s2_influence
fn xspline_pos_s2(k: f64, t: f64, s2: f64) -> (f64, f64) {
    let tk1 = k + 2.0 + s2;
    let a1 = xspline_f_blend(t + k + 1.0 - tk1, k + 1.0 - tk1);
    let tk3 = k + 2.0 - s2;
    let a3 = if t + k + 1.0 > tk3 { xspline_f_blend(t + k + 1.0 - tk3, k + 3.0 - tk3) } else { 0.0 };
    (a1, a3)
}

// R: xspline.c:point_computing
fn xspline_point_computing(a: &[f64; 4], px: &[f64; 4], py: &[f64; 4]) -> (f64, f64) {
    let wsum = a[0] + a[1] + a[2] + a[3];
    let x = (a[0] * px[0] + a[1] * px[1] + a[2] * px[2] + a[3] * px[3]) / wsum;
    let y = (a[0] * py[0] + a[1] * py[1] + a[2] * py[2] + a[3] * py[3]) / wsum;
    (x, y)
}

// R: xspline.c:add_point
fn xspline_add_point(
    cx: &mut Cx,
    ox: &mut Vec<f64>,
    oy: &mut Vec<f64>,
    max_points: &mut usize,
    x: f64,
    y: f64,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    const MAXNUMPTS: usize = 25000;
    if ox.len() >= *max_points {
        let tmp_n = *max_points + 200;
        if tmp_n > MAXNUMPTS {
            return Err(cx.error(&format!("add_point - reached MAXNUMPTS ({tmp_n})")));
        }
        *max_points = tmp_n;
    }
    if let (Some(&lx), Some(&ly)) = (ox.last(), oy.last())
        && lx == x
        && ly == y
    {
        return Ok(());
    }
    // SAFETY: live GEDevDesc.
    let (dx, dy) = unsafe { (toDeviceX(x / 1200.0, GE_INCHES, dd), toDeviceY(y / 1200.0, GE_INCHES, dd)) };
    ox.push(dx);
    oy.push(dy);
    Ok(())
}

// R: xspline.c:step_computing
fn xspline_step_computing(
    k: i32,
    px: &[f64; 4],
    py: &[f64; 4],
    s1: f64,
    s2: f64,
    precision: f64,
    dd: *mut GEDevDesc,
) -> f64 {
    const MAX_SPLINE_STEP: f64 = 0.2;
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
    let (a0, a1, a2, a3) = if s2 > 0.0 {
        let (a0, a2) = if s1 < 0.0 { xspline_neg_s1(0.5, s1) } else { xspline_pos_s1(kf, 0.5, s1) };
        let (a1, a3) = xspline_pos_s2(kf, 0.5, s2);
        (a0, a1, a2, a3)
    } else if s1 < 0.0 {
        let (a0, a2) = xspline_neg_s1(0.5, s1);
        let (a1, a3) = xspline_neg_s2(0.5, s2);
        (a0, a1, a2, a3)
    } else {
        let (a0, a2) = xspline_pos_s1(kf, 0.5, s1);
        let (a1, a3) = xspline_neg_s2(0.5, s2);
        (a0, a1, a2, a3)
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
    // SAFETY: live GEDevDesc.
    let (dev_w, dev_h) = unsafe {
        (
            fromDeviceWidth(toDeviceWidth(1.0, GE_NDC, dd), GE_INCHES, dd) * 1200.0,
            fromDeviceHeight(toDeviceHeight(1.0, GE_NDC, dd), GE_INCHES, dd) * 1200.0,
        )
    };
    let dev_diag = (dev_w * dev_w + dev_h * dev_h).sqrt();
    if start_to_end_dist > dev_diag {
        start_to_end_dist = dev_diag;
    }
    let mut number_of_steps = start_to_end_dist.sqrt() / 2.0;
    number_of_steps += ((1.0 + angle_cos) * 10.0) as i32 as f64;
    let mut step = if number_of_steps == 0.0 { 1.0 } else { precision / number_of_steps };
    if step > MAX_SPLINE_STEP || step == 0.0 {
        step = MAX_SPLINE_STEP;
    }
    step
}

// R: xspline.c:spline_segment_computing
#[allow(clippy::too_many_arguments)]
fn xspline_segment_computing(
    cx: &mut Cx,
    ox: &mut Vec<f64>,
    oy: &mut Vec<f64>,
    max_points: &mut usize,
    step: f64,
    k: i32,
    px: &[f64; 4],
    py: &[f64; 4],
    s1: f64,
    s2: f64,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let kf = k as f64;
    let mut t = 0.0;
    while t < 1.0 {
        let (a0, a2) = if s1 < 0.0 { xspline_neg_s1(t, s1) } else { xspline_pos_s1(kf, t, s1) };
        let (a1, a3) = if s2 < 0.0 { xspline_neg_s2(t, s2) } else { xspline_pos_s2(kf, t, s2) };
        let (x, y) = xspline_point_computing(&[a0, a1, a2, a3], px, py);
        xspline_add_point(cx, ox, oy, max_points, x, y, dd)?;
        t += step;
    }
    Ok(())
}

// R: xspline.c:spline_last_segment_computing
#[allow(clippy::too_many_arguments)]
fn xspline_last_segment_computing(
    cx: &mut Cx,
    ox: &mut Vec<f64>,
    oy: &mut Vec<f64>,
    max_points: &mut usize,
    k: i32,
    px: &[f64; 4],
    py: &[f64; 4],
    s1: f64,
    s2: f64,
    dd: *mut GEDevDesc,
) -> RResult<()> {
    let kf = k as f64;
    let t = 1.0;
    let (a0, a2) = if s1 < 0.0 { xspline_neg_s1(t, s1) } else { xspline_pos_s1(kf, t, s1) };
    let (a1, a3) = if s2 < 0.0 { xspline_neg_s2(t, s2) } else { xspline_pos_s2(kf, t, s2) };
    let (x, y) = xspline_point_computing(&[a0, a1, a2, a3], px, py);
    xspline_add_point(cx, ox, oy, max_points, x, y, dd)
}

/// Evaluate GNU R 4.6.2's adaptive Blanc-Schlick X-spline (`src/main/xspline.c` +
/// `engine.c:GEXspline`) in device coordinates. When `draw` is true, invokes the
/// device's polyline/polygon callback with the aspect-scaled coordinates BEFORE
/// dividing `y` by `asp` for the returned points (matching `engine.c:GEXspline`).
// R: engine.c:GEXspline + xspline.c:compute_open_spline / compute_closed_spline
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_xspline(
    cx: &mut Cx,
    x: &[f64],
    y: &[f64],
    s: &[f64],
    open: bool,
    rep_ends: bool,
    draw: bool,
    gc: *const RGeGcontext,
    dd: *mut GEDevDesc,
) -> RResult<(Vec<f64>, Vec<f64>)> {
    const LOW_PRECISION: f64 = 1.0;
    let n = x.len();
    let asp = if !dd.is_null() {
        // SAFETY: live GEDevDesc / DevDesc.
        unsafe {
            let dev = (*dd).dev;
            if !dev.is_null() && (*dev).ipr[1] != 0.0 { (*dev).ipr[0] / (*dev).ipr[1] } else { 1.0 }
        }
    } else {
        1.0
    };
    let ys: Vec<f64> = y.iter().map(|&yi| yi * asp).collect();

    let copy_cp = |pi: usize, i: usize, px: &mut [f64; 4], py: &mut [f64; 4], ps: &mut [f64; 4]| {
        let idx = i % n;
        // SAFETY: live GEDevDesc.
        unsafe {
            px[pi] = fromDeviceX(x[idx], GE_INCHES, dd) * 1200.0;
            py[pi] = fromDeviceY(ys[idx], GE_INCHES, dd) * 1200.0;
        }
        ps[pi] = s[idx];
    };
    let next_cps = |k: usize, px: &mut [f64; 4], py: &mut [f64; 4], ps: &mut [f64; 4]| {
        copy_cp(0, k, px, py, ps);
        copy_cp(1, k + 1, px, py, ps);
        copy_cp(2, k + 2, px, py, ps);
        copy_cp(3, k + 3, px, py, ps);
    };

    let mut ox = Vec::new();
    let mut oy = Vec::new();
    let mut max_points = 0usize;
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
            copy_cp(3, if n == 2 { 1 } else { 2 }, &mut px, &mut py, &mut ps);
            let mut k = 0usize;
            loop {
                let step = xspline_step_computing(k as i32, &px, &py, ps[1], ps[2], LOW_PRECISION, dd);
                xspline_segment_computing(
                    cx,
                    &mut ox,
                    &mut oy,
                    &mut max_points,
                    step,
                    k as i32,
                    &px,
                    &py,
                    ps[1],
                    ps[2],
                    dd,
                )?;
                if k + 3 >= n {
                    break;
                }
                next_cps(k, &mut px, &mut py, &mut ps);
                k += 1;
            }
            copy_cp(0, if n == 2 { n - 2 } else { n - 3 }, &mut px, &mut py, &mut ps);
            copy_cp(1, n - 2, &mut px, &mut py, &mut ps);
            copy_cp(2, n - 1, &mut px, &mut py, &mut ps);
            copy_cp(3, n - 1, &mut px, &mut py, &mut ps);
            let step = xspline_step_computing(k as i32, &px, &py, ps[1], ps[2], LOW_PRECISION, dd);
            xspline_segment_computing(
                cx,
                &mut ox,
                &mut oy,
                &mut max_points,
                step,
                k as i32,
                &px,
                &py,
                ps[1],
                ps[2],
                dd,
            )?;
            xspline_add_point(cx, &mut ox, &mut oy, &mut max_points, px[3], py[3], dd)?;
        } else {
            let mut k = 0usize;
            while k + 3 < n {
                next_cps(k, &mut px, &mut py, &mut ps);
                let step = xspline_step_computing(k as i32, &px, &py, ps[1], ps[2], LOW_PRECISION, dd);
                xspline_segment_computing(
                    cx,
                    &mut ox,
                    &mut oy,
                    &mut max_points,
                    step,
                    k as i32,
                    &px,
                    &py,
                    ps[1],
                    ps[2],
                    dd,
                )?;
                k += 1;
            }
            xspline_last_segment_computing(
                cx,
                &mut ox,
                &mut oy,
                &mut max_points,
                (n - 4) as i32,
                &px,
                &py,
                ps[1],
                ps[2],
                dd,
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
            let step = xspline_step_computing(k as i32, &px, &py, ps[1], ps[2], LOW_PRECISION, dd);
            xspline_segment_computing(
                cx,
                &mut ox,
                &mut oy,
                &mut max_points,
                step,
                k as i32,
                &px,
                &py,
                ps[1],
                ps[2],
                dd,
            )?;
            next_cps(k, &mut px, &mut py, &mut ps);
        }
    }

    // Draw through `GEPolyline`/`GEPolygon` (preserving blank-line / clipping guards)
    // with aspect-scaled coordinates BEFORE dividing `oy` by `asp`, matching `engine.c:GEXspline`.
    if draw && !ox.is_empty() && !dd.is_null() {
        type Draw = unsafe extern "C" fn(c_int, *mut c_double, *mut c_double, *const RGeGcontext, *mut GEDevDesc);
        let f: Draw = if open { GEPolyline } else { GEPolygon };
        // SAFETY: `GEPolyline` / `GEPolygon` with the spline's points, its
        // context and device.
        let _ = unsafe {
            cx.call_c(f, [ox.len(), ox.as_mut_ptr() as usize, oy.as_mut_ptr() as usize, gc as usize, dd as usize], 0)?
        };
    }

    if ox.len() <= 1 {
        return Ok((Vec::new(), Vec::new()));
    }
    if asp != 1.0 {
        for yi in &mut oy {
            *yi /= asp;
        }
    }
    Ok((ox, oy))
}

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
        devs.iter().skip(1).flatten().filter(|s| s.active).map(|s| s.dd).collect()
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
        devs.iter().skip(1).flatten().filter(|s| s.active).map(|s| s.dd).collect()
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

pub(crate) fn copy_display_list_impl(cx: &mut Cx, from_device: c_int) -> RResult<()> {
    if from_device <= 0 || (from_device as usize) >= R_MAX_DEVICES {
        return Err(cx.error("invalid device number"));
    }
    let from_dd =
        graphics_state(cx).devices.borrow()[from_device as usize].as_ref().map_or(std::ptr::null_mut(), |s| s.dd);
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
    crate::graphics::state::sync_device_roots(cx, to_dd);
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
        crate::graphics::state::sync_device_roots(cx, to_dd);
    }
    Ok(())
}

entry! {
    // R: engine.c:GEregisterSystem
    [2] fn GEregisterSystem(callback: *mut c_void, system_register_index: *mut c_int) -> () => |cx, _s| {
        // SAFETY: `callback` is a valid C `GEcallback` function pointer.
        let cb: GEcallback = unsafe { std::mem::transmute(callback) };
        register_system_impl(cx, cb, system_register_index)
    }

    // R: engine.c:GEunregisterSystem
    [1] fn GEunregisterSystem(register_index: c_int) -> () => |cx, _s| {
        unregister_system_impl(cx, register_index)
    }

    // R: engine.c:GEinitDisplayList
    [1] fn GEinitDisplayList(dd: *mut c_void) -> () => |cx, _s| {
        init_display_list_impl(cx, dd.cast())
    }

    // R: engine.c:GErecordGraphicOperation
    [3] fn GErecordGraphicOperation(op: Sexp, args: Sexp, dd: *mut c_void) -> () => |cx, _s| {
        record_graphic_op_impl(cx, op, args, dd.cast())
    }

    // R: engine.c:GEcopyDisplayList
    [1] fn GEcopyDisplayList(from_device: c_int) -> () => |cx, _s| {
        copy_display_list_impl(cx, from_device)
    }
}

crate::entry_internal! {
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
        let (ox, oy) = compute_xspline(cx, xs, ys, ss, a.open != 0, a.rep_ends != 0, a.draw != 0, a.gc, a.dd)?;
        if a.draw != 0 || ox.is_empty() {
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
}

entry! {
    // R: engine.c:Rf_eval_with_gd
    [3] fn Rf_eval_with_gd(e: Sexp, rho: Sexp, _dd: *mut c_void) -> Sexp => |cx, s| {
        let res = s.capture(cx, |cx, o| robigo_rt::eval(cx, e, rho, o))?;
        Ok(res.bind(cx).sexp())
    }

    // R: engine.c:do_getSnapshot
    [4] fn do_getSnapshot(_call: Sexp, _op: Sexp, _args: Sexp, _env: Sexp) -> Sexp => |cx, s| {
        let dd = current_device_impl(cx)?;
        let snap = create_snapshot_impl(cx, s, dd)?;
        Ok(snap.bind(cx).sexp())
    }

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

    // R: engine.c:GE_LENDpar
    [2] fn GE_LENDpar(value: Sexp, ind: c_int) -> c_int => |cx, _s| {
        ge_lend_par_impl(cx, value, ind)
    }

    // R: engine.c:GE_LENDget
    [1] fn GE_LENDget(lend: c_int) -> Sexp => |cx, _s| {
        ge_lend_get_impl(cx, lend)
    }

    // R: engine.c:GE_LJOINpar
    [2] fn GE_LJOINpar(value: Sexp, ind: c_int) -> c_int => |cx, _s| {
        ge_ljoin_par_impl(cx, value, ind)
    }

    // R: engine.c:GE_LJOINget
    [1] fn GE_LJOINget(ljoin: c_int) -> Sexp => |cx, _s| {
        ge_ljoin_get_impl(cx, ljoin)
    }

    // R: engine.c:GE_LTYpar
    [2] fn GE_LTYpar(value: Sexp, ind: c_int) -> c_int => |cx, _s| {
        ge_lty_par_impl(cx, value, ind)
    }

    // R: engine.c:GE_LTYget
    [1] fn GE_LTYget(lty: c_int) -> Sexp => |cx, _s| {
        ge_lty_get_impl(cx, lty)
    }

    // R: engine.c:GEstring_to_pch
    [1] fn GEstring_to_pch(pch: Sexp) -> c_int => |cx, _s| {
        ge_string_to_pch_impl(cx, pch)
    }
}

pub(crate) fn ge_lty_get_str(lty: c_int) -> String {
    for &(name, pat) in LINE_TYPES {
        if pat == lty {
            return name.to_owned();
        }
    }
    let mut hex = String::new();
    let mut x = lty as u32;
    while x != 0 {
        let d = x & 0xf;
        hex.push(char::from_digit(d, 16).unwrap_or('1'));
        x >>= 4;
    }
    hex
}

pub(crate) fn ge_lty_par(cx: &mut Cx, value: Root<'_>, ind: usize) -> RResult<c_int> {
    let v = value.bind(cx);
    if let Some(sv) = v.as_vector::<Char<'_>>() {
        let s = sv.get(ind).bytes();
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
        let code = iv.get(ind);
        if code == robigo_heap::NA_INTEGER || code < 0 {
            return Err(cx.error("invalid line type"));
        }
        let c = if code > 0 { ((code - 1) as usize % 6) + 1 } else { 0 };
        return Ok(LINE_TYPES[c].1);
    }
    if let Some(rv) = v.as_vector::<f64>() {
        let r = rv.get(ind);
        if !r.is_finite() || r < 0.0 {
            return Err(cx.error("invalid line type"));
        }
        let code = r as i32;
        let c = if code > 0 { ((code - 1) as usize % 6) + 1 } else { 0 };
        return Ok(LINE_TYPES[c].1);
    }
    Err(cx.error("invalid line type"))
}

pub(crate) fn ge_lend_par(cx: &mut Cx, value: Root<'_>, ind: usize) -> RResult<c_int> {
    let v = value.bind(cx);
    if let Some(sv) = v.as_vector::<Char<'_>>() {
        let s = sv.get(ind).bytes();
        for &(name, code) in LINE_ENDS {
            if s == name.as_bytes() {
                return Ok(code);
            }
        }
        return Err(cx.error("invalid line end"));
    }
    if let Some(iv) = v.as_vector::<i32>() {
        let code = iv.get(ind);
        if code == robigo_heap::NA_INTEGER || code < 0 {
            return Err(cx.error("invalid line end"));
        }
        let c = if code > 0 { (code - 1) as usize % LINE_ENDS.len() } else { 0 };
        return Ok(LINE_ENDS[c].1);
    }
    if let Some(rv) = v.as_vector::<f64>() {
        let r = rv.get(ind);
        if !r.is_finite() || r < 0.0 {
            return Err(cx.error("invalid line end"));
        }
        let code = r as i32;
        let c = if code > 0 { (code - 1) as usize % LINE_ENDS.len() } else { 0 };
        return Ok(LINE_ENDS[c].1);
    }
    Err(cx.error("invalid line end"))
}

pub(crate) fn ge_ljoin_par(cx: &mut Cx, value: Root<'_>, ind: usize) -> RResult<c_int> {
    let v = value.bind(cx);
    if let Some(sv) = v.as_vector::<Char<'_>>() {
        let s = sv.get(ind).bytes();
        for &(name, code) in LINE_JOINS {
            if s == name.as_bytes() {
                return Ok(code);
            }
        }
        return Err(cx.error("invalid line join"));
    }
    if let Some(iv) = v.as_vector::<i32>() {
        let code = iv.get(ind);
        if code == robigo_heap::NA_INTEGER || code < 0 {
            return Err(cx.error("invalid line join"));
        }
        let c = if code > 0 { (code - 1) as usize % LINE_JOINS.len() } else { 0 };
        return Ok(LINE_JOINS[c].1);
    }
    if let Some(rv) = v.as_vector::<f64>() {
        let r = rv.get(ind);
        if !r.is_finite() || r < 0.0 {
            return Err(cx.error("invalid line join"));
        }
        let code = r as i32;
        let c = if code > 0 { (code - 1) as usize % LINE_JOINS.len() } else { 0 };
        return Ok(LINE_JOINS[c].1);
    }
    Err(cx.error("invalid line join"))
}

/// `GEregisterSystem(callback, systemRegisterIndex)` shared implementation.
/// Calls `publish_index(cx, idx)` BEFORE invoking `GE_INIT_STATE` on open devices
/// so the system's callback can read its own register index during initialization.
pub(crate) fn ge_register_system(
    cx: &mut Cx,
    cb: GEcallback,
    mut publish_index: impl FnMut(&mut Cx, c_int),
) -> RResult<c_int> {
    let idx = {
        let gs = graphics_state(cx);
        let mut systems = gs.systems.borrow_mut();
        let slot = systems.iter().position(|s| s.is_none());
        if let Some(i) = slot {
            systems[i] = Some(cb);
            gs.num_systems.set(gs.num_systems.get() + 1);
        }
        slot
    };
    let Some(idx) = idx else {
        return Err(cx.error("too many graphics systems registered"));
    };
    publish_index(cx, idx as c_int);
    let open_dds: Vec<*mut GEDevDesc> = {
        let gs = graphics_state(cx);
        let devs = gs.devices.borrow();
        devs.iter().skip(1).flatten().filter(|s| s.active).map(|s| s.dd).collect()
    };
    let nil = cx.nil().sexp();
    let mut initialized: Vec<*mut GEDevDesc> = Vec::with_capacity(open_dds.len());
    let rollback = |cx: &mut Cx, initialized: &[*mut GEDevDesc], publish_index: &mut dyn FnMut(&mut Cx, c_int)| {
        for &dd in initialized {
            // SAFETY: live GEDevDesc with slot `idx` allocated by this call.
            unsafe {
                let sd = (*dd).gesd[idx];
                (*dd).gesd[idx] = std::ptr::null_mut();
                if !sd.is_null() {
                    libc::free(sd.cast());
                }
            }
        }
        {
            let gs = graphics_state(cx);
            let mut systems = gs.systems.borrow_mut();
            if systems[idx].is_some() {
                systems[idx] = None;
                gs.num_systems.set(gs.num_systems.get().saturating_sub(1));
            }
        }
        publish_index(cx, -1);
    };
    for dd in open_dds {
        if dd.is_null() {
            continue;
        }
        // SAFETY: calloc'd GESystemDesc, freed on unregister, rollback, or device kill.
        let sd = unsafe { libc::calloc(1, std::mem::size_of::<GESystemDesc>()).cast::<GESystemDesc>() };
        if sd.is_null() {
            rollback(cx, &initialized, &mut publish_index);
            return Err(cx.error("unable to allocate memory (in GEregisterSystem)"));
        }
        // SAFETY: live GEDevDesc.
        unsafe {
            (*sd).callback = Some(cb);
            (*dd).gesd[idx] = sd;
        }
        initialized.push(dd);
        if let Err(e) = call_sys_cb(cx, cb, GE_INIT_STATE, dd, nil) {
            rollback(cx, &initialized, &mut publish_index);
            return Err(e);
        }
    }
    Ok(idx as c_int)
}

pub(crate) fn ge_unregister_system(cx: &mut Cx, register_index: c_int) {
    if register_index < 0 || (register_index as usize) >= MAX_GRAPHICS_SYSTEMS {
        return;
    }
    let idx = register_index as usize;
    let open_dds: Vec<*mut GEDevDesc> = {
        let gs = graphics_state(cx);
        let devs = gs.devices.borrow();
        devs.iter().skip(1).flatten().filter(|s| s.active).map(|s| s.dd).collect()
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
}

#[cfg(test)]
mod tests {
    use super::super::abi::{DevDesc, GEDevDesc, RGeGcontext};
    use super::{
        CE_LATIN1, CE_NATIVE, CE_SYMBOL, CE_UTF8, GESetClip, GEStrHeight, GEStrWidth, GEText, Rf_reEnc, vmaxget,
        vmaxset,
    };
    use std::cell::RefCell;
    use std::ffi::{CStr, CString, c_char, c_double, c_int, c_void};

    fn with_test_isolate_res<F: FnOnce()>(utf8_locale: bool, f: F) -> robigo_rtcore::RResult<()> {
        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let cx = iso.cx();
        robigo_rt::install(cx);
        crate::install(cx);
        let loc = cx.locale();
        cx.set_locale(robigo_rtcore::Locale { utf8: utf8_locale, ..loc });
        struct State<F> {
            f: Option<F>,
        }
        unsafe extern "C" fn trampoline<F: FnOnce()>(p: *mut c_void) -> usize {
            // SAFETY: `p` points to our stack-pinned `State<F>` for the duration of `call_c`.
            let st = unsafe { &mut *p.cast::<State<F>>() };
            if let Some(f) = st.f.take() {
                f();
            }
            0
        }
        let mut state = State { f: Some(f) };
        // SAFETY: `trampoline` installs a C scan segment + landing so `vmaxget`/`R_alloc`/`Rf_reEnc`/`vmaxset` work.
        unsafe {
            cx.call_c(trampoline::<F> as unsafe extern "C" fn(*mut c_void) -> usize, [(&raw mut state) as usize], 0)?;
        }
        Ok(())
    }

    fn with_test_isolate<F: FnOnce()>(utf8_locale: bool, f: F) {
        with_test_isolate_res(utf8_locale, f).expect("test isolate call_c");
    }

    #[derive(Default)]
    struct MockLog {
        clips: Vec<(f64, f64, f64, f64)>,
        texts: Vec<(f64, f64, String, f64, f64, bool)>,
        widths: Vec<(Vec<u8>, bool)>,
        metric_codes: Vec<c_int>,
        metric_mode: MetricMode,
    }

    #[derive(Clone, Copy, Default)]
    enum MetricMode {
        #[default]
        Standard,
        None,
    }

    unsafe extern "C" fn mock_clip(x0: c_double, x1: c_double, y0: c_double, y1: c_double, dev: *mut DevDesc) {
        // SAFETY: `device_specific` points to a live `RefCell<MockLog>` for the test's lifetime.
        let log = unsafe { &*(*dev).device_specific.cast::<RefCell<MockLog>>() };
        log.borrow_mut().clips.push((x0, x1, y0, y1));
    }

    unsafe extern "C" fn mock_str_width(
        str_ptr: *const c_char,
        _gc: *const RGeGcontext,
        dev: *mut DevDesc,
    ) -> c_double {
        // SAFETY: `device_specific` points to a live `RefCell<MockLog>` and `str_ptr` is NUL-terminated.
        let bytes = unsafe { CStr::from_ptr(str_ptr).to_bytes() };
        // SAFETY: `device_specific` points to a live `RefCell<MockLog>`.
        let log = unsafe { &*(*dev).device_specific.cast::<RefCell<MockLog>>() };
        log.borrow_mut().widths.push((bytes.to_vec(), false));
        (bytes.len() as f64) * 10.0
    }

    unsafe extern "C" fn mock_str_width_utf8(
        str_ptr: *const c_char,
        _gc: *const RGeGcontext,
        dev: *mut DevDesc,
    ) -> c_double {
        // SAFETY: `device_specific` points to a live `RefCell<MockLog>` and `str_ptr` is NUL-terminated.
        let bytes = unsafe { CStr::from_ptr(str_ptr).to_bytes() };
        // SAFETY: `device_specific` points to a live `RefCell<MockLog>`.
        let log = unsafe { &*(*dev).device_specific.cast::<RefCell<MockLog>>() };
        log.borrow_mut().widths.push((bytes.to_vec(), true));
        // Mirror PDF/PS UTF-8 width behavior: invalid UTF-8 measures as 0.0, valid UTF-8 as 10.0 per char.
        match std::str::from_utf8(bytes) {
            Ok(s) => (s.chars().count() as f64) * 10.0,
            Err(_) => 0.0,
        }
    }

    unsafe extern "C" fn mock_metric_info(
        c: c_int,
        _gc: *const RGeGcontext,
        ascent: *mut c_double,
        descent: *mut c_double,
        width: *mut c_double,
        dev: *mut DevDesc,
    ) {
        // SAFETY: `device_specific` points to a live `RefCell<MockLog>` and output pointers are valid.
        unsafe {
            let mut log = (*(*dev).device_specific.cast::<RefCell<MockLog>>()).borrow_mut();
            log.metric_codes.push(c);
            match log.metric_mode {
                MetricMode::None => {
                    *ascent = 0.0;
                    *descent = 0.0;
                    *width = 0.0;
                }
                MetricMode::Standard => match c {
                    77 => {
                        // 'M'
                        *ascent = 6.3;
                        *descent = 0.0;
                        *width = 7.0;
                    }
                    65 => {
                        // 'A'
                        *ascent = 9.0;
                        *descent = 0.0;
                        *width = 7.0;
                    }
                    103 => {
                        // 'g'
                        *ascent = 5.0;
                        *descent = 3.0;
                        *width = 6.0;
                    }
                    -233 => {
                        // 'é' (U+00E9) passed as negative code point in UTF-8 mode
                        *ascent = 10.0;
                        *descent = 1.0;
                        *width = 6.0;
                    }
                    _ => {
                        *ascent = 6.3;
                        *descent = 0.0;
                        *width = 7.0;
                    }
                },
            }
        }
    }

    unsafe extern "C" fn mock_text(
        x: c_double,
        y: c_double,
        str_ptr: *const c_char,
        rot: c_double,
        hadj: c_double,
        _gc: *const RGeGcontext,
        dev: *mut DevDesc,
    ) {
        // SAFETY: `device_specific` points to a live `RefCell<MockLog>` and `str_ptr` is NUL-terminated.
        unsafe {
            let log = &*(*dev).device_specific.cast::<RefCell<MockLog>>();
            let s = CStr::from_ptr(str_ptr).to_string_lossy().into_owned();
            log.borrow_mut().texts.push((x, y, s, rot, hadj, false));
        }
    }

    unsafe extern "C" fn mock_text_utf8(
        x: c_double,
        y: c_double,
        str_ptr: *const c_char,
        rot: c_double,
        hadj: c_double,
        _gc: *const RGeGcontext,
        dev: *mut DevDesc,
    ) {
        // SAFETY: `device_specific` points to a live `RefCell<MockLog>` and `str_ptr` is NUL-terminated.
        unsafe {
            let log = &*(*dev).device_specific.cast::<RefCell<MockLog>>();
            let s = CStr::from_ptr(str_ptr).to_string_lossy().into_owned();
            log.borrow_mut().texts.push((x, y, s, rot, hadj, true));
        }
    }

    fn make_mock_device(log: &RefCell<MockLog>, left: f64, right: f64, bottom: f64, top: f64) -> (DevDesc, GEDevDesc) {
        // SAFETY: all-zeros is a valid baseline for `DevDesc` and `GEDevDesc`.
        let mut dev: DevDesc = unsafe { std::mem::zeroed() };
        dev.left = left;
        dev.right = right;
        dev.bottom = bottom;
        dev.top = top;
        dev.clip_left = left.min(right);
        dev.clip_right = left.max(right);
        dev.clip_bottom = bottom.min(top);
        dev.clip_top = bottom.max(top);
        dev.x_char_offset = 0.49;
        dev.y_char_offset = 0.4;
        dev.y_line_bias = 0.2;
        dev.ipr = [1.0 / 72.0, 1.0 / 72.0];
        dev.cra = [7.2, 14.4];
        dev.can_clip = 1;
        dev.can_h_adj = 2;
        dev.startps = 12.0;
        dev.has_text_utf8 = 1;
        dev.device_version = 16;
        dev.clip = Some(mock_clip);
        dev.str_width = Some(mock_str_width);
        dev.str_width_utf8 = Some(mock_str_width_utf8);
        dev.metric_info = Some(mock_metric_info);
        dev.text = Some(mock_text);
        dev.text_utf8 = Some(mock_text_utf8);
        dev.device_specific = (log as *const RefCell<MockLog>).cast::<c_void>().cast_mut();

        // SAFETY: all-zeros is valid for `GEDevDesc` with `dev` wired up by caller.
        let dd: GEDevDesc = unsafe { std::mem::zeroed() };
        (dev, dd)
    }

    fn make_gc(ps: f64) -> RGeGcontext {
        let mut gc = RGeGcontext::zeroed();
        gc.ps = ps;
        gc.cex = 1.0;
        gc.lineheight = 1.2;
        gc.fontface = 1;
        gc
    }

    fn assert_close(actual: f64, expected: f64, label: &str) {
        assert!((actual - expected).abs() < 1e-9, "{label}: expected {expected}, got {actual}");
    }

    #[test]
    fn gesetclip_clamps_normal_and_inverted_devices() {
        // Normal orientation: left < right, bottom < top (e.g. pdf)
        let log = RefCell::new(MockLog::default());
        let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
        dd.dev = &mut dev;
        // SAFETY: valid mock device.
        unsafe {
            GESetClip(-360.0, -288.0, 1440.0, 1152.0, &mut dd);
            assert_eq!(log.borrow().clips, vec![(0.0, 720.0, 0.0, 576.0)]);
            assert_eq!(
                ((*dd.dev).clip_left, (*dd.dev).clip_right, (*dd.dev).clip_bottom, (*dd.dev).clip_top),
                (0.0, 720.0, 0.0, 576.0)
            );

            // Sub-rect inside normal device
            log.borrow_mut().clips.clear();
            GESetClip(100.0, 50.0, 600.0, 400.0, &mut dd);
            assert_eq!(log.borrow().clips, vec![(100.0, 600.0, 50.0, 400.0)]);
            assert_eq!(
                ((*dd.dev).clip_left, (*dd.dev).clip_right, (*dd.dev).clip_bottom, (*dd.dev).clip_top),
                (100.0, 600.0, 50.0, 400.0)
            );
        }

        // Inverted-Y orientation: bottom=576 > top=0 (e.g. svglite / svg / cairo)
        let log_inv_y = RefCell::new(MockLog::default());
        let (mut dev_inv_y, mut dd_inv_y) = make_mock_device(&log_inv_y, 0.0, 720.0, 576.0, 0.0);
        dd_inv_y.dev = &mut dev_inv_y;
        // Expanded clip rect matching grid's `toDevice(-0.5, -0.5)` .. `toDevice(1.5, 1.5)`.
        // SAFETY: valid mock device.
        unsafe {
            GESetClip(-360.0, 1152.0, 1440.0, -288.0, &mut dd_inv_y);
            assert_eq!(log_inv_y.borrow().clips, vec![(0.0, 720.0, 576.0, 0.0)]);
            assert_eq!(
                (
                    (*dd_inv_y.dev).clip_left,
                    (*dd_inv_y.dev).clip_right,
                    (*dd_inv_y.dev).clip_bottom,
                    (*dd_inv_y.dev).clip_top,
                ),
                (0.0, 720.0, 0.0, 576.0)
            );

            // Sub-rect inside inverted-Y device
            log_inv_y.borrow_mut().clips.clear();
            GESetClip(50.0, 500.0, 650.0, 100.0, &mut dd_inv_y);
            assert_eq!(log_inv_y.borrow().clips, vec![(50.0, 650.0, 500.0, 100.0)]);
            assert_eq!(
                (
                    (*dd_inv_y.dev).clip_left,
                    (*dd_inv_y.dev).clip_right,
                    (*dd_inv_y.dev).clip_bottom,
                    (*dd_inv_y.dev).clip_top,
                ),
                (50.0, 650.0, 100.0, 500.0)
            );
        }

        // Inverted-X orientation: left=720 > right=0
        let log_inv_x = RefCell::new(MockLog::default());
        let (mut dev_inv_x, mut dd_inv_x) = make_mock_device(&log_inv_x, 720.0, 0.0, 0.0, 576.0);
        dd_inv_x.dev = &mut dev_inv_x;
        // SAFETY: valid mock device.
        unsafe {
            GESetClip(1080.0, -288.0, -360.0, 1152.0, &mut dd_inv_x);
            assert_eq!(log_inv_x.borrow().clips, vec![(720.0, 0.0, 0.0, 576.0)]);
            assert_eq!(
                (
                    (*dd_inv_x.dev).clip_left,
                    (*dd_inv_x.dev).clip_right,
                    (*dd_inv_x.dev).clip_bottom,
                    (*dd_inv_x.dev).clip_top,
                ),
                (0.0, 720.0, 0.0, 576.0)
            );
        }
    }

    #[test]
    fn gestrheight_single_and_multiline_with_ps_scaling() {
        let log = RefCell::new(MockLog::default());
        let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
        dd.dev = &mut dev;
        let gc = make_gc(8.8);
        let s1 = CString::new("hello").unwrap();
        let s3 = CString::new("a\nb\nc").unwrap();

        // With metricInfo('M') -> ascent = 6.3, ps = 8.8, startps = 12.0
        // SAFETY: valid mock device and CStrings.
        unsafe {
            assert_close(GEStrHeight(s1.as_ptr(), CE_NATIVE, &gc, &mut dd), 6.3, "single-line metric");
            let expected_3 = 2.0 * 1.2 * 1.0 * 14.4 * 8.8 / 12.0 + 6.3;
            assert_close(GEStrHeight(s3.as_ptr(), CE_NATIVE, &gc, &mut dd), expected_3, "3-line ps!=startps");
        }

        // Without metricInfo (returns 0,0,0): fallback uses `lineheight * cex * cra[1] * ps / startps`.
        log.borrow_mut().metric_mode = MetricMode::None;
        let s2 = CString::new("a\nb").unwrap();
        let step = 1.2 * 1.0 * 14.4 * 8.8 / 12.0;
        // SAFETY: valid mock device and CStrings.
        unsafe {
            assert_close(GEStrHeight(s1.as_ptr(), CE_NATIVE, &gc, &mut dd), step, "single-line fallback");
            assert_close(GEStrHeight(s2.as_ptr(), CE_NATIVE, &gc, &mut dd), 2.0 * step, "2-line fallback");
        }

        // GNU R edge cases: startps == 0.0 (0.0 / 0.0 -> NaN) and NaN ps -> NaN.
        log.borrow_mut().metric_mode = MetricMode::Standard;
        let gc_nan = make_gc(f64::NAN);
        // SAFETY: valid mock device and CString.
        unsafe {
            (*dd.dev).startps = 0.0;
            assert!(GEStrHeight(s1.as_ptr(), CE_NATIVE, &gc, &mut dd).is_nan());
            (*dd.dev).startps = 12.0;
            assert!(GEStrHeight(s1.as_ptr(), CE_NATIVE, &gc_nan, &mut dd).is_nan());
        }
    }

    #[test]
    fn getext_single_line_finite_yc_normal_and_inverted_y() {
        with_test_isolate(true, || {
            let s = CString::new("abcd").unwrap(); // width = 40.0, height = 6.3
            let gc = make_gc(12.0);

            // Normal-Y device (bottom=0, top=576)
            let log = RefCell::new(MockLog::default());
            let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
            dd.dev = &mut dev;
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                let v0 = vmaxget();
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.0, 0.0, &gc, &mut dd);
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.5, 0.0, &gc, &mut dd);
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 1.0, 0.0, &gc, &mut dd);
                (*dd.dev).can_h_adj = 0;
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.5, 0.0, &gc, &mut dd);
                (*dd.dev).can_h_adj = 1;
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.3, 0.0, 0.0, &gc, &mut dd);
                assert_eq!(vmaxget(), v0, "GEText must restore vmax");
            }
            {
                let texts = &log.borrow().texts;
                assert_eq!(texts.len(), 5);
                assert_close(texts[0].0, 200.0, "yc=0 x");
                assert_close(texts[0].1, 300.0, "yc=0 y");
                assert_close(texts[0].4, 0.5, "yc=0 hadj");
                assert!(texts[0].5, "used text_utf8");

                assert_close(texts[1].0, 200.0, "yc=0.5 x");
                assert_close(texts[1].1, 300.0 - 0.5 * 6.3, "yc=0.5 y");

                assert_close(texts[2].0, 200.0, "yc=1.0 x");
                assert_close(texts[2].1, 300.0 - 6.3, "yc=1.0 y");

                assert_close(texts[3].0, 200.0 - 0.5 * 40.0, "can_h_adj=0 x");
                assert_close(texts[3].1, 300.0 - 0.5 * 6.3, "can_h_adj=0 y");
                assert_close(texts[3].4, 0.0, "can_h_adj=0 hadj");

                // can_h_adj=1 with xc=0.3 rounds hadj to 0.5 and offsets x by -(0.3 - 0.5)*40 = +8.0
                assert_close(texts[4].0, 208.0, "can_h_adj=1 xc=0.3 x");
                assert_close(texts[4].1, 300.0, "can_h_adj=1 xc=0.3 y");
                assert_close(texts[4].4, 0.5, "can_h_adj=1 xc=0.3 hadj");
            }

            // Inverted-Y device (bottom=576, top=0, like svglite)
            let log_inv = RefCell::new(MockLog::default());
            let (mut dev_inv, mut dd_inv) = make_mock_device(&log_inv, 0.0, 720.0, 576.0, 0.0);
            dd_inv.dev = &mut dev_inv;
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.0, 0.0, &gc, &mut dd_inv);
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.5, 0.0, &gc, &mut dd_inv);
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 1.0, 0.0, &gc, &mut dd_inv);
            }
            let texts_inv = &log_inv.borrow().texts;
            assert_close(texts_inv[0].1, 300.0, "inv yc=0 y");
            assert_close(texts_inv[1].1, 300.0 + 0.5 * 6.3, "inv yc=0.5 y");
            assert_close(texts_inv[2].1, 300.0 + 6.3, "inv yc=1.0 y");
        });
    }

    #[test]
    fn getext_single_line_nan_yc_exact_metric_centering_and_fallback() {
        with_test_isolate(true, || {
            let s = CString::new("Ag").unwrap(); // 'A': (9,0), 'g': (5,3) => maxHeight=9, maxDepth=3, h=6, yc=0.5
            let gc = make_gc(12.0);

            let log = RefCell::new(MockLog::default());
            let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
            dd.dev = &mut dev;
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, f64::NAN, 0.0, &gc, &mut dd);
            }
            assert_close(log.borrow().texts[0].0, 200.0, "exact center x");
            assert_close(log.borrow().texts[0].1, 300.0 - 0.5 * (9.0 - 3.0), "exact center normal y");

            // Non-ASCII UTF-8 passes negative Unicode code points to metricInfo ('é' -> -233: asc=10, desc=1).
            let s_utf8 = CString::new("é").unwrap();
            log.borrow_mut().texts.clear();
            log.borrow_mut().metric_codes.clear();
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, s_utf8.as_ptr(), CE_UTF8, 0.5, f64::NAN, 0.0, &gc, &mut dd);
            }
            assert!(log.borrow().metric_codes.contains(&-233));
            assert_close(log.borrow().texts[0].1, 300.0 - 0.5 * (10.0 - 1.0), "utf8 exact center normal y");

            // Inverted-Y exact centering
            let log_inv = RefCell::new(MockLog::default());
            let (mut dev_inv, mut dd_inv) = make_mock_device(&log_inv, 0.0, 720.0, 576.0, 0.0);
            dd_inv.dev = &mut dev_inv;
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, f64::NAN, 0.0, &gc, &mut dd_inv);
            }
            assert_close(log_inv.borrow().texts[0].1, 300.0 + 0.5 * (9.0 - 3.0), "exact center inv y");

            // Fallback when metricInfo returns (0, 0, 0): uses GEStrHeight and dev->yCharOffset (0.4).
            log.borrow_mut().texts.clear();
            log.borrow_mut().metric_mode = MetricMode::None;
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, f64::NAN, 0.0, &gc, &mut dd);
            }
            let fallback_h = 1.2 * 1.0 * 14.4 * 12.0 / 12.0;
            assert_close(log.borrow().texts[0].1, 300.0 - 0.4 * fallback_h, "noMetricInfo yCharOffset fallback");
        });
    }

    #[test]
    fn getext_rotated_90_deg_normal_and_inverted_y() {
        with_test_isolate(true, || {
            let s = CString::new("abcd").unwrap(); // width = 40.0, height = 6.3
            let gc = make_gc(12.0);

            let log = RefCell::new(MockLog::default());
            let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
            dd.dev = &mut dev;
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.5, 90.0, &gc, &mut dd);
                (*dd.dev).can_h_adj = 0;
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.5, 90.0, &gc, &mut dd);
            }
            {
                let texts = &log.borrow().texts;
                assert_close(texts[0].0, 200.0 + 0.5 * 6.3, "rot90 can_h_adj=2 x");
                assert_close(texts[0].1, 300.0, "rot90 can_h_adj=2 y");
                assert_close(texts[0].3, 90.0, "rot90 angle");
                assert_close(texts[1].0, 200.0 + 0.5 * 6.3, "rot90 can_h_adj=0 x");
                assert_close(texts[1].1, 300.0 - 0.5 * 40.0, "rot90 can_h_adj=0 normal y");
            }

            // Inverted-Y device: moving down in inches (-0.5*width) increases device Y (+20.0).
            let log_inv = RefCell::new(MockLog::default());
            let (mut dev_inv, mut dd_inv) = make_mock_device(&log_inv, 0.0, 720.0, 576.0, 0.0);
            dev_inv.can_h_adj = 0;
            dd_inv.dev = &mut dev_inv;
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.5, 90.0, &gc, &mut dd_inv);
            }
            assert_close(log_inv.borrow().texts[0].0, 200.0 + 0.5 * 6.3, "rot90 inv x");
            assert_close(log_inv.borrow().texts[0].1, 300.0 + 0.5 * 40.0, "rot90 inv y");
        });
    }

    #[test]
    fn getext_multiline_with_ps_ne_startps_normal_and_inverted_y() {
        with_test_isolate(true, || {
            let s = CString::new("aa\nbb\ncc").unwrap();
            let gc = make_gc(8.8); // startps = 12.0
            let step = 1.2 * 1.0 * 14.4 * 8.8 / 12.0; // 12.672
            let asc = 6.3;

            // Normal-Y
            let log = RefCell::new(MockLog::default());
            let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
            dd.dev = &mut dev;
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                let v0 = vmaxget();
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.5, 0.0, &gc, &mut dd);
                assert_eq!(vmaxget(), v0, "multi-line GEText must restore vmax");
            }
            {
                let texts = &log.borrow().texts;
                assert_eq!(texts.len(), 3);
                assert_eq!(texts[0].2, "aa");
                assert_eq!(texts[1].2, "bb");
                assert_eq!(texts[2].2, "cc");
                assert_close(texts[0].1, 300.0 + step - 0.5 * asc, "normal line 0 y");
                assert_close(texts[1].1, 300.0 - 0.5 * asc, "normal line 1 y");
                assert_close(texts[2].1, 300.0 - step - 0.5 * asc, "normal line 2 y");
            }

            // Inverted-Y (svglite)
            let log_inv = RefCell::new(MockLog::default());
            let (mut dev_inv, mut dd_inv) = make_mock_device(&log_inv, 0.0, 720.0, 576.0, 0.0);
            dd_inv.dev = &mut dev_inv;
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, 0.5, 0.5, 0.0, &gc, &mut dd_inv);
            }
            {
                let texts = &log_inv.borrow().texts;
                assert_eq!(texts.len(), 3);
                assert_close(texts[0].1, 300.0 - step + 0.5 * asc, "inv line 0 y");
                assert_close(texts[1].1, 300.0 + 0.5 * asc, "inv line 1 y");
                assert_close(texts[2].1, 300.0 + step + 0.5 * asc, "inv line 2 y");
            }

            // Multi-line with NaN yc matches yc=0.5 per engine.c:1860-1861.
            log_inv.borrow_mut().texts.clear();
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, s.as_ptr(), CE_UTF8, f64::NAN, f64::NAN, 0.0, &gc, &mut dd_inv);
            }
            {
                let texts = &log_inv.borrow().texts;
                assert_close(texts[0].1, 300.0 - step + 0.5 * asc, "inv NaN line 0 y");
                assert_close(texts[1].1, 300.0 + 0.5 * asc, "inv NaN line 1 y");
                assert_close(texts[2].1, 300.0 + step + 0.5 * asc, "inv NaN line 2 y");
            }
        });
    }

    #[test]
    fn getext_empty_string_and_clipping() {
        with_test_isolate(true, || {
            let empty = CString::new("").unwrap();
            let label = CString::new("hi").unwrap();
            let gc = make_gc(12.0);
            let log = RefCell::new(MockLog::default());
            let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
            dd.dev = &mut dev;

            // SAFETY: valid mock device and CStrings inside test isolate.
            unsafe {
                GEText(200.0, 300.0, empty.as_ptr(), CE_UTF8, 0.5, 0.5, 0.0, &gc, &mut dd);
                // Way outside 4x device bounds with device_clip=0 -> clipped out.
                GEText(50000.0, 300.0, label.as_ptr(), CE_UTF8, 0.5, 0.5, 0.0, &gc, &mut dd);
            }
            assert!(log.borrow().texts.is_empty());

            // With device_clip=1 (R_GE_deviceClip=14), engine delegates clipping to device.
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                (*dd.dev).device_clip = 1;
                GEText(50000.0, 300.0, label.as_ptr(), CE_UTF8, 0.5, 0.5, 0.0, &gc, &mut dd);
            }
            assert_eq!(log.borrow().texts.len(), 1);
            assert_close(log.borrow().texts[0].0, 50000.0, "device_clip passthrough x");
        });
    }

    #[test]
    fn gesetclip_nan_and_inf_propagation() {
        // Normal-Y device: ±Inf clamps to device bounds, NaN propagates through fmin2/fmax2.
        let log = RefCell::new(MockLog::default());
        let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
        dd.dev = &mut dev;
        // SAFETY: valid mock device.
        unsafe {
            GESetClip(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY, &mut dd);
            assert_eq!(log.borrow().clips, vec![(0.0, 720.0, 0.0, 576.0)]);
            assert_eq!(
                ((*dd.dev).clip_left, (*dd.dev).clip_right, (*dd.dev).clip_bottom, (*dd.dev).clip_top),
                (0.0, 720.0, 0.0, 576.0)
            );

            log.borrow_mut().clips.clear();
            GESetClip(f64::NAN, 10.0, 500.0, f64::NAN, &mut dd);
            let (cx0, cx1, cy0, cy1) = log.borrow().clips[0];
            assert!(cx0.is_nan(), "x1 NaN must propagate");
            assert_eq!(cx1, 500.0);
            assert_eq!(cy0, 10.0);
            assert!(cy1.is_nan(), "y2 NaN must propagate");
            assert!((*dd.dev).clip_left.is_nan());
            assert!((*dd.dev).clip_right.is_nan());
            assert!((*dd.dev).clip_bottom.is_nan());
            assert!((*dd.dev).clip_top.is_nan());
        }

        // Inverted-Y device: y1=+Inf clamps to bottom=576, y2=-Inf clamps to top=0, NaN propagates.
        let log_inv = RefCell::new(MockLog::default());
        let (mut dev_inv, mut dd_inv) = make_mock_device(&log_inv, 0.0, 720.0, 576.0, 0.0);
        dd_inv.dev = &mut dev_inv;
        // SAFETY: valid mock device.
        unsafe {
            GESetClip(f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, &mut dd_inv);
            assert_eq!(log_inv.borrow().clips, vec![(0.0, 720.0, 576.0, 0.0)]);
            assert_eq!(
                ((*dd_inv.dev).clip_left, (*dd_inv.dev).clip_right, (*dd_inv.dev).clip_bottom, (*dd_inv.dev).clip_top,),
                (0.0, 720.0, 0.0, 576.0)
            );

            log_inv.borrow_mut().clips.clear();
            GESetClip(10.0, f64::NAN, 500.0, 100.0, &mut dd_inv);
            let (cx0, cx1, cy0, cy1) = log_inv.borrow().clips[0];
            assert_eq!((cx0, cx1, cy1), (10.0, 500.0, 100.0));
            assert!(cy0.is_nan(), "inverted-Y y1 NaN must propagate");
            assert!((*dd_inv.dev).clip_bottom.is_nan());
            assert!((*dd_inv.dev).clip_top.is_nan());
        }
    }

    #[test]
    fn getext_and_gestrwidth_latin1_and_symbol_reencoding() {
        with_test_isolate(true, || {
            let log = RefCell::new(MockLog::default());
            let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
            dd.dev = &mut dev;

            // 1. CE_LATIN1 -> CE_UTF8 in GEStrWidth (single-line & multi-line) and GEText
            let gc = make_gc(12.0);
            let latin1_single = CString::new(b"caf\xE9".as_slice()).unwrap();
            let latin1_multi = CString::new(b"a\ncaf\xE9".as_slice()).unwrap();
            // SAFETY: valid mock device and CStrings inside test isolate.
            unsafe {
                let v0 = vmaxget();
                let w1 = GEStrWidth(latin1_single.as_ptr(), CE_LATIN1, &gc, &mut dd);
                assert_close(w1, 40.0, "latin1 single-line UTF-8 char width");
                let w2 = GEStrWidth(latin1_multi.as_ptr(), CE_LATIN1, &gc, &mut dd);
                assert_close(w2, 40.0, "latin1 multi-line UTF-8 max width");

                (*dd.dev).can_h_adj = 0;
                GEText(200.0, 300.0, latin1_single.as_ptr(), CE_LATIN1, 0.5, 0.0, 0.0, &gc, &mut dd);
                assert_eq!(vmaxget(), v0, "vmax must be restored after re-encoded GEStrWidth/GEText");
            }
            {
                let borrowed = log.borrow();
                assert_eq!(borrowed.widths[0], ("café".as_bytes().to_vec(), true));
                assert_eq!(borrowed.widths[1], (b"a".to_vec(), true));
                assert_eq!(borrowed.widths[2], ("café".as_bytes().to_vec(), true));
                assert_eq!(borrowed.texts.len(), 1);
                assert_eq!(borrowed.texts[0].2, "café");
                assert!(borrowed.texts[0].5, "latin1 converted to UTF-8 uses text_utf8");
                // can_h_adj=0 shifts x by -0.5 * width(40) = -20
                assert_close(borrowed.texts[0].0, 180.0, "latin1 GEText horizontal offset uses UTF-8 width");
            }

            // 2. CE_SYMBOL -> CE_UTF8 when want_symbol_utf8 == 1 (fontface == 5)
            log.borrow_mut().texts.clear();
            log.borrow_mut().widths.clear();
            let mut gc_sym = make_gc(12.0);
            gc_sym.fontface = 5;
            let sym = CString::new("abp").unwrap(); // Adobe Symbol: α (U+03B1), β (U+03B2), π (U+03C0)
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                (*dd.dev).want_symbol_utf8 = 1;
                (*dd.dev).can_h_adj = 0;
                let ws = GEStrWidth(sym.as_ptr(), CE_SYMBOL, &gc_sym, &mut dd);
                assert_close(ws, 30.0, "symbol->UTF-8 width (3 Greek chars)");
                GEText(200.0, 300.0, sym.as_ptr(), CE_SYMBOL, 0.5, 0.0, 0.0, &gc_sym, &mut dd);
            }
            {
                let borrowed = log.borrow();
                assert_eq!(borrowed.widths[0], ("αβπ".as_bytes().to_vec(), true));
                // Nested GEStrWidth inside GEText must NOT double-convert "αβπ"
                assert_eq!(borrowed.widths[1], ("αβπ".as_bytes().to_vec(), true));
                assert_eq!(borrowed.texts.len(), 1);
                assert_eq!(borrowed.texts[0].2, "αβπ");
                assert!(borrowed.texts[0].5, "symbol with want_symbol_utf8=1 uses text_utf8");
                assert_close(borrowed.texts[0].0, 185.0, "symbol GEText uses 3-char width (30)");
            }

            // 3. CE_SYMBOL with want_symbol_utf8 == 0 stays raw CE_SYMBOL via dev->str_width / dev->text
            log.borrow_mut().texts.clear();
            log.borrow_mut().widths.clear();
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                (*dd.dev).want_symbol_utf8 = 0;
                let ws_raw = GEStrWidth(sym.as_ptr(), CE_SYMBOL, &gc_sym, &mut dd);
                assert_close(ws_raw, 30.0, "raw symbol width");
                GEText(200.0, 300.0, sym.as_ptr(), CE_SYMBOL, 0.5, 0.0, 0.0, &gc_sym, &mut dd);
            }
            {
                let borrowed = log.borrow();
                assert_eq!(borrowed.widths[0], (b"abp".to_vec(), false));
                assert_eq!(borrowed.texts.len(), 1);
                assert_eq!(borrowed.texts[0].2, "abp");
                assert!(!borrowed.texts[0].5, "raw symbol uses non-UTF8 text");
            }

            // 4. CE_SYMBOL with want_symbol_utf8 == NA_LOGICAL treats input as Latin-1 -> UTF-8 in GEText
            log.borrow_mut().texts.clear();
            let sym_latin1 = CString::new(b"\xE9".as_slice()).unwrap();
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                (*dd.dev).want_symbol_utf8 = robigo_heap::NA_LOGICAL;
                GEText(200.0, 300.0, sym_latin1.as_ptr(), CE_SYMBOL, 0.5, 0.0, 0.0, &gc_sym, &mut dd);
            }
            assert_eq!(log.borrow().texts.len(), 1);
            assert_eq!(log.borrow().texts[0].2, "é");
            assert!(log.borrow().texts[0].5);
        });
    }

    #[test]
    fn getext_trailing_newline_multiline_branches_and_long_lines() {
        with_test_isolate(true, || {
            let gc = make_gc(12.0);
            let step = 1.2 * 1.0 * 14.4; // 17.28
            let asc = 6.3;

            let log = RefCell::new(MockLog::default());
            let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
            dd.dev = &mut dev;

            // 1. Trailing newline "a\n" draws 2 lines: "a" and ""
            let trailing = CString::new("a\n").unwrap();
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, trailing.as_ptr(), CE_UTF8, 0.5, 0.5, 0.0, &gc, &mut dd);
            }
            {
                let texts = &log.borrow().texts;
                assert_eq!(texts.len(), 2);
                assert_eq!(texts[0].2, "a");
                assert_eq!(texts[1].2, "");
                // n=2, yc=0.5 => yoff = +0.5*step for i=0, -0.5*step for i=1
                assert_close(texts[0].1, 300.0 + 0.5 * step - 0.5 * asc, "trailing newline line 0");
                assert_close(texts[1].1, 300.0 - 0.5 * step - 0.5 * asc, "trailing newline line 1");
            }

            // 2. Multi-line with xc=0, yc=0 (bottom-aligned, skips xc!=0 || yc!=0 adjustment) and yc=1 (top-aligned)
            log.borrow_mut().texts.clear();
            let two = CString::new("top\nbot").unwrap();
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                GEText(200.0, 300.0, two.as_ptr(), CE_UTF8, 0.0, 0.0, 0.0, &gc, &mut dd);
                GEText(200.0, 300.0, two.as_ptr(), CE_UTF8, 0.5, 1.0, 0.0, &gc, &mut dd);
            }
            {
                let texts = &log.borrow().texts;
                assert_eq!(texts.len(), 4);
                // xc=0, yc=0: line 0 at y+step, line 1 at y, hadj=0
                assert_close(texts[0].1, 300.0 + step, "multiline yc=0 line 0");
                assert_close(texts[1].1, 300.0, "multiline yc=0 line 1");
                assert_close(texts[0].4, 0.0, "multiline xc=0 yc=0 hadj");
                // yc=1: line 0 yoff=0 -> y - asc; line 1 yoff=-step -> y - step - asc
                assert_close(texts[2].1, 300.0 - asc, "multiline yc=1 line 0");
                assert_close(texts[3].1, 300.0 - step - asc, "multiline yc=1 line 1");
            }

            // 3. Long lines (> 4096 bytes) must NOT truncate in GEStrWidth or GEText
            log.borrow_mut().texts.clear();
            let long_a = "x".repeat(5000);
            let long_b = "y".repeat(5000);
            let long_multi = CString::new(format!("{long_a}\n{long_b}")).unwrap();
            // SAFETY: valid mock device and CString inside test isolate.
            unsafe {
                let v0 = vmaxget();
                let w = GEStrWidth(long_multi.as_ptr(), CE_UTF8, &gc, &mut dd);
                assert_close(w, 50_000.0, "5000-char line width without 4096-byte truncation");
                (*dd.dev).device_clip = 1;
                GEText(200.0, 300.0, long_multi.as_ptr(), CE_UTF8, 0.0, 0.0, 0.0, &gc, &mut dd);
                assert_eq!(vmaxget(), v0, "vmax restored after 5000-byte multi-line R_alloc");
            }
            {
                let texts = &log.borrow().texts;
                assert_eq!(texts.len(), 2);
                assert_eq!(texts[0].2.len(), 5000);
                assert_eq!(texts[1].2.len(), 5000);
                assert_eq!(texts[0].2, long_a);
                assert_eq!(texts[1].2, long_b);
            }
        });
    }

    #[test]
    fn getext_and_gestrwidth_c_locale_utf8_to_latin1_and_longjmp_safety() {
        // 1. C/POSIX locale (!loc.utf8): CE_UTF8 -> CE_NATIVE substitutes non-ASCII bytes with '.',
        //    and CE_NATIVE -> CE_UTF8 substitutes non-ASCII bytes with '.', matching sysutils.rs:Rf_reEnc.
        with_test_isolate(false, || {
            let log = RefCell::new(MockLog::default());
            let (mut dev, mut dd) = make_mock_device(&log, 0.0, 720.0, 0.0, 576.0);
            dd.dev = &mut dev;
            let gc = make_gc(12.0);
            let utf8_str = CString::new("café").unwrap(); // 2-byte UTF-8 'é' -> ".." with subst=2
            let native_bytes = CString::new(b"caf\xE9".as_slice()).unwrap(); // 1 byte 0xE9 -> "." with subst=2

            // SAFETY: valid mock device and CStrings inside C-locale test isolate.
            unsafe {
                // Non-UTF-8 device (has_text_utf8=0 -> enc2=CE_NATIVE): CE_UTF8 -> CE_NATIVE -> "caf.."
                (*dd.dev).has_text_utf8 = 0;
                let w = GEStrWidth(utf8_str.as_ptr(), CE_UTF8, &gc, &mut dd);
                assert_close(w, 50.0, "C-locale CE_UTF8->CE_NATIVE width (5 bytes: caf..)");
                GEText(200.0, 300.0, utf8_str.as_ptr(), CE_UTF8, 0.0, 0.0, 0.0, &gc, &mut dd);

                // UTF-8 device (has_text_utf8=1 -> enc2=CE_UTF8): CE_NATIVE -> CE_UTF8 -> "caf."
                (*dd.dev).has_text_utf8 = 1;
                let w2 = GEStrWidth(native_bytes.as_ptr(), CE_NATIVE, &gc, &mut dd);
                assert_close(w2, 40.0, "C-locale CE_NATIVE->CE_UTF8 width (4 chars: caf.)");
                GEText(200.0, 300.0, native_bytes.as_ptr(), CE_NATIVE, 0.0, 0.0, 0.0, &gc, &mut dd);

                // Direct Rf_reEnc CE_UTF8 -> CE_LATIN1 (subst=2): 'é' -> 0xE9, 3-byte '€' -> "..."
                let vmax = vmaxget();
                let mixed = CString::new("café€").unwrap();
                let out_ptr = Rf_reEnc(mixed.as_ptr(), CE_UTF8, CE_LATIN1, 2);
                assert_eq!(CStr::from_ptr(out_ptr).to_bytes(), b"caf\xE9...");
                vmaxset(vmax);
            }
            let borrowed = log.borrow();
            // widths[0] = direct GEStrWidth, widths[1] = GEText -> clip_text_code (xc=yc=0 -> w=NaN),
            // widths[2] = direct GEStrWidth, widths[3] = GEText -> clip_text_code.
            assert_eq!(borrowed.widths[0], (b"caf..".to_vec(), false));
            assert_eq!(borrowed.widths[1], (b"caf..".to_vec(), false));
            assert_eq!(borrowed.texts[0].2, "caf..");
            assert!(!borrowed.texts[0].5);
            assert_eq!(borrowed.widths[2], (b"caf.".to_vec(), true));
            assert_eq!(borrowed.widths[3], (b"caf.".to_vec(), true));
            assert_eq!(borrowed.texts[1].2, "caf.");
            assert!(borrowed.texts[1].5);
        });

        // 2. Longjmp safety: a C device callback raising Rf_error inside multi-line re-encoded GEText
        //    unwinds cleanly with zero Drop values on the GEText frame.
        unsafe extern "C" fn mock_text_error(
            _x: c_double,
            _y: c_double,
            _str_ptr: *const c_char,
            _rot: c_double,
            _hadj: c_double,
            _gc: *const RGeGcontext,
            _dev: *mut DevDesc,
        ) {
            // SAFETY: diverges via R error longjmp to `with_test_isolate_res`'s `call_c` landing.
            unsafe { crate::errors::robigo_rtapi_error(c"mock device text error".as_ptr()) };
        }
        let log_err = RefCell::new(MockLog::default());
        let (mut dev_err, mut dd_err) = make_mock_device(&log_err, 0.0, 720.0, 0.0, 576.0);
        dev_err.text_utf8 = Some(mock_text_error);
        dd_err.dev = &mut dev_err;
        let gc_err = make_gc(12.0);
        let multi_latin1 = CString::new(b"caf\xE9\nline2".as_slice()).unwrap();
        let multi_ptr = multi_latin1.as_ptr();
        let gc_ptr = &raw const gc_err;
        let dd_ptr = &raw mut dd_err;
        let res = with_test_isolate_res(true, move || {
            // SAFETY: pointers outlive `with_test_isolate_res`; closure holds only Copy pointers across longjmp.
            unsafe {
                GEText(200.0, 300.0, multi_ptr, CE_LATIN1, 0.5, 0.5, 0.0, gc_ptr, dd_ptr);
            }
        });
        assert!(res.is_err(), "device callback Rf_error must unwind cleanly through GEText");
    }
}
