//! Pure-Rust port of GNU R 4.6.2's `grid/src/state.c` plus per-isolate state
//! stored in `Cx::ext` (zero `static mut` / `thread_local!`, 100% moving-GC safe).

use super::gpar::{gcontext_from_gpar, init_gpar};
use super::grid::{get_device, get_device_size};
use super::util::{
    alloc_list_vec, alloc_real, call_grid_fn, get_grid_var, int0, is_null, lgl0, mk_string, r_len, real0, scalar_int,
    scalar_logical, scalar_real, set_real_elt, set_vec_elt, shared_logical, vec_elt,
};
use super::viewport::init_vp;
use crate::graphics::abi::{
    GE_CHECK_PLOT, GE_COPY_STATE, GE_FINALISE_STATE, GE_INIT_STATE, GE_RESTORE_SNAPSHOT_STATE, GE_RESTORE_STATE,
    GE_SAVE_SNAPSHOT_STATE, GE_SAVE_STATE, GE_SCALE_PS, GEDevDesc, RGeGcontext,
};
use crate::graphics::{GENewPage, GEdirtyDevice, current_device_impl};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Global, RResult, Ref, Root, Scope, Sexp};
use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_void};

pub(crate) const GSS_DEVSIZE: usize = 0;
pub(crate) const GSS_CURRLOC: usize = 1;
pub(crate) const GSS_DL: usize = 2;
pub(crate) const GSS_DLINDEX: usize = 3;
pub(crate) const GSS_DLON: usize = 4;
pub(crate) const GSS_GPAR: usize = 5;
pub(crate) const GSS_GPSAVED: usize = 6;
pub(crate) const GSS_VP: usize = 7;
pub(crate) const GSS_GLOBALINDEX: usize = 8;
pub(crate) const GSS_GRIDDEVICE: usize = 9;
pub(crate) const GSS_PREVLOC: usize = 10;
pub(crate) const GSS_ENGINEDLON: usize = 11;
pub(crate) const GSS_CURRGROB: usize = 12;
pub(crate) const GSS_ENGINERECORDING: usize = 13;
// GSS_ASK = 14 unused in R >= 2.7.0
pub(crate) const GSS_SCALE: usize = 15;
pub(crate) const GSS_RESOLVINGPATH: usize = 16;
pub(crate) const GSS_GROUPS: usize = 17;

/// Per-isolate state for `grid`, installed lazily in `Cx::ext`.
pub(crate) struct GridIsolateState {
    eval_env: RefCell<Option<Global>>,
    register_index: Cell<c_int>,
    /// GC-tracked `Global` roots for each device's `gridSystemState` (indexed by `.GRID.STATE` slot).
    device_states: RefCell<Vec<Option<Global>>>,
}

impl GridIsolateState {
    fn new() -> Self {
        let mut device_states = Vec::with_capacity(64);
        for _ in 0..64 {
            device_states.push(None);
        }
        Self { eval_env: RefCell::new(None), register_index: Cell::new(-1), device_states: RefCell::new(device_states) }
    }
}

struct GridSlot(Box<GridIsolateState>);

fn ensure_slot(cx: &mut Cx) {
    if cx.ext::<GridSlot>().is_none() {
        cx.set_ext(GridSlot(Box::new(GridIsolateState::new())));
    }
}

fn slot(cx: &Cx) -> &GridIsolateState {
    &cx.ext::<GridSlot>().expect("grid: isolate state not initialized").0
}

pub(crate) fn set_grid_eval_env(cx: &mut Cx, env: Root<'_>) {
    ensure_slot(cx);
    let r = env.bind(cx);
    let g = cx.global(r);
    let old = slot(cx).eval_env.borrow_mut().replace(g);
    if let Some(prev) = old {
        cx.release_global(prev);
    }
}

pub(crate) fn grid_eval_env<'s>(cx: &mut Cx, s: Scope<'s>) -> RResult<Root<'s>> {
    ensure_slot(cx);
    let r = {
        let env_opt = slot(cx).eval_env.borrow();
        env_opt.as_ref().map(|g| g.bind(cx))
    };
    let Some(r) = r else {
        return Err(cx.error("grid has not been initialized"));
    };
    Ok(s.root(cx, r))
}

pub(crate) fn grid_register_index(cx: &Cx) -> c_int {
    cx.ext::<GridSlot>().map_or(-1, |s| s.0.register_index.get())
}

pub(crate) fn set_grid_register_index(cx: &mut Cx, idx: c_int) {
    ensure_slot(cx);
    slot(cx).register_index.set(idx);
}

/// Retrieve the `gridSystemState` `VECSXP` for `dd`, rooted in `s`.
pub(crate) fn grid_state_vec<'s>(cx: &Cx, s: Scope<'s>, dd: *mut GEDevDesc) -> Root<'s> {
    let reg = grid_register_index(cx);
    if dd.is_null() || reg < 0 {
        return s.root(cx, cx.nil());
    }
    // SAFETY: `dd` is a live GEDevDesc and `reg` is our registered system index.
    let tag = unsafe {
        let sd = (*dd).gesd[reg as usize];
        if sd.is_null() { 0 } else { (*sd).system_specific as usize }
    };
    if tag == 0 {
        return s.root(cx, cx.nil());
    }
    let idx = tag - 1;
    let r = {
        let states = slot(cx).device_states.borrow();
        states.get(idx).and_then(|o| o.as_ref()).map_or_else(|| cx.nil(), |g| g.bind(cx))
    };
    s.root(cx, r)
}

// R: grid/src/state.c:gridStateElement
pub(crate) fn grid_state_element<'s>(cx: &Cx, s: Scope<'s>, dd: *mut GEDevDesc, element_index: usize) -> Root<'s> {
    let gsd = grid_state_vec(cx, s, dd);
    vec_elt(cx, s, gsd, element_index)
}

// R: grid/src/state.c:setGridStateElement
pub(crate) fn set_grid_state_element(cx: &mut Cx, dd: *mut GEDevDesc, element_index: usize, value: Root<'_>) {
    let reg = grid_register_index(cx);
    if dd.is_null() || reg < 0 {
        return;
    }
    // SAFETY: `dd` is a live GEDevDesc.
    let tag = unsafe {
        let sd = (*dd).gesd[reg as usize];
        if sd.is_null() { 0 } else { (*sd).system_specific as usize }
    };
    if tag == 0 {
        return;
    }
    let idx = tag - 1;
    let _: RResult<()> = cx.scope(|cx, s| {
        let gsd_ref = {
            let states = slot(cx).device_states.borrow();
            states.get(idx).and_then(|o| o.as_ref()).map(|g| g.bind(cx))
        };
        if let Some(gsd) = gsd_ref {
            let gsd_root = s.root(cx, gsd);
            let _ = cx.set_vector_elt_shared(gsd_root, element_index, value);
        }
        Ok(())
    });
}

// R: grid/src/state.c:L_setGridState
#[cold]
pub(crate) fn l_set_grid_state(cx: &mut Cx, _s: Scope<'_>, element_index: Root<'_>, value: Root<'_>) -> RResult<Sexp> {
    let dd = get_device(cx)?;
    let idx = int0(cx, element_index) as usize;
    set_grid_state_element(cx, dd, idx, value);
    Ok(cx.nil().sexp())
}

// R: grid/src/state.c:initDL
pub(crate) fn init_dl(cx: &mut Cx, s: Scope<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    let vp = grid_state_element(cx, s, dd, GSS_VP);
    let dl = alloc_list_vec(cx, s, 100)?;
    set_vec_elt(cx, dl, 0, vp);
    set_grid_state_element(cx, dd, GSS_DL, dl);
    let dlindex = scalar_int(cx, s, 1)?;
    set_grid_state_element(cx, dd, GSS_DLINDEX, dlindex);
    Ok(())
}

// R: grid/src/state.c:initOtherState
fn init_other_state(cx: &mut Cx, s: Scope<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    let currloc = grid_state_element(cx, s, dd, GSS_CURRLOC);
    set_real_elt(cx, currloc, 0, robigo_heap::NA_REAL);
    set_real_elt(cx, currloc, 1, robigo_heap::NA_REAL);
    let prevloc = grid_state_element(cx, s, dd, GSS_PREVLOC);
    set_real_elt(cx, prevloc, 0, robigo_heap::NA_REAL);
    set_real_elt(cx, prevloc, 1, robigo_heap::NA_REAL);
    let nil = s.root(cx, cx.nil());
    set_grid_state_element(cx, dd, GSS_CURRGROB, nil);
    // (GNU R stores FALSE into the element's payload; the element is
    // ScalarLogical's shared FALSE, which robigo does not write: the same
    // value, replaced)
    let recording = shared_logical(cx, s, false)?;
    set_grid_state_element(cx, dd, GSS_ENGINERECORDING, recording);
    let nil_sexp = cx.nil().sexp();
    super::util::with_c_device(cx, move || {
        // SAFETY: live GEDevDesc / DevDesc.
        unsafe {
            let dev = (*dd).dev;
            if !dev.is_null() {
                if let Some(f) = (*dev).release_pattern {
                    f(nil_sexp, dev);
                }
                if let Some(f) = (*dev).release_clip_path {
                    f(nil_sexp, dev);
                }
                if let Some(f) = (*dev).release_mask {
                    f(nil_sexp, dev);
                }
            }
        }
    })?;
    Ok(())
}

// R: grid/src/state.c:fillGridSystemState
fn fill_grid_system_state(cx: &mut Cx, s: Scope<'_>, state: Root<'_>, dd: *mut GEDevDesc) -> RResult<()> {
    let devsize = alloc_real(cx, s, 2)?;
    set_real_elt(cx, devsize, 0, 0.0);
    set_real_elt(cx, devsize, 1, 0.0);
    set_vec_elt(cx, state, GSS_DEVSIZE, devsize);

    let currloc = alloc_real(cx, s, 2)?;
    set_real_elt(cx, currloc, 0, robigo_heap::NA_REAL);
    set_real_elt(cx, currloc, 1, robigo_heap::NA_REAL);
    set_vec_elt(cx, state, GSS_CURRLOC, currloc);

    let prevloc = alloc_real(cx, s, 2)?;
    set_real_elt(cx, prevloc, 0, robigo_heap::NA_REAL);
    set_real_elt(cx, prevloc, 1, robigo_heap::NA_REAL);
    set_vec_elt(cx, state, GSS_PREVLOC, prevloc);

    let t1 = shared_logical(cx, s, true)?;
    set_vec_elt(cx, state, GSS_DLON, t1);
    let t2 = shared_logical(cx, s, true)?;
    set_vec_elt(cx, state, GSS_ENGINEDLON, t2);
    let nil = s.root(cx, cx.nil());
    set_vec_elt(cx, state, GSS_CURRGROB, nil);
    let f1 = shared_logical(cx, s, false)?;
    set_vec_elt(cx, state, GSS_ENGINERECORDING, f1);

    init_gpar(cx, s, dd)?;
    set_vec_elt(cx, state, GSS_GPSAVED, nil);
    let f2 = shared_logical(cx, s, false)?;
    set_vec_elt(cx, state, GSS_GRIDDEVICE, f2);
    let sc = scalar_real(cx, s, 1.0)?;
    set_vec_elt(cx, state, GSS_SCALE, sc);
    let f3 = shared_logical(cx, s, false)?;
    set_vec_elt(cx, state, GSS_RESOLVINGPATH, f3);
    set_vec_elt(cx, state, GSS_GROUPS, nil);
    Ok(())
}

// R: grid/src/state.c:findStateSlot
fn find_state_slot(cx: &mut Cx, s: Scope<'_>) -> RResult<usize> {
    let globalstate = get_grid_var(cx, s, b".GRID.STATE")?;
    let n = r_len(cx, globalstate);
    for i in 0..n {
        if vec_elt(cx, s, globalstate, i).bind(cx).sexptype() == NILSXP {
            return Ok(i);
        }
    }
    Err(cx.error("unable to store 'grid' state.  Too many devices open?"))
}

// R: grid/src/state.c:globaliseState
fn globalise_state(cx: &mut Cx, s: Scope<'_>, state: Root<'_>) -> RResult<usize> {
    let idx = find_state_slot(cx, s)?;
    let globalstate = get_grid_var(cx, s, b".GRID.STATE")?;
    let indexsxp = scalar_int(cx, s, idx as i32)?;
    set_vec_elt(cx, state, GSS_GLOBALINDEX, indexsxp);
    set_vec_elt(cx, globalstate, idx, state);
    let g = cx.global(state.bind(cx));
    let old = {
        let mut states = slot(cx).device_states.borrow_mut();
        if idx >= states.len() {
            states.resize_with(idx + 1, || None);
        }
        states[idx].replace(g)
    };
    if let Some(prev) = old {
        cx.release_global(prev);
    }
    Ok(idx)
}

// R: grid/src/state.c:deglobaliseState
fn deglobalise_state(cx: &mut Cx, s: Scope<'_>, idx: usize) -> RResult<()> {
    let globalstate = get_grid_var(cx, s, b".GRID.STATE")?;
    let nil = s.root(cx, cx.nil());
    if idx < r_len(cx, globalstate) {
        set_vec_elt(cx, globalstate, idx, nil);
    }
    let old = {
        let mut states = slot(cx).device_states.borrow_mut();
        if idx < states.len() { states[idx].take() } else { None }
    };
    if let Some(g) = old {
        cx.release_global(g);
    }
    Ok(())
}

// R: grid/src/state.c:gridCallback
pub(crate) fn grid_callback_impl(
    cx: &mut Cx,
    s: Scope<'_>,
    task: c_int,
    dd: *mut GEDevDesc,
    data: Root<'_>,
) -> RResult<Sexp> {
    let reg = grid_register_index(cx);
    let mut result = cx.nil().sexp();
    match task {
        GE_INIT_STATE => {
            let grid_state = alloc_list_vec(cx, s, 18)?;
            let idx = globalise_state(cx, s, grid_state)?;
            // Store (idx + 1) as a non-null tag in sd->systemSpecific (never a raw Sexp!)
            // SAFETY: live GEDevDesc and registered system index.
            unsafe {
                let sd = (*dd).gesd[reg as usize];
                if !sd.is_null() {
                    (*sd).system_specific = (idx + 1) as *mut c_void;
                }
            }
            fill_grid_system_state(cx, s, grid_state, dd)?;
            // Indicate success with R_BlankString
            let blank = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.mk_char(b"", Encoding::Native)?.into())))?;
            result = blank.bind(cx).sexp();
        }
        GE_FINALISE_STATE => {
            // SAFETY: live GEDevDesc and registered system index.
            let tag = unsafe {
                let sd = (*dd).gesd[reg as usize];
                if sd.is_null() {
                    0
                } else {
                    let t = (*sd).system_specific as usize;
                    (*sd).system_specific = std::ptr::null_mut();
                    t
                }
            };
            if tag > 0 {
                let _ = deglobalise_state(cx, s, tag - 1);
            }
        }
        GE_SAVE_STATE => {}
        GE_RESTORE_STATE => {
            let (dw, dh) = get_device_size(cx, dd)?;
            let devsize = alloc_real(cx, s, 2)?;
            set_real_elt(cx, devsize, 0, dw);
            set_real_elt(cx, devsize, 1, dh);
            set_grid_state_element(cx, dd, GSS_DEVSIZE, devsize);

            if lgl0(cx, grid_state_element(cx, s, dd, GSS_GRIDDEVICE)) {
                if lgl0(cx, grid_state_element(cx, s, dd, GSS_ENGINEDLON)) {
                    if !is_null(cx, data) {
                        let mut newpage = true;
                        let first_elt = data.bind(cx).as_cons().map(|p| p.car());
                        if let Some(fe) = first_elt
                            && let Some(fe_pair) = fe.as_cons()
                            && let Some(args_pair) = fe_pair.cdr().as_cons()
                            && let Some(car_args_pair) = args_pair.car().as_cons()
                        {
                            let sym_obj = car_args_pair.car();
                            if let Some(v) = sym_obj.as_vector::<Ref<'_>>()
                                && !v.is_empty()
                            {
                                let name = v.get(0);
                                if let Some(sv) = name.as_vector::<Char<'_>>()
                                    && !sv.is_empty()
                                {
                                    let b = sv.get(0).bytes();
                                    if b == b"C_par" || b == b"C_plot_new" {
                                        newpage = false;
                                    }
                                }
                            }
                        }
                        if newpage {
                            let currentgp = grid_state_element(cx, s, dd, GSS_GPAR);
                            let mut gc = RGeGcontext::zeroed();
                            gcontext_from_gpar(cx, s, currentgp, 0, &mut gc, dd)?;
                            let gc_ptr: *const RGeGcontext = &gc;
                            super::util::with_c_device(cx, move || {
                                // SAFETY: live GEDevDesc and RGeGcontext.
                                unsafe { GENewPage(gc_ptr, dd) };
                            })?;
                        }
                    }
                    init_gpar(cx, s, dd)?;
                    let f = shared_logical(cx, s, false)?;
                    set_grid_state_element(cx, dd, GSS_RESOLVINGPATH, f);
                    init_vp(cx, s, dd)?;
                    init_other_state(cx, s, dd)?;
                } else {
                    let _ = call_grid_fn(cx, s, b"draw.all", &[])?;
                }
            }
        }
        GE_COPY_STATE => {
            let dl = grid_state_element(cx, s, dd, GSS_DL);
            if !is_null(cx, dl) {
                let dl_index = int0(cx, grid_state_element(cx, s, dd, GSS_DLINDEX));
                if dl_index > 0 {
                    let curdd = current_device_impl(cx)?;
                    let t = scalar_logical(cx, s, true)?;
                    set_grid_state_element(cx, curdd, GSS_GRIDDEVICE, t);
                    // SAFETY: live GEDevDesc.
                    unsafe { GEdirtyDevice(curdd) };
                    set_grid_state_element(cx, curdd, GSS_DL, dl);
                    let dli = grid_state_element(cx, s, dd, GSS_DLINDEX);
                    set_grid_state_element(cx, curdd, GSS_DLINDEX, dli);
                }
            }
        }
        GE_CHECK_PLOT => {
            let valid = scalar_logical(cx, s, true)?;
            result = valid.bind(cx).sexp();
        }
        GE_SAVE_SNAPSHOT_STATE => {
            let res = alloc_list_vec(cx, s, 2)?;
            let dl = grid_state_element(cx, s, dd, GSS_DL);
            let dli = grid_state_element(cx, s, dd, GSS_DLINDEX);
            set_vec_elt(cx, res, 0, dl);
            set_vec_elt(cx, res, 1, dli);
            let pkg = mk_string(cx, s, b"grid")?;
            robigo_rtbuiltins::attrib::set::set_attrib(cx, res, b"pkgName", pkg)?;
            result = res.bind(cx).sexp();
        }
        GE_RESTORE_SNAPSHOT_STATE => {
            let n_state = r_len(cx, data).saturating_sub(1);
            let snap_ver = s.root(
                cx,
                robigo_rtbuiltins::attrib::get_value(data.bind(cx), b"engineVersion").unwrap_or_else(|| cx.nil()),
            );
            let mut found = s.root(cx, cx.nil());
            if is_null(cx, snap_ver) {
                if n_state > 0 {
                    found = vec_elt(cx, s, data, n_state.min(2));
                }
            } else {
                for i in 0..n_state {
                    let st = vec_elt(cx, s, data, i + 1);
                    let pkg = robigo_rtbuiltins::attrib::get_value(st.bind(cx), b"pkgName");
                    if let Some(p) = pkg
                        && let Some(sv) = p.as_vector::<Char<'_>>()
                        && !sv.is_empty()
                        && sv.get(0).bytes() == b"grid"
                    {
                        found = st;
                    }
                }
            }
            if !is_null(cx, found) && !is_null(cx, vec_elt(cx, s, found, 0)) {
                let dl_index = int0(cx, vec_elt(cx, s, found, 1));
                if dl_index > 1 {
                    if !lgl0(cx, grid_state_element(cx, s, dd, GSS_GRIDDEVICE)) {
                        let t = scalar_logical(cx, s, true)?;
                        set_grid_state_element(cx, dd, GSS_GRIDDEVICE, t);
                    }
                    // SAFETY: live GEDevDesc.
                    unsafe { GEdirtyDevice(dd) };
                    let dl = vec_elt(cx, s, found, 0);
                    let dli = vec_elt(cx, s, found, 1);
                    set_grid_state_element(cx, dd, GSS_DL, dl);
                    set_grid_state_element(cx, dd, GSS_DLINDEX, dli);
                }
            }
        }
        GE_SCALE_PS => {
            let cur = real0(cx, grid_state_element(cx, s, dd, GSS_SCALE));
            let factor = real0(cx, data);
            let sc = scalar_real(cx, s, cur * factor)?;
            set_grid_state_element(cx, dd, GSS_SCALE, sc);
        }
        _ => {}
    }
    Ok(result)
}

#[allow(dead_code)]
mod callback_entry {
    use super::*;
    crate::entry! {
        [3] fn robigo_rtapi_grid_callback(task: c_int, dd: *mut c_void, data: Sexp) -> Sexp => |cx, s| {
            grid_callback_impl(cx, s, task, dd.cast(), data)
        }
    }
}

pub(crate) use callback_entry::robigo_rtapi_grid_callback;

pub(crate) fn grid_callback_fn() -> crate::graphics::abi::GEcallback {
    // SAFETY: `robigo_rtapi_grid_callback` has the exact `GEcallback` ABI (`(c_int, *mut GEDevDesc, Sexp) -> Sexp`).
    unsafe {
        std::mem::transmute::<unsafe extern "C" fn(c_int, *mut c_void, Sexp) -> Sexp, crate::graphics::abi::GEcallback>(
            robigo_rtapi_grid_callback,
        )
    }
}
