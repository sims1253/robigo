//! The native entries on a target that runs no C (build.rs's
//! `robigo_no_c`: wasm32-wasip1, wasm32-unknown-unknown): there is no
//! code to enter, so no jump record and no C segment of the conservative
//! scan. The entries keep their signatures, so the runtime builds unchanged
//! above them, and refuse if ever reached: every path to one starts at a
//! routine that only a loaded library (`dyn.load`) or C code provides, and
//! the platform has neither.

use super::{Ret6, Ret65};
use std::ffi::{c_int, c_void};

/// The jump record: none, on a target where nothing jumps.
#[repr(C)]
#[derive(Default)]
pub struct JmpBuf(());

/// `sizeof` of the jump record (none: 0).
pub const JMPBUF_SIZE: usize = 0;

impl JmpBuf {
    /// A record no trampoline has set (the only one there is).
    pub const UNSET: JmpBuf = JmpBuf(());
}

#[cold]
#[inline(never)]
fn no_native(what: &str) -> ! {
    panic!("robigo: {what}: this platform runs no native code (no C, no dyn.load)")
}

/// As on a target with C: never reached here.
///
/// # Safety
/// None needed: it refuses.
pub unsafe fn try_call65(
    _jb: *mut JmpBuf,
    _f: *const c_void,
    _args: *mut *mut c_void,
    _nargs: c_int,
    _ret: Ret65,
    _out: *mut *mut c_void,
    _scan_top: *mut usize,
    _plain: c_int,
) -> c_int {
    no_native("robigo_heap_try_call65")
}

/// As on a target with C: never reached here.
///
/// # Safety
/// None needed: it refuses.
pub unsafe fn try_call6(
    _jb: *mut JmpBuf,
    _f: *const c_void,
    _a: &[usize; 6],
    _n: usize,
    _ret: Ret6,
    _out: *mut c_void,
    _scan_top: *mut usize,
) -> c_int {
    no_native("robigo_heap_try_call6")
}

/// As on a target with C: no trampoline set `jb`, so never reached here.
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
