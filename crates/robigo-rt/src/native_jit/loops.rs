//! Tier 1 Cranelift Hot Loop Compiler (`for`, `while`, `repeat`).
//!
//! Compiles hot `Profile::Bc` loop regions (`head..=backjmp_pc`, including
//! nested loops) to native machine code using Cranelift 0.138, with:
//! - unboxed scalar variables and registers (`Real`, `Int`, `Lgl`) in machine
//!   registers;
//! - plain `REALSXP` / `INTSXP` vector indexing (`x[i]`, `x[[i]]`), in-place
//!   subassignment (`x[i] <- v` when unshared and `!cx.no_inplace()`), and
//!   `length(x)`;
//! - compact (`1:N` / `seq_len`) and standard `for` loop induction;
//! - exact op-granularity deoptimization: any guard failure (NA/NaN condition,
//!   integer overflow, OOB/NA index, shared vector on subassign, `poll != 0` /
//!   `GC_DUE`, pending finalizer or user interrupt) writes back all modified
//!   locals and live VM registers and resumes `vm::run` at the exact `deopt_pc`
//!   without replaying any visible store, warning, or callback.
#![allow(unsafe_code)]

use super::abi::{
    FOR_DESC_SIZE, ForDesc, JType, JitCtx, LglProv, OFF_CTX_BC_EVALCOUNT, OFF_CTX_CX, OFF_CTX_DEOPT_PC,
    OFF_CTX_OP_LOST, OFF_CTX_SLICE_OUT, OFF_CTX_STATUS, OFF_CTX_VISIBLE, OFF_FOR_ACTIVE, OFF_FOR_DATA, OFF_FOR_IDX,
    OFF_FOR_LEN, OFF_FOR_START, OFF_FOR_STEP, OFF_FOR_STEPPED, OFF_VEC_DATA, OFF_VEC_LEN, OFF_VEC_START, OFF_VEC_STEP,
    OFF_VEC_WRITABLE, STATUS_DEOPT, STATUS_OK, VEC_DESC_SIZE, VIS_FALSE, VIS_KEEP, VIS_TRUE, VecDesc,
};
use super::base_guard_ok;
use super::closures::{FreeScalarGuard, MAX_ARGS, MAX_NATIVE_DEPTH, SubCalleeGuard};
use super::scalar_builtin::{ScalarBuiltin, emit_integer_from_real};
use super::{LOOP_THRESHOLD, ensure_engine};
use crate::code::View;
use crate::ir::{F_CLR_B, F_CLR_C, F_NAMES, F_VIS, MATH_EXP, MATH_LOG, MATH_LOGBASE, MATH_SQRT, Op, Profile, Reg};
use crate::vm::Act;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, FuncRef, InstBuilder, MemFlagsData, Signature, Type, Value as CValue, types,
};
use cranelift_frontend::{FunctionBuilder, Variable};
use cranelift_module::{FuncId, Linkage, Module};
use robigo_heap::types::*;
use robigo_heap::{Sexp, extra, flags};
use robigo_rtbuiltins::kernel::arith::{DIVOP, IDIVOP, MINUSOP, MODOP, NA_INTEGER, NA_REAL, PLUSOP, POWOP, TIMESOP};
use robigo_rtbuiltins::kernel::relop::{EQOP, GEOP, GTOP, LEOP, LTOP, NA_LOGICAL, NEOP};
use robigo_rtcore::{Cx, Lgl, Lookup, RResult, RawBinding, Ref, Scalar, Slot};
use std::collections::HashMap;

/// Fast specialization bitflags verified at loop entry in `run_compiled_loop`.
/// Outer `for` loop (`fors[0]`) is a compact `INTSXP` with `step == 1` and
/// every value strictly in `[i32::MIN + 1, i32::MAX]` (never `NA_INTEGER`).
const FAST_FOR0_UNIT_INT: u8 = 1 << 0;
/// Outer `for` loop (`FAST_FOR0_UNIT_INT`) has `start + idx >= 0` (every value `>= 0`).
const FAST_FOR0_NONNEG: u8 = 1 << 1;
/// Outer `for` loop (`FAST_FOR0_UNIT_INT`) has `1 <= first_i && last_i <= len`
/// (and `writable != 0` for `BcAssign` targets) for every BCE-eligible vector
/// indexed directly by the outer `for` variable.
const FAST_FOR0_BCE: u8 = 1 << 2;
/// Every `JType::Int` scalar variable loaded at loop entry is `!= NA_INTEGER`.
const FAST_NON_NA_INTS: u8 = 1 << 3;

/// `VarSpec::flags` bitmask:
/// - `VF_NAMED`: named `Real` (sum accumulator) or named `VecReal`/`VecInt`/`VecLgl`.
/// - `VF_DIMNAMES`: `MatReal`/`MatInt`/`MatLgl` carrying a `dimnames` attribute.
/// - `VF_FRESH_LGL`: `JType::Lgl` entry binding is a fresh `LGLSXP(1)` rather than a shared singleton.
const VF_NAMED: u8 = 1 << 0;
const VF_DIMNAMES: u8 = 1 << 1;
const VF_FRESH_LGL: u8 = 1 << 2;

/// Cache key for a compiled loop: code stamp (never bare pointer, §9.3),
/// loop header PC, back-edge PC, the entry type signature of its variables,
/// fast preheader specialization flags, and the numeric policy it was compiled
/// under ([`Cx::numeric_policy`]: code compiled under one never runs under the other).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LoopKey {
    pub stamp: u64,
    pub head: usize,
    pub end: usize,
    pub var_types: Vec<(JType, u8)>,
    callee_stamps: Vec<u64>,
    pub fast_flags: u8,
    pub policy: robigo_rtcore::NumericPolicy,
    pub bc_arith: bool,
}

type LoopFn = unsafe extern "C" fn(*mut JitCtx, *mut u64, *mut u8, *mut VecDesc, *mut ForDesc, *mut u64);

#[derive(Clone, Copy, Debug)]
struct VarSpec {
    sym: Sexp,
    /// Slot index + 1 in `v.shape` (`0` = read-only enclosing variable).
    slot: u16,
    ty: JType,
    buf_idx: usize,
    written: bool,
    needs_entry: bool,
    flags: u8,
    super_assign: bool,
    /// When `ty == JType::Lgl && written`, true iff writes produce a fresh
    /// `allocVector(LGLSXP, 1)` rather than GNU R's shared `ScalarLogical`.
    lgl_fresh: bool,
    /// The loop may store into the vector the variable holds (`x[i] <- v`,
    /// or `x <- y` copied in place).
    stored: bool,
}

impl VarSpec {
    #[inline(always)]
    fn named(self) -> bool {
        self.flags & VF_NAMED != 0
    }

    #[inline(always)]
    fn has_dimnames(self) -> bool {
        self.flags & VF_DIMNAMES != 0
    }

    #[inline(always)]
    fn entry_lgl_fresh(self) -> bool {
        self.flags & VF_FRESH_LGL != 0
    }
}

#[derive(Clone, Copy, Debug)]
struct ForSpec {
    state_reg: Reg,
    var_idx: usize,
    elem_ty: JType,
    is_inner: bool,
    /// For inner `for (j in cols)` over a vector variable (`RegValKind::VecVar(vi)`),
    /// `Some(vi)`; `None` for outer `for` loops and inner virtual `Seq` loops.
    src_var: Option<usize>,
}

#[derive(Clone, Debug)]
struct CalleeGuard {
    eval_depth: Option<i32>,
    sym: Sexp,
    code_stamp: u64,
    self_sym: Option<Sexp>,
    guard_syms: Vec<Sexp>,
    free_scalars: Vec<FreeScalarGuard>,
    sub_callees: Vec<SubCalleeGuard>,
}

#[derive(Clone, Debug)]
struct DeoptPoint {
    live_regs: Vec<(Reg, DeoptReg)>,
}

#[derive(Clone, Copy, Debug)]
enum DeoptReg {
    /// Unboxed scalar stored in `regs_out[vm_reg]` (plus `regs_out[nregs + vm_reg]`
    /// for `JType::Complex`) with type `ty`.
    Scalar(JType),
    /// Unboxed fresh logical (`Slot::logical_fresh`) stored in `regs_out[vm_reg]`.
    FreshLgl,
    VecVar(usize),
    Callee(usize),
    BaseFun(Sexp),
    Nil,
    Seq,
    Slice(usize),
}

pub(crate) struct CompiledLoop {
    pub(crate) gen_id: u64,
    code_ptr: LoopFn,
    meta_idx: u32,
    vars: Vec<VarSpec>,
    n_scalars: usize,
    n_vecs: usize,
    has_complex: bool,
    needs_seq_s3_guard: bool,
    fors: Vec<ForSpec>,
    base_guards: Vec<Sexp>,
    callees: Vec<CalleeGuard>,
    /// Preheader specialization flags assumed by `code_ptr`.
    fast_flags: u8,
    /// `buf_idx` of vectors read via `x[i]` assuming `FAST_FOR0_BCE`.
    bce_read_vecs: Vec<usize>,
    /// `buf_idx` of vectors written via `x[i] <- v` assuming `FAST_FOR0_BCE` (`writable != 0` & in-bounds).
    bce_write_vecs: Vec<usize>,
    /// `DeoptPoint` indexed by `pc` (only populated for PCs that can deopt).
    deopt_map: HashMap<usize, DeoptPoint>,
    nregs: usize,
    pub(crate) watched: u64,
    /// Count of deopts from this loop (to avoid thrashing if a loop always deopts).
    deopts: std::cell::Cell<u32>,
    entries: std::cell::Cell<u32>,
}

#[derive(Clone)]
pub(crate) enum LoopEntry {
    Compiled(std::rc::Rc<CompiledLoop>),
    Rejected,
}

/// Hook called from `vm::run` at `Op::BackJmp` when `v.profile == Profile::Bc`
/// and either `(bc_evalcount & act.backjmp_mask()) == 0` (where `act.backjmp_mask()`
/// is `ALL_DECIDED_MASK` once every loop in the code object is hot or rejected
/// and `Cx::native_loop_mask()` otherwise) or the loop's bit in
/// `act.backjmp_hot()` is set (immediate hot-loop re-entry).
///
/// Kept `#[inline(never)]` so it does not perturb `vm::run`'s register allocation.
/// Returns `Some(next_pc)` if native code ran (either exiting the loop normally
/// or deoptimizing at `next_pc`); returns `None` to continue in the VM.
#[cold]
#[inline(never)]
pub(crate) fn on_backjmp(cx: &mut Cx, act: &mut Act, target: usize, backjmp_pc: usize) -> RResult<usize> {
    // SAFETY: `act.obj(R_CODE)` is the live rooted code object (reloaded after safepoint).
    let code = act.obj(crate::ir::R_CODE);
    // SAFETY: `code` is a live rooted code object.
    let v = unsafe { View::of(code) };
    let stamp = v.stamp;
    let st = crate::prims::state(cx);
    // (`bc_tick_backjmp_slow` already filtered `LoopState::Rejected` for this
    // pc, and `all_rejected` implies no `Hot` loop, so no `FeedbackVector`
    // re-check is needed on hot re-entry.)
    let cfg = st.native_jit_cfg.get();
    if !cfg.loops
        || target >= backjmp_pc
        || backjmp_pc >= v.nins
        || cx.any_fun_trace()
        || act.root(crate::ir::R_ENV).bind(cx).rdebug()
    {
        return Ok(target);
    }
    let hot_key = stamp ^ ((target as u64) << 32) ^ (backjmp_pc as u64);

    if st.native_hot.is_rejected(hot_key) {
        return Ok(target);
    }
    // In non-eager mode, cold sites enter `on_backjmp` only when
    // `(bc_evalcount & native_loop_mask) == 0` (at least 16 back-edges);
    // already-promoted hot sites re-enter on every back-edge via
    // `native_hot_bloom`.
    let _ = LOOP_THRESHOLD;

    // Out-of-line: compile (if needed) and execute natively.
    Ok(enter_loop(cx, act, &v, stamp, target, backjmp_pc, hot_key, cfg)?.unwrap_or(target))
}

fn summarize_code_loops(
    fb: &crate::feedback::FeedbackVector,
    v: &View,
    stamp: u64,
    updated_pc: usize,
    updated_state: crate::feedback::LoopState,
) -> (u16, bool, bool) {
    let mut hot_bits = 0u16;
    let mut all_decided = true;
    let mut all_rejected = true;
    // Track ranges `(head, end)` of `Hot` loops so any enclosing undecided
    // (`Default`) outer loop also sets its bit in `hot_bits` and probes on its
    // very next back-edge (eliminating `gcd(inner_iters, 128)` phase-locks).
    let mut hot_ranges: [(usize, usize); 16] = [(0, 0); 16];
    let mut n_hot = 0usize;
    for k in 0..v.nins {
        // SAFETY: `v` is the live view of `act.obj(R_CODE)`.
        let ins = unsafe { v.at(k) };
        if ins.op != Op::BackJmp {
            continue;
        }
        let st = if k == updated_pc { updated_state } else { fb.loop_state(stamp, k) };
        match st {
            crate::feedback::LoopState::Hot => {
                hot_bits |= ins.c;
                all_rejected = false;
                if n_hot < hot_ranges.len() {
                    hot_ranges[n_hot] = (ins.target(), k);
                    n_hot += 1;
                }
            }
            crate::feedback::LoopState::Rejected => {}
            crate::feedback::LoopState::Default => {
                all_decided = false;
                all_rejected = false;
            }
        }
    }
    if n_hot > 0 && !all_decided {
        for k in 0..v.nins {
            // SAFETY: `v` is the live view of `act.obj(R_CODE)`.
            let ins = unsafe { v.at(k) };
            if ins.op != Op::BackJmp || ins.c == crate::feedback::HOT_BIT_OVERFLOW {
                continue;
            }
            let st = if k == updated_pc { updated_state } else { fb.loop_state(stamp, k) };
            if st == crate::feedback::LoopState::Default {
                let outer_head = ins.target();
                if hot_ranges[..n_hot].iter().any(|&(ih, ie)| outer_head < ih && ie < k) {
                    hot_bits |= ins.c;
                }
            }
        }
    }
    (hot_bits, all_decided, all_rejected)
}

/// Record a compiled hot loop in the per-isolate [`crate::feedback::FeedbackVector`]
/// so subsequent back-edges re-enter natively without mutating the `Code`
/// instruction blob (`#1274`).
fn mark_loop_hot(cx: &Cx, act: &Act, v: &View, stamp: u64, backjmp_pc: usize, fresh_compile: bool) {
    // SAFETY: `backjmp_pc` is a validated `Op::BackJmp` index in `v`.
    let loop_bit = unsafe { v.at(backjmp_pc).c };
    // Steady-state hot re-entry: already recorded in `act.backjmp_hot()`, so
    // skip scanning `v` and touching `FeedbackVector`. When `fresh_compile` is
    // true, an outer loop may have had its bit speculatively set by an inner
    // hot loop, so still record `LoopState::Hot` in `FeedbackVector`.
    if !fresh_compile && loop_bit != crate::feedback::HOT_BIT_OVERFLOW && (act.backjmp_hot() & loop_bit) != 0 {
        return;
    }
    let fb = &crate::prims::state(cx).feedback;
    if fb.loop_state(stamp, backjmp_pc) == crate::feedback::LoopState::Hot {
        return;
    }
    let (hot_bits, all_decided, _) = summarize_code_loops(fb, v, stamp, backjmp_pc, crate::feedback::LoopState::Hot);
    fb.mark_loop_hot(cx, stamp, backjmp_pc, hot_bits, all_decided);
}

/// Record a permanently rejected `Op::BackJmp` in the per-isolate
/// [`crate::feedback::FeedbackVector`] without mutating `Code` instruction or
/// header memory (`#1274`).
fn mark_loop_rejected(cx: &Cx, v: &View, stamp: u64, backjmp_pc: usize) {
    let fb = &crate::prims::state(cx).feedback;
    let (hot_bits, all_decided, all_rejected) =
        summarize_code_loops(fb, v, stamp, backjmp_pc, crate::feedback::LoopState::Rejected);
    fb.mark_loop_rejected(cx, stamp, backjmp_pc, hot_bits, all_decided, all_rejected);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn enter_loop(
    cx: &mut Cx,
    act: &mut Act,
    v: &View,
    stamp: u64,
    head: usize,
    end: usize,
    hot_key: u64,
    cfg: super::Config,
) -> RResult<Option<usize>> {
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
    // Never enter native loop when a safepoint or interrupt is already pending.
    if cx.safepoint_pending() || cx.has_pending_interrupt() {
        return Ok(None);
    }

    // Fast path: if this `(stamp, head, end)` already has a compiled loop for
    // its most recent type specialization, try `run_compiled_loop` directly
    // WITHOUT re-running `analyze_loop` (which allocates HashMaps/Vecs).
    // `run_compiled_loop` validates every runtime variable type and guard,
    // returning `Ok(None)` if types changed so we fall through to `analyze_loop`.
    // Keep the compiled handle across the end of the engine borrow. Cloning
    // and hashing the full variable signature again is costly for short loops.
    let cached = cx.ext::<super::Engine>().and_then(|eng| {
        let inner = eng.inner.borrow();
        let key = inner.loop_sites.get(&(stamp, head, end, cx.numeric_policy(), cx.in_byte_code()))?;
        match inner.loops.get(key) {
            Some(LoopEntry::Compiled(cl))
                if cl.watched == cx.watched_changes()
                    && !(cl.deopts.get() > 16 && cl.deopts.get() > cl.entries.get() / 2) =>
            {
                Some(std::rc::Rc::clone(cl))
            }
            _ => None,
        }
    });
    if let Some(cl) = cached
        && let Some(next_pc) = run_compiled_loop(cx, act, v, &cl, stamp, end, false, cfg)?
    {
        return Ok(Some(next_pc));
    }

    // One-shot outer-loop promotion: when an uncompiled inner loop triggers
    // inside an enclosing undecided (`Default`) outer loop whose hot bit is not
    // yet set on `act`, promote the outermost enclosing loop so it gets the
    // first chance to compile on its very next back-edge (compiling 1 outer
    // loop instead of 3-4 nested inner loops on `fannkuch`, `nbody`, etc.).
    let for_step_total_len = |a: crate::ir::Reg| -> i64 {
        match act.get(a + 5).as_object() {
            // SAFETY: `c` is rooted in `act`.
            Some(c) if unsafe { c.typ() != NILSXP && robigo_rtcore::altrep::own::expanded(c).is_none() } => {
                // SAFETY: `c` is a live unexpanded compact sequence.
                unsafe { robigo_rtcore::altrep::own::compact_info(c).0 as i64 }
            }
            _ => act.get(a + 2).as_real().map_or(i64::MAX, |n| n as i64),
        }
    };

    // Skip deferral when the inner loop is a `ForStep` with >= 128 remaining
    // iterations (e.g. `convolution` `1:291`): deferring would still trigger a
    // second inner compile before the outer back-edge fires, wasting 128 VM
    // iterations for zero saved compiles.
    if !cfg.eager {
        // SAFETY: `head` is a validated instruction index in `v`.
        let head_ins = unsafe { v.at(head) };
        let long_remaining_for = if head_ins.op == Op::ForStep {
            let a = head_ins.a;
            let cur_i = act.get(a + 1).as_real().unwrap_or(0.0) as i64;
            for_step_total_len(a).saturating_sub(cur_i) >= 128
        } else {
            false
        };
        if !long_remaining_for {
            let fb = &crate::prims::state(cx).feedback;
            let mut outer_bit = 0u16;
            let mut best_span = 0usize;
            for k in (end + 1)..v.nins {
                // SAFETY: `k < v.nins`.
                let ins = unsafe { v.at(k) };
                if ins.op != Op::BackJmp || ins.c == crate::feedback::HOT_BIT_OVERFLOW {
                    continue;
                }
                let oh = ins.target();
                if oh < head && (k - oh) > best_span && fb.loop_state(stamp, k) == crate::feedback::LoopState::Default {
                    best_span = k - oh;
                    outer_bit = ins.c;
                }
            }
            if outer_bit != 0 && (act.backjmp_hot() & outer_bit) == 0 {
                let (hot_bits, all_decided, _) =
                    summarize_code_loops(fb, v, stamp, usize::MAX, crate::feedback::LoopState::Default);
                fb.promote_outer_loop(cx, stamp, hot_bits | outer_bit, all_decided);
                return Ok(None);
            }
        }
    }

    // Skip Cranelift compilation on tiny leaf `for` loops (total trip count <
    // `LOOP_THRESHOLD` = 16, e.g. `fannkuch`'s `1:r` or `pidigits`'s short
    // bigint loops): they cannot reach `ran_iters >= 16` to promote to hot and
    // would waste 15-25M compile instructions. Do not mark rejected so a later
    // call with a larger trip count still compiles.
    if !cfg.eager {
        // SAFETY: `head` is a validated instruction index in `v`.
        let head_ins = unsafe { v.at(head) };
        if head_ins.op == Op::ForStep {
            // SAFETY: `(head + 1)..end` are validated instruction indices in `v`.
            let has_inner_loop = ((head + 1)..end).any(|pc| unsafe { v.at(pc).op == Op::BackJmp });
            if !has_inner_loop && for_step_total_len(head_ins.a) < super::LOOP_THRESHOLD as i64 {
                return Ok(None);
            }
        }
    }

    // Analyze the loop's variables and probe their current runtime types.
    let t_analyze = super::jit_now();
    let plan = match analyze_loop(cx, act, v, head, end, is_slot_frame, cfg.closures, cfg.trace) {
        Ok(p) => p,
        Err(reason) => {
            let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
            crate::prims::state(cx).native_hot.reject(hot_key);
            mark_loop_rejected(cx, v, stamp, end);
            if cfg.trace {
                eprintln!("robigo-jit: reject loop stamp={stamp} {head}..={end} reason={}", reason.name());
            }
            super::record_loop_reject(cx, reason, analyze_ns);
            return Ok(None);
        }
    };
    let analyze_ns = t_analyze.elapsed().as_nanos() as u64;

    let fast_flags = probe_entry_fast_flags(cx, act, v, &plan, is_slot_frame);
    // The accumulator and subset are unboxed only between GetVar and
    // SetVar. With bounds proved at entry and a real addition, no deopt
    // can expose either intermediate. Polls see the committed accumulator.
    if fast_flags & FAST_FOR0_BCE == 0 && plan.vars.iter().any(|vs| vs.named() && vs.ty.is_scalar()) {
        // Avoid re-running the full analysis on every back edge of an
        // unsupported non-unit or out-of-bounds loop.
        crate::prims::state(cx).native_hot.reject(hot_key);
        mark_loop_rejected(cx, v, stamp, end);
        super::record_loop_reject(cx, super::RejectReason::UnsupportedType, analyze_ns);
        return Ok(None);
    }
    let key = LoopKey {
        stamp,
        head,
        end,
        callee_stamps: plan.callees.iter().map(|c| c.code_stamp).collect(),
        var_types: plan.vars.iter().map(|vs| (vs.ty, vs.flags)).collect(),
        fast_flags,
        policy: cx.numeric_policy(),
        bc_arith: cx.in_byte_code(),
    };

    // Lazily initialize the Cranelift Engine in `Cx::ext` ONLY now!
    ensure_engine(cx);
    let cached = {
        let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
        let mut inner = eng.inner.borrow_mut();
        inner.stats.analyze_ns += analyze_ns;
        inner.loops.get(&key).cloned()
    };
    match cached {
        Some(LoopEntry::Rejected) => {
            crate::prims::state(cx).native_hot.reject(hot_key);
            mark_loop_rejected(cx, v, stamp, end);
            return Ok(None);
        }
        Some(LoopEntry::Compiled(cl)) => {
            // Stop entering if this loop constantly deopts (e.g. growing vector OOB).
            if cl.deopts.get() > 16 && cl.deopts.get() > cl.entries.get() / 2 {
                crate::prims::state(cx).native_hot.reject(hot_key);
                mark_loop_rejected(cx, v, stamp, end);
                super::record_loop_reject(cx, super::RejectReason::ExcessiveDeopt, 0);
                return Ok(None);
            }
            if cl.watched == cx.watched_changes() {
                return run_compiled_loop(cx, act, v, &cl, stamp, end, false, cfg);
            }
        }
        None => {}
    }

    let compiled = {
        let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
        let mut inner = eng.inner.borrow_mut();
        if inner.prepare_for_compile(cx) == super::engine::PrepareOutcome::Deferred {
            return Ok(None);
        }
        if let Some(c) = compile_loop(&mut inner, cx, v, &plan, fast_flags, cfg) {
            inner.stats.loops_compiled += 1;
            if cfg.trace {
                eprintln!(
                    "robigo-jit: compiled loop stamp={stamp} {head}..={end} vars={:?} fast={:#x}",
                    key.var_types, fast_flags
                );
            }
            let cl = std::rc::Rc::new(c);
            inner.loops.insert(key.clone(), LoopEntry::Compiled(std::rc::Rc::clone(&cl)));
            inner.loop_sites.insert((stamp, head, end, key.policy, key.bc_arith), key);
            Some(cl)
        } else {
            inner.loops.insert(key, LoopEntry::Rejected);
            if cfg.trace {
                eprintln!("robigo-jit: codegen rejected loop stamp={stamp} {head}..={end}");
            }
            None
        }
    };
    let Some(cl) = compiled else {
        super::record_loop_reject(cx, super::RejectReason::CodegenFailed, 0);
        return Ok(None);
    };
    run_compiled_loop(cx, act, v, &cl, stamp, end, true, cfg)
}

#[derive(Clone, Debug)]
enum ScalarExpr {
    ConstReal(f64),
    ConstInt(i32),
    ConstLgl(i32),
    Var(usize),
    VecElem { var: usize, idx: Box<ScalarExpr>, double: bool },
    Unary(u8, Box<ScalarExpr>),
    Binary(u8, Box<ScalarExpr>, Box<ScalarExpr>),
}

impl ScalarExpr {
    /// Return the scalar `JType` (`Real`/`Int`/`Lgl`) of this expression, or
    /// `None` if any leaf variable is non-scalar or complex.
    fn ty(&self, vars: &[VarSpec]) -> Option<JType> {
        match self {
            ScalarExpr::ConstReal(_) => Some(JType::Real),
            ScalarExpr::ConstInt(_) => Some(JType::Int),
            ScalarExpr::ConstLgl(_) => Some(JType::Lgl),
            ScalarExpr::Var(vi) => {
                let t = vars[*vi].ty;
                t.is_scalar().then_some(t)
            }
            ScalarExpr::VecElem { var, idx, double } => {
                if vars[*var].named() && !double {
                    return None;
                }
                if !matches!(idx.ty(vars), Some(JType::Int | JType::Real)) {
                    return None;
                }
                match vars[*var].ty {
                    JType::VecReal | JType::CompactReal | JType::MatReal => Some(JType::Real),
                    JType::VecInt | JType::CompactInt | JType::MatInt => Some(JType::Int),
                    JType::VecLgl | JType::MatLgl => Some(JType::Lgl),
                    _ => None,
                }
            }
            ScalarExpr::Unary(_, e) => {
                let t = e.ty(vars)?;
                Some(if t == JType::Real { JType::Real } else { JType::Int })
            }
            ScalarExpr::Binary(op, a, b) => Some(arith_result_type(*op, a.ty(vars)?, b.ty(vars)?)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BitwOp {
    And,
    Or,
    Xor,
    Not,
    ShiftL,
    ShiftR,
}

#[derive(Clone, Debug)]
enum SeqCallArg {
    LenScalar(ScalarExpr),
    AlongVar(usize),
}

#[derive(Clone, Debug)]
enum LoopSpecialCall {
    Bitw { op: BitwOp, args: Vec<ScalarExpr> },
    Seq(SeqCallArg),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GetFunTarget {
    PureCallee(usize),
    BaseBitw(BitwOp, Sexp),
    BaseSeq(Sexp),
}

#[derive(Clone, Debug)]
struct CalleePlan {
    eval: Option<super::closures::EvalLeaf>,
    sym: Sexp,
    /// Live `CLOSXP` during `analyze_loop` / `compile_loop` (non-allocating).
    fun: Sexp,
    code: Sexp,
    code_stamp: u64,
    nargs: usize,
    arg_types: [JType; MAX_ARGS],
    ret_ty: JType,
    lgl_fresh: bool,
    self_sym: Option<Sexp>,
    guard_syms: Vec<Sexp>,
}

#[derive(Clone, Debug)]
struct LoopCallInfo {
    callee_idx: usize,
    args: Vec<ScalarExpr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoopBuiltin {
    Scalar(ScalarBuiltin),
    Colon,
    SeqLen,
    SeqAlong,
    SeqInt1,
}

impl LoopBuiltin {
    // The cheap entry scan and full analysis must accept the same calls.
    fn parse(name: &str, nargs: u16) -> Option<Self> {
        Some(match (name, nargs) {
            (":", 2) => Self::Colon,
            ("seq_len", 1) => Self::SeqLen,
            ("seq_along", 1) => Self::SeqAlong,
            ("seq.int", 1) => Self::SeqInt1,
            _ => Self::Scalar(ScalarBuiltin::parse(name, nargs)?),
        })
    }
}

struct LoopPlan {
    head: usize,
    end: usize,
    vars: Vec<VarSpec>,
    // address-key: keys are immortal SYMSXP symbols scoped to non-allocating `analyze_loop`
    var_map: HashMap<(Sexp, u16), usize>,
    n_scalars: usize,
    n_vecs: usize,
    has_complex: bool,
    needs_seq_s3_guard: bool,
    fors: Vec<ForSpec>,
    for_map: HashMap<Reg, usize>,
    base_guards: Vec<Sexp>,
    subassigns: HashMap<usize, SubassignInfo>,
    list_reads: HashMap<usize, JType>,
    builtins: HashMap<usize, LoopBuiltin>,
    callees: Vec<CalleePlan>,
    calls: HashMap<usize, LoopCallInfo>,
    special_calls: HashMap<usize, LoopSpecialCall>,
    has_seq: bool,
    reg_types_before: Vec<Vec<Option<RegValKind>>>,
    reg_lgl_prov_before: Vec<Vec<LglProv>>,
    edge_promotes: HashMap<(usize, usize), Vec<Reg>>,
    exit_reg_types: HashMap<usize, Vec<Option<RegValKind>>>,
    exit_reg_lgl_prov: HashMap<usize, Vec<LglProv>>,
    reachable: Vec<bool>,
    /// Cold-exit boundary PCs in `head..=end`: reachable from `head` on paths
    /// that can never reach `end` again (e.g., `if (done) return(c(a, b))`).
    /// Compiled as clean exits (`STATUS_OK`, `deopt_pc = pc`) to `vm::run`.
    cold_exit: Vec<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegValKind {
    Scalar(JType),
    /// Scalar register widened at a CFG join (`{Lgl, Int} ⊔ Real => Real`,
    /// `Lgl ⊔ Int => Int`). Exact runtime `typeof()` was erased, so only
    /// type-oblivious consumers or dead/cleared uses may read it; `SetVar`,
    /// `SetVar2`, and exits reject it to preserve exact R `typeof()` parity.
    WidenedScalar {
        ty: JType,
        has_lgl: bool,
    },
    VecVar(usize),
    Seq,
    Slice(usize),
    Callee(usize),
    BaseBitw(BitwOp, Sexp),
    BaseSeq(Sexp),
    Nil,
}

impl RegValKind {
    #[inline]
    fn scalar_ty(self) -> Option<JType> {
        match self {
            RegValKind::Scalar(t) => Some(t),
            RegValKind::WidenedScalar { ty, .. } => Some(ty),
            _ => None,
        }
    }

    #[inline]
    fn simple_scalar(self) -> Option<(JType, bool, bool)> {
        match self {
            RegValKind::Scalar(t) if t.is_scalar() => Some((t, false, t == JType::Lgl)),
            RegValKind::WidenedScalar { ty, has_lgl } => Some((ty, true, has_lgl)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
enum SubassignIdx {
    Scalar(ScalarExpr),
    Colon(ScalarExpr, ScalarExpr),
    Mat2(ScalarExpr, ScalarExpr),
}

#[derive(Clone, Debug)]
struct SubassignInfo {
    target_var: usize,
    idx: SubassignIdx,
    sub2: bool,
}

/// # Safety
/// `rho`, `shape` (when `slot != 0`), and `sym` are live objects of this isolate.
unsafe fn local_binding_writable(cx: &Cx, rho: Sexp, shape: Sexp, sym: Sexp, slot: u16, allow_unbound: bool) -> bool {
    // SAFETY: caller's contract.
    unsafe {
        if slot != 0 {
            cx.frame_slot_writable_raw(rho, shape, slot as usize - 1, allow_unbound)
        } else {
            if rho.is_object() {
                return false;
            }
            let Some(rho_ref) = crate::dispatch::env_ref(Ref::from_sexp(rho, cx)) else {
                return false;
            };
            let Some(sym_ref) = Ref::from_sexp(sym, cx).as_sym() else {
                return false;
            };
            match cx.frame_binding(rho_ref, sym_ref) {
                Lookup::Bound(b) => {
                    if b.is_active(cx) || b.is_locked(cx) {
                        return false;
                    }
                    if let Some(cell) = b.cell(cx)
                        && cell.sexp().gp() & robigo_heap::gp::cell::ASSIGNMENT_PENDING != 0
                    {
                        return false;
                    }
                    true
                }
                Lookup::Unbound => allow_unbound && (rho.gp() & robigo_heap::gp::env::FRAME_LOCK == 0),
                Lookup::Special => false,
            }
        }
    }
}

/// # Safety
/// `rho` and `sym` are live objects of this isolate.
unsafe fn super_binding_writable(cx: &Cx, rho: Sexp, sym: Sexp) -> bool {
    // SAFETY: caller's contract.
    unsafe {
        if rho.is_object() {
            return false;
        }
        let Some(sym_ref) = Ref::from_sexp(sym, cx).as_sym() else {
            return false;
        };
        let Some(rho_ref) = crate::dispatch::env_ref(Ref::from_sexp(rho, cx)) else {
            return false;
        };
        if !matches!(cx.frame_binding(rho_ref, sym_ref), Lookup::Unbound) {
            return false;
        }
        let empty = cx.empty_env().sexp();
        let mut env = robigo_heap::env::enclos(rho);
        while env != empty && env.typ() == ENVSXP {
            if env.is_object() {
                return false;
            }
            let Some(env_ref) = crate::dispatch::env_ref(Ref::from_sexp(env, cx)) else {
                return false;
            };
            match cx.frame_binding(env_ref, sym_ref) {
                Lookup::Bound(b) => {
                    if b.is_active(cx) || b.is_locked(cx) {
                        return false;
                    }
                    if let Some(cell) = b.cell(cx)
                        && cell.sexp().gp() & robigo_heap::gp::cell::ASSIGNMENT_PENDING != 0
                    {
                        return false;
                    }
                    return true;
                }
                Lookup::Unbound => {
                    env = robigo_heap::env::enclos(env);
                }
                Lookup::Special => return false,
            }
        }
        false
    }
}

/// # Safety
/// `rho`, `shape` (when `is_slot_frame`), and `sym` are live objects of this isolate.
unsafe fn probe_list_elem_type(
    cx: &Cx,
    rho: Sexp,
    shape: Sexp,
    sym: Sexp,
    slot: u16,
    is_slot_frame: bool,
) -> Option<JType> {
    // SAFETY: caller's contract.
    unsafe {
        let b = if is_slot_frame {
            if slot != 0 {
                match cx.frame_slot_raw(rho, shape, slot as usize - 1) {
                    Some(b) => b,
                    None => cx.var_lookup_raw(sym, rho),
                }
            } else {
                cx.var_lookup_skip_raw(sym, rho, shape)
            }
        } else {
            cx.var_lookup_raw(sym, rho)
        };
        let x = match b {
            RawBinding::Forced(x) => unwrap_forced_promise(x).0,
            RawBinding::Value(x) => unwrap_forced_promise(x).0,
            _ => return None,
        };
        if x.typ() != VECSXP || x.is_altrep() || x.std_len() <= 0 {
            return None;
        }
        let elt = *(x.std_data() as *const Sexp);
        let (ty, _) = probe_sexp_type(cx, elt)?;
        if ty.is_scalar() { Some(ty) } else { None }
    }
}

unsafe fn unwrap_forced_promise(x: Sexp) -> (Sexp, bool) {
    // SAFETY: `x` is a live object of this isolate.
    unsafe { if x.typ() == PROMSXP && x.promise_tag() == 0 { (x.car(), true) } else { (x, false) } }
}

/// Read a variable's current runtime value and infer its `(JType, VF_* flags)`.
/// Returns `None` if the binding is active, locked, delayed/unforced, missing,
/// or holds a non-supported type.
unsafe fn probe_var_type(
    cx: &Cx,
    rho: Sexp,
    shape: Sexp,
    sym: Sexp,
    slot: u16,
    is_slot_frame: bool,
) -> Option<(JType, u8)> {
    // SAFETY: `rho` is a live env, `sym` is immortal, `shape` is live when `is_slot_frame`.
    unsafe {
        let b = if is_slot_frame {
            if slot != 0 {
                match cx.frame_slot_raw(rho, shape, slot as usize - 1) {
                    Some(b) => b,
                    None => cx.var_lookup_raw(sym, rho),
                }
            } else {
                cx.var_lookup_skip_raw(sym, rho, shape)
            }
        } else {
            cx.var_lookup_raw(sym, rho)
        };
        match b {
            RawBinding::Scalar(Scalar::Real(_)) => Some((JType::Real, 0)),
            RawBinding::Scalar(Scalar::Int(_)) => Some((JType::Int, 0)),
            RawBinding::Scalar(Scalar::Lgl(_)) => Some((JType::Lgl, 0)),
            RawBinding::Forced(x) => probe_binding_type(cx, unwrap_forced_promise(x).0),
            RawBinding::Value(x) => probe_binding_type(cx, unwrap_forced_promise(x).0),
            _ => None,
        }
    }
}

unsafe fn compact_intseq_const(k: Sexp) -> Option<(i64, i64, i64)> {
    // SAFETY: `k` is a live constant in `v`.
    unsafe {
        if k.typ() != INTSXP {
            return None;
        }
        if k.is_altrep() {
            if !k.is_compact_seq() {
                return None;
            }
            let (total, n1, inc) = robigo_rtcore::altrep::own::compact_info(k);
            if total == 0 {
                return None;
            }
            return Some((n1 as i64, total as i64, inc as i64));
        }
        if k.has_flag(flags::EXTDATA) || k.is_object() {
            return None;
        }
        let n = k.std_len() as usize;
        if !(2..=64).contains(&n) {
            return None;
        }
        let d = std::slice::from_raw_parts(k.std_data() as *const i32, n);
        if d[0] == NA_INTEGER {
            return None;
        }
        let step = (d[1] as i64) - (d[0] as i64);
        if step != 1 && step != -1 {
            return None;
        }
        for i in 1..n {
            if d[i] == NA_INTEGER || (d[i] as i64) != (d[0] as i64) + step * (i as i64) {
                return None;
            }
        }
        Some((d[0] as i64, n as i64, step))
    }
}

/// # Safety
/// `x` is a live object of this isolate.
unsafe fn plain_complex(x: Sexp) -> bool {
    // SAFETY: caller's contract.
    unsafe {
        x.typ() == CPLXSXP
            && !x.is_altrep()
            && !x.has_flag(flags::EXTDATA)
            && x.std_len() == 1
            && x.attrib_raw().typ() == NILSXP
    }
}

fn parse_base_bitw(cx: &Cx, sym: Sexp) -> Option<BitwOp> {
    // SAFETY: `sym` is an immortal symbol.
    let name = unsafe { Ref::from_sexp(sym, cx) }.as_sym()?.name(cx).bytes();
    match name {
        b"bitwAnd" => Some(BitwOp::And),
        b"bitwOr" => Some(BitwOp::Or),
        b"bitwXor" => Some(BitwOp::Xor),
        b"bitwNot" => Some(BitwOp::Not),
        b"bitwShiftL" => Some(BitwOp::ShiftL),
        b"bitwShiftR" => Some(BitwOp::ShiftR),
        _ => None,
    }
}

unsafe fn probe_binding_type(cx: &Cx, x: Sexp) -> Option<(JType, u8)> {
    // SAFETY: x is rooted in the active frame. Only the exact names-only shape
    // can enter as named. A named scalar is admitted solely as a sum accumulator.
    unsafe {
        if let Some(tf) = probe_sexp_type(cx, x) {
            return Some(tf);
        }
        if !matches!(x.typ(), REALSXP | INTSXP | LGLSXP)
            || x.is_altrep()
            || x.has_flag(flags::EXTDATA)
            || x.is_object()
            || x.extra() & extra::vector::TRACE != 0
        {
            return None;
        }
        let attr = x.attrib_raw();
        if attr.typ() != LISTSXP
            || attr.tag() != cx.sym(robigo_rtcore::RSym::Names).as_ref().sexp()
            || attr.cdr() != cx.nil().sexp()
        {
            return None;
        }
        let names = attr.car();
        if names.typ() != STRSXP
            || names.is_altrep()
            || names.has_flag(flags::EXTDATA)
            || names.std_len() != x.std_len()
        {
            return None;
        }
        let t = match x.typ() {
            REALSXP if x.std_len() == 1 => JType::Real,
            REALSXP => JType::VecReal,
            INTSXP => JType::VecInt,
            _ => JType::VecLgl,
        };
        Some((t, VF_NAMED))
    }
}

/// R: arithmetic.c:R_binary. With equal lengths the left operand's names
/// win. At the back edge of `s <- s + v[i]` the VM has already given s
/// its permanent name. Only accept this exact straight-line update: no
/// other operation may observe a named intermediate or change the name.
fn named_sum(v: &View, head: usize, end: usize, acc: VarSpec) -> bool {
    if end - head != 9 || acc.slot == 0 || acc.ty != JType::Real || !acc.written {
        return false;
    }
    // SAFETY: all ten instructions are in the live loop, and GetVar/ForStep
    // operands are symbol constants.
    unsafe {
        let [step, left, vec, start, idx, read, add, store, clear, back] = std::array::from_fn(|i| v.at(head + i));
        step.op == Op::ForStep
            && v.k(step.e) != acc.sym
            && left.op == Op::GetVar
            && left.f == acc.slot
            && v.k(left.e) == acc.sym
            && vec.op == Op::GetVar
            && v.k(vec.e) != acc.sym
            && start.op == Op::StartSubset
            && start.b == vec.a
            && idx.op == Op::GetVarMissOk
            && v.k(idx.e) == v.k(step.e)
            && read.op == Op::DfltSubset
            && read.g == 1
            && read.c == 2
            && read.b == vec.a
            && read.b + 1 == idx.a
            && add.op == Op::Arith
            && add.g as u8 == PLUSOP
            && add.b == left.a
            && add.c == read.a
            && store.op == Op::SetVar
            && store.f == acc.slot
            && v.k(store.e) == acc.sym
            && store.a == add.a
            && clear.op == Op::Clear
            && clear.a == store.a
            && back.op == Op::BackJmp
    }
}

/// Extract `(dim_sexp, dimnames_opt)` from an attribute pairlist consisting
/// solely of `dim` or `{dim, dimnames}` in either order.
///
/// # Safety
/// `attr` is a live non-nil attribute pairlist of this isolate.
unsafe fn matrix_dim_attrs(cx: &Cx, attr: Sexp) -> Option<(Sexp, Option<Sexp>)> {
    let nil = cx.nil().sexp();
    let dim_sym = cx.sym(robigo_rtcore::RSym::Dim).as_ref().sexp();
    let dimnames_sym = cx.sym(robigo_rtcore::RSym::DimNames).as_ref().sexp();
    // SAFETY: caller's contract.
    unsafe {
        if attr.typ() != LISTSXP {
            return None;
        }
        let rest = attr.cdr();
        if attr.tag() == dim_sym {
            if rest == nil {
                Some((attr.car(), None))
            } else if rest.typ() == LISTSXP && rest.tag() == dimnames_sym && rest.cdr() == nil {
                Some((attr.car(), Some(rest.car())))
            } else {
                None
            }
        } else if attr.tag() == dimnames_sym {
            if rest != nil && rest.typ() == LISTSXP && rest.tag() == dim_sym && rest.cdr() == nil {
                Some((rest.car(), Some(attr.car())))
            } else {
                None
            }
        } else {
            None
        }
    }
}

unsafe fn probe_sexp_type(cx: &Cx, x: Sexp) -> Option<(JType, u8)> {
    let nil = cx.nil().sexp();
    // SAFETY: `x` is a live object of this isolate.
    unsafe {
        if x == nil || x.has_flag(flags::EXTDATA) || x.is_object() {
            return None;
        }
        let attr = x.attrib_raw();
        if attr != nil {
            if x.is_altrep() {
                return None;
            }
            // R: subset.c:MatrixSubset drops both dimensions and dimnames on scalar reads;
            // in-place `m[i, j] <- v` leaves dim and dimnames untouched.
            let (d, dn_opt) = matrix_dim_attrs(cx, attr)?;
            if d.typ() != INTSXP || d.is_altrep() || d.std_len() != 2 {
                return None;
            }
            let dp = d.std_data() as *const i32;
            let nrow = *dp;
            let ncol = *dp.add(1);
            if nrow < 0 || ncol < 0 || (nrow as i64).checked_mul(ncol as i64) != Some(x.std_len() as i64) {
                return None;
            }
            if let Some(dn) = dn_opt {
                if dn.typ() != VECSXP || dn.is_altrep() || dn.std_len() != 2 {
                    return None;
                }
                // R: subset.c:MatrixSubset drops names on scalar `m[i, j]` ONLY when
                // both axes are present or both are NULL; if exactly one axis is non-NULL,
                // `m[i, j]` attaches that axis's name to the scalar result. Also never skip
                // an ALTREP callback on a dimnames component.
                let axes = Ref::from_sexp(dn, cx).as_vector::<Ref<'_>>()?;
                if (axes.get(0) == cx.nil()) != (axes.get(1) == cx.nil()) {
                    return None;
                }
                for (i, len) in [nrow, ncol].into_iter().enumerate() {
                    let axis = axes.get(i);
                    if axis != cx.nil()
                        && (axis.sexptype() != STRSXP || axis.is_altrep() || axis.len() != Some(len as usize))
                    {
                        return None;
                    }
                }
            }
            let fl = if dn_opt.is_some() { VF_DIMNAMES } else { 0 };
            return match x.typ() {
                REALSXP => Some((JType::MatReal, fl)),
                INTSXP => Some((JType::MatInt, fl)),
                LGLSXP => Some((JType::MatLgl, fl)),
                _ => None,
            };
        }
        if x.is_altrep() {
            if !x.is_compact_seq() {
                return None;
            }
            if let Some(exp) = robigo_rtcore::altrep::own::expanded(x) {
                if exp.has_flag(flags::EXTDATA) {
                    return None;
                }
                return match exp.typ() {
                    REALSXP => Some((JType::VecReal, 0)),
                    INTSXP => Some((JType::VecInt, 0)),
                    _ => None,
                };
            }
            return match x.typ() {
                INTSXP => Some((JType::CompactInt, 0)),
                REALSXP => Some((JType::CompactReal, 0)),
                _ => None,
            };
        }
        match x.typ() {
            REALSXP => Some((if x.std_len() == 1 { JType::Real } else { JType::VecReal }, 0)),
            INTSXP => Some((if x.std_len() == 1 { JType::Int } else { JType::VecInt }, 0)),
            LGLSXP => {
                if x.std_len() == 1 {
                    let v = *(x.std_data() as *const i32);
                    let fl = if x != cx.logical_value(v).sexp() { VF_FRESH_LGL } else { 0 };
                    Some((JType::Lgl, fl))
                } else {
                    Some((JType::VecLgl, 0))
                }
            }
            CPLXSXP if x.std_len() == 1 => Some((JType::Complex, 0)),
            VECSXP => Some((JType::VecList, 0)),
            _ => None,
        }
    }
}

pub(crate) fn math1_supported(kind: u16, nargs: u16) -> bool {
    match (kind, nargs) {
        (MATH_SQRT | MATH_EXP | MATH_LOG, 1) => true,
        (MATH_LOGBASE, 2) => true,
        (k, 1) => robigo_rtbuiltins::math::BC_MATH1.get(k as usize).is_some_and(|e| !e.2),
        _ => false,
    }
}

unsafe fn parse_scalar_expr(
    cx: &Cx,
    expr: Sexp,
    shape: Sexp,
    is_slot_frame: bool,
    get_or_add_var: &mut impl FnMut(Sexp, u16, bool, bool) -> Option<usize>,
    base_guards: &mut Vec<Sexp>,
) -> Option<ScalarExpr> {
    let nil = cx.nil().sexp();
    // SAFETY: `expr` is a live AST node in the rooted code object's constant pool.
    unsafe {
        if crate::code::plain_scalar(expr) {
            let d = expr.inline_data();
            return match expr.typ() {
                REALSXP => Some(ScalarExpr::ConstReal(*(d as *const f64))),
                INTSXP => Some(ScalarExpr::ConstInt(*(d as *const i32))),
                LGLSXP => Some(ScalarExpr::ConstLgl(*(d as *const i32))),
                _ => None,
            };
        }
        match expr.typ() {
            SYMSXP => {
                let slot = if is_slot_frame { find_slot_in_shape(shape, expr).unwrap_or(0) } else { 0 };
                let vi = get_or_add_var(expr, slot, false, true)?;
                Some(ScalarExpr::Var(vi))
            }
            LANGSXP => {
                let head = expr.car();
                if head.typ() != SYMSXP {
                    return None;
                }
                let st = crate::prims::state(cx);
                let off = st.by_sym.get(head)?;
                let def = &st.defs[off];
                let a1 = expr.cdr();
                if a1 == nil || a1.typ() != LISTSXP || a1.tag() != nil {
                    return None;
                }
                if !base_guards.contains(&head) {
                    base_guards.push(head);
                }
                if def.name == "(" {
                    if a1.cdr() != nil {
                        return None;
                    }
                    return parse_scalar_expr(cx, a1.car(), shape, is_slot_frame, get_or_add_var, base_guards);
                }
                if def.name == "[" || def.name == "[[" {
                    let vec_expr = a1.car();
                    let a2 = a1.cdr();
                    if vec_expr.typ() != SYMSXP
                        || a2 == nil
                        || a2.typ() != LISTSXP
                        || a2.tag() != nil
                        || a2.cdr() != nil
                    {
                        return None;
                    }
                    let vslot = if is_slot_frame { find_slot_in_shape(shape, vec_expr).unwrap_or(0) } else { 0 };
                    let vi = get_or_add_var(vec_expr, vslot, false, true)?;
                    let idx = parse_scalar_expr(cx, a2.car(), shape, is_slot_frame, get_or_add_var, base_guards)?;
                    return Some(ScalarExpr::VecElem { var: vi, idx: Box::new(idx), double: def.name == "[[" });
                }
                let op = match def.name {
                    "+" => PLUSOP,
                    "-" => MINUSOP,
                    "*" => TIMESOP,
                    "/" => DIVOP,
                    "%%" => MODOP,
                    "%/%" => IDIVOP,
                    _ => return None,
                };
                let e1 = parse_scalar_expr(cx, a1.car(), shape, is_slot_frame, get_or_add_var, base_guards)?;
                let a2 = a1.cdr();
                if a2 == nil {
                    if op == PLUSOP || op == MINUSOP {
                        return Some(ScalarExpr::Unary(op, Box::new(e1)));
                    }
                    return None;
                }
                if a2.typ() != LISTSXP || a2.tag() != nil || a2.cdr() != nil {
                    return None;
                }
                let e2 = parse_scalar_expr(cx, a2.car(), shape, is_slot_frame, get_or_add_var, base_guards)?;
                Some(ScalarExpr::Binary(op, Box::new(e1), Box::new(e2)))
            }
            _ => None,
        }
    }
}

unsafe fn parse_colon_expr(
    cx: &Cx,
    expr: Sexp,
    shape: Sexp,
    is_slot_frame: bool,
    get_or_add_var: &mut impl FnMut(Sexp, u16, bool, bool) -> Option<usize>,
    base_guards: &mut Vec<Sexp>,
) -> Option<(ScalarExpr, ScalarExpr)> {
    let nil = cx.nil().sexp();
    // SAFETY: `expr` is a live AST node in the rooted code object's constant pool.
    unsafe {
        if expr.typ() != LANGSXP {
            return None;
        }
        let head = expr.car();
        if head.typ() != SYMSXP {
            return None;
        }
        let st = crate::prims::state(cx);
        let off = st.by_sym.get(head)?;
        if st.defs[off].name != ":" {
            return None;
        }
        let a1 = expr.cdr();
        if a1 == nil || a1.typ() != LISTSXP || a1.tag() != nil {
            return None;
        }
        let a2 = a1.cdr();
        if a2 == nil || a2.typ() != LISTSXP || a2.tag() != nil || a2.cdr() != nil {
            return None;
        }
        if !base_guards.contains(&head) {
            base_guards.push(head);
        }
        let e1 = parse_scalar_expr(cx, a1.car(), shape, is_slot_frame, get_or_add_var, base_guards)?;
        let e2 = parse_scalar_expr(cx, a2.car(), shape, is_slot_frame, get_or_add_var, base_guards)?;
        Some((e1, e2))
    }
}

fn analyze_loop(
    cx: &Cx,
    act: &Act,
    v: &View,
    head: usize,
    end: usize,
    is_slot_frame: bool,
    allow_closures: bool,
    trace: bool,
) -> Result<LoopPlan, super::RejectReason> {
    use super::RejectReason;
    if v.nregs > 128 || end - head > 512 {
        return Err(RejectReason::SizeOrArity);
    }
    // Zero-allocation fast pre-scan of the loop's unconditional entry path
    // (`head`, falling through `ForStep`/`BaseGuard`/`StartSubset` until the
    // first intra-loop branch or `end`). Rejects obviously-unsupported loops
    // (e.g. `for (i in 1:N) invisible(.Call(...))`) in ~30 instructions without
    // allocating 6 SipHash `HashMap`s and `Vec`s.
    {
        let mut pc = head;
        let mut first = true;
        while pc <= end {
            // SAFETY: `pc <= end < v.nins`.
            let ins = unsafe { v.at(pc) };
            match ins.op {
                Op::ForStep if first => {
                    first = false;
                    pc += 1;
                    continue;
                }
                Op::BrFalse | Op::Jmp | Op::BackJmp | Op::AndOr1 | Op::ForStep | Op::Return | Op::Ret => break,
                Op::Loop | Op::LoopEnd => return Err(RejectReason::UnsupportedOp),
                Op::CallBuiltin => {
                    if ins.fl & F_NAMES != 0 {
                        return Err(RejectReason::UnsupportedBuiltin);
                    }
                    // SAFETY: primitive constant of the code object.
                    let fun = unsafe { v.k(ins.f) };
                    // SAFETY: `fun` is a live primitive in `v`.
                    let name = unsafe { crate::prims::def(cx, fun) }.name;
                    if LoopBuiltin::parse(name, ins.c).is_none() {
                        return Err(RejectReason::UnsupportedBuiltin);
                    }
                }
                Op::LdScalar
                | Op::LdConst
                | Op::GetVar
                | Op::GetVarMissOk
                | Op::SetVar
                | Op::SetVar2
                | Op::ForPrep
                | Op::ForDone
                | Op::Arith
                | Op::Arith1
                | Op::Math1
                | Op::Relop
                | Op::Not
                | Op::Logic
                | Op::AndOr2
                | Op::Move
                | Op::Clear
                | Op::ClearRange
                | Op::SetVis
                | Op::Nop
                | Op::BaseGuard
                | Op::StartSubset
                | Op::DfltSubset
                | Op::BcAssign
                | Op::GetFun
                | Op::Call => {}
                Op::SpecialFn if ins.a == crate::ir::NO_REG => {}
                _ => return Err(RejectReason::UnsupportedOp),
            }
            first = false;
            pc += 1;
        }
    }
    let rho = act.rho();
    let mut vars: Vec<VarSpec> = Vec::new();
    // address-key: keys are immortal SYMSXP symbols scoped to non-allocating `analyze_loop`
    let mut var_map: HashMap<(Sexp, u16), usize> = HashMap::new();
    let mut fors: Vec<ForSpec> = Vec::new();
    let mut for_map: HashMap<Reg, usize> = HashMap::new();
    let mut base_guards: Vec<Sexp> = Vec::new();
    let mut subassigns: HashMap<usize, SubassignInfo> = HashMap::new();
    let mut list_reads: HashMap<usize, JType> = HashMap::new();
    let mut builtins: HashMap<usize, LoopBuiltin> = HashMap::new();
    let mut callees: Vec<CalleePlan> = Vec::new();
    let mut getfun_map: HashMap<usize, GetFunTarget> = HashMap::new();
    let mut pending_calls: Vec<(usize, usize, Vec<ScalarExpr>)> = Vec::new();
    let mut pending_special_calls: Vec<(usize, LoopSpecialCall)> = Vec::new();
    let mut reg_getfun: Vec<Option<GetFunTarget>> = vec![None; v.nregs];
    let mut reg_var: Vec<Option<usize>> = vec![None; v.nregs];
    let mut super_vars: Vec<usize> = Vec::new();
    let mut local_subassign_vars: Vec<usize> = Vec::new();
    let mut super_subassign_vars: Vec<usize> = Vec::new();
    let mut has_seq = false;
    let mut needs_seq_s3_guard = false;

    // Helper to find or register a variable.
    let mut get_or_add_var = |sym: Sexp, slot: u16, written: bool, needs_entry: bool| -> Option<usize> {
        // SAFETY: `sym` is an immortal symbol constant.
        if unsafe { sym.gp() } & robigo_rtcore::DDVAL != 0 {
            return None;
        }
        if let Some(&idx) = var_map.get(&(sym, slot)) {
            if written {
                if vars[idx].super_assign {
                    return None;
                }
                vars[idx].written = true;
            }
            if needs_entry {
                vars[idx].needs_entry = true;
            }
            return Some(idx);
        }
        // In slot frames, only local frame slots (`slot != 0`) may be written by SetVar/ForStep.
        if is_slot_frame && written && slot == 0 {
            return None;
        }
        let idx = vars.len();
        vars.push(VarSpec {
            sym,
            slot,
            ty: JType::Real, // filled in below
            buf_idx: 0,
            written,
            needs_entry,
            flags: 0,
            super_assign: false,
            lgl_fresh: false,
            stored: false,
        });
        var_map.insert((sym, slot), idx);
        Some(idx)
    };

    // Pass 0: compute PCs in `head..=end` reachable from `head` when `BaseGuard`
    // and `StartSubset` take their fast (non-dispatch) fallthrough paths. This
    // skips dead `Op::EvalConst` fallback blocks inside `head..=end`!
    // Also compute `can_reach_end` via reverse BFS from `end`: any reachable PC
    // that cannot reach `end` again (e.g., `if (r == n) return(c(a, b))`) is a
    // cold exit and does not need to be compiled natively.
    let len = end - head + 1;
    let mut reachable = vec![false; len];
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); len];
    {
        let mut stack = vec![head];
        reachable[0] = true;
        while let Some(pc) = stack.pop() {
            let from_rel = pc - head;
            // SAFETY: `pc <= end < v.nins`.
            let ins = unsafe { v.at(pc) };
            let mut add = |tgt: usize| {
                if tgt >= head && tgt <= end {
                    let r = tgt - head;
                    preds[r].push(from_rel);
                    if !reachable[r] {
                        reachable[r] = true;
                        stack.push(tgt);
                    }
                }
            };
            match ins.op {
                Op::Jmp | Op::BackJmp => add(ins.target()),
                Op::BrFalse | Op::ForStep | Op::AndOr1 => {
                    add(pc + 1);
                    add(ins.target());
                }
                Op::BaseGuard | Op::StartSubset => {
                    // Always guarded at loop entry; fallthrough only!
                    add(pc + 1);
                }
                Op::Return | Op::Ret | Op::LoopEnd => {}
                Op::Loop => {
                    add(pc + 1);
                    add(ins.target() + 1);
                }
                _ => add(pc + 1),
            }
        }
    }
    let mut can_reach_end = vec![false; len];
    {
        let end_rel = end - head;
        if reachable[end_rel] {
            can_reach_end[end_rel] = true;
            let mut stack = vec![end_rel];
            while let Some(r) = stack.pop() {
                for &p in &preds[r] {
                    if !can_reach_end[p] {
                        can_reach_end[p] = true;
                        stack.push(p);
                    }
                }
            }
        }
    }
    if !can_reach_end[0] {
        return Err(RejectReason::UnsupportedOp);
    }
    let mut cold_exit = vec![false; len];
    for r in 0..len {
        if reachable[r] && !can_reach_end[r] && preds[r].iter().any(|&p| can_reach_end[p]) {
            cold_exit[r] = true;
        }
    }

    // Pass 1: validate every loop-body instruction in `head..=end` and collect vars, fors, guards.
    for pc in head..=end {
        if !reachable[pc - head] {
            continue;
        }
        // SAFETY: `pc <= end < v.nins`.
        let ins = unsafe { v.at(pc) };
        if matches!(ins.op, Op::Loop | Op::LoopEnd) {
            // Even under a cold-exit branch (`!can_reach_end`), never lower
            // or elide `STARTLOOPCNTXT`/`ENDLOOPCNTXT` regions in native loops.
            return Err(RejectReason::UnsupportedOp);
        }
        if !can_reach_end[pc - head] {
            continue;
        }
        match ins.op {
            Op::LdScalar => {
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::LdConst => {
                // SAFETY: constant pool entry.
                let k = unsafe { v.k(ins.e) };
                // Allow plain scalars, R_NilValue (dead loop result), or a non-empty
                // compact integer sequence (constant-folded `1:4` for inner `for` loops).
                // SAFETY: `k` is a live constant in `v`.
                let is_seq = unsafe { compact_intseq_const(k).is_some() };
                // SAFETY: `k` is a live constant in `v`.
                let ok = k == cx.nil().sexp()
                    || unsafe { crate::code::plain_scalar(k) }
                    || unsafe { plain_complex(k) }
                    || is_seq;
                if !ok {
                    if trace {
                        // SAFETY: `k` is a live constant in `v`.
                        unsafe {
                            eprintln!(
                                "robigo-jit: loop {head}..={end} reject LdConst at pc={pc} typ={} altrep={} extra={:#x}",
                                k.typ(),
                                k.is_altrep(),
                                k.extra(),
                            );
                        }
                    }
                    return Err(RejectReason::UnsupportedConst);
                }
                if is_seq {
                    has_seq = true;
                }
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::GetVar | Op::GetVarMissOk => {
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                let slot = if !is_slot_frame {
                    0
                } else if ins.op == Op::GetVar {
                    ins.f
                } else {
                    find_slot_in_shape(v.shape, sym).unwrap_or(0)
                };
                let vi = get_or_add_var(sym, slot, false, true).ok_or(RejectReason::UnsupportedType)?;
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = Some(vi);
            }
            Op::SetVar => {
                if is_slot_frame && ins.f == 0 {
                    return Err(RejectReason::UnsupportedType);
                }
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                let slot = if is_slot_frame { ins.f } else { 0 };
                get_or_add_var(sym, slot, true, false).ok_or(RejectReason::UnsupportedType)?;
            }
            Op::SetVar2 => {
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                // Do not mix `<<-` with a local slot of the same name in `rho`.
                if is_slot_frame && find_slot_in_shape(v.shape, sym).is_some() {
                    return Err(RejectReason::UnsupportedType);
                }
                let idx = get_or_add_var(sym, 0, false, false).ok_or(RejectReason::UnsupportedType)?;
                super_vars.push(idx);
            }
            Op::ForPrep => {
                // Inner `for` loop over a virtual `:`/`seq_*` sequence or a vector variable (`VecVar`).
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                let slot = if is_slot_frame {
                    find_slot_in_shape(v.shape, sym).ok_or(RejectReason::UnsupportedType)?
                } else {
                    0
                };
                let var_idx = get_or_add_var(sym, slot, true, false).ok_or(RejectReason::UnsupportedType)?;
                let src_var = reg_var[ins.a as usize];
                if let Some(&existing) = for_map.get(&ins.a) {
                    if !fors[existing].is_inner
                        || fors[existing].var_idx != var_idx
                        || fors[existing].src_var != src_var
                    {
                        if trace {
                            eprintln!("robigo-jit: loop {head}..={end} reject ForPrep conflict at pc={pc}");
                        }
                        return Err(RejectReason::UnsupportedOp);
                    }
                } else {
                    let fidx = fors.len();
                    fors.push(ForSpec { state_reg: ins.a, var_idx, elem_ty: JType::Int, is_inner: true, src_var });
                    for_map.insert(ins.a, fidx);
                }
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::ForStep => {
                if let Some(&existing) = for_map.get(&ins.a) {
                    // Inner `for` loop already registered by `Op::ForPrep`, or repeated `ForStep`.
                    let _ = existing;
                } else {
                    // Outer `for` loop active at entry.
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if is_slot_frame {
                        find_slot_in_shape(v.shape, sym).ok_or(RejectReason::UnsupportedType)?
                    } else {
                        0
                    };
                    let var_idx = get_or_add_var(sym, slot, true, false).ok_or(RejectReason::UnsupportedType)?;
                    // Check the sequence type from `act[ins.a]` (standard or compact intseq/realseq).
                    let elem_ty = probe_for_elem_type(act, ins.a).ok_or(RejectReason::UnsupportedType)?;
                    let fidx = fors.len();
                    fors.push(ForSpec { state_reg: ins.a, var_idx, elem_ty, is_inner: false, src_var: None });
                    for_map.insert(ins.a, fidx);
                }
            }
            Op::ForDone => {
                // Only valid for an inner virtual `for` loop registered by `Op::ForPrep`.
                let &fidx = for_map.get(&ins.a).ok_or(RejectReason::UnsupportedOp)?;
                if !fors[fidx].is_inner {
                    return Err(RejectReason::UnsupportedOp);
                }
            }
            Op::Arith => {
                let op = ins.g as u8;
                if !matches!(op, PLUSOP | MINUSOP | TIMESOP | DIVOP | POWOP | MODOP | IDIVOP) {
                    return Err(RejectReason::UnsupportedOp);
                }
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::Arith1 => {
                let op = ins.g as u8;
                if !matches!(op, PLUSOP | MINUSOP) {
                    return Err(RejectReason::UnsupportedOp);
                }
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::Math1 => {
                if !math1_supported(ins.g, ins.c) {
                    return Err(RejectReason::UnsupportedBuiltin);
                }
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::Relop => {
                let op = ins.g as u8;
                if !matches!(op, EQOP | NEOP | LTOP | LEOP | GEOP | GTOP) {
                    return Err(RejectReason::UnsupportedOp);
                }
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::Not | Op::Logic | Op::AndOr1 | Op::AndOr2 => {
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::BrFalse | Op::Jmp | Op::BackJmp => {}
            Op::Move => {
                reg_getfun[ins.a as usize] = reg_getfun[ins.b as usize];
                reg_var[ins.a as usize] = reg_var[ins.b as usize];
            }
            Op::Clear => {
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::ClearRange => {
                for r in ins.a..ins.b {
                    reg_getfun[r as usize] = None;
                    reg_var[r as usize] = None;
                }
            }
            // `Op::Loop` / `Op::LoopEnd` push/pop a `CTXT_LOOP` frame via
            // `call::loop_region` and cannot be elided across deopts or cold exits.
            Op::SetVis | Op::Nop => {}
            // Pre-argument primitive trace check (`emit_prim_trace`): a no-op
            // because `on_backjmp` guards `!cx.any_fun_trace()` on entry.
            Op::SpecialFn if ins.a == crate::ir::NO_REG => {}
            Op::BaseGuard => {
                // SAFETY: call constant whose CAR is a symbol.
                let call = unsafe { v.k(ins.e) };
                // SAFETY: `call` is a live `LANGSXP` constant.
                let sym = unsafe { call.car() };
                if !base_guards.contains(&sym) {
                    base_guards.push(sym);
                }
            }
            Op::StartSubset => {
                if ins.c != 1 && ins.c != 2 {
                    return Err(RejectReason::SubassignOrSubset);
                }
            }
            Op::DfltSubset => {
                if (ins.c != 2 && ins.c != 3) || ins.fl & F_NAMES != 0 || (ins.g != 1 && ins.g != 2) {
                    return Err(RejectReason::SubassignOrSubset);
                }
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::BcAssign => {
                let is_super = ins.g != 0;
                // SAFETY: plan constant of the code object.
                let plan = unsafe { v.k(ins.e) };
                // SAFETY: `plan` is a live subassign plan from `v`.
                if let Some((sym, idx_expr, sub2)) = unsafe { simple_subassign_info(cx, plan) } {
                    let target_slot = if is_super {
                        if is_slot_frame && find_slot_in_shape(v.shape, sym).is_some() {
                            return Err(RejectReason::SubassignOrSubset);
                        }
                        0
                    } else if is_slot_frame {
                        find_slot_in_shape(v.shape, sym).ok_or(RejectReason::SubassignOrSubset)?
                    } else {
                        0
                    };
                    let target_var =
                        get_or_add_var(sym, target_slot, false, true).ok_or(RejectReason::UnsupportedType)?;
                    if is_super {
                        super_subassign_vars.push(target_var);
                    } else {
                        local_subassign_vars.push(target_var);
                    }
                    // SAFETY: `idx_expr` is a live expression in the plan.
                    let idx = if let Some(s) = unsafe {
                        parse_scalar_expr(cx, idx_expr, v.shape, is_slot_frame, &mut get_or_add_var, &mut base_guards)
                    } {
                        SubassignIdx::Scalar(s)
                    } else if !sub2
                        && let Some((e1, e2)) = unsafe {
                            parse_colon_expr(
                                cx,
                                idx_expr,
                                v.shape,
                                is_slot_frame,
                                &mut get_or_add_var,
                                &mut base_guards,
                            )
                        }
                    {
                        has_seq = true;
                        SubassignIdx::Colon(e1, e2)
                    } else {
                        if trace {
                            eprintln!("robigo-jit: loop {head}..={end} reject BcAssign idx at pc={pc}");
                        }
                        return Err(RejectReason::SubassignOrSubset);
                    };
                    subassigns.insert(pc, SubassignInfo { target_var, idx, sub2 });
                    reg_getfun[ins.a as usize] = None;
                    reg_var[ins.a as usize] = None;
                } else if let Some((sym, r_expr, c_expr)) =
                    // SAFETY: `plan` is a live subassign plan from `v`.
                    unsafe { simple_subassign2_info(cx, plan) }
                {
                    let target_slot = if is_super {
                        if is_slot_frame && find_slot_in_shape(v.shape, sym).is_some() {
                            return Err(RejectReason::SubassignOrSubset);
                        }
                        0
                    } else if is_slot_frame {
                        find_slot_in_shape(v.shape, sym).ok_or(RejectReason::SubassignOrSubset)?
                    } else {
                        0
                    };
                    let target_var =
                        get_or_add_var(sym, target_slot, false, true).ok_or(RejectReason::UnsupportedType)?;
                    if is_super {
                        super_subassign_vars.push(target_var);
                    } else {
                        local_subassign_vars.push(target_var);
                    }
                    // SAFETY: `r_expr` and `c_expr` are live expressions in the plan.
                    let Some(re) = (unsafe {
                        parse_scalar_expr(cx, r_expr, v.shape, is_slot_frame, &mut get_or_add_var, &mut base_guards)
                    }) else {
                        if trace {
                            eprintln!("robigo-jit: loop {head}..={end} reject BcAssign mat2 row idx at pc={pc}");
                        }
                        return Err(RejectReason::SubassignOrSubset);
                    };
                    // SAFETY: `c_expr` is a live expression in the plan.
                    let Some(ce) = (unsafe {
                        parse_scalar_expr(cx, c_expr, v.shape, is_slot_frame, &mut get_or_add_var, &mut base_guards)
                    }) else {
                        if trace {
                            eprintln!("robigo-jit: loop {head}..={end} reject BcAssign mat2 col idx at pc={pc}");
                        }
                        return Err(RejectReason::SubassignOrSubset);
                    };
                    subassigns.insert(pc, SubassignInfo { target_var, idx: SubassignIdx::Mat2(re, ce), sub2: false });
                    reg_getfun[ins.a as usize] = None;
                    reg_var[ins.a as usize] = None;
                } else {
                    if trace {
                        eprintln!("robigo-jit: loop {head}..={end} reject BcAssign plan at pc={pc}");
                    }
                    return Err(RejectReason::SubassignOrSubset);
                }
            }
            Op::CallBuiltin => {
                if ins.fl & F_NAMES != 0 {
                    return Err(RejectReason::UnsupportedBuiltin);
                }
                // SAFETY: primitive constant of the code object.
                let fun = unsafe { v.k(ins.f) };
                // SAFETY: `fun` is a live primitive in `v`.
                let name = unsafe { crate::prims::def(cx, fun) }.name;
                let kind = LoopBuiltin::parse(name, ins.c).ok_or(RejectReason::UnsupportedBuiltin)?;
                if matches!(
                    kind,
                    LoopBuiltin::Colon | LoopBuiltin::SeqLen | LoopBuiltin::SeqAlong | LoopBuiltin::SeqInt1
                ) {
                    has_seq = true;
                }
                builtins.insert(pc, kind);
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            Op::GetFun => {
                reg_var[ins.a as usize] = None;
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                // Guarded inline base closures (`bitw*` and `seq`, `#486`).
                // SAFETY: `sym` is immortal, `rho` is rooted.
                let fun_opt = unsafe { cx.fun_lookup_raw(sym, rho) };
                if let Some(fun) = fun_opt
                    // SAFETY: `fun` is a live function object.
                    && unsafe { fun.typ() == CLOSXP && fun.extra() & extra::closure::DEBUG_BITS == 0 }
                    && base_guard_ok(cx, sym, rho)
                {
                    if let Some(bop) = parse_base_bitw(cx, sym) {
                        if !base_guards.contains(&sym) {
                            base_guards.push(sym);
                        }
                        let tgt = GetFunTarget::BaseBitw(bop, sym);
                        getfun_map.insert(pc, tgt);
                        reg_getfun[ins.a as usize] = Some(tgt);
                        continue;
                    }
                    // SAFETY: `sym` is immortal.
                    if unsafe { Ref::from_sexp(sym, cx) }.as_sym().is_some_and(|s| s.name(cx).bytes() == b"seq")
                        // SAFETY: `rho` is a live environment of `cx`.
                        && crate::intrinsic::seq_s3_clean_in(cx, unsafe { Ref::from_sexp(rho, cx) })
                    {
                        if !base_guards.contains(&sym) {
                            base_guards.push(sym);
                        }
                        needs_seq_s3_guard = true;
                        let tgt = GetFunTarget::BaseSeq(sym);
                        getfun_map.insert(pc, tgt);
                        reg_getfun[ins.a as usize] = Some(tgt);
                        continue;
                    }
                }
                if !allow_closures {
                    return Err(RejectReason::CallTarget);
                }
                let st = crate::prims::state(cx);
                if st.materialize.get() || st.forced == Some(Profile::Eval) || st.jit.get().disable_bytecode {
                    return Err(RejectReason::CallTarget);
                }
                let fun = fun_opt.ok_or(RejectReason::CallTarget)?;
                // SAFETY: `fun` is a live function object.
                let (code, code_stamp) = unsafe {
                    if fun.typ() != CLOSXP || fun.extra() & extra::closure::DEBUG_BITS != 0 {
                        return Err(RejectReason::CallTarget);
                    }
                    let c = fun.aux();
                    let profile = if crate::jit::compiled(fun) || st.forced == Some(Profile::Bc) {
                        Profile::Bc
                    } else {
                        // The next call may switch to bytecode. Its entry
                        // guard must decline this specialization without
                        // permanently rejecting the loop site.
                        Profile::Eval
                    };
                    if !crate::code::is_closure_code(cx, c, profile, fun.car()) {
                        return Err(RejectReason::CallTarget);
                    }
                    (c, crate::code::stamp(c))
                };
                let ci = callees.len();
                callees.push(CalleePlan {
                    eval: None,
                    sym,
                    fun,
                    code,
                    code_stamp,
                    nargs: 0,
                    arg_types: [JType::Real; MAX_ARGS],
                    ret_ty: JType::Real,
                    lgl_fresh: false,
                    self_sym: None,
                    guard_syms: Vec::new(),
                });
                let tgt = GetFunTarget::PureCallee(ci);
                getfun_map.insert(pc, tgt);
                reg_getfun[ins.a as usize] = Some(tgt);
            }
            Op::Call => {
                let target = reg_getfun[ins.b as usize].ok_or(RejectReason::CallTarget)?;
                // SAFETY: call constant.
                let call = unsafe { v.k(ins.e) };
                let nil = cx.nil().sexp();
                match target {
                    GetFunTarget::PureCallee(ci) => {
                        // SAFETY: a live closure and a live `LANGSXP` constant.
                        let args = unsafe { super::closures::match_pure_args(cx, callees[ci].fun, call) }
                            .ok_or(RejectReason::CallTarget)?;
                        let mut exprs = Vec::with_capacity(args.len());
                        for a in args {
                            // SAFETY: a live argument of `call`, or a scalar constant.
                            let e = unsafe {
                                parse_scalar_expr(cx, a, v.shape, is_slot_frame, &mut get_or_add_var, &mut base_guards)
                            }
                            .ok_or(RejectReason::CallTarget)?;
                            exprs.push(e);
                        }
                        if exprs.is_empty() {
                            return Err(RejectReason::CallTarget);
                        }
                        pending_calls.push((pc, ci, exprs));
                    }
                    GetFunTarget::BaseBitw(bop, _sym) => {
                        let need = if bop == BitwOp::Not { 1 } else { 2 };
                        // SAFETY: `call` is a live `LANGSXP` constant.
                        let mut a = unsafe { call.cdr() };
                        let mut exprs = Vec::with_capacity(need);
                        while a != nil {
                            // SAFETY: `a` is a live pairlist node in `call`.
                            if unsafe { a.typ() != LISTSXP || a.tag() != nil } || exprs.len() >= need {
                                return Err(RejectReason::CallTarget);
                            }
                            // SAFETY: `a.car()` is a live argument expression in `call`.
                            let e = unsafe {
                                parse_scalar_expr(
                                    cx,
                                    a.car(),
                                    v.shape,
                                    is_slot_frame,
                                    &mut get_or_add_var,
                                    &mut base_guards,
                                )
                            }
                            .ok_or(RejectReason::CallTarget)?;
                            exprs.push(e);
                            // SAFETY: `a` is a live pairlist node.
                            a = unsafe { a.cdr() };
                        }
                        if exprs.len() != need {
                            return Err(RejectReason::CallTarget);
                        }
                        pending_special_calls.push((pc, LoopSpecialCall::Bitw { op: bop, args: exprs }));
                    }
                    GetFunTarget::BaseSeq(_sym) => {
                        // SAFETY: `call` is a live `LANGSXP` constant.
                        let a1 = unsafe { call.cdr() };
                        // SAFETY: `a1` is nil or a live pairlist node.
                        if a1 == nil || unsafe { a1.typ() != LISTSXP || a1.cdr() != nil } {
                            return Err(RejectReason::CallTarget);
                        }
                        // SAFETY: `a1.tag()` and `a1.car()` are live AST nodes.
                        let (tag, arg_expr) = unsafe { (a1.tag(), a1.car()) };
                        let seq_arg = if tag == nil {
                            // SAFETY: `arg_expr` is a live AST node.
                            let e = unsafe {
                                parse_scalar_expr(
                                    cx,
                                    arg_expr,
                                    v.shape,
                                    is_slot_frame,
                                    &mut get_or_add_var,
                                    &mut base_guards,
                                )
                            }
                            .ok_or(RejectReason::CallTarget)?;
                            SeqCallArg::LenScalar(e)
                        } else {
                            // SAFETY: `tag` is an immortal symbol or non-sym.
                            let tbytes = unsafe { Ref::from_sexp(tag, cx) }
                                .as_sym()
                                .map(|s| s.name(cx).bytes())
                                .ok_or(RejectReason::CallTarget)?;
                            match tbytes {
                                b"length" | b"length.out" => {
                                    // SAFETY: `arg_expr` is a live AST node.
                                    let e = unsafe {
                                        parse_scalar_expr(
                                            cx,
                                            arg_expr,
                                            v.shape,
                                            is_slot_frame,
                                            &mut get_or_add_var,
                                            &mut base_guards,
                                        )
                                    }
                                    .ok_or(RejectReason::CallTarget)?;
                                    SeqCallArg::LenScalar(e)
                                }
                                b"along.with" | b"along" => {
                                    // SAFETY: `arg_expr` is a live AST node.
                                    if unsafe { arg_expr.typ() != SYMSXP } {
                                        return Err(RejectReason::CallTarget);
                                    }
                                    let vslot = if is_slot_frame {
                                        find_slot_in_shape(v.shape, arg_expr).unwrap_or(0)
                                    } else {
                                        0
                                    };
                                    let vi =
                                        get_or_add_var(arg_expr, vslot, false, true).ok_or(RejectReason::CallTarget)?;
                                    SeqCallArg::AlongVar(vi)
                                }
                                _ => return Err(RejectReason::CallTarget),
                            }
                        };
                        has_seq = true;
                        pending_special_calls.push((pc, LoopSpecialCall::Seq(seq_arg)));
                    }
                }
                reg_getfun[ins.a as usize] = None;
                reg_var[ins.a as usize] = None;
            }
            _ => {
                if trace {
                    eprintln!("robigo-jit: loop {head}..={end} reject op={:?} at pc={pc}", ins.op);
                }
                return Err(RejectReason::UnsupportedOp);
            }
        }
    }

    // Check that no `BaseGuard` fails right now.
    for &sym in &base_guards {
        if !base_guard_ok(cx, sym, rho) {
            return Err(RejectReason::GuardFailed);
        }
    }

    // Mark `Op::SetVar2` targets as `super_assign`; reject if mixed with local `SetVar`.
    for idx in super_vars {
        if vars[idx].written && !vars[idx].super_assign {
            return Err(RejectReason::UnsupportedType);
        }
        vars[idx].written = true;
        vars[idx].super_assign = true;
    }
    // Mark `<<-` subassign targets as `super_assign` (in-place vector write; not scalar `written`).
    // Reject if mixed with local `SetVar` or local subassignment for the same target variable.
    for &idx in &super_subassign_vars {
        if vars[idx].written || local_subassign_vars.contains(&idx) {
            return Err(RejectReason::UnsupportedType);
        }
        vars[idx].super_assign = true;
    }
    for (vi, vs) in vars.iter_mut().enumerate() {
        vs.stored = vs.written || local_subassign_vars.contains(&vi) || super_subassign_vars.contains(&vi);
    }

    // Pass 2: determine every variable's runtime `JType` and assign buffer indices.
    // Probe non-inner-for variables first so inner `for (j in cols)` over a `VecVar`
    // can derive its element type from `cols`.
    for (vi, vs) in vars.iter_mut().enumerate() {
        if fors.iter().any(|f| f.is_inner && f.var_idx == vi) {
            continue;
        }
        let mut for_ty: Option<JType> = None;
        for f in &fors {
            if !f.is_inner && f.var_idx == vi {
                if let Some(prev) = for_ty
                    && prev != f.elem_ty
                {
                    return Err(RejectReason::UnsupportedType);
                }
                for_ty = Some(f.elem_ty);
            }
        }
        let ty = if let Some(ft) = for_ty {
            ft
        } else {
            // SAFETY: `rho` and `v.shape` are live; `vs.sym` is immortal.
            match unsafe { probe_var_type(cx, rho, v.shape, vs.sym, vs.slot, is_slot_frame) } {
                Some((t, fl)) => {
                    // Only retain `VF_FRESH_LGL` when the loop reads the entry binding
                    // (`run_compiled_loop` skips entry checks when `!vs.needs_entry`).
                    vs.flags = if vs.needs_entry { fl } else { fl & !VF_FRESH_LGL };
                    t
                }
                None => {
                    if trace {
                        eprintln!("robigo-jit: loop {head}..={end} reject var slot={}", vs.slot);
                    }
                    return Err(RejectReason::UnsupportedType);
                }
            }
        };
        vs.ty = ty;
    }

    // Resolve inner `for (j in cols)` element types from `cols`'s probed vector type.
    for f in &mut fors {
        if let Some(svi) = f.src_var {
            // Reject if the iterated sequence variable is modified inside the loop
            // (preserving GNU R's COW snapshot semantics on `for (j in cols)`).
            if vars[svi].written || local_subassign_vars.contains(&svi) || super_subassign_vars.contains(&svi) {
                return Err(RejectReason::UnsupportedType);
            }
            f.elem_ty = match vars[svi].ty {
                JType::VecInt | JType::CompactInt | JType::MatInt => JType::Int,
                JType::VecReal | JType::CompactReal | JType::MatReal => JType::Real,
                _ => return Err(RejectReason::UnsupportedType),
            };
        }
    }

    let mut n_scalars = 0usize;
    let mut n_vecs = 0usize;
    let mut has_complex = false;
    for (vi, vs) in vars.iter_mut().enumerate() {
        if fors.iter().any(|f| f.is_inner && f.var_idx == vi) {
            let mut for_ty: Option<JType> = None;
            for f in &fors {
                if f.var_idx == vi {
                    if let Some(prev) = for_ty
                        && prev != f.elem_ty
                    {
                        return Err(RejectReason::UnsupportedType);
                    }
                    for_ty = Some(f.elem_ty);
                }
            }
            vs.ty = for_ty.ok_or(RejectReason::UnsupportedType)?;
        }
        let ty = vs.ty;
        if ty == JType::Complex {
            has_complex = true;
        }
        if ty.is_loop_scalar() {
            vs.buf_idx = n_scalars;
            n_scalars += ty.scalar_slots();
        } else {
            vs.buf_idx = n_vecs;
            n_vecs += 1;
        }
    }

    let mut preserves_name = false;
    for &vs in &vars {
        if vs.named() && vs.ty.is_scalar() {
            if !named_sum(v, head, end, vs) {
                return Err(RejectReason::UnsupportedType);
            }
            preserves_name = true;
        }
    }

    for sa in subassigns.values() {
        if !vars[sa.target_var].ty.is_vector() {
            return Err(RejectReason::SubassignOrSubset);
        }
        let idx_ok = match &sa.idx {
            SubassignIdx::Scalar(e) => matches!(e.ty(&vars), Some(JType::Int | JType::Real)),
            SubassignIdx::Colon(e1, e2) | SubassignIdx::Mat2(e1, e2) => {
                matches!(e1.ty(&vars), Some(JType::Int | JType::Real))
                    && matches!(e2.ty(&vars), Some(JType::Int | JType::Real))
            }
        };
        if !idx_ok {
            return Err(RejectReason::SubassignOrSubset);
        }
    }

    // Pass 2.5: specialize each direct pure-closure `Op::Call` against resolved argument types.
    let mut calls: HashMap<usize, LoopCallInfo> = HashMap::new();
    for (call_pc, ci, exprs) in pending_calls {
        let nargs = exprs.len();
        let mut arg_types = [JType::Real; MAX_ARGS];
        for (k, ex) in exprs.iter().enumerate() {
            let t = ex.ty(&vars).ok_or(RejectReason::CallTarget)?;
            arg_types[k] = t;
        }
        let c = &mut callees[ci];
        // S7: reject direct calls whose lookup symbol is written inside the loop.
        if vars.iter().any(|vs| vs.sym == c.sym && vs.written) {
            return Err(RejectReason::CallTarget);
        }
        if c.nargs != 0 && (c.nargs != nargs || c.arg_types != arg_types) {
            return Err(RejectReason::CallTarget);
        }
        // SAFETY: `c.fun` and `c.code` are live objects of this isolate.
        let probe = unsafe {
            if View::of(c.code).profile == Profile::Eval {
                let (leaf, probe) =
                    super::closures::probe_eval_leaf(cx, c.fun, nargs, &arg_types).ok_or(RejectReason::CallTarget)?;
                c.eval = Some(leaf);
                probe
            } else {
                super::closures::probe_pure_callee(cx, c.fun, c.code, nargs, &arg_types)
                    .ok_or(RejectReason::CallTarget)?
            }
        };
        fn callee_writes_conflict(
            vars: &[VarSpec],
            self_sym: Option<Sexp>,
            guard_syms: &[Sexp],
            free_scalars: &[FreeScalarGuard],
            sub_callees: &[SubCalleeGuard],
        ) -> bool {
            let sym_written = |s: Sexp| vars.iter().any(|vs| vs.sym == s && vs.written);
            if self_sym.is_some_and(sym_written)
                || guard_syms.iter().any(|&gs| sym_written(gs))
                || free_scalars.iter().any(|fg| sym_written(fg.sym))
            {
                return true;
            }
            sub_callees.iter().any(|sc| {
                sym_written(sc.sym)
                    || callee_writes_conflict(vars, sc.self_sym, &sc.guard_syms, &sc.free_scalars, &sc.sub_callees)
            })
        }
        if callee_writes_conflict(&vars, probe.self_sym, &probe.guard_syms, &probe.free_scalars, &probe.sub_callees) {
            return Err(RejectReason::CallTarget);
        }
        // SAFETY: `c.fun.tag()` is `c.fun`'s live enclosure.
        let cloenv = unsafe { c.fun.tag() };
        // SAFETY: `cloenv` is live.
        if !unsafe {
            super::closures::closure_guards_ok(cx, cloenv, &probe.guard_syms, &probe.free_scalars, &probe.sub_callees)
        } {
            return Err(RejectReason::GuardFailed);
        }
        c.nargs = nargs;
        c.arg_types = arg_types;
        c.ret_ty = probe.ret_ty;
        c.lgl_fresh = probe.lgl_fresh;
        c.self_sym = probe.self_sym;
        c.guard_syms = probe.guard_syms;
        calls.insert(call_pc, LoopCallInfo { callee_idx: ci, args: exprs });
    }
    // Reject any `Op::GetFun` whose callee was never called with a valid `Op::Call`.
    if callees.iter().any(|c| c.nargs == 0) {
        return Err(RejectReason::CallTarget);
    }

    // Pass 2.5b: validate inline-lowered `bitw*` and `seq` calls.
    let mut special_calls: HashMap<usize, LoopSpecialCall> = HashMap::new();
    for (call_pc, sc) in pending_special_calls {
        match &sc {
            LoopSpecialCall::Bitw { op, args } => {
                if !matches!(args[0].ty(&vars), Some(JType::Int | JType::Real)) {
                    return Err(RejectReason::CallTarget);
                }
                match op {
                    BitwOp::Not => {}
                    BitwOp::And | BitwOp::Or | BitwOp::Xor => {
                        if !matches!(args[1].ty(&vars), Some(JType::Int | JType::Real)) {
                            return Err(RejectReason::CallTarget);
                        }
                    }
                    BitwOp::ShiftL | BitwOp::ShiftR => {
                        if !matches!(args[1].ty(&vars), Some(JType::Int | JType::Real | JType::Lgl)) {
                            return Err(RejectReason::CallTarget);
                        }
                    }
                }
            }
            LoopSpecialCall::Seq(SeqCallArg::LenScalar(e)) => {
                if !matches!(e.ty(&vars), Some(JType::Int | JType::Real)) {
                    return Err(RejectReason::CallTarget);
                }
            }
            LoopSpecialCall::Seq(SeqCallArg::AlongVar(vi)) => {
                let ty = vars[*vi].ty;
                if !(ty.is_vector() || ty.is_loop_scalar()) {
                    return Err(RejectReason::CallTarget);
                }
            }
        }
        special_calls.insert(call_pc, sc);
    }

    // Pass 3: abstractly infer register types across `head..=end` (fixed-point).
    let mut reg_in: Vec<Option<Vec<Option<RegValKind>>>> = vec![None; len];
    let mut reg_after: Vec<Option<Vec<Option<RegValKind>>>> = vec![None; len];
    let mut exit_reg_types: HashMap<usize, Vec<Option<RegValKind>>> = HashMap::new();
    reg_in[0] = Some(vec![None; v.nregs]);
    let mut work = vec![0usize];
    let mut in_work = vec![false; len];
    in_work[0] = true;

    let infer_res: Option<()> = (|| {
        while let Some(rel) = work.pop() {
            in_work[rel] = false;
            if cold_exit[rel] {
                continue;
            }
            let pc = head + rel;
            let mut state = reg_in[rel].clone().unwrap();
            // SAFETY: `pc <= end < v.nins`.
            let ins = unsafe { v.at(pc) };

            let mut push_succ = |tgt: usize,
                                 st: &Vec<Option<RegValKind>>,
                                 work: &mut Vec<usize>,
                                 in_work: &mut Vec<bool>,
                                 reg_in: &mut Vec<Option<Vec<Option<RegValKind>>>>|
             -> Option<()> {
                if tgt < head || tgt > end {
                    if st.iter().any(|rk| matches!(rk, Some(RegValKind::WidenedScalar { .. }))) {
                        return None;
                    }
                    match exit_reg_types.get_mut(&tgt) {
                        None => {
                            exit_reg_types.insert(tgt, st.clone());
                        }
                        Some(existing) => {
                            for k in 0..existing.len() {
                                if existing[k] != st[k] {
                                    if existing[k].is_some() && st[k].is_some() {
                                        return None;
                                    }
                                    if existing[k].is_some() && st[k].is_none() {
                                        existing[k] = None;
                                    }
                                }
                            }
                        }
                    }
                    return Some(());
                }
                let r = tgt - head;
                if cold_exit[r] && st.iter().any(|rk| matches!(rk, Some(RegValKind::WidenedScalar { .. }))) {
                    return None;
                }
                match &mut reg_in[r] {
                    None => {
                        reg_in[r] = Some(st.clone());
                        if !in_work[r] {
                            in_work[r] = true;
                            work.push(r);
                        }
                    }
                    Some(existing) => {
                        let mut changed = false;
                        for k in 0..existing.len() {
                            if existing[k] != st[k] {
                                if let (Some(ek), Some(sk)) = (existing[k], st[k])
                                    && let (Some((t1, _, l1)), Some((t2, _, l2))) =
                                        (ek.simple_scalar(), sk.simple_scalar())
                                {
                                    let wt =
                                        if t1 == JType::Real || t2 == JType::Real { JType::Real } else { JType::Int };
                                    let joined = Some(RegValKind::WidenedScalar { ty: wt, has_lgl: l1 || l2 });
                                    if existing[k] != joined {
                                        existing[k] = joined;
                                        changed = true;
                                    }
                                    continue;
                                }
                                // If a register is live on one path and dead on another (or holds
                                // `LdConst NULL`, which is commonly a dead loop-result value),
                                // drop it to `None` at internal joins; if two non-Nil value paths
                                // disagree on type, reject the loop.
                                if existing[k].is_some()
                                    && st[k].is_some()
                                    && existing[k] != Some(RegValKind::Nil)
                                    && st[k] != Some(RegValKind::Nil)
                                {
                                    return None;
                                }
                                if existing[k].is_some() {
                                    existing[k] = None;
                                    changed = true;
                                }
                            }
                        }
                        if changed && !in_work[r] {
                            in_work[r] = true;
                            work.push(r);
                        }
                    }
                }
                Some(())
            };

            let clear_bc = |st: &mut Vec<Option<RegValKind>>| {
                if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                    st[ins.b as usize] = None;
                }
                if ins.fl & F_CLR_C != 0 && ins.c != ins.a {
                    st[ins.c as usize] = None;
                }
            };

            match ins.op {
                Op::LdScalar => {
                    // SAFETY: plain scalar constant.
                    let k = unsafe { v.k(ins.e) };
                    // SAFETY: `k` is a live constant in `v`.
                    let ty = match unsafe { k.typ() } {
                        REALSXP => JType::Real,
                        INTSXP => JType::Int,
                        LGLSXP => JType::Lgl,
                        _ => return None,
                    };
                    state[ins.a as usize] = Some(RegValKind::Scalar(ty));
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::LdConst => {
                    // SAFETY: constant.
                    let k = unsafe { v.k(ins.e) };
                    if k == cx.nil().sexp() {
                        state[ins.a as usize] = Some(RegValKind::Nil);
                    // SAFETY: `k` is a live constant in `v`.
                    } else if unsafe { compact_intseq_const(k).is_some() } {
                        state[ins.a as usize] = Some(RegValKind::Seq);
                    // SAFETY: `k` is a live constant in `v`.
                    } else if unsafe { plain_complex(k) } {
                        has_complex = true;
                        state[ins.a as usize] = Some(RegValKind::Scalar(JType::Complex));
                    } else {
                        // SAFETY: `k` is a live constant in `v`.
                        let ty = match unsafe { k.typ() } {
                            REALSXP => JType::Real,
                            INTSXP => JType::Int,
                            LGLSXP => JType::Lgl,
                            _ => return None,
                        };
                        state[ins.a as usize] = Some(RegValKind::Scalar(ty));
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::GetVar | Op::GetVarMissOk => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if !is_slot_frame {
                        0
                    } else if ins.op == Op::GetVar {
                        ins.f
                    } else {
                        find_slot_in_shape(v.shape, sym).unwrap_or(0)
                    };
                    let vi = *var_map.get(&(sym, slot))?;
                    let ty = vars[vi].ty;
                    state[ins.a as usize] =
                        Some(if ty.is_loop_scalar() { RegValKind::Scalar(ty) } else { RegValKind::VecVar(vi) });
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::SetVar => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if is_slot_frame { ins.f } else { 0 };
                    let vi = *var_map.get(&(sym, slot))?;
                    let vty = vars[vi].ty;
                    match state[ins.a as usize] {
                        Some(RegValKind::Scalar(rty)) => {
                            if rty != vty {
                                return None;
                            }
                        }
                        Some(RegValKind::VecVar(src_vi)) => {
                            if vars[vi].named() || vars[src_vi].named() {
                                return None;
                            }
                            let sty = vars[src_vi].ty;
                            let ok = matches!(
                                (vty, sty),
                                (JType::VecReal, JType::VecReal | JType::CompactReal)
                                    | (JType::VecInt, JType::VecInt | JType::CompactInt)
                                    | (JType::VecLgl, JType::VecLgl)
                            );
                            if !ok {
                                return None;
                            }
                            // Reject if any other live register already captured `vi` (e.g.
                            // `x[[{ x <- y; 1L }]]`): overwriting `vi` in place would clobber it.
                            if state.iter().enumerate().any(|(r, rk)| {
                                r != ins.a as usize
                                    && matches!(rk, Some(RegValKind::VecVar(v) | RegValKind::Slice(v)) if *v == vi)
                            }) {
                                return None;
                            }
                            vars[vi].needs_entry = true;
                        }
                        _ => return None,
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::SetVar2 => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let vi = *var_map.get(&(sym, 0))?;
                    let vty = vars[vi].ty;
                    let rty = match state[ins.a as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => return None,
                    };
                    if rty != vty {
                        return None;
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::Arith => {
                    let rb = state[ins.b as usize]?;
                    let rc = state[ins.c as usize]?;
                    let tb = rb.scalar_ty()?;
                    let tc = rc.scalar_ty()?;
                    let wb = matches!(rb, RegValKind::WidenedScalar { .. });
                    let wc = matches!(rc, RegValKind::WidenedScalar { .. });
                    let op = ins.g as u8;
                    let res = if tb == JType::Complex || tc == JType::Complex {
                        if !matches!(op, PLUSOP | MINUSOP | TIMESOP) {
                            return None;
                        }
                        has_complex = true;
                        JType::Complex
                    } else {
                        if (wb && tb == JType::Real && tc != JType::Real && !matches!(op, DIVOP | POWOP))
                            || (wc && tc == JType::Real && tb != JType::Real && !matches!(op, DIVOP | POWOP))
                        {
                            return None;
                        }
                        arith_result_type(op, tb, tc)
                    };
                    state[ins.a as usize] = Some(RegValKind::Scalar(res));
                    clear_bc(&mut state);
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::Arith1 => {
                    let rb = state[ins.b as usize]?;
                    let tb = rb.scalar_ty()?;
                    let wb = matches!(rb, RegValKind::WidenedScalar { .. });
                    let out = if tb == JType::Complex {
                        has_complex = true;
                        RegValKind::Scalar(JType::Complex)
                    } else if tb == JType::Real {
                        if wb {
                            RegValKind::WidenedScalar { ty: JType::Real, has_lgl: false }
                        } else {
                            RegValKind::Scalar(JType::Real)
                        }
                    } else {
                        RegValKind::Scalar(JType::Int)
                    };
                    state[ins.a as usize] = Some(out);
                    clear_bc(&mut state);
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::Math1 => {
                    state[ins.b as usize].and_then(RegValKind::simple_scalar)?;
                    if ins.c == 2 {
                        state[(ins.b + 1) as usize].and_then(RegValKind::simple_scalar)?;
                    }
                    for r in ins.b..ins.b + ins.c {
                        state[r as usize] = None;
                    }
                    state[ins.a as usize] = Some(RegValKind::Scalar(JType::Real));
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::Relop | Op::Logic => {
                    state[ins.b as usize].and_then(RegValKind::simple_scalar)?;
                    state[ins.c as usize].and_then(RegValKind::simple_scalar)?;
                    state[ins.a as usize] = Some(RegValKind::Scalar(JType::Lgl));
                    clear_bc(&mut state);
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::Not => {
                    state[ins.b as usize].and_then(RegValKind::simple_scalar)?;
                    state[ins.a as usize] = Some(RegValKind::Scalar(JType::Lgl));
                    clear_bc(&mut state);
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::AndOr1 => {
                    state[ins.b as usize].and_then(RegValKind::simple_scalar)?;
                    state[ins.a as usize] = Some(RegValKind::Scalar(JType::Lgl));
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    push_succ(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::AndOr2 => {
                    state[ins.b as usize].and_then(RegValKind::simple_scalar)?;
                    state[ins.a as usize] = Some(RegValKind::Scalar(JType::Lgl));
                    if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                        state[ins.b as usize] = None;
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::BrFalse => {
                    state[ins.b as usize].and_then(RegValKind::simple_scalar)?;
                    if ins.fl & F_CLR_B != 0 {
                        state[ins.b as usize] = None;
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    push_succ(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::Jmp | Op::BackJmp => {
                    reg_after[rel] = Some(state.clone());
                    push_succ(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::ForPrep => {
                    let fidx = *for_map.get(&ins.a)?;
                    match (fors[fidx].src_var, state[ins.a as usize]) {
                        (None, Some(RegValKind::Seq)) => {}
                        (Some(svi), Some(RegValKind::VecVar(vi))) if svi == vi => {}
                        _ => return None,
                    }
                    state[ins.a as usize] = None;
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::ForStep => {
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    push_succ(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::ForDone => {
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::StartSubset => {
                    if !matches!(state[ins.b as usize], Some(RegValKind::VecVar(_))) {
                        return None;
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::DfltSubset => {
                    let vi = match state[ins.b as usize] {
                        Some(RegValKind::VecVar(vi)) => vi,
                        _ => return None,
                    };
                    // `[[` drops names. Scalar `[` and range slices retain them.
                    if vars[vi].named() && ins.g != 2 && !preserves_name {
                        return None;
                    }
                    let is_num_idx = |rk: Option<RegValKind>| {
                        matches!(
                            rk,
                            Some(
                                RegValKind::Scalar(JType::Int | JType::Real)
                                    | RegValKind::WidenedScalar { ty: JType::Int | JType::Real, has_lgl: false }
                            )
                        )
                    };
                    if ins.c == 3 {
                        // 2D matrix indexing: `m[i, j]` or `m[[i, j]]`.
                        if !is_num_idx(state[(ins.b + 1) as usize]) || !is_num_idx(state[(ins.b + 2) as usize]) {
                            return None;
                        }
                        let elem = match vars[vi].ty {
                            JType::MatReal => JType::Real,
                            JType::MatInt => JType::Int,
                            JType::MatLgl => JType::Lgl,
                            _ => return None,
                        };
                        state[ins.b as usize] = None;
                        state[(ins.b + 1) as usize] = None;
                        state[(ins.b + 2) as usize] = None;
                        state[ins.a as usize] = Some(RegValKind::Scalar(elem));
                    } else if matches!(state[(ins.b + 1) as usize], Some(RegValKind::Seq)) {
                        // 1D range subset `x[a:b]` for `[` (virtual slice consumed by `BcAssign`).
                        if ins.g != 1 || !matches!(vars[vi].ty, JType::VecReal | JType::VecInt | JType::VecLgl) {
                            return None;
                        }
                        state[ins.b as usize] = None;
                        state[(ins.b + 1) as usize] = None;
                        state[ins.a as usize] = Some(RegValKind::Slice(vi));
                    } else {
                        if !is_num_idx(state[(ins.b + 1) as usize]) {
                            return None;
                        }
                        let elem = match vars[vi].ty {
                            JType::VecReal | JType::CompactReal | JType::MatReal => JType::Real,
                            JType::VecInt | JType::CompactInt | JType::MatInt => JType::Int,
                            JType::VecLgl | JType::MatLgl => JType::Lgl,
                            JType::VecList if ins.g == 2 => {
                                if let Some(&prev) = list_reads.get(&pc) {
                                    prev
                                } else {
                                    // SAFETY: `rho`, `v.shape`, and `vars[vi].sym` are live.
                                    let t = unsafe {
                                        probe_list_elem_type(
                                            cx,
                                            rho,
                                            v.shape,
                                            vars[vi].sym,
                                            vars[vi].slot,
                                            is_slot_frame,
                                        )
                                    }?;
                                    list_reads.insert(pc, t);
                                    t
                                }
                            }
                            _ => return None,
                        };
                        state[ins.b as usize] = None;
                        state[(ins.b + 1) as usize] = None;
                        state[ins.a as usize] = Some(RegValKind::Scalar(elem));
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::BcAssign => {
                    let sa = subassigns.get(&pc)?;
                    let vty = vars[sa.target_var].ty;
                    // Reject if any other live register (outside `ins.b`) already captured
                    // `sa.target_var` (e.g. `z <- x[[{ x[[1L]] <- i; 1L }]]`), because
                    // mutating in place would clobber the value that register must retain.
                    if state.iter().enumerate().any(|(r, rk)| {
                        r != ins.b as usize
                            && matches!(rk, Some(RegValKind::VecVar(v) | RegValKind::Slice(v)) if *v == sa.target_var)
                    }) {
                        return None;
                    }
                    match &sa.idx {
                        SubassignIdx::Scalar(e) => {
                            if !matches!(e.ty(&vars), Some(JType::Int | JType::Real)) {
                                return None;
                            }
                            let rhs_rk = state[ins.b as usize]?;
                            let (rhs_ty, rhs_widened, _) = rhs_rk.simple_scalar()?;
                            let ok = matches!(
                                (vty, rhs_ty, rhs_widened),
                                (JType::VecReal | JType::MatReal, JType::Real | JType::Int | JType::Lgl, _)
                                    | (JType::VecInt | JType::MatInt, JType::Int | JType::Lgl, _)
                                    | (JType::VecLgl | JType::MatLgl, JType::Lgl, false)
                                    | (JType::VecList, JType::Real | JType::Int | JType::Lgl, false)
                            ) && (vty != JType::VecList || sa.sub2);
                            if !ok {
                                return None;
                            }
                            state[ins.b as usize] = None;
                            state[ins.a as usize] = Some(rhs_rk);
                        }
                        SubassignIdx::Colon(e1, e2) => {
                            if !matches!(e1.ty(&vars), Some(JType::Int | JType::Real))
                                || !matches!(e2.ty(&vars), Some(JType::Int | JType::Real))
                            {
                                return None;
                            }
                            let src_vi = match state[ins.b as usize] {
                                Some(RegValKind::Slice(vi)) => vi,
                                _ => return None,
                            };
                            if !matches!(vty, JType::VecReal | JType::VecInt | JType::VecLgl) || vars[src_vi].ty != vty
                            {
                                return None;
                            }
                            state[ins.b as usize] = None;
                            state[ins.a as usize] = None;
                        }
                        SubassignIdx::Mat2(re, ce) => {
                            if !matches!(re.ty(&vars), Some(JType::Int | JType::Real))
                                || !matches!(ce.ty(&vars), Some(JType::Int | JType::Real))
                            {
                                return None;
                            }
                            let rhs_rk = state[ins.b as usize]?;
                            let (rhs_ty, rhs_widened, _) = rhs_rk.simple_scalar()?;
                            let ok = matches!(
                                (vty, rhs_ty, rhs_widened),
                                (JType::MatReal, JType::Real | JType::Int | JType::Lgl, _)
                                    | (JType::MatInt, JType::Int | JType::Lgl, _)
                                    | (JType::MatLgl, JType::Lgl, false)
                            );
                            if !ok {
                                return None;
                            }
                            state[ins.b as usize] = None;
                            state[ins.a as usize] = Some(rhs_rk);
                        }
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::CallBuiltin => {
                    let kind = *builtins.get(&pc)?;
                    match kind {
                        LoopBuiltin::Scalar(kind) => {
                            let (a, wa) = match state[ins.b as usize]? {
                                RegValKind::VecVar(_) if kind == ScalarBuiltin::Length => (JType::Int, false),
                                RegValKind::Scalar(JType::Complex) if kind == ScalarBuiltin::Abs => {
                                    (JType::Real, false)
                                }
                                rk => {
                                    let (t, w, _) = rk.simple_scalar()?;
                                    (t, w)
                                }
                            };
                            let (b, wb) = if ins.c == 2 {
                                let (t, w, _) = state[ins.b as usize + 1]?.simple_scalar()?;
                                (Some(t), w)
                            } else {
                                (None, false)
                            };
                            let out = match kind {
                                ScalarBuiltin::Abs if a == JType::Real && wa => {
                                    RegValKind::WidenedScalar { ty: JType::Real, has_lgl: false }
                                }
                                ScalarBuiltin::Min | ScalarBuiltin::Max => {
                                    if (wa && a == JType::Real && b != Some(JType::Real))
                                        || (wb && b == Some(JType::Real) && a != JType::Real)
                                    {
                                        return None;
                                    }
                                    RegValKind::Scalar(kind.result(a, b))
                                }
                                _ => RegValKind::Scalar(kind.result(a, b)),
                            };
                            state[ins.b as usize..(ins.b + ins.c) as usize].fill(None);
                            state[ins.a as usize] = Some(out);
                        }
                        LoopBuiltin::Colon => {
                            let is_num = |rk: Option<RegValKind>| {
                                matches!(
                                    rk,
                                    Some(
                                        RegValKind::Scalar(JType::Int | JType::Real)
                                            | RegValKind::WidenedScalar {
                                                ty: JType::Int | JType::Real,
                                                has_lgl: false
                                            }
                                    )
                                )
                            };
                            if !is_num(state[ins.b as usize]) || !is_num(state[(ins.b + 1) as usize]) {
                                return None;
                            }
                            state[ins.b as usize] = None;
                            state[(ins.b + 1) as usize] = None;
                            state[ins.a as usize] = Some(RegValKind::Seq);
                        }
                        LoopBuiltin::SeqLen | LoopBuiltin::SeqInt1 => {
                            if !matches!(
                                state[ins.b as usize],
                                Some(
                                    RegValKind::Scalar(JType::Int | JType::Real)
                                        | RegValKind::WidenedScalar { ty: JType::Int | JType::Real, has_lgl: false }
                                )
                            ) {
                                return None;
                            }
                            state[ins.b as usize] = None;
                            state[ins.a as usize] = Some(RegValKind::Seq);
                        }
                        LoopBuiltin::SeqAlong => {
                            if !matches!(
                                state[ins.b as usize],
                                Some(RegValKind::VecVar(_) | RegValKind::Scalar(_) | RegValKind::WidenedScalar { .. })
                            ) {
                                return None;
                            }
                            state[ins.b as usize] = None;
                            state[ins.a as usize] = Some(RegValKind::Seq);
                        }
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::GetFun => {
                    let tgt = *getfun_map.get(&pc)?;
                    state[ins.a as usize] = Some(match tgt {
                        GetFunTarget::PureCallee(ci) => RegValKind::Callee(ci),
                        GetFunTarget::BaseBitw(bop, sym) => RegValKind::BaseBitw(bop, sym),
                        GetFunTarget::BaseSeq(sym) => RegValKind::BaseSeq(sym),
                    });
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::Call => {
                    if let Some(sc) = special_calls.get(&pc) {
                        match sc {
                            LoopSpecialCall::Bitw { op, .. } => {
                                if !matches!(state[ins.b as usize], Some(RegValKind::BaseBitw(b, _)) if b == *op) {
                                    return None;
                                }
                                if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                                    state[ins.b as usize] = None;
                                }
                                state[ins.a as usize] = Some(RegValKind::Scalar(JType::Int));
                            }
                            LoopSpecialCall::Seq(_) => {
                                if !matches!(state[ins.b as usize], Some(RegValKind::BaseSeq(_))) {
                                    return None;
                                }
                                if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                                    state[ins.b as usize] = None;
                                }
                                state[ins.a as usize] = Some(RegValKind::Seq);
                            }
                        }
                    } else {
                        let lc = calls.get(&pc)?;
                        if state[ins.b as usize] != Some(RegValKind::Callee(lc.callee_idx)) {
                            return None;
                        }
                        if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                            state[ins.b as usize] = None;
                        }
                        state[ins.a as usize] = Some(RegValKind::Scalar(callees[lc.callee_idx].ret_ty));
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::Move => {
                    state[ins.a as usize] = state[ins.b as usize];
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::Clear => {
                    state[ins.a as usize] = None;
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::ClearRange => {
                    for r in ins.a..ins.b {
                        state[r as usize] = None;
                    }
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::BaseGuard | Op::SetVis | Op::Nop => {
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                Op::SpecialFn if ins.a == crate::ir::NO_REG => {
                    reg_after[rel] = Some(state.clone());
                    push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                }
                _ => return None,
            }
        }
        Some(())
    })();
    infer_res.ok_or(RejectReason::TypeInference)?;
    if reg_in[end - head].is_none() {
        return Err(RejectReason::TypeInference);
    }

    // Compute per-edge `i32 -> f64` register promotions where an `Int`/`Lgl`
    // register enters a `WidenedScalar { ty: Real, .. }` join block.
    let mut edge_promotes: HashMap<(usize, usize), Vec<Reg>> = HashMap::new();
    for rel in 0..len {
        if cold_exit[rel] || !can_reach_end[rel] {
            continue;
        }
        let Some(after) = &reg_after[rel] else { continue };
        let pc = head + rel;
        // SAFETY: `pc <= end < v.nins`.
        let ins = unsafe { v.at(pc) };
        let mut succs = [usize::MAX; 2];
        let mut nsucc = 0usize;
        match ins.op {
            Op::Jmp | Op::BackJmp => {
                succs[0] = ins.target();
                nsucc = 1;
            }
            Op::BrFalse | Op::ForStep | Op::AndOr1 => {
                succs[0] = pc + 1;
                succs[1] = ins.target();
                nsucc = 2;
            }
            Op::Return | Op::Ret => {}
            _ => {
                succs[0] = pc + 1;
                nsucc = 1;
            }
        }
        for &tgt in &succs[..nsucc] {
            if tgt < head || tgt > end {
                continue;
            }
            let Some(dst) = &reg_in[tgt - head] else { continue };
            let mut proms = Vec::new();
            for r in 0..v.nregs {
                if let (Some(srk), Some(RegValKind::WidenedScalar { ty: JType::Real, .. })) = (after[r], dst[r])
                    && matches!(srk.scalar_ty(), Some(JType::Int | JType::Lgl))
                {
                    proms.push(r as Reg);
                }
            }
            if !proms.is_empty() {
                edge_promotes.insert((pc, tgt), proms);
            }
        }
    }

    let reachable_final: Vec<bool> = can_reach_end.iter().enumerate().map(|(r, &c)| c && reg_in[r].is_some()).collect();
    let cold_exit_final: Vec<bool> = cold_exit.iter().enumerate().map(|(r, &c)| c && reg_in[r].is_some()).collect();
    let reg_types_before: Vec<Vec<Option<RegValKind>>> =
        reg_in.into_iter().map(|opt| opt.unwrap_or_else(|| vec![None; v.nregs])).collect();

    // SAFETY: `v` is a live verified `Profile::Bc` code object.
    let (reg_lgl_prov_before, exit_reg_lgl_prov) = unsafe {
        analyze_loop_lgl_prov(
            v,
            head,
            end,
            is_slot_frame,
            &mut vars,
            &var_map,
            &fors,
            &for_map,
            &subassigns,
            &builtins,
            &callees,
            &calls,
            &reg_types_before,
            &exit_reg_types,
            &reachable_final,
            &cold_exit_final,
        )
    }
    .ok_or(RejectReason::TypeInference)?;

    Ok(LoopPlan {
        head,
        end,
        vars,
        var_map,
        n_scalars,
        n_vecs,
        has_complex,
        needs_seq_s3_guard,
        fors,
        for_map,
        base_guards,
        subassigns,
        list_reads,
        builtins,
        callees,
        calls,
        special_calls,
        has_seq,
        reg_types_before,
        reg_lgl_prov_before,
        edge_promotes,
        exit_reg_types,
        exit_reg_lgl_prov,
        reachable: reachable_final,
        cold_exit: cold_exit_final,
    })
}

/// Forward dataflow over `head..=end` to determine GNU R logical provenance
/// (`Shared` vs `Fresh`) for every `JType::Lgl` variable, list-subassign RHS,
/// and deopt/exit register. Returns `None` if a written logical variable,
/// `VecList` element write, or live logical register has `Unknown` provenance.
///
/// # Safety
/// `v` is a live verified `Profile::Bc` code object.
#[allow(clippy::too_many_arguments)]
unsafe fn analyze_loop_lgl_prov(
    v: &View,
    head: usize,
    end: usize,
    is_slot_frame: bool,
    vars: &mut [VarSpec],
    // address-key: keys are immortal SYMSXP symbols scoped to non-allocating `analyze_loop`
    var_map: &HashMap<(Sexp, u16), usize>,
    fors: &[ForSpec],
    for_map: &HashMap<Reg, usize>,
    subassigns: &HashMap<usize, SubassignInfo>,
    builtins: &HashMap<usize, LoopBuiltin>,
    callees: &[CalleePlan],
    calls: &HashMap<usize, LoopCallInfo>,
    reg_types_before: &[Vec<Option<RegValKind>>],
    exit_reg_types: &HashMap<usize, Vec<Option<RegValKind>>>,
    reachable: &[bool],
    cold_exit: &[bool],
) -> Option<(Vec<Vec<LglProv>>, HashMap<usize, Vec<LglProv>>)> {
    let len = end - head + 1;
    let has_any_lgl = vars.iter().any(|vs| vs.ty == JType::Lgl)
        || reg_types_before
            .iter()
            .any(|row| row.iter().any(|rk| rk.and_then(RegValKind::scalar_ty) == Some(JType::Lgl)))
        || exit_reg_types
            .values()
            .any(|row| row.iter().any(|rk| rk.and_then(RegValKind::scalar_ty) == Some(JType::Lgl)));
    if !has_any_lgl {
        let reg_prov = vec![vec![LglProv::Shared; v.nregs]; len];
        let exit_prov = exit_reg_types.keys().map(|&k| (k, vec![LglProv::Shared; v.nregs])).collect();
        return Some((reg_prov, exit_prov));
    }

    let merge = |dst: &mut Option<LglProv>, src: LglProv| -> bool {
        let next = match *dst {
            None => src,
            Some(prev) => prev.join(src),
        };
        if *dst != Some(next) {
            *dst = Some(next);
            true
        } else {
            false
        }
    };

    // Separate each logical variable's entry provenance (guarded by `VF_FRESH_LGL` in
    // `run_compiled_loop`) from its in-loop write provenance (`write_prov`). Deferred
    // commits only run when `dirty[buf_idx] != 0`, so `vs.lgl_fresh` depends solely on
    // `write_prov`, while in-loop reads join `entry_prov` and `write_prov`.
    let entry_prov: Vec<Option<LglProv>> = vars
        .iter()
        .map(|vs| {
            if vs.ty == JType::Lgl && vs.needs_entry {
                Some(if vs.entry_lgl_fresh() { LglProv::Fresh } else { LglProv::Shared })
            } else {
                None
            }
        })
        .collect();
    let mut write_prov: Vec<Option<LglProv>> = vec![None; vars.len()];
    let mut reg_in: Vec<Option<Vec<Option<LglProv>>>> = vec![None; len];
    let mut exit_in: HashMap<usize, Vec<Option<LglProv>>> = HashMap::new();
    reg_in[0] = Some(vec![None; v.nregs]);

    let mut changed = true;
    while changed {
        changed = false;
        for rel in 0..len {
            if !reachable[rel] || cold_exit[rel] {
                continue;
            }
            let Some(mut st) = reg_in[rel].clone() else {
                continue;
            };
            let pc = head + rel;
            // SAFETY: `pc <= end < v.nins`.
            let ins = unsafe { v.at(pc) };
            let rtypes = &reg_types_before[rel];

            let clear_bc = |st: &mut Vec<Option<LglProv>>| {
                if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                    st[ins.b as usize] = None;
                }
                if ins.fl & F_CLR_C != 0 && ins.c != ins.a {
                    st[ins.c as usize] = None;
                }
            };

            let mut succs = [usize::MAX; 2];
            let mut nsucc = 0usize;
            match ins.op {
                Op::LdScalar | Op::LdConst => {
                    // SAFETY: valid constant pool index in `v`.
                    let k = unsafe { v.k(ins.e) };
                    // SAFETY: live constant in `v`.
                    st[ins.a as usize] = if unsafe { k.typ() } == LGLSXP { Some(LglProv::Shared) } else { None };
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::GetVar | Op::GetVarMissOk => {
                    // SAFETY: symbol constant in `v`.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if !is_slot_frame {
                        0
                    } else if ins.op == Op::GetVar {
                        ins.f
                    } else {
                        find_slot_in_shape(v.shape, sym).unwrap_or(0)
                    };
                    let p = var_map.get(&(sym, slot)).and_then(|&vi| {
                        if vars[vi].ty == JType::Lgl {
                            let combined = match (entry_prov[vi], write_prov[vi]) {
                                (Some(ep), Some(wp)) => ep.join(wp),
                                (Some(ep), None) => ep,
                                (None, Some(wp)) => wp,
                                (None, None) => LglProv::Unknown,
                            };
                            Some(combined)
                        } else {
                            None
                        }
                    });
                    st[ins.a as usize] = p;
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::SetVar | Op::SetVar2 => {
                    // SAFETY: symbol constant in `v`.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if ins.op == Op::SetVar && is_slot_frame { ins.f } else { 0 };
                    if let Some(&vi) = var_map.get(&(sym, slot))
                        && vars[vi].ty == JType::Lgl
                    {
                        let p = st[ins.a as usize].unwrap_or(LglProv::Unknown);
                        if merge(&mut write_prov[vi], p) {
                            changed = true;
                        }
                    }
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::ForStep => {
                    if let Some(&fi) = for_map.get(&ins.a) {
                        let fs = fors[fi];
                        if fs.elem_ty == JType::Lgl {
                            // R: eval.c:do_for allocates fresh LGLSXP(1).
                            if merge(&mut write_prov[fs.var_idx], LglProv::Fresh) {
                                changed = true;
                            }
                        }
                    }
                    succs[0] = pc + 1;
                    succs[1] = ins.target();
                    nsucc = 2;
                }
                Op::Relop => {
                    let rb = rtypes[ins.b as usize];
                    let rc = rtypes[ins.c as usize];
                    let is_exact_lgl = |rk: Option<RegValKind>| matches!(rk, Some(RegValKind::Scalar(JType::Lgl)));
                    let is_widened_lgl =
                        |rk: Option<RegValKind>| matches!(rk, Some(RegValKind::WidenedScalar { has_lgl: true, .. }));
                    let p = if is_exact_lgl(rb) || is_exact_lgl(rc) {
                        LglProv::Fresh
                    } else if is_widened_lgl(rb) || is_widened_lgl(rc) {
                        // Widened join merges Lgl (`allocVector` -> Fresh) and Int/Real
                        // (`ScalarLogical` -> Shared), so runtime provenance is dynamic.
                        LglProv::Unknown
                    } else {
                        LglProv::Shared
                    };
                    st[ins.a as usize] = Some(p);
                    clear_bc(&mut st);
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::Not => {
                    let p = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(JType::Lgl)) => LglProv::Shared,
                        Some(RegValKind::WidenedScalar { has_lgl: true, .. }) => LglProv::Unknown,
                        _ => LglProv::Fresh,
                    };
                    st[ins.a as usize] = Some(p);
                    clear_bc(&mut st);
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::Logic => {
                    st[ins.a as usize] = Some(LglProv::Fresh);
                    clear_bc(&mut st);
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::AndOr1 => {
                    st[ins.a as usize] = Some(LglProv::Shared);
                    succs[0] = pc + 1;
                    succs[1] = ins.target();
                    nsucc = 2;
                }
                Op::AndOr2 => {
                    st[ins.a as usize] = Some(LglProv::Shared);
                    if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                        st[ins.b as usize] = None;
                    }
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::DfltSubset => {
                    let p = match rtypes[ins.b as usize] {
                        Some(RegValKind::VecVar(vi)) => match vars[vi].ty {
                            JType::VecLgl => {
                                // R: eval.c:DO_VECSUBSET, subset.c:do_subset_dflt:
                                // `[[` and bare `[` return shared `ScalarLogical`; named `[`
                                // carries a `names` attribute so cannot be unboxed plain.
                                if ins.g == 2 || !vars[vi].named() {
                                    Some(LglProv::Shared)
                                } else {
                                    Some(LglProv::Unknown)
                                }
                            }
                            JType::MatLgl => {
                                // R: eval.c:DO_VECSUBSET/MATSUBSET_PTR, subset.c:do_subset_dflt/MatrixSubset:
                                // `[[` (`g == 2`) and 2D `[` (`g == 1, c == 3`) on dim-only matrices
                                // return shared `ScalarLogical`; 2D `[` with `dimnames` and 1D `[`
                                // fall through to `MatrixSubset`/`extract_subset` (`allocVector` -> Fresh).
                                if ins.g == 2 || (ins.c == 3 && !vars[vi].has_dimnames()) {
                                    Some(LglProv::Shared)
                                } else {
                                    Some(LglProv::Fresh)
                                }
                            }
                            JType::VecList => Some(LglProv::Unknown),
                            _ => None,
                        },
                        _ => None,
                    };
                    for r in ins.b..ins.b + ins.c {
                        st[r as usize] = None;
                    }
                    st[ins.a as usize] = p;
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::BcAssign => {
                    let p = st[ins.b as usize];
                    st[ins.b as usize] = None;
                    st[ins.a as usize] = p;
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::CallBuiltin => {
                    let p = match builtins.get(&pc).copied() {
                        Some(LoopBuiltin::Scalar(
                            ScalarBuiltin::IsNa
                            | ScalarBuiltin::IsNan
                            | ScalarBuiltin::IsFinite
                            | ScalarBuiltin::IsInfinite,
                        )) => Some(LglProv::Fresh),
                        Some(LoopBuiltin::Scalar(ScalarBuiltin::AsLogical)) => match rtypes[ins.b as usize] {
                            Some(RegValKind::Scalar(JType::Lgl)) => st[ins.b as usize].or(Some(LglProv::Unknown)),
                            Some(RegValKind::WidenedScalar { has_lgl: true, .. }) => Some(LglProv::Unknown),
                            _ => Some(LglProv::Fresh),
                        },
                        _ => None,
                    };
                    for r in ins.b..ins.b + ins.c {
                        st[r as usize] = None;
                    }
                    st[ins.a as usize] = p;
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::Call => {
                    let p = calls.get(&pc).and_then(|ci| {
                        let cp = &callees[ci.callee_idx];
                        if cp.ret_ty == JType::Lgl {
                            Some(if cp.lgl_fresh { LglProv::Fresh } else { LglProv::Shared })
                        } else {
                            None
                        }
                    });
                    if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                        st[ins.b as usize] = None;
                    }
                    st[ins.a as usize] = p;
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::Move => {
                    st[ins.a as usize] = st[ins.b as usize];
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::Clear => {
                    st[ins.a as usize] = None;
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::ClearRange => {
                    for r in ins.a..ins.b {
                        st[r as usize] = None;
                    }
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::Arith | Op::Arith1 => {
                    st[ins.a as usize] = None;
                    clear_bc(&mut st);
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::Math1 => {
                    for r in ins.b..ins.b + ins.c {
                        st[r as usize] = None;
                    }
                    st[ins.a as usize] = None;
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::GetFun | Op::ForPrep | Op::ForDone => {
                    st[ins.a as usize] = None;
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::BrFalse => {
                    if ins.fl & F_CLR_B != 0 {
                        st[ins.b as usize] = None;
                    }
                    succs[0] = pc + 1;
                    succs[1] = ins.target();
                    nsucc = 2;
                }
                Op::Jmp | Op::BackJmp => {
                    succs[0] = ins.target();
                    nsucc = 1;
                }
                Op::Return | Op::Ret => {}
                _ => {
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
            }

            for &tgt in &succs[..nsucc] {
                if tgt >= head && tgt <= end {
                    let trel = tgt - head;
                    match &mut reg_in[trel] {
                        None => {
                            reg_in[trel] = Some(st.clone());
                            changed = true;
                        }
                        Some(ex) => {
                            for k in 0..ex.len() {
                                if let Some(p) = st[k]
                                    && merge(&mut ex[k], p)
                                {
                                    changed = true;
                                }
                            }
                        }
                    }
                } else if exit_reg_types.contains_key(&tgt) {
                    match exit_in.get_mut(&tgt) {
                        None => {
                            exit_in.insert(tgt, st.clone());
                            changed = true;
                        }
                        Some(ex) => {
                            for k in 0..ex.len() {
                                if let Some(p) = st[k]
                                    && merge(&mut ex[k], p)
                                {
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Validate written logical variables.
    for (vi, vs) in vars.iter_mut().enumerate() {
        if vs.written && vs.ty == JType::Lgl {
            // If no reachable non-cold-exit instruction writes `vi`, `dirty[buf_idx]`
            // is never set in compiled code, so `lgl_fresh` is never consulted on commit.
            vs.lgl_fresh = match write_prov[vi] {
                Some(wp) => wp.is_fresh()?,
                None => false,
            };
        }
    }

    // Materialize dense provenance tables and reject any `Unknown` VecList logical store
    // or live logical register at an exit / deopt boundary.
    let reg_prov_before: Vec<Vec<LglProv>> = reg_in
        .into_iter()
        .map(|opt| {
            opt.map_or_else(
                || vec![LglProv::Shared; v.nregs],
                |row| row.into_iter().map(|p| p.unwrap_or(LglProv::Unknown)).collect(),
            )
        })
        .collect();

    for (&pc, sa) in subassigns {
        if vars[sa.target_var].ty == JType::VecList {
            let rel = pc - head;
            // SAFETY: `pc <= end < v.nins`.
            let ins = unsafe { v.at(pc) };
            if reg_types_before[rel][ins.b as usize].and_then(RegValKind::scalar_ty) == Some(JType::Lgl)
                && reg_prov_before[rel][ins.b as usize].is_fresh().is_none()
            {
                return None;
            }
        }
    }

    let mut exit_prov: HashMap<usize, Vec<LglProv>> = HashMap::new();
    for (&tgt, rtypes) in exit_reg_types {
        let row: Vec<LglProv> = exit_in.get(&tgt).map_or_else(
            || vec![LglProv::Unknown; v.nregs],
            |r| r.iter().map(|p| p.unwrap_or(LglProv::Unknown)).collect(),
        );
        for (r, rk) in rtypes.iter().enumerate() {
            if rk.and_then(RegValKind::scalar_ty) == Some(JType::Lgl) && row[r].is_fresh().is_none() {
                return None;
            }
        }
        exit_prov.insert(tgt, row);
    }

    // Reject if a cold-exit boundary inside `head..=end` has an `Unknown` live logical reg.
    for rel in 0..len {
        if cold_exit[rel] {
            for (r, rk) in reg_types_before[rel].iter().enumerate() {
                if rk.and_then(RegValKind::scalar_ty) == Some(JType::Lgl)
                    && reg_prov_before[rel][r].is_fresh().is_none()
                {
                    return None;
                }
            }
        }
    }

    Some((reg_prov_before, exit_prov))
}

fn arith_result_type(op: u8, a: JType, b: JType) -> JType {
    if a == JType::Real || b == JType::Real || op == DIVOP || op == POWOP { JType::Real } else { JType::Int }
}

fn find_slot_in_shape(shape: Sexp, sym: Sexp) -> Option<u16> {
    // SAFETY: `shape` is a live VECSXP of symbols.
    unsafe {
        let n = shape.std_len() as usize;
        let p = shape.std_data() as *const Sexp;
        for k in 0..n {
            if *p.add(k) == sym {
                return u16::try_from(k + 1).ok();
            }
        }
    }
    None
}

fn probe_for_elem_type(act: &Act, state_reg: Reg) -> Option<JType> {
    // SAFETY: `act.obj(state_reg)` is the rooted sequence/buffer of the active `for` loop.
    unsafe {
        let seq = act.obj(state_reg);
        match seq.typ() {
            INTSXP => Some(JType::Int),
            REALSXP => Some(JType::Real),
            _ => None,
        }
    }
}

fn cl_type(ty: JType) -> Type {
    match ty {
        JType::Real | JType::Complex => types::F64,
        JType::Int | JType::Lgl => types::I32,
        JType::VecReal
        | JType::VecInt
        | JType::VecLgl
        | JType::CompactInt
        | JType::CompactReal
        | JType::MatReal
        | JType::MatInt
        | JType::MatLgl
        | JType::VecList => types::I64,
    }
}

/// Per-register static facts propagated across `head..=end` for loop optimization.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct RegFact {
    /// Guaranteed `!= NA_INTEGER` / `!= NA_LOGICAL` (when integer/logical).
    non_na: bool,
    /// Guaranteed to equal the unmodified outer `for` loop variable `fors[0]`.
    is_for0: bool,
    /// Exact non-NA `i32` constant value if known.
    const_i32: Option<i32>,
}

impl RegFact {
    const UNKNOWN: Self = Self { non_na: false, is_for0: false, const_i32: None };

    fn meet(self, other: Self) -> Self {
        Self {
            non_na: self.non_na && other.non_na,
            is_for0: self.is_for0 && other.is_for0,
            const_i32: if self.const_i32 == other.const_i32 { self.const_i32 } else { None },
        }
    }
}

struct LoopFacts {
    /// Index in `plan.vars` of the outer `ForStep` variable if unmodified by `SetVar`/`SetVar2`.
    outer_for_var: Option<usize>,
    /// Per-PC register facts entering each instruction in `head..=end`.
    reg_facts_before: Vec<Vec<RegFact>>,
    /// Per-variable flag: eligible for 1D BCE on `x[i]` reads.
    bce_read_vars: Vec<bool>,
    /// Per-variable flag: eligible for 1D BCE + hoisted `writable` on `x[i] <- v` writes.
    bce_write_vars: Vec<bool>,
    /// Sorted unique `buf_idx` of `bce_read_vars`.
    bce_read_vecs: Vec<usize>,
    /// Sorted unique `buf_idx` of `bce_write_vars`.
    bce_write_vecs: Vec<usize>,
}

fn compute_loop_facts(cx: &Cx, v: &View, plan: &LoopPlan, fast_flags: u8, is_slot_frame: bool) -> LoopFacts {
    let len = plan.end - plan.head + 1;
    let nvars = plan.vars.len();
    let mut setvar_targets = vec![false; nvars];
    for rel in 0..len {
        if !plan.reachable[rel] || plan.cold_exit[rel] {
            continue;
        }
        // SAFETY: `plan.head + rel <= plan.end < v.nins`.
        let ins = unsafe { v.at(plan.head + rel) };
        match ins.op {
            Op::SetVar => {
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                let slot = if is_slot_frame { ins.f } else { 0 };
                if let Some(&vi) = plan.var_map.get(&(sym, slot)) {
                    setvar_targets[vi] = true;
                }
            }
            Op::SetVar2 => {
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                if let Some(&vi) = plan.var_map.get(&(sym, 0)) {
                    setvar_targets[vi] = true;
                }
            }
            _ => {}
        }
    }

    let outer_for_var = if !plan.fors.is_empty()
        && !plan.fors[0].is_inner
        && plan.fors[0].elem_ty == JType::Int
        && !setvar_targets[plan.fors[0].var_idx]
    {
        Some(plan.fors[0].var_idx)
    } else {
        None
    };

    // Fixed-point propagation of `var_non_na` and per-PC `RegFact`s.
    let mut var_non_na: Vec<bool> = plan
        .vars
        .iter()
        .enumerate()
        .map(|(vi, vs)| {
            if vs.ty != JType::Int {
                return false;
            }
            let mut written_by_unchecked_for = false;
            for (fidx, fspec) in plan.fors.iter().enumerate() {
                if fspec.var_idx == vi && (fspec.is_inner || fidx != 0 || (fast_flags & FAST_FOR0_UNIT_INT == 0)) {
                    written_by_unchecked_for = true;
                }
            }
            if written_by_unchecked_for {
                return false;
            }
            if Some(vi) == outer_for_var && (fast_flags & FAST_FOR0_UNIT_INT != 0) {
                return true;
            }
            if vs.needs_entry { fast_flags & FAST_NON_NA_INTS != 0 } else { true }
        })
        .collect();

    let mut reg_facts_before: Vec<Vec<RegFact>> = vec![vec![RegFact::UNKNOWN; v.nregs]; len];

    loop {
        let mut reg_in: Vec<Option<Vec<RegFact>>> = vec![None; len];
        reg_in[0] = Some(vec![RegFact::UNKNOWN; v.nregs]);
        let mut work = vec![0usize];
        let mut in_work = vec![false; len];
        in_work[0] = true;
        let mut var_changed = false;

        while let Some(rel) = work.pop() {
            in_work[rel] = false;
            if plan.cold_exit[rel] || !plan.reachable[rel] {
                continue;
            }
            let Some(mut cur) = reg_in[rel].clone() else { continue };
            let pc = plan.head + rel;
            // SAFETY: `pc <= plan.end < v.nins`.
            let ins = unsafe { v.at(pc) };
            let rtypes = &plan.reg_types_before[rel];

            match ins.op {
                Op::LdScalar | Op::LdConst => {
                    // SAFETY: constant pool entry.
                    let k = unsafe { v.k(ins.e) };
                    let mut fact = RegFact::UNKNOWN;
                    if k != cx.nil().sexp() {
                        // SAFETY: `k` is a live constant in `v`.
                        unsafe {
                            if compact_intseq_const(k).is_none() {
                                let d = k.inline_data();
                                match k.typ() {
                                    INTSXP => {
                                        let iv = *(d as *const i32);
                                        if iv != NA_INTEGER {
                                            fact = RegFact { non_na: true, is_for0: false, const_i32: Some(iv) };
                                        }
                                    }
                                    LGLSXP => {
                                        let lv = *(d as *const i32);
                                        if lv != NA_LOGICAL {
                                            fact = RegFact { non_na: true, is_for0: false, const_i32: None };
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    cur[ins.a as usize] = fact;
                }
                Op::GetVar | Op::GetVarMissOk => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if !is_slot_frame {
                        0
                    } else if ins.op == Op::GetVar {
                        ins.f
                    } else {
                        find_slot_in_shape(v.shape, sym).unwrap_or(0)
                    };
                    let vi = plan.var_map[&(sym, slot)];
                    cur[ins.a as usize] = RegFact {
                        non_na: var_non_na[vi],
                        is_for0: Some(vi) == outer_for_var && (fast_flags & FAST_FOR0_UNIT_INT != 0),
                        const_i32: None,
                    };
                }
                Op::SetVar => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if is_slot_frame { ins.f } else { 0 };
                    let vi = plan.var_map[&(sym, slot)];
                    if plan.vars[vi].ty == JType::Int && var_non_na[vi] && !cur[ins.a as usize].non_na {
                        var_non_na[vi] = false;
                        var_changed = true;
                    }
                }
                Op::SetVar2 => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let vi = plan.var_map[&(sym, 0)];
                    if plan.vars[vi].ty == JType::Int && var_non_na[vi] && !cur[ins.a as usize].non_na {
                        var_non_na[vi] = false;
                        var_changed = true;
                    }
                }
                Op::Move => {
                    cur[ins.a as usize] = cur[ins.b as usize];
                }
                Op::Arith => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap_or(JType::Real);
                    let tc = rtypes[ins.c as usize].and_then(RegValKind::scalar_ty).unwrap_or(JType::Real);
                    let op = ins.g as u8;
                    let is_int_op = matches!(tb, JType::Int | JType::Lgl)
                        && matches!(tc, JType::Int | JType::Lgl)
                        && (matches!(op, PLUSOP | MINUSOP | TIMESOP)
                            || (matches!(op, MODOP | IDIVOP) && cur[ins.c as usize].const_i32.is_some_and(|c| c != 0)));
                    let non_na = is_int_op && cur[ins.b as usize].non_na && cur[ins.c as usize].non_na;
                    cur[ins.a as usize] = RegFact { non_na, is_for0: false, const_i32: None };
                }
                Op::Relop => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap_or(JType::Real);
                    let tc = rtypes[ins.c as usize].and_then(RegValKind::scalar_ty).unwrap_or(JType::Real);
                    let non_na = matches!(tb, JType::Int | JType::Lgl)
                        && matches!(tc, JType::Int | JType::Lgl)
                        && cur[ins.b as usize].non_na
                        && cur[ins.c as usize].non_na;
                    cur[ins.a as usize] = RegFact { non_na, is_for0: false, const_i32: None };
                }
                Op::Not => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap_or(JType::Real);
                    let non_na = matches!(tb, JType::Int | JType::Lgl) && cur[ins.b as usize].non_na;
                    cur[ins.a as usize] = RegFact { non_na, is_for0: false, const_i32: None };
                }
                Op::CallBuiltin => {
                    let non_na = matches!(
                        plan.builtins.get(&pc),
                        Some(LoopBuiltin::Scalar(
                            ScalarBuiltin::IsNa
                                | ScalarBuiltin::IsNan
                                | ScalarBuiltin::IsFinite
                                | ScalarBuiltin::IsInfinite
                        ))
                    );
                    if (ins.a as usize) < cur.len() {
                        cur[ins.a as usize] = RegFact { non_na, is_for0: false, const_i32: None };
                    }
                }
                Op::Arith1
                | Op::Math1
                | Op::Logic
                | Op::AndOr1
                | Op::AndOr2
                | Op::DfltSubset
                | Op::BcAssign
                | Op::Call
                | Op::GetFun
                | Op::StartSubset => {
                    if (ins.a as usize) < cur.len() {
                        cur[ins.a as usize] = RegFact::UNKNOWN;
                    }
                }
                Op::ForStep => {
                    let fidx = plan.for_map[&ins.a];
                    let fspec = plan.fors[fidx];
                    let guaranteed_non_na = !fspec.is_inner && fidx == 0 && (fast_flags & FAST_FOR0_UNIT_INT != 0);
                    if !guaranteed_non_na && plan.vars[fspec.var_idx].ty == JType::Int && var_non_na[fspec.var_idx] {
                        var_non_na[fspec.var_idx] = false;
                        var_changed = true;
                    }
                }
                Op::Clear => {
                    cur[ins.a as usize] = RegFact::UNKNOWN;
                }
                Op::ClearRange => {
                    for r in ins.a..ins.b {
                        cur[r as usize] = RegFact::UNKNOWN;
                    }
                }
                _ => {}
            }

            let mut push_succ = |tgt: usize| {
                if tgt < plan.head || tgt > plan.end {
                    return;
                }
                let srel = tgt - plan.head;
                if plan.cold_exit[srel] || !plan.reachable[srel] {
                    return;
                }
                let changed = match &mut reg_in[srel] {
                    None => {
                        reg_in[srel] = Some(cur.clone());
                        true
                    }
                    Some(prev) => {
                        let mut diff = false;
                        for r in 0..prev.len() {
                            let m = prev[r].meet(cur[r]);
                            if m != prev[r] {
                                prev[r] = m;
                                diff = true;
                            }
                        }
                        diff
                    }
                };
                if changed && !in_work[srel] {
                    in_work[srel] = true;
                    work.push(srel);
                }
            };

            match ins.op {
                Op::Jmp | Op::BackJmp => push_succ(ins.target()),
                Op::BrFalse | Op::ForStep | Op::AndOr1 => {
                    push_succ(ins.target());
                    push_succ(pc + 1);
                }
                Op::Return | Op::Ret => {}
                _ => push_succ(pc + 1),
            }
        }

        if !var_changed {
            for rel in 0..len {
                if let Some(rf) = reg_in[rel].take() {
                    reg_facts_before[rel] = rf;
                }
            }
            break;
        }
    }

    let mut bce_read_vars = vec![false; nvars];
    let mut bce_write_vars = vec![false; nvars];
    if let Some(ofv) = outer_for_var {
        for rel in 0..len {
            if !plan.reachable[rel] || plan.cold_exit[rel] {
                continue;
            }
            let pc = plan.head + rel;
            // SAFETY: `pc <= plan.end < v.nins`.
            let ins = unsafe { v.at(pc) };
            let rtypes = &plan.reg_types_before[rel];
            match ins.op {
                Op::DfltSubset if ins.c != 3 && !matches!(rtypes[(ins.b + 1) as usize], Some(RegValKind::Seq)) => {
                    if let Some(RegValKind::VecVar(vi)) = rtypes[ins.b as usize]
                        && plan.vars[vi].ty != JType::VecList
                        && !setvar_targets[vi]
                        && reg_facts_before[rel][(ins.b + 1) as usize].is_for0
                    {
                        bce_read_vars[vi] = true;
                    }
                }
                Op::BcAssign => {
                    if let Some(sa) = plan.subassigns.get(&pc)
                        && plan.vars[sa.target_var].ty != JType::VecList
                        && !setvar_targets[sa.target_var]
                        && matches!(sa.idx, SubassignIdx::Scalar(ScalarExpr::Var(iv)) if iv == ofv)
                    {
                        bce_write_vars[sa.target_var] = true;
                    }
                }
                _ => {}
            }
        }
    }

    let mut bce_read_vecs: Vec<usize> =
        bce_read_vars.iter().enumerate().filter_map(|(vi, &b)| b.then_some(plan.vars[vi].buf_idx)).collect();
    bce_read_vecs.sort_unstable();
    bce_read_vecs.dedup();
    let mut bce_write_vecs: Vec<usize> =
        bce_write_vars.iter().enumerate().filter_map(|(vi, &b)| b.then_some(plan.vars[vi].buf_idx)).collect();
    bce_write_vecs.sort_unstable();
    bce_write_vecs.dedup();

    LoopFacts { outer_for_var, reg_facts_before, bce_read_vars, bce_write_vars, bce_read_vecs, bce_write_vecs }
}

/// Probe which `FAST_*` preheader flags hold at this live loop entry so we
/// specialize on the fast version immediately on the first compile.
fn probe_entry_fast_flags(cx: &Cx, act: &Act, v: &View, plan: &LoopPlan, is_slot_frame: bool) -> u8 {
    let mut flags = 0u8;
    let rho = act.rho();

    // 1. Check `FAST_NON_NA_INTS`: all entry-loaded `Int` scalars != NA_INTEGER.
    let mut all_ints_non_na = true;
    for vs in &plan.vars {
        if vs.ty != JType::Int || !vs.needs_entry {
            continue;
        }
        // SAFETY: `rho`, `v.shape`, and immortal `vs.sym` are live.
        let b = unsafe {
            if is_slot_frame {
                if vs.slot != 0 {
                    match cx.frame_slot_raw(rho, v.shape, vs.slot as usize - 1) {
                        Some(b) => b,
                        None => cx.var_lookup_raw(vs.sym, rho),
                    }
                } else {
                    cx.var_lookup_skip_raw(vs.sym, rho, v.shape)
                }
            } else {
                cx.var_lookup_raw(vs.sym, rho)
            }
        };
        let iv = match b {
            RawBinding::Scalar(Scalar::Int(i)) => Some(i),
            RawBinding::Forced(x) => {
                // SAFETY: `x` is live.
                let bx = unsafe { unwrap_forced_promise(x).0 };
                // SAFETY: `bx` is live.
                unsafe {
                    (bx.typ() == INTSXP && !bx.is_altrep() && bx.std_len() == 1).then(|| *(bx.std_data() as *const i32))
                }
            }
            RawBinding::Value(x) => {
                // SAFETY: `x` is live.
                let bx = unsafe { unwrap_forced_promise(x).0 };
                // SAFETY: `bx` is live.
                unsafe {
                    (bx.typ() == INTSXP && !bx.is_altrep() && bx.std_len() == 1).then(|| *(bx.std_data() as *const i32))
                }
            }
            _ => None,
        };
        if iv.is_none_or(|i| i == NA_INTEGER) {
            all_ints_non_na = false;
            break;
        }
    }
    if all_ints_non_na {
        flags |= FAST_NON_NA_INTS;
    }

    // 2. Check `FAST_FOR0_UNIT_INT`, `FAST_FOR0_NONNEG`, and `FAST_FOR0_BCE`.
    if !plan.fors.is_empty() && !plan.fors[0].is_inner && plan.fors[0].elem_ty == JType::Int {
        let a = plan.fors[0].state_reg;
        if let (Some(cur_i), Some(compact)) = (act.get(a + 1).as_real(), act.get(a + 5).as_object()) {
            // SAFETY: `compact` is rooted in `act`.
            let compact_ok =
                unsafe { compact.typ() == INTSXP && robigo_rtcore::altrep::own::expanded(compact).is_none() };
            if compact_ok {
                // SAFETY: `compact` is an unexpanded compact `INTSXP`.
                let (total, n1, inc) = unsafe { robigo_rtcore::altrep::own::compact_info(compact) };
                let base = act.get(a + 6).as_real().unwrap_or(0.0) as i64;
                let idx = base + cur_i as i64;
                let flen = total as i64;
                let start = n1 as i64;
                let step = inc as i64;
                if step == 1 {
                    let bounds_i32_ok = if idx < flen {
                        start
                            .checked_add(idx)
                            .zip(start.checked_add(flen - 1))
                            .is_some_and(|(lo, hi)| lo > (i32::MIN as i64) && hi <= i32::MAX as i64)
                    } else {
                        true
                    };
                    if bounds_i32_ok {
                        flags |= FAST_FOR0_UNIT_INT;
                        let first_i = start.saturating_add(idx);
                        let last_i = start.saturating_add(flen - 1);
                        if idx >= flen || first_i >= 0 {
                            flags |= FAST_FOR0_NONNEG;
                        }
                        // Compute BCE candidate vectors under `FAST_FOR0_UNIT_INT`.
                        let facts = compute_loop_facts(cx, v, plan, flags, is_slot_frame);
                        if (!facts.bce_read_vecs.is_empty() || !facts.bce_write_vecs.is_empty())
                            && (idx >= flen || first_i >= 1)
                        {
                            let mut bce_ok = true;
                            let no_inplace = cx.no_inplace();
                            for (vi, vs) in plan.vars.iter().enumerate() {
                                let need_r = facts.bce_read_vars[vi];
                                let need_w = facts.bce_write_vars[vi];
                                if !need_r && !need_w {
                                    continue;
                                }
                                // SAFETY: `rho`, `v.shape`, and `vs.sym` are live.
                                let b = unsafe {
                                    if is_slot_frame {
                                        if vs.slot != 0 {
                                            match cx.frame_slot_raw(rho, v.shape, vs.slot as usize - 1) {
                                                Some(b) => b,
                                                None => cx.var_lookup_raw(vs.sym, rho),
                                            }
                                        } else {
                                            cx.var_lookup_skip_raw(vs.sym, rho, v.shape)
                                        }
                                    } else {
                                        cx.var_lookup_raw(vs.sym, rho)
                                    }
                                };
                                let (b_val, from_promise) = match b {
                                    // SAFETY: live.
                                    RawBinding::Forced(x) => (unsafe { unwrap_forced_promise(x).0 }, true),
                                    // SAFETY: live.
                                    RawBinding::Value(x) => unsafe { unwrap_forced_promise(x) },
                                    _ => {
                                        bce_ok = false;
                                        break;
                                    }
                                };
                                // SAFETY: `b_val` is live.
                                let vlen = unsafe {
                                    if b_val.is_altrep() {
                                        robigo_rtcore::altrep::own::compact_info(b_val).0 as i64
                                    } else {
                                        b_val.std_len() as i64
                                    }
                                };
                                if idx < flen && last_i > vlen {
                                    bce_ok = false;
                                    break;
                                }
                                if need_w {
                                    let binding_w = if vs.super_assign {
                                        // SAFETY: live.
                                        unsafe { super_binding_writable(cx, rho, vs.sym) }
                                    } else {
                                        // SAFETY: live.
                                        unsafe { local_binding_writable(cx, rho, v.shape, vs.sym, vs.slot, false) }
                                    };
                                    // SAFETY: `b_val` is live.
                                    let w = !no_inplace
                                        && !from_promise
                                        && binding_w
                                        && unsafe {
                                            !b_val.is_altrep()
                                                && b_val.refcnt() <= 1
                                                && (b_val.extra() & extra::vector::TRACE == 0)
                                        };
                                    if !w {
                                        bce_ok = false;
                                        break;
                                    }
                                }
                            }
                            if bce_ok {
                                flags |= FAST_FOR0_BCE;
                            }
                        }
                    }
                }
            }
        }
    }
    flags
}

/// Compile `plan` into native Cranelift machine code in `inner.active_gen`.
/// Caller must have run `inner.prepare_for_compile(cx)` beforehand (`#1332`).
fn compile_loop(
    inner: &mut super::EngineInner,
    cx: &Cx,
    v: &View,
    plan: &LoopPlan,
    fast_flags: u8,
    cfg: super::Config,
) -> Option<CompiledLoop> {
    let gen_id = inner.active_gen_id();
    // Under `eval_tier::exec_as_eval` (`!cx.in_byte_code()`), mixed
    // double/integer `+` and `*` follow GNU R's AST operand destination order
    // (`y` is dest, so `NaN + NA_integer_` yields `NA` instead of `NaN`).
    let bc_arith = cx.in_byte_code();
    // Compile any non-inlined pure scalar callees BEFORE touching `inner.cl_ctx`.
    let mut callee_func_ids: Vec<Option<FuncId>> = Vec::with_capacity(plan.callees.len());
    let mut callee_guards: Vec<CalleeGuard> = Vec::with_capacity(plan.callees.len());
    for c in &plan.callees {
        if let Some(leaf) = &c.eval {
            callee_func_ids.push(None);
            callee_guards.push(CalleeGuard {
                eval_depth: Some(leaf.depth),
                sym: c.sym,
                code_stamp: c.code_stamp,
                self_sym: None,
                guard_syms: c.guard_syms.clone(),
                free_scalars: Vec::new(),
                sub_callees: Vec::new(),
            });
            continue;
        }
        // SAFETY: `c.fun` and `c.code` are live objects of this isolate.
        let inline_probe =
            unsafe { super::closures::can_inline_leaf_into_loop(cx, c.fun, c.code, c.nargs, &c.arg_types) };
        if let Some(probe) = inline_probe {
            callee_func_ids.push(None);
            callee_guards.push(CalleeGuard {
                eval_depth: None,
                sym: c.sym,
                code_stamp: c.code_stamp,
                self_sym: probe.self_sym,
                guard_syms: probe.guard_syms,
                free_scalars: probe.free_scalars,
                sub_callees: probe.sub_callees,
            });
        } else {
            // SAFETY: `c.fun` and `c.code` are live objects of this isolate.
            let pc = unsafe {
                super::closures::compile_pure_callee(inner, cx, c.fun, c.code, c.code_stamp, c.nargs, &c.arg_types, cfg)
            }?;
            callee_func_ids.push(Some(pc.func_id));
            callee_guards.push(CalleeGuard {
                eval_depth: None,
                sym: c.sym,
                code_stamp: c.code_stamp,
                self_sym: pc.self_sym,
                guard_syms: pc.guard_syms,
                free_scalars: pc.free_scalars,
                sub_callees: pc.sub_callees,
            });
        }
    }
    let has_outline_calls = callee_func_ids.iter().any(Option::is_some);

    let t_clif = super::jit_now();
    let ptr_ty = inner.module_mut().target_config().pointer_type();
    let mut sig = Signature::new(inner.module_mut().target_config().default_call_conv);
    // (ctx, scalars, scalars_dirty, vecs, fors, regs_out)
    for _ in 0..6 {
        sig.params.push(AbiParam::new(ptr_ty));
    }

    let fn_id = inner.next_fn;
    inner.next_fn += 1;
    let name = format!("robigo_loop_{fn_id}");
    let func_id = inner.module_mut().declare_function(&name, Linkage::Local, &sig).ok()?;

    inner.cl_ctx.clear();
    inner.cl_ctx.func.signature = sig;

    let poll_id = inner.helpers().poll_check;
    let pow_id = inner.helpers().r_pow;
    let fmod_id = inner.helpers().myfmod;
    let floor_id = inner.helpers().myfloor;
    let hypot_id = inner.helpers().hypot;
    let math1_id = inner.helpers().math1;
    let logbase_id = inner.helpers().logbase;
    let list_set_id = inner.helpers().list_set_scalar;
    let list_get_id = inner.helpers().list_get_scalar;
    let poll_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(poll_id, &mut inner.cl_ctx.func);
    let pow_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(pow_id, &mut inner.cl_ctx.func);
    let fmod_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(fmod_id, &mut inner.cl_ctx.func);
    let floor_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(floor_id, &mut inner.cl_ctx.func);
    let hypot_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(hypot_id, &mut inner.cl_ctx.func);
    let math1_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(math1_id, &mut inner.cl_ctx.func);
    let logbase_ref =
        inner.active_gen.module.as_mut().unwrap().declare_func_in_func(logbase_id, &mut inner.cl_ctx.func);
    let list_set_ref =
        inner.active_gen.module.as_mut().unwrap().declare_func_in_func(list_set_id, &mut inner.cl_ctx.func);
    let list_get_ref =
        inner.active_gen.module.as_mut().unwrap().declare_func_in_func(list_get_id, &mut inner.cl_ctx.func);
    let callee_refs: Vec<Option<FuncRef>> = callee_func_ids
        .iter()
        .map(|&fid| {
            fid.map(|f| inner.active_gen.module.as_mut().unwrap().declare_func_in_func(f, &mut inner.cl_ctx.func))
        })
        .collect();

    let is_slot_frame = v.shape != cx.nil().sexp();
    let facts = compute_loop_facts(cx, v, plan, fast_flags, is_slot_frame);
    // SAFETY: `plan.head` is a validated instruction index in `v`.
    let head_is_for_step = unsafe { v.at(plan.head).op == Op::ForStep };
    let has_seq = plan.has_seq;
    let has_complex = plan.has_complex;
    let len = plan.end - plan.head + 1;
    let mut deopt_map: HashMap<usize, DeoptPoint> = HashMap::new();
    let mut seq_live_at_deopt = false;
    let mut unknown_lgl_deopt = false;

    {
        let mut fb = FunctionBuilder::new(&mut inner.cl_ctx.func, &mut inner.builder_ctx);

        let entry_blk = fb.create_block();
        fb.append_block_params_for_function_params(entry_blk);
        fb.switch_to_block(entry_blk);

        let ctx_ptr = fb.block_params(entry_blk)[0];
        let scalars_ptr = fb.block_params(entry_blk)[1];
        let dirty_ptr = fb.block_params(entry_blk)[2];
        let vecs_ptr = fb.block_params(entry_blk)[3];
        let fors_ptr = fb.block_params(entry_blk)[4];
        let regs_out_ptr = fb.block_params(entry_blk)[5];

        // Declare Cranelift variables for scalar locals, dirty flags, and VM registers.
        let mut var_cl: Vec<Option<Variable>> = vec![None; plan.vars.len()];
        let mut var_im_cl: Vec<Option<Variable>> = vec![None; plan.vars.len()];
        let mut var_dirty_cl: Vec<Option<Variable>> = vec![None; plan.vars.len()];
        for (vi, vs) in plan.vars.iter().enumerate() {
            if vs.ty.is_loop_scalar() {
                let cv = fb.declare_var(cl_type(vs.ty));
                var_cl[vi] = Some(cv);
                if vs.ty == JType::Complex {
                    let iv = fb.declare_var(types::F64);
                    var_im_cl[vi] = Some(iv);
                    if vs.needs_entry {
                        let off = (vs.buf_idx * 8) as i32;
                        let re = fb.ins().load(types::F64, MemFlagsData::trusted(), scalars_ptr, off);
                        let im = fb.ins().load(types::F64, MemFlagsData::trusted(), scalars_ptr, off + 8);
                        fb.def_var(cv, re);
                        fb.def_var(iv, im);
                    } else {
                        let z = fb.ins().f64const(0.0);
                        fb.def_var(cv, z);
                        fb.def_var(iv, z);
                    }
                } else if vs.needs_entry {
                    let off = (vs.buf_idx * 8) as i32;
                    let val = match vs.ty {
                        JType::Real => fb.ins().load(types::F64, MemFlagsData::trusted(), scalars_ptr, off),
                        JType::Int | JType::Lgl => fb.ins().load(types::I32, MemFlagsData::trusted(), scalars_ptr, off),
                        _ => unreachable!(),
                    };
                    fb.def_var(cv, val);
                } else {
                    let zero = match vs.ty {
                        JType::Real => fb.ins().f64const(0.0),
                        _ => fb.ins().iconst(types::I32, 0),
                    };
                    fb.def_var(cv, zero);
                }
                if vs.written {
                    let dv = fb.declare_var(types::I8);
                    let z = fb.ins().iconst(types::I8, 0);
                    fb.def_var(dv, z);
                    var_dirty_cl[vi] = Some(dv);
                }
            }
        }

        let mut reg_f64: Vec<Variable> = Vec::with_capacity(v.nregs);
        let mut reg_im_f64: Vec<Variable> = Vec::new();
        let mut reg_i32: Vec<Variable> = Vec::with_capacity(v.nregs);
        let mut reg_seq_start: Vec<Variable> = Vec::new();
        let mut reg_seq_len: Vec<Variable> = Vec::new();
        let mut reg_seq_step: Vec<Variable> = Vec::new();
        let zero_f64 = fb.ins().f64const(0.0);
        let zero_i32 = fb.ins().iconst(types::I32, 0);
        let zero_i64 = fb.ins().iconst(types::I64, 0);
        for _ in 0..v.nregs {
            let vf = fb.declare_var(types::F64);
            fb.def_var(vf, zero_f64);
            reg_f64.push(vf);
            let vi = fb.declare_var(types::I32);
            fb.def_var(vi, zero_i32);
            reg_i32.push(vi);
        }
        if has_complex {
            for _ in 0..v.nregs {
                let vim = fb.declare_var(types::F64);
                fb.def_var(vim, zero_f64);
                reg_im_f64.push(vim);
            }
        }
        if has_seq {
            for _ in 0..v.nregs {
                let vs = fb.declare_var(types::I64);
                fb.def_var(vs, zero_i64);
                reg_seq_start.push(vs);
                let vl = fb.declare_var(types::I64);
                fb.def_var(vl, zero_i64);
                reg_seq_len.push(vl);
                let vt = fb.declare_var(types::I64);
                fb.def_var(vt, zero_i64);
                reg_seq_step.push(vt);
            }
        }

        let vis_var = fb.declare_var(types::I8);
        let vis_init = fb.ins().iconst(types::I8, VIS_KEEP as i64);
        fb.def_var(vis_var, vis_init);

        // Keep `bc_evalcount` in an SSA register for the duration of the loop,
        // spilling to `ctx.bc_evalcount` only across calls and at exit/deopt.
        let bc_cnt_var = fb.declare_var(types::I32);
        let bc_init = fb.ins().load(types::I32, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_BC_EVALCOUNT);
        fb.def_var(bc_cnt_var, bc_init);

        // Pre-load loop-invariant `VecDesc` fields once at entry.
        let mut vec_data: Vec<CValue> = Vec::with_capacity(plan.n_vecs);
        let mut vec_len: Vec<CValue> = Vec::with_capacity(plan.n_vecs);
        let mut vec_writable: Vec<CValue> = Vec::with_capacity(plan.n_vecs);
        let mut vec_start: Vec<CValue> = Vec::with_capacity(plan.n_vecs);
        let mut vec_step: Vec<CValue> = Vec::with_capacity(plan.n_vecs);
        for vi in 0..plan.n_vecs {
            let voff = (vi as i32) * VEC_DESC_SIZE;
            vec_data.push(fb.ins().load(ptr_ty, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_DATA));
            vec_len.push(fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_LEN));
            vec_writable.push(fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_WRITABLE));
            vec_start.push(fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_START));
            vec_step.push(fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_STEP));
        }

        // Keep `ForDesc` fields in SSA variables for the duration of the loop,
        // spilling to `fors_ptr` only at exit/deopt.
        let n_fors = plan.fors.len();
        let mut for_idx: Vec<Variable> = Vec::with_capacity(n_fors);
        let mut for_len: Vec<Variable> = Vec::with_capacity(n_fors);
        let mut for_start: Vec<Variable> = Vec::with_capacity(n_fors);
        let mut for_step: Vec<Variable> = Vec::with_capacity(n_fors);
        let mut for_data: Vec<Variable> = Vec::with_capacity(n_fors);
        let mut for_stepped: Vec<Variable> = Vec::with_capacity(n_fors);
        let mut for_active: Vec<Variable> = Vec::with_capacity(n_fors);
        let zero_ptr = fb.ins().iconst(ptr_ty, 0);
        let mut outer_for_len: Vec<Option<CValue>> = vec![None; n_fors];
        let mut outer_for_start: Vec<Option<CValue>> = vec![None; n_fors];
        let mut outer_for_step: Vec<Option<CValue>> = vec![None; n_fors];
        let mut outer_for_data: Vec<Option<CValue>> = vec![None; n_fors];
        for (fi, fspec) in plan.fors.iter().enumerate() {
            let v_idx = fb.declare_var(types::I64);
            let v_len = fb.declare_var(types::I64);
            let v_start = fb.declare_var(types::I64);
            let v_step = fb.declare_var(types::I64);
            let v_data = fb.declare_var(ptr_ty);
            let v_stepped = fb.declare_var(types::I64);
            let v_active = fb.declare_var(types::I64);
            if fspec.is_inner {
                fb.def_var(v_idx, zero_i64);
                fb.def_var(v_len, zero_i64);
                fb.def_var(v_start, zero_i64);
                fb.def_var(v_step, zero_i64);
                fb.def_var(v_data, zero_ptr);
                fb.def_var(v_stepped, zero_i64);
                fb.def_var(v_active, zero_i64);
            } else {
                let base_off = (fi as i32) * FOR_DESC_SIZE;
                let li = fb.ins().load(types::I64, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_IDX);
                let ll = fb.ins().load(types::I64, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_LEN);
                let ls = fb.ins().load(types::I64, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_START);
                let lt = fb.ins().load(types::I64, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_STEP);
                let ld = fb.ins().load(ptr_ty, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_DATA);
                fb.def_var(v_idx, li);
                fb.def_var(v_len, ll);
                fb.def_var(v_start, ls);
                fb.def_var(v_step, lt);
                fb.def_var(v_data, ld);
                fb.def_var(v_stepped, zero_i64);
                fb.def_var(v_active, zero_i64);
                outer_for_len[fi] = Some(ll);
                outer_for_start[fi] = Some(ls);
                outer_for_step[fi] = Some(lt);
                outer_for_data[fi] = Some(ld);
            }
            for_idx.push(v_idx);
            for_len.push(v_len);
            for_start.push(v_start);
            for_step.push(v_step);
            for_data.push(v_data);
            for_stepped.push(v_stepped);
            for_active.push(v_active);
        }

        // Strip-mine a single outer `ForStep` loop into 1024-iteration chunks so
        // `idx & 1023 == 0` and `call poll_ref` stay completely outside the hot
        // inner loop (eliminating per-iter masking, branches, and call-clobber
        // register spills!).
        let single_for_step = head_is_for_step
            && plan.fors.len() == 1
            && !plan.fors[0].is_inner
            // SAFETY: `(plan.head + 1)..=plan.end` are validated indices in `v`.
            && ((plan.head + 1)..=plan.end).all(|pc| unsafe { v.at(pc).op != Op::ForStep });
        let can_stripmine = single_for_step && !has_outline_calls;
        let chunk_head = can_stripmine.then(|| fb.create_block());
        let chunk_end_var = fb.declare_var(types::I64);
        fb.def_var(chunk_end_var, zero_i64);
        let for0_cur_idx_var = fb.declare_var(types::I64);
        fb.def_var(for0_cur_idx_var, zero_i64);

        // Precompute `vdata + (start - 1) * elem_size` once at entry for BCE-elided
        // vector indexing so the hot loop addresses `[base + idx * elem_size]` directly.
        let mut vec_bce_base: Vec<Option<CValue>> = vec![None; plan.n_vecs];
        if can_stripmine
            && (fast_flags & FAST_FOR0_BCE != 0)
            && let Some(o_start) = outer_for_start[0]
        {
            let start_m1 = fb.ins().iadd_imm_s(o_start, -1);
            for (vi, vs) in plan.vars.iter().enumerate() {
                if !(facts.bce_read_vars[vi] || facts.bce_write_vars[vi]) {
                    continue;
                }
                let shift = match vs.ty {
                    JType::VecReal | JType::MatReal => Some(3u32),
                    JType::VecInt | JType::MatInt | JType::VecLgl | JType::MatLgl => Some(2u32),
                    _ => None,
                };
                if let Some(sh) = shift {
                    let bidx = vs.buf_idx;
                    if vec_bce_base[bidx].is_none() {
                        let boff = fb.ins().ishl_imm_u(start_m1, sh as i64);
                        vec_bce_base[bidx] = Some(fb.ins().iadd(vec_data[bidx], boff));
                    }
                }
            }
        }

        // Create one Cranelift block per instruction in `head..=end`.
        let ins_blks: Vec<Block> = (0..len).map(|_| fb.create_block()).collect();

        // Jump from entry to `chunk_head` (when strip-mined) or `ins_blks[0]` (`head`).
        fb.ins().jump(chunk_head.unwrap_or(ins_blks[0]), &[]);

        // Cache of exit blocks for targets outside `head..=end`.
        let mut exit_blks: HashMap<usize, Block> = HashMap::new();
        let get_exit_blk = |tgt: usize, exit_blks: &mut HashMap<usize, Block>, fb: &mut FunctionBuilder| -> Block {
            *exit_blks.entry(tgt).or_insert_with(|| fb.create_block())
        };

        // Deduplicated deferred deopt blocks: `pc -> block` (preserving emission order).
        let mut deopt_blks: Vec<(usize, Block)> = Vec::new();
        let mut deopt_blk_map: HashMap<usize, Block> = HashMap::new();
        let mut make_deopt = |pc: usize, fb: &mut FunctionBuilder| -> Block {
            *deopt_blk_map.entry(pc).or_insert_with(|| {
                let b = fb.create_block();
                deopt_blks.push((pc, b));
                b
            })
        };

        let read_reg = |fb: &mut FunctionBuilder, r: Reg, ty: JType| -> CValue {
            match ty {
                JType::Real => fb.use_var(reg_f64[r as usize]),
                JType::Int | JType::Lgl => fb.use_var(reg_i32[r as usize]),
                _ => unreachable!(),
            }
        };
        let write_reg = |fb: &mut FunctionBuilder, r: Reg, ty: JType, val: CValue| match ty {
            JType::Real => fb.def_var(reg_f64[r as usize], val),
            JType::Int | JType::Lgl => fb.def_var(reg_i32[r as usize], val),
            _ => unreachable!(),
        };
        let emit_edge_jump = |fb: &mut FunctionBuilder, from_pc: usize, tgt: usize, tgt_blk: Block| {
            if let Some(proms) = plan.edge_promotes.get(&(from_pc, tgt)) {
                for &r in proms {
                    let iv = fb.use_var(reg_i32[r as usize]);
                    let fv = emit_int_to_real(fb, iv);
                    fb.def_var(reg_f64[r as usize], fv);
                }
            }
            fb.ins().jump(tgt_blk, &[]);
        };
        let emit_edge_target = |fb: &mut FunctionBuilder, from_pc: usize, tgt: usize, tgt_blk: Block| -> Block {
            if let Some(proms) = plan.edge_promotes.get(&(from_pc, tgt)) {
                let tramp = fb.create_block();
                let cur = fb.current_block().unwrap();
                fb.switch_to_block(tramp);
                for &r in proms {
                    let iv = fb.use_var(reg_i32[r as usize]);
                    let fv = emit_int_to_real(fb, iv);
                    fb.def_var(reg_f64[r as usize], fv);
                }
                fb.ins().jump(tgt_blk, &[]);
                fb.switch_to_block(cur);
                tramp
            } else {
                tgt_blk
            }
        };

        // Emit instructions for each reachable PC in `head..=end`.
        for rel in 0..len {
            let pc = plan.head + rel;
            if plan.cold_exit[rel] {
                fb.switch_to_block(ins_blks[rel]);
                let ex = get_exit_blk(pc, &mut exit_blks, &mut fb);
                fb.ins().jump(ex, &[]);
                continue;
            }
            if !plan.reachable[rel] {
                continue;
            }
            fb.switch_to_block(ins_blks[rel]);
            fb.set_srcloc(cranelift_codegen::ir::SourceLoc::new(pc as u32));
            // SAFETY: `pc <= end < v.nins`.
            let ins = unsafe { v.at(pc) };
            let rtypes = &plan.reg_types_before[rel];

            match ins.op {
                Op::LdScalar | Op::LdConst => {
                    // SAFETY: constant pool entry.
                    let k = unsafe { v.k(ins.e) };
                    if k != cx.nil().sexp() {
                        // SAFETY: `k` is a live constant in `v`.
                        if let Some((start, slen, step)) = unsafe { compact_intseq_const(k) } {
                            let s = fb.ins().iconst(types::I64, start);
                            let l = fb.ins().iconst(types::I64, slen);
                            let st = fb.ins().iconst(types::I64, step);
                            fb.def_var(reg_seq_start[ins.a as usize], s);
                            fb.def_var(reg_seq_len[ins.a as usize], l);
                            fb.def_var(reg_seq_step[ins.a as usize], st);
                        // SAFETY: `k` is a live constant in `v`.
                        } else if unsafe { plain_complex(k) } {
                            // SAFETY: `plain_complex` verified inline length-1 `CPLXSXP`.
                            let z = unsafe { *(k.std_data() as *const robigo_rtcore::Rcomplex) };
                            let re = fb.ins().f64const(z.r);
                            let im = fb.ins().f64const(z.i);
                            fb.def_var(reg_f64[ins.a as usize], re);
                            fb.def_var(reg_im_f64[ins.a as usize], im);
                        } else {
                            // SAFETY: plain scalar constant.
                            unsafe {
                                let d = k.inline_data();
                                match k.typ() {
                                    REALSXP => {
                                        let c = fb.ins().f64const(*(d as *const f64));
                                        write_reg(&mut fb, ins.a, JType::Real, c);
                                    }
                                    INTSXP => {
                                        let c = fb.ins().iconst(types::I32, *(d as *const i32) as i64);
                                        write_reg(&mut fb, ins.a, JType::Int, c);
                                    }
                                    LGLSXP => {
                                        let c = fb.ins().iconst(types::I32, *(d as *const i32) as i64);
                                        write_reg(&mut fb, ins.a, JType::Lgl, c);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::GetVar | Op::GetVarMissOk => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if !is_slot_frame {
                        0
                    } else if ins.op == Op::GetVar {
                        ins.f
                    } else {
                        find_slot_in_shape(v.shape, sym).unwrap_or(0)
                    };
                    let vi = plan.var_map[&(sym, slot)];
                    if let Some(cv) = var_cl[vi] {
                        let ty = plan.vars[vi].ty;
                        if ty == JType::Complex {
                            let re = fb.use_var(cv);
                            let im = fb.use_var(var_im_cl[vi].unwrap());
                            fb.def_var(reg_f64[ins.a as usize], re);
                            fb.def_var(reg_im_f64[ins.a as usize], im);
                        } else {
                            let val = fb.use_var(cv);
                            write_reg(&mut fb, ins.a, ty, val);
                        }
                    }
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::SetVar => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if is_slot_frame { ins.f } else { 0 };
                    let vi = plan.var_map[&(sym, slot)];
                    let ty = plan.vars[vi].ty;
                    if ty.is_loop_scalar() {
                        if ty == JType::Complex {
                            let re = fb.use_var(reg_f64[ins.a as usize]);
                            let im = fb.use_var(reg_im_f64[ins.a as usize]);
                            fb.def_var(var_cl[vi].unwrap(), re);
                            fb.def_var(var_im_cl[vi].unwrap(), im);
                        } else {
                            let val = read_reg(&mut fb, ins.a, ty);
                            fb.def_var(var_cl[vi].unwrap(), val);
                        }
                        if let Some(dv) = var_dirty_cl[vi] {
                            let one = fb.ins().iconst(types::I8, 1);
                            fb.def_var(dv, one);
                        }
                    } else if let Some(RegValKind::VecVar(src_vi)) = rtypes[ins.a as usize] {
                        let d_bi = plan.vars[vi].buf_idx;
                        let dst_w = vec_writable[d_bi];
                        let deopt = make_deopt(pc, &mut fb);
                        // Require an existing writable local binding even for `x <- x`
                        // (an inherited `x <- x` must create a local binding in `rho`).
                        let not_w = fb.ins().icmp_imm_s(IntCC::Equal, dst_w, 0);
                        let w_ok = fb.create_block();
                        fb.ins().brif(not_w, deopt, &[], w_ok, &[]);
                        fb.switch_to_block(w_ok);
                        if vi != src_vi {
                            let s_bi = plan.vars[src_vi].buf_idx;
                            let dst_data = vec_data[d_bi];
                            let dst_len = vec_len[d_bi];
                            let src_len = vec_len[s_bi];
                            let len_ne = fb.ins().icmp(IntCC::NotEqual, dst_len, src_len);
                            let copy_init = fb.create_block();
                            fb.ins().brif(len_ne, deopt, &[], copy_init, &[]);
                            fb.switch_to_block(copy_init);
                            let copy_k = fb.declare_var(types::I64);
                            fb.def_var(copy_k, zero_i64);
                            let copy_head = fb.create_block();
                            let copy_body = fb.create_block();
                            let copy_done = fb.create_block();
                            fb.ins().jump(copy_head, &[]);
                            fb.switch_to_block(copy_head);
                            let k = fb.use_var(copy_k);
                            let done = fb.ins().icmp(IntCC::SignedGreaterThanOrEqual, k, src_len);
                            fb.ins().brif(done, copy_done, &[], copy_body, &[]);
                            fb.switch_to_block(copy_body);
                            let elem_shift = if ty == JType::VecReal { 3 } else { 2 };
                            let off = fb.ins().ishl_imm_u(k, elem_shift);
                            let dst_p = fb.ins().iadd(dst_data, off);
                            match plan.vars[src_vi].ty {
                                JType::VecReal => {
                                    let src_p = fb.ins().iadd(vec_data[s_bi], off);
                                    let fv = fb.ins().load(types::F64, MemFlagsData::trusted(), src_p, 0);
                                    fb.ins().store(MemFlagsData::trusted(), fv, dst_p, 0);
                                }
                                JType::VecInt | JType::VecLgl => {
                                    let src_p = fb.ins().iadd(vec_data[s_bi], off);
                                    let iv = fb.ins().load(types::I32, MemFlagsData::trusted(), src_p, 0);
                                    fb.ins().store(MemFlagsData::trusted(), iv, dst_p, 0);
                                }
                                JType::CompactInt => {
                                    let prod = fb.ins().imul(k, vec_step[s_bi]);
                                    let v64 = fb.ins().iadd(vec_start[s_bi], prod);
                                    let iv = fb.ins().ireduce(types::I32, v64);
                                    fb.ins().store(MemFlagsData::trusted(), iv, dst_p, 0);
                                }
                                JType::CompactReal => {
                                    let kf = fb.ins().fcvt_from_sint(types::F64, k);
                                    let sf = fb.ins().bitcast(types::F64, MemFlagsData::new(), vec_start[s_bi]);
                                    let tf = fb.ins().bitcast(types::F64, MemFlagsData::new(), vec_step[s_bi]);
                                    let prod = fb.ins().fmul(kf, tf);
                                    let fv = fb.ins().fadd(sf, prod);
                                    fb.ins().store(MemFlagsData::trusted(), fv, dst_p, 0);
                                }
                                _ => unreachable!(),
                            }
                            let k_next = fb.ins().iadd_imm_s(k, 1);
                            fb.def_var(copy_k, k_next);
                            fb.ins().jump(copy_head, &[]);
                            fb.switch_to_block(copy_done);
                        }
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::SetVar2 => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let vi = plan.var_map[&(sym, 0)];
                    let ty = plan.vars[vi].ty;
                    if ty == JType::Complex {
                        let re = fb.use_var(reg_f64[ins.a as usize]);
                        let im = fb.use_var(reg_im_f64[ins.a as usize]);
                        fb.def_var(var_cl[vi].unwrap(), re);
                        fb.def_var(var_im_cl[vi].unwrap(), im);
                    } else {
                        let val = read_reg(&mut fb, ins.a, ty);
                        fb.def_var(var_cl[vi].unwrap(), val);
                    }
                    if let Some(dv) = var_dirty_cl[vi] {
                        let one = fb.ins().iconst(types::I8, 1);
                        fb.def_var(dv, one);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::Arith => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let tc = rtypes[ins.c as usize].and_then(RegValKind::scalar_ty).unwrap();
                    if tb == JType::Complex || tc == JType::Complex {
                        let deopt = make_deopt(pc, &mut fb);
                        let (ar, ai) = if tb == JType::Complex {
                            (fb.use_var(reg_f64[ins.b as usize]), Some(fb.use_var(reg_im_f64[ins.b as usize])))
                        } else {
                            (read_reg(&mut fb, ins.b, tb), None)
                        };
                        let (br, bi) = if tc == JType::Complex {
                            (fb.use_var(reg_f64[ins.c as usize]), Some(fb.use_var(reg_im_f64[ins.c as usize])))
                        } else {
                            (read_reg(&mut fb, ins.c, tc), None)
                        };
                        let (rr, ri) = emit_complex_arith(&mut fb, ins.g as u8, ar, ai, tb, br, bi, tc, deopt);
                        fb.def_var(reg_f64[ins.a as usize], rr);
                        fb.def_var(reg_im_f64[ins.a as usize], ri);
                    } else {
                        let vb = read_reg(&mut fb, ins.b, tb);
                        let vc = read_reg(&mut fb, ins.c, tc);
                        let res_ty = arith_result_type(ins.g as u8, tb, tc);
                        let fb_fact = facts.reg_facts_before[rel][ins.b as usize];
                        let fc_fact = facts.reg_facts_before[rel][ins.c as usize];
                        let op = ins.g as u8;
                        let res = if tb != JType::Real
                            && tc != JType::Real
                            && op == MODOP
                            && fb_fact.is_for0
                            && (fast_flags & FAST_FOR0_NONNEG != 0)
                            && let Some(c) = fc_fact.const_i32
                            && c > 0
                            && (c & (c - 1)) == 0
                        {
                            // Non-negative `i %% 2^k` == `i & (2^k - 1)` (exact, zero NA/srem).
                            fb.ins().band_imm_s(vb, (c - 1) as i64)
                        } else if tb != JType::Real
                            && tc != JType::Real
                            && op == IDIVOP
                            && fb_fact.is_for0
                            && (fast_flags & FAST_FOR0_NONNEG != 0)
                            && let Some(c) = fc_fact.const_i32
                            && c > 0
                            && (c & (c - 1)) == 0
                        {
                            let sh = fb.ins().iconst(types::I32, c.trailing_zeros() as i64);
                            fb.ins().ushr(vb, sh)
                        } else if (tb == JType::Real || tc == JType::Real || op == DIVOP || op == POWOP)
                            && ((tb != JType::Real && fb_fact.non_na) || (tc != JType::Real && fc_fact.non_na))
                        {
                            let fa = if tb == JType::Real {
                                vb
                            } else if fb_fact.non_na {
                                fb.ins().fcvt_from_sint(types::F64, vb)
                            } else {
                                emit_int_to_real(&mut fb, vb)
                            };
                            let fbv = if tc == JType::Real {
                                vc
                            } else if fc_fact.non_na {
                                fb.ins().fcvt_from_sint(types::F64, vc)
                            } else {
                                emit_int_to_real(&mut fb, vc)
                            };
                            let deopt = if matches!(op, POWOP | MODOP) { Some(make_deopt(pc, &mut fb)) } else { None };
                            emit_arith_real(&mut fb, ctx_ptr, op, fa, fbv, deopt, pow_ref, fmod_ref, floor_ref)
                        } else if tb != JType::Real
                            && tc != JType::Real
                            && matches!(op, PLUSOP | MINUSOP | TIMESOP)
                            && fb_fact.non_na
                            && fc_fact.non_na
                        {
                            // Both integer operands provably non-NA: skip NA checks and use
                            // a single unsigned range check for `[i32::MIN + 1, i32::MAX]`.
                            let deopt = make_deopt(pc, &mut fb);
                            let a64 = fb.ins().sextend(types::I64, vb);
                            let b64 = fb.ins().sextend(types::I64, vc);
                            let r64 = match op {
                                PLUSOP => fb.ins().iadd(a64, b64),
                                MINUSOP => fb.ins().isub(a64, b64),
                                TIMESOP => fb.ins().imul(a64, b64),
                                _ => unreachable!(),
                            };
                            let bias = fb.ins().iconst(types::I64, i32::MAX as i64);
                            let shifted = fb.ins().iadd(r64, bias);
                            let max_u = fb.ins().iconst(types::I64, 0xffff_fffe_i64);
                            let ovf = fb.ins().icmp(IntCC::UnsignedGreaterThan, shifted, max_u);
                            let ok_blk = fb.create_block();
                            fb.ins().brif(ovf, deopt, &[], ok_blk, &[]);
                            fb.switch_to_block(ok_blk);
                            fb.ins().ireduce(types::I32, r64)
                        } else {
                            let deopt = if matches!(op, POWOP | MODOP)
                                || (tb != JType::Real && tc != JType::Real && op != DIVOP)
                            {
                                make_deopt(pc, &mut fb)
                            } else {
                                // Unreachable dummy block not needed; `emit_arith` only uses `deopt` on
                                // POWOP/MODOP/int-arith, which are covered above.
                                ins_blks[rel]
                            };
                            emit_arith_mode(
                                &mut fb, ctx_ptr, op, vb, tb, vc, tc, bc_arith, deopt, pow_ref, fmod_ref, floor_ref,
                            )
                        };
                        write_reg(&mut fb, ins.a, res_ty, res);
                    }
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::Arith1 => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                    if tb == JType::Complex {
                        let re = fb.use_var(reg_f64[ins.b as usize]);
                        let im = fb.use_var(reg_im_f64[ins.b as usize]);
                        if ins.g as u8 == PLUSOP {
                            fb.def_var(reg_f64[ins.a as usize], re);
                            fb.def_var(reg_im_f64[ins.a as usize], im);
                        } else {
                            let deopt = make_deopt(pc, &mut fb);
                            let nan_r = fb.ins().fcmp(FloatCC::Unordered, re, re);
                            let nan_i = fb.ins().fcmp(FloatCC::Unordered, im, im);
                            let any_nan = fb.ins().bor(nan_r, nan_i);
                            let ok_blk = fb.create_block();
                            fb.ins().brif(any_nan, deopt, &[], ok_blk, &[]);
                            fb.switch_to_block(ok_blk);
                            let nr = fb.ins().fneg(re);
                            let ni = fb.ins().fneg(im);
                            fb.def_var(reg_f64[ins.a as usize], nr);
                            fb.def_var(reg_im_f64[ins.a as usize], ni);
                        }
                    } else {
                        let vb = read_reg(&mut fb, ins.b, tb);
                        let res_ty = if tb == JType::Real { JType::Real } else { JType::Int };
                        let res = if ins.g as u8 == PLUSOP {
                            vb
                        } else if tb == JType::Real {
                            fb.ins().fneg(vb)
                        } else {
                            // Int negation: NA_INTEGER stays NA_INTEGER.
                            let na = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                            let is_na = fb.ins().icmp(IntCC::Equal, vb, na);
                            let neg = fb.ins().ineg(vb);
                            fb.ins().select(is_na, na, neg)
                        };
                        write_reg(&mut fb, ins.a, res_ty, res);
                    }
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::Math1 => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let arg2 = if ins.c == 2 {
                        let tc = rtypes[(ins.b + 1) as usize].and_then(RegValKind::scalar_ty).unwrap();
                        Some((read_reg(&mut fb, ins.b + 1, tc), tc))
                    } else {
                        None
                    };
                    let deopt = make_deopt(pc, &mut fb);
                    let res = emit_math1(&mut fb, ctx_ptr, ins.g, vb, tb, arg2, deopt, math1_ref, logbase_ref);
                    write_reg(&mut fb, ins.a, JType::Real, res);
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::Relop => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let tc = rtypes[ins.c as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let vc = read_reg(&mut fb, ins.c, tc);
                    let fb_fact = facts.reg_facts_before[rel][ins.b as usize];
                    let fc_fact = facts.reg_facts_before[rel][ins.c as usize];
                    let res = if matches!(tb, JType::Int | JType::Lgl)
                        && matches!(tc, JType::Int | JType::Lgl)
                        && fb_fact.non_na
                        && fc_fact.non_na
                    {
                        let cc = match ins.g as u8 {
                            EQOP => IntCC::Equal,
                            NEOP => IntCC::NotEqual,
                            LTOP => IntCC::SignedLessThan,
                            LEOP => IntCC::SignedLessThanOrEqual,
                            GEOP => IntCC::SignedGreaterThanOrEqual,
                            GTOP => IntCC::SignedGreaterThan,
                            _ => unreachable!(),
                        };
                        let cmp = fb.ins().icmp(cc, vb, vc);
                        fb.ins().uextend(types::I32, cmp)
                    } else {
                        emit_relop(&mut fb, ins.g as u8, vb, tb, vc, tc)
                    };
                    write_reg(&mut fb, ins.a, JType::Lgl, res);
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::Not => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let lgl = emit_to_lgl(&mut fb, vb, tb);
                    let na = fb.ins().iconst(types::I32, NA_LOGICAL as i64);
                    let is_na = fb.ins().icmp(IntCC::Equal, lgl, na);
                    let zero = fb.ins().iconst(types::I32, 0);
                    let is_zero = fb.ins().icmp(IntCC::Equal, lgl, zero);
                    let inv = fb.ins().uextend(types::I32, is_zero);
                    let res = fb.ins().select(is_na, na, inv);
                    write_reg(&mut fb, ins.a, JType::Lgl, res);
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::Logic => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let tc = rtypes[ins.c as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let lb = emit_to_lgl(&mut fb, vb, tb);
                    let vc = read_reg(&mut fb, ins.c, tc);
                    let lc = emit_to_lgl(&mut fb, vc, tc);
                    let res = emit_logic(&mut fb, ins.g == 1, lb, lc);
                    write_reg(&mut fb, ins.a, JType::Lgl, res);
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::AndOr1 => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let lb = emit_to_lgl(&mut fb, vb, tb);
                    write_reg(&mut fb, ins.a, JType::Lgl, lb);
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    let dec_val = if ins.c == 1 { 0 } else { 1 };
                    let dec = fb.ins().icmp_imm_s(IntCC::Equal, lb, dec_val);
                    let tgt = ins.target();
                    let raw_tgt = if tgt >= plan.head && tgt <= plan.end {
                        ins_blks[tgt - plan.head]
                    } else {
                        get_exit_blk(tgt, &mut exit_blks, &mut fb)
                    };
                    let tgt_blk = emit_edge_target(&mut fb, pc, tgt, raw_tgt);
                    let fall_blk = emit_edge_target(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                    fb.ins().brif(dec, tgt_blk, &[], fall_blk, &[]);
                }
                Op::AndOr2 => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let lb = emit_to_lgl(&mut fb, vb, tb);
                    let prev = read_reg(&mut fb, ins.a, JType::Lgl);
                    let decides = if ins.c == 1 {
                        let is_zero = fb.ins().icmp_imm_s(IntCC::Equal, lb, 0);
                        let is_na = fb.ins().icmp_imm_s(IntCC::Equal, lb, NA_LOGICAL as i64);
                        fb.ins().bor(is_zero, is_na)
                    } else {
                        fb.ins().icmp_imm_s(IntCC::NotEqual, lb, 0)
                    };
                    let res = fb.ins().select(decides, lb, prev);
                    write_reg(&mut fb, ins.a, JType::Lgl, res);
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::BrFalse => {
                    let tb = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let tgt = ins.target();
                    let raw_false = if tgt >= plan.head && tgt <= plan.end {
                        ins_blks[tgt - plan.head]
                    } else {
                        get_exit_blk(tgt, &mut exit_blks, &mut fb)
                    };
                    let false_blk = emit_edge_target(&mut fb, pc, tgt, raw_false);
                    let cont_blk = emit_edge_target(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                    match tb {
                        JType::Lgl | JType::Int => {
                            if !facts.reg_facts_before[rel][ins.b as usize].non_na {
                                let deopt = make_deopt(pc, &mut fb);
                                let is_na = fb.ins().icmp_imm_s(IntCC::Equal, vb, NA_LOGICAL as i64);
                                let check_blk = fb.create_block();
                                fb.ins().brif(is_na, deopt, &[], check_blk, &[]);
                                fb.switch_to_block(check_blk);
                            }
                            let is_false = fb.ins().icmp_imm_s(IntCC::Equal, vb, 0);
                            fb.ins().brif(is_false, false_blk, &[], cont_blk, &[]);
                        }
                        JType::Real => {
                            let deopt = make_deopt(pc, &mut fb);
                            let is_nan = fb.ins().fcmp(FloatCC::Unordered, vb, vb);
                            let check_blk = fb.create_block();
                            fb.ins().brif(is_nan, deopt, &[], check_blk, &[]);
                            fb.switch_to_block(check_blk);
                            let z = fb.ins().f64const(0.0);
                            let is_false = fb.ins().fcmp(FloatCC::Equal, vb, z);
                            fb.ins().brif(is_false, false_blk, &[], cont_blk, &[]);
                        }
                        _ => unreachable!(),
                    }
                }
                Op::Jmp => {
                    let tgt = ins.target();
                    let blk = if tgt >= plan.head && tgt <= plan.end {
                        ins_blks[tgt - plan.head]
                    } else {
                        get_exit_blk(tgt, &mut exit_blks, &mut fb)
                    };
                    emit_edge_jump(&mut fb, pc, tgt, blk);
                }
                Op::BackJmp => {
                    let tgt = ins.target();
                    let raw_tgt = if tgt >= plan.head && tgt <= plan.end {
                        ins_blks[tgt - plan.head]
                    } else {
                        get_exit_blk(tgt, &mut exit_blks, &mut fb)
                    };
                    let tgt_blk = emit_edge_target(&mut fb, pc, tgt, raw_tgt);
                    // When this back-edge jumps straight to a single-loop `ForStep`
                    // header (which already polls `BC_CHECK_SIGINT_LOOP(idx)` every
                    // 1024 iterations) and no out-of-line call mutates `bc_evalcount`,
                    // skip the redundant second poll check per iteration.
                    if tgt == plan.head && can_stripmine {
                        fb.ins().jump(tgt_blk, &[]);
                    } else {
                        let deopt = make_deopt(pc, &mut fb);
                        // `bc_evalcount` tick (poll helper every 1024 back-edges,
                        // matching GNU R's `BC_CHECK_SIGINT`). Pure native loops
                        // never allocate, so `GC_DUE` cannot become set mid-loop.
                        let cnt = fb.use_var(bc_cnt_var);
                        let cnt1 = fb.ins().iadd_imm_s(cnt, 1);
                        let over = fb.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, cnt1, 1023);
                        let fast_store = fb.create_block();
                        let slow_poll = fb.create_block();
                        fb.ins().brif(over, slow_poll, &[], fast_store, &[]);
                        fb.switch_to_block(fast_store);
                        fb.def_var(bc_cnt_var, cnt1);
                        fb.ins().jump(tgt_blk, &[]);
                        fb.switch_to_block(slow_poll);
                        let cx_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
                        let call = fb.ins().call(poll_ref, &[cx_p]);
                        let need_vm = fb.inst_results(call)[0];
                        let reset_blk = fb.create_block();
                        let need_b = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm, 0);
                        fb.ins().brif(need_b, deopt, &[], reset_blk, &[]);
                        fb.switch_to_block(reset_blk);
                        let z = fb.ins().iconst(types::I32, 0);
                        fb.def_var(bc_cnt_var, z);
                        fb.ins().jump(tgt_blk, &[]);
                    }
                }
                Op::ForPrep => {
                    let fidx = plan.for_map[&ins.a];
                    let fspec = plan.fors[fidx];
                    let z64 = fb.ins().iconst(types::I64, 0);
                    let zptr = fb.ins().iconst(ptr_ty, 0);
                    let one64 = fb.ins().iconst(types::I64, 1);
                    if let Some(svi) = fspec.src_var {
                        let bidx = plan.vars[svi].buf_idx;
                        let flen = vec_len[bidx];
                        // Deopt on empty vector so VM `for_prep` sets the loop variable to `NULL`.
                        let deopt = make_deopt(pc, &mut fb);
                        let empty = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, flen, 0);
                        let ok_blk = fb.create_block();
                        fb.ins().brif(empty, deopt, &[], ok_blk, &[]);
                        fb.switch_to_block(ok_blk);
                        fb.def_var(for_idx[fidx], z64);
                        fb.def_var(for_len[fidx], flen);
                        fb.def_var(for_stepped[fidx], z64);
                        fb.def_var(for_active[fidx], one64);
                        match plan.vars[svi].ty {
                            JType::VecInt | JType::VecReal | JType::MatInt | JType::MatReal => {
                                fb.def_var(for_data[fidx], vec_data[bidx]);
                                fb.def_var(for_start[fidx], z64);
                                fb.def_var(for_step[fidx], z64);
                            }
                            JType::CompactInt | JType::CompactReal => {
                                fb.def_var(for_data[fidx], zptr);
                                fb.def_var(for_start[fidx], vec_start[bidx]);
                                fb.def_var(for_step[fidx], vec_step[bidx]);
                            }
                            _ => unreachable!(),
                        }
                    } else {
                        let start = fb.use_var(reg_seq_start[ins.a as usize]);
                        let flen = fb.use_var(reg_seq_len[ins.a as usize]);
                        let step = fb.use_var(reg_seq_step[ins.a as usize]);
                        fb.def_var(for_idx[fidx], z64);
                        fb.def_var(for_len[fidx], flen);
                        fb.def_var(for_start[fidx], start);
                        fb.def_var(for_step[fidx], step);
                        fb.def_var(for_data[fidx], zptr);
                        fb.def_var(for_stepped[fidx], z64);
                        fb.def_var(for_active[fidx], one64);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::ForStep => {
                    let fidx = plan.for_map[&ins.a];
                    let fspec = plan.fors[fidx];
                    let deopt = make_deopt(pc, &mut fb);
                    let tgt = ins.target();
                    let raw_exit = if tgt >= plan.head && tgt <= plan.end {
                        ins_blks[tgt - plan.head]
                    } else {
                        get_exit_blk(tgt, &mut exit_blks, &mut fb)
                    };
                    let exit_blk = emit_edge_target(&mut fb, pc, tgt, raw_exit);

                    let idx = if can_stripmine && fidx == 0 {
                        let ch = chunk_head.unwrap();
                        let outer_len = outer_for_len[0].unwrap();
                        // Emit outer 1024-iteration chunk header (cold: runs once per 1024 iters).
                        fb.switch_to_block(ch);
                        let c_idx = fb.use_var(for_idx[0]);
                        let c_done = fb.ins().icmp(IntCC::SignedGreaterThanOrEqual, c_idx, outer_len);
                        let c_poll_check = fb.create_block();
                        fb.ins().brif(c_done, exit_blk, &[], c_poll_check, &[]);

                        fb.switch_to_block(c_poll_check);
                        let masked = fb.ins().band_imm_s(c_idx, 1023);
                        let at_tick = fb.ins().icmp_imm_s(IntCC::Equal, masked, 0);
                        let c_poll_blk = fb.create_block();
                        let c_enter_blk = fb.create_block();
                        fb.ins().brif(at_tick, c_poll_blk, &[], c_enter_blk, &[]);

                        fb.switch_to_block(c_poll_blk);
                        let cx_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
                        let call = fb.ins().call(poll_ref, &[cx_p]);
                        let need_vm = fb.inst_results(call)[0];
                        let need_b = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm, 0);
                        let c_reset_bc = fb.create_block();
                        fb.ins().brif(need_b, deopt, &[], c_reset_bc, &[]);

                        fb.switch_to_block(c_reset_bc);
                        let z32 = fb.ins().iconst(types::I32, 0);
                        fb.def_var(bc_cnt_var, z32);
                        fb.ins().jump(c_enter_blk, &[]);

                        fb.switch_to_block(c_enter_blk);
                        let mask1023 = fb.ins().iconst(types::I64, 1023);
                        let hi = fb.ins().bor(c_idx, mask1023);
                        let next_tick = fb.ins().iadd_imm_s(hi, 1);
                        let lt_len = fb.ins().icmp(IntCC::SignedLessThan, outer_len, next_tick);
                        let cend = fb.ins().select(lt_len, outer_len, next_tick);
                        fb.def_var(chunk_end_var, cend);
                        let one64 = fb.ins().iconst(types::I64, 1);
                        fb.def_var(for_stepped[0], one64);
                        if let Some(dv) = var_dirty_cl[fspec.var_idx] {
                            let one8 = fb.ins().iconst(types::I8, 1);
                            fb.def_var(dv, one8);
                        }
                        fb.ins().jump(ins_blks[0], &[]);

                        // Hot inner loop header: ONE compare+branch against `chunk_end`,
                        // zero `band 1023`, zero `call poll_ref` inside the inner loop!
                        fb.switch_to_block(ins_blks[0]);
                        let idx = fb.use_var(for_idx[0]);
                        let cend_v = fb.use_var(chunk_end_var);
                        let chunk_done = fb.ins().icmp(IntCC::SignedGreaterThanOrEqual, idx, cend_v);
                        let step_blk = fb.create_block();
                        fb.ins().brif(chunk_done, ch, &[], step_blk, &[]);

                        fb.switch_to_block(step_blk);
                        fb.def_var(for0_cur_idx_var, idx);
                        let idx1 = fb.ins().iadd_imm_s(idx, 1);
                        fb.def_var(for_idx[0], idx1);
                        idx
                    } else {
                        let idx = fb.use_var(for_idx[fidx]);
                        let flen = outer_for_len[fidx].unwrap_or_else(|| fb.use_var(for_len[fidx]));
                        let done = fb.ins().icmp(IntCC::SignedGreaterThanOrEqual, idx, flen);
                        let step_blk = fb.create_block();
                        fb.ins().brif(done, exit_blk, &[], step_blk, &[]);
                        fb.switch_to_block(step_blk);

                        // `BC_CHECK_SIGINT_LOOP(idx)`: every 1024 steps, check poll helper BEFORE advancing.
                        let masked = fb.ins().band_imm_s(idx, 1023);
                        let at_tick = fb.ins().icmp_imm_s(IntCC::Equal, masked, 0);
                        let tick_blk = fb.create_block();
                        let load_blk = fb.create_block();
                        fb.ins().brif(at_tick, tick_blk, &[], load_blk, &[]);

                        fb.switch_to_block(tick_blk);
                        if fspec.is_inner {
                            // Skip poll on the initial `idx == 0` step of an inner `for` loop
                            // inside this cold block so the hot loop pays zero extra instructions.
                            let idx_z = fb.ins().icmp_imm_s(IntCC::Equal, idx, 0);
                            let do_poll = fb.create_block();
                            fb.ins().brif(idx_z, load_blk, &[], do_poll, &[]);
                            fb.switch_to_block(do_poll);
                        }
                        let cx_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
                        let call = fb.ins().call(poll_ref, &[cx_p]);
                        let need_vm = fb.inst_results(call)[0];
                        let need_b = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm, 0);
                        let tick_ok = fb.create_block();
                        fb.ins().brif(need_b, deopt, &[], tick_ok, &[]);
                        fb.switch_to_block(tick_ok);
                        let z = fb.ins().iconst(types::I32, 0);
                        fb.def_var(bc_cnt_var, z);
                        fb.ins().jump(load_blk, &[]);

                        fb.switch_to_block(load_blk);
                        let idx1 = fb.ins().iadd_imm_s(idx, 1);
                        fb.def_var(for_idx[fidx], idx1);
                        let one64 = fb.ins().iconst(types::I64, 1);
                        fb.def_var(for_stepped[fidx], one64);
                        idx
                    };

                    let elem = if fspec.is_inner {
                        if let Some(svi) = fspec.src_var {
                            match plan.vars[svi].ty {
                                JType::VecInt | JType::MatInt => {
                                    let data_p = fb.use_var(for_data[fidx]);
                                    let off = fb.ins().ishl_imm_s(idx, 2);
                                    let addr = fb.ins().iadd(data_p, off);
                                    fb.ins().load(types::I32, MemFlagsData::trusted(), addr, 0)
                                }
                                JType::VecReal | JType::MatReal => {
                                    let data_p = fb.use_var(for_data[fidx]);
                                    let off = fb.ins().ishl_imm_s(idx, 3);
                                    let addr = fb.ins().iadd(data_p, off);
                                    fb.ins().load(types::F64, MemFlagsData::trusted(), addr, 0)
                                }
                                JType::CompactInt => {
                                    let start = fb.use_var(for_start[fidx]);
                                    let step = fb.use_var(for_step[fidx]);
                                    let delta = fb.ins().imul(idx, step);
                                    let val64 = fb.ins().iadd(start, delta);
                                    fb.ins().ireduce(types::I32, val64)
                                }
                                JType::CompactReal => {
                                    let s_raw = fb.use_var(for_start[fidx]);
                                    let t_raw = fb.use_var(for_step[fidx]);
                                    let start_f = fb.ins().bitcast(types::F64, MemFlagsData::new(), s_raw);
                                    let step_f = fb.ins().bitcast(types::F64, MemFlagsData::new(), t_raw);
                                    let idx_f = fb.ins().fcvt_from_sint(types::F64, idx);
                                    let delta = fb.ins().fmul(idx_f, step_f);
                                    fb.ins().fadd(start_f, delta)
                                }
                                _ => unreachable!(),
                            }
                        } else {
                            // Virtual compact integer sequence (`:` / `seq_*`).
                            let start = fb.use_var(for_start[fidx]);
                            let step = fb.use_var(for_step[fidx]);
                            let delta = fb.ins().imul(idx, step);
                            let val64 = fb.ins().iadd(start, delta);
                            match fspec.elem_ty {
                                JType::Int => fb.ins().ireduce(types::I32, val64),
                                JType::Real => fb.ins().fcvt_from_sint(types::F64, val64),
                                _ => unreachable!(),
                            }
                        }
                    } else if fidx == 0 && (fast_flags & FAST_FOR0_UNIT_INT != 0) {
                        // Specialized compact unit-step outer `for`: zero `data_p == 0`
                        // branch and zero `imul`.
                        let start = outer_for_start[0].unwrap();
                        let val64 = fb.ins().iadd(start, idx);
                        fb.ins().ireduce(types::I32, val64)
                    } else {
                        let data_p = outer_for_data[fidx].unwrap_or_else(|| fb.use_var(for_data[fidx]));
                        let is_compact = fb.ins().icmp_imm_s(IntCC::Equal, data_p, 0);
                        let compact_blk = fb.create_block();
                        let std_blk = fb.create_block();
                        let join_blk = fb.create_block();
                        fb.append_block_param(join_blk, cl_type(fspec.elem_ty));
                        fb.ins().brif(is_compact, compact_blk, &[], std_blk, &[]);

                        fb.switch_to_block(compact_blk);
                        let start = outer_for_start[fidx].unwrap_or_else(|| fb.use_var(for_start[fidx]));
                        let step = outer_for_step[fidx].unwrap_or_else(|| fb.use_var(for_step[fidx]));
                        let delta = fb.ins().imul(idx, step);
                        let val64 = fb.ins().iadd(start, delta);
                        let cval = match fspec.elem_ty {
                            JType::Int => fb.ins().ireduce(types::I32, val64),
                            JType::Real => fb.ins().fcvt_from_sint(types::F64, val64),
                            _ => unreachable!(),
                        };
                        fb.ins().jump(join_blk, &[cval.into()]);

                        fb.switch_to_block(std_blk);
                        let sval = match fspec.elem_ty {
                            JType::Int => {
                                let off = fb.ins().ishl_imm_s(idx, 2);
                                let addr = fb.ins().iadd(data_p, off);
                                fb.ins().load(types::I32, MemFlagsData::trusted(), addr, 0)
                            }
                            JType::Real => {
                                let off = fb.ins().ishl_imm_s(idx, 3);
                                let addr = fb.ins().iadd(data_p, off);
                                fb.ins().load(types::F64, MemFlagsData::trusted(), addr, 0)
                            }
                            _ => unreachable!(),
                        };
                        fb.ins().jump(join_blk, &[sval.into()]);

                        fb.switch_to_block(join_blk);
                        fb.block_params(join_blk)[0]
                    };
                    fb.def_var(var_cl[fspec.var_idx].unwrap(), elem);
                    if !(can_stripmine && fidx == 0)
                        && let Some(dv) = var_dirty_cl[fspec.var_idx]
                    {
                        let one8 = fb.ins().iconst(types::I8, 1);
                        fb.def_var(dv, one8);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::ForDone => {
                    let fidx = plan.for_map[&ins.a];
                    let z64 = fb.ins().iconst(types::I64, 0);
                    fb.def_var(for_active[fidx], z64);
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::StartSubset => {
                    // Guarded at loop entry: plain non-object vector never dispatches.
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::DfltSubset => {
                    let vi = match rtypes[ins.b as usize] {
                        Some(RegValKind::VecVar(vi)) => vi,
                        _ => unreachable!(),
                    };
                    let bidx = plan.vars[vi].buf_idx;
                    let vdata = vec_data[bidx];
                    let vlen = vec_len[bidx];
                    if ins.c == 3 {
                        // 2D matrix indexing: `m[i, j]` / `m[[i, j]]`.
                        let r_ty = rtypes[(ins.b + 1) as usize].and_then(RegValKind::scalar_ty).unwrap();
                        let c_ty = rtypes[(ins.b + 2) as usize].and_then(RegValKind::scalar_ty).unwrap();
                        let r_val = read_reg(&mut fb, ins.b + 1, r_ty);
                        let c_val = read_reg(&mut fb, ins.b + 2, c_ty);
                        let deopt = make_deopt(pc, &mut fb);
                        let nrow = vec_start[bidx];
                        let ncol = vec_step[bidx];
                        let r0 = emit_bounds_check(&mut fb, r_val, r_ty, nrow, deopt);
                        let c0 = emit_bounds_check(&mut fb, c_val, c_ty, ncol, deopt);
                        let col_off = fb.ins().imul(c0, nrow);
                        let idx0 = fb.ins().iadd(r0, col_off);
                        match plan.vars[vi].ty {
                            JType::MatReal => {
                                let boff = fb.ins().ishl_imm_s(idx0, 3);
                                let addr = fb.ins().iadd(vdata, boff);
                                let val = fb.ins().load(types::F64, MemFlagsData::trusted(), addr, 0);
                                write_reg(&mut fb, ins.a, JType::Real, val);
                            }
                            JType::MatInt => {
                                let boff = fb.ins().ishl_imm_s(idx0, 2);
                                let addr = fb.ins().iadd(vdata, boff);
                                let val = fb.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
                                write_reg(&mut fb, ins.a, JType::Int, val);
                            }
                            JType::MatLgl => {
                                let boff = fb.ins().ishl_imm_s(idx0, 2);
                                let addr = fb.ins().iadd(vdata, boff);
                                let val = fb.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
                                write_reg(&mut fb, ins.a, JType::Lgl, val);
                            }
                            _ => unreachable!(),
                        }
                    } else if matches!(rtypes[(ins.b + 1) as usize], Some(RegValKind::Seq)) {
                        let deopt = make_deopt(pc, &mut fb);
                        let s = fb.use_var(reg_seq_start[(ins.b + 1) as usize]);
                        let l = fb.use_var(reg_seq_len[(ins.b + 1) as usize]);
                        let st = fb.use_var(reg_seq_step[(ins.b + 1) as usize]);
                        let l_m1 = fb.ins().iadd_imm_s(l, -1);
                        let delta = fb.ins().imul(l_m1, st);
                        let e = fb.ins().iadd(s, delta);
                        let s_lo = fb.ins().icmp_imm_s(IntCC::SignedLessThan, s, 1);
                        let s_hi = fb.ins().icmp(IntCC::SignedGreaterThan, s, vlen);
                        let e_lo = fb.ins().icmp_imm_s(IntCC::SignedLessThan, e, 1);
                        let e_hi = fb.ins().icmp(IntCC::SignedGreaterThan, e, vlen);
                        let bad1 = fb.ins().bor(s_lo, s_hi);
                        let bad2 = fb.ins().bor(e_lo, e_hi);
                        let bad = fb.ins().bor(bad1, bad2);
                        let ok_blk = fb.create_block();
                        fb.ins().brif(bad, deopt, &[], ok_blk, &[]);
                        fb.switch_to_block(ok_blk);
                        fb.def_var(reg_seq_start[ins.a as usize], s);
                        fb.def_var(reg_seq_len[ins.a as usize], l);
                        fb.def_var(reg_seq_step[ins.a as usize], st);
                    } else {
                        let idx_ty = rtypes[(ins.b + 1) as usize].and_then(RegValKind::scalar_ty).unwrap();
                        let idx_val = read_reg(&mut fb, ins.b + 1, idx_ty);
                        if plan.vars[vi].ty == JType::VecList {
                            let deopt = make_deopt(pc, &mut fb);
                            let voff = (bidx as i32) * VEC_DESC_SIZE;
                            let cur_len =
                                fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_LEN);
                            let idx0 = emit_bounds_check(&mut fb, idx_val, idx_ty, cur_len, deopt);
                            let idx1 = fb.ins().iadd_imm_s(idx0, 1);
                            let vd_ptr = fb.ins().iadd_imm_s(vecs_ptr, voff as i64);
                            let elem_ty = plan.list_reads[&pc];
                            let ty_c = fb.ins().iconst(types::I32, elem_ty as i64);
                            let out_off = (ins.a as i64) * 8;
                            let out_ptr = fb.ins().iadd_imm_s(regs_out_ptr, out_off);
                            let call = fb.ins().call(list_get_ref, &[vd_ptr, idx1, ty_c, out_ptr]);
                            let fail = fb.inst_results(call)[0];
                            let fail_b = fb.ins().icmp_imm_s(IntCC::NotEqual, fail, 0);
                            let ok_blk = fb.create_block();
                            fb.ins().brif(fail_b, deopt, &[], ok_blk, &[]);
                            fb.switch_to_block(ok_blk);
                            let val = match elem_ty {
                                JType::Real => fb.ins().load(types::F64, MemFlagsData::trusted(), out_ptr, 0),
                                JType::Int | JType::Lgl => {
                                    fb.ins().load(types::I32, MemFlagsData::trusted(), out_ptr, 0)
                                }
                                _ => unreachable!(),
                            };
                            write_reg(&mut fb, ins.a, elem_ty, val);
                        } else {
                            let bce_elided = (fast_flags & FAST_FOR0_BCE != 0)
                                && facts.bce_read_vars[vi]
                                && idx_ty == JType::Int
                                && facts.reg_facts_before[rel][(ins.b + 1) as usize].is_for0;
                            let (base_ptr, idx0) = if bce_elided && let Some(bptr) = vec_bce_base[bidx] {
                                (bptr, fb.use_var(for0_cur_idx_var))
                            } else if bce_elided {
                                let idx64 = fb.ins().sextend(types::I64, idx_val);
                                (vdata, fb.ins().iadd_imm_s(idx64, -1))
                            } else {
                                let deopt = make_deopt(pc, &mut fb);
                                (vdata, emit_bounds_check(&mut fb, idx_val, idx_ty, vlen, deopt))
                            };
                            match plan.vars[vi].ty {
                                JType::VecReal | JType::MatReal => {
                                    let boff = fb.ins().ishl_imm_s(idx0, 3);
                                    let addr = fb.ins().iadd(base_ptr, boff);
                                    let val = fb.ins().load(types::F64, MemFlagsData::trusted(), addr, 0);
                                    write_reg(&mut fb, ins.a, JType::Real, val);
                                }
                                JType::VecInt | JType::MatInt => {
                                    let boff = fb.ins().ishl_imm_s(idx0, 2);
                                    let addr = fb.ins().iadd(base_ptr, boff);
                                    let val = fb.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
                                    write_reg(&mut fb, ins.a, JType::Int, val);
                                }
                                JType::VecLgl | JType::MatLgl => {
                                    let boff = fb.ins().ishl_imm_s(idx0, 2);
                                    let addr = fb.ins().iadd(base_ptr, boff);
                                    let val = fb.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
                                    write_reg(&mut fb, ins.a, JType::Lgl, val);
                                }
                                JType::CompactInt => {
                                    let delta = fb.ins().imul(idx0, vec_step[bidx]);
                                    let val64 = fb.ins().iadd(vec_start[bidx], delta);
                                    let val = fb.ins().ireduce(types::I32, val64);
                                    write_reg(&mut fb, ins.a, JType::Int, val);
                                }
                                JType::CompactReal => {
                                    let start_f = fb.ins().bitcast(types::F64, MemFlagsData::new(), vec_start[bidx]);
                                    let step_f = fb.ins().bitcast(types::F64, MemFlagsData::new(), vec_step[bidx]);
                                    let idx_f = fb.ins().fcvt_from_sint(types::F64, idx0);
                                    let delta = fb.ins().fmul(idx_f, step_f);
                                    let val = fb.ins().fadd(start_f, delta);
                                    write_reg(&mut fb, ins.a, JType::Real, val);
                                }
                                _ => unreachable!(),
                            }
                        }
                    }
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::BcAssign => {
                    let sa = &plan.subassigns[&pc];
                    let bidx = plan.vars[sa.target_var].buf_idx;
                    let writable_hoisted = (fast_flags & FAST_FOR0_BCE != 0) && facts.bce_write_vars[sa.target_var];
                    if !writable_hoisted {
                        let deopt = make_deopt(pc, &mut fb);
                        // Check `writable != 0` (unshared, untraced, and `!cx.no_inplace()`).
                        let writable = vec_writable[bidx];
                        let not_w = fb.ins().icmp_imm_s(IntCC::Equal, writable, 0);
                        let w_ok = fb.create_block();
                        fb.ins().brif(not_w, deopt, &[], w_ok, &[]);
                        fb.switch_to_block(w_ok);
                    }

                    let vdata = vec_data[bidx];
                    let vlen = vec_len[bidx];
                    match &sa.idx {
                        SubassignIdx::Scalar(idx_expr) => {
                            let idx_ty = idx_expr.ty(&plan.vars).unwrap();
                            let bce_elided = writable_hoisted
                                && matches!(idx_expr, ScalarExpr::Var(iv) if Some(*iv) == facts.outer_for_var);
                            let idx_val = if bce_elided {
                                let ScalarExpr::Var(iv) = *idx_expr else { unreachable!() };
                                fb.use_var(var_cl[iv].unwrap())
                            } else {
                                let deopt = make_deopt(pc, &mut fb);
                                emit_scalar_expr(
                                    &mut fb, ctx_ptr, idx_expr, &plan.vars, &var_cl, &vec_data, &vec_len, &vec_start,
                                    &vec_step, deopt, pow_ref, fmod_ref, floor_ref,
                                )
                            };
                            let rhs_ty = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                            let rhs = read_reg(&mut fb, ins.b, rhs_ty);
                            if plan.vars[sa.target_var].ty == JType::VecList {
                                let deopt = make_deopt(pc, &mut fb);
                                // Bound against `vec_start[bidx]` (`truelen` capacity): growing
                                // past capacity deopts to the VM for `enlarge_vector`.
                                let idx0 = emit_bounds_check(&mut fb, idx_val, idx_ty, vec_start[bidx], deopt);
                                let idx1 = fb.ins().iadd_imm_s(idx0, 1);
                                let voff = (bidx as i64) * (VEC_DESC_SIZE as i64);
                                let vd_ptr = fb.ins().iadd_imm_s(vecs_ptr, voff);
                                let raw = match rhs_ty {
                                    JType::Real => fb.ins().bitcast(types::I64, MemFlagsData::new(), rhs),
                                    JType::Int | JType::Lgl => fb.ins().uextend(types::I64, rhs),
                                    _ => unreachable!(),
                                };
                                let ty_code = if rhs_ty == JType::Lgl
                                    && plan.reg_lgl_prov_before[rel][ins.b as usize] == LglProv::Fresh
                                {
                                    3i64
                                } else {
                                    rhs_ty as i64
                                };
                                let ty_c = fb.ins().iconst(types::I32, ty_code);
                                let call = fb.ins().call(list_set_ref, &[ctx_ptr, vd_ptr, idx1, raw, ty_c]);
                                let fail = fb.inst_results(call)[0];
                                let fail_b = fb.ins().icmp_imm_s(IntCC::NotEqual, fail, 0);
                                let ok_blk = fb.create_block();
                                fb.ins().brif(fail_b, deopt, &[], ok_blk, &[]);
                                fb.switch_to_block(ok_blk);
                            } else {
                                let (base_ptr, idx0) = if bce_elided && let Some(bptr) = vec_bce_base[bidx] {
                                    (bptr, fb.use_var(for0_cur_idx_var))
                                } else if bce_elided {
                                    let idx64 = fb.ins().sextend(types::I64, idx_val);
                                    (vdata, fb.ins().iadd_imm_s(idx64, -1))
                                } else {
                                    let deopt = make_deopt(pc, &mut fb);
                                    (vdata, emit_bounds_check(&mut fb, idx_val, idx_ty, vlen, deopt))
                                };
                                match plan.vars[sa.target_var].ty {
                                    JType::VecReal | JType::MatReal => {
                                        let rhs_f = if rhs_ty == JType::Real {
                                            rhs
                                        } else if facts.reg_facts_before[rel][ins.b as usize].non_na {
                                            fb.ins().fcvt_from_sint(types::F64, rhs)
                                        } else {
                                            emit_int_to_real(&mut fb, rhs)
                                        };
                                        let boff = fb.ins().ishl_imm_s(idx0, 3);
                                        let addr = fb.ins().iadd(base_ptr, boff);
                                        fb.ins().store(MemFlagsData::trusted(), rhs_f, addr, 0);
                                    }
                                    JType::VecInt | JType::VecLgl | JType::MatInt | JType::MatLgl => {
                                        let boff = fb.ins().ishl_imm_s(idx0, 2);
                                        let addr = fb.ins().iadd(base_ptr, boff);
                                        fb.ins().store(MemFlagsData::trusted(), rhs, addr, 0);
                                    }
                                    _ => unreachable!(),
                                }
                            }
                            write_reg(&mut fb, ins.a, rhs_ty, rhs);
                        }
                        SubassignIdx::Mat2(r_expr, c_expr) => {
                            let deopt = make_deopt(pc, &mut fb);
                            let nrow = vec_start[bidx];
                            let ncol = vec_step[bidx];
                            let r_ty = r_expr.ty(&plan.vars).unwrap();
                            let c_ty = c_expr.ty(&plan.vars).unwrap();
                            let r_val = emit_scalar_expr(
                                &mut fb, ctx_ptr, r_expr, &plan.vars, &var_cl, &vec_data, &vec_len, &vec_start,
                                &vec_step, deopt, pow_ref, fmod_ref, floor_ref,
                            );
                            let c_val = emit_scalar_expr(
                                &mut fb, ctx_ptr, c_expr, &plan.vars, &var_cl, &vec_data, &vec_len, &vec_start,
                                &vec_step, deopt, pow_ref, fmod_ref, floor_ref,
                            );
                            let r0 = emit_bounds_check(&mut fb, r_val, r_ty, nrow, deopt);
                            let c0 = emit_bounds_check(&mut fb, c_val, c_ty, ncol, deopt);
                            let col_off = fb.ins().imul(c0, nrow);
                            let idx0 = fb.ins().iadd(r0, col_off);
                            let rhs_ty = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                            let rhs = read_reg(&mut fb, ins.b, rhs_ty);
                            match plan.vars[sa.target_var].ty {
                                JType::MatReal => {
                                    let rhs_f =
                                        if rhs_ty == JType::Real { rhs } else { emit_int_to_real(&mut fb, rhs) };
                                    let boff = fb.ins().ishl_imm_s(idx0, 3);
                                    let addr = fb.ins().iadd(vdata, boff);
                                    fb.ins().store(MemFlagsData::trusted(), rhs_f, addr, 0);
                                }
                                JType::MatInt | JType::MatLgl => {
                                    let boff = fb.ins().ishl_imm_s(idx0, 2);
                                    let addr = fb.ins().iadd(vdata, boff);
                                    fb.ins().store(MemFlagsData::trusted(), rhs, addr, 0);
                                }
                                _ => unreachable!(),
                            }
                            write_reg(&mut fb, ins.a, rhs_ty, rhs);
                        }
                        SubassignIdx::Colon(e1, e2) => {
                            let deopt = make_deopt(pc, &mut fb);
                            let src_vi = match rtypes[ins.b as usize] {
                                Some(RegValKind::Slice(vi)) => vi,
                                _ => unreachable!(),
                            };
                            let t1 = e1.ty(&plan.vars).unwrap();
                            let t2 = e2.ty(&plan.vars).unwrap();
                            let v1 = emit_scalar_expr(
                                &mut fb, ctx_ptr, e1, &plan.vars, &var_cl, &vec_data, &vec_len, &vec_start, &vec_step,
                                deopt, pow_ref, fmod_ref, floor_ref,
                            );
                            let v2 = emit_scalar_expr(
                                &mut fb, ctx_ptr, e2, &plan.vars, &var_cl, &vec_data, &vec_len, &vec_start, &vec_step,
                                deopt, pow_ref, fmod_ref, floor_ref,
                            );
                            let d_start = emit_exact_i32_for_colon(&mut fb, v1, t1, deopt);
                            let d_end = emit_exact_i32_for_colon(&mut fb, v2, t2, deopt);
                            let d_le = fb.ins().icmp(IntCC::SignedLessThanOrEqual, d_start, d_end);
                            let pos1 = fb.ins().iconst(types::I64, 1);
                            let neg1 = fb.ins().iconst(types::I64, -1);
                            let d_step = fb.ins().select(d_le, pos1, neg1);
                            let diff_ab = fb.ins().isub(d_end, d_start);
                            let diff_ba = fb.ins().isub(d_start, d_end);
                            let d_span = fb.ins().select(d_le, diff_ab, diff_ba);
                            let d_len = fb.ins().iadd_imm_s(d_span, 1);

                            let s_start = fb.use_var(reg_seq_start[ins.b as usize]);
                            let s_len = fb.use_var(reg_seq_len[ins.b as usize]);
                            let s_step = fb.use_var(reg_seq_step[ins.b as usize]);

                            // Check matching lengths and 1..=vlen bounds on dst endpoints.
                            let len_ne = fb.ins().icmp(IntCC::NotEqual, d_len, s_len);
                            let d_lo1 = fb.ins().icmp_imm_s(IntCC::SignedLessThan, d_start, 1);
                            let d_hi1 = fb.ins().icmp(IntCC::SignedGreaterThan, d_start, vlen);
                            let d_lo2 = fb.ins().icmp_imm_s(IntCC::SignedLessThan, d_end, 1);
                            let d_hi2 = fb.ins().icmp(IntCC::SignedGreaterThan, d_end, vlen);
                            let b1 = fb.ins().bor(len_ne, d_lo1);
                            let b2 = fb.ins().bor(d_hi1, d_lo2);
                            let b3 = fb.ins().bor(b1, b2);
                            let bad = fb.ins().bor(b3, d_hi2);
                            let range_ok = fb.create_block();
                            fb.ins().brif(bad, deopt, &[], range_ok, &[]);
                            fb.switch_to_block(range_ok);

                            let elem_shift: i64 = if plan.vars[sa.target_var].ty == JType::VecReal { 3 } else { 2 };
                            let elem_ty =
                                if plan.vars[sa.target_var].ty == JType::VecReal { types::F64 } else { types::I32 };

                            if sa.target_var == src_vi {
                                // In-place reverse (`perm[a:b] <- perm[b:a]`): require exact reversal.
                                let s_lm1 = fb.ins().iadd_imm_s(s_len, -1);
                                let s_delta = fb.ins().imul(s_lm1, s_step);
                                let s_end = fb.ins().iadd(s_start, s_delta);
                                let neg_s_step = fb.ins().ineg(s_step);
                                let step_ne = fb.ins().icmp(IntCC::NotEqual, d_step, neg_s_step);
                                let start_ne = fb.ins().icmp(IntCC::NotEqual, d_start, s_end);
                                let not_rev = fb.ins().bor(step_ne, start_ne);
                                let rev_ok = fb.create_block();
                                fb.ins().brif(not_rev, deopt, &[], rev_ok, &[]);
                                fb.switch_to_block(rev_ok);

                                let lo0 = fb.ins().select(d_le, d_start, d_end);
                                let hi0 = fb.ins().select(d_le, d_end, d_start);
                                let lo_init = fb.ins().iadd_imm_s(lo0, -1);
                                let hi_init = fb.ins().iadd_imm_s(hi0, -1);
                                let loop_hdr = fb.create_block();
                                let loop_body = fb.create_block();
                                let loop_done = fb.create_block();
                                fb.append_block_param(loop_hdr, types::I64);
                                fb.append_block_param(loop_hdr, types::I64);
                                fb.ins().jump(loop_hdr, &[lo_init.into(), hi_init.into()]);

                                fb.switch_to_block(loop_hdr);
                                let lo = fb.block_params(loop_hdr)[0];
                                let hi = fb.block_params(loop_hdr)[1];
                                let keep = fb.ins().icmp(IntCC::SignedLessThan, lo, hi);
                                fb.ins().brif(keep, loop_body, &[], loop_done, &[]);

                                fb.switch_to_block(loop_body);
                                let lo_off = fb.ins().ishl_imm_s(lo, elem_shift);
                                let hi_off = fb.ins().ishl_imm_s(hi, elem_shift);
                                let lo_addr = fb.ins().iadd(vdata, lo_off);
                                let hi_addr = fb.ins().iadd(vdata, hi_off);
                                let a_val = fb.ins().load(elem_ty, MemFlagsData::trusted(), lo_addr, 0);
                                let b_val = fb.ins().load(elem_ty, MemFlagsData::trusted(), hi_addr, 0);
                                fb.ins().store(MemFlagsData::trusted(), b_val, lo_addr, 0);
                                fb.ins().store(MemFlagsData::trusted(), a_val, hi_addr, 0);
                                let lo1 = fb.ins().iadd_imm_s(lo, 1);
                                let hi1 = fb.ins().iadd_imm_s(hi, -1);
                                fb.ins().jump(loop_hdr, &[lo1.into(), hi1.into()]);

                                fb.switch_to_block(loop_done);
                            } else {
                                // Distinct vector variables: guard non-aliasing data pointers, then copy.
                                let src_data = vec_data[plan.vars[src_vi].buf_idx];
                                let aliased = fb.ins().icmp(IntCC::Equal, vdata, src_data);
                                let copy_ok = fb.create_block();
                                fb.ins().brif(aliased, deopt, &[], copy_ok, &[]);
                                fb.switch_to_block(copy_ok);

                                let d0_init = fb.ins().iadd_imm_s(d_start, -1);
                                let s0_init = fb.ins().iadd_imm_s(s_start, -1);
                                let zero = fb.ins().iconst(types::I64, 0);
                                let loop_hdr = fb.create_block();
                                let loop_body = fb.create_block();
                                let loop_done = fb.create_block();
                                fb.append_block_param(loop_hdr, types::I64);
                                fb.append_block_param(loop_hdr, types::I64);
                                fb.append_block_param(loop_hdr, types::I64);
                                fb.ins().jump(loop_hdr, &[zero.into(), d0_init.into(), s0_init.into()]);

                                fb.switch_to_block(loop_hdr);
                                let k = fb.block_params(loop_hdr)[0];
                                let di = fb.block_params(loop_hdr)[1];
                                let si = fb.block_params(loop_hdr)[2];
                                let keep = fb.ins().icmp(IntCC::SignedLessThan, k, d_len);
                                fb.ins().brif(keep, loop_body, &[], loop_done, &[]);

                                fb.switch_to_block(loop_body);
                                let d_off = fb.ins().ishl_imm_s(di, elem_shift);
                                let s_off = fb.ins().ishl_imm_s(si, elem_shift);
                                let d_addr = fb.ins().iadd(vdata, d_off);
                                let s_addr = fb.ins().iadd(src_data, s_off);
                                let val = fb.ins().load(elem_ty, MemFlagsData::trusted(), s_addr, 0);
                                fb.ins().store(MemFlagsData::trusted(), val, d_addr, 0);
                                let k1 = fb.ins().iadd_imm_s(k, 1);
                                let di1 = fb.ins().iadd(di, d_step);
                                let si1 = fb.ins().iadd(si, s_step);
                                fb.ins().jump(loop_hdr, &[k1.into(), di1.into(), si1.into()]);

                                fb.switch_to_block(loop_done);
                            }
                        }
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::CallBuiltin => {
                    let kind = plan.builtins[&pc];
                    match kind {
                        LoopBuiltin::Scalar(ScalarBuiltin::Length)
                            if matches!(rtypes[ins.b as usize], Some(RegValKind::VecVar(_))) =>
                        {
                            let vi = match rtypes[ins.b as usize] {
                                Some(RegValKind::VecVar(vi)) => vi,
                                _ => unreachable!(),
                            };
                            let bidx = plan.vars[vi].buf_idx;
                            let vlen = if plan.vars[vi].ty == JType::VecList {
                                let voff = (bidx as i32) * VEC_DESC_SIZE;
                                fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_LEN)
                            } else {
                                vec_len[bidx]
                            };
                            let deopt = make_deopt(pc, &mut fb);
                            let too_big = fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, vlen, i32::MAX as i64);
                            let ok_blk = fb.create_block();
                            fb.ins().brif(too_big, deopt, &[], ok_blk, &[]);
                            fb.switch_to_block(ok_blk);
                            let len32 = fb.ins().ireduce(types::I32, vlen);
                            write_reg(&mut fb, ins.a, JType::Int, len32);
                        }
                        LoopBuiltin::Scalar(ScalarBuiltin::Abs)
                            if matches!(rtypes[ins.b as usize], Some(RegValKind::Scalar(JType::Complex))) =>
                        {
                            let re = fb.use_var(reg_f64[ins.b as usize]);
                            let im = fb.use_var(reg_im_f64[ins.b as usize]);
                            let deopt = make_deopt(pc, &mut fb);
                            let nan_r = fb.ins().fcmp(FloatCC::Unordered, re, re);
                            let nan_i = fb.ins().fcmp(FloatCC::Unordered, im, im);
                            let any_nan = fb.ins().bor(nan_r, nan_i);
                            let ok_blk = fb.create_block();
                            fb.ins().brif(any_nan, deopt, &[], ok_blk, &[]);
                            fb.switch_to_block(ok_blk);
                            let call = fb.ins().call(hypot_ref, &[re, im]);
                            let res = fb.inst_results(call)[0];
                            write_reg(&mut fb, ins.a, JType::Real, res);
                        }
                        LoopBuiltin::Scalar(kind) => {
                            let mut arg = |r: Reg| {
                                let t = rtypes[r as usize].and_then(RegValKind::scalar_ty).unwrap();
                                (read_reg(&mut fb, r, t), t)
                            };
                            let a = arg(ins.b);
                            let b = (ins.c == 2).then(|| arg(ins.b + 1));
                            let res = kind.emit(&mut fb, ctx_ptr, logbase_ref, a, b, &mut |fb| make_deopt(pc, fb));
                            write_reg(&mut fb, ins.a, kind.result(a.1, b.map(|x| x.1)), res);
                        }
                        LoopBuiltin::Colon => {
                            let ta = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                            let tb = rtypes[(ins.b + 1) as usize].and_then(RegValKind::scalar_ty).unwrap();
                            let va = read_reg(&mut fb, ins.b, ta);
                            let vb = read_reg(&mut fb, ins.b + 1, tb);
                            let deopt = make_deopt(pc, &mut fb);
                            let a64 = emit_exact_i32_for_colon(&mut fb, va, ta, deopt);
                            let b64 = emit_exact_i32_for_colon(&mut fb, vb, tb, deopt);
                            let le = fb.ins().icmp(IntCC::SignedLessThanOrEqual, a64, b64);
                            let pos1 = fb.ins().iconst(types::I64, 1);
                            let neg1 = fb.ins().iconst(types::I64, -1);
                            let step = fb.ins().select(le, pos1, neg1);
                            let diff_ab = fb.ins().isub(b64, a64);
                            let diff_ba = fb.ins().isub(a64, b64);
                            let span = fb.ins().select(le, diff_ab, diff_ba);
                            let slen = fb.ins().iadd_imm_s(span, 1);
                            fb.def_var(reg_seq_start[ins.a as usize], a64);
                            fb.def_var(reg_seq_len[ins.a as usize], slen);
                            fb.def_var(reg_seq_step[ins.a as usize], step);
                        }
                        LoopBuiltin::SeqLen | LoopBuiltin::SeqInt1 => {
                            let ta = rtypes[ins.b as usize].and_then(RegValKind::scalar_ty).unwrap();
                            let va = read_reg(&mut fb, ins.b, ta);
                            let deopt = make_deopt(pc, &mut fb);
                            let n64 = emit_exact_i32_for_colon(&mut fb, va, ta, deopt);
                            // Deopt on `seq_len(0)` / `seq.int(0)` or negative so `ForPrep` never sees empty/descending sequence.
                            let le0 = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, n64, 0);
                            let ok_blk = fb.create_block();
                            fb.ins().brif(le0, deopt, &[], ok_blk, &[]);
                            fb.switch_to_block(ok_blk);
                            let one64 = fb.ins().iconst(types::I64, 1);
                            fb.def_var(reg_seq_start[ins.a as usize], one64);
                            fb.def_var(reg_seq_len[ins.a as usize], n64);
                            fb.def_var(reg_seq_step[ins.a as usize], one64);
                        }
                        LoopBuiltin::SeqAlong => {
                            let one64 = fb.ins().iconst(types::I64, 1);
                            let n64 = match rtypes[ins.b as usize] {
                                Some(RegValKind::VecVar(vi)) => {
                                    let bidx = plan.vars[vi].buf_idx;
                                    let vlen = if plan.vars[vi].ty == JType::VecList {
                                        let voff = (bidx as i32) * VEC_DESC_SIZE;
                                        fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_LEN)
                                    } else {
                                        vec_len[bidx]
                                    };
                                    let deopt = make_deopt(pc, &mut fb);
                                    let le0 = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, vlen, 0);
                                    let too_big = fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, vlen, i32::MAX as i64);
                                    let bad = fb.ins().bor(le0, too_big);
                                    let ok_blk = fb.create_block();
                                    fb.ins().brif(bad, deopt, &[], ok_blk, &[]);
                                    fb.switch_to_block(ok_blk);
                                    vlen
                                }
                                Some(RegValKind::Scalar(_) | RegValKind::WidenedScalar { .. }) => one64,
                                _ => unreachable!(),
                            };
                            fb.def_var(reg_seq_start[ins.a as usize], one64);
                            fb.def_var(reg_seq_len[ins.a as usize], n64);
                            fb.def_var(reg_seq_step[ins.a as usize], one64);
                        }
                    }
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::GetFun => {
                    // Validated at loop entry; restored on deopt via `DeoptReg::Callee`.
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::Call => {
                    if let Some(sc) = plan.special_calls.get(&pc) {
                        let deopt = make_deopt(pc, &mut fb);
                        match sc {
                            LoopSpecialCall::Bitw { op, args } => {
                                let a_val = emit_scalar_expr(
                                    &mut fb, ctx_ptr, &args[0], &plan.vars, &var_cl, &vec_data, &vec_len, &vec_start,
                                    &vec_step, deopt, pow_ref, fmod_ref, floor_ref,
                                );
                                let a_ty = args[0].ty(&plan.vars).unwrap();
                                let aa = if a_ty == JType::Real {
                                    emit_integer_from_real(&mut fb, a_val, deopt)
                                } else {
                                    a_val
                                };
                                let bb = if *op == BitwOp::Not {
                                    None
                                } else {
                                    let b_val = emit_scalar_expr(
                                        &mut fb, ctx_ptr, &args[1], &plan.vars, &var_cl, &vec_data, &vec_len,
                                        &vec_start, &vec_step, deopt, pow_ref, fmod_ref, floor_ref,
                                    );
                                    let b_ty = args[1].ty(&plan.vars).unwrap();
                                    Some(if b_ty == JType::Real {
                                        emit_integer_from_real(&mut fb, b_val, deopt)
                                    } else {
                                        b_val
                                    })
                                };
                                let res = emit_bitw(&mut fb, *op, aa, bb);
                                write_reg(&mut fb, ins.a, JType::Int, res);
                            }
                            LoopSpecialCall::Seq(seq_arg) => {
                                let one64 = fb.ins().iconst(types::I64, 1);
                                let n64 = match seq_arg {
                                    SeqCallArg::LenScalar(e) => {
                                        let v_e = emit_scalar_expr(
                                            &mut fb, ctx_ptr, e, &plan.vars, &var_cl, &vec_data, &vec_len, &vec_start,
                                            &vec_step, deopt, pow_ref, fmod_ref, floor_ref,
                                        );
                                        let t_e = e.ty(&plan.vars).unwrap();
                                        let n = emit_exact_i32_for_colon(&mut fb, v_e, t_e, deopt);
                                        let le0 = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, n, 0);
                                        let ok_blk = fb.create_block();
                                        fb.ins().brif(le0, deopt, &[], ok_blk, &[]);
                                        fb.switch_to_block(ok_blk);
                                        n
                                    }
                                    SeqCallArg::AlongVar(vi) => {
                                        if plan.vars[*vi].ty.is_vector() {
                                            let bidx = plan.vars[*vi].buf_idx;
                                            let vlen = if plan.vars[*vi].ty == JType::VecList {
                                                let voff = (bidx as i32) * VEC_DESC_SIZE;
                                                fb.ins().load(
                                                    types::I64,
                                                    MemFlagsData::trusted(),
                                                    vecs_ptr,
                                                    voff + OFF_VEC_LEN,
                                                )
                                            } else {
                                                vec_len[bidx]
                                            };
                                            let le0 = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, vlen, 0);
                                            let too_big =
                                                fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, vlen, i32::MAX as i64);
                                            let bad = fb.ins().bor(le0, too_big);
                                            let ok_blk = fb.create_block();
                                            fb.ins().brif(bad, deopt, &[], ok_blk, &[]);
                                            fb.switch_to_block(ok_blk);
                                            vlen
                                        } else {
                                            one64
                                        }
                                    }
                                };
                                fb.def_var(reg_seq_start[ins.a as usize], one64);
                                fb.def_var(reg_seq_len[ins.a as usize], n64);
                                fb.def_var(reg_seq_step[ins.a as usize], one64);
                            }
                        }
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                        emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                        continue;
                    }
                    let lc = &plan.calls[&pc];
                    let ci = lc.callee_idx;
                    let c = &plan.callees[ci];
                    let deopt = make_deopt(pc, &mut fb);
                    if let Some(callee_ref) = callee_refs[ci] {
                        let mut call_args = [fb.ins().iconst(types::I64, 0); MAX_ARGS];
                        for (k, ex) in lc.args.iter().enumerate() {
                            let val = emit_scalar_expr(
                                &mut fb, ctx_ptr, ex, &plan.vars, &var_cl, &vec_data, &vec_len, &vec_start, &vec_step,
                                deopt, pow_ref, fmod_ref, floor_ref,
                            );
                            call_args[k] = match ex.ty(&plan.vars).unwrap() {
                                JType::Real => fb.ins().bitcast(types::I64, MemFlagsData::new(), val),
                                _ => fb.ins().uextend(types::I64, val),
                            };
                        }
                        let cur_bc = fb.use_var(bc_cnt_var);
                        fb.ins().store(MemFlagsData::trusted(), cur_bc, ctx_ptr, OFF_CTX_BC_EVALCOUNT);
                        let call = fb
                            .ins()
                            .call(callee_ref, &[ctx_ptr, call_args[0], call_args[1], call_args[2], call_args[3]]);
                        let res_raw = fb.inst_results(call)[0];
                        let new_bc = fb.ins().load(types::I32, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_BC_EVALCOUNT);
                        fb.def_var(bc_cnt_var, new_bc);
                        let st = fb.ins().load(types::I8, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_STATUS);
                        let bailed = fb.ins().icmp_imm_s(IntCC::NotEqual, st, STATUS_OK as i64);
                        let ok_blk = fb.create_block();
                        fb.ins().brif(bailed, deopt, &[], ok_blk, &[]);
                        fb.switch_to_block(ok_blk);
                        let res_val = match c.ret_ty {
                            JType::Real => fb.ins().bitcast(types::F64, MemFlagsData::new(), res_raw),
                            _ => fb.ins().ireduce(types::I32, res_raw),
                        };
                        write_reg(&mut fb, ins.a, c.ret_ty, res_val);
                        let cvis = fb.ins().load(types::I8, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_VISIBLE);
                        fb.def_var(vis_var, cvis);
                    } else {
                        // Inline pure acyclic leaf closure directly into the loop IR!
                        let mut arg_vals = Vec::with_capacity(lc.args.len());
                        for ex in &lc.args {
                            let val = emit_scalar_expr(
                                &mut fb, ctx_ptr, ex, &plan.vars, &var_cl, &vec_data, &vec_len, &vec_start, &vec_step,
                                deopt, pow_ref, fmod_ref, floor_ref,
                            );
                            arg_vals.push(val);
                        }
                        if let Some(leaf) = &c.eval {
                            // R: eval.c:eval. Hand a call that would poll back to
                            // the VM before committing any of its ticks.
                            let offset = super::abi::OFF_CTX_EVALCOUNT;
                            let count = fb.ins().load(types::I32, MemFlagsData::trusted(), ctx_ptr, offset);
                            let next = fb.ins().iadd_imm_s(count, leaf.ticks as i64);
                            let poll = fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, next, 1000);
                            let ok = fb.create_block();
                            fb.ins().brif(poll, deopt, &[], ok, &[]);
                            fb.switch_to_block(ok);
                            let arg = |i: usize| (arg_vals[i], c.arg_types[i]);
                            let val = leaf.kind.emit(
                                &mut fb,
                                ctx_ptr,
                                logbase_ref,
                                arg(0),
                                (c.nargs == 2).then(|| arg(1)),
                                &mut |_| deopt,
                            );
                            fb.ins().store(MemFlagsData::trusted(), next, ctx_ptr, offset);
                            write_reg(&mut fb, ins.a, c.ret_ty, val);
                            let vis = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                            fb.def_var(vis_var, vis);
                            emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                            continue;
                        }
                        // SAFETY: `c.fun` and `c.code` are live and passed `can_inline_leaf_into_loop`.
                        let res_val = unsafe {
                            super::closures::emit_inline_leaf_into_loop(
                                &mut fb,
                                cx,
                                c.fun,
                                c.code,
                                c.nargs,
                                &c.arg_types,
                                &arg_vals,
                                ctx_ptr,
                                vis_var,
                                deopt,
                                pow_ref,
                                fmod_ref,
                                floor_ref,
                                math1_ref,
                                logbase_ref,
                            )
                        }
                        .expect("inlined leaf callee verified");
                        write_reg(&mut fb, ins.a, c.ret_ty, res_val);
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::Move => {
                    match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(JType::Complex)) => {
                            let re = fb.use_var(reg_f64[ins.b as usize]);
                            let im = fb.use_var(reg_im_f64[ins.b as usize]);
                            fb.def_var(reg_f64[ins.a as usize], re);
                            fb.def_var(reg_im_f64[ins.a as usize], im);
                        }
                        Some(RegValKind::Scalar(t) | RegValKind::WidenedScalar { ty: t, .. }) => {
                            let val = read_reg(&mut fb, ins.b, t);
                            write_reg(&mut fb, ins.a, t, val);
                        }
                        Some(RegValKind::Seq | RegValKind::Slice(_)) => {
                            let s = fb.use_var(reg_seq_start[ins.b as usize]);
                            let l = fb.use_var(reg_seq_len[ins.b as usize]);
                            let st = fb.use_var(reg_seq_step[ins.b as usize]);
                            fb.def_var(reg_seq_start[ins.a as usize], s);
                            fb.def_var(reg_seq_len[ins.a as usize], l);
                            fb.def_var(reg_seq_step[ins.a as usize], st);
                        }
                        _ => {}
                    }
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::SetVis => {
                    let v = fb.ins().iconst(types::I8, if ins.g != 0 { VIS_TRUE } else { VIS_FALSE } as i64);
                    fb.def_var(vis_var, v);
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                Op::Clear | Op::ClearRange | Op::BaseGuard | Op::Nop => {
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                // Defense-in-depth: rejected in `analyze_loop` Pass 1 above.
                Op::Loop | Op::LoopEnd => return None,
                Op::SpecialFn if ins.a == crate::ir::NO_REG => {
                    emit_edge_jump(&mut fb, pc, pc + 1, ins_blks[rel + 1]);
                }
                _ => unreachable!(),
            }
        }

        // Helper to emit local-variable spill epilogue (scalars + dirty flags + visible).
        let emit_spill_locals = |fb: &mut FunctionBuilder| {
            for (vi, vs) in plan.vars.iter().enumerate() {
                if vs.ty.is_loop_scalar() && vs.written {
                    let off = (vs.buf_idx * 8) as i32;
                    let val = fb.use_var(var_cl[vi].unwrap());
                    match vs.ty {
                        JType::Real => {
                            fb.ins().store(MemFlagsData::trusted(), val, scalars_ptr, off);
                        }
                        JType::Complex => {
                            let im = fb.use_var(var_im_cl[vi].unwrap());
                            fb.ins().store(MemFlagsData::trusted(), val, scalars_ptr, off);
                            fb.ins().store(MemFlagsData::trusted(), im, scalars_ptr, off + 8);
                        }
                        JType::Int | JType::Lgl => {
                            let ext = fb.ins().uextend(types::I64, val);
                            fb.ins().store(MemFlagsData::trusted(), ext, scalars_ptr, off);
                        }
                        _ => unreachable!(),
                    }
                    if let Some(dv) = var_dirty_cl[vi] {
                        let d = fb.use_var(dv);
                        fb.ins().store(MemFlagsData::trusted(), d, dirty_ptr, vs.buf_idx as i32);
                    }
                }
            }
            let vis = fb.use_var(vis_var);
            fb.ins().store(MemFlagsData::trusted(), vis, ctx_ptr, OFF_CTX_VISIBLE);
            let cur_bc = fb.use_var(bc_cnt_var);
            fb.ins().store(MemFlagsData::trusted(), cur_bc, ctx_ptr, OFF_CTX_BC_EVALCOUNT);
            for fi in 0..n_fors {
                let base_off = (fi as i32) * FOR_DESC_SIZE;
                let li = fb.use_var(for_idx[fi]);
                let ll = outer_for_len[fi].unwrap_or_else(|| fb.use_var(for_len[fi]));
                let ls = outer_for_start[fi].unwrap_or_else(|| fb.use_var(for_start[fi]));
                let lt = outer_for_step[fi].unwrap_or_else(|| fb.use_var(for_step[fi]));
                let ld = outer_for_data[fi].unwrap_or_else(|| fb.use_var(for_data[fi]));
                let lst = fb.use_var(for_stepped[fi]);
                let la = fb.use_var(for_active[fi]);
                fb.ins().store(MemFlagsData::trusted(), li, fors_ptr, base_off + OFF_FOR_IDX);
                fb.ins().store(MemFlagsData::trusted(), ll, fors_ptr, base_off + OFF_FOR_LEN);
                fb.ins().store(MemFlagsData::trusted(), ls, fors_ptr, base_off + OFF_FOR_START);
                fb.ins().store(MemFlagsData::trusted(), lt, fors_ptr, base_off + OFF_FOR_STEP);
                fb.ins().store(MemFlagsData::trusted(), ld, fors_ptr, base_off + OFF_FOR_DATA);
                fb.ins().store(MemFlagsData::trusted(), lst, fors_ptr, base_off + OFF_FOR_STEPPED);
                fb.ins().store(MemFlagsData::trusted(), la, fors_ptr, base_off + OFF_FOR_ACTIVE);
            }
        };

        let mut emit_spill_regs =
            |fb: &mut FunctionBuilder, rtypes: &[Option<RegValKind>], rprovs: &[LglProv]| -> Vec<(Reg, DeoptReg)> {
                let mut live_regs = Vec::new();
                let mut used_slice_out = false;
                for (r, rk) in rtypes.iter().enumerate() {
                    if let Some(rk) = *rk {
                        match rk {
                            RegValKind::Scalar(JType::Complex) => {
                                let re = fb.use_var(reg_f64[r]);
                                let im = fb.use_var(reg_im_f64[r]);
                                let off_re = (r * 8) as i32;
                                let off_im = ((v.nregs + r) * 8) as i32;
                                fb.ins().store(MemFlagsData::trusted(), re, regs_out_ptr, off_re);
                                fb.ins().store(MemFlagsData::trusted(), im, regs_out_ptr, off_im);
                                live_regs.push((r as Reg, DeoptReg::Scalar(JType::Complex)));
                            }
                            RegValKind::Scalar(t) | RegValKind::WidenedScalar { ty: t, .. } => {
                                let val = read_reg(fb, r as Reg, t);
                                let off = (r * 8) as i32;
                                match t {
                                    JType::Real => {
                                        fb.ins().store(MemFlagsData::trusted(), val, regs_out_ptr, off);
                                    }
                                    JType::Int | JType::Lgl => {
                                        let ext = fb.ins().uextend(types::I64, val);
                                        fb.ins().store(MemFlagsData::trusted(), ext, regs_out_ptr, off);
                                    }
                                    _ => unreachable!(),
                                }
                                let dreg = if t == JType::Lgl {
                                    match rprovs[r] {
                                        LglProv::Fresh => DeoptReg::FreshLgl,
                                        LglProv::Shared => DeoptReg::Scalar(JType::Lgl),
                                        LglProv::Unknown => {
                                            unknown_lgl_deopt = true;
                                            DeoptReg::Scalar(JType::Lgl)
                                        }
                                    }
                                } else {
                                    DeoptReg::Scalar(t)
                                };
                                live_regs.push((r as Reg, dreg));
                            }
                            RegValKind::VecVar(vi) => {
                                live_regs.push((r as Reg, DeoptReg::VecVar(vi)));
                            }
                            RegValKind::Callee(ci) => {
                                live_regs.push((r as Reg, DeoptReg::Callee(ci)));
                            }
                            RegValKind::BaseBitw(_, sym) | RegValKind::BaseSeq(sym) => {
                                live_regs.push((r as Reg, DeoptReg::BaseFun(sym)));
                            }
                            RegValKind::Nil => {
                                live_regs.push((r as Reg, DeoptReg::Nil));
                            }
                            RegValKind::Seq => {
                                if used_slice_out {
                                    seq_live_at_deopt = true;
                                } else {
                                    used_slice_out = true;
                                    let s = fb.use_var(reg_seq_start[r]);
                                    let l = fb.use_var(reg_seq_len[r]);
                                    let st = fb.use_var(reg_seq_step[r]);
                                    fb.ins().store(MemFlagsData::trusted(), s, ctx_ptr, OFF_CTX_SLICE_OUT);
                                    fb.ins().store(MemFlagsData::trusted(), l, ctx_ptr, OFF_CTX_SLICE_OUT + 8);
                                    fb.ins().store(MemFlagsData::trusted(), st, ctx_ptr, OFF_CTX_SLICE_OUT + 16);
                                    live_regs.push((r as Reg, DeoptReg::Seq));
                                }
                            }
                            RegValKind::Slice(vi) => {
                                if used_slice_out {
                                    seq_live_at_deopt = true;
                                } else {
                                    used_slice_out = true;
                                    let s = fb.use_var(reg_seq_start[r]);
                                    let l = fb.use_var(reg_seq_len[r]);
                                    let st = fb.use_var(reg_seq_step[r]);
                                    fb.ins().store(MemFlagsData::trusted(), s, ctx_ptr, OFF_CTX_SLICE_OUT);
                                    fb.ins().store(MemFlagsData::trusted(), l, ctx_ptr, OFF_CTX_SLICE_OUT + 8);
                                    fb.ins().store(MemFlagsData::trusted(), st, ctx_ptr, OFF_CTX_SLICE_OUT + 16);
                                    live_regs.push((r as Reg, DeoptReg::Slice(vi)));
                                }
                            }
                        }
                    }
                }
                live_regs
            };

        // Shared epilogue block: spills locals/for-state ONCE per compiled loop
        // instead of duplicating 30-100 stores across every deopt/exit block.
        let epilogue_blk = fb.create_block();
        fb.append_block_param(epilogue_blk, types::I8);
        fb.append_block_param(epilogue_blk, types::I32);

        // Emit normal exit blocks (spilling live registers too, e.g. `return(x)`
        // jumping to an external `Op::Return r`, or a cold-exit boundary inside `head..=end`).
        for (&tgt, &blk) in &exit_blks {
            fb.switch_to_block(blk);
            let rinfo_opt = if tgt >= plan.head && tgt <= plan.end {
                Some((&plan.reg_types_before[tgt - plan.head], &plan.reg_lgl_prov_before[tgt - plan.head]))
            } else {
                plan.exit_reg_types.get(&tgt).and_then(|rt| plan.exit_reg_lgl_prov.get(&tgt).map(|rp| (rt, rp)))
            };
            if let Some((rtypes, rprovs)) = rinfo_opt {
                let live_regs = emit_spill_regs(&mut fb, rtypes, rprovs);
                if !live_regs.is_empty() {
                    deopt_map.insert(tgt, DeoptPoint { live_regs });
                }
            }
            let st_ok = fb.ins().iconst(types::I8, STATUS_OK as i64);
            let pc_c = fb.ins().iconst(types::I32, tgt as i64);
            fb.ins().jump(epilogue_blk, &[st_ok.into(), pc_c.into()]);
        }

        // Emit exact op-granularity deopt blocks (sharing the local-spill epilogue).
        for (pc, blk) in deopt_blks {
            fb.switch_to_block(blk);
            let rtypes = &plan.reg_types_before[pc - plan.head];
            let rprovs = &plan.reg_lgl_prov_before[pc - plan.head];
            let live_regs = emit_spill_regs(&mut fb, rtypes, rprovs);
            deopt_map.insert(pc, DeoptPoint { live_regs });
            let st_deopt = fb.ins().iconst(types::I8, STATUS_DEOPT as i64);
            let pc_c = fb.ins().iconst(types::I32, pc as i64);
            fb.ins().jump(epilogue_blk, &[st_deopt.into(), pc_c.into()]);
        }

        fb.switch_to_block(epilogue_blk);
        let ep_st = fb.block_params(epilogue_blk)[0];
        let ep_pc = fb.block_params(epilogue_blk)[1];
        emit_spill_locals(&mut fb);
        fb.ins().store(MemFlagsData::trusted(), ep_st, ctx_ptr, OFF_CTX_STATUS);
        fb.ins().store(MemFlagsData::trusted(), ep_pc, ctx_ptr, OFF_CTX_DEOPT_PC);
        fb.ins().return_(&[]);

        fb.seal_all_blocks();
        fb.finalize(inner.active_gen.module.as_ref().unwrap().target_config());
    }

    if seq_live_at_deopt || unknown_lgl_deopt {
        return None;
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
    // SAFETY: `raw_ptr` is the finalized JIT function matching `LoopFn`'s ABI.
    let code_ptr: LoopFn = unsafe { std::mem::transmute(raw_ptr) };

    let meta_idx = if let Some(reg) = crate::framestate::registry(cx) {
        let loop_name = format!("<loop@{}>", plan.head);
        let name_id = reg.intern_name(&loop_name);
        let frame = crate::framestate::LogicalFrameId {
            code_stamp: v.stamp,
            name_id,
            span: crate::framestate::SourceSpan::UNKNOWN,
        };
        let mut recipes: Vec<crate::framestate::DeoptRecipe> = Vec::with_capacity(deopt_map.len());
        let mut deopt_pcs: Vec<usize> = deopt_map.keys().copied().collect();
        deopt_pcs.sort_unstable();
        for dpc in deopt_pcs {
            let dp = &deopt_map[&dpc];
            let mut slots = Vec::with_capacity(dp.live_regs.len() + plan.vars.len());
            for &(reg_id, dreg) in &dp.live_regs {
                let (jtype, loc) = match dreg {
                    DeoptReg::Scalar(ty) => (ty as u8, crate::framestate::ValueLoc::SpillSlot(reg_id)),
                    DeoptReg::FreshLgl => (JType::Lgl as u8, crate::framestate::ValueLoc::SpillSlot(reg_id)),
                    DeoptReg::VecVar(vi) => (0xFF, crate::framestate::ValueLoc::FrameSlot(vi as u16)),
                    DeoptReg::Callee(ci) => (0xFF, crate::framestate::ValueLoc::VmReg(ci as u16)),
                    DeoptReg::BaseFun(_) => (0xFF, crate::framestate::ValueLoc::VmReg(reg_id)),
                    DeoptReg::Nil => (0xFF, crate::framestate::ValueLoc::ConstNil),
                    DeoptReg::Seq | DeoptReg::Slice(_) => {
                        (0xFF, crate::framestate::ValueLoc::VirtualSeq { start_slot: 0, len_slot: 1, step_slot: 2 })
                    }
                };
                slots.push(crate::framestate::SlotRecipe { vm_reg: reg_id, jtype, loc });
            }
            for vs in &plan.vars {
                if vs.ty.is_loop_scalar() {
                    slots.push(crate::framestate::SlotRecipe {
                        vm_reg: vs.slot,
                        jtype: vs.ty as u8,
                        loc: crate::framestate::ValueLoc::SpillSlot(vs.buf_idx as u16),
                    });
                }
            }
            recipes.push(crate::framestate::DeoptRecipe {
                vm_pc: dpc as u32,
                frame,
                visible: VIS_KEEP,
                slots: slots.into_boxed_slice(),
            });
        }
        let deopt = crate::framestate::DeoptTable { recipes: recipes.into_boxed_slice() };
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

    Some(CompiledLoop {
        gen_id,
        code_ptr,
        meta_idx,
        vars: plan.vars.clone(),
        n_scalars: plan.n_scalars,
        n_vecs: plan.n_vecs,
        has_complex: plan.has_complex,
        needs_seq_s3_guard: plan.needs_seq_s3_guard,
        fors: plan.fors.clone(),
        base_guards: plan.base_guards.clone(),
        callees: callee_guards,
        fast_flags,
        bce_read_vecs: if fast_flags & FAST_FOR0_BCE != 0 { facts.bce_read_vecs } else { Vec::new() },
        bce_write_vecs: if fast_flags & FAST_FOR0_BCE != 0 { facts.bce_write_vecs } else { Vec::new() },
        deopt_map,
        nregs: v.nregs,
        watched: cx.watched_changes(),
        deopts: std::cell::Cell::new(0),
        entries: std::cell::Cell::new(0),
    })
}

/// Emit real scalar binary arithmetic (`fa op fbv`, both already `F64`).
#[allow(clippy::too_many_arguments)]
fn emit_arith_real(
    fb: &mut FunctionBuilder,
    ctx_ptr: CValue,
    op: u8,
    fa: CValue,
    fbv: CValue,
    deopt: Option<Block>,
    pow_ref: cranelift_codegen::ir::FuncRef,
    fmod_ref: cranelift_codegen::ir::FuncRef,
    floor_ref: cranelift_codegen::ir::FuncRef,
) -> CValue {
    let x86_nan = |fb: &mut FunctionBuilder, r: CValue| {
        if cfg!(target_arch = "x86_64") { r } else { emit_x86_nan(fb, r, fa, fbv) }
    };
    match op {
        PLUSOP => {
            let r = fb.ins().fadd(fa, fbv);
            x86_nan(fb, r)
        }
        MINUSOP => {
            let r = fb.ins().fsub(fa, fbv);
            x86_nan(fb, r)
        }
        TIMESOP => {
            let r = fb.ins().fmul(fa, fbv);
            x86_nan(fb, r)
        }
        DIVOP => {
            let r = fb.ins().fdiv(fa, fbv);
            x86_nan(fb, r)
        }
        POWOP | MODOP => {
            let helper = if op == POWOP { pow_ref } else { fmod_ref };
            let c = fb.ins().call(helper, &[ctx_ptr, fa, fbv]);
            let v = fb.inst_results(c)[0];
            let lost = fb.ins().load(types::I8, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_OP_LOST);
            let lost_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, lost, 0);
            let ok_blk = fb.create_block();
            fb.ins().brif(lost_nz, deopt.expect("deopt for POWOP/MODOP"), &[], ok_blk, &[]);
            fb.switch_to_block(ok_blk);
            v
        }
        IDIVOP => {
            let c = fb.ins().call(floor_ref, &[fa, fbv]);
            fb.inst_results(c)[0]
        }
        _ => unreachable!(),
    }
}

/// Emit `Op::Math1` with exact R `NA_real_`/NaN preservation and `"NaNs produced"` deopt.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_math1(
    fb: &mut FunctionBuilder,
    ctx_ptr: CValue,
    kind: u16,
    a: CValue,
    ta: JType,
    arg2: Option<(CValue, JType)>,
    deopt: Block,
    math1_ref: FuncRef,
    logbase_ref: FuncRef,
) -> CValue {
    let fa = if ta == JType::Real { a } else { emit_int_to_real(fb, a) };
    match kind {
        MATH_SQRT => {
            // If `fa < 0.0` (ordered), deopt so VM emits "NaNs produced" warning.
            let zero = fb.ins().f64const(0.0);
            let lt0 = fb.ins().fcmp(FloatCC::LessThan, fa, zero);
            let ok_blk = fb.create_block();
            fb.ins().brif(lt0, deopt, &[], ok_blk, &[]);
            fb.switch_to_block(ok_blk);
            let is_nan = fb.ins().fcmp(FloatCC::Unordered, fa, fa);
            let sq = fb.ins().sqrt(fa);
            fb.ins().select(is_nan, fa, sq)
        }
        0 => {
            // `BC_MATH1[0] == floor`
            let is_nan = fb.ins().fcmp(FloatCC::Unordered, fa, fa);
            let v = fb.ins().floor(fa);
            fb.ins().select(is_nan, fa, v)
        }
        1 => {
            // `BC_MATH1[1] == ceiling`
            let is_nan = fb.ins().fcmp(FloatCC::Unordered, fa, fa);
            let v = fb.ins().ceil(fa);
            fb.ins().select(is_nan, fa, v)
        }
        MATH_LOGBASE => {
            let (b, tb) = arg2.expect("MATH_LOGBASE requires 2 args");
            let fbv = if tb == JType::Real { b } else { emit_int_to_real(fb, b) };
            let c = fb.ins().call(logbase_ref, &[ctx_ptr, fa, fbv]);
            let v = fb.inst_results(c)[0];
            let lost = fb.ins().load(types::I8, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_OP_LOST);
            let lost_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, lost, 0);
            let ok_blk = fb.create_block();
            fb.ins().brif(lost_nz, deopt, &[], ok_blk, &[]);
            fb.switch_to_block(ok_blk);
            v
        }
        _ => {
            let k_val = fb.ins().iconst(types::I32, kind as i64);
            let c = fb.ins().call(math1_ref, &[ctx_ptr, k_val, fa]);
            let v = fb.inst_results(c)[0];
            let lost = fb.ins().load(types::I8, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_OP_LOST);
            let lost_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, lost, 0);
            let ok_blk = fb.create_block();
            fb.ins().brif(lost_nz, deopt, &[], ok_blk, &[]);
            fb.switch_to_block(ok_blk);
            v
        }
    }
}

fn emit_exact_i32_for_colon(fb: &mut FunctionBuilder, v: CValue, ty: JType, deopt: Block) -> CValue {
    match ty {
        JType::Int => {
            let is_na = fb.ins().icmp_imm_s(IntCC::Equal, v, NA_INTEGER as i64);
            let ok = fb.create_block();
            fb.ins().brif(is_na, deopt, &[], ok, &[]);
            fb.switch_to_block(ok);
            fb.ins().sextend(types::I64, v)
        }
        JType::Real => {
            let is_nan = fb.ins().fcmp(FloatCC::Unordered, v, v);
            let b1 = fb.create_block();
            fb.ins().brif(is_nan, deopt, &[], b1, &[]);
            fb.switch_to_block(b1);
            let min_f = fb.ins().f64const((i32::MIN + 1) as f64);
            let max_f = fb.ins().f64const(i32::MAX as f64);
            let lt = fb.ins().fcmp(FloatCC::LessThan, v, min_f);
            let gt = fb.ins().fcmp(FloatCC::GreaterThan, v, max_f);
            let tr = fb.ins().trunc(v);
            let frac = fb.ins().fcmp(FloatCC::NotEqual, v, tr);
            let oob = fb.ins().bor(lt, gt);
            let bad = fb.ins().bor(oob, frac);
            let ok = fb.create_block();
            fb.ins().brif(bad, deopt, &[], ok, &[]);
            fb.switch_to_block(ok);
            fb.ins().fcvt_to_sint(types::I64, v)
        }
        _ => unreachable!(),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_scalar_expr(
    fb: &mut FunctionBuilder,
    ctx_ptr: CValue,
    ex: &ScalarExpr,
    vars: &[VarSpec],
    var_cl: &[Option<Variable>],
    vec_data: &[CValue],
    vec_len: &[CValue],
    vec_start: &[CValue],
    vec_step: &[CValue],
    deopt: Block,
    pow_ref: FuncRef,
    fmod_ref: FuncRef,
    floor_ref: FuncRef,
) -> CValue {
    match ex {
        ScalarExpr::ConstReal(d) => fb.ins().f64const(*d),
        ScalarExpr::ConstInt(i) => fb.ins().iconst(types::I32, *i as i64),
        ScalarExpr::ConstLgl(l) => fb.ins().iconst(types::I32, *l as i64),
        ScalarExpr::Var(vi) => fb.use_var(var_cl[*vi].unwrap()),
        ScalarExpr::VecElem { var, idx, .. } => {
            let idx_val = emit_scalar_expr(
                fb, ctx_ptr, idx, vars, var_cl, vec_data, vec_len, vec_start, vec_step, deopt, pow_ref, fmod_ref,
                floor_ref,
            );
            let idx_ty = idx.ty(vars).unwrap();
            let bidx = vars[*var].buf_idx;
            let idx0 = emit_bounds_check(fb, idx_val, idx_ty, vec_len[bidx], deopt);
            match vars[*var].ty {
                JType::VecReal | JType::MatReal => {
                    let boff = fb.ins().ishl_imm_s(idx0, 3);
                    let addr = fb.ins().iadd(vec_data[bidx], boff);
                    fb.ins().load(types::F64, MemFlagsData::trusted(), addr, 0)
                }
                JType::VecInt | JType::VecLgl | JType::MatInt | JType::MatLgl => {
                    let boff = fb.ins().ishl_imm_s(idx0, 2);
                    let addr = fb.ins().iadd(vec_data[bidx], boff);
                    fb.ins().load(types::I32, MemFlagsData::trusted(), addr, 0)
                }
                JType::CompactInt => {
                    let delta = fb.ins().imul(idx0, vec_step[bidx]);
                    let val64 = fb.ins().iadd(vec_start[bidx], delta);
                    fb.ins().ireduce(types::I32, val64)
                }
                JType::CompactReal => {
                    let start_f = fb.ins().bitcast(types::F64, MemFlagsData::new(), vec_start[bidx]);
                    let step_f = fb.ins().bitcast(types::F64, MemFlagsData::new(), vec_step[bidx]);
                    let idx_f = fb.ins().fcvt_from_sint(types::F64, idx0);
                    let delta = fb.ins().fmul(idx_f, step_f);
                    fb.ins().fadd(start_f, delta)
                }
                _ => unreachable!(),
            }
        }
        ScalarExpr::Unary(op, inner) => {
            let v = emit_scalar_expr(
                fb, ctx_ptr, inner, vars, var_cl, vec_data, vec_len, vec_start, vec_step, deopt, pow_ref, fmod_ref,
                floor_ref,
            );
            let t = inner.ty(vars).unwrap();
            if *op == PLUSOP {
                v
            } else if t == JType::Real {
                fb.ins().fneg(v)
            } else {
                let na = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                let is_na = fb.ins().icmp(IntCC::Equal, v, na);
                let neg = fb.ins().ineg(v);
                fb.ins().select(is_na, na, neg)
            }
        }
        ScalarExpr::Binary(op, a, b) => {
            let va = emit_scalar_expr(
                fb, ctx_ptr, a, vars, var_cl, vec_data, vec_len, vec_start, vec_step, deopt, pow_ref, fmod_ref,
                floor_ref,
            );
            let vb = emit_scalar_expr(
                fb, ctx_ptr, b, vars, var_cl, vec_data, vec_len, vec_start, vec_step, deopt, pow_ref, fmod_ref,
                floor_ref,
            );
            emit_arith(
                fb,
                ctx_ptr,
                *op,
                va,
                a.ty(vars).unwrap(),
                vb,
                b.ty(vars).unwrap(),
                deopt,
                pow_ref,
                fmod_ref,
                floor_ref,
            )
        }
    }
}

/// Promote a scalar (`Complex`/`Real`/`Int`/`Lgl`) to `(re, im)` `F64` pair,
/// deopting on any `NaN` or `NA_INTEGER` so the VM preserves exact NaN payloads
/// and `__muldc3` recovery semantics (`#486`).
fn emit_to_complex(
    fb: &mut FunctionBuilder,
    re: CValue,
    im_opt: Option<CValue>,
    ty: JType,
    deopt: Block,
) -> (CValue, CValue) {
    let zero_f = fb.ins().f64const(0.0);
    match ty {
        JType::Complex => {
            let im = im_opt.expect("complex operand must provide imag part");
            let nan_r = fb.ins().fcmp(FloatCC::Unordered, re, re);
            let nan_i = fb.ins().fcmp(FloatCC::Unordered, im, im);
            let any_nan = fb.ins().bor(nan_r, nan_i);
            let ok = fb.create_block();
            fb.ins().brif(any_nan, deopt, &[], ok, &[]);
            fb.switch_to_block(ok);
            (re, im)
        }
        JType::Real => {
            let is_nan = fb.ins().fcmp(FloatCC::Unordered, re, re);
            let ok = fb.create_block();
            fb.ins().brif(is_nan, deopt, &[], ok, &[]);
            fb.switch_to_block(ok);
            (re, zero_f)
        }
        JType::Int | JType::Lgl => {
            let is_na = fb.ins().icmp_imm_s(IntCC::Equal, re, NA_INTEGER as i64);
            let ok = fb.create_block();
            fb.ins().brif(is_na, deopt, &[], ok, &[]);
            fb.switch_to_block(ok);
            let rf = fb.ins().fcvt_from_sint(types::F64, re);
            (rf, zero_f)
        }
        _ => unreachable!(),
    }
}

/// Emit complex scalar `+`, `-`, `*` on non-NaN operands; deopt whenever either
/// input or either output part is `NaN` so the VM computes exact NaN payloads
/// and `__muldc3` infinity recovery (`#486`).
#[allow(clippy::too_many_arguments)]
fn emit_complex_arith(
    fb: &mut FunctionBuilder,
    op: u8,
    a_re: CValue,
    a_im: Option<CValue>,
    ta: JType,
    b_re: CValue,
    b_im: Option<CValue>,
    tb: JType,
    deopt: Block,
) -> (CValue, CValue) {
    let (ar, ai) = emit_to_complex(fb, a_re, a_im, ta, deopt);
    let (br, bi) = emit_to_complex(fb, b_re, b_im, tb, deopt);
    let (rr, ri) = match op {
        PLUSOP => (fb.ins().fadd(ar, br), fb.ins().fadd(ai, bi)),
        MINUSOP => (fb.ins().fsub(ar, br), fb.ins().fsub(ai, bi)),
        TIMESOP => {
            let ac = fb.ins().fmul(ar, br);
            let bd = fb.ins().fmul(ai, bi);
            let ad = fb.ins().fmul(ar, bi);
            let bc = fb.ins().fmul(ai, br);
            (fb.ins().fsub(ac, bd), fb.ins().fadd(ad, bc))
        }
        _ => unreachable!(),
    };
    let nan_r = fb.ins().fcmp(FloatCC::Unordered, rr, rr);
    let nan_i = fb.ins().fcmp(FloatCC::Unordered, ri, ri);
    let any_nan = fb.ins().bor(nan_r, nan_i);
    let ok = fb.create_block();
    fb.ins().brif(any_nan, deopt, &[], ok, &[]);
    fb.switch_to_block(ok);
    (rr, ri)
}

fn emit_bitw(fb: &mut FunctionBuilder, op: BitwOp, aa: CValue, bb_opt: Option<CValue>) -> CValue {
    let na = fb.ins().iconst(types::I32, NA_INTEGER as i64);
    let a_na = fb.ins().icmp(IntCC::Equal, aa, na);
    match op {
        BitwOp::Not => {
            let inv = fb.ins().bnot(aa);
            fb.ins().select(a_na, na, inv)
        }
        BitwOp::And | BitwOp::Or | BitwOp::Xor => {
            let bb = bb_opt.unwrap();
            let b_na = fb.ins().icmp(IntCC::Equal, bb, na);
            let any_na = fb.ins().bor(a_na, b_na);
            let res = match op {
                BitwOp::And => fb.ins().band(aa, bb),
                BitwOp::Or => fb.ins().bor(aa, bb),
                BitwOp::Xor => fb.ins().bxor(aa, bb),
                _ => unreachable!(),
            };
            fb.ins().select(any_na, na, res)
        }
        BitwOp::ShiftL | BitwOp::ShiftR => {
            let bb = bb_opt.unwrap();
            // Unsigned `bb > 31` catches negative shifts, shifts >= 32, and `NA_INTEGER`.
            let bad_shift = fb.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, bb, 31);
            let bad = fb.ins().bor(a_na, bad_shift);
            let res = if op == BitwOp::ShiftL { fb.ins().ishl(aa, bb) } else { fb.ins().ushr(aa, bb) };
            fb.ins().select(bad, na, res)
        }
    }
}

/// Emit 1-based R index bounds check -> 0-based `i64` index, or branch to `deopt`.
fn emit_bounds_check(fb: &mut FunctionBuilder, idx: CValue, idx_ty: JType, vlen: CValue, deopt: Block) -> CValue {
    let idx64 = match idx_ty {
        JType::Int => fb.ins().sextend(types::I64, idx),
        JType::Real => {
            // Check !isnan(idx) && idx >= 1.0 && idx <= 4503599627370496.0.
            let is_nan = fb.ins().fcmp(FloatCC::Unordered, idx, idx);
            let b1 = fb.create_block();
            fb.ins().brif(is_nan, deopt, &[], b1, &[]);
            fb.switch_to_block(b1);
            let one_f = fb.ins().f64const(1.0);
            let max_f = fb.ins().f64const(4503599627370496.0);
            let lt1 = fb.ins().fcmp(FloatCC::LessThan, idx, one_f);
            let gtmax = fb.ins().fcmp(FloatCC::GreaterThan, idx, max_f);
            let bad = fb.ins().bor(lt1, gtmax);
            let b2 = fb.create_block();
            fb.ins().brif(bad, deopt, &[], b2, &[]);
            fb.switch_to_block(b2);
            fb.ins().fcvt_to_sint(types::I64, idx)
        }
        _ => unreachable!(),
    };
    // 1 <= idx64 <= vlen (also catches NA_INTEGER = i32::MIN <= 0!).
    let lt1 = fb.ins().icmp_imm_s(IntCC::SignedLessThan, idx64, 1);
    let gtlen = fb.ins().icmp(IntCC::SignedGreaterThan, idx64, vlen);
    let oob = fb.ins().bor(lt1, gtlen);
    let ok = fb.create_block();
    fb.ins().brif(oob, deopt, &[], ok, &[]);
    fb.switch_to_block(ok);
    fb.ins().iadd_imm_s(idx64, -1)
}

pub(crate) fn emit_int_to_real(fb: &mut FunctionBuilder, v: CValue) -> CValue {
    let is_na = fb.ins().icmp_imm_s(IntCC::Equal, v, NA_INTEGER as i64);
    let conv = fb.ins().fcvt_from_sint(types::F64, v);
    let na_r = fb.ins().f64const(NA_REAL);
    fb.ins().select(is_na, na_r, conv)
}

pub(crate) fn emit_to_lgl(fb: &mut FunctionBuilder, v: CValue, ty: JType) -> CValue {
    let na = fb.ins().iconst(types::I32, NA_LOGICAL as i64);
    match ty {
        JType::Lgl => v,
        JType::Int => {
            let is_na = fb.ins().icmp_imm_s(IntCC::Equal, v, NA_INTEGER as i64);
            let nz = fb.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
            let nz32 = fb.ins().uextend(types::I32, nz);
            fb.ins().select(is_na, na, nz32)
        }
        JType::Real => {
            let is_nan = fb.ins().fcmp(FloatCC::Unordered, v, v);
            let z = fb.ins().f64const(0.0);
            let nz = fb.ins().fcmp(FloatCC::NotEqual, v, z);
            let nz32 = fb.ins().uextend(types::I32, nz);
            fb.ins().select(is_nan, na, nz32)
        }
        _ => unreachable!(),
    }
}

pub(crate) fn emit_logic(fb: &mut FunctionBuilder, is_and: bool, a: CValue, b: CValue) -> CValue {
    let na = fb.ins().iconst(types::I32, NA_LOGICAL as i64);
    let zero = fb.ins().iconst(types::I32, 0);
    let one = fb.ins().iconst(types::I32, 1);
    if is_and {
        // FALSE & anything == FALSE; else if either NA -> NA; else TRUE.
        let a0 = fb.ins().icmp_imm_s(IntCC::Equal, a, 0);
        let b0 = fb.ins().icmp_imm_s(IntCC::Equal, b, 0);
        let any0 = fb.ins().bor(a0, b0);
        let ana = fb.ins().icmp_imm_s(IntCC::Equal, a, NA_LOGICAL as i64);
        let bna = fb.ins().icmp_imm_s(IntCC::Equal, b, NA_LOGICAL as i64);
        let any_na = fb.ins().bor(ana, bna);
        let non0 = fb.ins().select(any_na, na, one);
        fb.ins().select(any0, zero, non0)
    } else {
        // TRUE | anything == TRUE; else if either NA -> NA; else FALSE.
        let a1 = fb.ins().icmp_imm_s(IntCC::Equal, a, 1);
        let b1 = fb.ins().icmp_imm_s(IntCC::Equal, b, 1);
        let any1 = fb.ins().bor(a1, b1);
        let ana = fb.ins().icmp_imm_s(IntCC::Equal, a, NA_LOGICAL as i64);
        let bna = fb.ins().icmp_imm_s(IntCC::Equal, b, NA_LOGICAL as i64);
        let any_na = fb.ins().bor(ana, bna);
        let non1 = fb.ins().select(any_na, na, zero);
        fb.ins().select(any1, one, non1)
    }
}

/// `r`, the result of `a op b` for one of `+ - * /`, with the NaN x86-64
/// SSE gives when it is one (robigo_numerics::sse, `a` the destination, as
/// Cranelift's x64 lowering makes it): `a`'s quieted, else `b`'s, else the
/// QNaN indefinite. Branch-free; emitted off x86-64 only, whose hardware
/// gives that NaN itself (aarch64's gives the positive default NaN, and a
/// signalling NaN, R's NA, wins over a quiet one there).
pub(crate) fn emit_x86_nan(fb: &mut FunctionBuilder, r: CValue, a: CValue, b: CValue) -> CValue {
    const QUIET: i64 = 0x0008_0000_0000_0000;
    let indefinite = robigo_numerics::sse::INDEFINITE.to_bits() as i64;
    let ai = fb.ins().bitcast(types::I64, MemFlagsData::new(), a);
    let bi = fb.ins().bitcast(types::I64, MemFlagsData::new(), b);
    let ri = fb.ins().bitcast(types::I64, MemFlagsData::new(), r);
    let qa = fb.ins().bor_imm_s(ai, QUIET);
    let qb = fb.ins().bor_imm_s(bi, QUIET);
    let ind = fb.ins().iconst(types::I64, indefinite);
    let a_nan = fb.ins().fcmp(FloatCC::Unordered, a, a);
    let b_nan = fb.ins().fcmp(FloatCC::Unordered, b, b);
    let r_nan = fb.ins().fcmp(FloatCC::Unordered, r, r);
    let from_b = fb.ins().select(b_nan, qb, ind);
    let nan = fb.ins().select(a_nan, qa, from_b);
    let out = fb.ins().select(r_nan, nan, ri);
    fb.ins().bitcast(types::F64, MemFlagsData::new(), out)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_arith(
    fb: &mut FunctionBuilder,
    ctx_ptr: CValue,
    op: u8,
    a: CValue,
    ta: JType,
    b: CValue,
    tb: JType,
    deopt: Block,
    pow_ref: cranelift_codegen::ir::FuncRef,
    fmod_ref: cranelift_codegen::ir::FuncRef,
    floor_ref: cranelift_codegen::ir::FuncRef,
) -> CValue {
    emit_arith_mode(fb, ctx_ptr, op, a, ta, b, tb, true, deopt, pow_ref, fmod_ref, floor_ref)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_arith_mode(
    fb: &mut FunctionBuilder,
    ctx_ptr: CValue,
    op: u8,
    a: CValue,
    ta: JType,
    b: CValue,
    tb: JType,
    bc_arith: bool,
    deopt: Block,
    pow_ref: cranelift_codegen::ir::FuncRef,
    fmod_ref: cranelift_codegen::ir::FuncRef,
    floor_ref: cranelift_codegen::ir::FuncRef,
) -> CValue {
    let real_path = ta == JType::Real || tb == JType::Real || op == DIVOP || op == POWOP;
    if real_path {
        let fa = if ta == JType::Real { a } else { emit_int_to_real(fb, a) };
        let fbv = if tb == JType::Real { b } else { emit_int_to_real(fb, b) };
        // GNU R's AST scalar `+`/`*` on mixed double/integer makes `y` the
        // destination (`NaN + NA_integer_` -> `NA`), whereas bytecode makes `x`.
        let swap_nan = !bc_arith
            && matches!(op, PLUSOP | TIMESOP)
            && matches!((ta, tb), (JType::Real, JType::Int) | (JType::Int, JType::Real));
        let (x, y) = if swap_nan { (fbv, fa) } else { (fa, fbv) };
        let x86_nan = |fb: &mut FunctionBuilder, r: CValue| {
            if cfg!(target_arch = "x86_64") { r } else { emit_x86_nan(fb, r, x, y) }
        };
        match op {
            PLUSOP => {
                let r = fb.ins().fadd(x, y);
                x86_nan(fb, r)
            }
            MINUSOP => {
                let r = fb.ins().fsub(fa, fbv);
                x86_nan(fb, r)
            }
            TIMESOP => {
                let r = fb.ins().fmul(x, y);
                x86_nan(fb, r)
            }
            DIVOP => {
                let r = fb.ins().fdiv(fa, fbv);
                x86_nan(fb, r)
            }
            POWOP | MODOP => {
                let helper = if op == POWOP { pow_ref } else { fmod_ref };
                let c = fb.ins().call(helper, &[ctx_ptr, fa, fbv]);
                let v = fb.inst_results(c)[0];
                let lost = fb.ins().load(types::I8, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_OP_LOST);
                let lost_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, lost, 0);
                let ok_blk = fb.create_block();
                fb.ins().brif(lost_nz, deopt, &[], ok_blk, &[]);
                fb.switch_to_block(ok_blk);
                v
            }
            IDIVOP => {
                let c = fb.ins().call(floor_ref, &[fa, fbv]);
                fb.inst_results(c)[0]
            }
            _ => unreachable!(),
        }
    } else {
        // Integer arithmetic (`Int`/`Lgl` op `Int`/`Lgl`): check NA, then i64 overflow.
        let na = fb.ins().iconst(types::I32, NA_INTEGER as i64);
        let ana = fb.ins().icmp_imm_s(IntCC::Equal, a, NA_INTEGER as i64);
        let bna = fb.ins().icmp_imm_s(IntCC::Equal, b, NA_INTEGER as i64);
        let either_na = fb.ins().bor(ana, bna);
        let compute_blk = fb.create_block();
        let join_blk = fb.create_block();
        fb.append_block_param(join_blk, types::I32);
        fb.ins().brif(either_na, join_blk, &[na.into()], compute_blk, &[]);

        fb.switch_to_block(compute_blk);
        match op {
            PLUSOP | MINUSOP | TIMESOP => {
                let a64 = fb.ins().sextend(types::I64, a);
                let b64 = fb.ins().sextend(types::I64, b);
                let r64 = match op {
                    PLUSOP => fb.ins().iadd(a64, b64),
                    MINUSOP => fb.ins().isub(a64, b64),
                    TIMESOP => fb.ins().imul(a64, b64),
                    _ => unreachable!(),
                };
                let lo = fb.ins().icmp_imm_s(IntCC::SignedLessThan, r64, (i32::MIN as i64) + 1);
                let hi = fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, r64, i32::MAX as i64);
                let ovf = fb.ins().bor(lo, hi);
                let ok_blk = fb.create_block();
                fb.ins().brif(ovf, deopt, &[], ok_blk, &[]);
                fb.switch_to_block(ok_blk);
                let r32 = fb.ins().ireduce(types::I32, r64);
                fb.ins().jump(join_blk, &[r32.into()]);
            }
            MODOP | IDIVOP => {
                // Exact R floored div/mod for any non-NA `a` (including `a < 0`) and `b > 0`;
                // deopt on `b <= 0` so the VM handles zero/negative divisors.
                // `a == NA_INTEGER` (`i32::MIN`) was already filtered by `either_na` above,
                // so `sdiv`/`srem` and `q * b` can never trap or overflow.
                let le0_b = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, b, 0);
                let ok_blk = fb.create_block();
                fb.ins().brif(le0_b, deopt, &[], ok_blk, &[]);
                fb.switch_to_block(ok_blk);
                let r32 = if op == MODOP {
                    let rem = fb.ins().srem(a, b);
                    let neg_rem = fb.ins().icmp_imm_s(IntCC::SignedLessThan, rem, 0);
                    let adj = fb.ins().iadd(rem, b);
                    fb.ins().select(neg_rem, adj, rem)
                } else {
                    let q = fb.ins().sdiv(a, b);
                    let qb = fb.ins().imul(q, b);
                    let rem = fb.ins().isub(a, qb);
                    let neg_rem = fb.ins().icmp_imm_s(IntCC::SignedLessThan, rem, 0);
                    let q_m1 = fb.ins().iadd_imm_s(q, -1);
                    fb.ins().select(neg_rem, q_m1, q)
                };
                fb.ins().jump(join_blk, &[r32.into()]);
            }
            _ => unreachable!(),
        }

        fb.switch_to_block(join_blk);
        fb.block_params(join_blk)[0]
    }
}

pub(crate) fn emit_relop(fb: &mut FunctionBuilder, op: u8, a: CValue, ta: JType, b: CValue, tb: JType) -> CValue {
    let na = fb.ins().iconst(types::I32, NA_LOGICAL as i64);
    if ta == JType::Real || tb == JType::Real {
        let fa = if ta == JType::Real { a } else { emit_int_to_real(fb, a) };
        let fbv = if tb == JType::Real { b } else { emit_int_to_real(fb, b) };
        let unord = fb.ins().fcmp(FloatCC::Unordered, fa, fbv);
        let cc = match op {
            EQOP => FloatCC::Equal,
            NEOP => FloatCC::NotEqual,
            LTOP => FloatCC::LessThan,
            LEOP => FloatCC::LessThanOrEqual,
            GEOP => FloatCC::GreaterThanOrEqual,
            GTOP => FloatCC::GreaterThan,
            _ => unreachable!(),
        };
        let cmp = fb.ins().fcmp(cc, fa, fbv);
        let cmp32 = fb.ins().uextend(types::I32, cmp);
        fb.ins().select(unord, na, cmp32)
    } else {
        let ana = fb.ins().icmp_imm_s(IntCC::Equal, a, NA_INTEGER as i64);
        let bna = fb.ins().icmp_imm_s(IntCC::Equal, b, NA_INTEGER as i64);
        let either_na = fb.ins().bor(ana, bna);
        let cc = match op {
            EQOP => IntCC::Equal,
            NEOP => IntCC::NotEqual,
            LTOP => IntCC::SignedLessThan,
            LEOP => IntCC::SignedLessThanOrEqual,
            GEOP => IntCC::SignedGreaterThanOrEqual,
            GTOP => IntCC::SignedGreaterThan,
            _ => unreachable!(),
        };
        let cmp = fb.ins().icmp(cc, a, b);
        let cmp32 = fb.ins().uextend(types::I32, cmp);
        fb.ins().select(either_na, na, cmp32)
    }
}

fn run_compiled_loop(
    cx: &mut Cx,
    act: &mut Act,
    v: &View,
    cl: &CompiledLoop,
    stamp: u64,
    end: usize,
    fresh_compile: bool,
    cfg: super::Config,
) -> RResult<Option<usize>> {
    let code_ptr = cl.code_ptr;
    let meta_idx = cl.meta_idx;
    let n_scalars = cl.n_scalars;
    let n_vecs = cl.n_vecs;
    let has_complex = cl.has_complex;
    let needs_seq_s3_guard = cl.needs_seq_s3_guard;
    let n_fors = cl.fors.len();
    let nregs = cl.nregs;
    let vars = &cl.vars;
    let fors = &cl.fors;
    let base_guards = &cl.base_guards;
    let callees = &cl.callees;

    let rho = act.rho();
    let is_slot_frame = v.shape != cx.nil().sexp();
    // 1. Validate every `BaseGuard`, `seq` S3 cleanliness, and every pure-closure callee guard.
    for &sym in base_guards {
        if !base_guard_ok(cx, sym, rho) {
            return Ok(None);
        }
    }
    // SAFETY: `rho` is a live environment rooted in the current activation.
    if needs_seq_s3_guard && !crate::intrinsic::seq_s3_clean_in(cx, unsafe { Ref::from_sexp(rho, cx) }) {
        return Ok(None);
    }
    let mut callee_sexps = vec![Sexp::NULL; callees.len()];
    let mut depth_budget = 0i32;
    if !callees.is_empty() {
        let st = crate::prims::state(cx);
        if !cfg.closures || st.materialize.get() || st.forced == Some(Profile::Eval) || st.jit.get().disable_bytecode {
            return Ok(None);
        }
        let depth_avail = cx.expressions() - cx.eval_depth();
        if depth_avail <= 2 {
            return Ok(None);
        }
        depth_budget = depth_avail.min(MAX_NATIVE_DEPTH);
        for (ci, cg) in callees.iter().enumerate() {
            // SAFETY: `cg.sym` is immortal, `rho` is rooted.
            let Some(cur_fun) = (unsafe { cx.fun_lookup_raw(cg.sym, rho) }) else {
                return Ok(None);
            };
            // SAFETY: `cur_fun` is a live function object.
            let ok = unsafe {
                cur_fun.typ() == CLOSXP
                    && cur_fun.extra() & extra::closure::DEBUG_BITS == 0
                    && match cg.eval_depth {
                        Some(depth) => {
                            depth_budget > depth
                                && !crate::jit::compiled(cur_fun)
                                && !crate::jit::would_compile(cx, &st.jit.get(), cur_fun)
                                && crate::code::is_closure_code(cx, cur_fun.aux(), Profile::Eval, cur_fun.car())
                        }
                        None => crate::code::is_closure_code(cx, cur_fun.aux(), Profile::Bc, cur_fun.car()),
                    }
                    && crate::code::stamp(cur_fun.aux()) == cg.code_stamp
                    && cg.self_sym.is_none_or(|ss| cx.fun_lookup_raw(ss, cur_fun.tag()) == Some(cur_fun))
                    && super::closures::closure_guards_ok(
                        cx,
                        cur_fun.tag(),
                        &cg.guard_syms,
                        &cg.free_scalars,
                        &cg.sub_callees,
                    )
            };
            if !ok {
                return Ok(None);
            }
            callee_sexps[ci] = cur_fun;
        }
    }

    // 2. Populate entry scalar and vector buffers, verifying runtime types match.
    // S1: Commit deferred VM value-stack links BEFORE checking vector `refcnt()`
    // so operands live on the VM stack (e.g. `x + { for (...) x[i] <- ... }`)
    // are counted as shared and never mutated in place. Release before step 6
    // modifies VM registers on deopt (and on any early bail).
    let committed_links = if n_vecs > 0 { Some(crate::links::commit(cx)) } else { None };
    // Stack buffers avoid 6 heap allocations on every native loop entry.
    let mut scalars_stack = [0u64; 32];
    let mut scalars_heap = if n_scalars > 32 { vec![0u64; n_scalars] } else { Vec::new() };
    let scalars: &mut [u64] = if n_scalars > 32 { &mut scalars_heap } else { &mut scalars_stack[..n_scalars.max(1)] };
    let mut dirty_stack = [0u8; 32];
    let mut dirty_heap = if n_scalars > 32 { vec![0u8; n_scalars] } else { Vec::new() };
    let dirty: &mut [u8] = if n_scalars > 32 { &mut dirty_heap } else { &mut dirty_stack[..n_scalars.max(1)] };
    let mut vecs_stack = [VecDesc::default(); 16];
    let mut vecs_heap = if n_vecs > 16 { vec![VecDesc::default(); n_vecs] } else { Vec::new() };
    let vecs: &mut [VecDesc] = if n_vecs > 16 { &mut vecs_heap } else { &mut vecs_stack[..n_vecs.max(1)] };
    let mut vec_sexps_stack = [Sexp::NULL; 48];
    let mut vec_sexps_heap = if vars.len() > 48 { vec![Sexp::NULL; vars.len()] } else { Vec::new() };
    let vec_sexps: &mut [Sexp] =
        if vars.len() > 48 { &mut vec_sexps_heap } else { &mut vec_sexps_stack[..vars.len().max(1)] };
    let mut for_descs_stack = [ForDesc::default(); 8];
    let mut for_descs_heap = if n_fors > 8 { vec![ForDesc::default(); n_fors] } else { Vec::new() };
    let for_descs: &mut [ForDesc] =
        if n_fors > 8 { &mut for_descs_heap } else { &mut for_descs_stack[..n_fors.max(1)] };
    let no_inplace = cx.no_inplace();

    let prep_ok = (|| -> Option<()> {
        for (vi, vs) in vars.iter().enumerate() {
            // S1: every deferred write (`SetVar` / `ForStep`) must target a writable
            // local binding (not locked, active, pending, aliased, or an unbound
            // binding in a locked frame). Otherwise fall back to the VM so R's exact
            // error is raised at the right iteration.
            if vs.written {
                if vs.super_assign {
                    // SAFETY: `rho` and `vs.sym` are live.
                    if !unsafe { super_binding_writable(cx, rho, vs.sym) } {
                        return None;
                    }
                } else {
                    if is_slot_frame && vs.slot == 0 {
                        return None;
                    }
                    // SAFETY: `rho`, `v.shape`, and `vs.sym` are live.
                    if !unsafe { local_binding_writable(cx, rho, v.shape, vs.sym, vs.slot, true) } {
                        return None;
                    }
                }
            }
            if !vs.needs_entry {
                continue;
            }
            // SAFETY: `rho` and `v.shape` are live, `vs.sym` is immortal.
            let b = unsafe {
                if is_slot_frame {
                    if vs.slot != 0 {
                        match cx.frame_slot_raw(rho, v.shape, vs.slot as usize - 1) {
                            Some(b) => b,
                            None => cx.var_lookup_raw(vs.sym, rho),
                        }
                    } else {
                        cx.var_lookup_skip_raw(vs.sym, rho, v.shape)
                    }
                } else {
                    cx.var_lookup_raw(vs.sym, rho)
                }
            };
            let (b_val, from_promise) = match b {
                RawBinding::Scalar(Scalar::Real(d)) if vs.ty == JType::Real && !vs.named() => {
                    scalars[vs.buf_idx] = d.to_bits();
                    continue;
                }
                RawBinding::Scalar(Scalar::Int(i)) if vs.ty == JType::Int => {
                    scalars[vs.buf_idx] = i as u32 as u64;
                    continue;
                }
                RawBinding::Scalar(Scalar::Lgl(l)) if vs.ty == JType::Lgl && !vs.entry_lgl_fresh() => {
                    scalars[vs.buf_idx] = l.0 as u32 as u64;
                    continue;
                }
                // SAFETY: `x` is a live binding value.
                RawBinding::Forced(x) => (unsafe { unwrap_forced_promise(x).0 }, true),
                // SAFETY: `x` is a live binding value.
                RawBinding::Value(x) => unsafe { unwrap_forced_promise(x) },
                _ => return None,
            };
            // SAFETY: `b_val` is a live binding value.
            if unsafe { probe_binding_type(cx, b_val) } != Some((vs.ty, vs.flags))
                || (vs.named() && vs.ty.is_scalar() && from_promise)
            {
                return None;
            }
            match vs.ty {
                JType::Real => {
                    // SAFETY: `probe_sexp_type` verified `b_val` is a non-ALTREP length-1 `REALSXP`.
                    scalars[vs.buf_idx] = unsafe { *(b_val.std_data() as *const f64) }.to_bits();
                }
                JType::Complex => {
                    // SAFETY: `probe_sexp_type` verified `b_val` is a non-ALTREP length-1 `CPLXSXP`.
                    let z = unsafe { *(b_val.std_data() as *const robigo_rtcore::Rcomplex) };
                    scalars[vs.buf_idx] = z.r.to_bits();
                    scalars[vs.buf_idx + 1] = z.i.to_bits();
                }
                JType::Int | JType::Lgl => {
                    // SAFETY: `probe_sexp_type` verified `b_val` is a non-ALTREP length-1 `INTSXP`/`LGLSXP`.
                    scalars[vs.buf_idx] = unsafe { *(b_val.std_data() as *const i32) } as u32 as u64;
                }
                JType::VecReal | JType::VecInt | JType::VecLgl => {
                    // Expanded `CompactSeq` ALTREP vectors are read-only standard vectors.
                    // SAFETY: `b_val` is a live vector verified by `probe_sexp_type`.
                    let (src_vec, is_expanded_altrep) = unsafe {
                        if b_val.is_altrep() {
                            (robigo_rtcore::altrep::own::expanded(b_val)?, true)
                        } else {
                            (b_val, false)
                        }
                    };
                    // S2: Writable ONLY if not an expanded ALTREP, the binding lives in
                    // `rho`'s own writable local frame (or a writable enclosing binding
                    // for `<<-` subassign), is not promise-backed, is unshared
                    // (`refcnt <= 1` with stack links committed), not traced, and `!cx.no_inplace()`.
                    let binding_writable = if vs.super_assign {
                        // SAFETY: `rho` and `vs.sym` are live.
                        unsafe { super_binding_writable(cx, rho, vs.sym) }
                    } else {
                        // SAFETY: `rho`, `v.shape`, and `vs.sym` are live.
                        unsafe { local_binding_writable(cx, rho, v.shape, vs.sym, vs.slot, false) }
                    };
                    let writable = !is_expanded_altrep
                        && !no_inplace
                        && !from_promise
                        && binding_writable
                        // SAFETY: `src_vec` is a live standard vector.
                        && unsafe { src_vec.refcnt() <= 1 && (src_vec.extra() & extra::vector::TRACE == 0) };
                    if writable && vs.stored {
                        // SAFETY: `src_vec` is a live standard vector.
                        unsafe { src_vec.clear_sorted_meta() };
                    }
                    vecs[vs.buf_idx] = VecDesc {
                        // SAFETY: `src_vec` is a non-ALTREP standard vector.
                        data: unsafe { src_vec.std_data() },
                        // SAFETY: `src_vec` is a non-ALTREP standard vector.
                        len: unsafe { src_vec.std_len() as i64 },
                        writable: u64::from(writable),
                        start: 0,
                        step: 0,
                    };
                    vec_sexps[vi] = b_val;
                }
                JType::MatReal | JType::MatInt | JType::MatLgl => {
                    let binding_writable = if vs.super_assign {
                        // SAFETY: `rho` and `vs.sym` are live.
                        unsafe { super_binding_writable(cx, rho, vs.sym) }
                    } else {
                        // SAFETY: `rho`, `v.shape`, and `vs.sym` are live.
                        unsafe { local_binding_writable(cx, rho, v.shape, vs.sym, vs.slot, false) }
                    };
                    let writable = !no_inplace
                        && !from_promise
                        && binding_writable
                        // SAFETY: `b_val` is a live standard matrix.
                        && unsafe { b_val.refcnt() <= 1 && (b_val.extra() & extra::vector::TRACE == 0) };
                    if writable && vs.stored {
                        // SAFETY: `b_val` is a live standard matrix.
                        unsafe { b_val.clear_sorted_meta() };
                    }
                    // SAFETY: `probe_sexp_type` verified `dim` is a length-2 `INTSXP`.
                    let (nrow, ncol) = unsafe {
                        let (d, _) = matrix_dim_attrs(cx, b_val.attrib_raw())?;
                        let dp = d.std_data() as *const i32;
                        (*dp as i64, *dp.add(1) as i64)
                    };
                    vecs[vs.buf_idx] = VecDesc {
                        // SAFETY: `b_val` is a non-ALTREP standard matrix.
                        data: unsafe { b_val.std_data() },
                        // SAFETY: `b_val` is a non-ALTREP standard matrix.
                        len: unsafe { b_val.std_len() as i64 },
                        writable: u64::from(writable),
                        start: nrow,
                        step: ncol,
                    };
                    vec_sexps[vi] = b_val;
                }
                JType::CompactInt => {
                    // SAFETY: `probe_sexp_type` verified `b_val` is an unexpanded `OwnClass::IntSeq`.
                    let (total, n1, inc) = unsafe { robigo_rtcore::altrep::own::compact_info(b_val) };
                    vecs[vs.buf_idx] = VecDesc {
                        data: std::ptr::null_mut(),
                        len: total as i64,
                        writable: 0,
                        start: n1 as i64,
                        step: inc as i64,
                    };
                    vec_sexps[vi] = b_val;
                }
                JType::CompactReal => {
                    // SAFETY: `probe_sexp_type` verified `b_val` is an unexpanded `OwnClass::RealSeq`.
                    let (total, n1, inc) = unsafe { robigo_rtcore::altrep::own::compact_info(b_val) };
                    vecs[vs.buf_idx] = VecDesc {
                        data: std::ptr::null_mut(),
                        len: total as i64,
                        writable: 0,
                        start: n1.to_bits() as i64,
                        step: inc.to_bits() as i64,
                    };
                    vec_sexps[vi] = b_val;
                }
                JType::VecList => {
                    let binding_writable = if vs.super_assign {
                        // SAFETY: `rho` and `vs.sym` are live.
                        unsafe { super_binding_writable(cx, rho, vs.sym) }
                    } else {
                        // SAFETY: `rho`, `v.shape`, and `vs.sym` are live.
                        unsafe { local_binding_writable(cx, rho, v.shape, vs.sym, vs.slot, false) }
                    };
                    let writable = !no_inplace
                        && !from_promise
                        && binding_writable
                        // SAFETY: `b_val` is a live standard `VECSXP`.
                        && unsafe { b_val.refcnt() <= 1 && (b_val.extra() & extra::vector::TRACE == 0) };
                    // SAFETY: `b_val` is a non-ALTREP standard `VECSXP`.
                    let cur_len = unsafe { b_val.std_len() as i64 };
                    // SAFETY: `b_val` is a non-ALTREP standard `VECSXP`; `truelen` is
                    // capacity only when `GROWABLE` is set.
                    let cap = unsafe {
                        if b_val.gp() & robigo_heap::gp::vector::GROWABLE != 0 {
                            (b_val.truelen() as i64).max(cur_len)
                        } else {
                            cur_len
                        }
                    };
                    vecs[vs.buf_idx] = VecDesc {
                        // SAFETY: `b_val` is a non-ALTREP standard `VECSXP`.
                        data: unsafe { b_val.std_data() },
                        len: cur_len,
                        writable: u64::from(writable),
                        start: cap,
                        step: b_val.as_ptr() as usize as i64,
                    };
                    vec_sexps[vi] = b_val;
                }
            }
        }

        // 3. Populate `ForDesc`s from `act`'s `for` loop state registers (outer `for` loops only;
        // inner `for` loops are initialized by `Op::ForPrep` inside native code).
        for (fi, fspec) in fors.iter().enumerate() {
            if fspec.is_inner {
                continue;
            }
            let a = fspec.state_reg;
            let cur_i = act.get(a + 1).as_real()? as i64;
            let cur_n = act.get(a + 2).as_real()? as i64;
            let compact = act.get(a + 5).as_object()?;
            // SAFETY: `compact` and `act.obj(a)` are rooted in `act`.
            unsafe {
                if compact.typ() != NILSXP {
                    if robigo_rtcore::altrep::own::expanded(compact).is_some() {
                        let buf = act.obj(a);
                        if buf.typ() != if fspec.elem_ty == JType::Int { INTSXP } else { REALSXP } {
                            return None;
                        }
                        for_descs[fi] = ForDesc {
                            idx: cur_i,
                            len: cur_n,
                            start: 0,
                            step: 0,
                            data: buf.std_data(),
                            cur_val: 0,
                            stepped: 0,
                            active: 0,
                        };
                    } else {
                        let (total, n1, inc) = robigo_rtcore::altrep::own::compact_info(compact);
                        let base = act.get(a + 6).as_real()? as i64;
                        if fspec.elem_ty == JType::Int && compact.typ() == INTSXP {
                            for_descs[fi] = ForDesc {
                                idx: base + cur_i,
                                len: total as i64,
                                start: n1 as i64,
                                step: inc as i64,
                                data: std::ptr::null(),
                                cur_val: 0,
                                stepped: 0,
                                active: 0,
                            };
                        } else {
                            return None;
                        }
                    }
                } else {
                    let seq = act.obj(a);
                    let expected = if fspec.elem_ty == JType::Int { INTSXP } else { REALSXP };
                    if seq.typ() != expected || seq.is_altrep() {
                        return None;
                    }
                    for_descs[fi] = ForDesc {
                        idx: cur_i,
                        len: cur_n,
                        start: 0,
                        step: 0,
                        data: seq.std_data(),
                        cur_val: 0,
                        stepped: 0,
                        active: 0,
                    };
                }
            }
        }

        // 3b. Validate preheader `fast_flags` assumptions (`FAST_FOR0_*`, `FAST_NON_NA_INTS`).
        if cl.fast_flags != 0 {
            if cl.fast_flags & FAST_FOR0_UNIT_INT != 0 {
                if fors.is_empty() || fors[0].is_inner || fors[0].elem_ty != JType::Int {
                    return None;
                }
                let fd = &for_descs[0];
                if !fd.data.is_null() || fd.step != 1 {
                    return None;
                }
                if fd.idx < fd.len {
                    let first_i = fd.start.checked_add(fd.idx)?;
                    let last_i = fd.start.checked_add(fd.len - 1)?;
                    if first_i <= (i32::MIN as i64) || last_i > i32::MAX as i64 {
                        return None;
                    }
                    if cl.fast_flags & FAST_FOR0_NONNEG != 0 && first_i < 0 {
                        return None;
                    }
                    if cl.fast_flags & FAST_FOR0_BCE != 0 {
                        if first_i < 1 {
                            return None;
                        }
                        for &bi in &cl.bce_read_vecs {
                            if last_i > vecs[bi].len {
                                return None;
                            }
                        }
                        for &bi in &cl.bce_write_vecs {
                            if vecs[bi].writable == 0 || last_i > vecs[bi].len {
                                return None;
                            }
                        }
                    }
                }
            }
            if cl.fast_flags & FAST_NON_NA_INTS != 0 {
                for vs in vars.iter() {
                    if vs.ty == JType::Int && vs.needs_entry && (scalars[vs.buf_idx] as u32 as i32) == NA_INTEGER {
                        return None;
                    }
                }
            }
        }
        Some(())
    })();

    if prep_ok.is_none() {
        if let Some(old) = committed_links {
            crate::links::release(cx, old);
        }
        return Ok(None);
    }

    let regs_out_len = if has_complex { nregs * 2 } else { nregs };
    let mut regs_out_stack = [0u64; 128];
    let mut regs_out_heap = if regs_out_len > 128 { vec![0u64; regs_out_len] } else { Vec::new() };
    let regs_out: &mut [u64] =
        if regs_out_len > 128 { &mut regs_out_heap } else { &mut regs_out_stack[..regs_out_len.max(1)] };
    let start_evalcount = cx.bc_evalcount().get();
    let start_for0_idx = for_descs[0].idx;
    let cx_ref: &Cx = cx;
    let mut jctx = JitCtx {
        evalcount: cx.evalcount().get(),
        cx: std::ptr::from_ref(&cx_ref).cast(),
        poll_ptr: cx.poll_word_ptr(),
        bc_evalcount: start_evalcount,
        depth_budget,
        deopt_pc: u32::MAX,
        status: STATUS_OK,
        visible: VIS_KEEP,
        no_inplace: u8::from(no_inplace),
        op_lost: 0,
        slice_out: [0; 3],
    };

    // 4. Call the compiled native loop!
    // SAFETY: `code_ptr` is finalized Cranelift code matching `LoopFn`; all
    // buffers are valid for the duration of the call, and native code never
    // allocates or triggers GC.
    {
        let head = &crate::prims::state(cx_ref).active_native;
        let active_frame = crate::framestate::ActiveNativeFrame {
            prev: head.get(),
            meta_idx,
            kind: crate::framestate::NativeCodeKind::Loop,
            code_stamp: stamp,
            entry_pc: code_ptr as usize,
            initial_depth: depth_budget,
            depth_budget_ptr: std::ptr::null(),
            deopt_pc_ptr: std::ptr::addr_of!(jctx.deopt_pc),
        };
        // SAFETY: `active_frame` lives on this stack frame for the duration of `_guard`.
        let _guard = unsafe { crate::framestate::ActiveNativeGuard::push(head, &active_frame) };
        // SAFETY: `code_ptr` is finalized Cranelift code matching `LoopFn` and all slice buffers outlive the call.
        unsafe {
            code_ptr(
                &mut jctx,
                scalars.as_mut_ptr(),
                dirty.as_mut_ptr(),
                vecs.as_mut_ptr(),
                for_descs.as_mut_ptr(),
                regs_out.as_mut_ptr(),
            );
        }
        if cx_ref.prof_due() {
            crate::prof::serve_native_prof_due(cx_ref);
        }
    }

    // Release committed stack links BEFORE step 6 writes any VM registers on deopt.
    if let Some(old) = committed_links {
        crate::links::release(cx, old);
    }

    // Record `LoopState::Hot` in `FeedbackVector` (and the site's bit in
    // `Cx::native_hot_bloom`) for immediate re-entry only once this loop
    // demonstrates meaningful trip count (>= 16 iterations in one entry),
    // avoiding re-entry overhead on tiny 2-3 iteration loops (e.g. `fannkuch`).
    let ran_iters = (jctx.bc_evalcount - start_evalcount).abs() >= 16
        || (n_fors > 0 && (for_descs[0].idx - start_for0_idx) >= 16)
        || (fresh_compile && jctx.status == STATUS_OK && n_fors > 1);
    if ran_iters {
        mark_loop_hot(cx, act, v, v.stamp, end, fresh_compile);
    }

    // 5. Commit `bc_evalcount` and `R_Visible`.
    // On a clean loop exit (`STATUS_OK`), position `bc_evalcount` right before
    // the next `(c & mask) == 0` trigger (alternating `mask` and `mask - 1` by
    // `entries` parity) so an enclosing outer loop's next `BackJmp` probes
    // `on_backjmp` whether 0 or 1 evals occur between inner exit and outer back-edge.
    let mut next_evalcount = jctx.bc_evalcount;
    if jctx.status == STATUS_OK {
        let mask = cx.native_loop_mask();
        if mask > 1 && jctx.bc_evalcount < 1024 - mask {
            let phase = cx.ext::<super::Engine>().map_or(0, |e| e.inner.borrow().stats.loop_entries & 1) as i32;
            next_evalcount = (jctx.bc_evalcount | mask) - phase;
        }
    }
    cx.bc_evalcount().set(next_evalcount);
    cx.evalcount().set(jctx.evalcount);
    match jctx.visible {
        VIS_TRUE => cx.set_visible(true),
        VIS_FALSE => cx.set_visible(false),
        _ => {}
    }

    // 6. Restore live VM registers on deopt FIRST (before any `commit_scalar`
    // or `materialize_inner_for` that might allocate/collect under `ROBIGO_GC_MOVE=1`),
    // so `vec_sexps` and `callee_sexps` are rooted in `act`'s value-stack slots
    // before anything can move them.
    let next_pc = jctx.deopt_pc as usize;
    let mut pending_slice: Option<(Reg, Option<usize>)> = None;
    let mut pending_complex: Vec<(Reg, robigo_rtcore::Rcomplex)> = Vec::new();
    if let Some(eng) = cx.ext::<super::Engine>() {
        let mut inner = eng.inner.borrow_mut();
        inner.stats.loop_entries += 1;
        if jctx.status == STATUS_DEOPT {
            inner.stats.loop_deopts += 1;
            if cfg.trace {
                eprintln!("robigo-jit: deopt loop stamp={stamp} at pc={next_pc}");
            }
        }
        let touched_gen = cl.gen_id;
        cl.entries.set(cl.entries.get() + 1);
        if jctx.status == STATUS_DEOPT && !ran_iters {
            cl.deopts.set(cl.deopts.get() + 1);
        }
        if let Some(dp) = cl.deopt_map.get(&next_pc) {
            let nil_sexp = cx.nil().sexp();
            let base_env = cx.base_env().sexp();
            for &(r, dr) in &dp.live_regs {
                // SAFETY: unboxed scalar or live Sexp from this activation
                // (nothing has allocated or collected since native code returned).
                unsafe {
                    match dr {
                        DeoptReg::Scalar(JType::Real) => {
                            act.set(r, Slot::real(f64::from_bits(regs_out[r as usize])));
                        }
                        DeoptReg::Scalar(JType::Int) => {
                            act.set(r, Slot::int(regs_out[r as usize] as u32 as i32));
                        }
                        DeoptReg::Scalar(JType::Lgl) => {
                            act.set(r, Slot::logical(regs_out[r as usize] as u32 as i32));
                        }
                        DeoptReg::FreshLgl => {
                            act.set(r, Slot::logical_fresh(regs_out[r as usize] as u32 as i32));
                        }
                        DeoptReg::Scalar(JType::Complex) => {
                            pending_complex.push((
                                r,
                                robigo_rtcore::Rcomplex {
                                    r: f64::from_bits(regs_out[r as usize]),
                                    i: f64::from_bits(regs_out[nregs + r as usize]),
                                },
                            ));
                        }
                        DeoptReg::VecVar(vi) => {
                            act.set(r, Slot::object(vec_sexps[vi]));
                        }
                        DeoptReg::Callee(ci) => {
                            act.set(r, Slot::object(callee_sexps[ci]));
                        }
                        DeoptReg::BaseFun(sym) => {
                            if let RawBinding::Value(b) = cx.var_lookup_raw(sym, base_env) {
                                let f = unwrap_forced_promise(b).0;
                                act.set(r, Slot::object(f));
                            }
                        }
                        DeoptReg::Nil => {
                            act.set(r, Slot::object(nil_sexp));
                        }
                        DeoptReg::Seq => {
                            pending_slice = Some((r, None));
                        }
                        DeoptReg::Slice(vi) => {
                            pending_slice = Some((r, Some(vi)));
                        }
                        DeoptReg::Scalar(_) => unreachable!(),
                    }
                }
            }
        }
        if touched_gen != 0 && touched_gen != inner.active_gen_id() {
            inner.touch_gen(touched_gen);
        }
    }
    // Root active inner `VecVar` `for`-loop sequences in `act[a]` BEFORE any
    // allocation (`pending_complex` / `pending_slice` / `materialize_inner_for`)
    // can trigger GC under `ROBIGO_GC_MOVE=1`.
    for (fi, fspec) in fors.iter().enumerate() {
        if fspec.is_inner
            && let Some(svi) = fspec.src_var
            && for_descs[fi].active != 0
        {
            // SAFETY: `vec_sexps[svi]` is live; nothing has collected since native code returned.
            unsafe { act.set(fspec.state_reg, Slot::object(vec_sexps[svi])) };
        }
    }
    for (r, z) in pending_complex {
        let s = cx.retry_alloc(|cx| cx.alloc_vector_raw(CPLXSXP, 1))?;
        // SAFETY: `s` is a freshly allocated length-1 `CPLXSXP` for this isolate.
        unsafe {
            *(s.std_data() as *mut robigo_rtcore::Rcomplex) = z;
            act.set(r, Slot::object(s));
        }
    }
    if let Some((r, src_opt)) = pending_slice {
        let [s_start, s_len, s_step] = jctx.slice_out;
        let len = s_len.max(0) as usize;
        match src_opt {
            None => {
                // Materialize compact integer sequence `s_start..` directly into `act[r]`.
                let end_val = s_start + (s_len - 1) * s_step;
                cx.compact_intrange(s_start, end_val, act.out(r))?;
            }
            Some(vi) => {
                let src_sexp = vec_sexps[vi];
                let vty = vars[vi].ty;
                cx.scope(|cx, sc| -> RResult<()> {
                    // SAFETY: `src_sexp` is live before this allocation.
                    let src_root = sc.root(cx, unsafe { Ref::from_sexp(src_sexp, cx) });
                    let stype = match vty {
                        JType::VecReal => REALSXP,
                        JType::VecInt => INTSXP,
                        JType::VecLgl => LGLSXP,
                        _ => unreachable!(),
                    };
                    let out = cx.retry_alloc(|cx| cx.alloc_vector_raw(stype, len))?;
                    // SAFETY: `out` is a freshly allocated standard vector of `len` elements;
                    // `src_root` is rooted and its endpoints were checked in-bounds by `DfltSubset`.
                    unsafe {
                        let raw_s = src_root.bind(cx).sexp();
                        let src_s = if raw_s.is_altrep() {
                            robigo_rtcore::altrep::own::expanded(raw_s).expect("robigo: expanded own ALTREP")
                        } else {
                            raw_s
                        };
                        match vty {
                            JType::VecReal => {
                                let sp = src_s.std_data() as *const f64;
                                let dp = out.std_data() as *mut f64;
                                for k in 0..len {
                                    let idx0 = (s_start + (k as i64) * s_step - 1) as usize;
                                    *dp.add(k) = *sp.add(idx0);
                                }
                            }
                            JType::VecInt | JType::VecLgl => {
                                let sp = src_s.std_data() as *const i32;
                                let dp = out.std_data() as *mut i32;
                                for k in 0..len {
                                    let idx0 = (s_start + (k as i64) * s_step - 1) as usize;
                                    *dp.add(k) = *sp.add(idx0);
                                }
                            }
                            _ => unreachable!(),
                        }
                        act.set(r, Slot::object(out));
                    }
                    Ok(())
                })?;
            }
        }
    }

    // 7. Commit `for` loop state back to `act` (loop variable values are
    // committed in chronological order by step 8 via `dirty`).
    for (fi, fspec) in fors.iter().enumerate() {
        let fd = for_descs[fi];
        let a = fspec.state_reg;
        if fspec.is_inner {
            if fd.active != 0 {
                materialize_inner_for(cx, act, a, vars[fspec.var_idx].sym, fd, fspec.src_var.is_some())?;
            }
            continue;
        }
        if fd.stepped == 0 {
            continue;
        }
        let compact = act.obj(a + 5);
        // SAFETY: `act`'s `for` state registers hold rooted objects.
        unsafe {
            if compact.typ() != NILSXP && robigo_rtcore::altrep::own::expanded(compact).is_none() {
                sync_compact_for_chunk(act, a, fd);
            } else {
                act.set(a + 1, Slot::real(fd.idx as f64));
            }
        }
    }

    // 8. Commit all dirty local scalar variables back to `rho`.
    for vs in vars {
        if vs.ty.is_loop_scalar() && vs.written && dirty[vs.buf_idx] != 0 {
            let raw_hi = if vs.ty == JType::Complex { scalars[vs.buf_idx + 1] } else { 0 };
            commit_scalar(cx, act, *vs, scalars[vs.buf_idx], raw_hi)?;
        }
    }

    Ok(Some(next_pc))
}

/// Refill a compact `for` loop's 1024-element chunk buffer and position
/// registers (`a + 1`, `a + 2`, `a + 6`) to match `fd.idx`.
///
/// # Safety
/// `act.obj(a)` is the live `INTSXP` or `REALSXP` chunk buffer of at least `chunk_len` elements.
unsafe fn sync_compact_for_chunk(act: &Act, a: Reg, fd: ForDesc) {
    const FOR_CHUNK: i64 = 1024;
    // SAFETY: caller's contract.
    unsafe {
        if fd.idx >= fd.len {
            // S2: always initialize `a + 1`, `a + 2`, and `a + 6` so an exhausted
            // materialized inner loop triggers `for_refill` cleanly (`cur_i >= cur_n`
            // and `base + cur_n == fd.len >= total`) without reading an uninitialized `a + 2`.
            act.set(a + 1, Slot::real(0.0));
            act.set(a + 2, Slot::real(0.0));
            act.set(a + 6, Slot::real(fd.len as f64));
        } else {
            let chunk_base = (fd.idx / FOR_CHUNK) * FOR_CHUNK;
            let chunk_len = (fd.len - chunk_base).min(FOR_CHUNK);
            let chunk_idx = fd.idx - chunk_base;
            let buf = act.obj(a);
            if buf.typ() == REALSXP {
                let d = std::slice::from_raw_parts_mut(buf.inline_data() as *mut f64, chunk_len as usize);
                let n1 = f64::from_bits(fd.start as u64);
                let inc = f64::from_bits(fd.step as u64);
                for (k, slot) in d.iter_mut().enumerate() {
                    *slot = n1 + inc * ((chunk_base + k as i64) as f64);
                }
            } else {
                let d = std::slice::from_raw_parts_mut(buf.inline_data() as *mut i32, chunk_len as usize);
                let mut cur = (fd.start + fd.step * chunk_base) as i32;
                let step = fd.step as i32;
                for slot in d {
                    *slot = cur;
                    cur = cur.wrapping_add(step);
                }
            }
            act.set(a + 1, Slot::real(chunk_idx as f64));
            act.set(a + 2, Slot::real(chunk_len as f64));
            act.set(a + 6, Slot::real(chunk_base as f64));
        }
    }
}

fn materialize_inner_for(cx: &mut Cx, act: &Act, a: Reg, sym: Sexp, fd: ForDesc, is_vec_var: bool) -> RResult<()> {
    const FOR_CHUNK: usize = 1024;
    let nil = cx.nil().sexp();
    let is_compact = if is_vec_var {
        // `act[a]` already holds the rooted sequence (`VecVar` rooted before step 6 allocations).
        let seq = act.obj(a);
        // SAFETY: `seq` is a live object of this isolate.
        unsafe { seq.incref() };
        // SAFETY: `seq` is live.
        if unsafe { seq.is_altrep() } {
            // SAFETY: `seq` is a live compact sequence.
            unsafe { act.set(a + 5, Slot::object(seq)) };
            // SAFETY: `seq` is live.
            if let Some(exp) = unsafe { robigo_rtcore::altrep::own::expanded(seq) } {
                // SAFETY: `exp` is live and kept alive by `seq` in `a + 5`.
                unsafe { act.set(a, Slot::object(exp)) };
                false
            } else {
                // SAFETY: `seq` is an unexpanded compact `INTSXP` or `REALSXP`.
                let stype = unsafe { seq.typ() };
                let cap = (fd.len as usize).min(FOR_CHUNK);
                let buf = cx.retry_alloc(|cx| cx.alloc_vector_raw(stype, cap))?;
                // SAFETY: `buf` is freshly allocated for this isolate.
                unsafe { act.set(a, Slot::object(buf)) };
                true
            }
        } else {
            // Standard vector stays in `a` with `a + 5 = R_NilValue`.
            // SAFETY: `nil` is immortal.
            unsafe { act.set(a + 5, Slot::object(nil)) };
            false
        }
    } else {
        let end_val = fd.start + fd.step * (fd.len - 1);
        // 1. Allocate the sequence (`compact_intrange` returns a plain length-1 INTSXP
        //    for singletons like `i:i`, or an ALTREP compact intseq for `len >= 2`).
        cx.compact_intrange(fd.start, end_val, act.out(a + 5))?;
        // SAFETY: `act.obj(a + 5)` is the freshly allocated sequence.
        let seq = act.obj(a + 5);
        // SAFETY: `seq` is a live object of this isolate.
        unsafe { seq.incref() };
        // SAFETY: `seq` is live.
        let is_compact = unsafe { seq.is_altrep() };
        if is_compact {
            // 2a. ALTREP compact sequence stays in `a + 5`; allocate the chunk buffer in `a`.
            let cap = (fd.len as usize).min(FOR_CHUNK);
            let buf = cx.retry_alloc(|cx| cx.alloc_vector_raw(INTSXP, cap))?;
            // SAFETY: `buf` is freshly allocated for this isolate.
            unsafe { act.set(a, Slot::object(buf)) };
        } else {
            // 2b. Standard vector (e.g. singleton `i:i`): lives in `a`, with `a + 5 = R_NilValue`.
            // SAFETY: `seq` is live and rooted in `a + 5` until moved to `a`.
            unsafe {
                act.set(a, Slot::object(seq));
                act.set(a + 5, Slot::object(nil));
            }
        }
        is_compact
    };
    // 3. Ensure `sym` is bound in `rho` (to `R_NilValue` if not yet stepped) and cache its binding cell in `act[a + 4]`.
    // SAFETY: `sym` and `nil` are immortal.
    unsafe {
        if fd.stepped == 0 {
            let s = act.scratch(crate::ir::R_SCRATCH, sym);
            let v = act.scratch(crate::ir::R_SCRATCH2, nil);
            let r = cx.define_var(s, v, act.root(crate::ir::R_ENV));
            act.kill(crate::ir::R_SCRATCH, u32::MAX);
            act.kill(crate::ir::R_SCRATCH2, u32::MAX);
            r?;
        }
        let s = act.scratch(crate::ir::R_SCRATCH, sym);
        let r = cx.find_var_loc_in_frame(act.root(crate::ir::R_ENV), s, act.out(a + 4));
        act.kill(crate::ir::R_SCRATCH, u32::MAX);
        let found = r?;
        let cell = match act.get(a + 4).as_object() {
            Some(c) if found && c.typ() == LISTSXP && c.gp() & (1 << 15) == 0 => c,
            _ => nil,
        };
        act.set(a + 3, Slot::object(nil));
        act.set(a + 4, Slot::object(cell));
        if is_compact {
            sync_compact_for_chunk(act, a, fd);
        } else {
            act.set(a + 1, Slot::real(fd.idx as f64));
            act.set(a + 2, Slot::real(fd.len as f64));
            act.set(a + 6, Slot::real(0.0));
        }
    }
    Ok(())
}

fn commit_scalar(cx: &mut Cx, act: &Act, vs: VarSpec, raw: u64, raw_hi: u64) -> RResult<()> {
    if vs.named() {
        // Only a named real sum reaches here. Re-read the rooted binding
        // after any previous commits (a moving collection may have run).
        return cx.scope(|cx, scope| {
            // SAFETY: the symbol is immortal and the checked local binding
            // remains unchanged until this deferred store.
            let (sym, old) = unsafe {
                let RawBinding::Value(old) = cx.var_lookup_raw(vs.sym, act.rho()) else { unreachable!() };
                (scope.root(cx, Ref::from_sexp(vs.sym, cx)), scope.root(cx, Ref::from_sexp(old, cx)))
            };
            let out = scope.out(cx);
            let val = out.root();
            cx.shallow_duplicate(old, out)?;
            cx.unique_mut::<f64>(val)?.as_mut_slice()[0] = f64::from_bits(raw);
            cx.define_var(sym, val, act.root(crate::ir::R_ENV))
        });
    }
    if vs.ty == JType::Complex {
        let z = robigo_rtcore::Rcomplex { r: f64::from_bits(raw), i: f64::from_bits(raw_hi) };
        return cx.scope(|cx, scope| -> RResult<()> {
            // SAFETY: `vs.sym` is immortal.
            let sym_r = scope.root(cx, unsafe { Ref::from_sexp(vs.sym, cx) });
            let val_sexp = cx.retry_alloc(|cx| cx.alloc_vector_raw(CPLXSXP, 1))?;
            // SAFETY: freshly allocated length-1 `CPLXSXP`.
            unsafe { *(val_sexp.std_data() as *mut robigo_rtcore::Rcomplex) = z };
            // SAFETY: `val_sexp` is freshly allocated and live.
            let val_r = scope.root(cx, unsafe { Ref::from_sexp(val_sexp, cx) });
            if vs.super_assign {
                // SAFETY: `enclos` is the live enclosing env of `act.rho()`.
                let enc_r = scope.root(cx, unsafe { Ref::from_sexp(robigo_heap::env::enclos(act.rho()), cx) });
                cx.set_var(sym_r, val_r, enc_r)
            } else {
                cx.define_var(sym_r, val_r, act.root(crate::ir::R_ENV))
            }
        });
    }
    if vs.ty == JType::Lgl && vs.lgl_fresh {
        return cx.scope(|cx, scope| -> RResult<()> {
            // SAFETY: `vs.sym` is immortal.
            let sym_r = scope.root(cx, unsafe { Ref::from_sexp(vs.sym, cx) });
            let val_sexp = cx.retry_alloc(|cx| cx.alloc_vector_raw(LGLSXP, 1))?;
            // SAFETY: freshly allocated length-1 `LGLSXP`.
            unsafe { *(val_sexp.std_data() as *mut i32) = raw as u32 as i32 };
            // SAFETY: `val_sexp` is freshly allocated and live.
            let val_r = scope.root(cx, unsafe { Ref::from_sexp(val_sexp, cx) });
            if vs.super_assign {
                // SAFETY: `enclos` is the live enclosing env of `act.rho()`.
                let enc_r = scope.root(cx, unsafe { Ref::from_sexp(robigo_heap::env::enclos(act.rho()), cx) });
                cx.set_var(sym_r, val_r, enc_r)
            } else {
                cx.define_var(sym_r, val_r, act.root(crate::ir::R_ENV))
            }
        });
    }
    let sc = match vs.ty {
        JType::Real => Scalar::Real(f64::from_bits(raw)),
        JType::Int => Scalar::Int(raw as u32 as i32),
        JType::Lgl => Scalar::Lgl(Lgl(raw as u32 as i32)),
        _ => return Ok(()),
    };
    if vs.super_assign {
        return cx.scope(|cx, scope| -> RResult<()> {
            // SAFETY: `vs.sym` is immortal.
            let sym_r = scope.root(cx, unsafe { Ref::from_sexp(vs.sym, cx) });
            // SAFETY: `enclos` is the live enclosing env of `act.rho()`.
            let enc_r = scope.root(cx, unsafe { Ref::from_sexp(robigo_heap::env::enclos(act.rho()), cx) });
            let val_sexp = match sc {
                Scalar::Real(d) => {
                    let s = cx.retry_alloc(|cx| cx.alloc_vector_raw(REALSXP, 1))?;
                    // SAFETY: freshly allocated length-1 `REALSXP`.
                    unsafe { *(s.std_data() as *mut f64) = d };
                    s
                }
                Scalar::Int(i) => {
                    let s = cx.retry_alloc(|cx| cx.alloc_vector_raw(INTSXP, 1))?;
                    // SAFETY: freshly allocated length-1 `INTSXP`.
                    unsafe { *(s.std_data() as *mut i32) = i };
                    s
                }
                Scalar::Lgl(l) => cx.logical_value(l.0).sexp(),
            };
            // SAFETY: `val_sexp` is freshly allocated and live.
            let val_r = scope.root(cx, unsafe { Ref::from_sexp(val_sexp, cx) });
            cx.set_var(sym_r, val_r, enc_r)
        });
    }
    // Use `define_scalar` (handles both slot-backed and cell-backed frames
    // without pulling `frame_store_scalar_raw` out of line in `vm::run`).
    // SAFETY: `vs.sym` is an immortal symbol.
    let s = unsafe { act.scratch(crate::ir::R_SCRATCH, vs.sym) };
    let res = cx.define_scalar(s, sc, act.root(crate::ir::R_ENV));
    act.kill(crate::ir::R_SCRATCH, u32::MAX);
    res
}

/// # Safety
/// `plan` is a live `Op::BcAssign` plan constant of this isolate.
unsafe fn simple_subassign_info(cx: &Cx, plan: Sexp) -> Option<(Sexp, Sexp, bool)> {
    let nil = cx.nil().sexp();
    // SAFETY: caller's contract.
    unsafe {
        let (sym, a2, sub2) = crate::bcassign::simple_subassign_head(cx, plan)?;
        let a3 = a2.cdr(); // value = vexpr
        if a3 == nil || a3.typ() != LISTSXP || a3.cdr() != nil {
            return None;
        }
        Some((sym, a2.car(), sub2))
    }
}

/// # Safety
/// `plan` is a live `Op::BcAssign` plan constant of this isolate.
unsafe fn simple_subassign2_info(cx: &Cx, plan: Sexp) -> Option<(Sexp, Sexp, Sexp)> {
    let nil = cx.nil().sexp();
    // SAFETY: caller's contract.
    unsafe {
        let (sym, a2, _) = crate::bcassign::simple_subassign_head(cx, plan)?;
        let a3 = a2.cdr(); // idx2
        if a3 == nil || a3.typ() != LISTSXP || a3.tag() != nil {
            return None;
        }
        let a4 = a3.cdr(); // value = vexpr
        if a4 == nil || a4.typ() != LISTSXP || a4.cdr() != nil {
            return None;
        }
        Some((sym, a2.car(), a3.car()))
    }
}
