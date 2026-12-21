//! Host-inversion bridge implementing `robigo_stdpkgs::host::StdPkgsHost` and
//! `robigo_stdpkgs::ge::GraphicsHost` on top of `robigo-rt` and `robigo-rtapi`'s
//! C-ABI Graphics Engine.

use crate::graphics::abi::{GEDevDesc, R_GE_GROUP, RGeGcontext};
use crate::graphics::axis_contour::{
    create_at_vector_vals, g_axis_pars_impl, g_pretty_impl, grid_atom, trace_contour_level_pub,
};
use crate::graphics::colors_patterns::{call_col2name, call_rgb_par3, call_str2col};
use crate::graphics::devices::current_device_impl;
use crate::graphics::engine::{
    GECap, GECircle, GEGlyph, GELine, GEMode, GENewPage, GEPath, GEPolygon, GEPolyline, GERaster, GERect, GESetClip,
    GEStrHeight, GEStrMetric, GEStrWidth, GESymbol, GEText, GEdeviceDirty, GEdirtyDevice, compute_xspline,
    fromDeviceHeight, fromDeviceWidth, fromDeviceX, fromDeviceY, ge_fill, ge_fill_stroke, ge_lend_get_impl,
    ge_lend_par, ge_ljoin_get_impl, ge_ljoin_par, ge_lty_get_impl, ge_lty_get_str, ge_lty_par, ge_register_system,
    ge_string_to_pch_impl, ge_stroke, ge_unregister_system, init_display_list_impl, record_graphic_op_impl,
    toDeviceHeight, toDeviceWidth, toDeviceX, toDeviceY,
};
use crate::graphics::plotmath::{GEExpressionHeight, GEExpressionMetric, GEExpressionWidth, GEMathText};
use crate::graphics::state::graphics_state;
use robigo_rt::rconn::RconnC;
use robigo_rtcore::{Char, Cx, Out, RResult, Ref, Root, Sexp};
use robigo_stdpkgs::ge::{DevMetrics, GContext, GeDevice, GraphicsHost, MAX_GRAPHICS_SYSTEMS};
use robigo_stdpkgs::host::{ConnHandle, ConnInfo, StdPkgsHost};
use std::ffi::{CStr, CString, c_char, c_double, c_int, c_uint, c_void};

struct RtapiHost;

static RTAPI_HOST: RtapiHost = RtapiHost;

/// Install the `robigo-stdpkgs` host callbacks into `cx`'s isolate.
pub(crate) fn install(cx: &mut Cx) {
    robigo_stdpkgs::host::install_host(cx, &RTAPI_HOST);
    robigo_stdpkgs::ge::install_ge_host(cx, &RTAPI_HOST);
}

#[inline]
fn dev_ptr(dev: GeDevice) -> *mut GEDevDesc {
    dev.as_raw() as *mut GEDevDesc
}

#[inline]
fn conn_ptr(con: ConnHandle) -> *mut RconnC {
    con.as_raw() as *mut RconnC
}

/// Run a closure calling into C graphics device / engine functions with `Cx`
/// yielded (`cx.call_c`), pinning any `roots` for the moving GC via `hand_to_c`.
fn with_c_device_roots<R: Copy, F: FnOnce() -> R>(cx: &mut Cx, roots: &[Root<'_>], f: F) -> RResult<R> {
    const {
        assert!(!std::mem::needs_drop::<F>(), "with_c_device closure must not require Drop across longjmp");
    }
    struct State<F, R> {
        f: Option<F>,
        out: Option<R>,
    }
    unsafe extern "C" fn trampoline<F: FnOnce() -> R, R>(p: *mut c_void) -> usize {
        // SAFETY: `p` points to our stack-pinned `State<F, R>` for the duration of `call_c`.
        let st = unsafe { &mut *p.cast::<State<F, R>>() };
        if let Some(f) = st.f.take() {
            st.out = Some(f());
        }
        0
    }
    for &r in roots {
        let sx = r.bind(cx).sexp();
        // SAFETY: `r` is a live root of this isolate.
        unsafe { cx.hand_to_c(sx) };
    }
    let mut state = State { f: Some(f), out: None };
    // SAFETY: `trampoline` takes 1 pointer arg and returns a word; `call_c` yields `Cx`
    // and installs a `setjmp` landing pad so C callbacks can re-enter R APIs or `Rf_error`.
    unsafe {
        cx.call_c(trampoline::<F, R> as unsafe extern "C" fn(*mut c_void) -> usize, [(&raw mut state) as usize], 0)?;
    }
    Ok(state.out.expect("with_c_device trampoline ran"))
}

fn with_c_device<R: Copy, F: FnOnce() -> R>(cx: &mut Cx, f: F) -> RResult<R> {
    with_c_device_roots(cx, &[], f)
}

fn to_c_gc(cx: &mut Cx, gc: &GContext<'_>) -> RGeGcontext {
    let pattern_fill = match gc.pattern_fill {
        Some(r) => {
            let sx = r.bind(cx).sexp();
            // SAFETY: `r` is a live root of this isolate.
            unsafe { cx.hand_to_c(sx) };
            sx
        }
        None => cx.nil().sexp(),
    };
    RGeGcontext {
        col: gc.col,
        fill: gc.fill,
        gamma: gc.gamma,
        lwd: gc.lwd,
        lty: gc.lty,
        lend: gc.lend,
        ljoin: gc.ljoin,
        lmitre: gc.lmitre,
        cex: gc.cex,
        ps: gc.ps,
        lineheight: gc.lineheight,
        fontface: gc.fontface,
        fontfamily: gc.fontfamily,
        pattern_fill,
    }
}

fn sexp_str0(cx: &Cx, sexp: Sexp) -> String {
    // SAFETY: freshly returned `STRSXP` from `ge_*_get_impl`.
    let r = unsafe { Ref::from_sexp(sexp, cx) };
    r.as_vector::<Char<'_>>()
        .and_then(|sv| (!sv.is_empty()).then(|| String::from_utf8_lossy(sv.get(0).bytes()).into_owned()))
        .unwrap_or_default()
}

impl StdPkgsHost for RtapiHost {
    fn expand_file_name(&self, cx: &mut Cx, path: &[u8]) -> RResult<Vec<u8>> {
        let (expanded, warns) = robigo_rt::connections::expand_file_name(path);
        for w in warns {
            cx.warning_call(None, &w)?;
        }
        Ok(expanded)
    }

    fn conn_get(&self, cx: &mut Cx, idx: i32) -> RResult<ConnHandle> {
        let con = robigo_rt::connections::get_connection(cx, idx)?;
        Ok(ConnHandle::from_raw(con as usize))
    }

    fn conn_info(&self, _cx: &Cx, con: ConnHandle) -> ConnInfo {
        let p = conn_ptr(con);
        if p.is_null() {
            return ConnInfo::default();
        }
        // SAFETY: `p` is a live `RconnC` obtained from `get_connection`.
        unsafe {
            let description = if (*p).description.is_null() {
                String::new()
            } else {
                CStr::from_ptr((*p).description).to_string_lossy().into_owned()
            };
            ConnInfo {
                is_open: (*p).isopen != 0,
                can_read: (*p).canread != 0,
                can_write: (*p).canwrite != 0,
                can_seek: (*p).canseek != 0,
                blocking: (*p).blocking != 0,
                text: (*p).text != 0,
                description,
            }
        }
    }

    fn conn_set_mode(&self, _cx: &mut Cx, con: ConnHandle, mode: &[u8]) {
        let p = conn_ptr(con);
        if p.is_null() {
            return;
        }
        // SAFETY: `p` is a live `RconnC`; `mode` is `[c_char; 5]`, NUL-terminated.
        unsafe {
            (*p).mode = [0; 5];
            for (i, &b) in mode.iter().take(4).enumerate() {
                (*p).mode[i] = b as c_char;
            }
        }
    }

    fn conn_open(&self, cx: &mut Cx, con: ConnHandle) -> RResult<bool> {
        robigo_rt::connections::c_open(cx, conn_ptr(con))
    }

    fn conn_close(&self, cx: &mut Cx, con: ConnHandle) -> RResult<()> {
        robigo_rt::connections::c_close(cx, conn_ptr(con))
    }

    fn conn_fgetc(&self, cx: &mut Cx, con: ConnHandle) -> RResult<i32> {
        robigo_rt::connections::rconn_fgetc(cx, conn_ptr(con))
    }

    fn conn_push_back(&self, cx: &mut Cx, con: ConnHandle, new_line: bool, bytes: &[u8]) -> RResult<()> {
        robigo_rt::connections::c_push_back(cx, conn_ptr(con), new_line, bytes)
    }

    fn conn_seek(&self, cx: &mut Cx, con: ConnHandle, where_: f64, origin: i32, rw: i32) -> RResult<f64> {
        robigo_rt::connections::c_seek(cx, conn_ptr(con), where_, origin, rw)
    }

    fn conn_write_bytes(&self, cx: &mut Cx, con: ConnHandle, bytes: &[u8]) -> RResult<()> {
        let _ = robigo_rt::connections::c_vfprintf(cx, conn_ptr(con), bytes)?;
        Ok(())
    }

    fn read_console_bytes(&self, cx: &mut Cx, prompt: &[u8], bufsize: usize) -> RResult<Option<Vec<u8>>> {
        robigo_rt::repl::read_console_bytes(cx, prompt, bufsize)
    }

    fn sort_vector_in_place(&self, cx: &mut Cx, x: Root<'_>, decreasing: bool) -> RResult<()> {
        crate::attrib::sort_vector_in_place(cx, x, decreasing)
    }
}

impl GraphicsHost for RtapiHost {
    fn current_device(&self, cx: &mut Cx) -> RResult<GeDevice> {
        let dd = current_device_impl(cx)?;
        Ok(GeDevice::from_raw(dd as usize))
    }

    fn num_devices(&self, cx: &Cx) -> i32 {
        graphics_state(cx).num_devices.get()
    }

    fn dev_metrics(&self, _cx: &Cx, dev: GeDevice) -> DevMetrics {
        let dd = dev_ptr(dev);
        if dd.is_null() {
            return DevMetrics::default();
        }
        // SAFETY: `dd` is a live `GEDevDesc`.
        unsafe {
            let d = (*dd).dev;
            if d.is_null() {
                return DevMetrics::default();
            }
            DevMetrics {
                valid: true,
                left: (*d).left,
                right: (*d).right,
                bottom: (*d).bottom,
                top: (*d).top,
                clip_left: (*d).clip_left,
                clip_right: (*d).clip_right,
                clip_bottom: (*d).clip_bottom,
                clip_top: (*d).clip_top,
                x_char_offset: (*d).x_char_offset,
                y_char_offset: (*d).y_char_offset,
                y_line_bias: (*d).y_line_bias,
                ipr: (*d).ipr,
                cra: (*d).cra,
                gamma: (*d).gamma,
                can_clip: (*d).can_clip != 0,
                can_change_gamma: (*d).can_change_gamma != 0,
                can_h_adj: (*d).can_h_adj,
                startps: (*d).startps,
                startcol: (*d).startcol,
                startfill: (*d).startfill,
                startlty: (*d).startlty,
                startfont: (*d).startfont,
                startgamma: (*d).startgamma,
                has_text_utf8: (*d).has_text_utf8 != 0,
                want_symbol_utf8: (*d).want_symbol_utf8 != 0,
                use_rotated_text_in_contour: (*d).use_rotated_text_in_contour != 0,
                display_list_on: (*dd).display_list_on != 0,
                ask: (*dd).ask != 0,
                record_graphics: (*dd).record_graphics != 0,
                device_version: (*d).device_version,
                has_locator: (*d).locator.is_some(),
            }
        }
    }

    fn dev_size_cm(&self, cx: &mut Cx, dev: GeDevice) -> RResult<(f64, f64)> {
        let dd = dev_ptr(dev);
        if dd.is_null() {
            return Ok((0.0, 0.0));
        }
        with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc` / `DevDesc`.
            unsafe {
                let d = (*dd).dev;
                if d.is_null() {
                    return (0.0, 0.0);
                }
                let (mut left, mut right, mut bottom, mut top) = (0.0, 0.0, 0.0, 0.0);
                if let Some(sz) = (*d).size {
                    sz(&mut left, &mut right, &mut bottom, &mut top, d);
                }
                let w = (right - left).abs() * (*d).ipr[0] * 2.54;
                let h = (top - bottom).abs() * (*d).ipr[1] * 2.54;
                (w, h)
            }
        })
    }

    fn set_dev_ask(&self, _cx: &mut Cx, dev: GeDevice, ask: bool) {
        let dd = dev_ptr(dev);
        if !dd.is_null() {
            // SAFETY: live `GEDevDesc`.
            unsafe { (*dd).ask = ask as c_int };
        }
    }

    fn set_dev_y_line_bias(&self, _cx: &mut Cx, dev: GeDevice, bias: f64) {
        let dd = dev_ptr(dev);
        if !dd.is_null() {
            // SAFETY: live `GEDevDesc` / `DevDesc`.
            unsafe {
                let d = (*dd).dev;
                if !d.is_null() {
                    (*d).y_line_bias = bias;
                }
            }
        }
    }

    fn set_dev_record_graphics(&self, _cx: &mut Cx, dev: GeDevice, on: bool) {
        let dd = dev_ptr(dev);
        if !dd.is_null() {
            // SAFETY: live `GEDevDesc`.
            unsafe { (*dd).record_graphics = on as c_int };
        }
    }

    fn set_dev_dirty(&self, _cx: &mut Cx, dev: GeDevice) {
        let dd = dev_ptr(dev);
        if !dd.is_null() {
            // SAFETY: live `GEDevDesc`.
            unsafe { GEdirtyDevice(dd) };
        }
    }

    fn dev_is_dirty(&self, _cx: &Cx, dev: GeDevice) -> bool {
        let dd = dev_ptr(dev);
        if dd.is_null() {
            return false;
        }
        // SAFETY: live `GEDevDesc`.
        unsafe { GEdeviceDirty(dd) != 0 }
    }

    fn is_replaying(&self, cx: &Cx) -> bool {
        graphics_state(cx).replaying.get()
    }

    fn base_register_index(&self, cx: &Cx) -> i32 {
        graphics_state(cx).base_register_index.get()
    }

    fn set_base_register_index(&self, cx: &Cx, idx: i32) {
        graphics_state(cx).base_register_index.set(idx);
    }

    fn register_base_system(&self, cx: &mut Cx) -> RResult<i32> {
        let cb = crate::pkgs::graphics::base_callback_fn();
        ge_register_system(cx, cb, |cx, idx| {
            graphics_state(cx).base_register_index.set(idx);
        })
    }

    fn register_grid_system(&self, cx: &mut Cx) -> RResult<i32> {
        let cb = crate::pkgs::grid::grid_callback_fn();
        ge_register_system(cx, cb, |cx, idx| {
            robigo_stdpkgs::grid::state::set_grid_register_index(cx, idx);
        })
    }

    fn unregister_system(&self, cx: &mut Cx, idx: i32) {
        ge_unregister_system(cx, idx);
    }

    fn system_tag(&self, _cx: &Cx, dev: GeDevice, reg_idx: i32) -> Option<usize> {
        let dd = dev_ptr(dev);
        if dd.is_null() || reg_idx < 0 || (reg_idx as usize) >= MAX_GRAPHICS_SYSTEMS {
            return None;
        }
        // SAFETY: `dd` is a live `GEDevDesc` and `reg_idx` is in bounds.
        unsafe {
            let sd = (*dd).gesd[reg_idx as usize];
            if sd.is_null() {
                return None;
            }
            let tag = (*sd).system_specific as usize;
            (tag != 0).then_some(tag)
        }
    }

    fn set_system_tag(&self, _cx: &Cx, dev: GeDevice, reg_idx: i32, tag: usize) -> bool {
        let dd = dev_ptr(dev);
        if dd.is_null() || reg_idx < 0 || (reg_idx as usize) >= MAX_GRAPHICS_SYSTEMS {
            return false;
        }
        // SAFETY: `dd` is a live `GEDevDesc` and `reg_idx` is in bounds.
        unsafe {
            let sd = (*dd).gesd[reg_idx as usize];
            if sd.is_null() {
                return false;
            }
            (*sd).system_specific = tag as *mut c_void;
            true
        }
    }

    fn init_display_list(&self, cx: &mut Cx, dev: GeDevice) -> RResult<()> {
        init_display_list_impl(cx, dev_ptr(dev))
    }

    fn record_graphic_op(&self, cx: &mut Cx, op: Root<'_>, args: Root<'_>, dev: GeDevice) -> RResult<()> {
        record_graphic_op_impl(cx, op, args, dev_ptr(dev))
    }

    fn release_device_resources(&self, cx: &mut Cx, dev: GeDevice, clear_groups: bool) -> RResult<()> {
        let dd = dev_ptr(dev);
        if dd.is_null() {
            return Ok(());
        }
        let nil = cx.nil().sexp().to_c();
        with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc` / `DevDesc`.
            unsafe {
                let d = (*dd).dev;
                if !d.is_null() {
                    if let Some(rp) = (*d).release_pattern {
                        rp(nil, d);
                    }
                    if let Some(rc) = (*d).release_clip_path {
                        rc(nil, d);
                    }
                    if let Some(rm) = (*d).release_mask {
                        rm(nil, d);
                    }
                    if clear_groups
                        && (*d).device_version > R_GE_GROUP
                        && let Some(rg) = (*d).release_group
                    {
                        rg(nil, d);
                    }
                }
            }
        })
    }

    fn release_pattern_ref(&self, cx: &mut Cx, dev: GeDevice, pat: Root<'_>) -> RResult<()> {
        let dd = dev_ptr(dev);
        if dd.is_null() {
            return Ok(());
        }
        let pat_sexp = pat.bind(cx).sexp().to_c();
        with_c_device_roots(cx, &[pat], move || {
            // SAFETY: live `GEDevDesc` / `DevDesc` and pinned `pat_sexp`.
            unsafe {
                let d = (*dd).dev;
                if !d.is_null()
                    && let Some(rp) = (*d).release_pattern
                {
                    rp(pat_sexp, d);
                }
            }
        })
    }

    fn dev_locator(&self, cx: &mut Cx, dev: GeDevice) -> RResult<Option<(f64, f64)>> {
        let dd = dev_ptr(dev);
        if dd.is_null() {
            return Ok(None);
        }
        let (ok, x, y) = with_c_device(cx, move || {
            let mut x: c_double = 0.0;
            let mut y: c_double = 0.0;
            // SAFETY: live `GEDevDesc` / `DevDesc`.
            let ok = unsafe {
                let d = (*dd).dev;
                !d.is_null() && (*d).locator.is_some_and(|loc| loc(&mut x, &mut y, d) != 0)
            };
            (ok, x, y)
        })?;
        Ok(ok.then_some((x, y)))
    }

    fn to_device_x(&self, _cx: &Cx, x: f64, from: i32, dev: GeDevice) -> f64 {
        // SAFETY: live `GEDevDesc`.
        unsafe { toDeviceX(x, from, dev_ptr(dev)) }
    }

    fn to_device_y(&self, _cx: &Cx, y: f64, from: i32, dev: GeDevice) -> f64 {
        // SAFETY: live `GEDevDesc`.
        unsafe { toDeviceY(y, from, dev_ptr(dev)) }
    }

    fn to_device_width(&self, _cx: &Cx, w: f64, from: i32, dev: GeDevice) -> f64 {
        // SAFETY: live `GEDevDesc`.
        unsafe { toDeviceWidth(w, from, dev_ptr(dev)) }
    }

    fn to_device_height(&self, _cx: &Cx, h: f64, from: i32, dev: GeDevice) -> f64 {
        // SAFETY: live `GEDevDesc`.
        unsafe { toDeviceHeight(h, from, dev_ptr(dev)) }
    }

    fn from_device_x(&self, _cx: &Cx, x: f64, to: i32, dev: GeDevice) -> f64 {
        // SAFETY: live `GEDevDesc`.
        unsafe { fromDeviceX(x, to, dev_ptr(dev)) }
    }

    fn from_device_y(&self, _cx: &Cx, y: f64, to: i32, dev: GeDevice) -> f64 {
        // SAFETY: live `GEDevDesc`.
        unsafe { fromDeviceY(y, to, dev_ptr(dev)) }
    }

    fn from_device_width(&self, _cx: &Cx, w: f64, to: i32, dev: GeDevice) -> f64 {
        // SAFETY: live `GEDevDesc`.
        unsafe { fromDeviceWidth(w, to, dev_ptr(dev)) }
    }

    fn from_device_height(&self, _cx: &Cx, h: f64, to: i32, dev: GeDevice) -> f64 {
        // SAFETY: live `GEDevDesc`.
        unsafe { fromDeviceHeight(h, to, dev_ptr(dev)) }
    }

    fn ge_mode(&self, cx: &mut Cx, mode: i32, dev: GeDevice) -> RResult<()> {
        let dd = dev_ptr(dev);
        with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc`.
            unsafe { GEMode(mode, dd) };
        })
    }

    fn ge_new_page(&self, cx: &mut Cx, gc: &GContext<'_>, dev: GeDevice) -> RResult<()> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc` and stack-pinned `c_gc`.
            unsafe { GENewPage(gc_ptr, dd) };
        })
    }

    fn ge_set_clip(&self, cx: &mut Cx, x1: f64, y1: f64, x2: f64, y2: f64, dev: GeDevice) -> RResult<()> {
        let dd = dev_ptr(dev);
        with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc`.
            unsafe { GESetClip(x1, y1, x2, y2, dd) };
        })
    }

    fn ge_line(
        &self,
        cx: &mut Cx,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc` and stack-pinned `c_gc`.
            unsafe { GELine(x1, y1, x2, y2, gc_ptr, dd) };
        })
    }

    fn ge_circle(&self, cx: &mut Cx, x: f64, y: f64, r: f64, gc: &GContext<'_>, dev: GeDevice) -> RResult<()> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc` and stack-pinned `c_gc`.
            unsafe { GECircle(x, y, r, gc_ptr, dd) };
        })
    }

    fn ge_rect(
        &self,
        cx: &mut Cx,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc` and stack-pinned `c_gc`.
            unsafe { GERect(x0, y0, x1, y1, gc_ptr, dd) };
        })
    }

    fn ge_polygon(&self, cx: &mut Cx, x: &mut [f64], y: &mut [f64], gc: &GContext<'_>, dev: GeDevice) -> RResult<()> {
        let dd = dev_ptr(dev);
        let n = x.len().min(y.len()) as c_int;
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let xp = x.as_mut_ptr();
        let yp = y.as_mut_ptr();
        with_c_device(cx, move || {
            // SAFETY: `x` and `y` mutable slices remain uniquely borrowed and
            // alive across `with_c_device` for the non-const `double *` C API.
            unsafe { GEPolygon(n, xp, yp, gc_ptr, dd) };
        })
    }

    fn ge_polyline(&self, cx: &mut Cx, x: &mut [f64], y: &mut [f64], gc: &GContext<'_>, dev: GeDevice) -> RResult<()> {
        let dd = dev_ptr(dev);
        let n = x.len().min(y.len()) as c_int;
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let xp = x.as_mut_ptr();
        let yp = y.as_mut_ptr();
        with_c_device(cx, move || {
            // SAFETY: `x` and `y` mutable slices remain uniquely borrowed and
            // alive across `with_c_device` for the non-const `double *` C API.
            unsafe { GEPolyline(n, xp, yp, gc_ptr, dd) };
        })
    }

    fn ge_path(
        &self,
        cx: &mut Cx,
        x: &[f64],
        y: &[f64],
        nper: &[i32],
        winding: bool,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()> {
        let mut total: usize = 0;
        for &n in nper {
            let n = usize::try_from(n).map_err(|_| cx.error("invalid path: negative segment length"))?;
            total = total.checked_add(n).ok_or_else(|| cx.error("invalid path: segment lengths overflow"))?;
        }
        let avail = x.len().min(y.len());
        if total > avail {
            return Err(cx.error(&format!("path needs {total} points, x/y hold {avail}")));
        }
        let npoly = c_int::try_from(nper.len()).map_err(|_| cx.error("invalid path: too many segments"))?;
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let xp = x.as_ptr().cast_mut();
        let yp = y.as_ptr().cast_mut();
        let np = nper.as_ptr().cast_mut();
        let wind = winding as c_int;
        with_c_device(cx, move || {
            // SAFETY: `x`, `y`, `nper` remain alive across `with_c_device` and `sum(nper) <= min(x.len(), y.len())`.
            unsafe { GEPath(xp, yp, npoly, np, wind, gc_ptr, dd) };
        })
    }

    fn ge_raster(
        &self,
        cx: &mut Cx,
        raster: &[u32],
        w: i32,
        h: i32,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        rot: f64,
        interpolate: bool,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()> {
        if w < 0 || h < 0 {
            return Err(cx.error("invalid raster dimensions"));
        }
        let need = (w as usize).checked_mul(h as usize).ok_or_else(|| cx.error("invalid raster dimensions"))?;
        if raster.len() < need {
            return Err(cx.error(&format!("raster holds {} pixels, less than {w}x{h}", raster.len())));
        }
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let rp = raster.as_ptr().cast_mut();
        let interp = interpolate as c_int;
        with_c_device(cx, move || {
            // SAFETY: `raster` remains alive across `with_c_device` and holds at least `w * h` pixels.
            unsafe { GERaster(rp, w, h, x, y, width, height, rot, interp, gc_ptr, dd) };
        })
    }

    fn ge_cap(&self, cx: &mut Cx, dev: GeDevice, out: Out<'_>) -> RResult<()> {
        let dd = dev_ptr(dev);
        let sexp = with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc`.
            unsafe { GECap(dd) }
        })?;
        // SAFETY: `GECap` returns a live `CSexp` of this isolate (or `R_NilValue`).
        out.set(cx, unsafe { Ref::from_sexp(sexp.into_sexp(), cx) });
        Ok(())
    }

    fn ge_symbol(
        &self,
        cx: &mut Cx,
        x: f64,
        y: f64,
        pch: i32,
        size: f64,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        with_c_device(cx, move || {
            // SAFETY: live `GEDevDesc` and stack-pinned `c_gc`.
            unsafe { GESymbol(x, y, pch, size, gc_ptr, dd) };
        })
    }

    fn ge_text(
        &self,
        cx: &mut Cx,
        x: f64,
        y: f64,
        s: &[u8],
        enc: i32,
        x_justify: f64,
        y_justify: f64,
        rot: f64,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()> {
        let dd = dev_ptr(dev);
        let cs = CString::new(s).map_err(|_| cx.error("invalid text: string contains an embedded nul byte"))?;
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let sp = cs.as_ptr();
        with_c_device(cx, move || {
            // SAFETY: `cs` and `c_gc` remain alive across `with_c_device`.
            unsafe { GEText(x, y, sp, enc, x_justify, y_justify, rot, gc_ptr, dd) };
        })
    }

    fn ge_str_width(&self, cx: &mut Cx, s: &[u8], enc: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<f64> {
        let dd = dev_ptr(dev);
        let cs = CString::new(s).map_err(|_| cx.error("invalid text: string contains an embedded nul byte"))?;
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let sp = cs.as_ptr();
        with_c_device(cx, move || {
            // SAFETY: `cs` and `c_gc` remain alive across `with_c_device`.
            unsafe { GEStrWidth(sp, enc, gc_ptr, dd) }
        })
    }

    fn ge_str_height(&self, cx: &mut Cx, s: &[u8], enc: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<f64> {
        let dd = dev_ptr(dev);
        let cs = CString::new(s).map_err(|_| cx.error("invalid text: string contains an embedded nul byte"))?;
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let sp = cs.as_ptr();
        with_c_device(cx, move || {
            // SAFETY: `cs` and `c_gc` remain alive across `with_c_device`.
            unsafe { GEStrHeight(sp, enc, gc_ptr, dd) }
        })
    }

    fn ge_str_metric(
        &self,
        cx: &mut Cx,
        s: &[u8],
        enc: i32,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<(f64, f64, f64)> {
        let dd = dev_ptr(dev);
        let cs = CString::new(s).map_err(|_| cx.error("invalid text: string contains an embedded nul byte"))?;
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let sp = cs.as_ptr();
        with_c_device(cx, move || {
            let (mut asc, mut dsc, mut wid) = (0.0, 0.0, 0.0);
            // SAFETY: `cs` and `c_gc` remain alive across `with_c_device`.
            unsafe { GEStrMetric(sp, enc, gc_ptr, &mut asc, &mut dsc, &mut wid, dd) };
            (asc, dsc, wid)
        })
    }

    fn ge_metric_info(&self, cx: &mut Cx, c: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<(f64, f64, f64)> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        with_c_device(cx, move || {
            let (mut a, mut d, mut w) = (0.0, 0.0, 0.0);
            // SAFETY: live `GEDevDesc` / `DevDesc` and stack-pinned `c_gc`.
            unsafe {
                let dev_d = (*dd).dev;
                if !dev_d.is_null()
                    && let Some(f) = (*dev_d).metric_info
                {
                    f(c, gc_ptr, &mut a, &mut d, &mut w, dev_d);
                }
            }
            (a, d, w)
        })
    }

    fn ge_expr_width(&self, cx: &mut Cx, expr: Root<'_>, gc: &GContext<'_>, dev: GeDevice) -> RResult<f64> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let es = expr.bind(cx).sexp();
        with_c_device_roots(cx, &[expr], move || {
            // SAFETY: `expr` is pinned by `with_c_device_roots`.
            unsafe { GEExpressionWidth(es, gc_ptr, dd) }
        })
    }

    fn ge_expr_height(&self, cx: &mut Cx, expr: Root<'_>, gc: &GContext<'_>, dev: GeDevice) -> RResult<f64> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let es = expr.bind(cx).sexp();
        with_c_device_roots(cx, &[expr], move || {
            // SAFETY: `expr` is pinned by `with_c_device_roots`.
            unsafe { GEExpressionHeight(es, gc_ptr, dd) }
        })
    }

    fn ge_expr_metric(
        &self,
        cx: &mut Cx,
        expr: Root<'_>,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<(f64, f64, f64)> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let es = expr.bind(cx).sexp();
        with_c_device_roots(cx, &[expr], move || {
            let (mut asc, mut dsc, mut wid) = (0.0, 0.0, 0.0);
            // SAFETY: `expr` is pinned by `with_c_device_roots`.
            unsafe { GEExpressionMetric(es, gc_ptr, &mut asc, &mut dsc, &mut wid, dd) };
            (asc, dsc, wid)
        })
    }

    fn ge_math_text(
        &self,
        cx: &mut Cx,
        x: f64,
        y: f64,
        expr: Root<'_>,
        xc: f64,
        yc: f64,
        rot: f64,
        gc: &GContext<'_>,
        dev: GeDevice,
    ) -> RResult<()> {
        let dd = dev_ptr(dev);
        let c_gc = to_c_gc(cx, gc);
        let gc_ptr: *const RGeGcontext = &c_gc;
        let es = expr.bind(cx).sexp();
        with_c_device_roots(cx, &[expr], move || {
            // SAFETY: `expr` is pinned by `with_c_device_roots`.
            unsafe { GEMathText(x, y, es, xc, yc, rot, gc_ptr, dd) };
        })
    }

    fn ge_glyph(
        &self,
        cx: &mut Cx,
        glyph_ids: &[i32],
        x: &[f64],
        y: &[f64],
        font: Root<'_>,
        size: f64,
        colour: i32,
        rot: f64,
        dev: GeDevice,
    ) -> RResult<()> {
        let dd = dev_ptr(dev);
        let n = glyph_ids.len().min(x.len()).min(y.len()) as c_int;
        let gp = glyph_ids.as_ptr().cast_mut();
        let xp = x.as_ptr().cast_mut();
        let yp = y.as_ptr().cast_mut();
        let font_s = font.bind(cx).sexp().to_c();
        with_c_device_roots(cx, &[font], move || {
            // SAFETY: slices and `font` are alive/pinned across `with_c_device_roots`.
            unsafe { GEGlyph(n, gp, xp, yp, font_s, size, colour, rot, dd) };
        })
    }

    fn ge_fill(&self, cx: &mut Cx, path: Root<'_>, rule: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<()> {
        let c_gc = to_c_gc(cx, gc);
        let path_s = path.bind(cx).sexp();
        ge_fill(cx, path_s, rule, &c_gc, dev_ptr(dev))
    }

    fn ge_stroke(&self, cx: &mut Cx, path: Root<'_>, gc: &GContext<'_>, dev: GeDevice) -> RResult<()> {
        let c_gc = to_c_gc(cx, gc);
        let path_s = path.bind(cx).sexp();
        ge_stroke(cx, path_s, &c_gc, dev_ptr(dev))
    }

    fn ge_fill_stroke(&self, cx: &mut Cx, path: Root<'_>, rule: i32, gc: &GContext<'_>, dev: GeDevice) -> RResult<()> {
        let c_gc = to_c_gc(cx, gc);
        let path_s = path.bind(cx).sexp();
        ge_fill_stroke(cx, path_s, rule, &c_gc, dev_ptr(dev))
    }

    fn compute_xspline_points(
        &self,
        cx: &mut Cx,
        x: &[f64],
        y: &[f64],
        s: &[f64],
        open: bool,
        rep_ends: bool,
        draw: bool,
        gc: Option<&GContext<'_>>,
        dev: GeDevice,
    ) -> RResult<(Vec<f64>, Vec<f64>)> {
        let dd = dev_ptr(dev);
        match gc {
            Some(g) => {
                let c_gc = to_c_gc(cx, g);
                compute_xspline(cx, x, y, s, open, rep_ends, draw, &c_gc, dd)
            }
            None => compute_xspline(cx, x, y, s, open, rep_ends, draw, std::ptr::null(), dd),
        }
    }

    fn call_rgb_par3(&self, cx: &mut Cx, x: Root<'_>, i: i32, bg: u32) -> RResult<u32> {
        let xs = x.bind(cx).sexp();
        call_rgb_par3(cx, xs, i, bg as c_uint)
    }

    fn call_col2name(&self, cx: &mut Cx, col: u32) -> RResult<String> {
        let p = call_col2name(cx, col as c_uint)?;
        if p.is_null() {
            return Ok(String::new());
        }
        // SAFETY: `col2name` returns a NUL-terminated C string.
        Ok(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }

    fn call_str2col(&self, cx: &mut Cx, s: &[u8]) -> RResult<u32> {
        let cs = CString::new(s).map_err(|_| cx.error("embedded nul in color string"))?;
        call_str2col(cx, cs.as_ptr())
    }

    fn ge_lty_par(&self, cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<i32> {
        ge_lty_par(cx, x, i)
    }

    fn ge_lty_get(&self, cx: &mut Cx, lty: i32) -> RResult<String> {
        let sx = ge_lty_get_impl(cx, lty)?;
        Ok(sexp_str0(cx, sx))
    }

    fn ge_lty_get_str(&self, lty: i32) -> String {
        ge_lty_get_str(lty)
    }

    fn ge_lend_par(&self, cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<i32> {
        ge_lend_par(cx, x, i)
    }

    fn ge_lend_get(&self, cx: &mut Cx, lend: i32) -> RResult<String> {
        let sx = ge_lend_get_impl(cx, lend)?;
        Ok(sexp_str0(cx, sx))
    }

    fn ge_ljoin_par(&self, cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<i32> {
        ge_ljoin_par(cx, x, i)
    }

    fn ge_ljoin_get(&self, cx: &mut Cx, ljoin: i32) -> RResult<String> {
        let sx = ge_ljoin_get_impl(cx, ljoin)?;
        Ok(sexp_str0(cx, sx))
    }

    fn ge_string_to_pch(&self, cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
        ge_string_to_pch_impl(cx, x)
    }

    fn g_pretty(&self, cx: &mut Cx, lo: &mut f64, up: &mut f64, ndiv: &mut i32) -> RResult<()> {
        g_pretty_impl(cx, lo, up, ndiv)
    }

    fn g_axis_pars(&self, cx: &mut Cx, min: &mut f64, max: &mut f64, n: &mut i32, log: bool, axis: i32) -> RResult<()> {
        g_axis_pars_impl(cx, min, max, n, log, axis)
    }

    fn create_at_vector_vals(
        &self,
        cx: &mut Cx,
        ax: &[f64; 3],
        usr: Option<[f64; 2]>,
        nint: i32,
        logflag: bool,
    ) -> RResult<Vec<f64>> {
        create_at_vector_vals(cx, ax, usr, nint, logflag)
    }

    fn grid_atom(&self, z: &[f64]) -> f64 {
        grid_atom(z)
    }

    fn trace_contour_level(
        &self,
        x: &[f64],
        y: &[f64],
        z: &[f64],
        nx: usize,
        ny: usize,
        level: f64,
        atom: f64,
    ) -> Vec<(Vec<f64>, Vec<f64>)> {
        trace_contour_level_pub(x, y, z, nx, ny, level, atom)
    }
}
