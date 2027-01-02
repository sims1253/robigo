use super::abi::{
    DevDesc, GE_FINALISE_STATE, GE_INIT_STATE, GEDevDesc, GESystemDesc, MAX_GRAPHICS_SYSTEMS, R_MAX_DEVICES,
};
use super::engine::init_display_list_impl;
use super::state::{DeviceSlot, find_device_index, graphics_state, sync_device_roots};
use crate::entry;
use robigo_heap::types::*;
use robigo_rtcore::{Cons, Cx, Encoding, RResult, RSym, Ref, Root, Sexp, View};
use std::ffi::{CStr, c_char, c_int, c_void};

fn as_cons(r: Ref<'_>) -> Option<Cons<'_>> {
    match r.view() {
        View::Pairlist(c) | View::Lang(c) | View::Dots(c) => Some(c),
        _ => None,
    }
}

fn call_dev_void(cx: &mut Cx, f: Option<unsafe extern "C" fn(*mut DevDesc)>, dev: *mut DevDesc) -> RResult<()> {
    if let Some(cb) = f {
        // SAFETY: C device callback.
        unsafe { cx.call_c(cb, [dev as usize], 0)? };
    }
    Ok(())
}

fn set_device_var(cx: &mut Cx, val: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let sym = s.root(cx, cx.sym(RSym::Device));
        cx.define_var(sym, val, base)
    })
}

fn set_device_name_var(cx: &mut Cx, name: &str, file: Option<&str>) -> RResult<()> {
    cx.scope(|cx, s| {
        let dev_val = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(name.as_bytes(), Encoding::Native)))?;
        if let Some(fp) = file {
            let fp_val = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(fp.as_bytes(), Encoding::Native)))?;
            robigo_rtbuiltins::attrib::set::set_attrib(cx, dev_val, b"filepath", fp_val)?;
        }
        set_device_var(cx, dev_val)
    })
}

fn read_device_var(cx: &mut Cx) -> RResult<(String, Option<String>)> {
    cx.scope(|cx, s| {
        let base = s.root(cx, cx.base_env());
        let sym = s.root(cx, cx.sym(RSym::Device));
        let val = s.capture(cx, |cx, o| cx.find_var_in_frame3(base, sym, true, o))?;
        let name = {
            let r = val.bind(cx);
            if r.sexp() == cx.unbound().sexp() {
                String::new()
            } else {
                r.as_vector::<robigo_rtcore::Char<'_>>()
                    .filter(|sv| !sv.is_empty())
                    .map(|sv| String::from_utf8_lossy(sv.get(0).bytes()).into_owned())
                    .unwrap_or_default()
            }
        };
        let fp_root = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let r = val.bind(cx);
                if r.sexp() == cx.unbound().sexp() {
                    return Ok(cx.nil());
                }
                Ok(robigo_rtbuiltins::attrib::get_attrib(cx, r, b"filepath")?.unwrap_or_else(|| cx.nil()))
            })
        })?;
        let filepath = fp_root
            .bind(cx)
            .as_vector::<robigo_rtcore::Char<'_>>()
            .filter(|sv| !sv.is_empty())
            .map(|sv| String::from_utf8_lossy(sv.get(0).bytes()).into_owned());
        Ok((name, filepath))
    })
}

fn get_devices_var<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>) -> RResult<Root<'s>> {
    let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b".Devices")?.into())))?;
    let base = s.root(cx, cx.base_env());
    s.capture(cx, |cx, o| cx.find_var_in_frame3(base, sym, true, o))
}

fn rebuild_devices_var(cx: &mut Cx) -> RResult<()> {
    let snapshot: Vec<(String, Option<String>)> = {
        let gs = graphics_state(cx);
        let devs = gs.devices.borrow();
        let max_idx = devs
            .iter()
            .enumerate()
            .rev()
            .find(|(_, s)| s.as_ref().is_some_and(|s| s.active))
            .map(|(i, _)| i)
            .unwrap_or(0);
        let mut out = Vec::with_capacity(max_idx + 1);
        out.push(("null device".to_string(), None));
        for slot in devs.iter().skip(1).take(max_idx) {
            match slot {
                Some(s) if s.active => out.push((s.name.clone(), s.filepath.clone())),
                _ => out.push((String::new(), None)),
            }
        }
        out
    };
    cx.scope(|cx, s| {
        let mut list = s.root(cx, cx.nil());
        for (name, fp) in snapshot.into_iter().rev() {
            let item = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(name.as_bytes(), Encoding::Native)))?;
            if let Some(fp_str) = fp {
                let fp_val =
                    s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(fp_str.as_bytes(), Encoding::Native)))?;
                robigo_rtbuiltins::attrib::set::set_attrib(cx, item, b"filepath", fp_val)?;
            }
            list = s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(item.bind(cx), list.bind(cx))))?;
        }
        let sym_devs = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b".Devices")?.into())))?;
        let base = s.root(cx, cx.base_env());
        cx.define_var(sym_devs, list, base)
    })
}

fn sync_current_device_var(cx: &mut Cx, dev_num: c_int) -> RResult<()> {
    cx.scope(|cx, s| {
        let devs = get_devices_var(cx, s)?;
        let mut cur = devs.bind(cx);
        for _ in 0..dev_num {
            if let Some(p) = as_cons(cur) {
                cur = p.cdr();
            } else {
                break;
            }
        }
        let val = if let Some(p) = as_cons(cur) {
            s.root(cx, p.car())
        } else {
            s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"null device", Encoding::Native)))?
        };
        set_device_var(cx, val)
    })
}

// R: engine.c:GEregisterWithDevice
pub(crate) fn register_with_device(cx: &mut Cx, dd: *mut GEDevDesc) -> RResult<()> {
    let callbacks: Vec<(usize, super::abi::GEcallback)> = {
        let gs = graphics_state(cx);
        let sys = gs.systems.borrow();
        sys.iter().enumerate().filter_map(|(i, cb)| cb.map(|f| (i, f))).collect()
    };
    let nil = cx.nil().sexp();
    for (i, cb) in callbacks {
        // SAFETY: calloc'd GESystemDesc, freed in remove_device_impl.
        let sd = unsafe { libc::calloc(1, std::mem::size_of::<GESystemDesc>()).cast::<GESystemDesc>() };
        if sd.is_null() {
            return Err(cx.error("unable to allocate memory (in GEregisterWithDevice)"));
        }
        // SAFETY: `sd` and `dd` are valid.
        unsafe {
            (*sd).callback = Some(cb);
            (*dd).gesd[i] = sd;
        }
        // SAFETY: calling registered graphics system's `GE_InitState` callback.
        unsafe {
            cx.call_c(cb, [GE_INIT_STATE as usize, dd as usize, nil.as_ptr() as usize], 1 << 2)?;
        }
    }
    Ok(())
}

// R: devices.c:nextDevice
pub(crate) fn next_device_impl(cx: &Cx, from: c_int) -> c_int {
    let gs = graphics_state(cx);
    if gs.num_devices.get() == 1 {
        return 0;
    }
    let devs = gs.devices.borrow();
    let start = from.clamp(0, (R_MAX_DEVICES - 1) as c_int) as usize;
    for (i, slot) in devs.iter().enumerate().skip(start + 1) {
        if slot.as_ref().is_some_and(|s| s.active) {
            return i as c_int;
        }
    }
    for (i, slot) in devs.iter().enumerate().skip(1) {
        if slot.as_ref().is_some_and(|s| s.active) {
            return i as c_int;
        }
    }
    0
}

// R: devices.c:prevDevice
pub(crate) fn prev_device_impl(cx: &Cx, from: c_int) -> c_int {
    let gs = graphics_state(cx);
    if gs.num_devices.get() == 1 {
        return 0;
    }
    let devs = gs.devices.borrow();
    let start = from.clamp(0, R_MAX_DEVICES as c_int) as usize;
    for i in (1..start).rev() {
        if devs[i].as_ref().is_some_and(|s| s.active) {
            return i as c_int;
        }
    }
    for i in (1..R_MAX_DEVICES).rev() {
        if devs[i].as_ref().is_some_and(|s| s.active) {
            return i as c_int;
        }
    }
    0
}

// R: devices.c:GEcurrentDevice
pub(crate) fn current_device_impl(cx: &mut Cx) -> RResult<*mut GEDevDesc> {
    let cur = graphics_state(cx).current_device.get();
    if cur == 0 {
        cx.scope(|cx, s| {
            let defdev = robigo_rtbuiltins::options::get_option(cx, s, b"device")?;
            let ty = defdev.bind(cx).sexptype();
            if ty == STRSXP && defdev.bind(cx).len().unwrap_or(0) > 0 {
                let name_bytes =
                    defdev.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap().get(0).bytes().to_vec();
                let dev_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&name_bytes)?.into())))?;
                let call = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang1(dev_sym.bind(cx))))?;
                let global = s.root(cx, cx.global_env());
                let found = s.capture(cx, |cx, o| cx.find_var(dev_sym, global, o))?;
                if found.bind(cx).sexp() != cx.unbound().sexp() {
                    let _ = s.capture(cx, |cx, o| robigo_rt::eval(cx, call, global, o))?;
                } else {
                    let gr_sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"grDevices")?.into())))?;
                    let ns_reg = s.root(cx, cx.namespace_registry());
                    let ns = s.capture(cx, |cx, o| cx.find_var_in_frame3(ns_reg, gr_sym, false, o))?;
                    if ns.bind(cx).sexptype() == ENVSXP {
                        let ns_found = s.capture(cx, |cx, o| cx.find_var(dev_sym, ns, o))?;
                        if ns_found.bind(cx).sexp() != cx.unbound().sexp() {
                            let _ = s.capture(cx, |cx, o| robigo_rt::eval(cx, call, ns, o))?;
                        } else {
                            return Err(cx.error("no active or default device"));
                        }
                    } else {
                        return Err(cx.error("no active or default device"));
                    }
                }
            } else if ty == CLOSXP {
                let call = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang1(defdev.bind(cx))))?;
                let global = s.root(cx, cx.global_env());
                let _ = s.capture(cx, |cx, o| robigo_rt::eval(cx, call, global, o))?;
            } else {
                return Err(cx.error("no active or default device"));
            }
            Ok(())
        })?;
        if graphics_state(cx).current_device.get() == 0 {
            return Err(cx.error("no active device and default getOption(\"device\") is invalid"));
        }
    }
    let idx = graphics_state(cx).current_device.get() as usize;
    let dd = graphics_state(cx).devices.borrow().get(idx).and_then(|s| s.as_ref()).filter(|s| s.active).map(|s| s.dd);
    match dd {
        Some(p) => Ok(p),
        None => Err(cx.error("no active or default device")),
    }
}

// R: devices.c:selectDevice
pub(crate) fn select_device_impl(cx: &mut Cx, dev_num: c_int) -> RResult<c_int> {
    let valid = if dev_num == 0 {
        true
    } else if dev_num > 0 && (dev_num as usize) < R_MAX_DEVICES {
        graphics_state(cx).devices.borrow()[dev_num as usize].as_ref().is_some_and(|s| s.active)
    } else {
        false
    };
    if valid {
        let old_idx = graphics_state(cx).current_device.get();
        if old_idx > 0 {
            // SAFETY: live GEDevDesc in active slot.
            let old_dev = graphics_state(cx).devices.borrow()[old_idx as usize]
                .as_ref()
                .filter(|s| s.active)
                .map(|s| unsafe { (*s.dd).dev })
                .unwrap_or(std::ptr::null_mut());
            if !old_dev.is_null() {
                // SAFETY: live DevDesc.
                call_dev_void(cx, unsafe { (*old_dev).deactivate }, old_dev)?;
            }
        }
        graphics_state(cx).current_device.set(dev_num);
        sync_current_device_var(cx, dev_num)?;
        // R: devices.c:selectDevice — only activate real devices (devNum > 0);
        // calling current_device_impl when dev_num == 0 would auto-open a default device.
        if dev_num > 0 {
            let gdd = current_device_impl(cx)?;
            if !gdd.is_null() {
                // SAFETY: live GEDevDesc.
                let dev = unsafe { (*gdd).dev };
                if !dev.is_null() {
                    // SAFETY: live DevDesc.
                    call_dev_void(cx, unsafe { (*dev).activate }, dev)?;
                }
            }
        }
        Ok(graphics_state(cx).current_device.get())
    } else {
        let next = next_device_impl(cx, dev_num);
        select_device_impl(cx, next)
    }
}

// R: engine.c:unregisterOne
fn unregister_device_systems(cx: &mut Cx, dd: *mut GEDevDesc, propagate_err: bool) -> RResult<()> {
    let nil = cx.nil().sexp();
    for i in 0..MAX_GRAPHICS_SYSTEMS {
        // SAFETY: `dd` is non-null and live until freed by caller.
        let sd = unsafe { (*dd).gesd[i] };
        if !sd.is_null() {
            // SAFETY: valid GESystemDesc.
            if let Some(cb) = unsafe { (*sd).callback } {
                // SAFETY: calling registered graphics system's `GE_FinaliseState` callback.
                let res =
                    unsafe { cx.call_c(cb, [GE_FINALISE_STATE as usize, dd as usize, nil.as_ptr() as usize], 1 << 2) };
                if propagate_err {
                    res?;
                }
            }
            // SAFETY: `sd` was calloc'd in `register_with_device` or `GEregisterSystem`.
            unsafe {
                libc::free(sd.cast());
                (*dd).gesd[i] = std::ptr::null_mut();
            }
        }
    }
    Ok(())
}

// R: engine.c:GEdestroyDevDesc
pub(crate) fn destroy_dev_desc_impl(cx: &mut Cx, dd: *mut GEDevDesc) -> RResult<()> {
    if dd.is_null() {
        return Ok(());
    }
    unregister_device_systems(cx, dd, true)?;
    // SAFETY: `dd->dev` was calloc'd by `GEcreateDD` or device driver (null-safe in `libc::free`),
    // and `dd` was calloc'd by `GEcreateDevDesc`.
    unsafe {
        libc::free((*dd).dev.cast());
        (*dd).dev = std::ptr::null_mut();
        libc::free(dd.cast());
    }
    Ok(())
}

// R: devices.c:removeDevice
pub(crate) fn remove_device_impl(cx: &mut Cx, dev_num: c_int, find_next: bool) -> RResult<()> {
    if dev_num <= 0 || (dev_num as usize) >= R_MAX_DEVICES {
        return Ok(());
    }
    let gdd = {
        let gs = graphics_state(cx);
        let mut devs = gs.devices.borrow_mut();
        let Some(slot) = devs[dev_num as usize].as_mut() else {
            return Ok(());
        };
        if !slot.active {
            return Ok(());
        }
        // R: devices.c:removeDevice — mark inactive immediately so it cannot be
        // selected or closed again, while keeping `devices[dev_num]` populated
        // until after `dev->close` and `GEdestroyDevDesc` finish.
        slot.active = false;
        slot.dd
    };
    let gs = graphics_state(cx);
    gs.num_devices.set((gs.num_devices.get() - 1).max(1));

    let res: RResult<()> = (|| {
        if find_next {
            rebuild_devices_var(cx)?;
            if dev_num == graphics_state(cx).current_device.get() {
                let next = next_device_impl(cx, dev_num);
                graphics_state(cx).current_device.set(next);
                sync_current_device_var(cx, next)?;
                if next > 0 {
                    // SAFETY: live GEDevDesc in active slot.
                    let next_dev = graphics_state(cx).devices.borrow()[next as usize]
                        .as_ref()
                        .filter(|s| s.active)
                        .map(|s| unsafe { (*s.dd).dev })
                        .unwrap_or(std::ptr::null_mut());
                    if !next_dev.is_null() {
                        // SAFETY: live DevDesc.
                        call_dev_void(cx, unsafe { (*next_dev).activate }, next_dev)?;
                    }
                }
            }
        }
        Ok(())
    })();

    // R: devices.c:removeDevice — close device, then finalise graphics systems & free.
    // Slot stays populated during `dev->close` and `unregister_device_systems` so
    // `GEdeviceNumber`/`GEgetDevice` see it and reentrant `GEaddDevice` cannot
    // reuse `dev_num` prematurely; clear slot and release roots unconditionally after.
    if !gdd.is_null() {
        // SAFETY: live GEDevDesc.
        let dev = unsafe { (*gdd).dev };
        if !dev.is_null() {
            // SAFETY: live DevDesc.
            let _ = call_dev_void(cx, unsafe { (*dev).close }, dev);
        }
        let _ = unregister_device_systems(cx, gdd, false);
        // SAFETY: `dev` and `gdd` were calloc'd (`libc::free(NULL)` is a no-op).
        unsafe {
            libc::free((*gdd).dev.cast());
            (*gdd).dev = std::ptr::null_mut();
            libc::free(gdd.cast());
        }
    }
    let slot = graphics_state(cx).devices.borrow_mut()[dev_num as usize].take();
    if let Some(slot) = slot {
        slot.release_roots(cx);
    }
    res
}

/// `KillAllDevices()`: shut down all open graphics devices at session exit
/// before tempdir cleanup (R: `devices.c:KillAllDevices`).
// R: devices.c:KillAllDevices
pub(crate) fn kill_all_devices(cx: &mut Cx) {
    if !super::state::is_initialized(cx) {
        return;
    }
    for i in (1..R_MAX_DEVICES).rev() {
        let _ = remove_device_impl(cx, i as c_int, false);
    }
    let gs = graphics_state(cx);
    gs.current_device.set(0);
    gs.num_devices.set(1);
    let idx = gs.base_register_index.get();
    if idx != -1 {
        gs.systems.borrow_mut()[idx as usize] = None;
        gs.base_register_index.set(-1);
    }
}

// R: devices.c:GEaddDevice
pub(crate) fn add_device_core(cx: &mut Cx, gdd: *mut GEDevDesc) -> RResult<()> {
    if gdd.is_null() {
        return Err(cx.error("invalid graphics device descriptor"));
    }

    // Verify a free slot exists in `1..R_MAX_DEVICES` BEFORE deactivating the
    // old device so a no-slot error never leaves it current-but-deactivated.
    if !(1..R_MAX_DEVICES).any(|i| graphics_state(cx).devices.borrow()[i].is_none()) {
        return Err(cx.error("too many open devices"));
    }

    let old_idx = graphics_state(cx).current_device.get();
    if old_idx > 0 {
        // SAFETY: live GEDevDesc in active slot.
        let old_dev = graphics_state(cx).devices.borrow()[old_idx as usize]
            .as_ref()
            .filter(|s| s.active)
            .map(|s| unsafe { (*s.dd).dev })
            .unwrap_or(std::ptr::null_mut());
        if !old_dev.is_null() {
            // SAFETY: live DevDesc.
            call_dev_void(cx, unsafe { (*old_dev).deactivate }, old_dev)?;
        }
    }

    // Find first free slot in `1..R_MAX_DEVICES`.
    let slot_idx = {
        let gs = graphics_state(cx);
        let devs = gs.devices.borrow();
        (1..R_MAX_DEVICES).find(|&i| devs[i].is_none())
    };
    let Some(idx) = slot_idx else {
        return Err(cx.error("too many open devices"));
    };

    let (name, filepath) = read_device_var(cx)?;

    {
        let gs = graphics_state(cx);
        gs.devices.borrow_mut()[idx] = Some(DeviceSlot {
            dd: gdd,
            active: true,
            name,
            filepath,
            display_list_root: None,
            dl_last_elt_root: None,
            saved_snapshot_root: None,
            event_env_root: None,
        });
        gs.current_device.set(idx as c_int);
        gs.num_devices.set(gs.num_devices.get() + 1);
    }

    sync_device_roots(cx, gdd);
    register_with_device(cx, gdd)?;
    // SAFETY: `gdd` was checked non-null above.
    let dev = unsafe { (*gdd).dev };
    if !dev.is_null() {
        // SAFETY: live DevDesc.
        call_dev_void(cx, unsafe { (*dev).activate }, dev)?;
    }

    // R: devices.c:GEaddDevice — maintain `.Devices` from already-set `.Device`.
    let (name_after, filepath_after) = read_device_var(cx)?;
    if let Some(slot) = graphics_state(cx).devices.borrow_mut()[idx].as_mut() {
        slot.name = name_after;
        slot.filepath = filepath_after;
    }
    rebuild_devices_var(cx)?;

    // R: devices.c:GEaddDevice — if a driver skipped `R_CheckDeviceAvailable`,
    // complete registration in slot `R_MAX_DEVICES - 1` (63), then kill it so
    // `dev->close` frees `deviceSpecific` and restores the current device.
    if idx == R_MAX_DEVICES - 1 {
        remove_device_impl(cx, idx as c_int, true)?;
        return Err(cx.error("too many open devices"));
    }

    Ok(())
}

// R: devices.c:GEaddDevice2, GEaddDevice2f
pub(crate) fn add_device_impl(cx: &mut Cx, gdd: *mut GEDevDesc, name: String, file: Option<String>) -> RResult<()> {
    if gdd.is_null() {
        return Err(cx.error("invalid graphics device descriptor"));
    }
    // R: devices.c:GEaddDevice2, GEaddDevice2f — set `.Device` in `baseenv()`
    // BEFORE `GEaddDevice` so `GE_InitState` and `dev->activate` observe it.
    set_device_name_var(cx, &name, file.as_deref())?;
    add_device_core(cx, gdd)?;
    init_display_list_impl(cx, gdd)?;
    Ok(())
}

// ---- Leaf exports -----------------------------------------------------------

// R: devices.c:NoDevices
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_NoDevices() -> c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| (graphics_state(cx).num_devices.get() == 1) as c_int) }
}

// R: devices.c:NumDevices
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_NumDevices() -> c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| graphics_state(cx).num_devices.get()) }
}

// R: devices.c:curDevice
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_curDevice() -> c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| graphics_state(cx).current_device.get()) }
}

// R: devices.c:nextDevice
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_nextDevice(from: c_int) -> c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| next_device_impl(cx, from)) }
}

// R: devices.c:prevDevice
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_prevDevice(from: c_int) -> c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| prev_device_impl(cx, from)) }
}

// R: devices.c:GEgetDevice
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEgetDevice(i: c_int) -> *mut GEDevDesc {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            if i <= 0 || (i as usize) >= R_MAX_DEVICES {
                return std::ptr::null_mut();
            }
            graphics_state(cx).devices.borrow()[i as usize].as_ref().map_or(std::ptr::null_mut(), |s| s.dd)
        })
    }
}

// R: devices.c:R_CheckDeviceAvailableBool
#[unsafe(no_mangle)]
pub unsafe extern "C" fn R_CheckDeviceAvailableBool() -> c_int {
    // SAFETY: called from C on this isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| c_int::from(graphics_state(cx).num_devices.get() < (R_MAX_DEVICES - 1) as c_int))
    }
}

// R: devices.c:GEdeviceNumber
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEdeviceNumber(gdd: *mut GEDevDesc) -> c_int {
    if gdd.is_null() {
        return 0;
    }
    // SAFETY: called from C on this isolate's thread.
    unsafe { robigo_rtcore::enter_leaf(|cx| find_device_index(graphics_state(cx), gdd)) }
}

// R: engine.c:GEsystemState
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEsystemState(gdd: *mut GEDevDesc, index: c_int) -> *mut c_void {
    if gdd.is_null() || index < 0 || (index as usize) >= MAX_GRAPHICS_SYSTEMS {
        return std::ptr::null_mut();
    }
    // SAFETY: `gdd` is non-null and `index` is within `0..MAX_GRAPHICS_SYSTEMS`.
    let sd = unsafe { (*gdd).gesd[index as usize] };
    if sd.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `sd` is a valid `GESystemDesc`.
    unsafe { (*sd).system_specific }
}

// R: devices.c:GEfreeDD
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GEfreeDD(dd: *mut DevDesc) {
    if !dd.is_null() {
        // SAFETY: `dd` was allocated by `GEcreateDD`.
        unsafe { libc::free(dd.cast()) };
    }
}

// ---- Internal Rust helpers for built-in device drivers ---------------------

// R: devices.c:R_CheckDeviceAvailable
pub(crate) fn check_device_available_impl(cx: &mut Cx) -> RResult<()> {
    if graphics_state(cx).num_devices.get() >= (R_MAX_DEVICES - 1) as c_int {
        return Err(cx.error("too many open devices"));
    }
    Ok(())
}

pub(crate) fn create_dd_impl(cx: &mut Cx) -> RResult<*mut DevDesc> {
    // SAFETY: zero-initialized allocation for device driver.
    let dd = unsafe { libc::calloc(1, std::mem::size_of::<DevDesc>()).cast::<DevDesc>() };
    if dd.is_null() {
        return Err(cx.error("not enough memory to allocate device (in GEcreateDD)"));
    }
    Ok(dd)
}

pub(crate) fn create_dev_desc_impl(cx: &mut Cx, dev_ptr: *mut DevDesc) -> RResult<*mut GEDevDesc> {
    // SAFETY: zero-initialized allocation for GEDevDesc.
    let gdd = unsafe { libc::calloc(1, std::mem::size_of::<GEDevDesc>()).cast::<GEDevDesc>() };
    if gdd.is_null() {
        return Err(cx.error("not enough memory to allocate device (in GEcreateDevDesc)"));
    }
    let nil = cx.nil().sexp();
    let ask = cx.scope(|cx, s| -> RResult<bool> {
        let opt = robigo_rtbuiltins::options::get_option(cx, s, b"device.ask.default")?;
        Ok(opt
            .bind(cx)
            .as_vector::<robigo_rtcore::Lgl>()
            .filter(|v| v.len() == 1)
            .map(|v| v.get(0).0 == 1)
            .unwrap_or(false))
    })?;
    // SAFETY: `gdd` and `dev_ptr` are valid.
    unsafe {
        (*gdd).dev = dev_ptr;
        (*gdd).display_list_on = if dev_ptr.is_null() { 0 } else { (*dev_ptr).display_list_on };
        (*gdd).display_list = nil;
        (*gdd).dl_last_elt = nil;
        (*gdd).saved_snapshot = nil;
        (*gdd).dirty = 0;
        (*gdd).record_graphics = 1;
        (*gdd).lock = 0;
        (*gdd).ask = ask as c_int;
        (*gdd).appending = 0;
        if !dev_ptr.is_null() {
            (*dev_ptr).event_env = nil;
        }
    }
    Ok(gdd)
}

// ---- Entry exports (may allocate or signal R errors) ------------------------

entry! {
    // R: devices.c:R_CheckDeviceAvailable
    [0] fn R_CheckDeviceAvailable() -> () => |cx, _s| {
        check_device_available_impl(cx)
    }

    // R: devices.c:GEcreateDD
    [0] fn GEcreateDD() -> *mut c_void => |cx, _s| {
        // SAFETY: zero-initialized allocation for C device driver.
        let dd = unsafe { libc::calloc(1, std::mem::size_of::<DevDesc>()).cast::<DevDesc>() };
        if dd.is_null() {
            return Err(cx.error("not enough memory to allocate device (in GEcreateDD)"));
        }
        Ok(dd.cast())
    }

    // R: devices.c:GEcreateDevDesc
    [1] fn GEcreateDevDesc(dev: *mut c_void) -> *mut c_void => |cx, s| {
        // SAFETY: zero-initialized allocation for GEDevDesc.
        let gdd = unsafe { libc::calloc(1, std::mem::size_of::<GEDevDesc>()).cast::<GEDevDesc>() };
        if gdd.is_null() {
            return Err(cx.error("not enough memory to allocate device (in GEcreateDevDesc)"));
        }
        let nil = cx.nil().sexp();
        let dev_ptr = dev.cast::<DevDesc>();
        let opt = robigo_rtbuiltins::options::get_option(cx, s, b"device.ask.default")?;
        let ask = opt
            .bind(cx)
            .as_vector::<robigo_rtcore::Lgl>()
            .filter(|v| v.len() == 1)
            .map(|v| v.get(0).0 == 1)
            .unwrap_or(false);
        // SAFETY: `gdd` and `dev_ptr` are valid.
        unsafe {
            (*gdd).dev = dev_ptr;
            (*gdd).display_list_on = if dev_ptr.is_null() { 0 } else { (*dev_ptr).display_list_on };
            (*gdd).display_list = nil;
            (*gdd).dl_last_elt = nil;
            (*gdd).saved_snapshot = nil;
            (*gdd).dirty = 0;
            (*gdd).record_graphics = 1;
            (*gdd).lock = 0;
            (*gdd).ask = ask as c_int;
            (*gdd).appending = 0;
            if !dev_ptr.is_null() {
                (*dev_ptr).event_env = nil;
            }
        }
        Ok(gdd.cast())
    }

    // R: engine.c:GEdestroyDevDesc
    [1] fn GEdestroyDevDesc(gdd: *mut c_void) -> () => |cx, _s| {
        destroy_dev_desc_impl(cx, gdd.cast())
    }

    // R: devices.c:GEaddDevice
    [1] fn GEaddDevice(gdd: *mut c_void) -> () => |cx, _s| {
        add_device_core(cx, gdd.cast())
    }

    // R: devices.c:GEaddDevice2
    [2] fn GEaddDevice2(gdd: *mut c_void, name: *const c_char) -> () => |cx, _s| {
        let name_s = if name.is_null() {
            String::new()
        } else {
            // SAFETY: non-null NUL-terminated C string.
            unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
        };
        add_device_impl(cx, gdd.cast(), name_s, None)
    }

    // R: devices.c:GEaddDevice2f
    [3] fn GEaddDevice2f(gdd: *mut c_void, name: *const c_char, file: *const c_char) -> () => |cx, _s| {
        let name_s = if name.is_null() {
            String::new()
        } else {
            // SAFETY: non-null NUL-terminated C string.
            unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
        };
        let file_s = if file.is_null() {
            None
        } else {
            // SAFETY: non-null NUL-terminated C string.
            Some(unsafe { CStr::from_ptr(file) }.to_string_lossy().into_owned())
        };
        add_device_impl(cx, gdd.cast(), name_s, file_s)
    }

    // R: devices.c:GEcurrentDevice
    [0] fn GEcurrentDevice() -> *mut c_void => |cx, _s| {
        current_device_impl(cx).map(|p| p.cast())
    }

    // R: devices.c:selectDevice
    [1] fn Rf_selectDevice(dev_num: c_int) -> c_int => |cx, _s| {
        select_device_impl(cx, dev_num)
    }

    // R: devices.c:killDevice
    [1] fn Rf_killDevice(dev_num: c_int) -> () => |cx, _s| {
        if dev_num > 0 && (dev_num as usize) < R_MAX_DEVICES {
            // SAFETY: live GEDevDesc in active slot.
            let locked = graphics_state(cx).devices.borrow()[dev_num as usize]
                .as_ref()
                .filter(|s| s.active)
                .is_some_and(|s| !s.dd.is_null() && unsafe { (*s.dd).lock != 0 });
            if locked {
                cx.warning("can't shut down a locked device")?;
                return Ok(());
            }
        }
        remove_device_impl(cx, dev_num, true)
    }

    // R: devices.c:GEkillDevice
    [1] fn GEkillDevice(gdd: *mut c_void) -> () => |cx, _s| {
        let dd = gdd.cast::<GEDevDesc>();
        // SAFETY: live GEDevDesc.
        if !dd.is_null() && unsafe { (*dd).lock != 0 } {
            cx.warning("can't shut down a locked device")?;
            return Ok(());
        }
        let idx = find_device_index(graphics_state(cx), dd);
        remove_device_impl(cx, idx, true)
    }

    /// `Rf_NewFrameConfirm(dd)`: in headless / non-interactive mode, no-op.
    // R: devices.c:NewFrameConfirm
    [1] fn Rf_NewFrameConfirm(dd: *mut c_void) -> () => |cx, _s| {
        let dev = dd.cast::<DevDesc>();
        if !dev.is_null() {
            // SAFETY: live DevDesc callback.
            if let Some(cb) = unsafe { (*dev).new_frame_confirm } {
                // SAFETY: calling C new_frame_confirm callback.
                let _ = unsafe { cx.call_c(cb, [dev as usize], 0)? };
            }
        }
        Ok(())
    }

    // ---- gevents.c ----------------------------------------------------------

    // R: gevents.c:do_getGraphicsEvent
    [4] fn do_getGraphicsEvent(_call: Sexp, _op: Sexp, _args: Sexp, _env: Sexp) -> Sexp => |cx, _s| {
        Err(cx.error("no graphics event handlers are supported on this device"))
    }

    // R: gevents.c:do_getGraphicsEventEnv
    [4] fn do_getGraphicsEventEnv(_call: Sexp, _op: Sexp, args: Sexp, _env: Sexp) -> Sexp => |cx, s| {
        let first = as_cons(args.bind(cx)).map(|p| s.root(cx, p.car()));
        let Some(first) = first else {
            return Err(cx.error("invalid 'which' argument"));
        };
        let devnum = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, first)?;
        if devnum == robigo_heap::NA_INTEGER || devnum < 1 || devnum >= R_MAX_DEVICES as c_int {
            return Err(cx.error("invalid 'which' argument"));
        }
        let gdd = graphics_state(cx).devices.borrow()[devnum as usize]
            .as_ref()
            .filter(|s| s.active)
            .map_or(std::ptr::null_mut(), |s| s.dd);
        if gdd.is_null() {
            return Err(cx.error("graphics device is not active"));
        }
        // SAFETY: live GEDevDesc.
        let ev = unsafe { if (*gdd).dev.is_null() { cx.nil().sexp() } else { (*(*gdd).dev).event_env } };
        Ok(if ev.is_null() { cx.nil().sexp() } else { ev })
    }

    // R: gevents.c:do_setGraphicsEventEnv
    [4] fn do_setGraphicsEventEnv(_call: Sexp, _op: Sexp, args: Sexp, _env: Sexp) -> Sexp => |cx, s| {
        let parsed = as_cons(args.bind(cx)).and_then(|p1| {
            as_cons(p1.cdr()).map(|p2| (s.root(cx, p1.car()), s.root(cx, p2.car())))
        });
        let Some((dn_r, new_env)) = parsed else {
            return Err(cx.error("invalid arguments to setGraphicsEventEnv"));
        };
        let devnum = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, dn_r)?;
        if devnum == robigo_heap::NA_INTEGER || devnum < 1 || devnum >= R_MAX_DEVICES as c_int {
            return Err(cx.error("invalid 'which' argument"));
        }
        let gdd = graphics_state(cx).devices.borrow()[devnum as usize]
            .as_ref()
            .filter(|s| s.active)
            .map_or(std::ptr::null_mut(), |s| s.dd);
        if gdd.is_null() {
            return Err(cx.error("graphics device is not active"));
        }
        // SAFETY: live GEDevDesc.
        let old_ev = unsafe { if (*gdd).dev.is_null() { cx.nil().sexp() } else { (*(*gdd).dev).event_env } };
        // SAFETY: `old_ev` is a live SEXP rooted in `DeviceSlot` (or nil).
        let old_root = s.root(cx, unsafe {
            Ref::from_sexp(if old_ev.is_null() { cx.nil().sexp() } else { old_ev }, cx)
        });
        let new_sexp = new_env.bind(cx).sexp();
        // SAFETY: live GEDevDesc.
        unsafe {
            if !(*gdd).dev.is_null() {
                (*(*gdd).dev).event_env = new_sexp;
            }
        }
        sync_device_roots(cx, gdd);
        Ok(old_root.bind(cx).sexp())
    }
}
