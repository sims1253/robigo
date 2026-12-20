//! Wrapper stubs delegating to core graphics engine & headless platform hooks
//! (`X11`, `savePlot`, `bmVersion`, `contourLines`, `getSnapshot`, `playSnapshot`,
//! `getGraphicsEvent`, `getGraphicsEventEnv`, `setGraphicsEventEnv`, `devAskNewPage`).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/stubs.c`.

use super::run_native;
use crate::graphics::devices::current_device_impl;
use robigo_heap::NA_LOGICAL;
use robigo_rtcore::{Lgl, Ref, Sexp};

/// Helper: unwrap `CDR(args)` for `.External2` routines (`call, op, args, env`).
#[inline]
unsafe fn cdr(args: Sexp) -> Sexp {
    // SAFETY: caller passes a valid pairlist SEXP.
    unsafe { args.cdr() }
}

/// `.External2(C_X11, ...)`.
// R: stubs.c:X11
pub(super) extern "C" fn x11(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp {
    // SAFETY: delegates directly to the C API export `do_X11`.
    unsafe { crate::support::do_X11(call, op, cdr(args), env) }
}

/// `.External2(C_savePlot, ...)`.
// R: stubs.c:savePlot
pub(super) extern "C" fn save_plot(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp {
    // SAFETY: delegates directly to the C API export `do_saveplot`.
    unsafe { crate::support::do_saveplot(call, op, cdr(args), env) }
}

/// Windows GUI grDevices stubs (`bringToTop`, `msgWindow`).
#[cfg(windows)]
pub(super) extern "C" fn win_unimpl_call2(_a: Sexp, _b: Sexp) -> Sexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe { run_native::<Sexp>(|cx| Err(crate::errors::not_yet(cx, "Windows graphics window device"))) }
}

/// Windows `devga` stub.
#[cfg(windows)]
pub(super) extern "C" fn win_unimpl_ext(_call: Sexp, _op: Sexp, _args: Sexp, _env: Sexp) -> Sexp {
    // SAFETY: called via `.External2` on the isolate's thread.
    unsafe { run_native::<Sexp>(|cx| Err(crate::errors::not_yet(cx, "windows() graphics device"))) }
}

/// `.Call(C_bmVersion)`.
// R: stubs.c:bmVersion
pub(super) extern "C" fn bm_version() -> Sexp {
    // SAFETY: delegates directly to the C API export `do_bmVersion`.
    unsafe { crate::support::do_bmVersion() }
}

/// `.External2(C_contourLines, x, y, z, levels)`.
// R: stubs.c:contourLines
pub(super) extern "C" fn contour_lines(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp {
    // SAFETY: delegates directly to the C API export `do_contourLines`.
    unsafe { crate::graphics::axis_contour::do_contourLines(call, op, cdr(args), env) }
}

/// `.External2(C_getSnapshot)`.
// R: stubs.c:getSnapshot
pub(super) extern "C" fn get_snapshot(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp {
    // SAFETY: delegates directly to the C API export `do_getSnapshot`.
    unsafe { crate::graphics::engine::do_getSnapshot(call, op, cdr(args), env) }
}

/// `.External2(C_playSnapshot, snap)`.
// R: stubs.c:playSnapshot
pub(super) extern "C" fn play_snapshot(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp {
    // SAFETY: delegates directly to the C API export `do_playSnapshot`.
    unsafe { crate::graphics::engine::do_playSnapshot(call, op, cdr(args), env) }
}

/// `.External2(C_getGraphicsEvent, prompt)`.
// R: stubs.c:getGraphicsEvent
pub(super) extern "C" fn get_graphics_event(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp {
    // SAFETY: delegates directly to the C API export `do_getGraphicsEvent`.
    unsafe { crate::graphics::devices::do_getGraphicsEvent(call, op, cdr(args), env) }
}

/// `.External2(C_getGraphicsEventEnv, which)`.
// R: stubs.c:getGraphicsEventEnv
pub(super) extern "C" fn get_graphics_event_env(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp {
    // SAFETY: delegates directly to the C API export `do_getGraphicsEventEnv`.
    unsafe { crate::graphics::devices::do_getGraphicsEventEnv(call, op, cdr(args), env) }
}

/// `.External2(C_setGraphicsEventEnv, which, env)`.
// R: stubs.c:setGraphicsEventEnv
pub(super) extern "C" fn set_graphics_event_env(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp {
    // SAFETY: delegates directly to the C API export `do_setGraphicsEventEnv`.
    unsafe { crate::graphics::devices::do_setGraphicsEventEnv(call, op, cdr(args), env) }
}

/// `.External2(C_devAskNewPage, ask)`.
// R: stubs.c:devAskNewPage
pub(super) extern "C" fn dev_ask_new_page(_call: Sexp, _op: Sexp, args: Sexp, _env: Sexp) -> Sexp {
    // SAFETY: called via `.External2` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let gdd = current_device_impl(cx)?;
            let old_ask = (*gdd).ask;
            let rest = cdr(args);
            let ask_s = if rest.is_null() || rest == cx.nil().sexp() { cx.nil().sexp() } else { rest.car() };
            if ask_s != cx.nil().sexp() {
                let ask = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(ask_s, cx));
                if ask == NA_LOGICAL {
                    return Err(cx.error("invalid 'ask' argument"));
                }
                (*gdd).ask = ask;
                cx.set_visible(false);
                crate::support::sync_visible_to_c(cx);
            } else {
                cx.set_visible(true);
                crate::support::sync_visible_to_c(cx);
            }
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl(old_ask)])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}
