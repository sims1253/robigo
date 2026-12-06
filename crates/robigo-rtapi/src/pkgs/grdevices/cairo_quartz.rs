//! Cairo & Quartz Linux stubs (`devCairo`, `cairoVersion`, `pangoVersion`,
//! `cairoFT`, `cairoProps`, `Quartz`, `makeQuartzDefault`).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/{devCairo,devQuartz,init}.c`
//! for Linux without `HAVE_WORKING_CAIRO` / `HAVE_PANGOCAIRO` / `HAVE_AQUA`.

use super::run_native;
use super::state::state;
use robigo_rtcore::{Char, Encoding, Lgl, Ref, Sexp};

/// `.External(C_devCairo, ...)`.
// R: devCairo.c:devCairo
pub(super) extern "C" fn dev_cairo(_args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let st = state(cx);
            if st.cairo_init.get() == 0 {
                let res = crate::support::R_cairoCdynload(1, 1);
                st.cairo_init.set(if res == 0 { -1 } else { 1 });
            }
            if st.cairo_init.get() < 0 {
                cx.warning("failed to load cairo DLL")?;
            }
            Ok(cx.nil().sexp())
        })
    }
}

fn empty_string(cx: &mut robigo_rtcore::Cx) -> robigo_rtcore::RResult<Sexp> {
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

/// `.Call(C_cairoVersion)`.
// R: devCairo.c:cairoVersion
pub(super) extern "C" fn cairo_version() -> Sexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe { run_native(empty_string) }
}

/// `.Call(C_pangoVersion)`.
// R: devCairo.c:pangoVersion
pub(super) extern "C" fn pango_version() -> Sexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe { run_native(empty_string) }
}

/// `.Call(C_cairoFT)`.
// R: devCairo.c:cairoFT
pub(super) extern "C" fn cairo_ft() -> Sexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe { run_native(empty_string) }
}

/// `.Call(C_cairoProps, which)`.
// R: init.c:cairoProps
pub(super) extern "C" fn cairo_props(which: Sexp) -> Sexp {
    // SAFETY: called via `.Call` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let w = robigo_rtbuiltins::coerce::vector::as_integer(cx, Ref::from_sexp(which, cx)).0;
            if w == 1 || w == 2 {
                cx.scope(|cx, s| {
                    let o = s.out(cx);
                    let r = o.root();
                    cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl(0)])?.finish().into()))?;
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
pub(super) extern "C" fn quartz(_args: Sexp) -> Sexp {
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
pub(super) extern "C" fn make_quartz_default() -> Sexp {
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
