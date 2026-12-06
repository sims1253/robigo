//! Base graphics system registration and engine event callback (`base.c`).
//!
//! Ported from GNU R 4.6.2 `src/library/graphics/src/base.c`.

use super::engine::g_reset;
use super::gpar::{
    BaseSystemState, GPar, MAX_LAYOUT_CELLS, MAX_LAYOUT_COLS, MAX_LAYOUT_ROWS, bss_ptr, copy_gpar, dp_saved_ptr, dpptr,
    g_init, gpptr,
};
use super::helpers::{is_nil, mk_lgl_scalar, mk_raw_root};
use crate::graphics::abi::{
    GE_CHECK_PLOT, GE_COPY_STATE, GE_FINALISE_STATE, GE_INIT_STATE, GE_RESTORE_SNAPSHOT_STATE, GE_RESTORE_STATE,
    GE_SAVE_SNAPSHOT_STATE, GE_SAVE_STATE, GE_SCALE_PS, GEDevDesc,
};
use crate::graphics::devices::current_device_impl;
use crate::graphics::engine::{register_system_impl, unregister_system_impl};
use crate::graphics::state::graphics_state;
use robigo_rtcore::{Char, Cx, Encoding, RResult, Ref, Root, Sexp};
use std::ffi::c_int;

/// `base.c:restoredpSaved(pGEDevDesc dd)`.
// R: base.c:restoredpSaved
pub fn restore_dp_saved(cx: &mut Cx, dd: *mut GEDevDesc) -> RResult<()> {
    let dp_p = dpptr(cx, dd)?;
    let gp_p = gpptr(cx, dd)?;
    let saved_p = dp_saved_ptr(cx, dd)?;
    // SAFETY: `dp_p`, `gp_p`, `saved_p` are disjoint fields inside `BaseSystemState`.
    unsafe {
        let dp = &mut *dp_p;
        let gp = &mut *gp_p;
        let s = &*saved_p;

        dp.state = s.state;
        dp.adj = s.adj;
        dp.ann = s.ann;
        dp.bg = s.bg;
        dp.bty = s.bty;
        dp.cex = s.cex;
        gp.lheight = s.lheight;
        dp.col = s.col;
        dp.crt = s.crt;
        dp.err = s.err;
        dp.fg = s.fg;
        dp.family = s.family;
        dp.font = s.font;
        dp.gamma = s.gamma;
        dp.lab = s.lab;
        dp.las = s.las;
        dp.lty = s.lty;
        dp.lwd = s.lwd;
        dp.lend = s.lend;
        dp.ljoin = s.ljoin;
        dp.lmitre = s.lmitre;
        dp.mgp = s.mgp;
        dp.mkh = s.mkh;
        dp.pch = s.pch;
        dp.ps = s.ps;
        dp.smo = s.smo;
        dp.srt = s.srt;
        dp.tck = s.tck;
        dp.tcl = s.tcl;
        dp.xaxp = s.xaxp;
        dp.xaxs = s.xaxs;
        dp.xaxt = s.xaxt;
        dp.xpd = s.xpd;
        dp.xlog = s.xlog;
        dp.yaxp = s.yaxp;
        dp.yaxs = s.yaxs;
        dp.yaxt = s.yaxt;
        dp.ylog = s.ylog;
        dp.cexbase = s.cexbase;
        dp.cexmain = s.cexmain;
        dp.cexlab = s.cexlab;
        dp.cexsub = s.cexsub;
        dp.cexaxis = s.cexaxis;
        dp.fontmain = s.fontmain;
        dp.fontlab = s.fontlab;
        dp.fontsub = s.fontsub;
        dp.fontaxis = s.fontaxis;
        dp.colmain = s.colmain;
        dp.collab = s.collab;
        dp.colsub = s.colsub;
        dp.colaxis = s.colaxis;

        dp.devmode = s.devmode;
        dp.fig = s.fig;
        dp.fin = s.fin;
        dp.f_units = s.f_units;
        dp.default_figure = s.default_figure;
        dp.mar = s.mar;
        dp.mai = s.mai;
        dp.m_units = s.m_units;
        dp.mex = s.mex;
        let nr = s.numrows;
        let nc = s.numcols;
        dp.numrows = nr;
        dp.numcols = nc;
        dp.current_figure = s.current_figure;
        dp.last_figure = s.last_figure;
        let nr_u = (nr.max(0) as usize).min(MAX_LAYOUT_ROWS);
        let nc_u = (nc.max(0) as usize).min(MAX_LAYOUT_COLS);
        for i in 0..nr_u {
            dp.heights[i] = s.heights[i];
            dp.cm_heights[i] = s.cm_heights[i];
        }
        for j in 0..nc_u {
            dp.widths[j] = s.widths[j];
            dp.cm_widths[j] = s.cm_widths[j];
        }
        let ncells = (nr.max(0) as usize).saturating_mul(nc.max(0) as usize).min(MAX_LAYOUT_CELLS);
        for i in 0..ncells {
            dp.order[i] = s.order[i];
            dp.respect[i] = s.respect[i];
        }
        dp.rspct = s.rspct;
        dp.layout = s.layout;
        dp.mfind = s.mfind;
        dp.new = s.new;
        dp.oma = s.oma;
        dp.omi = s.omi;
        dp.omd = s.omd;
        dp.o_units = s.o_units;
        dp.plt = s.plt;
        dp.pin = s.pin;
        dp.p_units = s.p_units;
        dp.default_plot = s.default_plot;
        dp.pty = s.pty;
        dp.usr = s.usr;
        dp.logusr = s.logusr;
    }
    Ok(())
}

/// `base.c:baseCallback(GEevent task, pGEDevDesc dd, SEXP data)`.
// R: base.c:baseCallback
pub fn base_callback_impl(cx: &mut Cx, task: c_int, dd: *mut GEDevDesc, data: Option<Root<'_>>) -> RResult<Sexp> {
    let idx = graphics_state(cx).base_register_index.get();
    let nil = cx.nil().sexp();
    match task {
        GE_FINALISE_STATE => {
            if idx >= 0 && !dd.is_null() {
                // SAFETY: `dd` is a live `GEDevDesc` and `idx` is registered.
                unsafe {
                    let sd = (*dd).gesd[idx as usize];
                    if !sd.is_null() && !(*sd).system_specific.is_null() {
                        drop(Box::from_raw((*sd).system_specific.cast::<BaseSystemState>()));
                        (*sd).system_specific = std::ptr::null_mut();
                    }
                }
            }
            Ok(nil)
        }
        GE_INIT_STATE => {
            if idx < 0 || dd.is_null() {
                return Ok(nil);
            }
            // SAFETY: `dd` and `dev` are live.
            let (sd, dev) = unsafe { ((*dd).gesd[idx as usize], (*dd).dev) };
            if sd.is_null() || dev.is_null() {
                return Ok(nil);
            }
            let mut bss = Box::new(BaseSystemState {
                dp: GPar::zeroed(),
                gp: GPar::zeroed(),
                dp_saved: GPar::zeroed(),
                base_device: 0,
                saved_pars: GPar::zeroed(),
            });
            g_init(&mut bss.dp);
            // SAFETY: `dev` is a live `DevDesc`.
            unsafe {
                bss.dp.ps = (*dev).startps;
                bss.dp.col = (*dev).startcol as u32;
                bss.dp.fg = (*dev).startcol as u32;
                bss.dp.bg = (*dev).startfill as u32;
                bss.dp.font = (*dev).startfont;
                bss.dp.lty = (*dev).startlty;
                bss.dp.gamma = (*dev).startgamma;
            }
            bss.gp = bss.dp;
            bss.base_device = 0;
            // SAFETY: store owned `Box<BaseSystemState>` in `sd->system_specific`, freed on `GE_FINALISE_STATE`.
            unsafe {
                (*sd).system_specific = Box::into_raw(bss).cast();
            }
            g_reset(cx, dd)?;
            // Return `R_BlankString` to indicate success.
            cx.scope(|cx, s| {
                let r = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.mk_char(b"", Encoding::Native)?.into())))?;
                Ok(r.bind(cx).sexp())
            })
        }
        GE_COPY_STATE => {
            let curdd = current_device_impl(cx)?;
            let bss = bss_ptr(cx, dd)?;
            let bss2 = bss_ptr(cx, curdd)?;
            // SAFETY: `bss` and `bss2` are live `BaseSystemState`s.
            unsafe {
                copy_gpar(&(*bss).dp_saved, &mut (*bss2).dp_saved);
            }
            restore_dp_saved(cx, curdd)?;
            // SAFETY: `bss2` is live.
            unsafe {
                copy_gpar(&(*bss2).dp, &mut (*bss2).gp);
            }
            g_reset(cx, curdd)?;
            Ok(nil)
        }
        GE_SAVE_STATE => {
            let bss = bss_ptr(cx, dd)?;
            // SAFETY: `bss` is live.
            unsafe {
                copy_gpar(&(*bss).dp, &mut (*bss).dp_saved);
            }
            Ok(nil)
        }
        GE_RESTORE_STATE => {
            let bss = bss_ptr(cx, dd)?;
            restore_dp_saved(cx, dd)?;
            // SAFETY: `bss` is live.
            unsafe {
                copy_gpar(&(*bss).dp, &mut (*bss).gp);
            }
            g_reset(cx, dd)?;
            Ok(nil)
        }
        GE_SAVE_SNAPSHOT_STATE => {
            let bss = bss_ptr(cx, dd)?;
            // SAFETY: `bss` is a live `BaseSystemState` owned by this isolate.
            let bytes: Vec<u8> = unsafe { (*bss).dp_saved.to_snapshot_bytes() };
            cx.scope(|cx, s| {
                let raw = mk_raw_root(cx, s, &bytes)?;
                let pkg = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"graphics", Encoding::Native)))?;
                robigo_rtbuiltins::attrib::set::set_attrib(cx, raw, b"pkgName", pkg)?;
                Ok(raw.bind(cx).sexp())
            })
        }
        GE_RESTORE_SNAPSHOT_STATE => {
            let Some(data) = data else {
                return Ok(nil);
            };
            let nbytes = std::mem::size_of::<GPar>();
            let parsed_gpar: Option<GPar> = cx.scope(|cx, s| -> RResult<Option<GPar>> {
                let eng_ver = robigo_rtbuiltins::attrib::get_value(data.bind(cx), b"engineVersion");
                let Some(lv) = data.bind(cx).as_vector::<Ref<'_>>() else {
                    return Ok(None);
                };
                let n_state = lv.len().saturating_sub(1);
                let mut gstate: Option<Ref<'_>> = None;
                if eng_ver.is_none() {
                    if lv.len() > 1 {
                        gstate = Some(lv.get(1));
                    }
                } else {
                    for i in 0..n_state {
                        let st = lv.get(i + 1);
                        if let Some(pn) = robigo_rtbuiltins::attrib::get_value(st, b"pkgName")
                            && let Some(sv) = pn.as_vector::<Char<'_>>()
                            && !sv.is_empty()
                            && sv.get(0).bytes() == b"graphics"
                        {
                            gstate = Some(st);
                        }
                    }
                }
                let Some(gs_ref) = gstate else {
                    return Ok(None);
                };
                if is_nil(gs_ref) {
                    return Ok(None);
                }
                let _ = s;
                let Some(rv) = gs_ref.as_vector::<u8>() else {
                    return Err(cx.error("Incompatible graphics state"));
                };
                if rv.len() != nbytes {
                    return Err(cx.error("Incompatible graphics state"));
                }
                let mut buf = vec![0u8; nbytes];
                for (i, slot) in buf.iter_mut().enumerate() {
                    *slot = rv.get(i);
                }
                let Some(gp) = GPar::from_snapshot_bytes(&buf) else {
                    return Err(cx.error("Incompatible graphics state"));
                };
                Ok(Some(gp))
            })?;
            if let Some(gp) = parsed_gpar {
                let bss = bss_ptr(cx, dd)?;
                // SAFETY: `bss` is live and `gp` has been validated by `GPar::from_snapshot_bytes`.
                unsafe {
                    (*bss).dp_saved = gp;
                }
                restore_dp_saved(cx, dd)?;
                // SAFETY: `bss` is live.
                unsafe {
                    copy_gpar(&(*bss).dp, &mut (*bss).gp);
                    (*bss).base_device = 0;
                }
                g_reset(cx, dd)?;
            }
            Ok(nil)
        }
        GE_CHECK_PLOT => {
            let bss = bss_ptr(cx, dd)?;
            // SAFETY: `bss` is live.
            let ok =
                // SAFETY: `dd` is a live `GEDevDesc` with registered base graphics state.
                unsafe { if (*bss).base_device != 0 { (*bss).gp.state == 1 && (*bss).gp.valid != 0 } else { true } };
            mk_lgl_scalar(cx, ok as i32)
        }
        GE_SCALE_PS => {
            let bss = bss_ptr(cx, dd)?;
            let rf = data.and_then(|d| d.bind(cx).as_vector::<f64>().and_then(|rv| (rv.len() == 1).then(|| rv.get(0))));
            let Some(rf) = rf else {
                return Err(cx.error("event 'GE_ScalePS' requires a single numeric (double) value"));
            };
            // SAFETY: `bss` is live.
            unsafe {
                (*bss).dp.scale *= rf;
                (*bss).dp_saved.scale *= rf;
            }
            Ok(nil)
        }
        _ => Ok(nil),
    }
}

/// `base.c:registerBase(void)`.
// R: base.c:registerBase
pub fn register_base(cx: &mut Cx) -> RResult<()> {
    let idx_ptr = graphics_state(cx).base_register_index.as_ptr();
    // SAFETY: `robigo_graphics_base_callback` has identical C ABI to `GEcallback`
    // (`(c_int, *mut GEDevDesc, Sexp) -> Sexp`, with `OrNull` transparent over `Sexp`).
    let cb: crate::graphics::abi::GEcallback =
        // SAFETY: live `GEDevDesc` / `GPar` owned by this isolate.
        unsafe { std::mem::transmute(super::robigo_graphics_base_callback as *const ()) };
    register_system_impl(cx, cb, idx_ptr)
}

/// `base.c:unregisterBase(void)`.
// R: base.c:unregisterBase
pub fn unregister_base(cx: &mut Cx) -> RResult<()> {
    let idx = graphics_state(cx).base_register_index.get();
    if idx >= 0 {
        unregister_system_impl(cx, idx)?;
        graphics_state(cx).base_register_index.set(-1);
    }
    Ok(())
}
