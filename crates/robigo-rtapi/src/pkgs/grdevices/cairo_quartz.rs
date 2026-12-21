//! Cairo & Quartz wrappers (`devCairo`, `cairoVersion`, `pangoVersion`,
//! `cairoFT`, `cairoProps`, `Quartz`, `makeQuartzDefault`).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/{devCairo,devQuartz,init}.c`.

use super::run_native;
use super::state::state;
use robigo_rtcore::{CSexp, Char, Cx, Encoding, Lgl, Native6, RResult, Ref, Ret6, Sexp};
use std::ffi::{c_int, c_void};

fn has_cairo_dll() -> bool {
    robigo_inputs::var_os("R_HOME")
        .is_some_and(|h| robigo_inputs::exists(std::path::Path::new(&h).join("library/grDevices/libs/cairo.so")))
}

// R: devCairo.c:Load_Rcairo_Dll
fn load_rcairo_dll(cx: &mut Cx) -> RResult<c_int> {
    let init = state(cx).cairo_init.get();
    if init != 0 {
        return Ok(init);
    }
    state(cx).cairo_init.set(-1);
    let res = crate::support::cairo_cdynload(cx, true, true)?;
    if res == 0 {
        return Ok(-1);
    }
    let find = |cx: &Cx, name: &[u8]| -> *const c_void {
        crate::rdynload::find_symbol(cx, name, Some("cairo"), crate::rdynload::SymType::Any)
            .map_or(std::ptr::null(), |(f, _)| f)
    };
    let dev_cairo = find(cx, b"in_Cairo");
    if dev_cairo.is_null() {
        return Err(cx.error("failed to load cairo DLL"));
    }
    let st = state(cx);
    st.cairo_dev.set(dev_cairo);
    st.cairo_version.set(find(cx, b"in_CairoVersion"));
    st.pango_version.set(find(cx, b"in_PangoVersion"));
    st.cairo_ft.set(find(cx, b"in_CairoFT"));
    st.cairo_init.set(1);
    Ok(1)
}

/// `.External(C_devCairo, ...)`.
// R: devCairo.c:devCairo
pub(super) extern "C" fn dev_cairo(args: CSexp) -> CSexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let args_r = s.root(cx, Ref::from_sexp(args.into_sexp(), cx));
                if load_rcairo_dll(cx)? < 0 {
                    cx.warning("failed to load cairo DLL")?;
                } else {
                    let f = state(cx).cairo_dev.get();
                    let a = args_r.bind(cx).sexp().as_ptr() as usize;
                    // SAFETY: `in_Cairo` resolved from `cairo.so` has signature `SEXP (*)(SEXP)`;
                    // `args_r` is rooted and marked in `objects = 1`.
                    let _ = cx.call_native6(f, [a], 1, Ret6::Word)?;
                }
                Ok(cx.nil().sexp())
            })
        })
    }
}

fn empty_string(cx: &mut Cx) -> RResult<Sexp> {
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let r = o.root();
        cx.build(o, |cx| {
            let mut v = cx.alloc_vector::<Char<'_>>(1)?;
            v.set(0, cx.mk_char(b"", Encoding::Native)?);
            Ok(v.finish().into())
        })?;
        Ok(r.bind(cx).sexp())
    })
}

fn call_cairo_info(cx: &mut Cx, get_fn: fn(&super::state::GrDevicesState) -> *const c_void) -> RResult<Sexp> {
    if !has_cairo_dll() || load_rcairo_dll(cx)? < 0 {
        return empty_string(cx);
    }
    let f = get_fn(state(cx));
    if f.is_null() {
        return empty_string(cx);
    }
    // SAFETY: `in_CairoVersion`/`in_PangoVersion`/`in_CairoFT` from `cairo.so` have
    // signature `SEXP (*)(void)`.
    let Native6::Word(w) = unsafe { cx.call_native6(f, [], 0, Ret6::Word) }? else {
        unreachable!("Ret6::Word always returns Native6::Word");
    };
    // SAFETY: C routine returns a live SEXP from this isolate.
    Ok(unsafe { Sexp::from_ptr(w as *mut u8) })
}

/// `.Call(C_cairoVersion)`.
// R: devCairo.c:cairoVersion
pub(super) extern "C" fn cairo_version() -> CSexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe { run_native(|cx| call_cairo_info(cx, |st| st.cairo_version.get())) }
}

/// `.Call(C_pangoVersion)`.
// R: devCairo.c:pangoVersion
pub(super) extern "C" fn pango_version() -> CSexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe { run_native(|cx| call_cairo_info(cx, |st| st.pango_version.get())) }
}

/// `.Call(C_cairoFT)`.
// R: devCairo.c:cairoFT
pub(super) extern "C" fn cairo_ft() -> CSexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe { run_native(|cx| call_cairo_info(cx, |st| st.cairo_ft.get())) }
}

/// `.Call(C_cairoProps, which)`.
// R: init.c:cairoProps
pub(super) extern "C" fn cairo_props(which: CSexp) -> CSexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let w = robigo_rtbuiltins::coerce::vector::as_integer(cx, Ref::from_sexp(which.into_sexp(), cx))
                .map_err(|m| cx.error_bytes(&m))?
                .0;
            if w == 1 || w == 2 {
                let flag = i32::from(has_cairo_dll());
                cx.scope(|cx, s| {
                    let o = s.out(cx);
                    let r = o.root();
                    cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl(flag)])?.finish().into()))?;
                    Ok(r.bind(cx).sexp())
                })
            } else {
                Ok(cx.nil().sexp())
            }
        })
    }
}

/// `.External(C_Quartz, ...)`.
// R: devQuartz.c:Quartz (!HAVE_AQUA)
pub(super) extern "C" fn quartz(_args: CSexp) -> CSexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.warning("Quartz device is not available on this platform")?;
            Ok(cx.nil().sexp())
        })
    }
}

/// `.Call(C_makeQuartzDefault)`.
// R: devQuartz.c:makeQuartzDefault (!HAVE_AQUA)
pub(super) extern "C" fn make_quartz_default() -> CSexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl(0)])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}
