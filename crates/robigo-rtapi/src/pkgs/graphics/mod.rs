#![allow(dead_code)]
//! Pure-Rust port of GNU R 4.6.2's `graphics` base-package native library (`graphics.so`).
//!
//! Ported from `R-4.6.2/src/library/graphics/src/{init.c, base.c, graphics.c,
//! par.c, par-common.c, plot.c, plot3d.c, stem.c}`.

mod base;
mod engine;
mod gpar;
mod helpers;
mod par;
mod plot;
mod plot3d;
mod stem;

use crate::entry;
use crate::entry::OrNull;
use crate::graphics::abi::GEDevDesc;
use crate::rdynload::{DllInfo, Routine};
use robigo_rtcore::{Cx, RResult, Sexp};
use std::ffi::{c_int, c_void};

entry! {
    /// Base graphics engine callback (`base.c:baseCallback`).
    [3] fn robigo_graphics_base_callback(task: c_int, dd: *mut c_void, data: OrNull) -> Sexp => |cx, _s| {
        base::base_callback_impl(cx, task, dd.cast::<GEDevDesc>(), data)
    }

    // ---- CallEntries (4) ----------------------------------------------------

    [0] fn robigo_graphics_C_contourDef() -> Sexp => |cx, _s| {
        plot3d::c_contour_def(cx)
    }

    [4] fn robigo_graphics_C_StemLeaf(x: Sexp, scale: Sexp, swidth: Sexp, atom: Sexp) -> Sexp => |cx, _s| {
        stem::c_stem_leaf(cx, x, scale, swidth, atom)
    }

    [4] fn robigo_graphics_C_BinCount(x: Sexp, breaks: Sexp, right: Sexp, lowest: Sexp) -> Sexp => |cx, _s| {
        stem::c_bin_count(cx, x, breaks, right, lowest)
    }

    [0] fn robigo_graphics_RunregisterBase() -> Sexp => |cx, _s| {
        base::unregister_base(cx)?;
        Ok(cx.nil().sexp())
    }

    // ---- ExtEntries (33) ----------------------------------------------------

    [1] fn robigo_graphics_C_contour(args: Sexp) -> Sexp => |cx, _s| {
        plot3d::c_contour(cx, args)
    }

    [1] fn robigo_graphics_C_filledcontour(args: Sexp) -> Sexp => |cx, _s| {
        plot3d::c_filledcontour(cx, args)
    }

    [1] fn robigo_graphics_C_image(args: Sexp) -> Sexp => |cx, _s| {
        plot3d::c_image(cx, args)
    }

    [1] fn robigo_graphics_C_persp(args: Sexp) -> Sexp => |cx, _s| {
        plot3d::c_persp(cx, args)
    }

    [1] fn robigo_graphics_C_abline(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_abline(cx, args)
    }

    [1] fn robigo_graphics_C_axis(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_axis(cx, args)
    }

    [1] fn robigo_graphics_C_arrows(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_arrows(cx, args)
    }

    [1] fn robigo_graphics_C_box(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_box(cx, args)
    }

    [1] fn robigo_graphics_C_clip(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_clip(cx, args)
    }

    [1] fn robigo_graphics_C_convertX(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_convert_x(cx, args)
    }

    [1] fn robigo_graphics_C_convertY(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_convert_y(cx, args)
    }

    [1] fn robigo_graphics_C_dend(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_dend(cx, args)
    }

    [1] fn robigo_graphics_C_dendwindow(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_dendwindow(cx, args)
    }

    [1] fn robigo_graphics_C_erase(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_erase(cx, args)
    }

    [1] fn robigo_graphics_C_layout(args: Sexp) -> Sexp => |cx, _s| {
        par::c_layout(cx, args)
    }

    [1] fn robigo_graphics_C_mtext(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_mtext(cx, args)
    }

    [4] fn robigo_graphics_C_par(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, _s| {
        par::c_par(cx, call, op, args, rho)
    }

    [1] fn robigo_graphics_C_path(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_path(cx, args)
    }

    [1] fn robigo_graphics_C_plotXY(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_plot_xy(cx, args)
    }

    [1] fn robigo_graphics_C_plot_window(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_plot_window(cx, args)
    }

    [1] fn robigo_graphics_C_polygon(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_polygon(cx, args)
    }

    [1] fn robigo_graphics_C_raster(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_raster(cx, args)
    }

    [1] fn robigo_graphics_C_rect(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_rect(cx, args)
    }

    [1] fn robigo_graphics_C_segments(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_segments(cx, args)
    }

    [1] fn robigo_graphics_C_strHeight(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_str_height(cx, args)
    }

    [1] fn robigo_graphics_C_strWidth(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_str_width(cx, args)
    }

    [1] fn robigo_graphics_C_symbols(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_symbols(cx, args)
    }

    [1] fn robigo_graphics_C_text(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_text(cx, args)
    }

    [1] fn robigo_graphics_C_title(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_title(cx, args)
    }

    [1] fn robigo_graphics_C_xspline(args: Sexp) -> Sexp => |cx, _s| {
        plot::c_xspline(cx, args)
    }

    [4] fn robigo_graphics_C_plot_new(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, _s| {
        plot::c_plot_new(cx, call, op, args, rho)
    }

    [4] fn robigo_graphics_C_locator(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, _s| {
        plot::c_locator(cx, call, op, args, rho)
    }

    [4] fn robigo_graphics_C_identify(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, _s| {
        plot::c_identify(cx, call, op, args, rho)
    }
}

/// Whether `path` refers to the running `R_HOME`'s base `graphics` package DLL
/// (`<R_HOME>/library/graphics/libs[/<arch>]/graphics.so`) and that package is
/// installed (`<R_HOME>/library/graphics/DESCRIPTION` exists).
#[inline]
pub(crate) fn is_graphics_dll(path: &[u8]) -> bool {
    path.ends_with(b"/graphics.so") && is_graphics_dll_slow(path)
}

#[cold]
#[inline(never)]
fn is_graphics_dll_slow(path: &[u8]) -> bool {
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    let Some(r_home) = std::env::var_os("R_HOME") else {
        return false;
    };
    let r_home_path = Path::new(&r_home);
    if !r_home_path.join("library/graphics/DESCRIPTION").is_file() {
        return false;
    }
    let matches_base = |base: &Path| -> bool {
        let libs = base.join("library/graphics/libs");
        let libs_bytes = libs.as_os_str().as_bytes();
        let Some(rest) = path.strip_prefix(libs_bytes) else {
            return false;
        };
        if rest == b"/graphics.so" {
            return true;
        }
        if let Some(mid) = rest.strip_prefix(b"/").and_then(|r| r.strip_suffix(b"/graphics.so")) {
            if mid.is_empty() || mid == b"." || mid == b".." || mid.contains(&b'/') {
                return false;
            }
            return libs.join(<std::ffi::OsStr as OsStrExt>::from_bytes(mid)).is_dir();
        }
        false
    };
    if matches_base(r_home_path) {
        return true;
    }
    if let Ok(canon) = std::fs::canonicalize(r_home_path)
        && canon != r_home_path
    {
        return matches_base(&canon);
    }
    false
}

/// `init.c:R_init_graphics(DllInfo *dll)`.
// R: init.c:R_init_graphics
pub(crate) fn init(cx: &mut Cx, dll: &DllInfo) -> RResult<()> {
    let r = |name: &[u8], fun: *const c_void, num_args| Routine {
        name: name.to_vec(),
        fun,
        num_args,
        types: None,
        rust_fn: None,
    };
    let call_entries = Box::new([
        r(b"C_contourDef", robigo_graphics_C_contourDef as *const c_void, 0),
        r(b"C_StemLeaf", robigo_graphics_C_StemLeaf as *const c_void, 4),
        r(b"C_BinCount", robigo_graphics_C_BinCount as *const c_void, 4),
        r(b"RunregisterBase", robigo_graphics_RunregisterBase as *const c_void, 0),
    ]);
    let ext_entries = Box::new([
        r(b"C_contour", robigo_graphics_C_contour as *const c_void, -1),
        r(b"C_filledcontour", robigo_graphics_C_filledcontour as *const c_void, 5),
        r(b"C_image", robigo_graphics_C_image as *const c_void, 4),
        r(b"C_persp", robigo_graphics_C_persp as *const c_void, -1),
        r(b"C_abline", robigo_graphics_C_abline as *const c_void, -1),
        r(b"C_axis", robigo_graphics_C_axis as *const c_void, -1),
        r(b"C_arrows", robigo_graphics_C_arrows as *const c_void, -1),
        r(b"C_box", robigo_graphics_C_box as *const c_void, -1),
        r(b"C_clip", robigo_graphics_C_clip as *const c_void, -1),
        r(b"C_convertX", robigo_graphics_C_convertX as *const c_void, 3),
        r(b"C_convertY", robigo_graphics_C_convertY as *const c_void, 3),
        r(b"C_dend", robigo_graphics_C_dend as *const c_void, -1),
        r(b"C_dendwindow", robigo_graphics_C_dendwindow as *const c_void, -1),
        r(b"C_erase", robigo_graphics_C_erase as *const c_void, -1),
        r(b"C_layout", robigo_graphics_C_layout as *const c_void, -1),
        r(b"C_mtext", robigo_graphics_C_mtext as *const c_void, -1),
        r(b"C_par", robigo_graphics_C_par as *const c_void, -1),
        r(b"C_path", robigo_graphics_C_path as *const c_void, -1),
        r(b"C_plotXY", robigo_graphics_C_plotXY as *const c_void, -1),
        r(b"C_plot_window", robigo_graphics_C_plot_window as *const c_void, -1),
        r(b"C_polygon", robigo_graphics_C_polygon as *const c_void, -1),
        r(b"C_raster", robigo_graphics_C_raster as *const c_void, -1),
        r(b"C_rect", robigo_graphics_C_rect as *const c_void, -1),
        r(b"C_segments", robigo_graphics_C_segments as *const c_void, -1),
        r(b"C_strHeight", robigo_graphics_C_strHeight as *const c_void, -1),
        r(b"C_strWidth", robigo_graphics_C_strWidth as *const c_void, -1),
        r(b"C_symbols", robigo_graphics_C_symbols as *const c_void, -1),
        r(b"C_text", robigo_graphics_C_text as *const c_void, -1),
        r(b"C_title", robigo_graphics_C_title as *const c_void, -1),
        r(b"C_xspline", robigo_graphics_C_xspline as *const c_void, -1),
        r(b"C_plot_new", robigo_graphics_C_plot_new as *const c_void, 0),
        r(b"C_locator", robigo_graphics_C_locator as *const c_void, -1),
        r(b"C_identify", robigo_graphics_C_identify as *const c_void, -1),
    ]);
    dll.set_builtin_routines(call_entries, ext_entries);
    base::register_base(cx)
}

/// Built-in unload hook called when `graphics.so` is unloaded via `dyn.unload`.
pub(crate) fn unload(cx: &mut Cx) -> RResult<()> {
    base::unregister_base(cx)
}
