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
    FOR_DESC_SIZE, ForDesc, JType, JitCtx, OFF_CTX_BC_EVALCOUNT, OFF_CTX_CX, OFF_CTX_DEOPT_PC, OFF_CTX_OP_LOST,
    OFF_CTX_POLL_PTR, OFF_CTX_STATUS, OFF_CTX_VISIBLE, OFF_FOR_CUR_VAL, OFF_FOR_DATA, OFF_FOR_IDX, OFF_FOR_LEN,
    OFF_FOR_START, OFF_FOR_STEP, OFF_FOR_STEPPED, OFF_VEC_DATA, OFF_VEC_LEN, OFF_VEC_WRITABLE, STATUS_DEOPT, STATUS_OK,
    VEC_DESC_SIZE, VIS_FALSE, VIS_KEEP, VIS_TRUE, VecDesc,
};
use super::{LOOP_THRESHOLD, ensure_engine};
use crate::code::View;
use crate::ir::{F_CLR_B, F_CLR_C, F_NAMES, F_VIS, Op, Reg};
use crate::vm::Act;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{AbiParam, Block, InstBuilder, MemFlagsData, Signature, Type, Value as CValue, types};
use cranelift_frontend::{FunctionBuilder, Variable};
use cranelift_module::{Linkage, Module};
use robigo_heap::types::*;
use robigo_heap::{Sexp, flags};
use robigo_rtbuiltins::kernel::arith::{DIVOP, IDIVOP, MINUSOP, MODOP, NA_INTEGER, NA_REAL, PLUSOP, POWOP, TIMESOP};
use robigo_rtbuiltins::kernel::relop::{EQOP, GEOP, GTOP, LEOP, LTOP, NA_LOGICAL, NEOP};
use robigo_rtcore::{Cx, Lgl, RawBinding, Scalar, Slot};
use std::collections::HashMap;

/// Cache key for a compiled loop: code stamp (never bare pointer, §9.3),
/// loop header PC, back-edge PC, and the entry type signature of its variables.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LoopKey {
    pub stamp: u64,
    pub head: usize,
    pub end: usize,
    pub var_types: Vec<JType>,
}

/// Native function signature for compiled loops:
/// `fn(ctx, scalars, scalars_dirty, vecs, fors, regs_out)`
type LoopFn = unsafe extern "C" fn(*mut JitCtx, *mut u64, *mut u8, *mut VecDesc, *mut ForDesc, *mut u64);

/// How a loop variable is bound in `act.rho()` / enclosing environments.
#[derive(Clone, Copy, Debug)]
struct VarSpec {
    /// Symbol (`SYMSXP`, immortal).
    sym: Sexp,
    /// Slot index + 1 in `v.shape` (`0` = read-only enclosing variable).
    slot: u16,
    /// Native type this compilation is specialized for.
    ty: JType,
    /// Index in `scalars` (for scalar `ty`) or `vecs` (for vector `ty`).
    buf_idx: usize,
    /// Written inside the loop (`SetVar` or `ForStep`).
    written: bool,
    /// Read before possibly being written (needs entry value loaded).
    needs_entry: bool,
}

/// Metadata for one `ForStep` inside the loop region.
#[derive(Clone, Copy, Debug)]
struct ForSpec {
    /// VM state base register (`ForStep.a`).
    state_reg: Reg,
    /// Loop variable index in `CompiledLoop::vars`.
    var_idx: usize,
    /// Element type (`JType::Int` or `JType::Real`).
    elem_ty: JType,
}

/// Snapshot of live VM registers at a deopt point `pc`.
#[derive(Clone, Debug)]
struct DeoptPoint {
    /// `(vm_reg, kind)` for every register live at `pc`.
    live_regs: Vec<(Reg, DeoptReg)>,
}

#[derive(Clone, Copy, Debug)]
enum DeoptReg {
    /// Unboxed scalar stored in `regs_out[vm_reg]` with type `ty`.
    Scalar(JType),
    /// Vector object coming from `CompiledLoop::vars[var_idx]`.
    VecVar(usize),
}

/// A compiled native loop and its entry/deopt metadata.
pub(crate) struct CompiledLoop {
    code_ptr: LoopFn,
    vars: Vec<VarSpec>,
    n_scalars: usize,
    n_vecs: usize,
    fors: Vec<ForSpec>,
    /// Symbols guarded by `Op::BaseGuard` inside the loop.
    base_guards: Vec<Sexp>,
    /// `DeoptPoint` indexed by `pc - head` (only populated for PCs that can deopt).
    deopt_map: HashMap<usize, DeoptPoint>,
    nregs: usize,
    /// `Cx::watched_changes()` when this loop was compiled.
    watched: u64,
    /// Count of deopts from this loop (to avoid thrashing if a loop always deopts).
    deopts: u32,
    entries: u32,
}

pub(crate) enum LoopEntry {
    Compiled(CompiledLoop),
    Rejected,
}

/// Hook called from `vm::run` at `Op::BackJmp` when `v.profile == Profile::Bc`
/// and `(bc_evalcount & native_loop_mask) == 0`.
///
/// Kept `#[inline(never)]` so it does not perturb `vm::run`'s register allocation.
/// Returns `Some(next_pc)` if native code ran (either exiting the loop normally
/// or deoptimizing at `next_pc`); returns `None` to continue in the VM.
#[cold]
#[inline(never)]
pub(crate) fn on_backjmp(cx: &mut Cx, act: &mut Act, target: usize, backjmp_pc: usize) -> usize {
    // SAFETY: `act.obj(R_CODE)` is the live rooted code object (reloaded after safepoint).
    let code = act.obj(crate::ir::R_CODE);
    // Fast 1-bit rejection check before touching `RtState`.
    // SAFETY: `code` is a live code object; element 0 is its pinned blob holding `Header`.
    let hdr = unsafe { (*(code.inline_data() as *const Sexp)).inline_data() as *const crate::ir::Header };
    // SAFETY: `hdr` points to `code`'s live `Header`.
    if unsafe { (*hdr).marks } & crate::ir::MARK_LOOP_REJECT != 0 {
        return target;
    }
    // SAFETY: `code` is a live rooted code object.
    let v = unsafe { View::of(code) };
    let st = crate::prims::state(cx);
    let cfg = st.native_jit_cfg.get();
    if !cfg.loops || target >= backjmp_pc || backjmp_pc >= v.nins {
        return target;
    }
    // SAFETY: `hdr` points to `code`'s live `Header`.
    let stamp = unsafe { (*hdr).stamp };
    let hot_key = stamp ^ ((target as u64) << 32) ^ (backjmp_pc as u64);

    if st.native_hot.is_rejected(hot_key) {
        return target;
    }
    // Since `vm::run` already gates on `(bc_evalcount & 15) == 0` in non-eager
    // mode, entering `on_backjmp` already means at least 16 back-edges ran!
    let _ = LOOP_THRESHOLD;

    // Out-of-line: compile (if needed) and execute natively.
    enter_loop(cx, act, &v, stamp, target, backjmp_pc, hot_key, cfg).unwrap_or(target)
}

/// Mark `MARK_LOOP_REJECT` on `act.obj(R_CODE)`'s header if `backjmp_pc` is the
/// only `Op::BackJmp` in the code object, so future iterations skip `on_backjmp`
/// in one bit test.
fn mark_single_loop_rejected(act: &Act, v: &View, backjmp_pc: usize) {
    // SAFETY: `v` is the live view of `act.obj(R_CODE)`.
    let single = !(0..v.nins).any(|k| k != backjmp_pc && unsafe { v.at(k).op } == Op::BackJmp);
    if single {
        // SAFETY: `act.obj(R_CODE)` is the live rooted code object; element 0 is its blob.
        unsafe {
            let code = act.obj(crate::ir::R_CODE);
            let hdr = (*(code.inline_data() as *const Sexp)).inline_data() as *mut crate::ir::Header;
            (*hdr).marks |= crate::ir::MARK_LOOP_REJECT;
        }
    }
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
) -> Option<usize> {
    // Only compile when running in a slot frame matching the code's shape.
    let rho = act.rho();
    // SAFETY: `rho` is the rooted activation environment.
    if unsafe { !rho.has_flag(flags::SLOTS) } || v.shape == cx.nil().sexp() {
        return None;
    }
    // SAFETY: `rho` is a slot frame; verify its shape matches `v.shape`.
    if unsafe { *(rho.as_ptr().add(robigo_heap::layout::slots::OFF_SHAPE) as *const Sexp) } != v.shape {
        return None;
    }
    // Never enter native loop when a safepoint or interrupt is already pending.
    if cx.safepoint_pending() || cx.has_pending_interrupt() {
        return None;
    }

    // Analyze the loop's variables and probe their current runtime types.
    let plan = match analyze_loop(cx, act, v, head, end, cfg.trace) {
        Some(p) => p,
        None => {
            crate::prims::state(cx).native_hot.reject(hot_key);
            mark_single_loop_rejected(act, v, end);
            if cfg.trace {
                eprintln!("robigo-jit: reject loop stamp={stamp} {head}..={end}");
            }
            if let Some(eng) = cx.ext::<super::Engine>() {
                eng.inner.borrow_mut().stats.loops_rejected += 1;
            }
            return None;
        }
    };

    let key = LoopKey { stamp, head, end, var_types: plan.vars.iter().map(|vs| vs.ty).collect() };

    // Lazily initialize the Cranelift Engine in `Cx::ext` ONLY now!
    ensure_engine(cx);
    let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
    let need_compile = {
        let inner = eng.inner.borrow();
        match inner.loops.get(&key) {
            Some(LoopEntry::Rejected) => {
                crate::prims::state(cx).native_hot.reject(hot_key);
                mark_single_loop_rejected(act, v, end);
                return None;
            }
            Some(LoopEntry::Compiled(cl)) => {
                // Stop entering if this loop constantly deopts (e.g. growing vector OOB).
                if cl.deopts > 16 && cl.deopts > cl.entries / 2 {
                    crate::prims::state(cx).native_hot.reject(hot_key);
                    mark_single_loop_rejected(act, v, end);
                    return None;
                }
                cl.watched != cx.watched_changes()
            }
            None => true,
        }
    };

    if need_compile {
        let mut inner = eng.inner.borrow_mut();
        match compile_loop(&mut inner, cx, v, &plan, cfg) {
            Some(compiled) => {
                inner.stats.loops_compiled += 1;
                if cfg.trace {
                    eprintln!("robigo-jit: compiled loop stamp={stamp} {head}..={end} vars={:?}", key.var_types);
                }
                inner.loops.insert(key.clone(), LoopEntry::Compiled(compiled));
            }
            None => {
                inner.stats.loops_rejected += 1;
                inner.loops.insert(key, LoopEntry::Rejected);
                if cfg.trace {
                    eprintln!("robigo-jit: codegen rejected loop stamp={stamp} {head}..={end}");
                }
                return None;
            }
        }
    }

    // Execute the compiled native loop!
    run_compiled_loop(cx, act, v, &key, cfg)
}

/// Intermediate analysis result for a candidate loop region.
struct LoopPlan {
    head: usize,
    end: usize,
    vars: Vec<VarSpec>,
    /// Map `(sym, slot)` -> index in `vars`.
    // address-key: keys are immortal SYMSXP symbols scoped to non-allocating `analyze_loop`
    var_map: HashMap<(Sexp, u16), usize>,
    n_scalars: usize,
    n_vecs: usize,
    fors: Vec<ForSpec>,
    /// Map `state_reg` -> index in `fors`.
    for_map: HashMap<Reg, usize>,
    base_guards: Vec<Sexp>,
    /// For each `Op::BcAssign` PC, `(target_var_idx, idx_var_idx_or_const, is_sub2)`.
    subassigns: HashMap<usize, SubassignInfo>,
    /// Inferred register types before each instruction `pc - head`.
    reg_types_before: Vec<Vec<Option<RegValKind>>>,
    /// Which PCs in `head..=end` are reachable from `head` (skipping dead
    /// `BaseGuard` / `StartSubset` fallback blocks!).
    reachable: Vec<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegValKind {
    Scalar(JType),
    VecVar(usize),
}

#[derive(Clone, Copy, Debug)]
enum IdxSource {
    Var(usize),
    ConstInt(i32),
}

#[derive(Clone, Copy, Debug)]
struct SubassignInfo {
    target_var: usize,
    idx: IdxSource,
}

/// Read a variable's current runtime value and infer its `JType`.
/// Returns `None` if the binding is active, locked, delayed/unforced, missing,
/// or holds a non-supported type.
unsafe fn probe_var_type(cx: &Cx, rho: Sexp, shape: Sexp, sym: Sexp, slot: u16, written: bool) -> Option<JType> {
    // SAFETY: `rho` is a live slot frame, `sym` is immortal, `shape` is live.
    unsafe {
        let b = if slot != 0 {
            match cx.frame_slot_raw(rho, shape, slot as usize - 1) {
                Some(b) => b,
                None => {
                    // Check if the slot is unbound (first write inside loop) or cell-backed.
                    // If unbound and written, we can look up in enclosure if also read,
                    // or infer from first store. For now, probe var_lookup_raw if read.
                    cx.var_lookup_raw(sym, rho)
                }
            }
        } else {
            cx.var_lookup_skip_raw(sym, rho, shape)
        };
        let _ = written;
        match b {
            RawBinding::Scalar(Scalar::Real(_)) => Some(JType::Real),
            RawBinding::Scalar(Scalar::Int(_)) => Some(JType::Int),
            RawBinding::Scalar(Scalar::Lgl(_)) => Some(JType::Lgl),
            RawBinding::Value(x) => probe_sexp_type(cx, x),
            _ => None,
        }
    }
}

/// Infer `JType` of a live `Sexp` (plain scalar or plain `REALSXP`/`INTSXP` vector).
unsafe fn probe_sexp_type(cx: &Cx, x: Sexp) -> Option<JType> {
    let nil = cx.nil().sexp();
    // SAFETY: `x` is a live object of this isolate.
    unsafe {
        if x == nil || x.is_altrep() || x.has_flag(flags::EXTDATA) {
            return None;
        }
        let attr = x.attrib_raw();
        let plain_attr = attr == nil;
        match x.typ() {
            REALSXP => {
                if x.std_len() == 1 && plain_attr {
                    Some(JType::Real)
                } else if plain_attr && !x.is_object() {
                    Some(JType::VecReal)
                } else {
                    None
                }
            }
            INTSXP => {
                if x.std_len() == 1 && plain_attr {
                    Some(JType::Int)
                } else if plain_attr && !x.is_object() {
                    Some(JType::VecInt)
                } else {
                    None
                }
            }
            LGLSXP if x.std_len() == 1 && plain_attr => Some(JType::Lgl),
            _ => None,
        }
    }
}

/// Analyze loop region `head..=end` for Tier 1 eligibility, variable types,
/// `for` loops, subassignments, and per-instruction register types.
fn analyze_loop(cx: &Cx, act: &Act, v: &View, head: usize, end: usize, trace: bool) -> Option<LoopPlan> {
    if v.nregs > 64 || end - head > 256 {
        return None;
    }
    let rho = act.rho();
    let mut vars: Vec<VarSpec> = Vec::new();
    // address-key: keys are immortal SYMSXP symbols scoped to non-allocating `analyze_loop`
    let mut var_map: HashMap<(Sexp, u16), usize> = HashMap::new();
    let mut fors: Vec<ForSpec> = Vec::new();
    let mut for_map: HashMap<Reg, usize> = HashMap::new();
    let mut base_guards: Vec<Sexp> = Vec::new();
    let mut subassigns: HashMap<usize, SubassignInfo> = HashMap::new();

    // Helper to find or register a variable.
    let mut get_or_add_var = |sym: Sexp, slot: u16, written: bool, needs_entry: bool| -> Option<usize> {
        // SAFETY: `sym` is an immortal symbol constant.
        if unsafe { sym.gp() } & robigo_rtcore::DDVAL != 0 {
            return None;
        }
        if let Some(&idx) = var_map.get(&(sym, slot)) {
            if written {
                vars[idx].written = true;
            }
            if needs_entry {
                vars[idx].needs_entry = true;
            }
            return Some(idx);
        }
        // Only local frame slots (`slot != 0`) may be written by SetVar/ForStep.
        if written && slot == 0 {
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
        });
        var_map.insert((sym, slot), idx);
        Some(idx)
    };

    // Pass 0: compute PCs in `head..=end` reachable from `head` when `BaseGuard`
    // and `StartSubset` take their fast (non-dispatch) fallthrough paths. This
    // skips dead `Op::EvalConst` fallback blocks inside `head..=end`!
    let len = end - head + 1;
    let mut reachable = vec![false; len];
    {
        let mut stack = vec![head];
        reachable[0] = true;
        while let Some(pc) = stack.pop() {
            // SAFETY: `pc <= end < v.nins`.
            let ins = unsafe { v.at(pc) };
            let mut add = |tgt: usize| {
                if tgt >= head && tgt <= end {
                    let r = tgt - head;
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
                _ => add(pc + 1),
            }
        }
    }

    // Pass 1: validate every reachable instruction in `head..=end` and collect vars, fors, guards.
    for pc in head..=end {
        if !reachable[pc - head] {
            continue;
        }
        // SAFETY: `pc <= end < v.nins`.
        let ins = unsafe { v.at(pc) };
        match ins.op {
            Op::LdScalar => {}
            Op::LdConst => {
                // SAFETY: constant pool entry.
                let k = unsafe { v.k(ins.e) };
                // Allow plain scalars or R_NilValue (dead loop result).
                // SAFETY: `k` is a live constant in `v`.
                let ok = k == cx.nil().sexp() || unsafe { crate::code::plain_scalar(k) };
                if !ok {
                    return None;
                }
            }
            Op::GetVar | Op::GetVarMissOk => {
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                let slot = if ins.op == Op::GetVar { ins.f } else { find_slot_in_shape(v.shape, sym).unwrap_or(0) };
                get_or_add_var(sym, slot, false, true)?;
            }
            Op::SetVar => {
                if ins.f == 0 {
                    return None;
                }
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                get_or_add_var(sym, ins.f, true, false)?;
            }
            Op::ForStep => {
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                // Find the loop variable's slot in `v.shape`.
                let slot = find_slot_in_shape(v.shape, sym)?;
                let var_idx = get_or_add_var(sym, slot, true, false)?;
                // Check the sequence type from `act[ins.a]` (standard or compact intseq/realseq).
                let elem_ty = probe_for_elem_type(act, ins.a)?;
                for_map.entry(ins.a).or_insert_with(|| {
                    let fidx = fors.len();
                    fors.push(ForSpec { state_reg: ins.a, var_idx, elem_ty });
                    fidx
                });
            }
            Op::Arith => {
                let op = ins.g as u8;
                if !matches!(op, PLUSOP | MINUSOP | TIMESOP | DIVOP | POWOP | MODOP | IDIVOP) {
                    return None;
                }
            }
            Op::Arith1 => {
                let op = ins.g as u8;
                if !matches!(op, PLUSOP | MINUSOP) {
                    return None;
                }
            }
            Op::Relop => {
                let op = ins.g as u8;
                if !matches!(op, EQOP | NEOP | LTOP | LEOP | GEOP | GTOP) {
                    return None;
                }
            }
            Op::Not | Op::Logic | Op::AndOr1 | Op::AndOr2 => {}
            Op::BrFalse | Op::Jmp | Op::BackJmp => {}
            Op::Move | Op::Clear | Op::ClearRange | Op::SetVis | Op::Nop => {}
            Op::Loop | Op::LoopEnd => {}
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
                    return None;
                }
            }
            Op::DfltSubset => {
                if ins.c != 2 || ins.fl & F_NAMES != 0 || (ins.g != 1 && ins.g != 2) {
                    return None;
                }
            }
            Op::BcAssign => {
                if ins.g != 0 {
                    // No `<<-` subassign in Tier 1 loops.
                    return None;
                }
                // SAFETY: plan constant of the code object.
                let plan = unsafe { v.k(ins.e) };
                // SAFETY: `plan` is a live subassign plan from `v`.
                let (sym, idx_expr, _sub2) = unsafe { crate::bcassign::simple_subassign_info(cx, plan) }?;
                let target_slot = find_slot_in_shape(v.shape, sym)?;
                let target_var = get_or_add_var(sym, target_slot, false, true)?;
                // SAFETY: `idx_expr` is a live expression in the plan.
                let idx = unsafe {
                    match idx_expr.typ() {
                        SYMSXP => {
                            let islot = find_slot_in_shape(v.shape, idx_expr).unwrap_or(0);
                            let ivar = get_or_add_var(idx_expr, islot, false, true)?;
                            IdxSource::Var(ivar)
                        }
                        INTSXP if !idx_expr.is_altrep() && idx_expr.std_len() == 1 => {
                            IdxSource::ConstInt(*(idx_expr.std_data() as *const i32))
                        }
                        REALSXP if !idx_expr.is_altrep() && idx_expr.std_len() == 1 => {
                            let d = *(idx_expr.std_data() as *const f64);
                            if d.is_nan() || d < 1.0 || d > i32::MAX as f64 {
                                return None;
                            }
                            IdxSource::ConstInt(d as i32)
                        }
                        _ => return None,
                    }
                };
                subassigns.insert(pc, SubassignInfo { target_var, idx });
            }
            Op::CallBuiltin => {
                // Support `length(x)` with 1 unnamed argument.
                if ins.c != 1 || ins.fl & F_NAMES != 0 {
                    return None;
                }
                // SAFETY: primitive constant of the code object.
                let fun = unsafe { v.k(ins.f) };
                // SAFETY: `fun` is a live primitive in `v`.
                let name = unsafe { crate::prims::def(cx, fun) }.name;
                if name != "length" {
                    return None;
                }
            }
            _ => {
                if trace {
                    eprintln!("robigo-jit: loop {head}..={end} reject op={:?} at pc={pc}", ins.op);
                }
                return None;
            }
        }
    }

    // Check that no `BaseGuard` fails right now.
    for &sym in &base_guards {
        if !base_guard_ok(cx, sym, rho) {
            return None;
        }
    }

    // Pass 2: determine every variable's runtime `JType` and assign buffer indices.
    let mut n_scalars = 0usize;
    let mut n_vecs = 0usize;
    for (vi, vs) in vars.iter_mut().enumerate() {
        // If this variable is a `for` loop induction variable, its type is the sequence's element type.
        let for_ty = fors.iter().find(|f| f.var_idx == vi).map(|f| f.elem_ty);
        let ty = if let Some(ft) = for_ty {
            ft
        } else {
            // SAFETY: `rho` and `v.shape` are live; `vs.sym` is immortal.
            match unsafe { probe_var_type(cx, rho, v.shape, vs.sym, vs.slot, vs.written) } {
                Some(t) => t,
                None => {
                    if trace {
                        eprintln!("robigo-jit: loop {head}..={end} reject var slot={}", vs.slot);
                    }
                    return None;
                }
            }
        };
        vs.ty = ty;
        if ty.is_scalar() {
            vs.buf_idx = n_scalars;
            n_scalars += 1;
        } else {
            vs.buf_idx = n_vecs;
            n_vecs += 1;
        }
    }

    // Verify all subassign targets are vectors and index vars are scalars.
    for sa in subassigns.values() {
        if !vars[sa.target_var].ty.is_vector() {
            return None;
        }
        if let IdxSource::Var(iv) = sa.idx
            && !matches!(vars[iv].ty, JType::Int | JType::Real)
        {
            return None;
        }
    }

    // Pass 3: abstractly infer register types across `head..=end` (fixed-point).
    let mut reg_in: Vec<Option<Vec<Option<RegValKind>>>> = vec![None; len];
    reg_in[0] = Some(vec![None; v.nregs]);
    let mut work = vec![0usize];
    let mut in_work = vec![false; len];
    in_work[0] = true;

    while let Some(rel) = work.pop() {
        in_work[rel] = false;
        let pc = head + rel;
        let mut state = reg_in[rel].clone().unwrap();
        // SAFETY: `pc <= end < v.nins`.
        let ins = unsafe { v.at(pc) };

        let push_succ = |tgt: usize,
                         st: &Vec<Option<RegValKind>>,
                         work: &mut Vec<usize>,
                         in_work: &mut Vec<bool>,
                         reg_in: &mut Vec<Option<Vec<Option<RegValKind>>>>|
         -> Option<()> {
            if tgt < head || tgt > end {
                return Some(());
            }
            let r = tgt - head;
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
                            // If a register is live on one path and dead on another, drop it;
                            // if two paths disagree on type, reject the loop.
                            if existing[k].is_some() && st[k].is_some() {
                                return None;
                            }
                            if existing[k].is_some() && st[k].is_none() {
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
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::LdConst => {
                // SAFETY: constant.
                let k = unsafe { v.k(ins.e) };
                if k == cx.nil().sexp() {
                    state[ins.a as usize] = None;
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
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::GetVar | Op::GetVarMissOk => {
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                let slot = if ins.op == Op::GetVar { ins.f } else { find_slot_in_shape(v.shape, sym).unwrap_or(0) };
                let vi = *var_map.get(&(sym, slot))?;
                let ty = vars[vi].ty;
                state[ins.a as usize] =
                    Some(if ty.is_scalar() { RegValKind::Scalar(ty) } else { RegValKind::VecVar(vi) });
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::SetVar => {
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                let vi = *var_map.get(&(sym, ins.f))?;
                let vty = vars[vi].ty;
                let rty = match state[ins.a as usize] {
                    Some(RegValKind::Scalar(t)) => t,
                    _ => return None,
                };
                if rty != vty {
                    return None;
                }
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::Arith => {
                let tb = match state[ins.b as usize] {
                    Some(RegValKind::Scalar(t)) => t,
                    _ => return None,
                };
                let tc = match state[ins.c as usize] {
                    Some(RegValKind::Scalar(t)) => t,
                    _ => return None,
                };
                let res = arith_result_type(ins.g as u8, tb, tc);
                state[ins.a as usize] = Some(RegValKind::Scalar(res));
                clear_bc(&mut state);
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::Arith1 => {
                let tb = match state[ins.b as usize] {
                    Some(RegValKind::Scalar(t)) => t,
                    _ => return None,
                };
                let res = if tb == JType::Real { JType::Real } else { JType::Int };
                state[ins.a as usize] = Some(RegValKind::Scalar(res));
                clear_bc(&mut state);
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::Relop | Op::Logic => {
                if !matches!(state[ins.b as usize], Some(RegValKind::Scalar(_)))
                    || !matches!(state[ins.c as usize], Some(RegValKind::Scalar(_)))
                {
                    return None;
                }
                state[ins.a as usize] = Some(RegValKind::Scalar(JType::Lgl));
                clear_bc(&mut state);
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::Not => {
                if !matches!(state[ins.b as usize], Some(RegValKind::Scalar(_))) {
                    return None;
                }
                state[ins.a as usize] = Some(RegValKind::Scalar(JType::Lgl));
                clear_bc(&mut state);
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::AndOr1 => {
                if !matches!(state[ins.b as usize], Some(RegValKind::Scalar(_))) {
                    return None;
                }
                state[ins.a as usize] = Some(RegValKind::Scalar(JType::Lgl));
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                push_succ(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::AndOr2 => {
                if !matches!(state[ins.b as usize], Some(RegValKind::Scalar(_))) {
                    return None;
                }
                state[ins.a as usize] = Some(RegValKind::Scalar(JType::Lgl));
                if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                    state[ins.b as usize] = None;
                }
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::BrFalse => {
                if !matches!(state[ins.b as usize], Some(RegValKind::Scalar(_))) {
                    return None;
                }
                if ins.fl & F_CLR_B != 0 {
                    state[ins.b as usize] = None;
                }
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                push_succ(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::Jmp | Op::BackJmp => {
                push_succ(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::ForStep => {
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                push_succ(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::StartSubset => {
                if !matches!(state[ins.b as usize], Some(RegValKind::VecVar(_))) {
                    return None;
                }
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::DfltSubset => {
                let vi = match state[ins.b as usize] {
                    Some(RegValKind::VecVar(vi)) => vi,
                    _ => return None,
                };
                if !matches!(state[(ins.b + 1) as usize], Some(RegValKind::Scalar(JType::Int | JType::Real))) {
                    return None;
                }
                let elem = match vars[vi].ty {
                    JType::VecReal => JType::Real,
                    JType::VecInt => JType::Int,
                    _ => return None,
                };
                state[ins.b as usize] = None;
                state[(ins.b + 1) as usize] = None;
                state[ins.a as usize] = Some(RegValKind::Scalar(elem));
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::BcAssign => {
                let sa = subassigns.get(&pc)?;
                let vty = vars[sa.target_var].ty;
                let rhs_ty = match state[ins.b as usize] {
                    Some(RegValKind::Scalar(t)) => t,
                    _ => return None,
                };
                // Only accept matching scalar type (Real -> VecReal, Int -> VecInt;
                // Int -> VecReal is also promoted cleanly!).
                let ok =
                    matches!((vty, rhs_ty), (JType::VecReal, JType::Real | JType::Int) | (JType::VecInt, JType::Int));
                if !ok {
                    return None;
                }
                state[ins.b as usize] = None;
                state[ins.a as usize] = Some(RegValKind::Scalar(rhs_ty));
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::CallBuiltin => {
                // `length(x)` where `x` is a vector var -> `Int` (deopts if > i32::MAX).
                if !matches!(state[ins.b as usize], Some(RegValKind::VecVar(_))) {
                    return None;
                }
                state[ins.b as usize] = None;
                state[ins.a as usize] = Some(RegValKind::Scalar(JType::Int));
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::Move => {
                state[ins.a as usize] = state[ins.b as usize];
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::Clear => {
                state[ins.a as usize] = None;
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::ClearRange => {
                for r in ins.a..ins.b {
                    state[r as usize] = None;
                }
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            Op::BaseGuard | Op::SetVis | Op::Nop | Op::Loop | Op::LoopEnd => {
                push_succ(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
            }
            _ => return None,
        }
    }

    let reg_types_before: Vec<Vec<Option<RegValKind>>> =
        reg_in.into_iter().map(|opt| opt.unwrap_or_else(|| vec![None; v.nregs])).collect();

    Some(LoopPlan {
        head,
        end,
        vars,
        var_map,
        n_scalars,
        n_vecs,
        fors,
        for_map,
        base_guards,
        subassigns,
        reg_types_before,
        reachable,
    })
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

pub(crate) fn base_guard_ok(cx: &Cx, sym: Sexp, rho: Sexp) -> bool {
    // SAFETY: `sym` is immortal, `rho` is rooted, `base_env` is immortal.
    unsafe {
        let base = cx.base_env().sexp();
        if let (Some(f), RawBinding::Value(b)) = (cx.fun_lookup_raw(sym, rho), cx.var_lookup_raw(sym, base)) {
            let b = if b.typ() == PROMSXP && b.promise_tag() == 0 { b.car() } else { b };
            b != cx.unbound().sexp() && f == b
        } else {
            false
        }
    }
}

fn cl_type(ty: JType) -> Type {
    match ty {
        JType::Real => types::F64,
        JType::Int | JType::Lgl => types::I32,
        JType::VecReal | JType::VecInt => types::I64,
    }
}

/// Compile `plan` into native Cranelift machine code.
fn compile_loop(
    inner: &mut super::EngineInner,
    cx: &Cx,
    v: &View,
    plan: &LoopPlan,
    cfg: super::Config,
) -> Option<CompiledLoop> {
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

    let poll_ref =
        inner.module.as_mut().unwrap().declare_func_in_func(inner.helpers.poll_check, &mut inner.cl_ctx.func);
    let pow_ref = inner.module.as_mut().unwrap().declare_func_in_func(inner.helpers.r_pow, &mut inner.cl_ctx.func);
    let fmod_ref = inner.module.as_mut().unwrap().declare_func_in_func(inner.helpers.myfmod, &mut inner.cl_ctx.func);
    let floor_ref = inner.module.as_mut().unwrap().declare_func_in_func(inner.helpers.myfloor, &mut inner.cl_ctx.func);

    let len = plan.end - plan.head + 1;
    let mut deopt_map: HashMap<usize, DeoptPoint> = HashMap::new();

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
        let mut var_dirty_cl: Vec<Option<Variable>> = vec![None; plan.vars.len()];
        for (vi, vs) in plan.vars.iter().enumerate() {
            if vs.ty.is_scalar() {
                let cv = fb.declare_var(cl_type(vs.ty));
                var_cl[vi] = Some(cv);
                if vs.needs_entry {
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

        // Declare Cranelift variables for VM registers (typed by `F64` or `I32`).
        let mut reg_f64: Vec<Variable> = Vec::with_capacity(v.nregs);
        let mut reg_i32: Vec<Variable> = Vec::with_capacity(v.nregs);
        let zero_f64 = fb.ins().f64const(0.0);
        let zero_i32 = fb.ins().iconst(types::I32, 0);
        for _ in 0..v.nregs {
            let vf = fb.declare_var(types::F64);
            fb.def_var(vf, zero_f64);
            reg_f64.push(vf);
            let vi = fb.declare_var(types::I32);
            fb.def_var(vi, zero_i32);
            reg_i32.push(vi);
        }

        let vis_var = fb.declare_var(types::I8);
        let vis_init = fb.ins().iconst(types::I8, VIS_KEEP as i64);
        fb.def_var(vis_var, vis_init);

        // Create one Cranelift block per instruction in `head..=end`.
        let ins_blks: Vec<Block> = (0..len).map(|_| fb.create_block()).collect();

        // Jump from entry to `ins_blks[0]` (`head`).
        fb.ins().jump(ins_blks[0], &[]);

        // Cache of exit blocks for targets outside `head..=end`.
        let mut exit_blks: HashMap<usize, Block> = HashMap::new();
        let get_exit_blk = |tgt: usize, exit_blks: &mut HashMap<usize, Block>, fb: &mut FunctionBuilder| -> Block {
            *exit_blks.entry(tgt).or_insert_with(|| fb.create_block())
        };

        // Deferred deopt blocks: `(pc, block)`.
        let mut deopt_blks: Vec<(usize, Block)> = Vec::new();
        let mut make_deopt = |pc: usize, fb: &mut FunctionBuilder| -> Block {
            let b = fb.create_block();
            deopt_blks.push((pc, b));
            b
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

        // Emit instructions for each reachable PC in `head..=end`.
        for rel in 0..len {
            if !plan.reachable[rel] {
                continue;
            }
            let pc = plan.head + rel;
            fb.switch_to_block(ins_blks[rel]);
            // SAFETY: `pc <= end < v.nins`.
            let ins = unsafe { v.at(pc) };
            let rtypes = &plan.reg_types_before[rel];

            match ins.op {
                Op::LdScalar | Op::LdConst => {
                    // SAFETY: constant pool entry.
                    let k = unsafe { v.k(ins.e) };
                    if k != cx.nil().sexp() {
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
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::GetVar | Op::GetVarMissOk => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let slot = if ins.op == Op::GetVar { ins.f } else { find_slot_in_shape(v.shape, sym).unwrap_or(0) };
                    let vi = plan.var_map[&(sym, slot)];
                    if let Some(cv) = var_cl[vi] {
                        let val = fb.use_var(cv);
                        write_reg(&mut fb, ins.a, plan.vars[vi].ty, val);
                    }
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::SetVar => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let vi = plan.var_map[&(sym, ins.f)];
                    let ty = plan.vars[vi].ty;
                    let val = read_reg(&mut fb, ins.a, ty);
                    fb.def_var(var_cl[vi].unwrap(), val);
                    if let Some(dv) = var_dirty_cl[vi] {
                        let one = fb.ins().iconst(types::I8, 1);
                        fb.def_var(dv, one);
                    }
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::Arith => {
                    let tb = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
                    let tc = match rtypes[ins.c as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let vc = read_reg(&mut fb, ins.c, tc);
                    let res_ty = arith_result_type(ins.g as u8, tb, tc);
                    let deopt = make_deopt(pc, &mut fb);
                    let res =
                        emit_arith(&mut fb, ctx_ptr, ins.g as u8, vb, tb, vc, tc, deopt, pow_ref, fmod_ref, floor_ref);
                    write_reg(&mut fb, ins.a, res_ty, res);
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::Arith1 => {
                    let tb = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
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
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::Relop => {
                    let tb = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
                    let tc = match rtypes[ins.c as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let vc = read_reg(&mut fb, ins.c, tc);
                    let res = emit_relop(&mut fb, ins.g as u8, vb, tb, vc, tc);
                    write_reg(&mut fb, ins.a, JType::Lgl, res);
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::Not => {
                    let tb = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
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
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::Logic => {
                    let tb = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
                    let tc = match rtypes[ins.c as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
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
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::AndOr1 => {
                    let tb = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let lb = emit_to_lgl(&mut fb, vb, tb);
                    write_reg(&mut fb, ins.a, JType::Lgl, lb);
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    let dec_val = if ins.c == 1 { 0 } else { 1 };
                    let dec = fb.ins().icmp_imm_s(IntCC::Equal, lb, dec_val);
                    let tgt = ins.target();
                    let tgt_blk = if tgt >= plan.head && tgt <= plan.end {
                        ins_blks[tgt - plan.head]
                    } else {
                        get_exit_blk(tgt, &mut exit_blks, &mut fb)
                    };
                    fb.ins().brif(dec, tgt_blk, &[], ins_blks[rel + 1], &[]);
                }
                Op::AndOr2 => {
                    let tb = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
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
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::BrFalse => {
                    let tb = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let deopt = make_deopt(pc, &mut fb);
                    let tgt = ins.target();
                    let false_blk = if tgt >= plan.head && tgt <= plan.end {
                        ins_blks[tgt - plan.head]
                    } else {
                        get_exit_blk(tgt, &mut exit_blks, &mut fb)
                    };
                    let cont_blk = ins_blks[rel + 1];
                    match tb {
                        JType::Lgl | JType::Int => {
                            let is_na = fb.ins().icmp_imm_s(IntCC::Equal, vb, NA_LOGICAL as i64);
                            let check_blk = fb.create_block();
                            fb.ins().brif(is_na, deopt, &[], check_blk, &[]);
                            fb.switch_to_block(check_blk);
                            let is_false = fb.ins().icmp_imm_s(IntCC::Equal, vb, 0);
                            fb.ins().brif(is_false, false_blk, &[], cont_blk, &[]);
                        }
                        JType::Real => {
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
                    fb.ins().jump(blk, &[]);
                }
                Op::BackJmp => {
                    let deopt = make_deopt(pc, &mut fb);
                    // 1. Fast poll word check (`*ctx.poll_ptr != 0`).
                    let p_ptr = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_POLL_PTR);
                    let poll_val = fb.ins().load(types::I32, MemFlagsData::trusted(), p_ptr, 0);
                    let poll_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, poll_val, 0);
                    let after_poll = fb.create_block();
                    fb.ins().brif(poll_nz, deopt, &[], after_poll, &[]);
                    fb.switch_to_block(after_poll);

                    // 2. `bc_evalcount` tick (poll helper every 1024 back-edges).
                    // Only store the incremented count on the fast (<= 1023)
                    // path: if `slow_poll` deopts to `BackJmp`, `ctx.bc_evalcount`
                    // retains the pre-increment count (1023) so the VM's
                    // `bc_tick_backjmp` increments 1023 -> 1024 and fires the
                    // pending poll immediately.
                    let cnt = fb.ins().load(types::I32, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_BC_EVALCOUNT);
                    let cnt1 = fb.ins().iadd_imm_s(cnt, 1);
                    let over = fb.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, cnt1, 1023);
                    let fast_store = fb.create_block();
                    let slow_poll = fb.create_block();
                    let tgt = ins.target();
                    let tgt_blk = if tgt >= plan.head && tgt <= plan.end {
                        ins_blks[tgt - plan.head]
                    } else {
                        get_exit_blk(tgt, &mut exit_blks, &mut fb)
                    };
                    fb.ins().brif(over, slow_poll, &[], fast_store, &[]);
                    fb.switch_to_block(fast_store);
                    fb.ins().store(MemFlagsData::trusted(), cnt1, ctx_ptr, OFF_CTX_BC_EVALCOUNT);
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
                    fb.ins().store(MemFlagsData::trusted(), z, ctx_ptr, OFF_CTX_BC_EVALCOUNT);
                    fb.ins().jump(tgt_blk, &[]);
                }
                Op::ForStep => {
                    let fidx = plan.for_map[&ins.a];
                    let fspec = plan.fors[fidx];
                    let base_off = (fidx as i32) * FOR_DESC_SIZE;
                    let deopt = make_deopt(pc, &mut fb);
                    let tgt = ins.target();
                    let exit_blk = if tgt >= plan.head && tgt <= plan.end {
                        ins_blks[tgt - plan.head]
                    } else {
                        get_exit_blk(tgt, &mut exit_blks, &mut fb)
                    };

                    let idx = fb.ins().load(types::I64, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_IDX);
                    let flen = fb.ins().load(types::I64, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_LEN);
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
                    let cx_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
                    let call = fb.ins().call(poll_ref, &[cx_p]);
                    let need_vm = fb.inst_results(call)[0];
                    let need_b = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm, 0);
                    let tick_ok = fb.create_block();
                    fb.ins().brif(need_b, deopt, &[], tick_ok, &[]);
                    fb.switch_to_block(tick_ok);
                    let z = fb.ins().iconst(types::I32, 0);
                    fb.ins().store(MemFlagsData::trusted(), z, ctx_ptr, OFF_CTX_BC_EVALCOUNT);
                    fb.ins().jump(load_blk, &[]);

                    fb.switch_to_block(load_blk);
                    let idx1 = fb.ins().iadd_imm_s(idx, 1);
                    fb.ins().store(MemFlagsData::trusted(), idx1, fors_ptr, base_off + OFF_FOR_IDX);
                    let one64 = fb.ins().iconst(types::I64, 1);
                    fb.ins().store(MemFlagsData::trusted(), one64, fors_ptr, base_off + OFF_FOR_STEPPED);

                    let data_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_DATA);
                    let is_compact = fb.ins().icmp_imm_s(IntCC::Equal, data_p, 0);
                    let compact_blk = fb.create_block();
                    let std_blk = fb.create_block();
                    let join_blk = fb.create_block();
                    fb.append_block_param(join_blk, cl_type(fspec.elem_ty));
                    fb.ins().brif(is_compact, compact_blk, &[], std_blk, &[]);

                    fb.switch_to_block(compact_blk);
                    let start = fb.ins().load(types::I64, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_START);
                    let step = fb.ins().load(types::I64, MemFlagsData::trusted(), fors_ptr, base_off + OFF_FOR_STEP);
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
                    let elem = fb.block_params(join_blk)[0];
                    // Store into `ForDesc::cur_val` and the loop variable's SSA var.
                    match fspec.elem_ty {
                        JType::Int => {
                            let ext = fb.ins().uextend(types::I64, elem);
                            fb.ins().store(MemFlagsData::trusted(), ext, fors_ptr, base_off + OFF_FOR_CUR_VAL);
                        }
                        JType::Real => {
                            fb.ins().store(MemFlagsData::trusted(), elem, fors_ptr, base_off + OFF_FOR_CUR_VAL);
                        }
                        _ => unreachable!(),
                    }
                    fb.def_var(var_cl[fspec.var_idx].unwrap(), elem);
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::StartSubset => {
                    // Guarded at loop entry: plain non-object vector never dispatches.
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::DfltSubset => {
                    let vi = match rtypes[ins.b as usize] {
                        Some(RegValKind::VecVar(vi)) => vi,
                        _ => unreachable!(),
                    };
                    let idx_ty = match rtypes[(ins.b + 1) as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
                    let idx_val = read_reg(&mut fb, ins.b + 1, idx_ty);
                    let deopt = make_deopt(pc, &mut fb);
                    let voff = (plan.vars[vi].buf_idx as i32) * VEC_DESC_SIZE;
                    let vdata = fb.ins().load(ptr_ty, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_DATA);
                    let vlen = fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_LEN);
                    let idx0 = emit_bounds_check(&mut fb, idx_val, idx_ty, vlen, deopt);
                    match plan.vars[vi].ty {
                        JType::VecReal => {
                            let boff = fb.ins().ishl_imm_s(idx0, 3);
                            let addr = fb.ins().iadd(vdata, boff);
                            let val = fb.ins().load(types::F64, MemFlagsData::trusted(), addr, 0);
                            write_reg(&mut fb, ins.a, JType::Real, val);
                        }
                        JType::VecInt => {
                            let boff = fb.ins().ishl_imm_s(idx0, 2);
                            let addr = fb.ins().iadd(vdata, boff);
                            let val = fb.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
                            write_reg(&mut fb, ins.a, JType::Int, val);
                        }
                        _ => unreachable!(),
                    }
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::BcAssign => {
                    let sa = plan.subassigns[&pc];
                    let voff = (plan.vars[sa.target_var].buf_idx as i32) * VEC_DESC_SIZE;
                    let deopt = make_deopt(pc, &mut fb);
                    // Check `writable != 0` (unshared, untraced, and `!cx.no_inplace()`).
                    let writable =
                        fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_WRITABLE);
                    let not_w = fb.ins().icmp_imm_s(IntCC::Equal, writable, 0);
                    let w_ok = fb.create_block();
                    fb.ins().brif(not_w, deopt, &[], w_ok, &[]);
                    fb.switch_to_block(w_ok);

                    let vdata = fb.ins().load(ptr_ty, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_DATA);
                    let vlen = fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_LEN);
                    let (idx_val, idx_ty) = match sa.idx {
                        IdxSource::Var(iv) => (fb.use_var(var_cl[iv].unwrap()), plan.vars[iv].ty),
                        IdxSource::ConstInt(c) => (fb.ins().iconst(types::I32, c as i64), JType::Int),
                    };
                    let idx0 = emit_bounds_check(&mut fb, idx_val, idx_ty, vlen, deopt);
                    let rhs_ty = match rtypes[ins.b as usize] {
                        Some(RegValKind::Scalar(t)) => t,
                        _ => unreachable!(),
                    };
                    let rhs = read_reg(&mut fb, ins.b, rhs_ty);
                    match plan.vars[sa.target_var].ty {
                        JType::VecReal => {
                            let rhs_f = if rhs_ty == JType::Real { rhs } else { emit_int_to_real(&mut fb, rhs) };
                            let boff = fb.ins().ishl_imm_s(idx0, 3);
                            let addr = fb.ins().iadd(vdata, boff);
                            fb.ins().store(MemFlagsData::trusted(), rhs_f, addr, 0);
                        }
                        JType::VecInt => {
                            let boff = fb.ins().ishl_imm_s(idx0, 2);
                            let addr = fb.ins().iadd(vdata, boff);
                            fb.ins().store(MemFlagsData::trusted(), rhs, addr, 0);
                        }
                        _ => unreachable!(),
                    }
                    write_reg(&mut fb, ins.a, rhs_ty, rhs);
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::CallBuiltin => {
                    // `length(x)`
                    let vi = match rtypes[ins.b as usize] {
                        Some(RegValKind::VecVar(vi)) => vi,
                        _ => unreachable!(),
                    };
                    let voff = (plan.vars[vi].buf_idx as i32) * VEC_DESC_SIZE;
                    let vlen = fb.ins().load(types::I64, MemFlagsData::trusted(), vecs_ptr, voff + OFF_VEC_LEN);
                    let deopt = make_deopt(pc, &mut fb);
                    let too_big = fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, vlen, i32::MAX as i64);
                    let ok_blk = fb.create_block();
                    fb.ins().brif(too_big, deopt, &[], ok_blk, &[]);
                    fb.switch_to_block(ok_blk);
                    let len32 = fb.ins().ireduce(types::I32, vlen);
                    write_reg(&mut fb, ins.a, JType::Int, len32);
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::Move => {
                    if let Some(RegValKind::Scalar(t)) = rtypes[ins.b as usize] {
                        let val = read_reg(&mut fb, ins.b, t);
                        write_reg(&mut fb, ins.a, t, val);
                    }
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::SetVis => {
                    let v = fb.ins().iconst(types::I8, if ins.g != 0 { VIS_TRUE } else { VIS_FALSE } as i64);
                    fb.def_var(vis_var, v);
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                Op::Clear | Op::ClearRange | Op::BaseGuard | Op::Nop | Op::Loop | Op::LoopEnd => {
                    fb.ins().jump(ins_blks[rel + 1], &[]);
                }
                _ => unreachable!(),
            }
        }

        // Helper to emit local-variable spill epilogue (scalars + dirty flags + visible).
        let emit_spill_locals = |fb: &mut FunctionBuilder| {
            for (vi, vs) in plan.vars.iter().enumerate() {
                if vs.ty.is_scalar() && vs.written {
                    let off = (vs.buf_idx * 8) as i32;
                    let val = fb.use_var(var_cl[vi].unwrap());
                    match vs.ty {
                        JType::Real => {
                            fb.ins().store(MemFlagsData::trusted(), val, scalars_ptr, off);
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
        };

        // Emit normal exit blocks.
        for (&tgt, &blk) in &exit_blks {
            fb.switch_to_block(blk);
            emit_spill_locals(&mut fb);
            let st_ok = fb.ins().iconst(types::I8, STATUS_OK as i64);
            fb.ins().store(MemFlagsData::trusted(), st_ok, ctx_ptr, OFF_CTX_STATUS);
            let pc_c = fb.ins().iconst(types::I32, tgt as i64);
            fb.ins().store(MemFlagsData::trusted(), pc_c, ctx_ptr, OFF_CTX_DEOPT_PC);
            fb.ins().return_(&[]);
        }

        // Emit exact op-granularity deopt blocks.
        for (pc, blk) in deopt_blks {
            fb.switch_to_block(blk);
            emit_spill_locals(&mut fb);
            let rtypes = &plan.reg_types_before[pc - plan.head];
            let mut live_regs = Vec::new();
            for (r, rk) in rtypes.iter().enumerate() {
                if let Some(rk) = *rk {
                    match rk {
                        RegValKind::Scalar(t) => {
                            let val = read_reg(&mut fb, r as Reg, t);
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
                            live_regs.push((r as Reg, DeoptReg::Scalar(t)));
                        }
                        RegValKind::VecVar(vi) => {
                            live_regs.push((r as Reg, DeoptReg::VecVar(vi)));
                        }
                    }
                }
            }
            deopt_map.insert(pc, DeoptPoint { live_regs });
            let st_deopt = fb.ins().iconst(types::I8, STATUS_DEOPT as i64);
            fb.ins().store(MemFlagsData::trusted(), st_deopt, ctx_ptr, OFF_CTX_STATUS);
            let pc_c = fb.ins().iconst(types::I32, pc as i64);
            fb.ins().store(MemFlagsData::trusted(), pc_c, ctx_ptr, OFF_CTX_DEOPT_PC);
            fb.ins().return_(&[]);
        }

        fb.seal_all_blocks();
        fb.finalize(inner.module.as_ref().unwrap().target_config());
    }

    if cfg.dump {
        eprintln!("=== Cranelift IR for {name} ===\n{}", inner.cl_ctx.func.display());
    }

    if let Err(e) = inner.module.as_mut().unwrap().define_function(func_id, &mut inner.cl_ctx) {
        if cfg.verify {
            panic!("robigo-jit: Cranelift verify/define failed for {name}: {e:?}");
        }
        return None;
    }
    if inner.module_mut().finalize_definitions().is_err() {
        return None;
    }
    let raw_ptr = inner.module_mut().get_finalized_function(func_id);
    // SAFETY: `raw_ptr` is the finalized JIT function matching `LoopFn`'s ABI.
    let code_ptr: LoopFn = unsafe { std::mem::transmute(raw_ptr) };

    Some(CompiledLoop {
        code_ptr,
        vars: plan.vars.clone(),
        n_scalars: plan.n_scalars,
        n_vecs: plan.n_vecs,
        fors: plan.fors.clone(),
        base_guards: plan.base_guards.clone(),
        deopt_map,
        nregs: v.nregs,
        watched: cx.watched_changes(),
        deopts: 0,
        entries: 0,
    })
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

/// Convert `Int` (`i32`, `NA_INTEGER` -> `NA_REAL`) to `F64`.
pub(crate) fn emit_int_to_real(fb: &mut FunctionBuilder, v: CValue) -> CValue {
    let is_na = fb.ins().icmp_imm_s(IntCC::Equal, v, NA_INTEGER as i64);
    let conv = fb.ins().fcvt_from_sint(types::F64, v);
    let na_r = fb.ins().f64const(NA_REAL);
    fb.ins().select(is_na, na_r, conv)
}

/// Convert scalar (`Real`/`Int`/`Lgl`) to 3-valued R logical (`0`, `1`, `NA_LOGICAL`).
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

/// 3-valued R `&` (`is_and = true`) or `|` (`is_and = false`).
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

/// Emit scalar binary arithmetic with exact R NA & overflow checks.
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
    let real_path = ta == JType::Real || tb == JType::Real || op == DIVOP || op == POWOP;
    if real_path {
        let fa = if ta == JType::Real { a } else { emit_int_to_real(fb, a) };
        let fbv = if tb == JType::Real { b } else { emit_int_to_real(fb, b) };
        match op {
            PLUSOP => fb.ins().fadd(fa, fbv),
            MINUSOP => fb.ins().fsub(fa, fbv),
            TIMESOP => fb.ins().fmul(fa, fbv),
            DIVOP => fb.ins().fdiv(fa, fbv),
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
                // Fast path for non-negative `a >= 0` and positive `b > 0`; deopt otherwise for exact R floor-div.
                let neg_a = fb.ins().icmp_imm_s(IntCC::SignedLessThan, a, 0);
                let le0_b = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, b, 0);
                let slow = fb.ins().bor(neg_a, le0_b);
                let ok_blk = fb.create_block();
                fb.ins().brif(slow, deopt, &[], ok_blk, &[]);
                fb.switch_to_block(ok_blk);
                let r32 = if op == MODOP { fb.ins().srem(a, b) } else { fb.ins().sdiv(a, b) };
                fb.ins().jump(join_blk, &[r32.into()]);
            }
            _ => unreachable!(),
        }

        fb.switch_to_block(join_blk);
        fb.block_params(join_blk)[0]
    }
}

/// Emit scalar relational comparison returning 3-valued R logical (`0`, `1`, `NA_LOGICAL`).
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

/// Validate entry conditions, populate buffers, call the native loop, and
/// commit modified locals / deopt registers back to the VM.
fn run_compiled_loop(cx: &mut Cx, act: &mut Act, v: &View, key: &LoopKey, cfg: super::Config) -> Option<usize> {
    let eng = cx.ext::<super::Engine>()?;
    let (code_ptr, n_scalars, n_vecs, n_fors, nregs, vars, fors, base_guards) = {
        let inner = eng.inner.borrow();
        let Some(LoopEntry::Compiled(cl)) = inner.loops.get(key) else {
            return None;
        };
        (
            cl.code_ptr,
            cl.n_scalars,
            cl.n_vecs,
            cl.fors.len(),
            cl.nregs,
            cl.vars.clone(),
            cl.fors.clone(),
            cl.base_guards.clone(),
        )
    };

    let rho = act.rho();
    // 1. Validate every `BaseGuard`.
    for &sym in &base_guards {
        if !base_guard_ok(cx, sym, rho) {
            return None;
        }
    }

    // 2. Populate entry scalar and vector buffers, verifying runtime types match.
    let mut scalars = vec![0u64; n_scalars.max(1)];
    let mut dirty = vec![0u8; n_scalars.max(1)];
    let mut vecs = vec![VecDesc::default(); n_vecs.max(1)];
    let mut vec_sexps = vec![Sexp::NULL; vars.len()];
    let no_inplace = cx.no_inplace();

    for (vi, vs) in vars.iter().enumerate() {
        // S1: every deferred write (`SetVar` / `ForStep`) must target a writable
        // local slot (not locked, active, pending, aliased, or an unbound slot
        // in a locked frame). Otherwise fall back to the VM so R's exact error
        // is raised at the right iteration.
        if vs.written {
            if vs.slot == 0 {
                return None;
            }
            // SAFETY: `rho` and `v.shape` are live; `vs.slot - 1` is in-bounds for `v.shape`.
            if !unsafe { cx.frame_slot_writable_raw(rho, v.shape, vs.slot as usize - 1, true) } {
                return None;
            }
        }
        if !vs.needs_entry {
            continue;
        }
        // SAFETY: `rho` and `v.shape` are live, `vs.sym` is immortal.
        let (is_local, b) = unsafe {
            if vs.slot != 0 {
                match cx.frame_slot_raw(rho, v.shape, vs.slot as usize - 1) {
                    Some(b) => (true, b),
                    None => (false, cx.var_lookup_raw(vs.sym, rho)),
                }
            } else {
                (false, cx.var_lookup_skip_raw(vs.sym, rho, v.shape))
            }
        };
        match (vs.ty, b) {
            (JType::Real, RawBinding::Scalar(Scalar::Real(d))) => scalars[vs.buf_idx] = d.to_bits(),
            (JType::Int, RawBinding::Scalar(Scalar::Int(i))) => scalars[vs.buf_idx] = i as u32 as u64,
            (JType::Lgl, RawBinding::Scalar(Scalar::Lgl(l))) => scalars[vs.buf_idx] = l.0 as u32 as u64,
            (JType::Real, RawBinding::Value(x)) => {
                // SAFETY: `x` is a live binding value.
                if unsafe { probe_sexp_type(cx, x) } != Some(JType::Real) {
                    return None;
                }
                // SAFETY: `probe_sexp_type` verified `x` is a non-ALTREP length-1 `REALSXP`.
                scalars[vs.buf_idx] = unsafe { *(x.std_data() as *const f64) }.to_bits();
            }
            (JType::Int, RawBinding::Value(x)) => {
                // SAFETY: `x` is a live binding value.
                if unsafe { probe_sexp_type(cx, x) } != Some(JType::Int) {
                    return None;
                }
                // SAFETY: `probe_sexp_type` verified `x` is a non-ALTREP length-1 `INTSXP`.
                scalars[vs.buf_idx] = unsafe { *(x.std_data() as *const i32) } as u32 as u64;
            }
            (JType::Lgl, RawBinding::Value(x)) => {
                // SAFETY: `x` is a live binding value.
                if unsafe { probe_sexp_type(cx, x) } != Some(JType::Lgl) {
                    return None;
                }
                // SAFETY: `probe_sexp_type` verified `x` is a non-ALTREP length-1 `LGLSXP`.
                scalars[vs.buf_idx] = unsafe { *(x.std_data() as *const i32) } as u32 as u64;
            }
            (JType::VecReal | JType::VecInt, RawBinding::Value(x)) => {
                // SAFETY: `x` is a live binding value.
                if unsafe { probe_sexp_type(cx, x) } != Some(vs.ty) {
                    return None;
                }
                // S2: Writable ONLY if the binding actually lives in `rho`'s own
                // writable local slot (not inherited from an enclosing env and
                // not locked/active/pending), unshared (`refcnt <= 1`), not
                // traced (`!traced`), and `!cx.no_inplace()`.
                let writable = !no_inplace
                    && is_local
                    // SAFETY: `rho` and `v.shape` are live; `is_local` implies `vs.slot != 0`.
                    && unsafe { cx.frame_slot_writable_raw(rho, v.shape, vs.slot as usize - 1, false) }
                    // SAFETY: `x` is a live standard vector.
                    && unsafe { x.refcnt() <= 1 && (x.extra() & robigo_heap::extra::vector::TRACE == 0) };
                vecs[vs.buf_idx] = VecDesc {
                    // SAFETY: `probe_sexp_type` verified `x` is a non-ALTREP standard vector.
                    data: unsafe { x.std_data() },
                    // SAFETY: `probe_sexp_type` verified `x` is a non-ALTREP standard vector.
                    len: unsafe { x.std_len() as i64 },
                    writable: u64::from(writable),
                };
                vec_sexps[vi] = x;
            }
            _ => return None,
        }
    }

    // 3. Populate `ForDesc`s from `act`'s `for` loop state registers.
    let mut for_descs = vec![ForDesc::default(); n_fors.max(1)];
    for (fi, fspec) in fors.iter().enumerate() {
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
                for_descs[fi] =
                    ForDesc { idx: cur_i, len: cur_n, start: 0, step: 0, data: seq.std_data(), cur_val: 0, stepped: 0 };
            }
        }
    }

    let mut regs_out = vec![0u64; nregs.max(1)];
    let cx_ref: &Cx = cx;
    let mut jctx = JitCtx {
        cx: std::ptr::from_ref(&cx_ref).cast(),
        poll_ptr: cx.poll_word_ptr(),
        bc_evalcount: cx.bc_evalcount().get(),
        depth_budget: 0,
        deopt_pc: u32::MAX,
        status: STATUS_OK,
        visible: VIS_KEEP,
        no_inplace: u8::from(no_inplace),
        op_lost: 0,
    };

    // 4. Call the compiled native loop!
    // SAFETY: `code_ptr` is finalized Cranelift code matching `LoopFn`; all
    // buffers are valid for the duration of the call, and native code never
    // allocates or triggers GC.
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

    // 5. Commit `bc_evalcount` and `R_Visible`.
    cx.bc_evalcount().set(jctx.bc_evalcount);
    match jctx.visible {
        VIS_TRUE => cx.set_visible(true),
        VIS_FALSE => cx.set_visible(false),
        _ => {}
    }

    // 6. Restore live VM registers on deopt FIRST (before any `commit_scalar`
    // that might allocate/collect under `ROBIGO_GC_MOVE=1`), so `vec_sexps`
    // are rooted in `act`'s value-stack slots before anything can move them.
    let next_pc = jctx.deopt_pc as usize;
    if let Some(eng) = cx.ext::<super::Engine>() {
        let mut inner = eng.inner.borrow_mut();
        inner.stats.loop_entries += 1;
        if jctx.status == STATUS_DEOPT {
            inner.stats.loop_deopts += 1;
            if cfg.trace {
                eprintln!("robigo-jit: deopt loop stamp={} at pc={next_pc}", key.stamp);
            }
        }
        if let Some(LoopEntry::Compiled(cl)) = inner.loops.get_mut(key) {
            cl.entries += 1;
            if jctx.status == STATUS_DEOPT {
                cl.deopts += 1;
                if let Some(dp) = cl.deopt_map.get(&next_pc) {
                    for &(r, dr) in &dp.live_regs {
                        // SAFETY: unboxed scalar or live vector Sexp from this activation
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
                                DeoptReg::VecVar(vi) => {
                                    act.set(r, Slot::object(vec_sexps[vi]));
                                }
                                DeoptReg::Scalar(_) => unreachable!(),
                            }
                        }
                    }
                }
            }
        }
    }

    // 7. Commit `for` loop state and loop variable cells back to `act` and `rho`.
    for (fi, fspec) in fors.iter().enumerate() {
        let fd = for_descs[fi];
        if fd.stepped == 0 {
            continue;
        }
        let a = fspec.state_reg;
        let compact = act.obj(a + 5);
        // SAFETY: `act`'s `for` state registers hold rooted objects.
        unsafe {
            if compact.typ() != NILSXP && robigo_rtcore::altrep::own::expanded(compact).is_none() {
                const FOR_CHUNK: i64 = 1024;
                if fd.idx >= fd.len {
                    // Loop finished: leave index at chunk end and base at total so ForStep sees done.
                    let cur_n = act.get(a + 2).as_real().unwrap();
                    act.set(a + 1, Slot::real(cur_n));
                    act.set(a + 6, Slot::real(fd.len as f64));
                } else {
                    let chunk_base = (fd.idx / FOR_CHUNK) * FOR_CHUNK;
                    let chunk_len = (fd.len - chunk_base).min(FOR_CHUNK);
                    let chunk_idx = fd.idx - chunk_base;
                    // Refill chunk buffer in `act[a]` so VM `for_step` reads exact elements.
                    let buf = act.obj(a);
                    let d = std::slice::from_raw_parts_mut(buf.inline_data() as *mut i32, chunk_len as usize);
                    let mut cur = (fd.start + fd.step * chunk_base) as i32;
                    let step = fd.step as i32;
                    for slot in d {
                        *slot = cur;
                        cur = cur.wrapping_add(step);
                    }
                    act.set(a + 1, Slot::real(chunk_idx as f64));
                    act.set(a + 2, Slot::real(chunk_len as f64));
                    act.set(a + 6, Slot::real(chunk_base as f64));
                }
            } else {
                act.set(a + 1, Slot::real(fd.idx as f64));
            }
        }
        // Commit the loop variable's latest value (reloading `rho`/`shape` from
        // rooted registers in case a previous commit triggered GC).
        let vs = vars[fspec.var_idx];
        commit_scalar(cx, act, vs, fd.cur_val);
    }

    // 8. Commit all dirty local scalar variables back to `rho`.
    for vs in &vars {
        if vs.ty.is_scalar() && vs.written && dirty[vs.buf_idx] != 0 {
            commit_scalar(cx, act, *vs, scalars[vs.buf_idx]);
        }
    }

    Some(next_pc)
}

/// Commit an unboxed scalar value back to a local variable in `act.rho()`.
fn commit_scalar(cx: &mut Cx, act: &Act, vs: VarSpec, raw: u64) {
    let sc = match vs.ty {
        JType::Real => Scalar::Real(f64::from_bits(raw)),
        JType::Int => Scalar::Int(raw as u32 as i32),
        JType::Lgl => Scalar::Lgl(Lgl(raw as u32 as i32)),
        _ => return,
    };
    // Use `define_scalar` (handles both slot-backed and cell-backed frames
    // without pulling `frame_store_scalar_raw` out of line in `vm::run`).
    // SAFETY: `vs.sym` is an immortal symbol.
    let s = unsafe { act.scratch(crate::ir::R_SCRATCH, vs.sym) };
    let _ = cx.define_scalar(s, sc, act.root(crate::ir::R_ENV));
    act.kill(crate::ir::R_SCRATCH, u32::MAX);
}
