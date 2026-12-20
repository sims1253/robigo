//! Per-isolate Graphics Engine state (L6: stored lazily in `Cx::ext`).
//!
//! All mutable graphics state — the device table (`R_MaxDevices = 64`),
//! registered graphics systems (`MAX_GRAPHICS_SYSTEMS = 24`), `baseRegisterIndex`,
//! color function pointers (`Rg_set_col_ptrs`), and GC roots for SEXPs held
//! inside `calloc`'d `GEDevDesc` / `DevDesc` structs — lives here.

use super::abi::{GEDevDesc, GEcallback, MAX_GRAPHICS_SYSTEMS, R_MAX_DEVICES};
use robigo_rtcore::{Cx, Global, Ref, Sexp};
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::{c_char, c_int, c_uint};

pub type FnRgbPar3 = unsafe extern "C" fn(Sexp, c_int, c_uint) -> c_uint;
pub type FnCol2Name = unsafe extern "C" fn(c_uint) -> *const c_char;
pub type FnStr2Col = unsafe extern "C" fn(*const c_char) -> c_uint;
pub type FnSavePalette = unsafe extern "C" fn(c_int) -> Sexp;

/// Per-device metadata & GC roots (so SEXPs stored in C `GEDevDesc`/`DevDesc`
/// stay rooted across GC and under `ROBIGO_GC_MOVE=1`).
pub struct DeviceSlot {
    pub dd: *mut GEDevDesc,
    pub name: String,
    pub filepath: Option<String>,
    /// Rooted SEXPs for this device: display_list, dl_last_elt, saved_snapshot, event_env.
    pub display_list_root: Option<Global>,
    pub dl_last_elt_root: Option<Global>,
    pub saved_snapshot_root: Option<Global>,
    pub event_env_root: Option<Global>,
}

impl DeviceSlot {
    /// Release all `Global` GC roots owned by this device slot.
    pub fn release_roots(self, cx: &mut Cx) {
        for g in [self.display_list_root, self.dl_last_elt_root, self.saved_snapshot_root, self.event_env_root]
            .into_iter()
            .flatten()
        {
            cx.release_global(g);
        }
    }
}

pub struct GraphicsState {
    /// Device slots 0..64; slot 0 is the null device.
    pub devices: RefCell<Vec<Option<DeviceSlot>>>,
    pub num_devices: Cell<c_int>,
    pub current_device: Cell<c_int>,
    /// Registered graphics systems (up to `MAX_GRAPHICS_SYSTEMS`).
    pub systems: RefCell<[Option<GEcallback>; MAX_GRAPHICS_SYSTEMS]>,
    pub num_systems: Cell<c_int>,
    /// Stable address for `baseRegisterIndex` (initialized to -1).
    pub base_register_index: Box<Cell<c_int>>,
    /// True while `replay_display_list` is replaying recorded operations.
    pub replaying: Cell<bool>,
    /// Color callbacks registered by `grDevices::initPalette` via `Rg_set_col_ptrs`.
    pub ptr_rgb_par3: Cell<Option<FnRgbPar3>>,
    pub ptr_col2name: Cell<Option<FnCol2Name>>,
    pub ptr_str2col: Cell<Option<FnStr2Col>>,
    pub ptr_save_palette: Cell<Option<FnSavePalette>>,
}

impl GraphicsState {
    fn new() -> Self {
        let mut devices = Vec::with_capacity(R_MAX_DEVICES);
        for _ in 0..R_MAX_DEVICES {
            devices.push(None);
        }
        Self {
            devices: RefCell::new(devices),
            num_devices: Cell::new(1), // slot 0 = null device
            current_device: Cell::new(0),
            systems: RefCell::new([None; MAX_GRAPHICS_SYSTEMS]),
            num_systems: Cell::new(0),
            base_register_index: Box::new(Cell::new(-1)),
            replaying: Cell::new(false),
            ptr_rgb_par3: Cell::new(None),
            ptr_col2name: Cell::new(None),
            ptr_str2col: Cell::new(None),
            ptr_save_palette: Cell::new(None),
        }
    }
}

/// Lazy per-isolate slot so `GraphicsState` is only allocated on first graphics call
/// (zero startup cost on `--vanilla -e 1`) and accessible from `&Cx` leaves.
struct GraphicsSlot(OnceCell<Box<GraphicsState>>);
robigo_rtcore::impl_rebuilt_ext!(GraphicsSlot);

pub fn install(cx: &mut Cx) {
    cx.set_ext(GraphicsSlot(OnceCell::new()));
    cx.set_ext(robigo_rt::repl::ExitCleanupHook(super::devices::kill_all_devices));
}

/// Returns `true` if the isolate has ever initialized graphics state.
pub fn is_initialized(cx: &Cx) -> bool {
    cx.ext::<GraphicsSlot>().and_then(|s| s.0.get()).is_some()
}

/// Verify `GraphicsState` is either uninitialized or holds only clean
/// post-`R_init_grDevices` / post-`R_init_graphics` state (no open non-null
/// devices, no display list replay, at most `graphics`'s base system callback
/// and `grDevices`'s default color callbacks) so re-running those built-in
/// DLL `init` hooks on warm load restores it identically.
pub fn can_snapshot(cx: &Cx) -> Result<(), &'static str> {
    let Some(gs) = cx.ext::<GraphicsSlot>().and_then(|s| s.0.get()) else {
        return Ok(());
    };
    if gs.replaying.get() {
        return Err("display list replay in progress");
    }
    if gs.num_devices.get() != 1
        || gs.current_device.get() != 0
        || gs.devices.borrow().iter().any(Option::is_some)
    {
        return Err("open graphics device present");
    }
    let has_grdevices = crate::rdynload::has_builtin_dll(cx, "grDevices");
    let has_graphics = crate::rdynload::has_builtin_dll(cx, "graphics");
    let col_ptrs_none = gs.ptr_rgb_par3.get().is_none()
        && gs.ptr_col2name.get().is_none()
        && gs.ptr_str2col.get().is_none()
        && gs.ptr_save_palette.get().is_none();
    let col_ptrs_ok = col_ptrs_none || (has_grdevices && crate::pkgs::grdevices::colors::has_default_col_ptrs(gs));
    if !col_ptrs_ok {
        return Err("custom graphics color callbacks registered");
    }
    let systems = gs.systems.borrow();
    let nsys = gs.num_systems.get();
    let base_idx = gs.base_register_index.get();
    let systems_ok = if nsys == 0 && base_idx == -1 {
        systems.iter().all(Option::is_none)
    } else if nsys == 1 && base_idx == 0 && has_graphics {
        systems[0].is_some_and(crate::pkgs::graphics::is_base_callback)
            && systems[1..].iter().all(Option::is_none)
    } else {
        false
    };
    if !systems_ok {
        return Err("custom graphics systems registered");
    }
    Ok(())
}

/// Get or lazily create the isolate's [`GraphicsState`].
pub fn graphics_state(cx: &Cx) -> &GraphicsState {
    cx.ext::<GraphicsSlot>()
        .expect("robigo-rtapi: graphics::state::install() was not called")
        .0
        .get_or_init(|| Box::new(GraphicsState::new()))
}

/// Root `sexp` in a `Global` slot (if non-null), marking it seen by C.
fn root_sexp(cx: &mut Cx, sexp: Sexp) -> Option<Global> {
    if sexp.is_null() {
        return None;
    }
    // SAFETY: `sexp` is a live object of this isolate.
    unsafe { cx.hand_to_c(sexp) };
    // SAFETY: `sexp` is a live object of this isolate.
    let r = unsafe { Ref::from_sexp(sexp, cx) };
    Some(cx.global(r))
}

/// Update `dd->displayList`, `dd->DLlastElt`, `dd->savedSnapshot`, and `dd->dev->eventEnv`
/// GC roots in the device slot matching `dd`, releasing any replaced `Global` roots.
pub fn sync_device_roots(cx: &mut Cx, dd: *mut GEDevDesc) {
    if dd.is_null() {
        return;
    }
    // SAFETY: `dd` is a live GEDevDesc.
    let (dl, last, snap, ev) = unsafe {
        let ev = if (*dd).dev.is_null() { Sexp::NULL } else { (*(*dd).dev).event_env };
        ((*dd).display_list, (*dd).dl_last_elt, (*dd).saved_snapshot, ev)
    };
    let dl_g = root_sexp(cx, dl);
    let last_g = root_sexp(cx, last);
    let snap_g = root_sexp(cx, snap);
    let ev_g = root_sexp(cx, ev);
    let to_release = {
        let gs = graphics_state(cx);
        let mut devs = gs.devices.borrow_mut();
        let mut old = [dl_g, last_g, snap_g, ev_g];
        for slot in devs.iter_mut().flatten() {
            if slot.dd == dd {
                old = [
                    std::mem::replace(&mut slot.display_list_root, old[0].take()),
                    std::mem::replace(&mut slot.dl_last_elt_root, old[1].take()),
                    std::mem::replace(&mut slot.saved_snapshot_root, old[2].take()),
                    std::mem::replace(&mut slot.event_env_root, old[3].take()),
                ];
                break;
            }
        }
        old
    };
    for g in to_release.into_iter().flatten() {
        cx.release_global(g);
    }
}

/// Find the device index (1..64) for `dd`, or 0 if not found.
pub fn find_device_index(gs: &GraphicsState, dd: *mut GEDevDesc) -> c_int {
    let devs = gs.devices.borrow();
    for (i, slot) in devs.iter().enumerate() {
        if let Some(s) = slot
            && s.dd == dd
        {
            return i as c_int;
        }
    }
    0
}
