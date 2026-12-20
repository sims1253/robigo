//! Pure-Rust port of GNU R 4.6.2's `grDevices` base-package native library
//! (`grDevices.so`), registered in-process via `rdynload.rs`.
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/init.c` and all 14 Linux
//! translation units.

mod afm;
mod axis_scales;
mod cairo_quartz;
mod chull;
pub(crate) mod colors;
mod dev_pdf;
mod dev_pictex;
mod dev_ps;
mod devices;
mod render_ops;
mod stubs;

pub(crate) use robigo_stdpkgs::grdevices::state;

use crate::rdynload::{DllInfo, Routine};
use robigo_rtcore::{Cx, RResult, ScanSegment};
use std::ffi::c_void;

/// Run a pure-Rust `grDevices` native routine body inside the isolate's `Cx`,
/// closing the native scan segment and jumping on R error via `entry::run`.
///
/// # Safety
/// Must be called on the isolate's thread from inside a native entry (e.g.
/// `.Call`, `.External`, `.External2`, or a `DevDesc` / `Rg_set_col_ptrs` callback),
/// with no Rust values with `Drop` live in the caller's frame.
#[inline(never)]
pub(crate) unsafe fn run_native<T: crate::entry::CRet>(f: impl FnOnce(&mut Cx) -> RResult<T>) -> T::C {
    let mut seg = ScanSegment::new();
    let lo = (&seg as *const ScanSegment) as usize;
    // SAFETY: caller's contract: called from native entry with no droppable locals in caller.
    unsafe { crate::entry::run(lo, &mut seg, f) }
}

fn call_def(name: &[u8], fun: *const c_void, num_args: i32) -> Routine {
    Routine { name: name.to_vec(), fun, num_args, types: None, rust_fn: None }
}

/// `R_init_grDevices(dll)`: initializes the per-isolate palette & color hooks,
/// registers the 20 `CallEntries` and 32 `ExtEntries`, and sets
/// `useDynamicSymbols = FALSE`, `forceSymbols = TRUE`.
// R: init.c:R_init_grDevices
#[cold]
#[inline(never)]
pub(crate) fn init(cx: &mut Cx, info: &DllInfo) -> RResult<()> {
    colors::init_palette(cx);

    let call_entries: Vec<Routine> = vec![
        call_def(b"Type1FontInUse", afm::type1_font_in_use as *const c_void, 2),
        call_def(b"CIDFontInUse", afm::cid_font_in_use as *const c_void, 2),
        call_def(b"R_CreateAtVector", axis_scales::r_create_at_vector as *const c_void, 4),
        call_def(b"R_GAxisPars", axis_scales::r_gaxis_pars as *const c_void, 3),
        call_def(b"chull", chull::chull as *const c_void, 1),
        call_def(b"gray", colors::gray as *const c_void, 2),
        call_def(b"RGB2hsv", colors::rgb2hsv_call as *const c_void, 1),
        call_def(b"rgb", colors::rgb as *const c_void, 6),
        call_def(b"hsv", colors::hsv as *const c_void, 4),
        call_def(b"hcl", colors::hcl as *const c_void, 5),
        call_def(b"col2rgb", colors::col2rgb as *const c_void, 2),
        call_def(b"colors", colors::colors as *const c_void, 0),
        call_def(b"palette", colors::palette as *const c_void, 1),
        call_def(b"palette2", colors::palette2 as *const c_void, 1),
        call_def(b"cairoVersion", cairo_quartz::cairo_version as *const c_void, 0),
        call_def(b"pangoVersion", cairo_quartz::pango_version as *const c_void, 0),
        call_def(b"cairoFT", cairo_quartz::cairo_ft as *const c_void, 0),
        call_def(b"bmVersion", stubs::bm_version as *const c_void, 0),
        #[cfg(not(windows))]
        call_def(b"makeQuartzDefault", cairo_quartz::make_quartz_default as *const c_void, 0),
        #[cfg(not(windows))]
        call_def(b"cairoProps", cairo_quartz::cairo_props as *const c_void, 1),
        #[cfg(windows)]
        call_def(b"bringToTop", stubs::win_unimpl_call2 as *const c_void, 2),
        #[cfg(windows)]
        call_def(b"msgWindow", stubs::win_unimpl_call2 as *const c_void, 2),
    ];

    let ext_entries: Vec<Routine> = vec![
        call_def(b"PicTeX", dev_pictex::pictex as *const c_void, 6),
        call_def(b"PostScript", dev_ps::postscript as *const c_void, 19),
        call_def(b"PDF", dev_pdf::pdf as *const c_void, 23),
        call_def(b"devCairo", cairo_quartz::dev_cairo as *const c_void, 12),
        call_def(b"devcap", devices::devcap as *const c_void, 1),
        call_def(b"devcapture", devices::devcapture as *const c_void, 1),
        call_def(b"devcontrol", devices::devcontrol as *const c_void, 1),
        call_def(b"devcopy", devices::devcopy as *const c_void, 1),
        call_def(b"devcur", devices::devcur as *const c_void, 0),
        call_def(b"devdisplaylist", devices::devdisplaylist as *const c_void, 0),
        call_def(b"devholdflush", devices::devholdflush as *const c_void, 1),
        call_def(b"devnext", devices::devnext as *const c_void, 1),
        call_def(b"devoff", devices::devoff as *const c_void, 1),
        call_def(b"devprev", devices::devprev as *const c_void, 1),
        call_def(b"devset", devices::devset as *const c_void, 1),
        call_def(b"devsize", devices::devsize as *const c_void, 0),
        call_def(b"contourLines", stubs::contour_lines as *const c_void, 4),
        call_def(b"getSnapshot", stubs::get_snapshot as *const c_void, 0),
        call_def(b"playSnapshot", stubs::play_snapshot as *const c_void, 1),
        call_def(b"getGraphicsEvent", stubs::get_graphics_event as *const c_void, 1),
        call_def(b"getGraphicsEventEnv", stubs::get_graphics_event_env as *const c_void, 1),
        call_def(b"setGraphicsEventEnv", stubs::set_graphics_event_env as *const c_void, 2),
        call_def(b"setPattern", render_ops::set_pattern as *const c_void, 1),
        call_def(b"setClipPath", render_ops::set_clip_path as *const c_void, 2),
        call_def(b"setMask", render_ops::set_mask as *const c_void, 2),
        call_def(b"defineGroup", render_ops::define_group as *const c_void, 3),
        call_def(b"useGroup", render_ops::use_group as *const c_void, 2),
        call_def(b"devUp", render_ops::dev_up as *const c_void, 0),
        call_def(b"devAskNewPage", stubs::dev_ask_new_page as *const c_void, 1),
        #[cfg(windows)]
        call_def(b"savePlot", stubs::save_plot as *const c_void, 4),
        #[cfg(windows)]
        call_def(b"devga", stubs::win_unimpl_ext as *const c_void, 21),
        #[cfg(not(windows))]
        call_def(b"savePlot", stubs::save_plot as *const c_void, 3),
        #[cfg(not(windows))]
        call_def(b"Quartz", cairo_quartz::quartz as *const c_void, 11),
        #[cfg(not(windows))]
        call_def(b"X11", stubs::x11 as *const c_void, 18),
    ];

    info.set_builtin_tables(
        Box::default(),
        call_entries.into_boxed_slice(),
        Box::default(),
        ext_entries.into_boxed_slice(),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::state::{install, state};
    use robigo_rtcore::OwnedIsolate;
    use std::thread;

    #[test]
    fn per_isolate_grdevices_state_is_isolated_across_threads() {
        let handles: Vec<_> = (0..2)
            .map(|tid| {
                thread::spawn(move || {
                    let mut iso = OwnedIsolate::new();
                    let cx = iso.cx();
                    install(cx);
                    let st = state(cx);
                    let dev_id = st.alloc_device_id();
                    let font_name = format!("FontThread{tid}");
                    st.register_font_in_use(dev_id, true, false, &font_name);
                    {
                        let mut pal = st.palette.borrow_mut();
                        pal[0] = 0xff00_0000 | ((tid as u32) + 1);
                        st.palette_size.set(2 + tid);
                    }
                    // Yield to encourage interleaving across threads
                    thread::yield_now();
                    assert_eq!(st.palette_size.get(), 2 + tid);
                    assert_eq!(st.palette.borrow()[0], 0xff00_0000 | ((tid as u32) + 1));
                    assert!(st.is_font_in_use(true, false, &font_name));
                    assert!(!st.is_font_in_use(true, false, &format!("FontThread{}", 1 - tid)));
                    st.release_device_fonts(dev_id);
                    assert!(!st.is_font_in_use(true, false, &font_name));
                })
            })
            .collect();
        for h in handles {
            h.join().expect("isolate thread panicked");
        }
    }
}
