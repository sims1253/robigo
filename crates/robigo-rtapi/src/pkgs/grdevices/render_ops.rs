//! Graphics engine rendering operations (`setClipPath`, `setPattern`,
//! `setMask`, `defineGroup`, `useGroup`, `devUp`).
//!
//! Ported from GNU R 4.6.2 `src/library/grDevices/src/{clippath,patterns,mask,group}.c`.

use super::run_native;
use crate::graphics::abi::R_GE_VERSION;
use crate::graphics::devices::current_device_impl as current_device_ptr;
use robigo_rtcore::{Lgl, Native6, Ref, Ret6, Sexp};
use std::ffi::{c_double, c_int, c_void};

const R_GE_GROUP: c_int = 15;

fn pairlist_arg(cx: &robigo_rtcore::Cx, args: Sexp, idx: usize) -> Sexp {
    let mut cur = args;
    for _ in 0..idx {
        if cur.is_null() || cur == cx.nil().sexp() {
            return cx.nil().sexp();
        }
        // SAFETY: `cur` is a live pairlist cell in this isolate.
        cur = unsafe { cur.cdr() };
    }
    if cur.is_null() || cur == cx.nil().sexp() {
        cx.nil().sexp()
    } else {
        // SAFETY: `cur` is a live pairlist cell in this isolate.
        unsafe { cur.car() }
    }
}

/// `.External(C_setClipPath, path, ref)`.
// R: clippath.c:setClipPath
pub(super) extern "C" fn set_clip_path(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let dd = current_device_ptr(cx)?;
            if (*dd).appending != 0 {
                cx.warning("Clipping path ignored (device is appending path)")?;
                return Ok(cx.nil().sexp());
            }
            let path = pairlist_arg(cx, args, 1);
            let ref_s = pairlist_arg(cx, args, 2);
            let dev = (*dd).dev;
            if let Some(f) = (*dev).set_clip_path {
                (*dd).appending = 1;
                let res = cx.call_native6(
                    f as *const c_void,
                    [path.as_ptr() as usize, ref_s.as_ptr() as usize, dev as usize, 0, 0, 0],
                    (1 << 0) | (1 << 1),
                    Ret6::Word,
                );
                (*dd).appending = 0;
                match res? {
                    Native6::Word(w) => Ok(Sexp::from_ptr(w as *mut u8)),
                    _ => unreachable!(),
                }
            } else {
                Ok(cx.nil().sexp())
            }
        })
    }
}

/// `.External(C_setPattern, pattern)`.
// R: patterns.c:setPattern
pub(super) extern "C" fn set_pattern(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let dd = current_device_ptr(cx)?;
            let pattern = pairlist_arg(cx, args, 1);
            if (*dd).appending != 0 {
                return Ok(cx.nil().sexp());
            }
            let dev = (*dd).dev;
            if let Some(f) = (*dev).set_pattern {
                match cx.call_native6(
                    f as *const c_void,
                    [pattern.as_ptr() as usize, dev as usize, 0, 0, 0, 0],
                    1 << 0,
                    Ret6::Word,
                )? {
                    Native6::Word(w) => Ok(Sexp::from_ptr(w as *mut u8)),
                    _ => unreachable!(),
                }
            } else {
                Ok(cx.nil().sexp())
            }
        })
    }
}

/// `.External(C_setMask, mask, ref)`.
// R: mask.c:setMask
pub(super) extern "C" fn set_mask(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let dd = current_device_ptr(cx)?;
            let mask = pairlist_arg(cx, args, 1);
            if (*dd).appending != 0 && mask != cx.nil().sexp() {
                cx.warning("Mask ignored (device is appending path)")?;
                return Ok(cx.nil().sexp());
            }
            let ref_s = pairlist_arg(cx, args, 2);
            let dev = (*dd).dev;
            if let Some(f) = (*dev).set_mask {
                match cx.call_native6(
                    f as *const c_void,
                    [mask.as_ptr() as usize, ref_s.as_ptr() as usize, dev as usize, 0, 0, 0],
                    (1 << 0) | (1 << 1),
                    Ret6::Word,
                )? {
                    Native6::Word(w) => Ok(Sexp::from_ptr(w as *mut u8)),
                    _ => unreachable!(),
                }
            } else {
                Ok(cx.nil().sexp())
            }
        })
    }
}

/// `.External(C_defineGroup, source, op, destination)`.
// R: group.c:defineGroup
pub(super) extern "C" fn define_group(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let dd = current_device_ptr(cx)?;
            let dev = (*dd).dev;
            if (*dev).device_version >= R_GE_GROUP {
                if (*dd).appending != 0 {
                    cx.warning("Group definition ignored (device is appending path)")?;
                    return Ok(cx.nil().sexp());
                }
                let source = pairlist_arg(cx, args, 1);
                let op_s = pairlist_arg(cx, args, 2);
                let dest = pairlist_arg(cx, args, 3);
                let op_int = Ref::from_sexp(op_s, cx)
                    .as_vector::<i32>()
                    .and_then(|v| (!v.is_empty()).then(|| v.get(0)))
                    .unwrap_or(0);
                if let Some(f) = (*dev).define_group {
                    return match cx.call_native6(
                        f as *const c_void,
                        [source.as_ptr() as usize, op_int as usize, dest.as_ptr() as usize, dev as usize, 0, 0],
                        (1 << 0) | (1 << 2),
                        Ret6::Word,
                    )? {
                        Native6::Word(w) => Ok(Sexp::from_ptr(w as *mut u8)),
                        _ => unreachable!(),
                    };
                }
            }
            let _ = R_GE_VERSION;
            Ok(cx.nil().sexp())
        })
    }
}

/// `.External(C_useGroup, ref, trans)`.
// R: group.c:useGroup
pub(super) extern "C" fn use_group(args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let dd = current_device_ptr(cx)?;
            let dev = (*dd).dev;
            if let Some(mode) = (*dev).mode {
                cx.call_native6(mode as *const c_void, [1, dev as usize, 0, 0, 0, 0], 0, Ret6::Word)?;
            }
            if (*dev).device_version >= R_GE_GROUP {
                if (*dd).appending != 0 {
                    cx.warning("Group use ignored (device is appending path)")?;
                } else {
                    let ref_s = pairlist_arg(cx, args, 1);
                    let trans = pairlist_arg(cx, args, 2);
                    if let Some(f) = (*dev).use_group {
                        cx.call_native6(
                            f as *const c_void,
                            [ref_s.as_ptr() as usize, trans.as_ptr() as usize, dev as usize, 0, 0, 0],
                            (1 << 0) | (1 << 1),
                            Ret6::Word,
                        )?;
                    }
                }
            }
            if let Some(mode) = (*dev).mode {
                cx.call_native6(mode as *const c_void, [0, dev as usize, 0, 0, 0, 0], 0, Ret6::Word)?;
            }
            Ok(cx.nil().sexp())
        })
    }
}

/// `.External(C_devUp)`.
// R: group.c:devUp
pub(super) extern "C" fn dev_up(_args: Sexp) -> Sexp {
    // SAFETY: called via `.External` on the isolate's thread.
    unsafe {
        run_native(|cx| {
            let dd = current_device_ptr(cx)?;
            let dev = (*dd).dev;
            let mut left: c_double = 0.0;
            let mut right: c_double = 0.0;
            let mut bottom: c_double = 0.0;
            let mut top: c_double = 0.0;
            if let Some(size_fn) = (*dev).size {
                cx.call_native6(
                    size_fn as *const c_void,
                    [
                        (&mut left as *mut c_double) as usize,
                        (&mut right as *mut c_double) as usize,
                        (&mut bottom as *mut c_double) as usize,
                        (&mut top as *mut c_double) as usize,
                        dev as usize,
                        0,
                    ],
                    0,
                    Ret6::Word,
                )?;
            }
            cx.scope(|cx, s| {
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl(i32::from(top > bottom))])?.finish().into()))?;
                Ok(r.bind(cx).sexp())
            })
        })
    }
}
