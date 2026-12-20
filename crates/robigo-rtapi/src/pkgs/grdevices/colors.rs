//! Thin C-ABI shims and `Rg_set_col_ptrs` callbacks for `grDevices::colors`.
//!
//! Pure-Rust color math, palette, and `.Call` implementations live in
//! `robigo_stdpkgs::grdevices::colors`.

use super::run_native;
use crate::graphics::abi::R_TRANWHITE;
use robigo_rtcore::{Cx, Ref, Sexp};
use robigo_stdpkgs::grdevices::color_db::COLOR_DATABASE;
use robigo_stdpkgs::grdevices::colors::{
    self as inner, format_rgb, format_rgba, in_rgb_par3_impl, r_opaque, r_transparent, str2col,
};
use robigo_stdpkgs::grdevices::state::{self, state};
use std::ffi::{CStr, c_char, c_int, c_uint};

unsafe extern "C" fn in_rgb_par3_cb(x: Sexp, i: c_int, bg: c_uint) -> c_uint {
    // SAFETY: registered via `Rg_set_col_ptrs`, called on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let xr = s.root(cx, Ref::from_sexp(x, cx));
                in_rgb_par3_impl(cx, xr, i as usize, bg)
            })
        })
    }
}

unsafe extern "C" fn in_col2name_cb(col: c_uint) -> *const c_char {
    // SAFETY: leaf callback called on the isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            if r_opaque(col) {
                for entry in COLOR_DATABASE {
                    if entry.code == col {
                        return entry.cname.as_ptr();
                    }
                }
                let st = state(cx);
                let buf = &mut *st.col_buf.get();
                let rgb = format_rgb(col & 0xff, (col >> 8) & 0xff, (col >> 16) & 0xff);
                buf[..7].copy_from_slice(&rgb);
                buf[7] = 0;
                buf.as_ptr().cast()
            } else if r_transparent(col) {
                c"transparent".as_ptr()
            } else {
                let st = state(cx);
                let buf = &mut *st.col_buf.get();
                let rgba = format_rgba(col & 0xff, (col >> 8) & 0xff, (col >> 16) & 0xff, (col >> 24) & 0xff);
                buf[..9].copy_from_slice(&rgba);
                buf[9] = 0;
                buf.as_ptr().cast()
            }
        })
    }
}

unsafe extern "C" fn in_r_ge_str2col_cb(s: *const c_char) -> c_uint {
    // SAFETY: registered via `Rg_set_col_ptrs`, called on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let bytes = if s.is_null() { b"" } else { CStr::from_ptr(s).to_bytes() };
            if bytes == b"0" {
                return Err(cx.error("invalid color specification \"0\""));
            }
            str2col(cx, bytes, R_TRANWHITE)
        })
    }
}

unsafe extern "C" fn save_palette_cb(save: c_int) -> Sexp {
    // SAFETY: leaf callback called on the isolate's thread.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| {
            let st = state(cx);
            let n = st.palette_size.get();
            let mut pal = st.palette.borrow_mut();
            let mut pal0 = st.palette0.borrow_mut();
            if save != 0 {
                pal0[..n].copy_from_slice(&pal[..n]);
            } else {
                pal[..n].copy_from_slice(&pal0[..n]);
            }
            cx.nil().sexp()
        })
    }
}

/// Register per-isolate color callbacks with the graphics engine.
// R: colors.c:initPalette
pub(crate) fn init_palette(cx: &mut Cx) {
    state::install(cx);
    let _ = state(cx);
    let gs = crate::graphics::state::graphics_state(cx);
    gs.ptr_rgb_par3.set(Some(in_rgb_par3_cb));
    gs.ptr_col2name.set(Some(in_col2name_cb));
    gs.ptr_str2col.set(Some(in_r_ge_str2col_cb));
    gs.ptr_save_palette.set(Some(save_palette_cb));
}

/// Whether `gs` holds the exact 4 default color callbacks registered by
/// `grDevices::init_palette` (and no custom/foreign hooks).
pub(crate) fn has_default_col_ptrs(gs: &crate::graphics::state::GraphicsState) -> bool {
    let eq = |a: Option<usize>, b: usize| a == Some(b);
    eq(gs.ptr_rgb_par3.get().map(|f| f as usize), in_rgb_par3_cb as *const () as usize)
        && eq(gs.ptr_col2name.get().map(|f| f as usize), in_col2name_cb as *const () as usize)
        && eq(gs.ptr_str2col.get().map(|f| f as usize), in_r_ge_str2col_cb as *const () as usize)
        && eq(gs.ptr_save_palette.get().map(|f| f as usize), save_palette_cb as *const () as usize)
}
pub(super) extern "C" fn hsv(h: Sexp, s: Sexp, v: Sexp, a: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let hr = sc.root(cx, Ref::from_sexp(h, cx));
                let sr = sc.root(cx, Ref::from_sexp(s, cx));
                let vr = sc.root(cx, Ref::from_sexp(v, cx));
                let ar = sc.root(cx, Ref::from_sexp(a, cx));
                inner::hsv_impl(cx, sc, hr, sr, vr, ar)
            })
        })
    }
}

pub(super) extern "C" fn hcl(h: Sexp, c: Sexp, l: Sexp, a: Sexp, sfixup: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let hr = sc.root(cx, Ref::from_sexp(h, cx));
                let cr = sc.root(cx, Ref::from_sexp(c, cx));
                let lr = sc.root(cx, Ref::from_sexp(l, cx));
                let ar = sc.root(cx, Ref::from_sexp(a, cx));
                let fr = sc.root(cx, Ref::from_sexp(sfixup, cx));
                inner::hcl_impl(cx, sc, hr, cr, lr, ar, fr)
            })
        })
    }
}

pub(super) extern "C" fn rgb(r: Sexp, g: Sexp, b: Sexp, a: Sexp, mcv: Sexp, nam: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let rr = sc.root(cx, Ref::from_sexp(r, cx));
                let gr = sc.root(cx, Ref::from_sexp(g, cx));
                let br = sc.root(cx, Ref::from_sexp(b, cx));
                let ar = sc.root(cx, Ref::from_sexp(a, cx));
                let mr = sc.root(cx, Ref::from_sexp(mcv, cx));
                let nr_nam = sc.root(cx, Ref::from_sexp(nam, cx));
                inner::rgb_impl(cx, sc, rr, gr, br, ar, mr, nr_nam)
            })
        })
    }
}

pub(super) extern "C" fn gray(lev: Sexp, a: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let lr = sc.root(cx, Ref::from_sexp(lev, cx));
                let ar = sc.root(cx, Ref::from_sexp(a, cx));
                inner::gray_impl(cx, sc, lr, ar)
            })
        })
    }
}

pub(super) extern "C" fn rgb2hsv_call(rgb: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with a valid SEXP on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let rr = sc.root(cx, Ref::from_sexp(rgb, cx));
                inner::rgb2hsv_impl(cx, sc, rr)
            })
        })
    }
}

pub(super) extern "C" fn col2rgb(colors: Sexp, alpha: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with valid SEXPs on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let cr = sc.root(cx, Ref::from_sexp(colors, cx));
                let ar = sc.root(cx, Ref::from_sexp(alpha, cx));
                inner::col2rgb_impl(cx, sc, cr, ar)
            })
        })
    }
}

pub(super) extern "C" fn colors() -> Sexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe { run_native(|cx| cx.scope(inner::colors_impl)) }
}

pub(super) extern "C" fn palette(val: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with a valid SEXP on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let vr = sc.root(cx, Ref::from_sexp(val, cx));
                inner::palette_impl(cx, sc, vr)
            })
        })
    }
}

pub(super) extern "C" fn palette2(val: Sexp) -> Sexp {
    // SAFETY: called via `.Call` with a valid SEXP on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, sc| {
                let vr = sc.root(cx, Ref::from_sexp(val, cx));
                inner::palette2_impl(cx, sc, vr)
            })
        })
    }
}
