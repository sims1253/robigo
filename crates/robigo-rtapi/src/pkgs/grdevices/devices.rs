//! Device management `.External` routines (`devcontrol`, `devdisplaylist`,
//! `devcopy`, `devcur`, `devnext`, `devprev`, `devset`, `devoff`, `devsize`,
//! `devholdflush`, `devcap`, `devcapture`).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/devices.c`.

use super::colors::in_col2name_str;
use super::run_native;
use crate::graphics::abi::R_MAX_DEVICES;
use crate::graphics::devices::{
    current_device_impl, next_device_impl, prev_device_impl, remove_device_impl, select_device_impl,
};
use crate::graphics::engine::init_display_list_impl;
use crate::graphics::state::graphics_state;
use robigo_heap::{NA_INTEGER, NA_LOGICAL};
use robigo_rtcore::{Char, Encoding, Lgl, Native6, RSym, Ref, Ret6, Sexp};
use std::ffi::{c_double, c_int, c_void};

// Capability indices (R_ext/GraphicsDevice.h)
const R_GE_CAP_SEMI_TRANSPARENCY: usize = 0;
const R_GE_CAP_TRANSPARENT_BG: usize = 1;
const R_GE_CAP_RASTER_IMAGE: usize = 2;
const R_GE_CAP_CAPTURE: usize = 3;
const R_GE_CAP_LOCATOR: usize = 4;
const R_GE_CAP_EVENTS: usize = 5;
const R_GE_CAP_PATTERNS: usize = 6;
const R_GE_CAP_CLIPPING_PATHS: usize = 7;
const R_GE_CAP_MASKS: usize = 8;
const R_GE_CAP_COMPOSITING: usize = 9;
const R_GE_CAP_TRANSFORMATIONS: usize = 10;
const R_GE_CAP_PATHS: usize = 11;
const R_GE_CAP_GLYPHS: usize = 12;
const R_GE_CAP_VARIABLE_FONTS: usize = 13;

const R_GE_GROUP: c_int = 15;
const R_GE_GLYPHS: c_int = 16;
const R_GE_FONT_VAR: c_int = 17;

fn cdr_car(cx: &robigo_rtcore::Cx, args: Sexp) -> Sexp {
    if args.is_null() || args == cx.nil().sexp() {
        return cx.nil().sexp();
    }
    // SAFETY: `args` is a live pairlist cell.
    let rest = unsafe { args.cdr() };
    if rest.is_null() || rest == cx.nil().sexp() {
        cx.nil().sexp()
    } else {
        // SAFETY: `rest` is a live pairlist cell.
        unsafe { rest.car() }
    }
}

fn first_int_arg(cx: &mut robigo_rtcore::Cx, args: Sexp) -> robigo_rtcore::RResult<i32> {
    let a = cdr_car(cx, args);
    // SAFETY: `a` is a live SEXP of this isolate.
    let r = unsafe { Ref::from_sexp(a, cx) };
    if r.len().unwrap_or(0) == 0 {
        return Err(cx.error("argument must have positive length"));
    }
    Ok(r.as_vector::<i32>().map(|v| v.get(0)).unwrap_or(NA_INTEGER))
}

/// `.External(C_devcontrol, listFlag)`.
// R: devices.c:devcontrol
pub(super) extern "C" fn devcontrol(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let gdd = current_device_impl(cx)?;
            let arg = cdr_car(cx, args);
            let flag = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(arg, cx));
            if flag == NA_LOGICAL {
                return Err(cx.error("invalid argument"));
            }
            init_display_list_impl(cx, gdd)?;
            (*gdd).display_list_on = if flag != 0 { 1 } else { 0 };
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl(flag)])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.External(C_devdisplaylist)`.
// R: devices.c:devdisplaylist
pub(super) extern "C" fn devdisplaylist(_args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let gdd = current_device_impl(cx)?;
            let on = (*gdd).display_list_on;
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl(on)])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.External(C_devcopy, which)`.
// R: devices.c:devcopy
pub(super) extern "C" fn devcopy(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let dev_num = first_int_arg(cx, args)?;
            crate::graphics::engine::copy_display_list_impl(cx, dev_num - 1)?;
            Ok(cx.nil().sexp())
        })
    }
}

/// `.External(C_devcur)`.
// R: devices.c:devcur
pub(super) extern "C" fn devcur(_args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let cur = graphics_state(cx).current_device.get() + 1;
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[cur])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.External(C_devnext, which)`.
// R: devices.c:devnext
pub(super) extern "C" fn devnext(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let nxt = first_int_arg(cx, args)?;
            if nxt == NA_INTEGER {
                return Err(cx.error("NA argument is invalid"));
            }
            let res = next_device_impl(cx, nxt - 1) + 1;
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.External(C_devprev, which)`.
// R: devices.c:devprev
pub(super) extern "C" fn devprev(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let prev = first_int_arg(cx, args)?;
            if prev == NA_INTEGER {
                return Err(cx.error("NA argument is invalid"));
            }
            let res = prev_device_impl(cx, prev - 1) + 1;
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.External(C_devset, which)`.
// R: devices.c:devset
pub(super) extern "C" fn devset(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let dev_num = first_int_arg(cx, args)?;
            if dev_num == NA_INTEGER {
                return Err(cx.error("NA argument is invalid"));
            }
            let res = select_device_impl(cx, dev_num - 1)? + 1;
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[res])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.External(C_devoff, which)`.
// R: devices.c:devoff
pub(super) extern "C" fn devoff(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let dev_num = first_int_arg(cx, args)?;
            if dev_num > 0 && (dev_num as usize) < R_MAX_DEVICES {
                let gdd = {
                    let gs = graphics_state(cx);
                    let devs = gs.devices.borrow();
                    devs.get((dev_num - 1) as usize).and_then(|s| s.as_ref()).map(|s| s.dd)
                };
                if let Some(gdd) = gdd
                    && !gdd.is_null()
                    && (*gdd).lock != 0
                {
                    cx.warning("Killing locked device")?;
                    (*gdd).lock = 0;
                }
            }
            remove_device_impl(cx, dev_num - 1, true)?;
            Ok(cx.nil().sexp())
        })
    }
}

/// `.External(C_devsize)`.
// R: devices.c:devsize
pub(super) extern "C" fn devsize(_args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let gdd = current_device_impl(cx)?;
            let dd = (*gdd).dev;
            let mut left: c_double = 0.0;
            let mut right: c_double = 0.0;
            let mut bottom: c_double = 0.0;
            let mut top: c_double = 0.0;
            if let Some(size_fn) = (*dd).size {
                cx.call_native6(
                    size_fn as *const c_void,
                    [
                        (&mut left as *mut c_double) as usize,
                        (&mut right as *mut c_double) as usize,
                        (&mut bottom as *mut c_double) as usize,
                        (&mut top as *mut c_double) as usize,
                        dd as usize,
                        0,
                    ],
                    0,
                    Ret6::Word,
                )?;
            }
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[(right - left).abs(), (bottom - top).abs()])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.External(C_devholdflush, level)`.
// R: devices.c:devholdflush
pub(super) extern "C" fn devholdflush(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let gdd = current_device_impl(cx)?;
            let dd = (*gdd).dev;
            let arg = cdr_car(cx, args);
            let mut level = robigo_rtbuiltins::coerce::vector::as_integer(cx, Ref::from_sexp(arg, cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            if let Some(hf) = (*dd).holdflush
                && level != NA_INTEGER
            {
                match cx.call_native6(hf as *const c_void, [dd as usize, level as usize, 0, 0, 0, 0], 0, Ret6::Word)? {
                    Native6::Word(w) => level = w as i32,
                    _ => unreachable!(),
                }
            } else {
                level = 0;
            }
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[level])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}

/// `.External(C_devcap, capabilities)`.
// R: devices.c:devcap
pub(super) extern "C" fn devcap(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let gdd = current_device_impl(cx)?;
                let dd = (*gdd).dev;
                let cap_arg = cdr_car(cx, args);
                let cap_r = s.root(cx, Ref::from_sexp(cap_arg, cx));

                let set_int1 = |cx: &mut robigo_rtcore::Cx, idx: usize, val: i32| -> robigo_rtcore::RResult<()> {
                    cx.scope(|cx, s2| {
                        let o = s2.out(cx);
                        let vr = o.root();
                        cx.build(o, |cx| Ok(cx.alloc_copy(&[val])?.finish().into()))?;
                        let _ = cx.set_vector_elt_shared(cap_r, idx, vr);
                        Ok(())
                    })
                };

                set_int1(cx, R_GE_CAP_SEMI_TRANSPARENCY, (*dd).have_transparency)?;
                set_int1(cx, R_GE_CAP_TRANSPARENT_BG, (*dd).have_transparent_bg)?;
                set_int1(cx, R_GE_CAP_RASTER_IMAGE, if (*dd).raster.is_some() { (*dd).have_raster } else { 1 })?;
                set_int1(cx, R_GE_CAP_CAPTURE, if (*dd).cap.is_some() { (*dd).have_capture } else { 1 })?;
                set_int1(cx, R_GE_CAP_LOCATOR, if (*dd).locator.is_some() { (*dd).have_locator } else { 1 })?;

                let ev_vals = [
                    (*dd).can_gen_mouse_down,
                    (*dd).can_gen_mouse_move,
                    (*dd).can_gen_mouse_up,
                    (*dd).can_gen_keybd,
                    (*dd).can_gen_idle,
                ];
                cx.scope(|cx, s2| {
                    let o = s2.out(cx);
                    let vr = o.root();
                    cx.build(o, |cx| Ok(cx.alloc_copy(&ev_vals)?.finish().into()))?;
                    let _ = cx.set_vector_elt_shared(cap_r, R_GE_CAP_EVENTS, vr);
                    Ok(())
                })?;

                set_int1(cx, R_GE_CAP_PATTERNS, NA_INTEGER)?;
                set_int1(cx, R_GE_CAP_CLIPPING_PATHS, NA_INTEGER)?;
                set_int1(cx, R_GE_CAP_MASKS, NA_INTEGER)?;

                let grp_val = if (*dd).device_version < R_GE_GROUP { 0 } else { NA_INTEGER };
                set_int1(cx, R_GE_CAP_COMPOSITING, grp_val)?;
                set_int1(cx, R_GE_CAP_TRANSFORMATIONS, grp_val)?;
                set_int1(cx, R_GE_CAP_PATHS, grp_val)?;

                let glyph_val = if (*dd).device_version < R_GE_GLYPHS { 0 } else { NA_INTEGER };
                set_int1(cx, R_GE_CAP_GLYPHS, glyph_val)?;

                let vf_val = if (*dd).device_version < R_GE_FONT_VAR { 0 } else { NA_INTEGER };
                set_int1(cx, R_GE_CAP_VARIABLE_FONTS, vf_val)?;

                if (*dd).device_version >= R_GE_GROUP
                    && let Some(cap_fn) = (*dd).capabilities
                {
                    let cap_s = cap_r.bind(cx).sexp();
                    return match cx.call_native6(
                        cap_fn as *const c_void,
                        [cap_s.as_ptr() as usize, 0, 0, 0, 0, 0],
                        1 << 0,
                        Ret6::Word,
                    )? {
                        Native6::Word(w) => Ok(Sexp::from_ptr(w as *mut u8)),
                        _ => unreachable!(),
                    };
                }
                Ok(cap_r.bind(cx).sexp())
            })
        })
    }
}

/// `.External(C_devcapture, native)`.
// R: devices.c:devcapture
pub(super) extern "C" fn devcapture(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let gdd = current_device_impl(cx)?;
                let arg = cdr_car(cx, args);
                let native = robigo_rtbuiltins::util::as_logical(cx, Ref::from_sexp(arg, cx)) == 1;

                let dd = (*gdd).dev;
                let raster_s = if let Some(cap_fn) = (*dd).cap {
                    match cx.call_native6(cap_fn as *const c_void, [dd as usize, 0, 0, 0, 0, 0], 0, Ret6::Word)? {
                        Native6::Word(w) => Sexp::from_ptr(w as *mut u8),
                        _ => unreachable!(),
                    }
                } else {
                    cx.nil().sexp()
                };
                if raster_s.is_null() || raster_s == cx.nil().sexp() {
                    return Ok(cx.nil().sexp());
                }
                let raster_r = s.root(cx, Ref::from_sexp(raster_s, cx));
                if native {
                    let cls = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                            v.set(0, cx.mk_char(b"nativeRaster", Encoding::Native)?);
                            Ok(v.finish().into())
                        })
                    })?;
                    robigo_rtbuiltins::attrib::set_attrib(cx, raster_r, b"class", cls)?;
                    return Ok(raster_r.bind(cx).sexp());
                }

                let (pixels, nrow, ncol) = {
                    let rv = raster_r.bind(cx);
                    let pixels: Vec<u32> = rv
                        .as_vector::<i32>()
                        .map(|v| (0..v.len()).map(|i| v.get(i) as u32).collect())
                        .unwrap_or_default();
                    let (nr, nc) = robigo_rtbuiltins::attrib::get_value(rv, b"dim")
                        .and_then(|d| d.as_vector::<i32>())
                        .filter(|v| v.len() >= 2)
                        .map(|v| (v.get(0) as usize, v.get(1) as usize))
                        .unwrap_or((0, 0));
                    (pixels, nr, nc)
                };
                let size = pixels.len();
                let mut names: Vec<String> = vec![String::new(); size];
                for (i, &pix) in pixels.iter().enumerate() {
                    if ncol > 0 && nrow > 0 {
                        let col = i % ncol;
                        let row = i / ncol;
                        let dst = col * nrow + row;
                        if dst < size {
                            names[dst] = in_col2name_str(pix);
                        }
                    }
                }
                let out = s.out(cx);
                let out_r = out.root();
                cx.build(out, |cx| {
                    let mut v = cx.alloc_vector::<Char<'_>>(size)?;
                    for (i, nm) in names.iter().enumerate() {
                        v.set(i, cx.mk_char(nm.as_bytes(), Encoding::Native)?);
                    }
                    let dim = cx.alloc_copy(&[nrow as i32, ncol as i32])?.finish();
                    let attrs = cx.cons_tagged(dim.into(), cx.nil(), cx.sym(RSym::Dim))?;
                    v.set_attrib(attrs);
                    Ok(v.finish().into())
                })?;
                Ok(out_r.bind(cx).sexp())
            })
        })
    }
}
