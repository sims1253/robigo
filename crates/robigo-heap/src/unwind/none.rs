//! Native entries on a target that compiles no C (`robigo_no_c`:
//! `wasm32-wasip1`, `wasm32-unknown-unknown`): there is no `dlopen`, no
//! conservative C stack scan, and no C `setjmp`/`longjmp`.
//!
//! Built-in pure-Rust base packages (`tools`, `graphics`, `grDevices`, `grid`,
//! `splines`, `parallel`, `stats`) are still dispatched through [`try_call65`]
//! and [`try_call6`] by exact WebAssembly function signature (`(i32, ...) ->
//! i32 | ()`, etc.). When an export body raises an R error, it marks the
//! innermost landing's [`JmpBuf`] via [`mark_jumped`] and returns a sentinel
//! value cleanly through normal Rust/Wasm return, so every frame drops cleanly
//! with zero SJLJ overhead.

use super::{Ret6, Ret65};
use std::cell::Cell;
use std::ffi::{c_int, c_void};

/// The jump record: a boolean flag marked when a Rust export body returns an
/// R exit instead of `longjmp`ing.
#[repr(C)]
#[derive(Default)]
pub struct JmpBuf {
    jumped: Cell<bool>,
}

/// `sizeof` of the jump record.
pub const JMPBUF_SIZE: usize = size_of::<JmpBuf>();

impl JmpBuf {
    /// A record no trampoline has marked.
    #[allow(clippy::declare_interior_mutable_const)]
    pub const UNSET: JmpBuf = JmpBuf { jumped: Cell::new(false) };
}

/// Record that the active native call targeting `jb` exited with an R error
/// (the `robigo_no_c` counterpart of `longjmp`).
///
/// # Safety
/// `jb` must point to a live [`JmpBuf`] owned by an enclosing [`try_call65`]
/// or [`try_call6`] call on the current thread.
#[inline(always)]
pub unsafe fn mark_jumped(jb: *mut JmpBuf) {
    // SAFETY: caller guarantees `jb` points to a live `JmpBuf` on this thread.
    unsafe { (*jb).jumped.set(true) };
}

#[cold]
#[inline(never)]
fn no_native(what: &str) -> ! {
    panic!("robigo: {what}: this platform runs no native code (no C, no dyn.load)")
}

macro_rules! dispatch_call65_arm {
    ($f:expr, $args:expr, $ret:expr, $out:expr; $($idx:literal),*) => {{
        match $ret {
            Ret65::Object => {
                type FnObj = unsafe extern "C" fn($($crate::unwind::none::VoidPtr<{ $idx }>),*) -> *mut c_void;
                // SAFETY: caller guarantees `f` has exact signature `fn(*mut c_void x N) -> *mut c_void`.
                let fun: FnObj = unsafe { std::mem::transmute($f) };
                // SAFETY: `args` has at least N valid slots.
                let res = unsafe { fun($(*$args.add($idx)),*) };
                if !$out.is_null() {
                    // SAFETY: `out` is a valid non-null `*mut *mut c_void`.
                    unsafe { *$out = res };
                }
            }
            Ret65::Void => {
                type FnVoid = unsafe extern "C" fn($($crate::unwind::none::VoidPtr<{ $idx }>),*);
                // SAFETY: caller guarantees `f` has exact signature `fn(*mut c_void x N) -> ()`.
                let fun: FnVoid = unsafe { std::mem::transmute($f) };
                // SAFETY: `args` has at least N valid slots.
                unsafe { fun($(*$args.add($idx)),*) };
            }
        }
    }};
}

/// Helper alias so `dispatch_call65_arm!` can repeat `*mut c_void` per index.
pub(crate) type VoidPtr<const I: usize> = *mut c_void;

/// Exact-signature 0..=65 argument dispatch for `.Call`/`.External`/`.C`/`.Fortran`
/// built-in package routines on `robigo_no_c` targets.
///
/// # Safety
/// `jb` is a live [`JmpBuf`]; `f` has the exact C-ABI signature matching
/// `(nargs, ret)`; `args` has at least `nargs` slots (`0 <= nargs <= 65`);
/// `out` is valid for writes when `ret` is [`Ret65::Object`].
pub unsafe fn try_call65(
    jb: *mut JmpBuf,
    f: *const c_void,
    args: *mut *mut c_void,
    nargs: c_int,
    ret: Ret65,
    out: *mut *mut c_void,
    _scan_top: *mut usize,
    _plain: c_int,
) -> c_int {
    // SAFETY: caller guarantees `jb` points to a live `JmpBuf`.
    unsafe { (*jb).jumped.set(false) };
    match nargs {
        0 => dispatch_call65_arm!(f, args, ret, out; ),
        1 => dispatch_call65_arm!(f, args, ret, out; 0),
        2 => dispatch_call65_arm!(f, args, ret, out; 0, 1),
        3 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2),
        4 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3),
        5 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4),
        6 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5),
        7 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6),
        8 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7),
        9 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8),
        10 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9),
        11 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10),
        12 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11),
        13 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12),
        14 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13),
        15 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14),
        16 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15),
        17 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16),
        18 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17),
        19 => dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18),
        20 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19)
        }
        21 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20)
        }
        22 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21)
        }
        23 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22)
        }
        24 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23)
        }
        25 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24)
        }
        26 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25)
        }
        27 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26)
        }
        28 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27)
        }
        29 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28)
        }
        30 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29)
        }
        31 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30)
        }
        32 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31)
        }
        33 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32)
        }
        34 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33)
        }
        35 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34)
        }
        36 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35)
        }
        37 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36)
        }
        38 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37)
        }
        39 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38)
        }
        40 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39)
        }
        41 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40)
        }
        42 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41)
        }
        43 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42)
        }
        44 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43)
        }
        45 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44)
        }
        46 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45)
        }
        47 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46)
        }
        48 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47)
        }
        49 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48)
        }
        50 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49)
        }
        51 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50)
        }
        52 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51)
        }
        53 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52)
        }
        54 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53)
        }
        55 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54)
        }
        56 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55)
        }
        57 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56)
        }
        58 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57)
        }
        59 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58)
        }
        60 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59)
        }
        61 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60)
        }
        62 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61)
        }
        63 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62)
        }
        64 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63)
        }
        65 => {
            dispatch_call65_arm!(f, args, ret, out; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64)
        }
        _ => panic!("robigo: try_call65: unsupported nargs {nargs}"),
    }
    // SAFETY: `jb` is still live.
    c_int::from(unsafe { (*jb).jumped.get() })
}

macro_rules! dispatch_call6_arm {
    ($f:expr, $a:expr, $ret:expr, $out:expr; $($idx:literal),*) => {{
        match $ret {
            Ret6::Word => {
                type FnWord = unsafe extern "C" fn($($crate::unwind::none::WordArg<{ $idx }>),*) -> usize;
                // SAFETY: caller guarantees `f` has exact signature `fn(usize x N) -> usize`.
                let fun: FnWord = unsafe { std::mem::transmute($f) };
                // SAFETY: caller guarantees `a[0..n]` are valid arguments for `fun`.
                let res = unsafe { fun($($a[$idx]),*) };
                if !$out.is_null() {
                    // SAFETY: `out` points to a `usize` or zeroed `[u64; 2]` (little-endian low word).
                    unsafe { *$out.cast::<usize>() = res };
                }
            }
            Ret6::Double => {
                type FnDouble = unsafe extern "C" fn($($crate::unwind::none::WordArg<{ $idx }>),*) -> f64;
                // SAFETY: caller guarantees `f` has exact signature `fn(usize x N) -> f64`.
                let fun: FnDouble = unsafe { std::mem::transmute($f) };
                // SAFETY: caller guarantees `a[0..n]` are valid arguments for `fun`.
                let res = unsafe { fun($($a[$idx]),*) };
                if !$out.is_null() {
                    // SAFETY: `out` points to an `f64` (or `[u64; 2]`).
                    unsafe { *$out.cast::<f64>() = res };
                }
            }
            Ret6::Complex => {
                type FnComplex = unsafe extern "C" fn($($crate::unwind::none::WordArg<{ $idx }>),*) -> crate::Rcomplex;
                // SAFETY: caller guarantees `f` has exact signature `fn(usize x N) -> Rcomplex`.
                let fun: FnComplex = unsafe { std::mem::transmute($f) };
                // SAFETY: caller guarantees `a[0..n]` are valid arguments for `fun`.
                let res = unsafe { fun($($a[$idx]),*) };
                if !$out.is_null() {
                    // SAFETY: `out` points to `[u64; 2]`.
                    unsafe { *$out.cast::<crate::Rcomplex>() = res };
                }
            }
            Ret6::Void => {
                type FnVoid = unsafe extern "C" fn($($crate::unwind::none::WordArg<{ $idx }>),*);
                // SAFETY: caller guarantees `f` has exact signature `fn(usize x N) -> ()`.
                let fun: FnVoid = unsafe { std::mem::transmute($f) };
                // SAFETY: caller guarantees `a[0..n]` are valid arguments for `fun`.
                unsafe { fun($($a[$idx]),*) };
            }
        }
    }};
}

/// Helper alias so `dispatch_call6_arm!` can repeat `usize` per index.
pub(crate) type WordArg<const I: usize> = usize;

/// Exact-signature 0..=6 word-argument dispatch for internal Rust callbacks on
/// `robigo_no_c` targets.
///
/// # Safety
/// `jb` is a live [`JmpBuf`]; `f` has the exact C-ABI signature matching
/// `(n, ret)`; `0 <= n <= 6`; `out` is valid for writes matching `ret`.
pub unsafe fn try_call6(
    jb: *mut JmpBuf,
    f: *const c_void,
    a: &[usize; 6],
    n: usize,
    ret: Ret6,
    out: *mut c_void,
    _scan_top: *mut usize,
) -> c_int {
    // SAFETY: caller guarantees `jb` points to a live `JmpBuf`.
    unsafe { (*jb).jumped.set(false) };
    match n {
        0 => dispatch_call6_arm!(f, a, ret, out; ),
        1 => dispatch_call6_arm!(f, a, ret, out; 0),
        2 => dispatch_call6_arm!(f, a, ret, out; 0, 1),
        3 => dispatch_call6_arm!(f, a, ret, out; 0, 1, 2),
        4 => dispatch_call6_arm!(f, a, ret, out; 0, 1, 2, 3),
        5 => dispatch_call6_arm!(f, a, ret, out; 0, 1, 2, 3, 4),
        6 => dispatch_call6_arm!(f, a, ret, out; 0, 1, 2, 3, 4, 5),
        _ => panic!("robigo: try_call6: unsupported arity {n}"),
    }
    // SAFETY: `jb` is still live.
    c_int::from(unsafe { (*jb).jumped.get() })
}

/// Never reached on `robigo_no_c`: Rust exports leave via [`mark_jumped`] and
/// normal return instead of `longjmp`.
///
/// # Safety
/// None needed: it refuses.
pub unsafe fn jump(_jb: *mut JmpBuf) -> ! {
    no_native("jump")
}

/// `(sizeof, alignof)` of the jump record.
pub fn c_jmpbuf_layout() -> (usize, usize) {
    (size_of::<JmpBuf>(), align_of::<JmpBuf>())
}

/// The collector's scan of the C segments, behind no C frame: there are no
/// C segments, and no registers to spill (wasm32 keeps its locals out of
/// addressable memory), so `cb` runs directly.
///
/// # Safety
/// `cb(ctx)` must be safe to call.
pub(crate) unsafe fn robigo_heap_spill(cb: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void) {
    // SAFETY: the caller's contract.
    unsafe { cb(ctx) }
}

/// The conservative scan's loads of a C segment: there are none to scan.
///
/// # Safety
/// None needed: it refuses.
pub(crate) unsafe fn robigo_heap_scan_words(
    _from: usize,
    _to: usize,
    _min: usize,
    _max: usize,
    _hit: unsafe extern "C" fn(*mut c_void, usize, usize),
    _ctx: *mut c_void,
) {
    no_native("robigo_heap_scan_words (a C segment on a platform without C)")
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn add2(a: *mut c_void, b: *mut c_void) -> *mut c_void {
        (a as usize + b as usize) as *mut c_void
    }

    unsafe extern "C" fn sum10(
        a0: *mut c_void,
        a1: *mut c_void,
        a2: *mut c_void,
        a3: *mut c_void,
        a4: *mut c_void,
        a5: *mut c_void,
        a6: *mut c_void,
        a7: *mut c_void,
        a8: *mut c_void,
        a9: *mut c_void,
    ) -> *mut c_void {
        let s = a0 as usize
            + a1 as usize
            + a2 as usize
            + a3 as usize
            + a4 as usize
            + a5 as usize
            + a6 as usize
            + a7 as usize
            + a8 as usize
            + a9 as usize;
        s as *mut c_void
    }

    unsafe extern "C" fn raise_via_mark(jb: *mut c_void) -> *mut c_void {
        // SAFETY: test passes a live `*mut JmpBuf`.
        unsafe { mark_jumped(jb.cast::<JmpBuf>()) };
        std::ptr::null_mut()
    }

    unsafe extern "C" fn ret_double(a: usize, b: usize) -> f64 {
        (a as f64 + b as f64) * 0.5
    }

    unsafe extern "C" fn ret_complex(a: usize, b: usize) -> crate::Rcomplex {
        crate::Rcomplex { r: a as f64, i: b as f64 }
    }

    #[test]
    fn wasm_exact_signature_dispatch_and_mark_jumped() {
        let mut jb = JmpBuf::UNSET;
        let mut out: *mut c_void = std::ptr::null_mut();

        let mut args2 = [13usize as *mut c_void, 29usize as *mut c_void];
        // SAFETY: `add2` takes 2 `*mut c_void` args and returns `*mut c_void`.
        let jumped = unsafe {
            try_call65(
                &mut jb,
                add2 as *const c_void,
                args2.as_mut_ptr(),
                2,
                Ret65::Object,
                &mut out,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(jumped, 0);
        assert_eq!(out as usize, 42);

        let mut args10: [*mut c_void; 10] = std::array::from_fn(|i| (i + 1) as *mut c_void);
        // SAFETY: `sum10` takes 10 `*mut c_void` args and returns `*mut c_void`.
        let jumped = unsafe {
            try_call65(
                &mut jb,
                sum10 as *const c_void,
                args10.as_mut_ptr(),
                10,
                Ret65::Object,
                &mut out,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(jumped, 0);
        assert_eq!(out as usize, 55);

        let mut args_err = [(&mut jb as *mut JmpBuf).cast::<c_void>()];
        // SAFETY: `raise_via_mark` marks `jb` jumped and returns null.
        let jumped = unsafe {
            try_call65(
                &mut jb,
                raise_via_mark as *const c_void,
                args_err.as_mut_ptr(),
                1,
                Ret65::Object,
                &mut out,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(jumped, 1);

        let mut d_out = [0u64; 2];
        let a6 = [40usize, 3, 0, 0, 0, 0];
        // SAFETY: `ret_double` takes 2 `usize` args and returns `f64`.
        let jumped = unsafe {
            try_call6(
                &mut jb,
                ret_double as *const c_void,
                &a6,
                2,
                Ret6::Double,
                d_out.as_mut_ptr().cast(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(jumped, 0);
        assert_eq!(f64::from_bits(d_out[0]), 21.5);

        let mut c_out = crate::Rcomplex { r: 0.0, i: 0.0 };
        // SAFETY: `ret_complex` takes 2 `usize` args and returns `Rcomplex`.
        let jumped = unsafe {
            try_call6(
                &mut jb,
                ret_complex as *const c_void,
                &a6,
                2,
                Ret6::Complex,
                (&mut c_out as *mut crate::Rcomplex).cast(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(jumped, 0);
        assert_eq!((c_out.r, c_out.i), (40.0, 3.0));
    }
}
