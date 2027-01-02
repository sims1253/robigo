//! Single-expression guarded vector fusion without temporaries (`#380`).
//!
//! Strictly single-threaded Level 1 fusion: when the bytecode VM reaches an
//! elementwise arithmetic or math op on a plain, attribute-free `REALSXP`
//! vector of length `>= FUSION_MIN_LEN`, this pass scans forward through the
//! current `Profile::Bc` code object to find a maximal single-entry pure
//! elementwise DAG (`>= 2` ops, e.g. `exp(x) * 2 + y`,
//! `(x * 2 + y) / (1 + abs(x - y))`, `sqrt(x) * exp(-y / 1e6) + log1p(x)`)
//! whose leaves are already-evaluated registers, pure scalar constants, or
//! already-forced non-active bindings.
//!
//! The DAG is compiled once with Cranelift into the isolate's generational
//! [`super::Engine`] (participating in `#1332` epoch retirement and `#1209`
//! compile telemetry) as a single pass writing directly into one freshly
//! allocated output `REALSXP` with zero intermediate allocations.
//!
//! # Exactness & warning-handler ordering (`#380`)
//!
//! - Operands are restricted to attribute-free plain `REALSXP` vectors of
//!   identical length `N` or plain numeric/logical scalars (length `1`), so no
//!   recycling warnings, S3 dispatch, or attribute merges can occur.
//! - Every base operator/builtin in the fused span is guarded via
//!   [`super::base_guard_ok`] before execution.
//! - Hardware-inline elementwise ops (`+`, `-`, `*`, `/`, unary `-`, `abs`,
//!   `trunc`, `sqrt`) are fused; `sqrt` checks `< 0.0` before computing and
//!   immediately bails (`1`) so the unfused bytecode runs from `start_pc` in
//!   exact left-to-right operand order — preserving exact warning text, call
//!   attribution, and `withCallingHandlers` / `options(warn=2)` ordering
//!   without replaying any side effect (all leaves are pure reads).
//! - Binary `+`, `-`, `*`, `/` preserve exact x86-64 SSE NaN payload semantics
//!   (using hardware SSE on `x86_64` and [`super::loops::emit_x86_nan`] elsewhere).

#![allow(unsafe_code)]

use super::abi::{JitCtx, OFF_CTX_CX, STATUS_OK, VIS_KEEP};
use super::base_guard_ok;
use super::ensure_engine;
use super::loops::emit_x86_nan;
use crate::code::View;
use crate::ir::{F_CLR_B, F_CLR_C, F_NAMES, F_TICK, MATH_SQRT, Op, Profile, Reg};
use crate::vm::Act;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData, Signature, Value as CValue, types};
use cranelift_frontend::FunctionBuilder;
use cranelift_module::{Linkage, Module};
use robigo_heap::types::{INTSXP, LGLSXP, NILSXP, PROMSXP, REALSXP};
use robigo_heap::{Sexp, flags};
use robigo_rtbuiltins::kernel::arith::{DIVOP, MINUSOP, NA_INTEGER, NA_REAL, PLUSOP, TIMESOP};
use robigo_rtcore::{Cx, RResult, RawBinding, Scalar, Slot, Tag};
use std::collections::HashMap;
use std::rc::Rc;

use super::FUSION_MIN_LEN;
/// Cumulative element volume required at a `(stamp, start_pc)` site before
/// paying Cranelift compile cost (~3M instructions). Single vectors of length
/// `>= FUSION_COMPILE_WORK` (e.g. 1M-element `vecarith`) compile on their first
/// call, while run-once medium vectors (e.g. `spectralnorm` N=267..335) stay on
/// the unfused AVX2 kernels without incurring wasted JIT compile overhead.
const FUSION_COMPILE_WORK: u32 = 262_144;
/// Maximum number of bytecode instructions scanned ahead from `start_pc`.
const MAX_SCAN_INS: usize = 96;
/// Maximum number of distinct vector/scalar inputs in one fused expression.
const MAX_FUSED_INPUTS: usize = 16;

/// 16-byte aligned broadcast buffer for scalar operands so SIMD `F64X2` loads
/// from `ptrs[k]` are guaranteed aligned on all architectures.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct AlignedScalar([f64; 4]);

/// Native kernel ABI:
/// `fn(ctx, out_ptr, input_ptrs, input_strides_bytes, n) -> u32`
/// Returns `0` on success, `1` on domain-error NaN / poll bail (run unfused).
type FusedFn = unsafe extern "C" fn(*mut JitCtx, *mut f64, *const *const f64, *const usize, usize) -> u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputKind {
    /// Plain `REALSXP` vector, materialized `CompactRealseq`, or scalar `f64`
    /// broadcast (`stride == 8` or `0`).
    RealOrScalar,
    /// Unmaterialized `CompactSeq` (`data2 == R_NilValue`), evaluated in-place
    /// as `first + (i as f64) * inc`; `ptrs[k]` points to `[first, inc]`.
    CompactSeq,
    /// Materialized `CompactIntseq` (`data2` is a standard `INTSXP`);
    /// `ptrs[k]` points to `i32` elements (`stride == 4`) converted to `f64`
    /// with `NA_INTEGER -> NA_REAL`.
    DenseInt32,
}

#[derive(Clone, Copy, Debug)]
enum FusionInput {
    /// Already-evaluated VM register `r` live before `start_pc`.
    EntryReg(Reg),
    /// Variable loaded by `Op::GetVar` inside `(start_pc + 1)..=end_pc`.
    Var { sym: Sexp, slot: u16 },
    /// Constant-pool vector (e.g. constant-folded `CompactSeq` from `Op::LdConst`).
    Const(u16),
}

#[derive(Clone, Copy, Debug)]
enum FusedNode {
    /// Input slot `0..inputs.len()`.
    Input(u16),
    /// Constant `f64` literal (with whether the R constant was `REALSXP`).
    Const { val: f64, is_real: bool },
    /// Binary arithmetic (`PLUSOP`, `MINUSOP`, `TIMESOP`, `DIVOP`, `POWOP`).
    Bin { op: u8, lhs: u16, rhs: u16 },
    /// Unary negation `-x`.
    Neg(u16),
    /// `abs(x)` preserving NaN payload.
    Abs(u16),
    /// `trunc(x)` preserving NaN payload.
    Trunc(u16),
    /// `sqrt(x)` with domain-error `< 0.0` bailout.
    Sqrt(u16),
}

struct FusionPlan {
    start_pc: usize,
    end_pc: usize,
    out_reg: Reg,
    root_node: u16,
    inputs: Vec<FusionInput>,
    nodes: Vec<FusedNode>,
    base_guards: Vec<Sexp>,
    cleared_regs: Vec<Reg>,
    tick_count: i32,
}

pub(crate) struct CompiledFusion {
    pub(crate) gen_id: u64,
    code_ptr: FusedFn,
    meta_idx: u32,
    end_pc: usize,
    out_reg: Reg,
    root_node: u16,
    inputs: Box<[FusionInput]>,
    input_kinds: Box<[InputKind]>,
    nodes: Box<[FusedNode]>,
    base_guards: Box<[Sexp]>,
    cleared_regs: Box<[Reg]>,
    tick_count: i32,
    /// True when `all_ops_produce_real` holds regardless of runtime input
    /// types and integer-NA presence (skipping the per-call DAG walk).
    all_ops_produce_real: bool,
    /// True when every compiled input has `InputKind::RealOrScalar`.
    all_plain_real: bool,
    pub(crate) watched: u64,
}

pub(crate) enum FusedEntry {
    Compiled(Rc<CompiledFusion>),
    Rejected,
}

/// Inspect a `Slot` as either a plain attribute-free `REALSXP` vector, an
/// attribute-free `CompactSeq` (unmaterialized or materialized), or a plain
/// numeric/logical scalar convertible to `f64`.
///
/// # Safety
/// Any object inside `slot` is a live object of this isolate.
unsafe fn classify_slot(slot: Slot) -> Option<OperandVal> {
    match slot.tag() {
        Tag::Real => Some(OperandVal::Scalar { val: slot.as_real().unwrap(), is_real: true }),
        Tag::Int | Tag::Logical => {
            let i = slot.as_int().unwrap();
            Some(OperandVal::Scalar { val: if i == NA_INTEGER { NA_REAL } else { i as f64 }, is_real: false })
        }
        Tag::Object => {
            let x = slot.as_object()?;
            // SAFETY: caller's contract.
            unsafe { classify_sexp(x) }
        }
        Tag::Empty => None,
    }
}

#[derive(Clone, Copy)]
enum OperandVal {
    Scalar { val: f64, is_real: bool },
    VecReal(usize),
    CompactSeq { len: usize, first: f64, inc: f64, is_real: bool },
    VecInt32(usize),
}

impl OperandVal {
    #[inline]
    fn vec_len(self) -> Option<usize> {
        match self {
            OperandVal::Scalar { .. } => None,
            OperandVal::VecReal(len) | OperandVal::CompactSeq { len, .. } | OperandVal::VecInt32(len) => Some(len),
        }
    }

    #[inline]
    fn is_real(self) -> bool {
        match self {
            OperandVal::Scalar { is_real, .. } | OperandVal::CompactSeq { is_real, .. } => is_real,
            OperandVal::VecReal(_) => true,
            OperandVal::VecInt32(_) => false,
        }
    }

    #[inline]
    fn input_kind(self) -> InputKind {
        match self {
            OperandVal::Scalar { .. } | OperandVal::VecReal(_) => InputKind::RealOrScalar,
            OperandVal::CompactSeq { .. } => InputKind::CompactSeq,
            OperandVal::VecInt32(_) => InputKind::DenseInt32,
        }
    }

    /// Whether this non-real operand may contain `NA_INTEGER` at runtime.
    /// Used to reject integer/integer `DIVOP` fusion, where `int_divide` must
    /// return unquieted signaling `NA_REAL` while hardware `fdiv` quiets it.
    #[inline]
    fn may_be_int_na(self) -> bool {
        match self {
            OperandVal::Scalar { val, is_real: false } => val.is_nan(),
            OperandVal::VecInt32(_) => true,
            OperandVal::Scalar { is_real: true, .. } | OperandVal::VecReal(_) | OperandVal::CompactSeq { .. } => false,
        }
    }
}

/// Return `true` when every element of an unmaterialized `CompactIntseq`
/// `(len, first, inc)` fits strictly inside `[NA_INTEGER + 1, i32::MAX]` without
/// wrapping in `i32` or hitting `NA_INTEGER`.
#[inline]
fn compact_intseq_no_na(len: usize, first: f64, inc: f64) -> bool {
    if len == 0 {
        return true;
    }
    let min_valid = (NA_INTEGER as i64) + 1;
    let max_valid = i32::MAX as i64;
    if !first.is_finite() || !inc.is_finite() || first.fract() != 0.0 || inc.fract() != 0.0 {
        return false;
    }
    if first < min_valid as f64 || first > max_valid as f64 || inc < i32::MIN as f64 || inc > i32::MAX as f64 {
        return false;
    }
    let n1 = first as i64;
    let step = inc as i64;
    let Ok(steps) = i64::try_from(len - 1) else {
        return false;
    };
    let Some(span) = step.checked_mul(steps) else {
        return false;
    };
    let Some(n2) = n1.checked_add(span) else {
        return false;
    };
    (min_valid..=max_valid).contains(&n1) && (min_valid..=max_valid).contains(&n2)
}

/// Classify a live `Sexp` as a plain attribute-free `REALSXP` vector, an
/// attribute-free `CompactSeq` (`INTSXP` or `REALSXP`, materialized or not),
/// or a plain scalar (`REALSXP`/`INTSXP`/`LGLSXP`, len == 1).
///
/// # Safety
/// `x` is a live object of this isolate.
unsafe fn classify_sexp(x: Sexp) -> Option<OperandVal> {
    // SAFETY: caller's contract.
    unsafe {
        if x.has_flag(flags::EXTDATA) || x.is_object() || x.attrib_raw().typ() != NILSXP {
            return None;
        }
        if x.is_altrep() {
            if !x.is_compact_seq() {
                return None;
            }
            let typ = x.typ();
            if !matches!(typ, INTSXP | REALSXP) {
                return None;
            }
            let is_real = typ == REALSXP;
            if let Some(data2) = robigo_rtcore::altrep::own::expanded(x) {
                if data2.is_altrep() || data2.has_flag(flags::EXTDATA) {
                    return None;
                }
                let len = data2.std_len() as usize;
                if len == 0 {
                    return None;
                }
                return match data2.typ() {
                    REALSXP => {
                        if len == 1 {
                            Some(OperandVal::Scalar { val: *(data2.std_data() as *const f64), is_real: true })
                        } else {
                            Some(OperandVal::VecReal(len))
                        }
                    }
                    INTSXP => {
                        if len == 1 {
                            let i = *(data2.std_data() as *const i32);
                            Some(OperandVal::Scalar {
                                val: if i == NA_INTEGER { NA_REAL } else { i as f64 },
                                is_real: false,
                            })
                        } else {
                            Some(OperandVal::VecInt32(len))
                        }
                    }
                    _ => None,
                };
            }
            let (len, first, inc) = robigo_rtcore::altrep::own::compact_info(x);
            if len == 0 {
                return None;
            }
            if !is_real && !compact_intseq_no_na(len, first, inc) {
                return None;
            }
            if len == 1 {
                let val = if is_real { first + inc * 0.0 } else { first };
                return Some(OperandVal::Scalar { val, is_real });
            }
            return Some(OperandVal::CompactSeq { len, first, inc, is_real });
        }
        match x.typ() {
            REALSXP => {
                let len = x.std_len() as usize;
                if len == 0 {
                    None
                } else if len == 1 {
                    Some(OperandVal::Scalar { val: *(x.std_data() as *const f64), is_real: true })
                } else {
                    Some(OperandVal::VecReal(len))
                }
            }
            INTSXP | LGLSXP if x.std_len() == 1 => {
                let i = *(x.std_data() as *const i32);
                Some(OperandVal::Scalar { val: if i == NA_INTEGER { NA_REAL } else { i as f64 }, is_real: false })
            }
            _ => None,
        }
    }
}

/// Verify that every arithmetic/math op in `nodes` and the final `root_node`
/// evaluates to `REALSXP` under R's type rules (so no `INTSXP`-producing op or
/// 32-bit integer overflow can be miscompiled as `f64`), and that no integer
/// `DIVOP` (`int / int`, which calls `int_divide`) can receive `NA_INTEGER`
/// (which must yield unquieted signaling `NA_REAL`, whereas hardware `fdiv`
/// quiets it).
///
/// Monotone in `(input_is_real[k], !input_may_be_int_na[k])`: passing
/// `([false; n], [true; n])` checks the worst case across all runtime types,
/// and passing `([true; n], [false; n])` is guaranteed to hold whenever any
/// valid compilation succeeded.
fn all_ops_produce_real(
    nodes: &[FusedNode],
    root_node: u16,
    input_is_real: &[bool],
    input_may_be_int_na: &[bool],
) -> bool {
    let mut is_real = [false; 256];
    let mut may_be_int_na = [false; 256];
    if nodes.len() > is_real.len() || (root_node as usize) >= nodes.len() {
        return false;
    }
    for (ni, &node) in nodes.iter().enumerate() {
        let (r, na) = match node {
            FusedNode::Input(ii) => (input_is_real[ii as usize], input_may_be_int_na[ii as usize]),
            FusedNode::Const { val, is_real } => (is_real, !is_real && val.is_nan()),
            FusedNode::Bin { op, lhs, rhs } => {
                if op == DIVOP {
                    if !is_real[lhs as usize]
                        && !is_real[rhs as usize]
                        && (may_be_int_na[lhs as usize] || may_be_int_na[rhs as usize])
                    {
                        return false;
                    }
                    (true, false)
                } else if is_real[lhs as usize] || is_real[rhs as usize] {
                    (true, false)
                } else {
                    return false;
                }
            }
            FusedNode::Neg(arg) | FusedNode::Abs(arg) => {
                if !is_real[arg as usize] {
                    return false;
                }
                (true, false)
            }
            FusedNode::Trunc(_) | FusedNode::Sqrt(_) => (true, false),
        };
        is_real[ni] = r;
        may_be_int_na[ni] = na;
    }
    is_real[root_node as usize]
}

/// Fast pre-filter: check whether `start_pc` currently has a large plain
/// attribute-free `REALSXP` or `CompactSeq` operand (`len >= FUSION_MIN_LEN`)
/// before touching `Engine` or analyzing the bytecode.
fn quick_vec_len(cx: &Cx, act: &Act, v: &View, start_pc: usize) -> Option<usize> {
    // SAFETY: `start_pc < v.nins`.
    let ins = unsafe { v.at(start_pc) };
    match ins.op {
        Op::Arith => {
            let op = ins.g as u8;
            if !matches!(op, PLUSOP | MINUSOP | TIMESOP | DIVOP) {
                return None;
            }
            // SAFETY: activation registers are live and rooted.
            let a = unsafe { classify_slot(act.get(ins.b)) }?;
            // SAFETY: activation registers are live and rooted.
            let b = unsafe { classify_slot(act.get(ins.c)) }?;
            if op != DIVOP && !a.is_real() && !b.is_real() {
                return None;
            }
            match (a.vec_len(), b.vec_len()) {
                (Some(la), Some(lb)) if la == lb && la >= FUSION_MIN_LEN => Some(la),
                (Some(len), None) | (None, Some(len)) if len >= FUSION_MIN_LEN => Some(len),
                _ => None,
            }
        }
        Op::Arith1 => {
            let op = ins.g as u8;
            if !matches!(op, PLUSOP | MINUSOP) {
                return None;
            }
            // SAFETY: activation register is live and rooted.
            let a = unsafe { classify_slot(act.get(ins.b)) }?;
            if op == MINUSOP && !a.is_real() {
                return None;
            }
            a.vec_len().filter(|&len| len >= FUSION_MIN_LEN)
        }
        Op::Math1 => {
            if ins.c != 1 || ins.g != MATH_SQRT {
                return None;
            }
            // SAFETY: activation register is live and rooted.
            unsafe { classify_slot(act.get(ins.b)) }?.vec_len().filter(|&len| len >= FUSION_MIN_LEN)
        }
        Op::CallBuiltin => {
            if ins.c != 1 || ins.fl & F_NAMES != 0 {
                return None;
            }
            // SAFETY: primitive constant of the code object.
            let fun = unsafe { v.k(ins.f) };
            // SAFETY: `fun` is a live primitive.
            let name = unsafe { crate::prims::def(cx, fun) }.name;
            if name != "abs" && name != "trunc" {
                return None;
            }
            // SAFETY: activation register is live and rooted.
            let a = unsafe { classify_slot(act.get(ins.b)) }?;
            if name == "abs" && !a.is_real() {
                return None;
            }
            a.vec_len().filter(|&len| len >= FUSION_MIN_LEN)
        }
        _ => None,
    }
}

/// Entry point called from `vm::run` (`slow_builtin`, `math1`) on non-scalar
/// vector arithmetic/math ops.
///
/// Reconstructs [`View`] from `act.obj(R_CODE)` out-of-line so `vm::run` does
/// not need to keep `View`'s cold fields (`stamp`, `nins`, `nregs`) live
/// across its hot dispatch loop.
#[cold]
#[inline(never)]
pub(crate) fn try_fuse_vec(cx: &mut Cx, act: &mut Act, start_pc: usize) -> RResult<Option<usize>> {
    // SAFETY: `act.obj(R_CODE)` is the live rooted code object of this activation.
    let v_owned = unsafe { View::of(act.obj(crate::ir::R_CODE)) };
    let v = &v_owned;
    if v.profile != Profile::Bc || start_pc >= v.nins {
        return Ok(None);
    }
    let st = crate::prims::state(cx);
    let cfg = st.native_jit_cfg.get();
    if !cfg.on || !cfg.loops || cx.any_fun_trace() || act.root(crate::ir::R_ENV).bind(cx).rdebug() {
        return Ok(None);
    }
    if cx.has_pending_interrupt() {
        return Ok(None);
    }
    let Some(vec_len) = quick_vec_len(cx, act, v, start_pc) else {
        return Ok(None);
    };

    let rho = act.rho();
    let nil = cx.nil().sexp();
    // SAFETY: `rho` is the rooted activation environment.
    let is_slot_frame = unsafe { rho.has_flag(flags::SLOTS) };
    if is_slot_frame {
        if v.shape == nil {
            return Ok(None);
        }
        // SAFETY: `rho` is a slot frame; verify its shape matches `v.shape`.
        if unsafe { *(rho.as_ptr().add(robigo_heap::layout::slots::OFF_SHAPE) as *const Sexp) } != v.shape {
            return Ok(None);
        }
    } else {
        // SAFETY: `rho` is a live environment; reject user-database / S4 object envs.
        if unsafe { rho.is_object() } || v.shape != nil {
            return Ok(None);
        }
    }

    let stamp = v.stamp;
    let hot_key = stamp ^ ((start_pc as u64) << 17) ^ 0xF05E_5000_0000_0000;
    if st.native_hot.is_rejected(hot_key) {
        return Ok(None);
    }

    // Fast path: already compiled for `(stamp, start_pc)` and guards valid.
    let cur_watched = cx.watched_changes();
    let compiled_cf = match cx.ext::<super::Engine>() {
        Some(eng) => {
            let inner = eng.inner.borrow();
            match inner.fused_vecs.get(&(stamp, start_pc)) {
                Some(FusedEntry::Rejected) => {
                    st.native_hot.reject(hot_key);
                    return Ok(None);
                }
                Some(FusedEntry::Compiled(cf)) if cf.watched == cur_watched => Some(Rc::clone(cf)),
                _ => None,
            }
        }
        None => None,
    };

    let cf = if let Some(cf) = compiled_cf {
        cf
    } else {
        if !cfg.eager {
            let delta = (vec_len as u64).min(FUSION_COMPILE_WORK as u64) as u32;
            let work = st.native_hot.bump_by(hot_key, delta);
            if work == super::engine::REJECTED || work < FUSION_COMPILE_WORK {
                return Ok(None);
            }
        }
        let t_analyze = super::jit_now();
        let Some(plan) = analyze_fusion(cx, v, start_pc, is_slot_frame) else {
            st.native_hot.reject(hot_key);
            if let Some(eng) = cx.ext::<super::Engine>() {
                let mut inner = eng.inner.borrow_mut();
                inner.stats.analyze_ns += t_analyze.elapsed().as_nanos() as u64;
                inner.fused_vecs.insert((stamp, start_pc), FusedEntry::Rejected);
            }
            return Ok(None);
        };
        let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
        // Validate guards and every input BEFORE paying Cranelift compile cost
        // (avoids compiling kernels for attributed/matrix or length-mismatched
        // expressions that would immediately bail on every invocation).
        let mut pre_scalars = [AlignedScalar([0.0f64; 4]); MAX_FUSED_INPUTS];
        let mut pre_kinds = [InputKind::RealOrScalar; MAX_FUSED_INPUTS];
        let mut pre_is_vec = [false; MAX_FUSED_INPUTS];
        if !validate_fusion_operands(
            cx,
            act,
            v,
            &plan.base_guards,
            &plan.inputs,
            &plan.nodes,
            plan.root_node,
            false,
            None,
            vec_len,
            is_slot_frame,
            &mut pre_scalars,
            Some(&mut pre_kinds),
            &mut pre_is_vec,
        ) {
            st.native_hot.reject(hot_key);
            if let Some(eng) = cx.ext::<super::Engine>() {
                let mut inner = eng.inner.borrow_mut();
                inner.stats.analyze_ns += analyze_ns;
                inner.fused_vecs.insert((stamp, start_pc), FusedEntry::Rejected);
            }
            return Ok(None);
        }
        let input_kinds: Vec<InputKind> = pre_kinds[..plan.inputs.len()].to_vec();
        ensure_engine(cx);
        let compiled = {
            let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
            let mut inner = eng.inner.borrow_mut();
            inner.stats.analyze_ns += analyze_ns;
            match inner.prepare_for_compile(cx) {
                super::engine::PrepareOutcome::Proceed => {}
                super::engine::PrepareOutcome::Deferred => return Ok(None),
            }
            match compile_fusion(&mut inner, cx, v, &plan, &input_kinds, cfg) {
                Some(cf) => {
                    inner.stats.fused_compiled += 1;
                    if cfg.trace {
                        eprintln!(
                            "robigo-jit: compiled fused vec stamp={stamp} {}..={} inputs={} nodes={}",
                            plan.start_pc,
                            plan.end_pc,
                            plan.inputs.len(),
                            plan.nodes.len()
                        );
                    }
                    let cf = Rc::new(cf);
                    inner.fused_vecs.insert((stamp, start_pc), FusedEntry::Compiled(Rc::clone(&cf)));
                    Some(cf)
                }
                None => {
                    inner.fused_vecs.insert((stamp, start_pc), FusedEntry::Rejected);
                    None
                }
            }
        };
        match compiled {
            Some(cf) => cf,
            None => {
                crate::prims::state(cx).native_hot.reject(hot_key);
                return Ok(None);
            }
        }
    };

    run_compiled_fusion(cx, act, v, stamp, start_pc, vec_len, is_slot_frame, cf)
}

/// Count branch/jump targets in `v` that fall within `(start_pc + 1)..scan_end`.
fn collect_jump_targets(v: &View, start_pc: usize, scan_end: usize) -> HashMap<usize, usize> {
    let mut targets = HashMap::new();
    for k in 0..v.nins {
        // SAFETY: `k < v.nins`.
        let ins = unsafe { v.at(k) };
        match ins.op {
            Op::Jmp
            | Op::BackJmp
            | Op::BrFalse
            | Op::ForStep
            | Op::AndOr1
            | Op::BaseGuard
            | Op::StartSubset
            | Op::Guard
            | Op::Loop => {
                let tgt = ins.target();
                if tgt > start_pc && tgt < scan_end {
                    *targets.entry(tgt).or_insert(0) += 1;
                }
            }
            Op::Switch => {
                // Conservatively treat any code object with `Op::Switch` as having
                // jump targets across the scan range (disables fusion cleanly).
                for t in (start_pc + 1)..scan_end {
                    *targets.entry(t).or_insert(0) += 2;
                }
                break;
            }
            _ => {}
        }
    }
    targets
}

/// Scan forward from `start_pc` to build a single-entry pure elementwise DAG
/// of `>= 2` ops whose intermediate registers are all dead at `end_pc`.
fn analyze_fusion(cx: &Cx, v: &View, start_pc: usize, is_slot_frame: bool) -> Option<FusionPlan> {
    if v.nregs > 128 {
        return None;
    }
    let scan_end = (start_pc + MAX_SCAN_INS).min(v.nins);
    let mut jump_targets = collect_jump_targets(v, start_pc, scan_end);

    let mut inputs: Vec<FusionInput> = Vec::new();
    let mut nodes: Vec<FusedNode> = Vec::new();
    let mut base_guards: Vec<Sexp> = Vec::new();
    let mut reg_node: Vec<Option<u16>> = vec![None; v.nregs];
    let mut reg_dirty: Vec<bool> = vec![false; v.nregs];
    let mut reg_cleared: Vec<bool> = vec![false; v.nregs];

    // Look back up to 2 pure operand-loading instructions immediately preceding
    // `start_pc` (when `start_pc` is not a jump target) so entry constants become
    // `FusedNode::Const` and entry `GetVar` registers deduplicate with later
    // `GetVar`s of the same variable inside `start_pc..=end_pc`.
    let mut pre_const: Vec<Option<(f64, bool)>> = vec![None; v.nregs];
    let mut pre_var: Vec<Option<(Sexp, u16)>> = vec![None; v.nregs];
    let pre_targets = collect_jump_targets(v, start_pc.saturating_sub(3), start_pc + 1);
    let mut pre_pc = start_pc;
    for _ in 0..2 {
        if pre_pc == 0 || pre_targets.contains_key(&pre_pc) {
            break;
        }
        pre_pc -= 1;
        // SAFETY: `pre_pc < start_pc < v.nins`.
        let pins = unsafe { v.at(pre_pc) };
        let dst = pins.a as usize;
        if dst >= v.nregs {
            break;
        }
        match pins.op {
            Op::LdScalar | Op::LdConst => {
                if pre_const[dst].is_none() && pre_var[dst].is_none() {
                    // SAFETY: constant pool entry.
                    let k = unsafe { v.k(pins.e) };
                    // SAFETY: `k` is a live constant.
                    let is_plain = unsafe {
                        matches!(k.typ(), REALSXP | INTSXP | LGLSXP)
                            && !k.is_altrep()
                            && !k.has_flag(robigo_heap::flags::EXTDATA)
                            && k.std_len() == 1
                            && k.attrib_raw().typ() == NILSXP
                    };
                    if is_plain {
                        // SAFETY: verified inline length-1 Real/Int/Lgl above.
                        let (d, is_real) = unsafe {
                            let p = k.inline_data();
                            match k.typ() {
                                REALSXP => (*(p as *const f64), true),
                                INTSXP | LGLSXP => {
                                    let iv = *(p as *const i32);
                                    (if iv == NA_INTEGER { NA_REAL } else { iv as f64 }, false)
                                }
                                _ => unreachable!(),
                            }
                        };
                        pre_const[dst] = Some((d, is_real));
                    }
                }
            }
            Op::GetVar => {
                if pre_const[dst].is_none() && pre_var[dst].is_none() {
                    // SAFETY: immortal symbol constant.
                    let sym = unsafe { v.k(pins.e) };
                    // SAFETY: `sym` is an immortal symbol.
                    if unsafe { sym.gp() } & robigo_rtcore::DDVAL == 0 {
                        let slot = if is_slot_frame { pins.f } else { 0 };
                        pre_var[dst] = Some((sym, slot));
                    }
                }
            }
            _ => break,
        }
    }

    let add_entry_input = |r: Reg, inputs: &mut Vec<FusionInput>, nodes: &mut Vec<FusedNode>| -> Option<u16> {
        for (idx, inp) in inputs.iter().enumerate() {
            if matches!(inp, FusionInput::EntryReg(er) if *er == r) {
                for (ni, nd) in nodes.iter().enumerate() {
                    if matches!(nd, FusedNode::Input(ii) if *ii == idx as u16) {
                        return Some(ni as u16);
                    }
                }
            }
        }
        if inputs.len() >= MAX_FUSED_INPUTS {
            return None;
        }
        let ii = inputs.len() as u16;
        inputs.push(FusionInput::EntryReg(r));
        let ni = nodes.len() as u16;
        nodes.push(FusedNode::Input(ii));
        Some(ni)
    };

    let add_var_input =
        |sym: Sexp, slot: u16, inputs: &mut Vec<FusionInput>, nodes: &mut Vec<FusedNode>| -> Option<u16> {
            for (idx, inp) in inputs.iter().enumerate() {
                if matches!(inp, FusionInput::Var { sym: s, slot: sl } if *s == sym && *sl == slot) {
                    for (ni, nd) in nodes.iter().enumerate() {
                        if matches!(nd, FusedNode::Input(ii) if *ii == idx as u16) {
                            return Some(ni as u16);
                        }
                    }
                }
            }
            if inputs.len() >= MAX_FUSED_INPUTS {
                return None;
            }
            let ii = inputs.len() as u16;
            inputs.push(FusionInput::Var { sym, slot });
            let ni = nodes.len() as u16;
            nodes.push(FusedNode::Input(ii));
            Some(ni)
        };

    let add_const_input = |kidx: u16, inputs: &mut Vec<FusionInput>, nodes: &mut Vec<FusedNode>| -> Option<u16> {
        for (idx, inp) in inputs.iter().enumerate() {
            if matches!(inp, FusionInput::Const(ci) if *ci == kidx) {
                for (ni, nd) in nodes.iter().enumerate() {
                    if matches!(nd, FusedNode::Input(ii) if *ii == idx as u16) {
                        return Some(ni as u16);
                    }
                }
            }
        }
        if inputs.len() >= MAX_FUSED_INPUTS {
            return None;
        }
        let ii = inputs.len() as u16;
        inputs.push(FusionInput::Const(kidx));
        let ni = nodes.len() as u16;
        nodes.push(FusedNode::Input(ii));
        Some(ni)
    };

    let read_operand = |r: Reg,
                        reg_node: &[Option<u16>],
                        reg_dirty: &[bool],
                        inputs: &mut Vec<FusionInput>,
                        nodes: &mut Vec<FusedNode>|
     -> Option<u16> {
        if let Some(n) = reg_node[r as usize] {
            Some(n)
        } else if !reg_dirty[r as usize] {
            if let Some((val, is_real)) = pre_const[r as usize] {
                let ni = nodes.len() as u16;
                nodes.push(FusedNode::Const { val, is_real });
                return Some(ni);
            }
            if let Some((sym, slot)) = pre_var[r as usize] {
                return add_var_input(sym, slot, inputs, nodes);
            }
            // Register was evaluated BEFORE `start_pc` and never modified inside the span.
            add_entry_input(r, inputs, nodes)
        } else {
            None
        }
    };

    let mut op_count = 0usize;
    let mut tick_count = 0i32;
    let mut best: Option<FusionPlan> = None;
    let mut guard_fallbacks: Vec<usize> = Vec::new();
    let mut pc = start_pc;

    while pc < scan_end {
        if pc > start_pc && jump_targets.contains_key(&pc) {
            break;
        }
        // SAFETY: `pc < scan_end <= v.nins`.
        let ins = unsafe { v.at(pc) };
        if ins.fl & F_TICK != 0 {
            tick_count += 1;
        }
        let mut did_op = false;

        match ins.op {
            Op::BaseGuard => {
                // SAFETY: call constant whose CAR is an immortal symbol.
                let call = unsafe { v.k(ins.e) };
                // SAFETY: `call` is a live `LANGSXP` constant.
                let sym = unsafe { call.car() };
                if !base_guards.contains(&sym) {
                    base_guards.push(sym);
                }
                guard_fallbacks.push(ins.target());
            }
            Op::Jmp => {
                // Skip the unreachable `BaseGuard` slow-path block (`Op::EvalConst`)
                // when `Jmp` sits right before the guard's fallback target.
                let tgt = ins.target();
                if guard_fallbacks.last() == Some(&(pc + 1)) && tgt > pc + 1 && tgt <= scan_end {
                    guard_fallbacks.pop();
                    if let Some(cnt) = jump_targets.get_mut(&tgt) {
                        *cnt -= 1;
                        if *cnt == 0 {
                            jump_targets.remove(&tgt);
                        }
                    }
                    pc = tgt;
                    continue;
                }
                break;
            }
            Op::GetVar => {
                // SAFETY: immortal symbol constant.
                let sym = unsafe { v.k(ins.e) };
                // SAFETY: `sym` is an immortal symbol.
                if unsafe { sym.gp() } & robigo_rtcore::DDVAL != 0 {
                    break;
                }
                let slot = if is_slot_frame { ins.f } else { 0 };
                let Some(ni) = add_var_input(sym, slot, &mut inputs, &mut nodes) else {
                    break;
                };
                reg_node[ins.a as usize] = Some(ni);
                reg_dirty[ins.a as usize] = true;
                reg_cleared[ins.a as usize] = false;
            }
            Op::LdScalar | Op::LdConst => {
                // SAFETY: constant pool entry.
                let k = unsafe { v.k(ins.e) };
                // SAFETY: `k` is a live constant.
                let is_plain_scalar = unsafe {
                    matches!(k.typ(), REALSXP | INTSXP | LGLSXP)
                        && !k.is_altrep()
                        && !k.has_flag(robigo_heap::flags::EXTDATA)
                        && k.std_len() == 1
                        && k.attrib_raw().typ() == NILSXP
                };
                // SAFETY: `k` is a live constant pool entry.
                let is_compact_seq = unsafe {
                    k.is_compact_seq()
                        && !k.has_flag(robigo_heap::flags::EXTDATA)
                        && !k.is_object()
                        && k.attrib_raw().typ() == NILSXP
                };
                if is_plain_scalar {
                    // SAFETY: verified inline length-1 Real/Int/Lgl above.
                    let (val, is_real) = unsafe {
                        let p = k.inline_data();
                        match k.typ() {
                            REALSXP => (*(p as *const f64), true),
                            INTSXP | LGLSXP => {
                                let iv = *(p as *const i32);
                                (if iv == NA_INTEGER { NA_REAL } else { iv as f64 }, false)
                            }
                            _ => break,
                        }
                    };
                    let ni = nodes.len() as u16;
                    nodes.push(FusedNode::Const { val, is_real });
                    reg_node[ins.a as usize] = Some(ni);
                    reg_dirty[ins.a as usize] = true;
                    reg_cleared[ins.a as usize] = false;
                } else if is_compact_seq {
                    let Some(ni) = add_const_input(ins.e, &mut inputs, &mut nodes) else {
                        break;
                    };
                    reg_node[ins.a as usize] = Some(ni);
                    reg_dirty[ins.a as usize] = true;
                    reg_cleared[ins.a as usize] = false;
                } else {
                    break;
                }
            }
            Op::Arith => {
                let op = ins.g as u8;
                if !matches!(op, PLUSOP | MINUSOP | TIMESOP | DIVOP) {
                    break;
                }
                let Some(lhs) = read_operand(ins.b, &reg_node, &reg_dirty, &mut inputs, &mut nodes) else {
                    break;
                };
                let Some(rhs) = read_operand(ins.c, &reg_node, &reg_dirty, &mut inputs, &mut nodes) else {
                    break;
                };
                let ni = nodes.len() as u16;
                nodes.push(FusedNode::Bin { op, lhs, rhs });
                if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                    reg_node[ins.b as usize] = None;
                    reg_dirty[ins.b as usize] = true;
                    reg_cleared[ins.b as usize] = true;
                }
                if ins.fl & F_CLR_C != 0 && ins.c != ins.a {
                    reg_node[ins.c as usize] = None;
                    reg_dirty[ins.c as usize] = true;
                    reg_cleared[ins.c as usize] = true;
                }
                reg_node[ins.a as usize] = Some(ni);
                reg_dirty[ins.a as usize] = true;
                reg_cleared[ins.a as usize] = false;
                op_count += 1;
                did_op = true;
            }
            Op::Arith1 => {
                let op = ins.g as u8;
                if !matches!(op, PLUSOP | MINUSOP) {
                    break;
                }
                let Some(arg) = read_operand(ins.b, &reg_node, &reg_dirty, &mut inputs, &mut nodes) else {
                    break;
                };
                let ni = if op == PLUSOP {
                    arg
                } else {
                    let id = nodes.len() as u16;
                    nodes.push(FusedNode::Neg(arg));
                    id
                };
                if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                    reg_node[ins.b as usize] = None;
                    reg_dirty[ins.b as usize] = true;
                    reg_cleared[ins.b as usize] = true;
                }
                reg_node[ins.a as usize] = Some(ni);
                reg_dirty[ins.a as usize] = true;
                reg_cleared[ins.a as usize] = false;
                op_count += 1;
                did_op = true;
            }
            Op::Math1 => {
                if ins.c != 1 || ins.g != MATH_SQRT {
                    break;
                }
                let Some(arg) = read_operand(ins.b, &reg_node, &reg_dirty, &mut inputs, &mut nodes) else {
                    break;
                };
                let ni = nodes.len() as u16;
                nodes.push(FusedNode::Sqrt(arg));
                if ins.b != ins.a {
                    reg_node[ins.b as usize] = None;
                    reg_dirty[ins.b as usize] = true;
                    reg_cleared[ins.b as usize] = true;
                }
                reg_node[ins.a as usize] = Some(ni);
                reg_dirty[ins.a as usize] = true;
                reg_cleared[ins.a as usize] = false;
                op_count += 1;
                did_op = true;
            }
            Op::CallBuiltin => {
                if ins.c != 1 || ins.fl & F_NAMES != 0 {
                    break;
                }
                // SAFETY: primitive constant.
                let fun = unsafe { v.k(ins.f) };
                // SAFETY: `fun` is a live primitive.
                let name = unsafe { crate::prims::def(cx, fun) }.name;
                let node = match name {
                    "abs" => {
                        let Some(arg) = read_operand(ins.b, &reg_node, &reg_dirty, &mut inputs, &mut nodes) else {
                            break;
                        };
                        FusedNode::Abs(arg)
                    }
                    "trunc" => {
                        let Some(arg) = read_operand(ins.b, &reg_node, &reg_dirty, &mut inputs, &mut nodes) else {
                            break;
                        };
                        FusedNode::Trunc(arg)
                    }
                    _ => break,
                };
                let ni = nodes.len() as u16;
                nodes.push(node);
                if ins.b != ins.a {
                    reg_node[ins.b as usize] = None;
                    reg_dirty[ins.b as usize] = true;
                    reg_cleared[ins.b as usize] = true;
                }
                reg_node[ins.a as usize] = Some(ni);
                reg_dirty[ins.a as usize] = true;
                reg_cleared[ins.a as usize] = false;
                op_count += 1;
                did_op = true;
            }
            Op::Move => {
                let Some(arg) = read_operand(ins.b, &reg_node, &reg_dirty, &mut inputs, &mut nodes) else {
                    break;
                };
                reg_node[ins.a as usize] = Some(arg);
                reg_dirty[ins.a as usize] = true;
                reg_cleared[ins.a as usize] = false;
            }
            Op::Clear => {
                reg_node[ins.a as usize] = None;
                reg_dirty[ins.a as usize] = true;
                reg_cleared[ins.a as usize] = true;
            }
            Op::ClearRange => {
                for r in ins.a..ins.b {
                    reg_node[r as usize] = None;
                    reg_dirty[r as usize] = true;
                    reg_cleared[r as usize] = true;
                }
            }
            Op::Nop => {}
            Op::SpecialFn if ins.a == crate::ir::NO_REG => {}
            _ => break,
        }

        if did_op && op_count >= 2 && guard_fallbacks.is_empty() {
            // Snapshot whenever there is exactly one live modified register (`out_reg`)
            // and all other modified registers are dead/cleared.
            let mut live_out: Option<(Reg, u16)> = None;
            let mut single_live = true;
            for r in 0..v.nregs {
                if reg_dirty[r]
                    && let Some(nid) = reg_node[r]
                {
                    if live_out.is_some() {
                        single_live = false;
                        break;
                    }
                    live_out = Some((r as Reg, nid));
                }
            }
            if single_live && let Some((out_reg, root_node)) = live_out {
                let cleared_regs: Vec<Reg> =
                    (0..v.nregs).filter(|&r| reg_cleared[r] && r as Reg != out_reg).map(|r| r as Reg).collect();
                best = Some(FusionPlan {
                    start_pc,
                    end_pc: pc,
                    out_reg,
                    root_node,
                    inputs: inputs.clone(),
                    nodes: nodes.clone(),
                    base_guards: base_guards.clone(),
                    cleared_regs,
                    tick_count,
                });
            }
        }
        pc += 1;
    }

    best
}

/// Compile a [`FusionPlan`] into a single-pass Cranelift native kernel.
fn compile_fusion(
    inner: &mut super::EngineInner,
    cx: &Cx,
    v: &View,
    plan: &FusionPlan,
    input_kinds: &[InputKind],
    cfg: super::Config,
) -> Option<CompiledFusion> {
    let gen_id = inner.active_gen_id();
    let t_clif = super::jit_now();

    let ptr_ty = inner.module_mut().target_config().pointer_type();
    let mut sig = Signature::new(inner.module_mut().target_config().default_call_conv);
    // (ctx, out_ptr, ptrs_arr, strides_arr, n) -> u32
    sig.params.push(AbiParam::new(ptr_ty));
    sig.params.push(AbiParam::new(ptr_ty));
    sig.params.push(AbiParam::new(ptr_ty));
    sig.params.push(AbiParam::new(ptr_ty));
    sig.params.push(AbiParam::new(ptr_ty));
    sig.returns.push(AbiParam::new(types::I32));

    let fn_id = inner.next_fn;
    inner.next_fn += 1;
    let name = format!("robigo_fused_vec_{fn_id}");
    let func_id = inner.module_mut().declare_function(&name, Linkage::Local, &sig).ok()?;

    inner.cl_ctx.clear();
    inner.cl_ctx.func.signature = sig;

    let poll_id = inner.helpers().interrupt_check;
    let poll_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(poll_id, &mut inner.cl_ctx.func);
    let has_dense_i32 = input_kinds.contains(&InputKind::DenseInt32);
    let has_compact = input_kinds.contains(&InputKind::CompactSeq);
    let use_simd =
        cfg!(target_arch = "x86_64") && !has_dense_i32 && !plan.nodes.iter().any(|n| matches!(n, FusedNode::Trunc(_)));

    {
        let mut fb = FunctionBuilder::new(&mut inner.cl_ctx.func, &mut inner.builder_ctx);

        let entry_blk = fb.create_block();
        let tail_hdr = fb.create_block();
        let tail_body = fb.create_block();
        let exit_ok = fb.create_block();
        let exit_bail = fb.create_block();

        fb.append_block_params_for_function_params(entry_blk);
        fb.switch_to_block(entry_blk);
        fb.set_srcloc(cranelift_codegen::ir::SourceLoc::new(plan.start_pc as u32));

        let ctx_ptr = fb.block_params(entry_blk)[0];
        let out_base = fb.block_params(entry_blk)[1];
        let ptrs_arr = fb.block_params(entry_blk)[2];
        let strides_arr = fb.block_params(entry_blk)[3];
        let n_len = fb.block_params(entry_blk)[4];

        let n_inputs = plan.inputs.len();
        let mut in_bases: Vec<CValue> = Vec::with_capacity(n_inputs);
        let mut in_strides: Vec<CValue> = Vec::with_capacity(n_inputs);
        let mut compact_scalar: Vec<Option<(CValue, CValue)>> = vec![None; n_inputs];
        let ptr_size = ptr_ty.bytes() as i32;
        for k in 0..n_inputs {
            let off = (k as i32) * ptr_size;
            let base = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ptrs_arr, off);
            let stride = fb.ins().load(ptr_ty, MemFlagsData::trusted(), strides_arr, off);
            in_bases.push(base);
            in_strides.push(stride);
            if input_kinds[k] == InputKind::CompactSeq {
                let first = fb.ins().load(types::F64, MemFlagsData::trusted(), base, 0);
                let inc = fb.ins().load(types::F64, MemFlagsData::trusted(), base, 8);
                compact_scalar[k] = Some((first, inc));
            }
        }

        // Tail scalar loop params: `(i, out_cur, in_cur[0..n_inputs])`.
        fb.append_block_param(tail_hdr, ptr_ty);
        fb.append_block_param(tail_hdr, ptr_ty);
        for _ in 0..n_inputs {
            fb.append_block_param(tail_hdr, ptr_ty);
        }

        let zero_p = fb.ins().iconst(ptr_ty, 0);
        let zero_f64 = fb.ins().f64const(0.0);

        if use_simd && n_inputs > 0 {
            // Fast path when all inputs are vectors (`strides[k] == 8`):
            // strip-mined outer loop (65536 elements/chunk, interrupt check
            // once per chunk) + 4x-unrolled 128-bit SSE2 F64X2 inner loop
            // (8 doubles/iter) using a single `byte_off` induction variable
            // (`[base + byte_off + 0/16/32/48]`, zero per-input ptr bumps).
            // General path (any runtime scalar broadcast input): 2x-unrolled
            // F64X2 loop with per-input strides (`0` or `32`).
            let zero_v = fb.ins().splat(types::F64X2, zero_f64);
            let mut const_vecs: Vec<Option<CValue>> = vec![None; plan.nodes.len()];
            for (ni, &node) in plan.nodes.iter().enumerate() {
                if let FusedNode::Const { val, .. } = node {
                    let s = fb.ins().f64const(val);
                    const_vecs[ni] = Some(fb.ins().splat(types::F64X2, s));
                }
            }
            let mut compact_vecs: Vec<Option<(CValue, CValue)>> = vec![None; n_inputs];
            let compact_idx_consts = if has_compact {
                for k in 0..n_inputs {
                    if let Some((first, inc)) = compact_scalar[k] {
                        compact_vecs[k] =
                            Some((fb.ins().splat(types::F64X2, first), fb.ins().splat(types::F64X2, inc)));
                    }
                }
                let one_f = fb.ins().f64const(1.0);
                let two_f = fb.ins().f64const(2.0);
                let four_f = fb.ins().f64const(4.0);
                let six_f = fb.ins().f64const(6.0);
                let eight_f = fb.ins().f64const(8.0);
                Some((
                    fb.ins().insertlane(zero_v, one_f, 1),
                    fb.ins().splat(types::F64X2, two_f),
                    fb.ins().splat(types::F64X2, four_f),
                    fb.ins().splat(types::F64X2, six_f),
                    fb.ins().splat(types::F64X2, eight_f),
                ))
            } else {
                None
            };

            let mut all_vec_mask = in_strides[0];
            for &st in &in_strides[1..] {
                all_vec_mask = fb.ins().band(all_vec_mask, st);
            }
            let is_all_vec = fb.ins().icmp_imm_u(IntCC::NotEqual, all_vec_mask, 0);

            let av_entry = fb.create_block();
            let gen_entry = fb.create_block();
            fb.ins().brif(is_all_vec, av_entry, &[], gen_entry, &[]);

            // --- All-vector 4x-unrolled strip-mined F64X2 path ---
            fb.switch_to_block(av_entry);
            let av_outer_hdr = fb.create_block();
            let av_poll_blk = fb.create_block();
            let av_inner_setup = fb.create_block();
            let av_inner_hdr = fb.create_block();
            let av_inner_body = fb.create_block();
            let av_to_tail = fb.create_block();

            let av_end_elems = fb.ins().band_imm_u(n_len, !7i64);
            let av_end_bytes = fb.ins().ishl_imm_u(av_end_elems, 3);
            let chunk_bytes = fb.ins().iconst(ptr_ty, 65536 * 8);

            fb.append_block_param(av_outer_hdr, ptr_ty); // byte_off
            fb.ins().jump(av_outer_hdr, &[zero_p.into()]);

            fb.switch_to_block(av_outer_hdr);
            let outer_boff = fb.block_params(av_outer_hdr)[0];
            let av_done = fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, outer_boff, av_end_bytes);
            let av_check_poll = fb.create_block();
            fb.ins().brif(av_done, av_to_tail, &[], av_check_poll, &[]);

            fb.switch_to_block(av_check_poll);
            let nz_outer = fb.ins().icmp_imm_u(IntCC::NotEqual, outer_boff, 0);
            fb.ins().brif(nz_outer, av_poll_blk, &[], av_inner_setup, &[]);

            fb.switch_to_block(av_poll_blk);
            let cx_p_av = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
            let pcall_av = fb.ins().call(poll_ref, &[cx_p_av]);
            let need_vm_av = fb.inst_results(pcall_av)[0];
            let need_b_av = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm_av, 0);
            fb.ins().brif(need_b_av, exit_bail, &[], av_inner_setup, &[]);

            fb.switch_to_block(av_inner_setup);
            let chunk_next = fb.ins().iadd(outer_boff, chunk_bytes);
            let over = fb.ins().icmp(IntCC::UnsignedGreaterThan, chunk_next, av_end_bytes);
            let chunk_end = fb.ins().select(over, av_end_bytes, chunk_next);
            fb.append_block_param(av_inner_hdr, ptr_ty); // byte_off
            if let Some((idx01_v, _, _, _, _)) = compact_idx_consts {
                fb.append_block_param(av_inner_hdr, types::F64X2); // [i, i+1]
                let three_p = fb.ins().iconst(ptr_ty, 3);
                let outer_elems = fb.ins().ushr(outer_boff, three_p);
                let outer_f = fb.ins().fcvt_from_sint(types::F64, outer_elems);
                let outer_splat = fb.ins().splat(types::F64X2, outer_f);
                let outer_fv = fb.ins().fadd(outer_splat, idx01_v);
                fb.ins().jump(av_inner_hdr, &[outer_boff.into(), outer_fv.into()]);
            } else {
                fb.ins().jump(av_inner_hdr, &[outer_boff.into()]);
            }

            fb.switch_to_block(av_inner_hdr);
            let boff = fb.block_params(av_inner_hdr)[0];
            let av_idx_v0 = compact_idx_consts.map(|_| fb.block_params(av_inner_hdr)[1]);
            let chunk_done = fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, boff, chunk_end);
            fb.ins().brif(chunk_done, av_outer_hdr, &[boff.into()], av_inner_body, &[]);

            fb.switch_to_block(av_inner_body);
            // Compute input base + byte_off once per input (4 lanes share offsets 0, 16, 32, 48).
            let mut in_ptrs_cur: Vec<CValue> = Vec::with_capacity(n_inputs);
            for (k, &b) in in_bases.iter().enumerate() {
                if input_kinds[k] == InputKind::CompactSeq {
                    in_ptrs_cur.push(b);
                } else {
                    in_ptrs_cur.push(fb.ins().iadd(b, boff));
                }
            }
            let out_p_cur = fb.ins().iadd(out_base, boff);
            let av_idx_lanes = if let (Some(iv0), Some((_, two_v, four_v, six_v, _))) = (av_idx_v0, compact_idx_consts)
            {
                Some([iv0, fb.ins().fadd(iv0, two_v), fb.ins().fadd(iv0, four_v), fb.ins().fadd(iv0, six_v)])
            } else {
                None
            };

            let mut vlanes: [Vec<CValue>; 4] = [
                Vec::with_capacity(plan.nodes.len()),
                Vec::with_capacity(plan.nodes.len()),
                Vec::with_capacity(plan.nodes.len()),
                Vec::with_capacity(plan.nodes.len()),
            ];
            let mut any_sqrt_neg_av: Option<CValue> = None;
            for (ni, &node) in plan.nodes.iter().enumerate() {
                let mut res4 = [zero_v; 4];
                match node {
                    FusedNode::Input(ii) => {
                        if let Some((first_v, inc_v)) = compact_vecs[ii as usize] {
                            let idx4 = av_idx_lanes.unwrap();
                            for (l, dst) in res4.iter_mut().enumerate() {
                                let prod = fb.ins().fmul(idx4[l], inc_v);
                                *dst = fb.ins().fadd(first_v, prod);
                            }
                        } else {
                            let p = in_ptrs_cur[ii as usize];
                            for (l, dst) in res4.iter_mut().enumerate() {
                                *dst = fb.ins().load(types::F64X2, MemFlagsData::trusted(), p, (l as i32) * 16);
                            }
                        }
                    }
                    FusedNode::Const { .. } => {
                        let cv = const_vecs[ni].unwrap();
                        res4 = [cv; 4];
                    }
                    FusedNode::Bin { op, lhs, rhs } => {
                        for (l, dst) in res4.iter_mut().enumerate() {
                            let a = vlanes[l][lhs as usize];
                            let b = vlanes[l][rhs as usize];
                            *dst = match op {
                                PLUSOP => fb.ins().fadd(a, b),
                                MINUSOP => fb.ins().fsub(a, b),
                                TIMESOP => fb.ins().fmul(a, b),
                                DIVOP => fb.ins().fdiv(a, b),
                                _ => unreachable!(),
                            };
                        }
                    }
                    FusedNode::Neg(arg) => {
                        for (l, dst) in res4.iter_mut().enumerate() {
                            *dst = fb.ins().fneg(vlanes[l][arg as usize]);
                        }
                    }
                    FusedNode::Abs(arg) => {
                        for (l, dst) in res4.iter_mut().enumerate() {
                            *dst = fb.ins().fabs(vlanes[l][arg as usize]);
                        }
                    }
                    FusedNode::Sqrt(arg) => {
                        for (l, dst) in res4.iter_mut().enumerate() {
                            let a = vlanes[l][arg as usize];
                            let neg = fb.ins().fcmp(FloatCC::LessThan, a, zero_v);
                            any_sqrt_neg_av = Some(match any_sqrt_neg_av {
                                Some(prev) => fb.ins().bor(prev, neg),
                                None => neg,
                            });
                            let is_nan = fb.ins().fcmp(FloatCC::Unordered, a, a);
                            let is_nan_f = fb.ins().bitcast(types::F64X2, MemFlagsData::new(), is_nan);
                            let sq = fb.ins().sqrt(a);
                            *dst = fb.ins().bitselect(is_nan_f, a, sq);
                        }
                    }
                    FusedNode::Trunc(_) => unreachable!(),
                }
                for l in 0..4 {
                    vlanes[l].push(res4[l]);
                }
            }
            if let Some(neg_mask) = any_sqrt_neg_av {
                let bits = fb.ins().vhigh_bits(types::I8, neg_mask);
                let bad = fb.ins().icmp_imm_u(IntCC::NotEqual, bits, 0);
                let store_blk = fb.create_block();
                fb.ins().brif(bad, exit_bail, &[], store_blk, &[]);
                fb.switch_to_block(store_blk);
            }
            let root_ni = plan.root_node as usize;
            for (l, lane_vals) in vlanes.iter().enumerate() {
                fb.ins().store(MemFlagsData::trusted(), lane_vals[root_ni], out_p_cur, (l as i32) * 16);
            }
            let boff_next = fb.ins().iadd_imm_u(boff, 64);
            if let (Some(iv0), Some((_, _, _, _, eight_v))) = (av_idx_v0, compact_idx_consts) {
                let iv0_next = fb.ins().fadd(iv0, eight_v);
                fb.ins().jump(av_inner_hdr, &[boff_next.into(), iv0_next.into()]);
            } else {
                fb.ins().jump(av_inner_hdr, &[boff_next.into()]);
            }

            fb.switch_to_block(av_to_tail);
            let mut av_tail_args = Vec::with_capacity(2 + n_inputs);
            av_tail_args.push(av_end_elems.into());
            av_tail_args.push(fb.ins().iadd(out_base, av_end_bytes).into());
            for (k, &b) in in_bases.iter().enumerate() {
                if input_kinds[k] == InputKind::CompactSeq {
                    av_tail_args.push(b.into());
                } else {
                    av_tail_args.push(fb.ins().iadd(b, av_end_bytes).into());
                }
            }
            fb.ins().jump(tail_hdr, &av_tail_args);

            // --- General (mixed vector/scalar broadcast) 2x-unrolled F64X2 path ---
            fb.switch_to_block(gen_entry);
            let simd_hdr = fb.create_block();
            let simd_poll = fb.create_block();
            let simd_body = fb.create_block();

            let mut in_strides4: Vec<CValue> = Vec::with_capacity(n_inputs);
            for &st in &in_strides {
                in_strides4.push(fb.ins().ishl_imm_u(st, 2));
            }
            let simd_end = fb.ins().band_imm_u(n_len, !3i64);

            fb.append_block_param(simd_hdr, ptr_ty);
            fb.append_block_param(simd_hdr, ptr_ty);
            for _ in 0..n_inputs {
                fb.append_block_param(simd_hdr, ptr_ty);
            }
            if has_compact {
                fb.append_block_param(simd_hdr, types::F64X2); // [i, i+1]
            }

            let mut init_args = Vec::with_capacity(3 + n_inputs);
            init_args.push(zero_p.into());
            init_args.push(out_base.into());
            for &b in &in_bases {
                init_args.push(b.into());
            }
            if let Some((idx01_v, _, _, _, _)) = compact_idx_consts {
                init_args.push(idx01_v.into());
            }
            fb.ins().jump(simd_hdr, &init_args);

            fb.switch_to_block(simd_hdr);
            let s_idx = fb.block_params(simd_hdr)[0];
            let s_out = fb.block_params(simd_hdr)[1];
            let s_ins: Vec<CValue> = (0..n_inputs).map(|k| fb.block_params(simd_hdr)[2 + k]).collect();
            let s_idx_v0 = compact_idx_consts.map(|_| fb.block_params(simd_hdr)[2 + n_inputs]);

            let s_done = fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, s_idx, simd_end);
            let s_check_poll = fb.create_block();
            let mut to_tail = Vec::with_capacity(2 + n_inputs);
            to_tail.push(s_idx.into());
            to_tail.push(s_out.into());
            for &p in &s_ins {
                to_tail.push(p.into());
            }
            fb.ins().brif(s_done, tail_hdr, &to_tail, s_check_poll, &[]);

            fb.switch_to_block(s_check_poll);
            let masked = fb.ins().band_imm_u(s_idx, 262143);
            let at_tick = fb.ins().icmp_imm_u(IntCC::Equal, masked, 0);
            let nz_idx = fb.ins().icmp_imm_u(IntCC::NotEqual, s_idx, 0);
            let do_poll = fb.ins().band(at_tick, nz_idx);
            fb.ins().brif(do_poll, simd_poll, &[], simd_body, &[]);

            fb.switch_to_block(simd_poll);
            let cx_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
            let pcall = fb.ins().call(poll_ref, &[cx_p]);
            let need_vm = fb.inst_results(pcall)[0];
            let need_b = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm, 0);
            fb.ins().brif(need_b, exit_bail, &[], simd_body, &[]);

            fb.switch_to_block(simd_body);
            let s_idx_v1 = if let (Some(iv0), Some((_, two_v, _, _, _))) = (s_idx_v0, compact_idx_consts) {
                Some(fb.ins().fadd(iv0, two_v))
            } else {
                None
            };
            let mut vals0: Vec<CValue> = Vec::with_capacity(plan.nodes.len());
            let mut vals1: Vec<CValue> = Vec::with_capacity(plan.nodes.len());
            let mut any_sqrt_neg: Option<CValue> = None;
            for (ni, &node) in plan.nodes.iter().enumerate() {
                let (v0, v1) = match node {
                    FusedNode::Input(ii) => {
                        if let Some((first_v, inc_v)) = compact_vecs[ii as usize] {
                            let iv0 = s_idx_v0.unwrap();
                            let iv1 = s_idx_v1.unwrap();
                            let p0 = fb.ins().fmul(iv0, inc_v);
                            let p1 = fb.ins().fmul(iv1, inc_v);
                            (fb.ins().fadd(first_v, p0), fb.ins().fadd(first_v, p1))
                        } else {
                            let p = s_ins[ii as usize];
                            (
                                fb.ins().load(types::F64X2, MemFlagsData::trusted(), p, 0),
                                fb.ins().load(types::F64X2, MemFlagsData::trusted(), p, 16),
                            )
                        }
                    }
                    FusedNode::Const { .. } => {
                        let cv = const_vecs[ni].unwrap();
                        (cv, cv)
                    }
                    FusedNode::Bin { op, lhs, rhs } => {
                        let (a0, b0) = (vals0[lhs as usize], vals0[rhs as usize]);
                        let (a1, b1) = (vals1[lhs as usize], vals1[rhs as usize]);
                        match op {
                            PLUSOP => (fb.ins().fadd(a0, b0), fb.ins().fadd(a1, b1)),
                            MINUSOP => (fb.ins().fsub(a0, b0), fb.ins().fsub(a1, b1)),
                            TIMESOP => (fb.ins().fmul(a0, b0), fb.ins().fmul(a1, b1)),
                            DIVOP => (fb.ins().fdiv(a0, b0), fb.ins().fdiv(a1, b1)),
                            _ => unreachable!(),
                        }
                    }
                    FusedNode::Neg(arg) => (fb.ins().fneg(vals0[arg as usize]), fb.ins().fneg(vals1[arg as usize])),
                    FusedNode::Abs(arg) => (fb.ins().fabs(vals0[arg as usize]), fb.ins().fabs(vals1[arg as usize])),
                    FusedNode::Sqrt(arg) => {
                        let a0 = vals0[arg as usize];
                        let a1 = vals1[arg as usize];
                        let neg0 = fb.ins().fcmp(FloatCC::LessThan, a0, zero_v);
                        let neg1 = fb.ins().fcmp(FloatCC::LessThan, a1, zero_v);
                        let neg = fb.ins().bor(neg0, neg1);
                        any_sqrt_neg = Some(match any_sqrt_neg {
                            Some(prev) => fb.ins().bor(prev, neg),
                            None => neg,
                        });
                        let nan0 = fb.ins().fcmp(FloatCC::Unordered, a0, a0);
                        let nan1 = fb.ins().fcmp(FloatCC::Unordered, a1, a1);
                        let nan0_f = fb.ins().bitcast(types::F64X2, MemFlagsData::new(), nan0);
                        let nan1_f = fb.ins().bitcast(types::F64X2, MemFlagsData::new(), nan1);
                        let sq0 = fb.ins().sqrt(a0);
                        let sq1 = fb.ins().sqrt(a1);
                        (fb.ins().bitselect(nan0_f, a0, sq0), fb.ins().bitselect(nan1_f, a1, sq1))
                    }
                    FusedNode::Trunc(_) => unreachable!(),
                };
                vals0.push(v0);
                vals1.push(v1);
            }
            if let Some(neg_mask) = any_sqrt_neg {
                let bits = fb.ins().vhigh_bits(types::I8, neg_mask);
                let bad = fb.ins().icmp_imm_u(IntCC::NotEqual, bits, 0);
                let store_blk = fb.create_block();
                fb.ins().brif(bad, exit_bail, &[], store_blk, &[]);
                fb.switch_to_block(store_blk);
            }
            let r0 = vals0[plan.root_node as usize];
            let r1 = vals1[plan.root_node as usize];
            fb.ins().store(MemFlagsData::trusted(), r0, s_out, 0);
            fb.ins().store(MemFlagsData::trusted(), r1, s_out, 16);

            let s_idx_next = fb.ins().iadd_imm_u(s_idx, 4);
            let s_out_next = fb.ins().iadd_imm_u(s_out, 32);
            let mut next_args = Vec::with_capacity(3 + n_inputs);
            next_args.push(s_idx_next.into());
            next_args.push(s_out_next.into());
            for k in 0..n_inputs {
                if input_kinds[k] == InputKind::CompactSeq {
                    next_args.push(s_ins[k].into());
                } else {
                    next_args.push(fb.ins().iadd(s_ins[k], in_strides4[k]).into());
                }
            }
            if let (Some(iv0), Some((_, _, four_v, _, _))) = (s_idx_v0, compact_idx_consts) {
                next_args.push(fb.ins().fadd(iv0, four_v).into());
            }
            fb.ins().jump(simd_hdr, &next_args);
        } else {
            let mut init_args = Vec::with_capacity(2 + n_inputs);
            init_args.push(zero_p.into());
            init_args.push(out_base.into());
            for &b in &in_bases {
                init_args.push(b.into());
            }
            fb.ins().jump(tail_hdr, &init_args);
        }

        // Scalar tail loop (0..3 elements on x86-64 SSE2 path, full loop otherwise).
        let tail_poll_blk = fb.create_block();
        fb.switch_to_block(tail_hdr);
        let idx = fb.block_params(tail_hdr)[0];
        let out_cur = fb.block_params(tail_hdr)[1];
        let in_curs: Vec<CValue> = (0..n_inputs).map(|k| fb.block_params(tail_hdr)[2 + k]).collect();

        let done = fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, idx, n_len);
        let check_poll = fb.create_block();
        fb.ins().brif(done, exit_ok, &[], check_poll, &[]);

        fb.switch_to_block(check_poll);
        if use_simd {
            fb.ins().jump(tail_body, &[]);
        } else {
            let masked = fb.ins().band_imm_u(idx, 262143);
            let at_tick = fb.ins().icmp_imm_u(IntCC::Equal, masked, 0);
            let nz_idx = fb.ins().icmp_imm_u(IntCC::NotEqual, idx, 0);
            let do_poll = fb.ins().band(at_tick, nz_idx);
            fb.ins().brif(do_poll, tail_poll_blk, &[], tail_body, &[]);
        }

        fb.switch_to_block(tail_poll_blk);
        let cx_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
        let pcall = fb.ins().call(poll_ref, &[cx_p]);
        let need_vm = fb.inst_results(pcall)[0];
        let need_b = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm, 0);
        fb.ins().brif(need_b, exit_bail, &[], tail_body, &[]);

        fb.switch_to_block(tail_body);
        let tail_idx_f = if has_compact { Some(fb.ins().fcvt_from_sint(types::F64, idx)) } else { None };
        let na_real_c = if has_dense_i32 { Some(fb.ins().f64const(NA_REAL)) } else { None };
        let mut vals: Vec<CValue> = Vec::with_capacity(plan.nodes.len());
        for &node in &plan.nodes {
            let val = match node {
                FusedNode::Input(ii) => match input_kinds[ii as usize] {
                    InputKind::RealOrScalar => {
                        fb.ins().load(types::F64, MemFlagsData::trusted(), in_curs[ii as usize], 0)
                    }
                    InputKind::CompactSeq => {
                        let (first, inc) = compact_scalar[ii as usize].unwrap();
                        let prod = fb.ins().fmul(tail_idx_f.unwrap(), inc);
                        fb.ins().fadd(first, prod)
                    }
                    InputKind::DenseInt32 => {
                        let iv = fb.ins().load(types::I32, MemFlagsData::trusted(), in_curs[ii as usize], 0);
                        let is_na = fb.ins().icmp_imm_s(IntCC::Equal, iv, i64::from(NA_INTEGER));
                        let fv = fb.ins().fcvt_from_sint(types::F64, iv);
                        fb.ins().select(is_na, na_real_c.unwrap(), fv)
                    }
                },
                FusedNode::Const { val, .. } => fb.ins().f64const(val),
                FusedNode::Bin { op, lhs, rhs } => {
                    let a = vals[lhs as usize];
                    let b = vals[rhs as usize];
                    let x86_nan = |fb: &mut FunctionBuilder, r: CValue| {
                        if cfg!(target_arch = "x86_64") { r } else { emit_x86_nan(fb, r, a, b) }
                    };
                    match op {
                        PLUSOP => {
                            let r = fb.ins().fadd(a, b);
                            x86_nan(&mut fb, r)
                        }
                        MINUSOP => {
                            let r = fb.ins().fsub(a, b);
                            x86_nan(&mut fb, r)
                        }
                        TIMESOP => {
                            let r = fb.ins().fmul(a, b);
                            x86_nan(&mut fb, r)
                        }
                        DIVOP => {
                            let r = fb.ins().fdiv(a, b);
                            x86_nan(&mut fb, r)
                        }
                        _ => unreachable!(),
                    }
                }
                FusedNode::Neg(arg) => fb.ins().fneg(vals[arg as usize]),
                FusedNode::Abs(arg) => {
                    let a = vals[arg as usize];
                    let is_nan = fb.ins().fcmp(FloatCC::Unordered, a, a);
                    let ab = fb.ins().fabs(a);
                    fb.ins().select(is_nan, a, ab)
                }
                FusedNode::Trunc(arg) => {
                    let a = vals[arg as usize];
                    let is_nan = fb.ins().fcmp(FloatCC::Unordered, a, a);
                    let tr = fb.ins().trunc(a);
                    fb.ins().select(is_nan, a, tr)
                }
                FusedNode::Sqrt(arg) => {
                    let a = vals[arg as usize];
                    let neg = fb.ins().fcmp(FloatCC::LessThan, a, zero_f64);
                    let ok_blk = fb.create_block();
                    fb.ins().brif(neg, exit_bail, &[], ok_blk, &[]);
                    fb.switch_to_block(ok_blk);
                    let is_nan = fb.ins().fcmp(FloatCC::Unordered, a, a);
                    let sq = fb.ins().sqrt(a);
                    fb.ins().select(is_nan, a, sq)
                }
            };
            vals.push(val);
        }

        let res = vals[plan.root_node as usize];
        fb.ins().store(MemFlagsData::trusted(), res, out_cur, 0);

        let idx_next = fb.ins().iadd_imm_u(idx, 1);
        let out_next = fb.ins().iadd_imm_u(out_cur, 8);
        let mut next_args = Vec::with_capacity(2 + n_inputs);
        next_args.push(idx_next.into());
        next_args.push(out_next.into());
        for k in 0..n_inputs {
            if input_kinds[k] == InputKind::CompactSeq {
                next_args.push(in_curs[k].into());
            } else {
                next_args.push(fb.ins().iadd(in_curs[k], in_strides[k]).into());
            }
        }
        fb.ins().jump(tail_hdr, &next_args);

        fb.switch_to_block(exit_ok);
        let ok_ret = fb.ins().iconst(types::I32, 0);
        fb.ins().return_(&[ok_ret]);

        fb.switch_to_block(exit_bail);
        let bail_ret = fb.ins().iconst(types::I32, 1);
        fb.ins().return_(&[bail_ret]);

        fb.seal_all_blocks();
        fb.finalize(inner.active_gen.module.as_ref().unwrap().target_config());
    }

    if cfg.dump {
        eprintln!("=== Cranelift IR for {name} ===\n{}", inner.cl_ctx.func.display());
    }

    let t_codegen = super::jit_now();
    inner.stats.clif_build_ns += t_codegen.duration_since(t_clif).as_nanos() as u64;
    if let Err(e) = inner.active_gen.module.as_mut().unwrap().define_function(func_id, &mut inner.cl_ctx) {
        if cfg.verify {
            panic!("robigo-jit: Cranelift verify/define failed for {name}: {e:?}");
        }
        return None;
    }
    let t_fin = super::jit_now();
    inner.stats.codegen_ns += t_fin.duration_since(t_codegen).as_nanos() as u64;
    let (code_bytes, code_size, srclocs) = super::engine::extract_compiled_pc_map(&inner.cl_ctx);
    if inner.module_mut().finalize_definitions().is_err() {
        return None;
    }
    inner.stats.finalize_ns += t_fin.elapsed().as_nanos() as u64;
    let raw_ptr = inner.module_mut().get_finalized_function(func_id);
    // SAFETY: `raw_ptr` is finalized JIT code matching `FusedFn`'s ABI.
    let code_ptr: FusedFn = unsafe { std::mem::transmute(raw_ptr) };

    let meta_idx = if let Some(reg) = crate::framestate::registry(cx) {
        let fname = format!("<fused@{}>", plan.start_pc);
        let name_id = reg.intern_name(&fname);
        let frame = crate::framestate::LogicalFrameId {
            code_stamp: v.stamp,
            name_id,
            span: crate::framestate::SourceSpan::UNKNOWN,
        };
        let deopt = crate::framestate::DeoptTable { recipes: Box::new([]) };
        let pc_map = crate::framestate::build_pc_map(&srclocs, &[], crate::framestate::SourceSpan::UNKNOWN, &deopt);
        reg.register_native(crate::framestate::NativeCodeMeta {
            start_pc: raw_ptr as usize,
            end_pc: (raw_ptr as usize).saturating_add(code_size),
            kind: crate::framestate::NativeCodeKind::Loop,
            frame,
            pc_map,
            inline_sites: Box::new([]),
            deopt,
        })
    } else {
        crate::framestate::NO_INDEX
    };

    inner.register_compiled_fn(code_bytes, meta_idx);

    let worst_real = [false; MAX_FUSED_INPUTS];
    let worst_int_na = [true; MAX_FUSED_INPUTS];
    let n_in = plan.inputs.len();
    let always_real = all_ops_produce_real(&plan.nodes, plan.root_node, &worst_real[..n_in], &worst_int_na[..n_in]);
    let all_plain_real = input_kinds.iter().all(|&k| k == InputKind::RealOrScalar);

    Some(CompiledFusion {
        gen_id,
        code_ptr,
        meta_idx,
        end_pc: plan.end_pc,
        out_reg: plan.out_reg,
        root_node: plan.root_node,
        inputs: plan.inputs.clone().into_boxed_slice(),
        input_kinds: input_kinds.to_vec().into_boxed_slice(),
        nodes: plan.nodes.clone().into_boxed_slice(),
        base_guards: plan.base_guards.clone().into_boxed_slice(),
        cleared_regs: plan.cleared_regs.clone().into_boxed_slice(),
        tick_count: plan.tick_count,
        all_ops_produce_real: always_real,
        all_plain_real,
        watched: cx.watched_changes(),
    })
}

/// Validate base-builtin guards and all inputs for a fusion plan or compiled
/// kernel, populating `scalar_buf`, `out_kinds` (when provided), and
/// `input_is_vec`. Returns `false` if any guard fails, any operand is
/// unforced/active/attributed/wrong type or length, `expected_kinds` differs,
/// or any op in `nodes` would produce `INTSXP` (or `int / int` with potential
/// `NA_INTEGER`) instead of hardware-exact `REALSXP`.
#[allow(clippy::too_many_arguments)]
fn validate_fusion_operands(
    cx: &Cx,
    act: &Act,
    v: &View,
    base_guards: &[Sexp],
    inputs: &[FusionInput],
    nodes: &[FusedNode],
    root_node: u16,
    always_real: bool,
    expected_kinds: Option<&[InputKind]>,
    vec_len: usize,
    is_slot_frame: bool,
    scalar_buf: &mut [AlignedScalar; MAX_FUSED_INPUTS],
    mut out_kinds: Option<&mut [InputKind; MAX_FUSED_INPUTS]>,
    input_is_vec: &mut [bool; MAX_FUSED_INPUTS],
) -> bool {
    let rho = act.rho();
    for &sym in base_guards {
        if !base_guard_ok(cx, sym, rho) {
            return false;
        }
    }
    let mut input_is_real = [false; MAX_FUSED_INPUTS];
    let mut input_may_be_int_na = [false; MAX_FUSED_INPUTS];
    let mut all_inputs_real = true;
    for (k, &inp) in inputs.iter().enumerate() {
        let oval = match inp {
            FusionInput::EntryReg(r) => {
                // SAFETY: `r` is a rooted activation register.
                let Some(ov) = (unsafe { classify_slot(act.get(r)) }) else {
                    return false;
                };
                ov
            }
            FusionInput::Var { sym, slot } => {
                // SAFETY: `rho`, `v.shape`, and immortal `sym` are live.
                let b = unsafe {
                    if is_slot_frame {
                        if slot != 0 {
                            match cx.frame_slot_raw(rho, v.shape, slot as usize - 1) {
                                Some(b) => b,
                                None => cx.var_lookup_raw(sym, rho),
                            }
                        } else {
                            cx.var_lookup_skip_raw(sym, rho, v.shape)
                        }
                    } else {
                        cx.var_lookup_raw(sym, rho)
                    }
                };
                match b {
                    RawBinding::Scalar(Scalar::Real(d)) => OperandVal::Scalar { val: d, is_real: true },
                    RawBinding::Scalar(Scalar::Int(i)) => {
                        OperandVal::Scalar { val: if i == NA_INTEGER { NA_REAL } else { i as f64 }, is_real: false }
                    }
                    RawBinding::Scalar(Scalar::Lgl(l)) => {
                        OperandVal::Scalar { val: if l.0 == NA_INTEGER { NA_REAL } else { l.0 as f64 }, is_real: false }
                    }
                    RawBinding::Forced(x) | RawBinding::Value(x) => {
                        // SAFETY: `x` is a live binding value.
                        let x = unsafe { if x.typ() == PROMSXP && x.promise_tag() == 0 { x.car() } else { x } };
                        // SAFETY: `x` is live.
                        let Some(ov) = (unsafe { classify_sexp(x) }) else {
                            return false;
                        };
                        ov
                    }
                    _ => return false,
                }
            }
            FusionInput::Const(kidx) => {
                // SAFETY: constant pool entry of the live code object.
                let x = unsafe { v.k(kidx) };
                // SAFETY: `x` is live.
                let Some(ov) = (unsafe { classify_sexp(x) }) else {
                    return false;
                };
                ov
            }
        };
        let kind = oval.input_kind();
        if let Some(exp) = expected_kinds
            && exp[k] != kind
        {
            return false;
        }
        if let Some(ref mut kinds) = out_kinds {
            kinds[k] = kind;
        }
        let is_r = oval.is_real();
        all_inputs_real &= is_r;
        if !always_real {
            input_is_real[k] = is_r;
            input_may_be_int_na[k] = oval.may_be_int_na();
        }
        match oval {
            OperandVal::Scalar { val, .. } => {
                scalar_buf[k] = AlignedScalar([val, val, val, val]);
                input_is_vec[k] = false;
            }
            OperandVal::VecReal(len) | OperandVal::VecInt32(len) => {
                if len != vec_len {
                    return false;
                }
                input_is_vec[k] = true;
            }
            OperandVal::CompactSeq { len, first, inc, .. } => {
                if len != vec_len {
                    return false;
                }
                scalar_buf[k] = AlignedScalar([first, inc, 0.0, 0.0]);
                input_is_vec[k] = true;
            }
        }
    }
    if always_real || (expected_kinds.is_some() && all_inputs_real) {
        true
    } else {
        all_ops_produce_real(nodes, root_node, &input_is_real[..inputs.len()], &input_may_be_int_na[..inputs.len()])
    }
}

/// Validate guards & operands, allocate one output `REALSXP`, run the fused
/// kernel, and commit `act[out_reg]` on success (or discard and return `None`
/// on domain-error NaN / poll bail).
#[allow(clippy::too_many_arguments)]
fn run_compiled_fusion(
    cx: &mut Cx,
    act: &mut Act,
    v: &View,
    stamp: u64,
    start_pc: usize,
    vec_len: usize,
    is_slot_frame: bool,
    cf: Rc<CompiledFusion>,
) -> RResult<Option<usize>> {
    // Validate all inputs BEFORE allocating the output vector (if any binding
    // is unforced, active, attributed, wrong kind/type, or wrong length, bail cleanly).
    let mut scalar_buf = [AlignedScalar([0.0f64; 4]); MAX_FUSED_INPUTS];
    let mut input_is_vec = [false; MAX_FUSED_INPUTS];
    if !validate_fusion_operands(
        cx,
        act,
        v,
        &cf.base_guards,
        &cf.inputs,
        &cf.nodes,
        cf.root_node,
        cf.all_ops_produce_real,
        Some(&cf.input_kinds),
        vec_len,
        is_slot_frame,
        &mut scalar_buf,
        None,
        &mut input_is_vec,
    ) {
        return Ok(None);
    }

    // Allocate the single output `REALSXP` BEFORE deriving raw data pointers
    // (because allocation may trigger a moving GC!). Requests >= `LARGE` go
    // through `alloc_vector_rooted_raw` so due/young-large GCs run first.
    let out_sexp = if vec_len.saturating_mul(8).saturating_add(64) >= robigo_rtcore::LARGE {
        cx.alloc_vector_rooted_raw(REALSXP, vec_len)?
    } else {
        cx.retry_alloc(|cx| cx.alloc_vector_raw(REALSXP, vec_len))?
    };

    // Re-resolve raw data pointers AFTER allocation (safe under moving GC!).
    let rho_post = act.rho();
    // SAFETY: `act.obj(R_CODE)` is rooted across the allocation above.
    let v_post = unsafe { View::of(act.obj(crate::ir::R_CODE)) };
    let shape_post = v_post.shape;
    let mut ptrs: [*const f64; MAX_FUSED_INPUTS] = [std::ptr::null(); MAX_FUSED_INPUTS];
    let mut strides: [usize; MAX_FUSED_INPUTS] = [0; MAX_FUSED_INPUTS];
    for (k, &inp) in cf.inputs.iter().enumerate() {
        if !input_is_vec[k] {
            ptrs[k] = scalar_buf[k].0.as_ptr();
            strides[k] = 0;
            continue;
        }
        if !cf.all_plain_real && cf.input_kinds[k] == InputKind::CompactSeq {
            // `scalar_buf[k]` holds `[first, inc, 0.0, 0.0]`; `strides[k] = 8`
            // keeps `is_all_vec` true when all inputs are vectors/sequences.
            ptrs[k] = scalar_buf[k].0.as_ptr();
            strides[k] = 8;
            continue;
        }
        let sexp = match inp {
            FusionInput::EntryReg(r) => act.get(r).as_object().expect("rooted entry vec"),
            FusionInput::Var { sym, slot } => {
                // SAFETY: `rho_post`, `shape_post`, and immortal `sym` are live.
                let b = unsafe {
                    if is_slot_frame {
                        if slot != 0 {
                            match cx.frame_slot_raw(rho_post, shape_post, slot as usize - 1) {
                                Some(b) => b,
                                None => cx.var_lookup_raw(sym, rho_post),
                            }
                        } else {
                            cx.var_lookup_skip_raw(sym, rho_post, shape_post)
                        }
                    } else {
                        cx.var_lookup_raw(sym, rho_post)
                    }
                };
                match b {
                    RawBinding::Forced(x) | RawBinding::Value(x) => {
                        // SAFETY: `x` is live.
                        unsafe { if x.typ() == PROMSXP && x.promise_tag() == 0 { x.car() } else { x } }
                    }
                    _ => return Ok(None),
                }
            }
            FusionInput::Const(kidx) => {
                // SAFETY: constant pool entry of the rooted code object.
                unsafe { v_post.k(kidx) }
            }
        };
        // SAFETY: `sexp` was verified above as either a plain `REALSXP` or a
        // materialized `CompactSeq` (`data2 != R_NilValue`). Never call
        // `std_data()` on an ALTREP node.
        let data_sexp = unsafe {
            if sexp.is_altrep() {
                let Some(d2) = robigo_rtcore::altrep::own::expanded(sexp) else {
                    return Ok(None);
                };
                d2
            } else {
                sexp
            }
        };
        if cf.all_plain_real || cf.input_kinds[k] == InputKind::RealOrScalar {
            // SAFETY: `data_sexp` is plain non-ALTREP `REALSXP` of length `vec_len`.
            ptrs[k] = unsafe { data_sexp.std_data() as *const f64 };
            strides[k] = 8;
        } else {
            // SAFETY: `data_sexp` is plain non-ALTREP `INTSXP` of length `vec_len`.
            ptrs[k] = unsafe { data_sexp.std_data() as *const f64 };
            strides[k] = 4;
        }
    }

    // SAFETY: `out_sexp` is a freshly allocated plain `REALSXP` of length `vec_len`.
    let out_ptr = unsafe { out_sexp.std_data() as *mut f64 };
    let cx_ref: &Cx = cx;
    let mut jctx = JitCtx {
        evalcount: 0,
        cx: std::ptr::from_ref(&cx_ref).cast(),
        poll_ptr: cx.poll_word_ptr(),
        bc_evalcount: cx.bc_evalcount().get(),
        depth_budget: 0,
        deopt_pc: start_pc as u32,
        status: STATUS_OK,
        visible: VIS_KEEP,
        no_inplace: 0,
        op_lost: 0,
        slice_out: [0; 3],
    };

    let bailed = {
        let head = &crate::prims::state(cx_ref).active_native;
        let active_frame = crate::framestate::ActiveNativeFrame {
            prev: head.get(),
            meta_idx: cf.meta_idx,
            kind: crate::framestate::NativeCodeKind::Loop,
            code_stamp: stamp,
            entry_pc: cf.code_ptr as usize,
            initial_depth: 0,
            depth_budget_ptr: std::ptr::null(),
            deopt_pc_ptr: std::ptr::addr_of!(jctx.deopt_pc),
        };
        // SAFETY: `active_frame` lives on this stack frame for the duration of `_guard`.
        let _guard = unsafe { crate::framestate::ActiveNativeGuard::push(head, &active_frame) };
        // SAFETY: `cf.code_ptr` is finalized Cranelift code matching `FusedFn`,
        // `out_ptr` has `vec_len` writable `f64`s, and every `ptrs[k]` is live
        // for `vec_len` (when `strides[k] != 0`) or `1` (`strides[k] == 0`).
        let rc = unsafe { (cf.code_ptr)(&mut jctx, out_ptr, ptrs.as_ptr(), strides.as_ptr(), vec_len) };
        if cx_ref.prof_due() {
            crate::prof::serve_native_prof_due(cx_ref);
        }
        rc != 0
    };

    if let Some(eng) = cx.ext::<super::Engine>() {
        let mut inner = eng.inner.borrow_mut();
        if cf.gen_id != inner.active_gen_id() {
            inner.touch_gen(cf.gen_id);
        }
        if !bailed {
            inner.stats.fused_entries += 1;
        }
    }

    if bailed {
        // Domain-error NaN or interrupt poll: discard fresh output and run unfused
        // bytecode from `start_pc` so warnings/handlers fire in exact R order.
        return Ok(None);
    }

    // Commit result and clear dead intermediate registers.
    for &r in &cf.cleared_regs {
        act.kill(r, cf.end_pc as u32);
    }
    // SAFETY: `out_sexp` is freshly allocated and live for this isolate.
    unsafe { act.set(cf.out_reg, Slot::object(out_sexp)) };
    cx.set_visible(true);
    let cur_cnt = cx.bc_evalcount().get();
    cx.bc_evalcount().set((cur_cnt + cf.tick_count).min(1023));
    Ok(Some(cf.end_pc + 1))
}
