//! Base graphics system registration and engine event callback (`base.c`).
//!
//! Ported from GNU R 4.6.2 `src/library/graphics/src/base.c`.

use super::engine::g_reset;
use super::gpar::{
    BaseSystemState, GPar, MAX_LAYOUT_CELLS, MAX_LAYOUT_COLS, MAX_LAYOUT_ROWS, alloc_bss, free_bss, g_init, with_bss,
    with_bss_mut,
};
use super::helpers::{is_nil, mk_lgl_scalar, mk_raw_root};
use crate::ge::{
    GE_CHECK_PLOT, GE_COPY_STATE, GE_FINALISE_STATE, GE_INIT_STATE, GE_RESTORE_SNAPSHOT_STATE, GE_RESTORE_STATE,
    GE_SAVE_SNAPSHOT_STATE, GE_SAVE_STATE, GE_SCALE_PS, GeDevice, ge_host,
};
use robigo_rtcore::{Char, Cx, Encoding, RResult, Ref, Root, Sexp};
use std::ffi::c_int;

/// `base.c:restoredpSaved(pGEDevDesc dd)`.
// R: base.c:restoredpSaved
pub fn restore_dp_saved(cx: &mut Cx, dd: GeDevice) -> RResult<()> {
    with_bss_mut(cx, dd, |bss| {
        let dp = &mut bss.dp;
        let gp = &mut bss.gp;
        let s = &bss.dp_saved;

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
    })
}

/// `base.c:baseCallback(GEevent task, pGEDevDesc dd, SEXP data)`.
// R: base.c:baseCallback
pub fn base_callback_impl(cx: &mut Cx, task: c_int, dd: GeDevice, data: Option<Root<'_>>) -> RResult<Sexp> {
    let idx = ge_host(cx).base_register_index(cx);
    let nil = cx.nil().sexp();
    match task {
        GE_FINALISE_STATE => {
            if idx >= 0
                && !dd.is_null()
                && let Some(tag) = ge_host(cx).system_tag(cx, dd, idx)
            {
                free_bss(cx, tag);
                ge_host(cx).set_system_tag(cx, dd, idx, 0);
            }
            Ok(nil)
        }
        GE_INIT_STATE => {
            if idx < 0 || dd.is_null() {
                return Ok(nil);
            }
            let metrics = ge_host(cx).dev_metrics(cx, dd);
            if !metrics.valid {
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
            bss.dp.ps = metrics.startps;
            bss.dp.col = metrics.startcol as u32;
            bss.dp.fg = metrics.startcol as u32;
            bss.dp.bg = metrics.startfill as u32;
            bss.dp.font = metrics.startfont;
            bss.dp.lty = metrics.startlty;
            bss.dp.gamma = metrics.startgamma;
            bss.gp = bss.dp;
            bss.base_device = 0;
            let tag = alloc_bss(cx, bss);
            if !ge_host(cx).set_system_tag(cx, dd, idx, tag) {
                free_bss(cx, tag);
                return Ok(nil);
            }
            g_reset(cx, dd)?;
            // Return `R_BlankString` to indicate success.
            cx.scope(|cx, s| {
                let r = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.mk_char(b"", Encoding::Native)?.into())))?;
                Ok(r.bind(cx).sexp())
            })
        }
        GE_COPY_STATE => {
            let curdd = ge_host(cx).current_device(cx)?;
            let saved = with_bss(cx, dd, |bss| bss.dp_saved)?;
            with_bss_mut(cx, curdd, |bss2| {
                bss2.dp_saved = saved;
            })?;
            restore_dp_saved(cx, curdd)?;
            with_bss_mut(cx, curdd, |bss2| {
                bss2.gp = bss2.dp;
            })?;
            g_reset(cx, curdd)?;
            Ok(nil)
        }
        GE_SAVE_STATE => {
            with_bss_mut(cx, dd, |bss| {
                bss.dp_saved = bss.dp;
            })?;
            Ok(nil)
        }
        GE_RESTORE_STATE => {
            restore_dp_saved(cx, dd)?;
            with_bss_mut(cx, dd, |bss| {
                bss.gp = bss.dp;
            })?;
            g_reset(cx, dd)?;
            Ok(nil)
        }
        GE_SAVE_SNAPSHOT_STATE => {
            let bytes: Vec<u8> = with_bss(cx, dd, |bss| bss.dp_saved.to_snapshot_bytes())?;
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
                with_bss_mut(cx, dd, |bss| {
                    bss.dp_saved = gp;
                })?;
                restore_dp_saved(cx, dd)?;
                with_bss_mut(cx, dd, |bss| {
                    bss.gp = bss.dp;
                    bss.base_device = 0;
                })?;
                g_reset(cx, dd)?;
            }
            Ok(nil)
        }
        GE_CHECK_PLOT => {
            let ok =
                with_bss(
                    cx,
                    dd,
                    |bss| {
                        if bss.base_device != 0 { bss.gp.state == 1 && bss.gp.valid != 0 } else { true }
                    },
                )?;
            mk_lgl_scalar(cx, ok as i32)
        }
        GE_SCALE_PS => {
            let rf = data.and_then(|d| d.bind(cx).as_vector::<f64>().and_then(|rv| (rv.len() == 1).then(|| rv.get(0))));
            let Some(rf) = rf else {
                return Err(cx.error("event 'GE_ScalePS' requires a single numeric (double) value"));
            };
            with_bss_mut(cx, dd, |bss| {
                bss.dp.scale *= rf;
                bss.dp_saved.scale *= rf;
            })?;
            Ok(nil)
        }
        _ => Ok(nil),
    }
}

/// `base.c:registerBase(void)`.
// R: base.c:registerBase
pub fn register_base(cx: &mut Cx) -> RResult<()> {
    let idx = ge_host(cx).register_base_system(cx)?;
    ge_host(cx).set_base_register_index(cx, idx);
    Ok(())
}

/// Whether `cb` is the built-in `graphics` base system callback registered by
/// `R_init_graphics`.
pub(crate) fn is_base_callback(cb: crate::graphics::abi::GEcallback) -> bool {
    cb as usize == super::robigo_graphics_base_callback as *const () as usize
}

/// `base.c:unregisterBase(void)`.
// R: base.c:unregisterBase
pub fn unregister_base(cx: &mut Cx) -> RResult<()> {
    let idx = ge_host(cx).base_register_index(cx);
    if idx >= 0 {
        ge_host(cx).unregister_system(cx, idx);
        ge_host(cx).set_base_register_index(cx, -1);
    }
    Ok(())
}
