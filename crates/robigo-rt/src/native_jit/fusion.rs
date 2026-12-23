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
//!   [`super::loops::base_guard_ok`] before execution.
//! - Every potentially warning op (`sqrt`, `log`, `log1p`, `^`, etc.) checks
//!   whether a non-NaN input produced a NaN output (or `op_lost != 0`). If so,
//!   the native loop immediately returns `1` and the unfused bytecode runs
//!   from `start_pc` in exact left-to-right operand order — preserving exact
//!   warning text, call attribution, and `withCallingHandlers` / `options(warn=2)`
//!   ordering without replaying any side effect (all leaves are pure reads).
//! - Binary `+`, `-`, `*`, `/` preserve exact x86-64 SSE NaN payload semantics
//!   (using hardware SSE on `x86_64` and [`super::loops::emit_x86_nan`] elsewhere).

#![allow(unsafe_code)]

use super::abi::{JitCtx, OFF_CTX_CX, OFF_CTX_OP_LOST, STATUS_OK, VIS_KEEP};
use super::ensure_engine;
use super::loops::{base_guard_ok, emit_math1, emit_x86_nan, math1_supported};
use crate::code::View;
use crate::ir::{F_CLR_B, F_CLR_C, F_NAMES, F_TICK, Op, Profile, Reg};
use crate::vm::Act;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData, Signature, Value as CValue, types};
use cranelift_frontend::FunctionBuilder;
use cranelift_module::{Linkage, Module};
use robigo_heap::types::{INTSXP, LGLSXP, NILSXP, PROMSXP, REALSXP};
use robigo_heap::{Sexp, flags};
use robigo_rtbuiltins::kernel::arith::{DIVOP, MINUSOP, NA_INTEGER, NA_REAL, PLUSOP, POWOP, TIMESOP};
use robigo_rtcore::{Cx, RResult, RawBinding, Scalar, Slot, Tag};
use std::collections::HashSet;

/// Minimum vector length to enter fused execution (keeps small-vector and
/// scalar workloads on the zero-overhead path).
const FUSION_MIN_LEN: usize = 64;
/// Maximum number of bytecode instructions scanned ahead from `start_pc`.
const MAX_SCAN_INS: usize = 96;
/// Maximum number of distinct vector/scalar inputs in one fused expression.
const MAX_FUSED_INPUTS: usize = 16;

/// Native kernel ABI:
/// `fn(ctx, out_ptr, input_ptrs, input_strides_bytes, n) -> u32`
/// Returns `0` on success, `1` on domain-error NaN / poll bail (run unfused).
type FusedFn = unsafe extern "C" fn(*mut JitCtx, *mut f64, *const *const f64, *const usize, usize) -> u32;

#[derive(Clone, Copy, Debug)]
enum FusionInput {
    /// Already-evaluated VM register `r` live before `start_pc`.
    EntryReg(Reg),
    /// Variable loaded by `Op::GetVar` inside `(start_pc + 1)..=end_pc`.
    Var { sym: Sexp, slot: u16 },
}

#[derive(Clone, Copy, Debug)]
enum FusedNode {
    /// Input slot `0..inputs.len()`.
    Input(u16),
    /// Constant `f64` literal.
    Const(f64),
    /// Binary arithmetic (`PLUSOP`, `MINUSOP`, `TIMESOP`, `DIVOP`, `POWOP`).
    Bin { op: u8, lhs: u16, rhs: u16 },
    /// Unary negation `-x`.
    Neg(u16),
    /// `abs(x)` preserving NaN payload.
    Abs(u16),
    /// `trunc(x)` preserving NaN payload.
    Trunc(u16),
    /// `Op::Math1(kind)` with 1 argument.
    Math1 { kind: u16, arg: u16 },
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
    inputs: Vec<FusionInput>,
    base_guards: Vec<Sexp>,
    cleared_regs: Vec<Reg>,
    tick_count: i32,
    pub(crate) watched: u64,
}

pub(crate) enum FusedEntry {
    Compiled(CompiledFusion),
    Rejected,
}

/// Inspect a `Slot` as either a plain attribute-free `REALSXP` vector of length
/// `>= 1` or a plain numeric/logical scalar convertible to `f64`.
///
/// # Safety
/// Any object inside `slot` is a live object of this isolate.
unsafe fn classify_slot(slot: Slot) -> Option<OperandVal> {
    match slot.tag() {
        Tag::Real => Some(OperandVal::Scalar(slot.as_real().unwrap())),
        Tag::Int | Tag::Logical => {
            let i = slot.as_int().unwrap();
            Some(OperandVal::Scalar(if i == NA_INTEGER { NA_REAL } else { i as f64 }))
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
    Scalar(f64),
    VecReal(usize),
}

/// Classify a live `Sexp` as a plain attribute-free `REALSXP` vector (len >= 1)
/// or plain scalar (`REALSXP`/`INTSXP`/`LGLSXP`, len == 1).
///
/// # Safety
/// `x` is a live object of this isolate.
unsafe fn classify_sexp(x: Sexp) -> Option<OperandVal> {
    // SAFETY: caller's contract.
    unsafe {
        if x.is_altrep() || x.has_flag(flags::EXTDATA) || x.is_object() || x.attrib_raw().typ() != NILSXP {
            return None;
        }
        match x.typ() {
            REALSXP => {
                let len = x.std_len() as usize;
                if len == 0 {
                    None
                } else if len == 1 {
                    Some(OperandVal::Scalar(*(x.std_data() as *const f64)))
                } else {
                    Some(OperandVal::VecReal(len))
                }
            }
            INTSXP | LGLSXP if x.std_len() == 1 => {
                let i = *(x.std_data() as *const i32);
                Some(OperandVal::Scalar(if i == NA_INTEGER { NA_REAL } else { i as f64 }))
            }
            _ => None,
        }
    }
}

/// Fast pre-filter: check whether `start_pc` currently has a large plain
/// attribute-free `REALSXP` operand (`len >= FUSION_MIN_LEN`) before touching
/// `Engine` or analyzing the bytecode.
fn quick_vec_len(cx: &Cx, act: &Act, v: &View, start_pc: usize) -> Option<usize> {
    // SAFETY: `start_pc < v.nins`.
    let ins = unsafe { v.at(start_pc) };
    match ins.op {
        Op::Arith => {
            let op = ins.g as u8;
            if !matches!(op, PLUSOP | MINUSOP | TIMESOP | DIVOP | POWOP) {
                return None;
            }
            // SAFETY: activation registers are live and rooted.
            let a = unsafe { classify_slot(act.get(ins.b)) }?;
            // SAFETY: activation registers are live and rooted.
            let b = unsafe { classify_slot(act.get(ins.c)) }?;
            match (a, b) {
                (OperandVal::VecReal(la), OperandVal::VecReal(lb)) if la == lb && la >= FUSION_MIN_LEN => Some(la),
                (OperandVal::VecReal(len), OperandVal::Scalar(_))
                | (OperandVal::Scalar(_), OperandVal::VecReal(len))
                    if len >= FUSION_MIN_LEN =>
                {
                    Some(len)
                }
                _ => None,
            }
        }
        Op::Arith1 => {
            if !matches!(ins.g as u8, PLUSOP | MINUSOP) {
                return None;
            }
            // SAFETY: activation register is live and rooted.
            match unsafe { classify_slot(act.get(ins.b)) } {
                Some(OperandVal::VecReal(len)) if len >= FUSION_MIN_LEN => Some(len),
                _ => None,
            }
        }
        Op::Math1 => {
            if ins.c != 1 || !math1_supported(ins.g, 1) {
                return None;
            }
            // SAFETY: activation register is live and rooted.
            match unsafe { classify_slot(act.get(ins.b)) } {
                Some(OperandVal::VecReal(len)) if len >= FUSION_MIN_LEN => Some(len),
                _ => None,
            }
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
            match unsafe { classify_slot(act.get(ins.b)) } {
                Some(OperandVal::VecReal(len)) if len >= FUSION_MIN_LEN => Some(len),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Entry point called from `vm::run` (`slow_builtin`, `math1`, `CallBuiltin`)
/// on non-scalar vector arithmetic/math ops.
#[cold]
#[inline(never)]
pub(crate) fn try_fuse_vec(cx: &mut Cx, act: &mut Act, v: &View, start_pc: usize) -> RResult<Option<usize>> {
    if v.profile != Profile::Bc || start_pc >= v.nins {
        return Ok(None);
    }
    let st = crate::prims::state(cx);
    let cfg = st.native_jit_cfg.get();
    if !cfg.on || !cfg.loops || cx.any_fun_trace() || act.root(crate::ir::R_ENV).bind(cx).rdebug() {
        return Ok(None);
    }
    if cx.safepoint_pending() || cx.has_pending_interrupt() {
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
    let need_compile = match cx.ext::<super::Engine>() {
        Some(eng) => {
            let inner = eng.inner.borrow();
            match inner.fused_vecs.get(&(stamp, start_pc)) {
                Some(FusedEntry::Rejected) => {
                    st.native_hot.reject(hot_key);
                    return Ok(None);
                }
                Some(FusedEntry::Compiled(cf)) => cf.watched != cur_watched,
                None => true,
            }
        }
        None => true,
    };

    if need_compile {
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
        ensure_engine(cx);
        let compiled = {
            let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
            let mut inner = eng.inner.borrow_mut();
            inner.stats.analyze_ns += analyze_ns;
            match inner.prepare_for_compile(cx) {
                super::engine::PrepareOutcome::Proceed => {}
                super::engine::PrepareOutcome::Deferred => return Ok(None),
            }
            match compile_fusion(&mut inner, cx, v, &plan, cfg) {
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
                    inner.fused_vecs.insert((stamp, start_pc), FusedEntry::Compiled(cf));
                    true
                }
                None => {
                    inner.fused_vecs.insert((stamp, start_pc), FusedEntry::Rejected);
                    false
                }
            }
        };
        if !compiled {
            crate::prims::state(cx).native_hot.reject(hot_key);
            return Ok(None);
        }
    }

    run_compiled_fusion(cx, act, v, stamp, start_pc, vec_len, is_slot_frame)
}

/// Collect all branch/jump targets in `v` that fall within `(start_pc + 1)..scan_end`.
fn collect_jump_targets(v: &View, start_pc: usize, scan_end: usize) -> HashSet<usize> {
    let mut targets = HashSet::new();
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
                    targets.insert(tgt);
                }
            }
            Op::Switch => {
                // Conservatively treat any code object with `Op::Switch` as having
                // jump targets across the scan range (disables fusion cleanly).
                for t in (start_pc + 1)..scan_end {
                    targets.insert(t);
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
    let jump_targets = collect_jump_targets(v, start_pc, scan_end);

    let mut inputs: Vec<FusionInput> = Vec::new();
    let mut nodes: Vec<FusedNode> = Vec::new();
    let mut base_guards: Vec<Sexp> = Vec::new();
    let mut reg_node: Vec<Option<u16>> = vec![None; v.nregs];
    let mut reg_dirty: Vec<bool> = vec![false; v.nregs];
    let mut reg_cleared: Vec<bool> = vec![false; v.nregs];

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

    let read_operand = |r: Reg,
                        reg_node: &[Option<u16>],
                        reg_dirty: &[bool],
                        inputs: &mut Vec<FusionInput>,
                        nodes: &mut Vec<FusedNode>|
     -> Option<u16> {
        if let Some(n) = reg_node[r as usize] {
            Some(n)
        } else if !reg_dirty[r as usize] {
            // Register was evaluated BEFORE `start_pc` and never modified inside the span.
            add_entry_input(r, inputs, nodes)
        } else {
            None
        }
    };

    let mut op_count = 0usize;
    let mut tick_count = 0i32;
    let mut best: Option<FusionPlan> = None;

    for pc in start_pc..scan_end {
        if pc > start_pc && jump_targets.contains(&pc) {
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
                let is_plain = unsafe {
                    matches!(k.typ(), REALSXP | INTSXP | LGLSXP)
                        && !k.is_altrep()
                        && !k.has_flag(robigo_heap::flags::EXTDATA)
                        && k.std_len() == 1
                        && k.attrib_raw().typ() == NILSXP
                };
                if !is_plain {
                    break;
                }
                // SAFETY: verified inline length-1 Real/Int/Lgl above.
                let d = unsafe {
                    let p = k.inline_data();
                    match k.typ() {
                        REALSXP => *(p as *const f64),
                        INTSXP | LGLSXP => {
                            let iv = *(p as *const i32);
                            if iv == NA_INTEGER { NA_REAL } else { iv as f64 }
                        }
                        _ => break,
                    }
                };
                let ni = nodes.len() as u16;
                nodes.push(FusedNode::Const(d));
                reg_node[ins.a as usize] = Some(ni);
                reg_dirty[ins.a as usize] = true;
                reg_cleared[ins.a as usize] = false;
            }
            Op::Arith => {
                let op = ins.g as u8;
                if !matches!(op, PLUSOP | MINUSOP | TIMESOP | DIVOP | POWOP) {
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
                if ins.c != 1 || !math1_supported(ins.g, 1) {
                    break;
                }
                let Some(arg) = read_operand(ins.b, &reg_node, &reg_dirty, &mut inputs, &mut nodes) else {
                    break;
                };
                let ni = nodes.len() as u16;
                nodes.push(FusedNode::Math1 { kind: ins.g, arg });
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

        if did_op && op_count >= 2 {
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
    }

    best
}

/// Compile a [`FusionPlan`] into a single-pass Cranelift native kernel.
fn compile_fusion(
    inner: &mut super::EngineInner,
    cx: &Cx,
    v: &View,
    plan: &FusionPlan,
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

    let poll_id = inner.helpers().poll_check;
    let pow_id = inner.helpers().r_pow;
    let math1_id = inner.helpers().math1;
    let logbase_id = inner.helpers().logbase;
    let poll_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(poll_id, &mut inner.cl_ctx.func);
    let pow_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(pow_id, &mut inner.cl_ctx.func);
    let math1_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(math1_id, &mut inner.cl_ctx.func);
    let logbase_ref =
        inner.active_gen.module.as_mut().unwrap().declare_func_in_func(logbase_id, &mut inner.cl_ctx.func);

    {
        let mut fb = FunctionBuilder::new(&mut inner.cl_ctx.func, &mut inner.builder_ctx);

        let entry_blk = fb.create_block();
        let loop_hdr = fb.create_block();
        let poll_blk = fb.create_block();
        let loop_body = fb.create_block();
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
        let ptr_size = ptr_ty.bytes() as i32;
        for k in 0..n_inputs {
            let off = (k as i32) * ptr_size;
            in_bases.push(fb.ins().load(ptr_ty, MemFlagsData::trusted(), ptrs_arr, off));
            in_strides.push(fb.ins().load(ptr_ty, MemFlagsData::trusted(), strides_arr, off));
        }

        // Loop header params: `(i, out_cur, in_cur[0..n_inputs])`.
        fb.append_block_param(loop_hdr, ptr_ty);
        fb.append_block_param(loop_hdr, ptr_ty);
        for _ in 0..n_inputs {
            fb.append_block_param(loop_hdr, ptr_ty);
        }

        let zero_p = fb.ins().iconst(ptr_ty, 0);
        let mut init_args = Vec::with_capacity(2 + n_inputs);
        init_args.push(zero_p.into());
        init_args.push(out_base.into());
        for &b in &in_bases {
            init_args.push(b.into());
        }
        fb.ins().jump(loop_hdr, &init_args);

        fb.switch_to_block(loop_hdr);
        let idx = fb.block_params(loop_hdr)[0];
        let out_cur = fb.block_params(loop_hdr)[1];
        let in_curs: Vec<CValue> = (0..n_inputs).map(|k| fb.block_params(loop_hdr)[2 + k]).collect();

        let done = fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, idx, n_len);
        let check_poll = fb.create_block();
        fb.ins().brif(done, exit_ok, &[], check_poll, &[]);

        // Poll for interrupts every 65536 elements (zero overhead on hot path).
        fb.switch_to_block(check_poll);
        let masked = fb.ins().band_imm_u(idx, 65535);
        let at_tick = fb.ins().icmp_imm_u(IntCC::Equal, masked, 0);
        let nz_idx = fb.ins().icmp_imm_u(IntCC::NotEqual, idx, 0);
        let do_poll = fb.ins().band(at_tick, nz_idx);
        fb.ins().brif(do_poll, poll_blk, &[], loop_body, &[]);

        fb.switch_to_block(poll_blk);
        let cx_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
        let pcall = fb.ins().call(poll_ref, &[cx_p]);
        let need_vm = fb.inst_results(pcall)[0];
        let need_b = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm, 0);
        fb.ins().brif(need_b, exit_bail, &[], loop_body, &[]);

        fb.switch_to_block(loop_body);
        let mut vals: Vec<CValue> = Vec::with_capacity(plan.nodes.len());
        for &node in &plan.nodes {
            let val = match node {
                FusedNode::Input(ii) => fb.ins().load(types::F64, MemFlagsData::trusted(), in_curs[ii as usize], 0),
                FusedNode::Const(d) => fb.ins().f64const(d),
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
                        POWOP => {
                            let c = fb.ins().call(pow_ref, &[ctx_ptr, a, b]);
                            let v = fb.inst_results(c)[0];
                            let lost = fb.ins().load(types::I8, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_OP_LOST);
                            let lost_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, lost, 0);
                            let ok_blk = fb.create_block();
                            fb.ins().brif(lost_nz, exit_bail, &[], ok_blk, &[]);
                            fb.switch_to_block(ok_blk);
                            v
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
                FusedNode::Math1 { kind, arg } => emit_math1(
                    &mut fb,
                    ctx_ptr,
                    kind,
                    vals[arg as usize],
                    super::abi::JType::Real,
                    None,
                    exit_bail,
                    math1_ref,
                    logbase_ref,
                ),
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
            next_args.push(fb.ins().iadd(in_curs[k], in_strides[k]).into());
        }
        fb.ins().jump(loop_hdr, &next_args);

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

    Some(CompiledFusion {
        gen_id,
        code_ptr,
        meta_idx,
        end_pc: plan.end_pc,
        out_reg: plan.out_reg,
        inputs: plan.inputs.clone(),
        base_guards: plan.base_guards.clone(),
        cleared_regs: plan.cleared_regs.clone(),
        tick_count: plan.tick_count,
        watched: cx.watched_changes(),
    })
}

/// Validate guards & operands, allocate one output `REALSXP`, run the fused
/// kernel, and commit `act[out_reg]` on success (or discard and return `None`
/// on domain-error NaN / poll bail).
fn run_compiled_fusion(
    cx: &mut Cx,
    act: &mut Act,
    v: &View,
    stamp: u64,
    start_pc: usize,
    vec_len: usize,
    is_slot_frame: bool,
) -> RResult<Option<usize>> {
    let Some(eng) = cx.ext::<super::Engine>() else {
        return Ok(None);
    };
    let (gen_id, code_ptr, meta_idx, end_pc, out_reg, inputs, base_guards, cleared_regs, tick_count) = {
        let inner = eng.inner.borrow();
        let Some(FusedEntry::Compiled(cf)) = inner.fused_vecs.get(&(stamp, start_pc)) else {
            return Ok(None);
        };
        (
            cf.gen_id,
            cf.code_ptr,
            cf.meta_idx,
            cf.end_pc,
            cf.out_reg,
            cf.inputs.clone(),
            cf.base_guards.clone(),
            cf.cleared_regs.clone(),
            cf.tick_count,
        )
    };

    let rho = act.rho();
    for &sym in &base_guards {
        if !base_guard_ok(cx, sym, rho) {
            return Ok(None);
        }
    }

    // Validate all inputs BEFORE allocating the output vector (if any binding
    // is unforced, active, attributed, or wrong length, bail cleanly).
    let mut scalar_buf = [0.0f64; MAX_FUSED_INPUTS];
    let mut input_is_vec = [false; MAX_FUSED_INPUTS];
    for (k, &inp) in inputs.iter().enumerate() {
        let oval = match inp {
            FusionInput::EntryReg(r) => {
                // SAFETY: `r` is a rooted activation register.
                let Some(ov) = (unsafe { classify_slot(act.get(r)) }) else {
                    return Ok(None);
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
                    RawBinding::Scalar(Scalar::Real(d)) => OperandVal::Scalar(d),
                    RawBinding::Scalar(Scalar::Int(i)) => {
                        OperandVal::Scalar(if i == NA_INTEGER { NA_REAL } else { i as f64 })
                    }
                    RawBinding::Scalar(Scalar::Lgl(l)) => {
                        OperandVal::Scalar(if l.0 == NA_INTEGER { NA_REAL } else { l.0 as f64 })
                    }
                    RawBinding::Forced(x) | RawBinding::Value(x) => {
                        // SAFETY: `x` is a live binding value.
                        let x = unsafe { if x.typ() == PROMSXP && x.promise_tag() == 0 { x.car() } else { x } };
                        // SAFETY: `x` is live.
                        let Some(ov) = (unsafe { classify_sexp(x) }) else {
                            return Ok(None);
                        };
                        ov
                    }
                    _ => return Ok(None),
                }
            }
        };
        match oval {
            OperandVal::Scalar(d) => {
                scalar_buf[k] = d;
                input_is_vec[k] = false;
            }
            OperandVal::VecReal(len) => {
                if len != vec_len {
                    return Ok(None);
                }
                input_is_vec[k] = true;
            }
        }
    }

    // Allocate the single output `REALSXP` BEFORE deriving raw data pointers
    // (because `retry_alloc` may trigger a moving GC!).
    let out_sexp = cx.retry_alloc(|cx| cx.alloc_vector_raw(REALSXP, vec_len))?;

    // Re-resolve raw data pointers AFTER allocation (safe under moving GC!).
    let rho_post = act.rho();
    // SAFETY: `act.obj(R_CODE)` is rooted across the allocation above.
    let shape_post = unsafe { View::of(act.obj(crate::ir::R_CODE)) }.shape;
    let mut ptrs: [*const f64; MAX_FUSED_INPUTS] = [std::ptr::null(); MAX_FUSED_INPUTS];
    let mut strides: [usize; MAX_FUSED_INPUTS] = [0; MAX_FUSED_INPUTS];
    for (k, &inp) in inputs.iter().enumerate() {
        if !input_is_vec[k] {
            ptrs[k] = &scalar_buf[k] as *const f64;
            strides[k] = 0;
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
        };
        // SAFETY: `sexp` was verified plain non-ALTREP `REALSXP` of length `vec_len`.
        ptrs[k] = unsafe { sexp.std_data() as *const f64 };
        strides[k] = 8;
    }

    // SAFETY: `out_sexp` is a freshly allocated plain `REALSXP` of length `vec_len`.
    let out_ptr = unsafe { out_sexp.std_data() as *mut f64 };
    let cx_ref: &Cx = cx;
    let mut jctx = JitCtx {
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
            meta_idx,
            kind: crate::framestate::NativeCodeKind::Loop,
            code_stamp: stamp,
            entry_pc: code_ptr as usize,
            initial_depth: 0,
            depth_budget_ptr: std::ptr::null(),
            deopt_pc_ptr: std::ptr::addr_of!(jctx.deopt_pc),
        };
        // SAFETY: `active_frame` lives on this stack frame for the duration of `_guard`.
        let _guard = unsafe { crate::framestate::ActiveNativeGuard::push(head, &active_frame) };
        // SAFETY: `code_ptr` is finalized Cranelift code matching `FusedFn`,
        // `out_ptr` has `vec_len` writable `f64`s, and every `ptrs[k]` is live
        // for `vec_len` (when `strides[k] == 8`) or `1` (`strides[k] == 0`).
        let rc = unsafe { code_ptr(&mut jctx, out_ptr, ptrs.as_ptr(), strides.as_ptr(), vec_len) };
        if cx_ref.prof_due() {
            crate::prof::serve_native_prof_due(cx_ref);
        }
        rc != 0
    };

    if let Some(eng) = cx.ext::<super::Engine>() {
        let mut inner = eng.inner.borrow_mut();
        if gen_id != inner.active_gen_id() {
            inner.touch_gen(gen_id);
        }
        inner.stats.fused_entries += 1;
    }

    if bailed {
        // Domain-error NaN or interrupt poll: discard fresh output and run unfused
        // bytecode from `start_pc` so warnings/handlers fire in exact R order.
        return Ok(None);
    }

    // Commit result and clear dead intermediate registers.
    for &r in &cleared_regs {
        act.kill(r, end_pc as u32);
    }
    // SAFETY: `out_sexp` is freshly allocated and live for this isolate.
    unsafe { act.set(out_reg, Slot::object(out_sexp)) };
    cx.set_visible(true);
    let cur_cnt = cx.bc_evalcount().get();
    cx.bc_evalcount().set((cur_cnt + tick_count).min(1023));
    Ok(Some(end_pc + 1))
}
