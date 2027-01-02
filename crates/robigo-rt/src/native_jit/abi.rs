//! Shared ABI between Rust and Cranelift-compiled Tier 1 native code.
//!
//! Native code never allocates, never triggers GC, and never holds unrooted
//! `Sexp` pointers across any call that can allocate or collect (`docs/g3.md`
//! §3, §9.2). Whenever a guard fails, an interrupt/safepoint is pending, or a
//! slow path is needed, native code writes back state and returns to Rust,
//! which resumes the VM at the exact op (`deopt_pc`) or falls back to the VM
//! call (`STATUS_BAIL`).
#![allow(unsafe_code)]

use robigo_heap::Sexp;
use robigo_heap::types::{INTSXP, LGLSXP, REALSXP};
use robigo_rtcore::Cx;
use std::mem::offset_of;

pub const STATUS_OK: u8 = 0;
pub const STATUS_DEOPT: u8 = 1;
/// Pure closure bailed before any observable effect: run the VM call from scratch.
pub const STATUS_BAIL: u8 = 2;

pub const VIS_KEEP: u8 = 0;
pub const VIS_TRUE: u8 = 1;
pub const VIS_FALSE: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum JType {
    Real = 0,
    Int = 1,
    Lgl = 2,
    VecReal = 3,
    VecInt = 4,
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
    /// Plain `VECSXP` list (`VecDesc.start = truelen capacity`, `VecDesc.step = Sexp ptr`).
    VecList = 11,
    /// Unboxed 128-bit complex scalar (`CPLXSXP`, two `f64`s `re`, `im` in consecutive slots).
    Complex = 12,
}

impl JType {
    #[inline(always)]
    pub const fn is_scalar(self) -> bool {
        matches!(self, JType::Real | JType::Int | JType::Lgl)
    }

    #[inline(always)]
    pub const fn is_loop_scalar(self) -> bool {
        matches!(self, JType::Real | JType::Int | JType::Lgl | JType::Complex)
    }

    #[inline(always)]
    pub const fn scalar_slots(self) -> usize {
        if matches!(self, JType::Complex) { 2 } else { 1 }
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
                | JType::VecList
        )
    }
}

#[repr(C)]
pub struct JitCtx {
    /// Thin pointer to a `&Cx` on the Rust caller's stack, for read-only poll
    /// checks (`jit_poll_check`). (`Cx` itself is a DST, so a thin indirection
    /// keeps `JitCtx` strictly FFI-safe.)
    pub cx: *const std::ffi::c_void,
    pub poll_ptr: *const u32,
    pub bc_evalcount: i32,
    /// Eval ticks committed by inlined expression closures in a native loop.
    pub evalcount: i32,
    pub depth_budget: i32,
    pub deopt_pc: u32,
    pub status: u8,
    pub visible: u8,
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
pub const OFF_CTX_EVALCOUNT: i32 = offset_of!(JitCtx, evalcount) as i32;
pub const OFF_CTX_BC_EVALCOUNT: i32 = offset_of!(JitCtx, bc_evalcount) as i32;
pub const OFF_CTX_DEPTH_BUDGET: i32 = offset_of!(JitCtx, depth_budget) as i32;
pub const OFF_CTX_DEOPT_PC: i32 = offset_of!(JitCtx, deopt_pc) as i32;
pub const OFF_CTX_STATUS: i32 = offset_of!(JitCtx, status) as i32;
pub const OFF_CTX_VISIBLE: i32 = offset_of!(JitCtx, visible) as i32;
pub const OFF_CTX_OP_LOST: i32 = offset_of!(JitCtx, op_lost) as i32;
pub const OFF_CTX_SLICE_OUT: i32 = offset_of!(JitCtx, slice_out) as i32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VecDesc {
    /// Pointer to inline element data (`*mut f64` or `*mut i32`), or null for compact sequences.
    pub data: *mut u8,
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
pub const OFF_FOR_STEPPED: i32 = offset_of!(ForDesc, stepped) as i32;
pub const OFF_FOR_ACTIVE: i32 = offset_of!(ForDesc, active) as i32;
pub const FOR_DESC_SIZE: i32 = size_of::<ForDesc>() as i32;

/// Read-only poll check invoked by native code once every 1024 back-edges or
/// recursive calls (matching `bcEval`'s `BC_COUNT_DELTA = 1023`).
///
/// NEVER allocates, NEVER collects, and NEVER runs R code, so live native
/// registers remain valid across the call.
///
/// Returns `1` if a safepoint (`GC_DUE`), pending finalizer, user interrupt,
/// active time limit, or active embedding `R_ProcessEvents` callback requires
/// handing control back to the VM; returns `0` if execution may continue
/// cleanly.
///
/// # Safety
/// `cx_ptr` must point to a valid `&Cx` on the caller's stack for the duration
/// of the native call.
pub(crate) unsafe extern "C" fn jit_poll_check(cx_ptr: *const std::ffi::c_void) -> i32 {
    // SAFETY: `JitCtx::cx` points to the live `&Cx` local on the caller's
    // stack, and we perform only read-only checks.
    let cx: &Cx = unsafe { *(cx_ptr as *const &Cx) };
    if cx.safepoint_pending() || cx.finalizers_pending() || cx.has_pending_interrupt() || cx.has_front_end_events() {
        1
    } else {
        0
    }
}

/// Lightweight interrupt check for non-allocating leaf vector kernels (`#380`).
/// Does not bail on `GC_DUE` (`safepoint_pending()`), since the output vector
/// is already allocated and no further heap allocations occur inside the kernel.
///
/// # Safety
/// `cx_ptr` must point to a valid `&Cx` on the caller's stack.
pub(crate) unsafe extern "C" fn jit_interrupt_check(cx_ptr: *const std::ffi::c_void) -> i32 {
    // SAFETY: `JitCtx::cx` points to the live `&Cx` local on the caller's
    // stack, and we perform only read-only checks.
    let cx: &Cx = unsafe { *(cx_ptr as *const &Cx) };
    if cx.has_pending_interrupt() || cx.has_front_end_events() { 1 } else { 0 }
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

pub(crate) extern "C" fn jit_myfloor(a: f64, b: f64) -> f64 {
    robigo_numerics::arith::myfloor(a, b)
}

/// Helper for complex modulus `abs(a + b*i) = hypot(a, b)` on non-NaN inputs
/// (matches `robigo_rtbuiltins::math`'s `z.r.hypot(z.i)` bit-for-bit).
pub(crate) extern "C" fn jit_hypot(a: f64, b: f64) -> f64 {
    a.hypot(b)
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

/// Static provenance of an unboxed `Lgl` scalar in native JIT code.
///
/// GNU R's `ScalarLogical` returns one of three shared singletons
/// (`R_FalseValue`, `R_TrueValue`, `R_LogicalNAValue`), whereas ops like
/// `&`/`|`, `!numeric`, `lgl == x`, `is.na`, and `missing()` allocate a fresh
/// `LGLSXP(1)`. Tracking provenance statically lets compiled code materialize
/// the exact GNU R representation on return, deopt, list-set, and `<<-`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LglProv {
    /// Guaranteed GNU R shared singleton (`ScalarLogical`).
    Shared,
    /// Guaranteed fresh `allocVector(LGLSXP, 1)`.
    Fresh,
    /// Dynamic / mixed (e.g. forwarded formal parameter, free var, or merge of
    /// `Shared` and `Fresh`): safe to consume by value, must not escape as a
    /// synthesized `Sexp` / `Slot`.
    Unknown,
}

impl LglProv {
    #[inline]
    pub(crate) const fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Shared, Self::Shared) => Self::Shared,
            (Self::Fresh, Self::Fresh) => Self::Fresh,
            _ => Self::Unknown,
        }
    }

    #[inline]
    pub(crate) const fn is_fresh(self) -> Option<bool> {
        match self {
            Self::Shared => Some(false),
            Self::Fresh => Some(true),
            Self::Unknown => None,
        }
    }
}

/// Non-collecting fast path for `VECSXP` list element subassignment `l[[idx1]] <- scalar`.
///
/// Allocates a length-1 atomic vector via `Cx::alloc_vector_raw` (which NEVER triggers GC;
/// it returns `Err(NeedGc)` if the nursery is full or GC is due) — or uses `Cx::logical_value`
/// for shared logicals (`ty == 2`; `ty == 3` allocates a fresh `LGLSXP(1)`), optionally grows
/// `l` in place within its `truelen` capacity (`vd.start`), and writes the element via
/// `Sexp::set_elt` (maintaining GC write barriers and refcnts).
///
/// Returns `0` on success; returns `1` (with zero observable mutation) when deopt to the
/// VM is required (`!writable`, `idx1 < 1`, `idx1 > capacity`, or `NeedGc`).
///
/// # Safety
/// `ctx` and `vd` must point to live, valid structs for the duration of the call; `vd.step`
/// must hold a live plain unshared `VECSXP` `Sexp` pointer of this isolate when `vd.writable != 0`.
pub(crate) unsafe extern "C" fn jit_list_set_scalar(
    ctx: *mut JitCtx,
    vd: *mut VecDesc,
    idx1: i64,
    raw: u64,
    ty: u32,
) -> i32 {
    // SAFETY: caller's contract.
    let desc = unsafe { &mut *vd };
    if desc.writable == 0 || idx1 < 1 || idx1 > desc.start {
        return 1;
    }
    // SAFETY: `ctx.cx` points to the live `&Cx` on the caller's stack.
    let cx: &Cx = unsafe { *((*ctx).cx as *const &Cx) };
    // Allocate BEFORE mutating `sx` so `Err(NeedGc)` leaves zero observable effect.
    // `ty`: 0 = Real, 1 = Int, 2 = shared Lgl (`ScalarLogical`), 3 = fresh Lgl.
    let val_sexp = match ty {
        0 => {
            let Ok(s) = cx.alloc_vector_raw(REALSXP, 1) else {
                return 1;
            };
            // SAFETY: freshly allocated length-1 REALSXP.
            unsafe { *(s.std_data() as *mut f64) = f64::from_bits(raw) };
            s
        }
        1 => {
            let Ok(s) = cx.alloc_vector_raw(INTSXP, 1) else {
                return 1;
            };
            // SAFETY: freshly allocated length-1 INTSXP.
            unsafe { *(s.std_data() as *mut i32) = raw as u32 as i32 };
            s
        }
        2 => cx.logical_value(raw as u32 as i32).sexp(),
        3 => {
            let Ok(s) = cx.alloc_vector_raw(LGLSXP, 1) else {
                return 1;
            };
            // SAFETY: freshly allocated length-1 LGLSXP.
            unsafe { *(s.std_data() as *mut i32) = raw as u32 as i32 };
            s
        }
        _ => return 1,
    };
    // SAFETY: `desc.step` is a live unshared `VECSXP` of this isolate, and
    // `alloc_vector_raw` never triggers GC so the pointer cannot have moved.
    let sx = unsafe { Sexp::from_ptr(desc.step as usize as *mut u8) };
    let cur_len = desc.len;
    if idx1 > cur_len {
        let nil = cx.nil().sexp();
        // SAFETY: `cur_len < idx1 <= sx.truelen()`, `sx` is growable & unshared;
        // `nil` is immortal so writing it requires neither barrier nor refcnt.
        unsafe {
            let d = desc.data as *mut Sexp;
            for k in cur_len..idx1 {
                d.offset(k as isize).write(nil);
            }
            sx.set_std_len(idx1 as isize);
        }
        desc.len = idx1;
    }
    // SAFETY: `idx1 - 1 < sx.std_len()`, `sx` and `val_sexp` are live objects
    // of this isolate; `set_elt` maintains the GC write barrier and refcnts.
    unsafe { sx.set_elt((idx1 - 1) as usize, val_sexp) };
    0
}

/// Read-only fast path for `VECSXP` list element indexing `l[[idx1]]` expecting a plain
/// length-1 scalar of `JType` `expected_ty` (`0=Real`, `1=Int`, `2=Lgl`).
///
/// Writes the raw 64-bit scalar bits to `*out_raw` and returns `0` on success; returns `1`
/// to deopt on OOB, ALTREP, attributes/class, wrong `SEXPTYPE`, or length != 1.
///
/// # Safety
/// `vd` and `out_raw` must point to live, valid storage for the duration of the call.
pub(crate) unsafe extern "C" fn jit_list_get_scalar(
    vd: *const VecDesc,
    idx1: i64,
    expected_ty: u32,
    out_raw: *mut u64,
) -> i32 {
    // SAFETY: caller's contract.
    let desc = unsafe { &*vd };
    if idx1 < 1 || idx1 > desc.len {
        return 1;
    }
    let expected_stype = match expected_ty {
        0 => REALSXP,
        1 => INTSXP,
        2 => LGLSXP,
        _ => return 1,
    };
    // SAFETY: `1 <= idx1 <= desc.len` and `desc.data` is a live standard `VECSXP` payload.
    unsafe {
        let elt = *(desc.data as *const Sexp).add((idx1 - 1) as usize);
        if elt.typ() != expected_stype || !crate::code::plain_scalar(elt) {
            return 1;
        }
        let raw = match expected_stype {
            REALSXP => (*(elt.std_data() as *const f64)).to_bits(),
            INTSXP | LGLSXP => (*(elt.std_data() as *const i32)) as u32 as u64,
            _ => unreachable!(),
        };
        *out_raw = raw;
    }
    0
}

/// Effectful `<<-` super-assignment helper for G8 optimizing-tier closures (`#1277`).
///
/// Attempts a non-collecting `setVar` of a scalar (`jtype`: `0 = Real`, `1 = Int`,
/// `2 = Lgl`) for immortal symbol `sym_raw` starting in enclosing environment
/// `enclos_raw`. Returns `1` iff the store committed cleanly (never replay!), or
/// `0` if the binding is locked/active/missing, frame profiling is active, or GC
/// is due — leaving all state untouched so the caller deopts at `pre_deopt`.
///
/// # Safety
/// `cx_ptr` must be a valid exclusive `*mut robigo_rtcore::Cx` for the duration
/// of this call; `enclos_raw` must be a live `ENVSXP` and `sym_raw` an immortal
/// `SYMSXP` of that isolate.
pub(crate) unsafe extern "C" fn jit_super_assign_scalar(
    cx_ptr: *mut (),
    enclos_raw: u64,
    sym_raw: u64,
    val_raw: u64,
    jtype: u32,
) -> i32 {
    // SAFETY: caller's contract on thin pointer to exclusive `&mut Cx`.
    let cx: &mut Cx = unsafe { *cx_ptr.cast::<&mut Cx>() };
    if cx.safepoint_pending() || cx.has_frame_event_hook() {
        return 0;
    }
    // SAFETY: `enclos_raw` and `sym_raw` are live Sexps passed from `OptTier`.
    let enclos = unsafe { Sexp::from_ptr(enclos_raw as usize as *mut u8) };
    // SAFETY: immortal symbol.
    let sym = unsafe { Sexp::from_ptr(sym_raw as usize as *mut u8) };
    // SAFETY: `sym` is immortal and `enclos` is a live environment; check
    // whether `setVar` can commit without allocating/collecting/erroring.
    let Some(target) = (unsafe { cx.set_var_target_raw(sym, enclos) }) else {
        return 0;
    };
    // `jtype`: 0 = Real, 1 = Int, 2 = shared Lgl (`ScalarLogical`), 3 = fresh Lgl.
    let boxed = match jtype {
        0 => cx.alloc_with(1, |_| f64::from_bits(val_raw)).map(|v| v.finish().as_ref().sexp()),
        1 => cx.alloc_with(1, |_| val_raw as u32 as i32).map(|v| v.finish().as_ref().sexp()),
        2 => Ok(cx.logical_value(val_raw as u32 as i32).sexp()),
        3 => cx.alloc_with(1, |_| robigo_rtcore::Lgl(val_raw as u32 as i32)).map(|v| v.finish().as_ref().sexp()),
        _ => return 0,
    };
    let Ok(val_sexp) = boxed else {
        return 0;
    };
    let committed = cx.scope(|cx, s| {
        // SAFETY: `val_sexp` was just allocated and nothing collected since.
        let root = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(val_sexp, cx) });
        // SAFETY: `target` was validated by `set_var_target_raw` above and
        // `set_var_at` does not allocate or collect.
        unsafe { cx.set_var_at(target, root) }
    });
    i32::from(committed.is_ok())
}

/// Non-allocating read of a free scalar binding (`GetVar` with `slot == 0`)
/// from `enclos_raw` for G8 optimizing-tier closures (`#1277`).
///
/// Writes the raw 64-bit scalar bits into `*out_raw` and returns `1` iff the
/// binding is a plain attribute-free scalar matching `expected_jtype`
/// (`0 = Real`, `1 = Int`, `2 = Lgl`); otherwise returns `0` so the caller
/// deoptimizes cleanly at `pre_deopt`.
///
/// # Safety
/// `cx_ptr` must be a valid `*const Cx` (or `*mut Cx`), `enclos_raw` a live
/// `ENVSXP`, `sym_raw` an immortal `SYMSXP`, and `out_raw` a valid writable
/// `u64` slot.
pub(crate) unsafe extern "C" fn jit_read_free_scalar(
    cx_ptr: *mut (),
    enclos_raw: u64,
    sym_raw: u64,
    expected_jtype: u32,
    out_raw: *mut u64,
) -> i32 {
    // SAFETY: caller's contract on thin pointer to live `&mut Cx`.
    let cx: &Cx = unsafe { *cx_ptr.cast::<&mut Cx>() };
    // SAFETY: live `ENVSXP` and immortal `SYMSXP`.
    let enclos = unsafe { Sexp::from_ptr(enclos_raw as usize as *mut u8) };
    // SAFETY: immortal symbol.
    let sym = unsafe { Sexp::from_ptr(sym_raw as usize as *mut u8) };
    let expected_stype = match expected_jtype {
        0 => REALSXP,
        1 => INTSXP,
        2 => LGLSXP,
        _ => return 0,
    };
    // SAFETY: `sym` is immortal and `enclos` is a live environment.
    let val = match unsafe { cx.var_lookup_raw(sym, enclos) } {
        robigo_rtcore::RawBinding::Value(v) => v,
        _ => return 0,
    };
    // SAFETY: `val` is a live object of this isolate.
    unsafe {
        if val.typ() != expected_stype || !crate::code::plain_scalar(val) {
            return 0;
        }
        let raw = match expected_stype {
            REALSXP => (*(val.std_data() as *const f64)).to_bits(),
            INTSXP | LGLSXP => (*(val.std_data() as *const i32)) as u32 as u64,
            _ => unreachable!(),
        };
        *out_raw = raw;
    }
    1
}
