//! Pure-Rust replacement for GNU R 4.6.2's `grid.so` (`docs/g3.md` §10,
//! §14.2 M8 L4).
//!
//! Registered in-process by `rdynload.rs` when `dyn.load` loads `grid.so`,
//! avoiding `dlopen()` of GNU R's C shared library. All entry points delegate
//! to `#[cold]` implementations so startup (`--vanilla -e 1`) faults zero
//! extra `.text` pages.

use robigo_stdpkgs::grid::{draw, gpar, grid, path, points, state, typeset, unit};

#[allow(dead_code)]
mod callback_entry {
    use robigo_rtcore::Sexp;
    use robigo_stdpkgs::ge::GeDevice;
    use std::ffi::{c_int, c_void};

    crate::entry_internal! {
        [3] fn robigo_rtapi_grid_callback(task: c_int, dd: *mut c_void, data: Sexp) -> Sexp => |cx, s| {
            robigo_stdpkgs::grid::state::grid_callback_impl(cx, s, task, GeDevice::from_raw(dd as usize), data)
        }
    }
}

pub(crate) fn grid_callback_fn() -> crate::graphics::abi::GEcallback {
    // SAFETY: `robigo_rtapi_grid_callback` has the exact `GEcallback` ABI (`(c_int, *mut GEDevDesc, CSexp) -> CSexp`).
    unsafe {
        std::mem::transmute::<
            unsafe extern "C" fn(c_int, *mut c_void, robigo_rtcore::CSexp) -> robigo_rtcore::CSexp,
            crate::graphics::abi::GEcallback,
        >(callback_entry::robigo_rtapi_grid_callback)
    }
}

use crate::pkgs::call_def;
use crate::rdynload::DllInfo;
use robigo_rtcore::{Cx, RResult, Ref, Sexp};
use std::ffi::{c_int, c_void};

/// Populate the in-process `DllInfo` for `grid` matching `grid/src/register.c`.
// R: grid/src/register.c:R_init_grid
#[cold]
#[inline(never)]
pub(crate) fn init(_cx: &mut Cx, dll: &DllInfo) -> RResult<()> {
    let entries: &[(&[u8], *const c_void, i32)] = &[
        (b"initGrid", robigo_rtapi_grid_initGrid as *const c_void, 1),
        (b"killGrid", robigo_rtapi_grid_killGrid as *const c_void, 0),
        (b"gridDirty", robigo_rtapi_grid_gridDirty as *const c_void, 0),
        (b"currentViewport", robigo_rtapi_grid_currentViewport as *const c_void, 0),
        (b"setviewport", robigo_rtapi_grid_setviewport as *const c_void, 2),
        (b"downviewport", robigo_rtapi_grid_downviewport as *const c_void, 2),
        (b"downvppath", robigo_rtapi_grid_downvppath as *const c_void, 3),
        (b"unsetviewport", robigo_rtapi_grid_unsetviewport as *const c_void, 1),
        (b"upviewport", robigo_rtapi_grid_upviewport as *const c_void, 1),
        (b"getDisplayList", robigo_rtapi_grid_getDisplayList as *const c_void, 0),
        (b"setDisplayList", robigo_rtapi_grid_setDisplayList as *const c_void, 1),
        (b"getDLelt", robigo_rtapi_grid_getDLelt as *const c_void, 1),
        (b"setDLelt", robigo_rtapi_grid_setDLelt as *const c_void, 1),
        (b"getDLindex", robigo_rtapi_grid_getDLindex as *const c_void, 0),
        (b"setDLindex", robigo_rtapi_grid_setDLindex as *const c_void, 1),
        (b"getDLon", robigo_rtapi_grid_getDLon as *const c_void, 0),
        (b"setDLon", robigo_rtapi_grid_setDLon as *const c_void, 1),
        (b"getEngineDLon", robigo_rtapi_grid_getEngineDLon as *const c_void, 0),
        (b"setEngineDLon", robigo_rtapi_grid_setEngineDLon as *const c_void, 1),
        (b"setGridState", robigo_rtapi_grid_setGridState as *const c_void, 2),
        (b"getCurrentGrob", robigo_rtapi_grid_getCurrentGrob as *const c_void, 0),
        (b"setCurrentGrob", robigo_rtapi_grid_setCurrentGrob as *const c_void, 1),
        (b"getEngineRecording", robigo_rtapi_grid_getEngineRecording as *const c_void, 0),
        (b"setEngineRecording", robigo_rtapi_grid_setEngineRecording as *const c_void, 1),
        (b"currentGPar", robigo_rtapi_grid_currentGPar as *const c_void, 0),
        (b"newpagerecording", robigo_rtapi_grid_newpagerecording as *const c_void, 0),
        (b"newpage", robigo_rtapi_grid_newpage as *const c_void, 0),
        (b"clearDefinitions", robigo_rtapi_grid_clearDefinitions as *const c_void, 1),
        (b"initGPar", robigo_rtapi_grid_initGPar as *const c_void, 0),
        (b"initViewportStack", robigo_rtapi_grid_initViewportStack as *const c_void, 0),
        (b"initDisplayList", robigo_rtapi_grid_initDisplayList as *const c_void, 0),
        (b"moveTo", robigo_rtapi_grid_moveTo as *const c_void, 2),
        (b"lineTo", robigo_rtapi_grid_lineTo as *const c_void, 3),
        (b"lines", robigo_rtapi_grid_lines as *const c_void, 4),
        (b"segments", robigo_rtapi_grid_segments as *const c_void, 5),
        (b"arrows", robigo_rtapi_grid_arrows as *const c_void, 12),
        (b"path", robigo_rtapi_grid_path as *const c_void, 4),
        (b"polygon", robigo_rtapi_grid_polygon as *const c_void, 3),
        (b"xspline", robigo_rtapi_grid_xspline as *const c_void, 7),
        (b"circle", robigo_rtapi_grid_circle as *const c_void, 3),
        (b"rect", robigo_rtapi_grid_rect as *const c_void, 6),
        (b"raster", robigo_rtapi_grid_raster as *const c_void, 8),
        (b"cap", robigo_rtapi_grid_cap as *const c_void, 0),
        (b"text", robigo_rtapi_grid_text as *const c_void, 7),
        (b"points", robigo_rtapi_grid_points as *const c_void, 4),
        (b"clip", robigo_rtapi_grid_clip as *const c_void, 6),
        (b"pretty", robigo_rtapi_grid_pretty as *const c_void, 1),
        (b"pretty2", robigo_rtapi_grid_pretty2 as *const c_void, 2),
        (b"locator", robigo_rtapi_grid_locator as *const c_void, 0),
        (b"convert", robigo_rtapi_grid_convert as *const c_void, 4),
        (b"devLoc", robigo_rtapi_grid_devLoc as *const c_void, 3),
        (b"devDim", robigo_rtapi_grid_devDim as *const c_void, 3),
        (b"layoutRegion", robigo_rtapi_grid_layoutRegion as *const c_void, 2),
        (b"getGPar", robigo_rtapi_grid_getGPar as *const c_void, 0),
        (b"setGPar", robigo_rtapi_grid_setGPar as *const c_void, 1),
        (b"circleBounds", robigo_rtapi_grid_circleBounds as *const c_void, 4),
        (b"locnBounds", robigo_rtapi_grid_locnBounds as *const c_void, 3),
        (b"rectBounds", robigo_rtapi_grid_rect_bounds as *const c_void, 7),
        (b"textBounds", robigo_rtapi_grid_text_bounds as *const c_void, 7),
        (b"xsplineBounds", robigo_rtapi_grid_xspline_bounds as *const c_void, 8),
        (b"xsplinePoints", robigo_rtapi_grid_xspline_points as *const c_void, 8),
        (b"pointsPoints", robigo_rtapi_grid_pointsPoints as *const c_void, 5),
        (b"stringMetric", robigo_rtapi_grid_stringMetric as *const c_void, 1),
        (b"stroke", robigo_rtapi_grid_stroke as *const c_void, 1),
        (b"fill", robigo_rtapi_grid_fill as *const c_void, 2),
        (b"fillStroke", robigo_rtapi_grid_fillStroke as *const c_void, 2),
        (b"glyph", robigo_rtapi_grid_glyph as *const c_void, 4),
        (b"validUnits", robigo_rtapi_grid_validUnits as *const c_void, 1),
        (b"constructUnits", robigo_rtapi_grid_constructUnits as *const c_void, 3),
        (b"asUnit", robigo_rtapi_grid_asUnit as *const c_void, 1),
        (b"conformingUnits", robigo_rtapi_grid_conformingUnits as *const c_void, 1),
        (b"matchUnit", robigo_rtapi_grid_matchUnit as *const c_void, 2),
        (b"addUnits", robigo_rtapi_grid_addUnits as *const c_void, 2),
        (b"multUnits", robigo_rtapi_grid_multUnits as *const c_void, 2),
        (b"flipUnits", robigo_rtapi_grid_flipUnits as *const c_void, 1),
        (b"absoluteUnits", robigo_rtapi_grid_absoluteUnits as *const c_void, 1),
        (b"summaryUnits", robigo_rtapi_grid_summaryUnits as *const c_void, 2),
    ];
    dll.set_builtin_tables(
        Box::default(),
        entries.iter().map(|&(n, f, a)| call_def(n, f, a)).collect(),
        Box::default(),
        Box::default(),
    );
    Ok(())
}

const OP_ARROWS: c_int = 1;
const OP_XSPLINE: c_int = 2;
const OP_RECT: c_int = 3;
const OP_RASTER: c_int = 4;
const OP_TEXT: c_int = 5;
const OP_CLIP: c_int = 6;
const OP_RECT_BOUNDS: c_int = 7;
const OP_TEXT_BOUNDS: c_int = 8;
const OP_XSPLINE_BOUNDS: c_int = 9;
const OP_XSPLINE_POINTS: c_int = 10;

#[allow(dead_code)]
mod entries {
    use super::*;

    crate::entry_internal! {
        [1] fn robigo_rtapi_grid_initGrid(env: Sexp) -> Sexp => |cx, s| {
            grid::l_init_grid(cx, s, env)
        }
        [0] fn robigo_rtapi_grid_killGrid() -> Sexp => |cx, s| {
            grid::l_kill_grid(cx, s)
        }
        [0] fn robigo_rtapi_grid_gridDirty() -> Sexp => |cx, s| {
            grid::l_grid_dirty(cx, s)
        }
        [0] fn robigo_rtapi_grid_currentViewport() -> Sexp => |cx, s| {
            grid::l_current_viewport(cx, s)
        }
        [2] fn robigo_rtapi_grid_setviewport(vp: Sexp, has_parent: Sexp) -> Sexp => |cx, s| {
            grid::l_setviewport(cx, s, vp, has_parent)
        }
        [2] fn robigo_rtapi_grid_downviewport(name: Sexp, strict: Sexp) -> Sexp => |cx, s| {
            grid::l_downviewport(cx, s, name, strict)
        }
        [3] fn robigo_rtapi_grid_downvppath(path: Sexp, name: Sexp, strict: Sexp) -> Sexp => |cx, s| {
            grid::l_downvppath(cx, s, path, name, strict)
        }
        [1] fn robigo_rtapi_grid_unsetviewport(n: Sexp) -> Sexp => |cx, s| {
            grid::l_unsetviewport(cx, s, n)
        }
        [1] fn robigo_rtapi_grid_upviewport(n: Sexp) -> Sexp => |cx, s| {
            grid::l_upviewport(cx, s, n)
        }
        [0] fn robigo_rtapi_grid_getDisplayList() -> Sexp => |cx, s| {
            grid::l_get_display_list(cx, s)
        }
        [1] fn robigo_rtapi_grid_setDisplayList(dl: Sexp) -> Sexp => |cx, s| {
            grid::l_set_display_list(cx, s, dl)
        }
        [1] fn robigo_rtapi_grid_getDLelt(index: Sexp) -> Sexp => |cx, s| {
            grid::l_get_dl_elt(cx, s, index)
        }
        [1] fn robigo_rtapi_grid_setDLelt(value: Sexp) -> Sexp => |cx, s| {
            grid::l_set_dl_elt(cx, s, value)
        }
        [0] fn robigo_rtapi_grid_getDLindex() -> Sexp => |cx, s| {
            grid::l_get_dl_index(cx, s)
        }
        [1] fn robigo_rtapi_grid_setDLindex(index: Sexp) -> Sexp => |cx, s| {
            grid::l_set_dl_index(cx, s, index)
        }
        [0] fn robigo_rtapi_grid_getDLon() -> Sexp => |cx, s| {
            grid::l_get_dl_on(cx, s)
        }
        [1] fn robigo_rtapi_grid_setDLon(value: Sexp) -> Sexp => |cx, s| {
            grid::l_set_dl_on(cx, s, value)
        }
        [0] fn robigo_rtapi_grid_getEngineDLon() -> Sexp => |cx, s| {
            grid::l_get_engine_dl_on(cx, s)
        }
        [1] fn robigo_rtapi_grid_setEngineDLon(value: Sexp) -> Sexp => |cx, s| {
            grid::l_set_engine_dl_on(cx, s, value)
        }
        [2] fn robigo_rtapi_grid_setGridState(element_index: Sexp, value: Sexp) -> Sexp => |cx, s| {
            state::l_set_grid_state(cx, s, element_index, value)
        }
        [0] fn robigo_rtapi_grid_getCurrentGrob() -> Sexp => |cx, s| {
            grid::l_get_current_grob(cx, s)
        }
        [1] fn robigo_rtapi_grid_setCurrentGrob(value: Sexp) -> Sexp => |cx, s| {
            grid::l_set_current_grob(cx, s, value)
        }
        [0] fn robigo_rtapi_grid_getEngineRecording() -> Sexp => |cx, s| {
            grid::l_get_engine_recording(cx, s)
        }
        [1] fn robigo_rtapi_grid_setEngineRecording(value: Sexp) -> Sexp => |cx, s| {
            grid::l_set_engine_recording(cx, s, value)
        }
        [0] fn robigo_rtapi_grid_currentGPar() -> Sexp => |cx, s| {
            grid::l_current_gpar(cx, s)
        }
        [0] fn robigo_rtapi_grid_newpagerecording() -> Sexp => |cx, s| {
            grid::l_newpagerecording(cx, s)
        }
        [0] fn robigo_rtapi_grid_newpage() -> Sexp => |cx, s| {
            grid::l_newpage(cx, s)
        }
        [1] fn robigo_rtapi_grid_clearDefinitions(clear_groups: Sexp) -> Sexp => |cx, s| {
            grid::l_clear_definitions(cx, s, clear_groups)
        }
        [0] fn robigo_rtapi_grid_initGPar() -> Sexp => |cx, s| {
            grid::l_init_gpar(cx, s)
        }
        [0] fn robigo_rtapi_grid_initViewportStack() -> Sexp => |cx, s| {
            grid::l_init_viewport_stack(cx, s)
        }
        [0] fn robigo_rtapi_grid_initDisplayList() -> Sexp => |cx, s| {
            grid::l_init_display_list(cx, s)
        }
        [2] fn robigo_rtapi_grid_moveTo(x: Sexp, y: Sexp) -> Sexp => |cx, s| {
            draw::l_move_to(cx, s, x, y)
        }
        [3] fn robigo_rtapi_grid_lineTo(x: Sexp, y: Sexp, arrow: Sexp) -> Sexp => |cx, s| {
            draw::l_line_to(cx, s, x, y, arrow)
        }
        [4] fn robigo_rtapi_grid_lines(x: Sexp, y: Sexp, index: Sexp, arrow: Sexp) -> Sexp => |cx, s| {
            draw::l_lines(cx, s, x, y, index, arrow)
        }
        [5] fn robigo_rtapi_grid_segments(x0: Sexp, y0: Sexp, x1: Sexp, y1: Sexp, arrow: Sexp) -> Sexp => |cx, s| {
            draw::l_segments(cx, s, x0, y0, x1, y1, arrow)
        }
        [4] fn robigo_rtapi_grid_path(x: Sexp, y: Sexp, index: Sexp, rule: Sexp) -> Sexp => |cx, s| {
            draw::l_path(cx, s, x, y, index, rule)
        }
        [3] fn robigo_rtapi_grid_polygon(x: Sexp, y: Sexp, index: Sexp) -> Sexp => |cx, s| {
            draw::l_polygon(cx, s, x, y, index)
        }
        [3] fn robigo_rtapi_grid_circle(x: Sexp, y: Sexp, r: Sexp) -> Sexp => |cx, s| {
            draw::l_circle(cx, s, x, y, r)
        }
        [0] fn robigo_rtapi_grid_cap() -> Sexp => |cx, s| {
            draw::l_cap(cx, s)
        }
        [4] fn robigo_rtapi_grid_points(x: Sexp, y: Sexp, pch: Sexp, size: Sexp) -> Sexp => |cx, s| {
            points::l_points(cx, s, x, y, pch, size)
        }
        [1] fn robigo_rtapi_grid_pretty(scale: Sexp) -> Sexp => |cx, s| {
            draw::l_pretty(cx, s, scale)
        }
        [2] fn robigo_rtapi_grid_pretty2(scale: Sexp, n: Sexp) -> Sexp => |cx, s| {
            draw::l_pretty2(cx, s, scale, n)
        }
        [0] fn robigo_rtapi_grid_locator() -> Sexp => |cx, s| {
            draw::l_locator(cx, s)
        }
        [4] fn robigo_rtapi_grid_convert(x: Sexp, whatfrom: Sexp, whatto: Sexp, unitto: Sexp) -> Sexp => |cx, s| {
            grid::l_convert(cx, s, x, whatfrom, whatto, unitto)
        }
        [3] fn robigo_rtapi_grid_devLoc(x: Sexp, y: Sexp, device: Sexp) -> Sexp => |cx, s| {
            grid::l_dev_loc(cx, s, x, y, device)
        }
        [3] fn robigo_rtapi_grid_devDim(x: Sexp, y: Sexp, device: Sexp) -> Sexp => |cx, s| {
            grid::l_dev_dim(cx, s, x, y, device)
        }
        [2] fn robigo_rtapi_grid_layoutRegion(row: Sexp, col: Sexp) -> Sexp => |cx, s| {
            grid::l_layout_region(cx, s, row, col)
        }
        [0] fn robigo_rtapi_grid_getGPar() -> Sexp => |cx, s| {
            gpar::l_get_gpar(cx, s)
        }
        [1] fn robigo_rtapi_grid_setGPar(gpars: Sexp) -> Sexp => |cx, s| {
            gpar::l_set_gpar(cx, s, gpars)
        }
        [4] fn robigo_rtapi_grid_circleBounds(x: Sexp, y: Sexp, r: Sexp, theta: Sexp) -> Sexp => |cx, s| {
            draw::l_circle_bounds(cx, s, x, y, r, theta)
        }
        [3] fn robigo_rtapi_grid_locnBounds(x: Sexp, y: Sexp, theta: Sexp) -> Sexp => |cx, s| {
            draw::l_locn_bounds(cx, s, x, y, theta)
        }
        [5] fn robigo_rtapi_grid_pointsPoints(x: Sexp, y: Sexp, pch: Sexp, size: Sexp, closed: Sexp) -> Sexp => |cx, s| {
            points::l_points_points(cx, s, x, y, pch, size, closed)
        }
        [1] fn robigo_rtapi_grid_stringMetric(label: Sexp) -> Sexp => |cx, s| {
            draw::l_string_metric(cx, s, label)
        }
        [1] fn robigo_rtapi_grid_stroke(p: Sexp) -> Sexp => |cx, s| {
            path::l_stroke(cx, s, p)
        }
        [2] fn robigo_rtapi_grid_fill(p: Sexp, rule: Sexp) -> Sexp => |cx, s| {
            path::l_fill(cx, s, p, rule)
        }
        [2] fn robigo_rtapi_grid_fillStroke(p: Sexp, rule: Sexp) -> Sexp => |cx, s| {
            path::l_fill_stroke(cx, s, p, rule)
        }
        [4] fn robigo_rtapi_grid_glyph(runs: Sexp, info: Sexp, x: Sexp, y: Sexp) -> Sexp => |cx, s| {
            typeset::l_glyph(cx, s, runs, info, x, y)
        }
        [1] fn robigo_rtapi_grid_validUnits(units: Sexp) -> Sexp => |cx, s| {
            unit::valid_units(cx, s, units)
        }
        [3] fn robigo_rtapi_grid_constructUnits(amount: Sexp, data: Sexp, u: Sexp) -> Sexp => |cx, s| {
            unit::construct_units(cx, s, amount, data, u)
        }
        [1] fn robigo_rtapi_grid_asUnit(simple_unit: Sexp) -> Sexp => |cx, s| {
            unit::as_unit(cx, s, simple_unit)
        }
        [1] fn robigo_rtapi_grid_conformingUnits(unit_list: Sexp) -> Sexp => |cx, s| {
            unit::conforming_units(cx, s, unit_list)
        }
        [2] fn robigo_rtapi_grid_matchUnit(units: Sexp, u: Sexp) -> Sexp => |cx, s| {
            unit::match_unit(cx, s, units, u)
        }
        [2] fn robigo_rtapi_grid_addUnits(u1: Sexp, u2: Sexp) -> Sexp => |cx, s| {
            unit::add_units(cx, s, u1, u2)
        }
        [2] fn robigo_rtapi_grid_multUnits(units: Sexp, values: Sexp) -> Sexp => |cx, s| {
            unit::mult_units(cx, s, units, values)
        }
        [1] fn robigo_rtapi_grid_flipUnits(units: Sexp) -> Sexp => |cx, s| {
            unit::flip_units(cx, s, units)
        }
        [1] fn robigo_rtapi_grid_absoluteUnits(units: Sexp) -> Sexp => |cx, s| {
            unit::absolute_units(cx, s, units)
        }
        [2] fn robigo_rtapi_grid_summaryUnits(units: Sexp, op_type: Sexp) -> Sexp => |cx, s| {
            unit::summary_units(cx, s, units, op_type)
        }

        // Dispatcher for `.Call` routines with >= 6 Sexp arguments (roots all args before any allocation).
        [3] fn robigo_rtapi_grid_call_many(op: c_int, args_ptr: *const c_void, nargs: c_int) -> Sexp => |cx, s| {
            let expected = match op {
                OP_ARROWS => 12,
                OP_XSPLINE | OP_TEXT | OP_RECT_BOUNDS | OP_TEXT_BOUNDS => 7,
                OP_RECT | OP_CLIP => 6,
                OP_RASTER | OP_XSPLINE_BOUNDS | OP_XSPLINE_POINTS => 8,
                _ => return Err(cx.error("invalid grid call opcode")),
            };
            if args_ptr.is_null() || nargs < expected {
                return Err(cx.error("invalid grid call arguments"));
            }
            let n = nargs as usize;
            // SAFETY: `args_ptr` is non-null and points to `n` live `Sexp`s from `.Call`.
            let raw = unsafe { std::slice::from_raw_parts(args_ptr.cast::<Sexp>(), n) };
            let mut roots = Vec::with_capacity(n);
            for &x in raw {
                // SAFETY: `x` is a live `Sexp` rooted by `call_native65`.
                roots.push(s.root(cx, unsafe { Ref::from_sexp(x, cx) }));
            }
            match op {
                OP_ARROWS => draw::l_arrows(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5],
                    roots[6], roots[7], roots[8], roots[9], roots[10], roots[11],
                ),
                OP_XSPLINE => draw::l_xspline(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5], roots[6],
                ),
                OP_RECT => draw::l_rect(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5],
                ),
                OP_RASTER => draw::l_raster(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5], roots[6], roots[7],
                ),
                OP_TEXT => draw::l_text(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5], roots[6],
                ),
                OP_CLIP => draw::l_clip(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5],
                ),
                OP_RECT_BOUNDS => draw::l_rect_bounds(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5], roots[6],
                ),
                OP_TEXT_BOUNDS => draw::l_text_bounds(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5], roots[6],
                ),
                OP_XSPLINE_BOUNDS => draw::l_xspline_bounds(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5], roots[6], roots[7],
                ),
                OP_XSPLINE_POINTS => draw::l_xspline_points(
                    cx, s, roots[0], roots[1], roots[2], roots[3], roots[4], roots[5], roots[6], roots[7],
                ),
                _ => Ok(cx.nil().sexp()),
            }
        }
    }

    // Thin C-ABI trampolines for 6..=12 argument `.Call` entries.
    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_arrows(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
        a6: robigo_rtcore::CSexp,
        a7: robigo_rtcore::CSexp,
        a8: robigo_rtcore::CSexp,
        a9: robigo_rtcore::CSexp,
        a10: robigo_rtcore::CSexp,
        a11: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args = unsafe {
            [
                a0.into_sexp(),
                a1.into_sexp(),
                a2.into_sexp(),
                a3.into_sexp(),
                a4.into_sexp(),
                a5.into_sexp(),
                a6.into_sexp(),
                a7.into_sexp(),
                a8.into_sexp(),
                a9.into_sexp(),
                a10.into_sexp(),
                a11.into_sexp(),
            ]
        };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_ARROWS, args.as_ptr().cast(), 12) }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_xspline(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
        a6: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args = unsafe {
            [
                a0.into_sexp(),
                a1.into_sexp(),
                a2.into_sexp(),
                a3.into_sexp(),
                a4.into_sexp(),
                a5.into_sexp(),
                a6.into_sexp(),
            ]
        };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_XSPLINE, args.as_ptr().cast(), 7) }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_rect(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args =
            unsafe { [a0.into_sexp(), a1.into_sexp(), a2.into_sexp(), a3.into_sexp(), a4.into_sexp(), a5.into_sexp()] };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_RECT, args.as_ptr().cast(), 6) }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_raster(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
        a6: robigo_rtcore::CSexp,
        a7: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args = unsafe {
            [
                a0.into_sexp(),
                a1.into_sexp(),
                a2.into_sexp(),
                a3.into_sexp(),
                a4.into_sexp(),
                a5.into_sexp(),
                a6.into_sexp(),
                a7.into_sexp(),
            ]
        };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_RASTER, args.as_ptr().cast(), 8) }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_text(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
        a6: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args = unsafe {
            [
                a0.into_sexp(),
                a1.into_sexp(),
                a2.into_sexp(),
                a3.into_sexp(),
                a4.into_sexp(),
                a5.into_sexp(),
                a6.into_sexp(),
            ]
        };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_TEXT, args.as_ptr().cast(), 7) }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_clip(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args =
            unsafe { [a0.into_sexp(), a1.into_sexp(), a2.into_sexp(), a3.into_sexp(), a4.into_sexp(), a5.into_sexp()] };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_CLIP, args.as_ptr().cast(), 6) }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_rect_bounds(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
        a6: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args = unsafe {
            [
                a0.into_sexp(),
                a1.into_sexp(),
                a2.into_sexp(),
                a3.into_sexp(),
                a4.into_sexp(),
                a5.into_sexp(),
                a6.into_sexp(),
            ]
        };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_RECT_BOUNDS, args.as_ptr().cast(), 7) }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_text_bounds(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
        a6: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args = unsafe {
            [
                a0.into_sexp(),
                a1.into_sexp(),
                a2.into_sexp(),
                a3.into_sexp(),
                a4.into_sexp(),
                a5.into_sexp(),
                a6.into_sexp(),
            ]
        };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_TEXT_BOUNDS, args.as_ptr().cast(), 7) }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_xspline_bounds(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
        a6: robigo_rtcore::CSexp,
        a7: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args = unsafe {
            [
                a0.into_sexp(),
                a1.into_sexp(),
                a2.into_sexp(),
                a3.into_sexp(),
                a4.into_sexp(),
                a5.into_sexp(),
                a6.into_sexp(),
                a7.into_sexp(),
            ]
        };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_XSPLINE_BOUNDS, args.as_ptr().cast(), 8) }
    }

    #[cold]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe extern "C" fn robigo_rtapi_grid_xspline_points(
        a0: robigo_rtcore::CSexp,
        a1: robigo_rtcore::CSexp,
        a2: robigo_rtcore::CSexp,
        a3: robigo_rtcore::CSexp,
        a4: robigo_rtcore::CSexp,
        a5: robigo_rtcore::CSexp,
        a6: robigo_rtcore::CSexp,
        a7: robigo_rtcore::CSexp,
    ) -> robigo_rtcore::CSexp {
        // SAFETY: live `SEXP`s forwarded from `call_native65`.
        let args = unsafe {
            [
                a0.into_sexp(),
                a1.into_sexp(),
                a2.into_sexp(),
                a3.into_sexp(),
                a4.into_sexp(),
                a5.into_sexp(),
                a6.into_sexp(),
                a7.into_sexp(),
            ]
        };
        // SAFETY: forwards live stack slice to `entry!`-wrapped dispatcher.
        unsafe { robigo_rtapi_grid_call_many(OP_XSPLINE_POINTS, args.as_ptr().cast(), 8) }
    }
}

use entries::*;
