//! Shared ABI between Rust and Cranelift-compiled Tier 1 native code.
//!
//! Native code never allocates, never triggers GC, and never holds unrooted
//! `Sexp` pointers across any call that can allocate or collect (`docs/g3.md`
//! §3, §9.2). Whenever a guard fails, an interrupt/safepoint is pending, or a
//! slow path is needed, native code writes back state and returns to Rust,
//! which resumes the VM at the exact op (`deopt_pc`) or falls back to the VM
//! call (`STATUS_BAIL`).

#![allow(unsafe_code)]

use robigo_rtcore::Cx;
use std::mem::offset_of;

/// Execution completed normally (loop exited cleanly or closure returned).
pub const STATUS_OK: u8 = 0;
/// Op-granularity deoptimization: resume VM at `JitCtx::deopt_pc`.
pub const STATUS_DEOPT: u8 = 1;
/// Pure closure bailed before any observable effect: run the VM call from scratch.
pub const STATUS_BAIL: u8 = 2;

/// Visibility flag values stored in `JitCtx::visible`.
pub const VIS_KEEP: u8 = 0;
pub const VIS_TRUE: u8 = 1;
pub const VIS_FALSE: u8 = 2;

/// Native scalar / vector value types used by the Tier 1 IR compiler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum JType {
    /// Unboxed 64-bit IEEE-754 double (`REALSXP` scalar).
    Real = 0,
    /// Unboxed 32-bit signed integer (`INTSXP` scalar; `i32::MIN` is `NA_integer_`).
    Int = 1,
    /// Unboxed 32-bit logical (`LGLSXP` scalar: 0, 1, or `i32::MIN` for `NA`).
    Lgl = 2,
    /// Plain `REALSXP` vector descriptor (`VecDesc`).
    VecReal = 3,
    /// Plain `INTSXP` vector descriptor (`VecDesc`).
    VecInt = 4,
    /// Plain `LGLSXP` vector descriptor (`VecDesc`).
    VecLgl = 5,
    /// Read-only `OWN_ALTREP` compact `INTSXP` sequence (`VecDesc` start/step).
    CompactInt = 6,
    /// Read-only `OWN_ALTREP` compact `REALSXP` sequence (`VecDesc` start/step as `f64::to_bits`).
    CompactReal = 7,
    /// Plain 2D `REALSXP` matrix (`dim = c(nrow, ncol)` in `VecDesc` `start`/`step`).
    MatReal = 8,
    /// Plain 2D `INTSXP` matrix (`dim = c(nrow, ncol)` in `VecDesc` `start`/`step`).
    MatInt = 9,
    /// Plain 2D `LGLSXP` matrix (`dim = c(nrow, ncol)` in `VecDesc` `start`/`step`).
    MatLgl = 10,
}

impl JType {
    #[inline(always)]
    pub const fn is_scalar(self) -> bool {
        matches!(self, JType::Real | JType::Int | JType::Lgl)
    }

    #[inline(always)]
    pub const fn is_vector(self) -> bool {
        matches!(
            self,
            JType::VecReal
                | JType::VecInt
                | JType::VecLgl
                | JType::CompactInt
                | JType::CompactReal
                | JType::MatReal
                | JType::MatInt
                | JType::MatLgl
        )
    }
}

/// Execution context passed as the first pointer argument to every compiled
/// Tier 1 function.
#[repr(C)]
pub struct JitCtx {
    /// Thin pointer to a `&Cx` on the Rust caller's stack, for read-only poll
    /// checks (`jit_poll_check`). (`Cx` itself is a DST, so a thin indirection
    /// keeps `JitCtx` strictly FFI-safe.)
    pub cx: *const std::ffi::c_void,
    /// Pointer to `Isolate::poll` (`AtomicU32` storage); nonzero means GC or
    /// safepoint work is pending.
    pub poll_ptr: *const u32,
    /// Current `bcEval` evaluation counter (`0..=1024`).
    pub bc_evalcount: i32,
    /// Remaining recursion depth budget for native closure calls.
    pub depth_budget: i32,
    /// Exact VM instruction index to resume at on `STATUS_DEOPT`.
    pub deopt_pc: u32,
    /// `STATUS_OK`, `STATUS_DEOPT`, or `STATUS_BAIL`.
    pub status: u8,
    /// `VIS_KEEP`, `VIS_TRUE`, or `VIS_FALSE`.
    pub visible: u8,
    /// Nonzero when `ROBIGO_NO_INPLACE=1` is active (forbids in-place vector writes).
    pub no_inplace: u8,
    /// Set to `1` by `jit_r_pow` / `jit_myfmod` when `arith::real_op_lost`
    /// indicates a precision-loss warning must be emitted by the VM.
    pub op_lost: u8,
    /// `(start, len, step)` spilled by a deopt point that has a live virtual
    /// `Seq` or `Slice` register so `run_compiled_loop` can materialize it.
    pub slice_out: [i64; 3],
}

pub const OFF_CTX_CX: i32 = offset_of!(JitCtx, cx) as i32;
pub const OFF_CTX_POLL_PTR: i32 = offset_of!(JitCtx, poll_ptr) as i32;
pub const OFF_CTX_BC_EVALCOUNT: i32 = offset_of!(JitCtx, bc_evalcount) as i32;
pub const OFF_CTX_DEPTH_BUDGET: i32 = offset_of!(JitCtx, depth_budget) as i32;
pub const OFF_CTX_DEOPT_PC: i32 = offset_of!(JitCtx, deopt_pc) as i32;
pub const OFF_CTX_STATUS: i32 = offset_of!(JitCtx, status) as i32;
pub const OFF_CTX_VISIBLE: i32 = offset_of!(JitCtx, visible) as i32;
pub const OFF_CTX_NO_INPLACE: i32 = offset_of!(JitCtx, no_inplace) as i32;
pub const OFF_CTX_OP_LOST: i32 = offset_of!(JitCtx, op_lost) as i32;
pub const OFF_CTX_SLICE_OUT: i32 = offset_of!(JitCtx, slice_out) as i32;

/// Descriptor for a plain standard-storage vector (`REALSXP`, `INTSXP`, `LGLSXP`)
/// or read-only `OWN_ALTREP` compact sequence passed into a compiled loop.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VecDesc {
    /// Pointer to inline element data (`*mut f64` or `*mut i32`), or null for compact sequences.
    pub data: *mut u8,
    /// Number of elements (`XLENGTH`).
    pub len: i64,
    /// `1` if the vector is unshared (`refcnt <= 1`), not traced, and
    /// `!cx.no_inplace()`, so in-place element writes are legal; `0` otherwise.
    pub writable: u64,
    /// Compact sequence start (`i64` for `CompactInt`, `f64::to_bits() as i64` for `CompactReal`).
    pub start: i64,
    /// Compact sequence step (`i64` for `CompactInt`, `f64::to_bits() as i64` for `CompactReal`).
    pub step: i64,
}

pub const OFF_VEC_DATA: i32 = offset_of!(VecDesc, data) as i32;
pub const OFF_VEC_LEN: i32 = offset_of!(VecDesc, len) as i32;
pub const OFF_VEC_WRITABLE: i32 = offset_of!(VecDesc, writable) as i32;
pub const OFF_VEC_START: i32 = offset_of!(VecDesc, start) as i32;
pub const OFF_VEC_STEP: i32 = offset_of!(VecDesc, step) as i32;
pub const VEC_DESC_SIZE: i32 = size_of::<VecDesc>() as i32;

/// Descriptor for a `for` loop's integer/double sequence state passed into a
/// compiled loop.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ForDesc {
    /// For compact arithmetic sequences (`1:N` / `seq_len(N)`): current value
    /// as `i64`; for standard vectors: current 0-based index.
    pub idx: i64,
    /// Total number of elements in the sequence (not just the current chunk).
    pub len: i64,
    /// For compact `INTSXP` sequences: first value (`n1` as `i64`); unused for
    /// standard vectors (`data != null`).
    pub start: i64,
    /// For compact `INTSXP` sequences: step (`+1` or `-1`); `0` for standard
    /// vector backed by `data`.
    pub step: i64,
    /// Pointer to standard vector element data, or null for compact sequence.
    pub data: *const u8,
    /// Last loop-variable value written (low 32 bits for `INTSXP`, full 64 bits
    /// for `REALSXP`), plus `written` flag so exit/deopt commits the exact
    /// loop variable value.
    pub cur_val: u64,
    /// `1` if at least one step ran in native code and `cur_val` must be
    /// committed back to the loop variable cell.
    pub stepped: u64,
    /// `1` if an inner virtual `for` loop is currently active (between
    /// `ForPrep` and `ForDone`) and must be materialized into `act` on deopt.
    pub active: u64,
}

pub const OFF_FOR_IDX: i32 = offset_of!(ForDesc, idx) as i32;
pub const OFF_FOR_LEN: i32 = offset_of!(ForDesc, len) as i32;
pub const OFF_FOR_START: i32 = offset_of!(ForDesc, start) as i32;
pub const OFF_FOR_STEP: i32 = offset_of!(ForDesc, step) as i32;
pub const OFF_FOR_DATA: i32 = offset_of!(ForDesc, data) as i32;
pub const OFF_FOR_CUR_VAL: i32 = offset_of!(ForDesc, cur_val) as i32;
pub const OFF_FOR_STEPPED: i32 = offset_of!(ForDesc, stepped) as i32;
pub const OFF_FOR_ACTIVE: i32 = offset_of!(ForDesc, active) as i32;
pub const FOR_DESC_SIZE: i32 = size_of::<ForDesc>() as i32;

/// Read-only poll check invoked by native code once every 1024 back-edges or
/// recursive calls (matching `bcEval`'s `BC_COUNT_DELTA = 1023`).
///
/// NEVER allocates, NEVER collects, and NEVER runs R code, so live native
/// registers remain valid across the call.
///
/// Returns `1` if a safepoint (`GC_DUE`), pending finalizer, or user interrupt
/// requires handing control back to the VM; returns `0` if execution may
/// continue cleanly.
///
/// # Safety
/// `cx_ptr` must point to a valid `&Cx` on the caller's stack for the duration
/// of the native call.
pub(crate) unsafe extern "C" fn jit_poll_check(cx_ptr: *const std::ffi::c_void) -> i32 {
    // SAFETY: `JitCtx::cx` points to the live `&Cx` local on the caller's
    // stack, and we perform only read-only checks.
    let cx: &Cx = unsafe { *(cx_ptr as *const &Cx) };
    if cx.safepoint_pending() || cx.finalizers_pending() || cx.has_pending_interrupt() { 1 } else { 0 }
}

/// Helper for double power `a ^ b` using GNU R's exact `real_op_lost`
/// semantics; sets `ctx.op_lost = 1` when the VM must emit a warning.
///
/// # Safety
/// `ctx` must point to a valid, exclusively accessible `JitCtx` for the
/// duration of the call.
pub(crate) unsafe extern "C" fn jit_r_pow(ctx: *mut JitCtx, a: f64, b: f64) -> f64 {
    let (v, lost) =
        robigo_rtbuiltins::kernel::arith::real_op_lost(robigo_rtbuiltins::kernel::arith::ArithOp::Pow, a, b, true);
    // SAFETY: caller's contract: `ctx` is a live `JitCtx`.
    unsafe { (*ctx).op_lost = u8::from(lost) };
    v
}

/// Helper for `a %% b` on doubles using GNU R's exact `real_op_lost`
/// semantics; sets `ctx.op_lost = 1` when the VM must emit the precision-loss
/// warning.
///
/// # Safety
/// `ctx` must point to a valid, exclusively accessible `JitCtx` for the
/// duration of the call.
pub(crate) unsafe extern "C" fn jit_myfmod(ctx: *mut JitCtx, a: f64, b: f64) -> f64 {
    let (v, lost) =
        robigo_rtbuiltins::kernel::arith::real_op_lost(robigo_rtbuiltins::kernel::arith::ArithOp::Mod, a, b, true);
    // SAFETY: caller's contract: `ctx` is a live `JitCtx`.
    unsafe { (*ctx).op_lost = u8::from(lost) };
    v
}

/// Helper for `a %/% b` on doubles using GNU R's `myfloor`.
pub(crate) extern "C" fn jit_myfloor(a: f64, b: f64) -> f64 {
    robigo_numerics::arith::myfloor(a, b)
}

/// Helper for scalar `Op::Math1` (`exp`, `log`, and non-nmath `BC_MATH1`).
/// Preserves input `NaN`/`NA_real_` payloads and sets `ctx.op_lost = 1` when
/// a non-NaN input produces `NaN` (requiring GNU R's `"NaNs produced"` warning).
///
/// # Safety
/// `ctx` must point to a valid, exclusively accessible `JitCtx` for the
/// duration of the call.
pub(crate) unsafe extern "C" fn jit_math1(ctx: *mut JitCtx, kind: u32, a: f64) -> f64 {
    let v = match kind {
        k if k == crate::ir::MATH_SQRT as u32 => a.sqrt(),
        k if k == crate::ir::MATH_EXP as u32 => a.exp(),
        k if k == crate::ir::MATH_LOG as u32 => robigo_rtbuiltins::math::bc_log(a),
        k => match robigo_rtbuiltins::math::BC_MATH1.get(k as usize) {
            Some(entry) if !entry.2 => (entry.1)(a),
            _ => {
                // SAFETY: caller's contract: `ctx` is a live `JitCtx`.
                unsafe { (*ctx).op_lost = 1 };
                return f64::NAN;
            }
        },
    };
    let (res, lost) = if v.is_nan() { if a.is_nan() { (a, false) } else { (v, true) } } else { (v, false) };
    // SAFETY: caller's contract: `ctx` is a live `JitCtx`.
    unsafe { (*ctx).op_lost = u8::from(lost) };
    res
}

/// Helper for scalar `Op::Math1` with `MATH_LOGBASE` (`log(x, base)`).
///
/// # Safety
/// `ctx` must point to a valid, exclusively accessible `JitCtx` for the
/// duration of the call.
pub(crate) unsafe extern "C" fn jit_logbase(ctx: *mut JitCtx, a: f64, b: f64) -> f64 {
    let v = robigo_rtbuiltins::math::bc_logbase(a, b);
    let (res, lost) = if v.is_nan() {
        if a.is_nan() {
            (a, false)
        } else if b.is_nan() {
            (b, false)
        } else {
            (v, true)
        }
    } else {
        (v, false)
    };
    // SAFETY: caller's contract: `ctx` is a live `JitCtx`.
    unsafe { (*ctx).op_lost = u8::from(lost) };
    res
}
