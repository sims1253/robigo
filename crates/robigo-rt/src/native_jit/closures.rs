//! Tier 1 Cranelift Hot Closure & Self-Recursive Compiler.
//!
//! Compiles hot, pure `Profile::Bc` closures (including self-recursive scalar
//! closures such as `fib`) into direct native Cranelift functions that bypass
//! frame allocation, promise creation, and VM dispatch.
//!
//! # Safety & exact semantics (`docs/g3.md` §9.2–§9.3)
//!
//! - Native closures are strictly pure: they perform zero heap allocations,
//!   zero heap mutations, zero warnings, and zero callbacks.
//! - On any guard failure (NA/NaN condition, integer overflow, recursion depth
//!   limit, `Isolate::poll != 0`, pending finalizer, or user interrupt), the
//!   native function sets `JitCtx::status = STATUS_BAIL` and returns
//!   immediately. Because nothing observable occurred, the caller simply falls
//!   back to the VM's `args::call_closure` from scratch.
//! - Invalidated automatically when `body<-`, `formals<-`, `environment<-`,
//!   `debug()`, `trace()`, or a rebinding of the self-recursive symbol occurs.
//! - Bypassed completely when `ROBIGO_JIT=0`, `ROBIGO_JIT_OPT=-closures`, or
//!   `ROBIGO_MATERIALIZE=1` is active.

#![allow(unsafe_code)]

use super::abi::{
    JType, JitCtx, LglProv, OFF_CTX_BC_EVALCOUNT, OFF_CTX_CX, OFF_CTX_DEPTH_BUDGET, OFF_CTX_POLL_PTR, OFF_CTX_STATUS,
    OFF_CTX_VISIBLE, STATUS_BAIL, STATUS_OK, VIS_FALSE, VIS_KEEP, VIS_TRUE,
};
use super::loops::{
    emit_arith, emit_arith_mode, emit_int_to_real, emit_logic, emit_math1, emit_relop, emit_to_lgl, math1_supported,
};
use super::scalar_builtin::ScalarBuiltin;
use super::{CLOSURE_THRESHOLD, ensure_engine};
use crate::code::View;
use crate::ir::{F_CLR_B, F_CLR_C, F_NAMES, F_VIS, Op, Profile, Reg};
use crate::vm::Act;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, FuncRef, InstBuilder, MemFlagsData, Signature, Type, Value as CValue, types,
};
use cranelift_frontend::{FunctionBuilder, Variable};
use cranelift_module::{FuncId, Linkage, Module};
use robigo_heap::types::*;
use robigo_heap::{Sexp, extra};
use robigo_rtbuiltins::kernel::arith::{DIVOP, IDIVOP, MINUSOP, MODOP, NA_INTEGER, PLUSOP, POWOP, TIMESOP};
use robigo_rtbuiltins::kernel::relop::{EQOP, GEOP, GTOP, LEOP, LTOP, NA_LOGICAL, NEOP};
use robigo_rtcore::{Cx, RResult, RawBinding, Scalar, Slot, Tag};
use std::collections::HashMap;

pub(crate) const MAX_ARGS: usize = 4;
/// Maximum recursion depth allowed inside a single native closure invocation
/// (keeps C stack usage strictly bounded well below `R_CStackLimit`).
pub(crate) const MAX_NATIVE_DEPTH: i32 = 2000;

/// Cache key: code stamp (never bare pointer, §9.3) + specialized argument
/// types + the numeric policy the code was compiled under
/// ([`Cx::numeric_policy`]: code compiled under one never runs under the
/// other).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClosureKey {
    pub stamp: u64,
    pub nargs: u8,
    pub arg_types: [JType; MAX_ARGS],
    pub policy: robigo_rtcore::NumericPolicy,
}

impl std::hash::Hash for ClosureKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let mut packed = (self.nargs as u64) | ((self.policy as u8 as u64) << 8);
        for (k, &ty) in self.arg_types.iter().enumerate() {
            packed |= (ty as u8 as u64) << (16 + k * 8);
        }
        state.write_u64(self.stamp);
        state.write_u64(packed);
    }
}

/// Native closure entry point: uniform 5-arg ABI `(ctx, a0, a1, a2, a3) -> u64`
/// (scalars passed as raw `u64` bits: `f64::to_bits` or zero-extended `u32`).
pub(crate) type ClosureFn = unsafe extern "C" fn(*mut JitCtx, u64, u64, u64, u64) -> u64;

#[derive(Clone, Copy, Debug)]
pub(crate) struct FreeScalarGuard {
    pub sym: Sexp,
    pub ty: JType,
    pub raw: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct SubCalleeGuard {
    pub sym: Sexp,
    pub code_stamp: u64,
    pub self_sym: Option<Sexp>,
    pub guard_syms: Vec<Sexp>,
    pub free_scalars: Vec<FreeScalarGuard>,
    pub sub_callees: Vec<SubCalleeGuard>,
}

/// Probe a free scalar binding of `sym` in `cloenv` (no allocation, no promise forcing).
unsafe fn probe_free_scalar(cx: &Cx, sym: Sexp, cloenv: Sexp) -> Option<(JType, u64)> {
    // SAFETY: `sym` is immortal, `cloenv` is a live environment.
    unsafe {
        match cx.var_lookup_raw(sym, cloenv) {
            RawBinding::Scalar(Scalar::Real(d)) => Some((JType::Real, d.to_bits())),
            RawBinding::Scalar(Scalar::Int(i)) => Some((JType::Int, i as u32 as u64)),
            RawBinding::Scalar(Scalar::Lgl(l)) => Some((JType::Lgl, l.0 as u32 as u64)),
            RawBinding::Value(x) | RawBinding::Forced(x) => {
                let x = if x.typ() == PROMSXP && x.promise_tag() == 0 { x.car() } else { x };
                if !crate::code::plain_scalar(x) {
                    return None;
                }
                let d = x.inline_data();
                match x.typ() {
                    REALSXP => Some((JType::Real, (*(d as *const f64)).to_bits())),
                    INTSXP => Some((JType::Int, (*(d as *const i32)) as u32 as u64)),
                    LGLSXP => Some((JType::Lgl, (*(d as *const i32)) as u32 as u64)),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// # Safety
/// `cloenv` is a live environment of this isolate.
pub(crate) unsafe fn closure_guards_ok(
    cx: &Cx,
    cloenv: Sexp,
    guard_syms: &[Sexp],
    free_scalars: &[FreeScalarGuard],
    sub_callees: &[SubCalleeGuard],
) -> bool {
    if !guard_syms.iter().all(|&sym| super::base_guard_ok(cx, sym, cloenv)) {
        return false;
    }
    for fg in free_scalars {
        // SAFETY: `fg.sym` is immortal, `cloenv` is live.
        let Some((ty, raw)) = (unsafe { probe_free_scalar(cx, fg.sym, cloenv) }) else {
            return false;
        };
        if ty != fg.ty || raw != fg.raw {
            return false;
        }
    }
    for sc in sub_callees {
        // SAFETY: `sc.sym` is immortal, `cloenv` is live.
        let Some(cfun) = (unsafe { cx.fun_lookup_raw(sc.sym, cloenv) }) else {
            return false;
        };
        // SAFETY: `cfun` is a live function object.
        let ok = unsafe {
            cfun.typ() == CLOSXP
                && cfun.extra() & extra::closure::DEBUG_BITS == 0
                && crate::code::is_closure_code(cx, cfun.aux(), Profile::Bc, cfun.car())
                && crate::code::stamp(cfun.aux()) == sc.code_stamp
        };
        if !ok {
            return false;
        }
        // SAFETY: `cfun.tag()` is `cfun`'s live enclosure.
        let sub_env = unsafe { cfun.tag() };
        if let Some(ss) = sc.self_sym
            // SAFETY: `ss` is immortal, `sub_env` is live.
            && unsafe { cx.fun_lookup_raw(ss, sub_env) } != Some(cfun)
        {
            return false;
        }
        // SAFETY: `sub_env` is live.
        if !unsafe { closure_guards_ok(cx, sub_env, &sc.guard_syms, &sc.free_scalars, &sc.sub_callees) } {
            return false;
        }
    }
    true
}

pub(crate) struct CompiledClosure {
    pub(crate) gen_id: u64,
    pub(crate) func_id: FuncId,
    code_ptr: ClosureFn,
    pub(crate) meta_idx: u32,
    pub(crate) code_stamp: u64,
    pub(crate) ret_ty: JType,
    /// When `ret_ty == JType::Lgl`, true iff the return value is a fresh
    /// `allocVector(LGLSXP, 1)` rather than GNU R's shared `ScalarLogical`.
    pub(crate) lgl_fresh: bool,
    /// If self-recursive, the symbol that must still resolve to `fun` in `fun`'s enclosure.
    pub(crate) self_sym: Option<Sexp>,
    /// Operator symbols lowered in recursive argument expressions (`+`, `-`, `*`, `/`, `(`)
    /// that must still resolve to base's bindings in `fun`'s enclosure.
    pub(crate) guard_syms: Vec<Sexp>,
    pub(crate) free_scalars: Vec<FreeScalarGuard>,
    pub(crate) sub_callees: Vec<SubCalleeGuard>,
    /// True when the closure is guaranteed to compute a fresh scalar result
    /// rather than forwarding an input argument (preserving `tracemem` / object
    /// identity in `lapply`).
    pub(crate) fresh_result: bool,
    /// True when the result is fresh or an argument the closure was called
    /// with, never an object that outlives the call (a free variable's
    /// value, a constant of a body the AST interpreter runs).
    pub(crate) fresh_or_arg: bool,
    /// Number of `eval()` ticks the closure body performs in `Profile::Eval`
    /// (`0` for `Profile::Bc`, which ticks `bc_evalcount` inside native code).
    pub(crate) eval_ticks: i32,
    /// Conservative extra `eval_depth` headroom required by a `Profile::Eval`
    /// AST body (`0` for `Profile::Bc`), so `options(expressions = ...)`
    /// overflows are never elided.
    pub(crate) eval_depth_req: i32,
    pub(crate) watched: u64,
}

pub(crate) struct PureCallee {
    pub(crate) func_id: FuncId,
    pub(crate) self_sym: Option<Sexp>,
    pub(crate) guard_syms: Vec<Sexp>,
    pub(crate) free_scalars: Vec<FreeScalarGuard>,
    pub(crate) sub_callees: Vec<SubCalleeGuard>,
}

pub(crate) struct PureCalleeProbe {
    pub(crate) ret_ty: JType,
    pub(crate) lgl_fresh: bool,
    pub(crate) self_sym: Option<Sexp>,
    pub(crate) guard_syms: Vec<Sexp>,
    pub(crate) free_scalars: Vec<FreeScalarGuard>,
    pub(crate) sub_callees: Vec<SubCalleeGuard>,
}

/// # Safety
/// `fun` and `code` are live objects of this isolate.
pub(crate) unsafe fn probe_pure_callee(
    cx: &Cx,
    fun: Sexp,
    code: Sexp,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
) -> Option<PureCalleeProbe> {
    // SAFETY: caller guarantees `fun` and `code` are live.
    let plan = unsafe { analyze_closure(cx, fun, code, nargs, arg_types, false, 0) }.ok()?;
    Some(PureCalleeProbe {
        ret_ty: plan.ret_ty,
        lgl_fresh: plan.lgl_fresh,
        self_sym: plan.self_sym,
        guard_syms: plan.guard_syms,
        free_scalars: plan.free_scalars,
        sub_callees: plan.sub_callee_guards,
    })
}

/// Whether a pure scalar closure is a small, acyclic, call-free leaf that can
/// be inlined directly into a compiled loop's Cranelift IR (eliminating call
/// ABI overhead, `bc_evalcount` spills, and callee prologue checks).
///
/// # Safety
/// `fun` and `code` must be live objects of `cx`'s isolate.
pub(crate) unsafe fn can_inline_leaf_into_loop(
    cx: &Cx,
    fun: Sexp,
    code: Sexp,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
) -> Option<PureCalleeProbe> {
    // SAFETY: caller guarantees `fun` and `code` are live.
    let plan = unsafe { analyze_closure(cx, fun, code, nargs, arg_types, false, 0) }.ok()?;
    if plan.self_sym.is_some()
        || !plan.sub_callee_guards.is_empty()
        || !plan.edge_promotes.is_empty()
        || !plan.bail_edges.is_empty()
        || plan.has_bail_ret
    {
        return None;
    }
    // SAFETY: `code` is a live verified code object.
    let v = unsafe { View::of(code) };
    if v.nins > 24 {
        return None;
    }
    for pc in 0..v.nins {
        if !plan.reachable[pc] {
            continue;
        }
        // SAFETY: `pc < v.nins`.
        let op = unsafe { v.at(pc) }.op;
        if matches!(op, Op::BackJmp | Op::Call) {
            return None;
        }
    }
    Some(PureCalleeProbe {
        ret_ty: plan.ret_ty,
        lgl_fresh: plan.lgl_fresh,
        self_sym: plan.self_sym,
        guard_syms: plan.guard_syms,
        free_scalars: plan.free_scalars,
        sub_callees: plan.sub_callee_guards,
    })
}

/// Emit a small acyclic leaf pure closure inline into the caller loop's
/// `FunctionBuilder`, updating `caller_vis_var` on return and jumping to
/// `deopt_blk` on any guard/overflow/domain bail (before side effects).
///
/// # Safety
/// `fun` and `code` must be live objects of `cx`'s isolate, and
/// [`can_inline_leaf_into_loop`] must have returned `Some` for them.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn emit_inline_leaf_into_loop(
    fb: &mut FunctionBuilder,
    cx: &Cx,
    fun: Sexp,
    code: Sexp,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
    arg_vals: &[CValue],
    ctx_ptr: CValue,
    caller_vis_var: Variable,
    deopt_blk: Block,
    pow_ref: FuncRef,
    fmod_ref: FuncRef,
    floor_ref: FuncRef,
    math1_ref: FuncRef,
    logbase_ref: FuncRef,
) -> Option<CValue> {
    // SAFETY: caller guarantees `fun` and `code` are live.
    let plan = unsafe { analyze_closure(cx, fun, code, nargs, arg_types, false, 0) }.ok()?;
    if plan.self_sym.is_some()
        || !plan.sub_callee_guards.is_empty()
        || !plan.edge_promotes.is_empty()
        || !plan.bail_edges.is_empty()
        || plan.has_bail_ret
    {
        return None;
    }
    // SAFETY: `code` is a live verified code object.
    let v = unsafe { View::of(code) };
    if v.nins > 24 {
        return None;
    }

    let zero_f64 = fb.ins().f64const(0.0);
    let zero_i32 = fb.ins().iconst(types::I32, 0);

    let mut slot_vars: Vec<Option<Variable>> = vec![None; plan.nslots];
    for k in 0..plan.nslots {
        if let Some(ty) = plan.slot_types[k] {
            let cv = fb.declare_var(cl_type(ty));
            if k < plan.nargs {
                fb.def_var(cv, arg_vals[k]);
            } else {
                let z = if ty == JType::Real { zero_f64 } else { zero_i32 };
                fb.def_var(cv, z);
            }
            slot_vars[k] = Some(cv);
        }
    }

    let mut reg_f64: Vec<Variable> = Vec::with_capacity(v.nregs);
    let mut reg_i32: Vec<Variable> = Vec::with_capacity(v.nregs);
    for _ in 0..v.nregs {
        let vf = fb.declare_var(types::F64);
        fb.def_var(vf, zero_f64);
        reg_f64.push(vf);
        let vi = fb.declare_var(types::I32);
        fb.def_var(vi, zero_i32);
        reg_i32.push(vi);
    }

    let callee_vis_var = fb.declare_var(types::I8);
    let vis_init = fb.ins().iconst(types::I8, VIS_TRUE as i64);
    fb.def_var(callee_vis_var, vis_init);

    let ins_blks: Vec<Block> = (0..v.nins).map(|_| fb.create_block()).collect();
    let done_blk = fb.create_block();
    fb.append_block_param(done_blk, cl_type(plan.ret_ty));
    fb.ins().jump(ins_blks[0], &[]);

    let read_reg = |fb: &mut FunctionBuilder, r: Reg, ty: JType| -> CValue {
        match ty {
            JType::Real => fb.use_var(reg_f64[r as usize]),
            _ => fb.use_var(reg_i32[r as usize]),
        }
    };
    let write_reg = |fb: &mut FunctionBuilder, r: Reg, ty: JType, val: CValue| match ty {
        JType::Real => fb.def_var(reg_f64[r as usize], val),
        _ => fb.def_var(reg_i32[r as usize], val),
    };

    for pc in 0..v.nins {
        fb.switch_to_block(ins_blks[pc]);
        if !plan.reachable[pc] {
            fb.ins().jump(deopt_blk, &[]);
            continue;
        }
        // SAFETY: `pc < v.nins`.
        let ins = unsafe { v.at(pc) };
        let rtypes = &plan.reg_types_before[pc];

        match ins.op {
            Op::LdScalar | Op::LdConst => {
                // SAFETY: plain scalar constant or `R_NilValue`.
                unsafe {
                    let k = v.k(ins.e);
                    if k != cx.nil().sexp() {
                        let d = k.inline_data();
                        match k.typ() {
                            REALSXP => {
                                let c = fb.ins().f64const(*(d as *const f64));
                                write_reg(fb, ins.a, JType::Real, c);
                            }
                            INTSXP => {
                                let c = fb.ins().iconst(types::I32, *(d as *const i32) as i64);
                                write_reg(fb, ins.a, JType::Int, c);
                            }
                            LGLSXP => {
                                let c = fb.ins().iconst(types::I32, *(d as *const i32) as i64);
                                write_reg(fb, ins.a, JType::Lgl, c);
                            }
                            _ => {}
                        }
                    }
                }
                if ins.fl & F_VIS != 0 {
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(callee_vis_var, vt);
                }
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::GetVar => {
                if ins.f == 0 {
                    let (ty, raw) = plan.free_var_reads[&pc];
                    let val = match ty {
                        JType::Real => fb.ins().f64const(f64::from_bits(raw)),
                        _ => fb.ins().iconst(types::I32, raw as u32 as i32 as i64),
                    };
                    write_reg(fb, ins.a, ty, val);
                } else {
                    let sidx = ins.f as usize - 1;
                    let ty = plan.slot_types[sidx].unwrap();
                    let val = fb.use_var(slot_vars[sidx].unwrap());
                    write_reg(fb, ins.a, ty, val);
                }
                if ins.fl & F_VIS != 0 {
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(callee_vis_var, vt);
                }
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::SetVar => {
                let sidx = ins.f as usize - 1;
                let ty = plan.slot_types[sidx].unwrap();
                let val = read_reg(fb, ins.a, ty);
                fb.def_var(slot_vars[sidx].unwrap(), val);
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::Arith => {
                let tb = rtypes[ins.b as usize].unwrap();
                let tc = rtypes[ins.c as usize].unwrap();
                let vb = read_reg(fb, ins.b, tb);
                let vc = read_reg(fb, ins.c, tc);
                let res_ty = if tb == JType::Real || tc == JType::Real || ins.g as u8 == DIVOP || ins.g as u8 == POWOP {
                    JType::Real
                } else {
                    JType::Int
                };
                let res = emit_arith(fb, ctx_ptr, ins.g as u8, vb, tb, vc, tc, deopt_blk, pow_ref, fmod_ref, floor_ref);
                write_reg(fb, ins.a, res_ty, res);
                if ins.fl & F_VIS != 0 {
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(callee_vis_var, vt);
                }
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::Arith1 => {
                let tb = rtypes[ins.b as usize].unwrap();
                let vb = read_reg(fb, ins.b, tb);
                let res_ty = if tb == JType::Real { JType::Real } else { JType::Int };
                let res = if ins.g as u8 == PLUSOP {
                    vb
                } else if tb == JType::Real {
                    fb.ins().fneg(vb)
                } else {
                    let na = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                    let is_na = fb.ins().icmp(IntCC::Equal, vb, na);
                    let neg = fb.ins().ineg(vb);
                    fb.ins().select(is_na, na, neg)
                };
                write_reg(fb, ins.a, res_ty, res);
                if ins.fl & F_VIS != 0 {
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(callee_vis_var, vt);
                }
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::CallBuiltin => {
                let kind = plan.builtins[pc].expect("analyzed builtin");
                let mut arg = |r: Reg| {
                    let t = rtypes[r as usize].unwrap();
                    (read_reg(fb, r, t), t)
                };
                let a = arg(ins.b);
                let b = (ins.c == 2).then(|| arg(ins.b + 1));
                let res = kind.emit(fb, ctx_ptr, logbase_ref, a, b, &mut |_| deopt_blk);
                write_reg(fb, ins.a, kind.result(a.1, b.map(|x| x.1)), res);
                let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                fb.def_var(callee_vis_var, vt);
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::Math1 => {
                let tb = rtypes[ins.b as usize].unwrap();
                let vb = read_reg(fb, ins.b, tb);
                let arg2 = if ins.c == 2 {
                    let tc = rtypes[(ins.b + 1) as usize].unwrap();
                    Some((read_reg(fb, ins.b + 1, tc), tc))
                } else {
                    None
                };
                let res = emit_math1(fb, ctx_ptr, ins.g, vb, tb, arg2, deopt_blk, math1_ref, logbase_ref);
                write_reg(fb, ins.a, JType::Real, res);
                let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                fb.def_var(callee_vis_var, vt);
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::Relop => {
                let tb = rtypes[ins.b as usize].unwrap();
                let tc = rtypes[ins.c as usize].unwrap();
                let vb = read_reg(fb, ins.b, tb);
                let vc = read_reg(fb, ins.c, tc);
                let res = emit_relop(fb, ins.g as u8, vb, tb, vc, tc);
                write_reg(fb, ins.a, JType::Lgl, res);
                if ins.fl & F_VIS != 0 {
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(callee_vis_var, vt);
                }
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::Not => {
                let tb = rtypes[ins.b as usize].unwrap();
                let vb = read_reg(fb, ins.b, tb);
                let lgl = emit_to_lgl(fb, vb, tb);
                let na = fb.ins().iconst(types::I32, NA_LOGICAL as i64);
                let is_na = fb.ins().icmp(IntCC::Equal, lgl, na);
                let is_z = fb.ins().icmp_imm_s(IntCC::Equal, lgl, 0);
                let inv = fb.ins().uextend(types::I32, is_z);
                let res = fb.ins().select(is_na, na, inv);
                write_reg(fb, ins.a, JType::Lgl, res);
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::Logic => {
                let tb = rtypes[ins.b as usize].unwrap();
                let tc = rtypes[ins.c as usize].unwrap();
                let vb = read_reg(fb, ins.b, tb);
                let lb = emit_to_lgl(fb, vb, tb);
                let vc = read_reg(fb, ins.c, tc);
                let lc = emit_to_lgl(fb, vc, tc);
                let res = emit_logic(fb, ins.g == 1, lb, lc);
                write_reg(fb, ins.a, JType::Lgl, res);
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::AndOr1 => {
                let tb = rtypes[ins.b as usize].unwrap();
                let vb = read_reg(fb, ins.b, tb);
                let lb = emit_to_lgl(fb, vb, tb);
                write_reg(fb, ins.a, JType::Lgl, lb);
                let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                fb.def_var(callee_vis_var, vt);
                let dec_val = if ins.c == 1 { 0 } else { 1 };
                let dec = fb.ins().icmp_imm_s(IntCC::Equal, lb, dec_val);
                fb.ins().brif(dec, ins_blks[ins.target()], &[], ins_blks[pc + 1], &[]);
            }
            Op::AndOr2 => {
                let tb = rtypes[ins.b as usize].unwrap();
                let vb = read_reg(fb, ins.b, tb);
                let lb = emit_to_lgl(fb, vb, tb);
                let prev = read_reg(fb, ins.a, JType::Lgl);
                let decides = if ins.c == 1 {
                    let is_z = fb.ins().icmp_imm_s(IntCC::Equal, lb, 0);
                    let is_na = fb.ins().icmp_imm_s(IntCC::Equal, lb, NA_LOGICAL as i64);
                    fb.ins().bor(is_z, is_na)
                } else {
                    fb.ins().icmp_imm_s(IntCC::NotEqual, lb, 0)
                };
                let res = fb.ins().select(decides, lb, prev);
                write_reg(fb, ins.a, JType::Lgl, res);
                let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                fb.def_var(callee_vis_var, vt);
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::BrFalse => {
                let tb = rtypes[ins.b as usize].unwrap();
                let vb = read_reg(fb, ins.b, tb);
                let false_blk = ins_blks[ins.target()];
                let cont_blk = ins_blks[pc + 1];
                match tb {
                    JType::Lgl | JType::Int => {
                        let is_na = fb.ins().icmp_imm_s(IntCC::Equal, vb, NA_LOGICAL as i64);
                        let check_blk = fb.create_block();
                        fb.ins().brif(is_na, deopt_blk, &[], check_blk, &[]);
                        fb.switch_to_block(check_blk);
                        let is_false = fb.ins().icmp_imm_s(IntCC::Equal, vb, 0);
                        fb.ins().brif(is_false, false_blk, &[], cont_blk, &[]);
                    }
                    JType::Real => {
                        let is_nan = fb.ins().fcmp(FloatCC::Unordered, vb, vb);
                        let check_blk = fb.create_block();
                        fb.ins().brif(is_nan, deopt_blk, &[], check_blk, &[]);
                        fb.switch_to_block(check_blk);
                        let z = fb.ins().f64const(0.0);
                        let is_false = fb.ins().fcmp(FloatCC::Equal, vb, z);
                        fb.ins().brif(is_false, false_blk, &[], cont_blk, &[]);
                    }
                    _ => unreachable!(),
                }
            }
            Op::Jmp => {
                fb.ins().jump(ins_blks[ins.target()], &[]);
            }
            Op::Move => {
                if let Some(t) = rtypes[ins.b as usize] {
                    let val = read_reg(fb, ins.b, t);
                    write_reg(fb, ins.a, t, val);
                }
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::SetVis => {
                let vv = fb.ins().iconst(types::I8, if ins.g != 0 { VIS_TRUE } else { VIS_FALSE } as i64);
                fb.def_var(callee_vis_var, vv);
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::GetFun | Op::Clear | Op::ClearRange | Op::Nop | Op::Resume | Op::BaseGuard => {
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::SpecialFn if ins.a == crate::ir::NO_REG => {
                fb.ins().jump(ins_blks[pc + 1], &[]);
            }
            Op::Ret | Op::Return => {
                let val = read_reg(fb, ins.b, plan.ret_ty);
                let vis = if ins.op == Op::Ret && ins.g == 1 {
                    fb.ins().iconst(types::I8, VIS_TRUE as i64)
                } else if ins.op == Op::Ret && ins.g == 2 {
                    fb.ins().iconst(types::I8, VIS_FALSE as i64)
                } else {
                    fb.use_var(callee_vis_var)
                };
                fb.def_var(caller_vis_var, vis);
                fb.ins().jump(done_blk, &[val.into()]);
            }
            _ => return None,
        }
    }

    fb.switch_to_block(done_blk);
    Some(fb.block_params(done_blk)[0])
}

/// Compile (or reuse from `inner.closures`) a pure scalar closure so a native
/// loop or closure can call its Cranelift `FuncId` directly without crossing FFI.
///
/// # Safety
/// `fun` and `code` are live objects of this isolate.
#[cold]
/// Compile a pure scalar sub-callee directly into `inner.active_gen` so it
/// stays co-located with its parent generation (`#1332`).
///
/// # Safety
/// `fun` and `code` must be live objects of `cx`'s isolate, and the caller must
/// already have run `inner.prepare_for_compile(cx)` for the enclosing compile.
pub(crate) unsafe fn compile_pure_callee(
    inner: &mut super::EngineInner,
    cx: &Cx,
    fun: Sexp,
    code: Sexp,
    stamp: u64,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
    cfg: super::Config,
) -> Option<PureCallee> {
    let key = ClosureKey { stamp, nargs: nargs as u8, arg_types: *arg_types, policy: cx.numeric_policy() };
    let active_gen_id = inner.active_gen_id();
    // Only reuse a cached `FuncId` from the *same* active generation so every
    // generation stays 100% self-contained for safe epoch retirement (#1332).
    if let Some(ClosureEntry::Compiled(cc)) = inner.closures.get(&key)
        && cc.gen_id == active_gen_id
        && cc.watched == cx.watched_changes()
        // SAFETY: `fun.tag()` is `fun`'s live enclosure.
        && unsafe { closure_guards_ok(cx, fun.tag(), &cc.guard_syms, &cc.free_scalars, &cc.sub_callees) }
    {
        return Some(PureCallee {
            func_id: cc.func_id,
            self_sym: cc.self_sym,
            guard_syms: cc.guard_syms.clone(),
            free_scalars: cc.free_scalars.clone(),
            sub_callees: cc.sub_callees.clone(),
        });
    }
    let t_analyze = super::jit_now();
    // SAFETY: caller guarantees `fun` and `code` are live.
    let plan = unsafe { analyze_closure(cx, fun, code, nargs, arg_types, false, 0) }.ok()?;
    inner.stats.analyze_ns += t_analyze.elapsed().as_nanos() as u64;
    // SAFETY: `code` is live.
    let cc = unsafe { compile_closure_in_active_gen(inner, cx, fun, code, None, &plan, cfg) }?;
    let out = PureCallee {
        func_id: cc.func_id,
        self_sym: cc.self_sym,
        guard_syms: cc.guard_syms.clone(),
        free_scalars: cc.free_scalars.clone(),
        sub_callees: cc.sub_callees.clone(),
    };
    inner.stats.closures_compiled += 1;
    inner.closures.insert(key, ClosureEntry::Compiled(cc));
    Some(out)
}

pub(crate) enum ClosureEntry {
    Compiled(CompiledClosure),
    /// Rejected for direct VM calls (`try_call`, which requires loop/recursion).
    /// Does NOT disqualify apply calls (`resolve_apply_closure`).
    Rejected,
    ApplyRejected,
}

/// The expression each formal of `fun` gets from the arguments of `call`, for
/// a callee whose arguments are pure scalars, so that neither when nor
/// whether they are evaluated can be seen: matched by exact name, then by
/// position; a formal without one gets its default, a scalar constant.
/// `None` for any other call (a partial match, `...`, a computed default, no
/// value), which [`crate::args`] does.
///
/// # Safety
/// `fun` is a live `CLOSXP` and `call` a live `LANGSXP`.
// R: match.c:matchArgs_NR
pub(super) unsafe fn match_pure_args(cx: &Cx, fun: Sexp, call: Sexp) -> Option<Vec<Sexp>> {
    let nil = cx.nil().sexp();
    let dots = crate::prims::state(cx).syms.dots;
    let mut names: Vec<Sexp> = Vec::with_capacity(MAX_ARGS);
    let mut defaults: Vec<Sexp> = Vec::with_capacity(MAX_ARGS);
    // SAFETY: the caller's contract: live pairlists, only read.
    unsafe {
        let mut f = fun.car();
        while f != nil {
            if names.len() == MAX_ARGS || f.typ() != LISTSXP || f.tag() == dots || names.contains(&f.tag()) {
                return None;
            }
            names.push(f.tag());
            defaults.push(f.car());
            f = f.cdr();
        }
        let mut given: Vec<Option<Sexp>> = vec![None; names.len()];
        let mut a = call.cdr();
        while a != nil {
            if a.typ() != LISTSXP {
                return None;
            }
            if a.tag() != nil {
                let k = names.iter().position(|&n| n == a.tag())?;
                if given[k].replace(a.car()).is_some() {
                    return None;
                }
            }
            a = a.cdr();
        }
        let mut a = call.cdr();
        while a != nil {
            if a.tag() == nil {
                let k = given.iter().position(Option::is_none)?;
                given[k] = Some(a.car());
            }
            a = a.cdr();
        }
        given.into_iter().zip(defaults).map(|(g, d)| g.or_else(|| crate::code::plain_scalar(d).then_some(d))).collect()
    }
}

/// Ultra-cheap 1-load pre-filter inlined into `args::apply` so non-bytecode,
/// debugged, or statically rejected closures (like `plain`, `defaults`,
/// `named`, `guard-dots`, `unlist`, `paste`, `binarytrees`) pay a single
/// 16-bit header load and never call `try_call` or chase `aux()`.
///
/// # Safety
/// `fun` is a live `CLOSXP`.
#[inline(always)]
pub(crate) unsafe fn may_be_native(fun: Sexp) -> bool {
    const BITS: u16 = extra::closure::DEBUG_BITS | extra::closure::NO_NATIVE | extra::closure::BYTECODE;
    // SAFETY: `fun` is a live closure.
    unsafe { fun.extra() & BITS == extra::closure::BYTECODE }
}

/// Fast-path hook called from `crate::args::apply` for a `CLOSXP`.
///
/// Returns `Ok(true)` if the closure ran natively and wrote its unboxed result
/// into `out_slot`; returns `Ok(false)` to fall through to `args::apply_with`.
///
/// # Safety
/// `fun` is a live `CLOSXP`, `call` is a live `LANGSXP` call, and `out_slot` is
/// a live empty value-stack slot of this isolate.
#[cold]
#[inline(never)]
pub(crate) unsafe fn try_call(
    cx: &mut Cx,
    act: &Act,
    out_slot: std::ptr::NonNull<Slot>,
    fun: Sexp,
    call: Sexp,
) -> RResult<bool> {
    let st = crate::prims::state(cx);
    let cfg = st.native_jit_cfg.get();
    if !cfg.closures || st.materialize.get() || st.frame_profile_active.get() || st.forced == Some(Profile::Eval) {
        return Ok(false);
    }
    // Respect `debug()`, `trace()`, `step()`, and `R_DISABLE_BYTECODE`.
    // Note: we intentionally check `DEBUG_BITS`, NOT `NO_INLINE`, because
    // `inline::site` sets `NO_INLINE` when we set `hdr.inline = 2` to bypass
    // the 12-deep recursive interpreter in favor of native Cranelift code.
    // SAFETY: `fun` is a live closure.
    if unsafe { fun.extra() & extra::closure::DEBUG_BITS != 0 }
        || cx.any_fun_trace()
        || act.root(crate::ir::R_ENV).bind(cx).rdebug()
        || st.jit.get().disable_bytecode
    {
        return Ok(false);
    }
    // Only compile closures that GNU R's JIT has already compiled to `Bc` (or forced `Bc`).
    // SAFETY: `fun` is a live closure; its 4th word is R_NilValue or its code object.
    let code = unsafe {
        if !crate::jit::compiled(fun) && st.forced != Some(Profile::Bc) {
            return Ok(false);
        }
        let c = fun.aux();
        if !crate::code::is_closure_code(cx, c, Profile::Bc, fun.car()) {
            return Ok(false);
        }
        c
    };

    // Fast 1-bit rejection check on `Header::marks` (keeps non-native closures
    // at ~0 overhead on `plain`, `defaults`, `named`, `env-fn`, `binarytrees`).
    // SAFETY: `code` is a live code object; element 0 is its blob with `Header`.
    let hdr = unsafe { (*(code.inline_data() as *const Sexp)).inline_data() as *mut crate::ir::Header };
    // SAFETY: `code` is a live code object.
    let marks = unsafe { (*hdr).marks };
    if marks & crate::ir::MARK_NATIVE_REJECT != 0 {
        // SAFETY: `fun` is a live closure sharing permanently rejected `code`.
        unsafe { fun.set_extra(fun.extra() | extra::closure::NO_NATIVE) };
        return Ok(false);
    }

    // SAFETY: `code` is a live code object; `hdr` points into its pinned blob.
    let stamp = unsafe { (*hdr).stamp };
    let hot_key = stamp ^ 0x517c_c1b7_2722_0a95;
    let tier1_rejected = marks & crate::ir::MARK_TIER1_REJECT != 0;
    // Fast O(1) contextual dispatch hit gated on `MARK_OPT_READY` (zero
    // `FeedbackVector` or second `prims::state` lookup on closures without an
    // opt-tier version, `#1299`).
    let tried_contextual = marks & crate::ir::MARK_OPT_READY != 0;
    let hot_count = if tried_contextual {
        // SAFETY: `fun`, `code`, `call`, `act`, and `out_slot` are live.
        match unsafe { super::opt_tier::try_call_contextual(cx, act, out_slot, fun, code, call, stamp, u32::MAX, cfg) }?
        {
            super::opt_tier::OptDispatch::Handled => return Ok(true),
            super::opt_tier::OptDispatch::RejectClosure if tier1_rejected => {
                // SAFETY: `fun` and `code` are live.
                unsafe { reject_closure_permanently(cx, fun, code, hot_key) };
                return Ok(false);
            }
            super::opt_tier::OptDispatch::Retry | super::opt_tier::OptDispatch::RejectClosure => {
                if tier1_rejected {
                    return Ok(false);
                }
            }
        }
        let st = crate::prims::state(cx);
        if marks & crate::ir::MARK_NATIVE_READY == 0 {
            if st.native_hot.is_rejected(hot_key) {
                return Ok(false);
            }
            let threshold = if cfg.eager { 1 } else { CLOSURE_THRESHOLD };
            let c = st.native_hot.bump(hot_key);
            if c < threshold {
                return Ok(false);
            }
            c
        } else {
            u32::MAX
        }
    } else if marks & crate::ir::MARK_NATIVE_READY == 0 {
        if st.native_hot.is_rejected(hot_key) {
            return Ok(false);
        }
        let threshold = if cfg.eager {
            1
        } else if tier1_rejected {
            super::opt_tier::OPT_CLOSURE_THRESHOLD
        } else {
            CLOSURE_THRESHOLD
        };
        let c = st.native_hot.bump(hot_key);
        if c < threshold {
            return Ok(false);
        }
        c
    } else {
        u32::MAX
    };

    // Out-of-line: evaluate scalar args, compile if needed, and run natively.
    // SAFETY: `fun`, `code`, and `call` are live; nothing has collected.
    unsafe {
        try_call_hot(
            cx,
            act,
            out_slot,
            fun,
            code,
            call,
            stamp,
            hot_key,
            hot_count,
            tried_contextual,
            tier1_rejected,
            cfg,
        )
    }
}

/// Stamp permanent static-rejection flags on `fun` and `code` so subsequent
/// calls skip `try_call` in a single 16-bit header load, and clear the entry
/// from `HotTable` so its slot stays free for active warmup counters.
#[inline]
unsafe fn reject_closure_permanently(cx: &Cx, fun: Sexp, code: Sexp, hot_key: u64) {
    // SAFETY: `fun` and `code` are live objects.
    unsafe {
        fun.set_extra(fun.extra() | extra::closure::NO_NATIVE);
        let hdr = (*(code.inline_data() as *const Sexp)).inline_data() as *mut crate::ir::Header;
        (*hdr).marks |= crate::ir::MARK_NATIVE_REJECT;
    }
    crate::prims::state(cx).native_hot.clear(hot_key);
}

/// Stamp `MARK_TIER1_REJECT` on `code` so subsequent calls skip Tier-1
/// analysis and only enter `try_call_hot` once `OPT_CLOSURE_THRESHOLD` is hit.
#[inline]
unsafe fn mark_tier1_rejected(code: Sexp) {
    // SAFETY: `code` is a live code object.
    unsafe {
        let hdr = (*(code.inline_data() as *const Sexp)).inline_data() as *mut crate::ir::Header;
        (*hdr).marks |= crate::ir::MARK_TIER1_REJECT;
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn try_call_hot(
    cx: &mut Cx,
    act: &Act,
    out_slot: std::ptr::NonNull<Slot>,
    fun: Sexp,
    code: Sexp,
    call: Sexp,
    stamp: u64,
    hot_key: u64,
    hot_count: u32,
    tried_contextual: bool,
    tier1_rejected: bool,
    cfg: super::Config,
) -> RResult<bool> {
    // Bail if a safepoint, finalizer, or interrupt is already pending.
    if cx.safepoint_pending() || cx.has_pending_interrupt() || cx.finalizers_pending() {
        return Ok(false);
    }
    let depth_avail = cx.expressions() - cx.eval_depth();
    if depth_avail <= 2 {
        return Ok(false);
    }

    // Fast path when Tier 1 already rejected this closure: go straight to G8
    // contextual opt-tier without re-running `code_can_ever_be_native` or
    // `analyze_closure` (keeps `profiler-shared` and `simple-internals` flat).
    if tier1_rejected {
        if tried_contextual || (!cfg.eager && hot_count < super::opt_tier::OPT_CLOSURE_THRESHOLD) {
            return Ok(false);
        }
        // SAFETY: `fun`, `code`, `call`, `act`, and `out_slot` are live.
        return match unsafe {
            super::opt_tier::try_call_contextual(cx, act, out_slot, fun, code, call, stamp, hot_count, cfg)
        }? {
            super::opt_tier::OptDispatch::Handled => Ok(true),
            super::opt_tier::OptDispatch::Retry => Ok(false),
            super::opt_tier::OptDispatch::RejectClosure => {
                // SAFETY: `fun` and `code` are live.
                unsafe { reject_closure_permanently(cx, fun, code, hot_key) };
                Ok(false)
            }
        };
    }

    // 0. Check static formals & body eligibility BEFORE checking call-site
    // arguments or initializing `Engine`. If pure Tier 1 declines, try the G8
    // contextual optimizing tier (`#1299`) BEFORE permanently marking `NO_NATIVE`!
    // SAFETY: `fun` and `code` are live objects.
    if !unsafe { code_can_ever_be_native(cx, fun, code) } {
        // SAFETY: `fun` and `code` are live.
        if unsafe { super::opt_tier::code_can_ever_be_opt(cx, fun, code) } {
            // SAFETY: `code` is live; skip Tier 1 on all future calls.
            unsafe { mark_tier1_rejected(code) };
            if !cfg.eager && hot_count < super::opt_tier::OPT_CLOSURE_THRESHOLD {
                return Ok(false);
            }
            // SAFETY: `fun`, `code`, `call`, `act`, and `out_slot` are live.
            return match unsafe {
                super::opt_tier::try_call_contextual(cx, act, out_slot, fun, code, call, stamp, hot_count, cfg)
            }? {
                super::opt_tier::OptDispatch::Handled => Ok(true),
                super::opt_tier::OptDispatch::Retry => Ok(false),
                super::opt_tier::OptDispatch::RejectClosure => {
                    // SAFETY: `fun` and `code` are live.
                    unsafe { reject_closure_permanently(cx, fun, code, hot_key) };
                    Ok(false)
                }
            };
        }
        // SAFETY: `fun` and `code` are live; set static reject marks on both.
        unsafe { reject_closure_permanently(cx, fun, code, hot_key) };
        return Ok(false);
    }

    // 1. Check positional argument count matches formals (1..=MAX_ARGS, no named/missing args).
    let nil = cx.nil().sexp();
    let mut nargs = 0usize;
    let mut arg_exprs = [Sexp::NULL; MAX_ARGS];
    // SAFETY: `fun.car()` is formals pairlist; `call.cdr()` is actuals pairlist.
    let pure_arity_ok = unsafe {
        let mut f = fun.car();
        let mut a = call.cdr();
        let mut ok = true;
        while f != nil && a != nil {
            if nargs == MAX_ARGS || f.typ() != LISTSXP || a.typ() != LISTSXP || a.tag() != nil {
                ok = false;
                break;
            }
            if f.tag() == crate::prims::state(cx).syms.dots {
                ok = false;
                break;
            }
            arg_exprs[nargs] = a.car();
            nargs += 1;
            f = f.cdr();
            a = a.cdr();
        }
        ok && f == nil && a == nil && nargs > 0
    };
    if !pure_arity_ok {
        // Named args, defaults, or 0-arg closures: delegate to contextual opt tier!
        if tried_contextual
            || (!cfg.eager && hot_count < super::opt_tier::OPT_CLOSURE_THRESHOLD)
            || crate::prims::state(cx).feedback.is_opt_exhausted(stamp)
        {
            return Ok(false);
        }
        // SAFETY: `fun`, `code`, `call`, `act`, and `out_slot` are live.
        return Ok(unsafe {
            super::opt_tier::try_call_contextual(cx, act, out_slot, fun, code, call, stamp, hot_count, cfg)
        }? == super::opt_tier::OptDispatch::Handled);
    }

    // 2. Purely evaluate each actual argument in `act.rho()` without allocating.
    let mut arg_types = [JType::Real; MAX_ARGS];
    let mut arg_vals = [0u64; MAX_ARGS];
    let rho = act.rho();
    for k in 0..nargs {
        // SAFETY: `arg_exprs[k]` is a live expression in `call`, `rho` is rooted.
        let Some((ty, raw)) = (unsafe { eval_pure_scalar_arg(cx, arg_exprs[k], rho) }) else {
            // Non-scalar arg: `eval_pure_opt_arg` only accepts `STRSXP` / `SYMSXP`
            // beyond what `eval_pure_scalar_arg` already handles. Skip contextual
            // dispatch immediately for compound expressions (e.g. `id(nchar(v))`),
            // cold closures, already-tried calls, or miss-exhausted closures.
            // SAFETY: `arg_exprs[k]` is a live argument expression.
            let expr_ty = unsafe { arg_exprs[k].typ() };
            if tried_contextual
                || !matches!(expr_ty, STRSXP | SYMSXP)
                || (!cfg.eager && hot_count < super::opt_tier::OPT_CLOSURE_THRESHOLD)
                || crate::prims::state(cx).feedback.is_opt_exhausted(stamp)
            {
                return Ok(false);
            }
            // SAFETY: `fun`, `code`, `call`, `act`, and `out_slot` are live.
            return Ok(unsafe {
                super::opt_tier::try_call_contextual(cx, act, out_slot, fun, code, call, stamp, hot_count, cfg)
            }? == super::opt_tier::OptDispatch::Handled);
        };
        arg_types[k] = ty;
        arg_vals[k] = raw;
    }

    let key = ClosureKey { stamp, nargs: nargs as u8, arg_types, policy: cx.numeric_policy() };
    // Check existing engine cache (if `Engine` is already initialized) BEFORE
    // lazily allocating `JITModule`!
    let need_compile = if let Some(eng) = cx.ext::<super::Engine>() {
        let inner = eng.inner.borrow();
        match inner.closures.get(&key) {
            Some(ClosureEntry::Rejected | ClosureEntry::ApplyRejected) => {
                drop(inner);
                if tried_contextual || (!cfg.eager && hot_count < super::opt_tier::OPT_CLOSURE_THRESHOLD) {
                    return Ok(false);
                }
                // SAFETY: `fun`, `code`, `call`, `act`, and `out_slot` are live.
                return match unsafe {
                    super::opt_tier::try_call_contextual(cx, act, out_slot, fun, code, call, stamp, hot_count, cfg)
                }? {
                    super::opt_tier::OptDispatch::Handled => Ok(true),
                    super::opt_tier::OptDispatch::Retry => Ok(false),
                    super::opt_tier::OptDispatch::RejectClosure => {
                        // SAFETY: `fun` and `code` are live; both Tier 1 and opt tier rejected.
                        unsafe { reject_closure_permanently(cx, fun, code, hot_key) };
                        Ok(false)
                    }
                };
            }
            Some(ClosureEntry::Compiled(cc)) => cc.watched != cx.watched_changes(),
            None => true,
        }
    } else {
        true
    };

    if need_compile {
        // Analyze BEFORE calling `ensure_engine(cx)` so rejected closures
        // NEVER allocate a Cranelift `JITModule` (keeps `binarytrees.R` RSS flat!).
        let t_analyze = super::jit_now();
        // SAFETY: `code` and `fun` are live objects.
        let plan = match unsafe { analyze_closure(cx, fun, code, nargs, &arg_types, true, 0) } {
            Ok(p) => p,
            Err(reason) => {
                let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
                if let Some(eng) = cx.ext::<super::Engine>() {
                    eng.inner.borrow_mut().closures.insert(key, ClosureEntry::Rejected);
                }
                // Try G8 contextual opt tier before permanently rejecting!
                // SAFETY: `fun` and `code` are live.
                if unsafe { super::opt_tier::code_can_ever_be_opt(cx, fun, code) } {
                    // SAFETY: `code` is live; never re-run Tier-1 `analyze_closure`.
                    unsafe { mark_tier1_rejected(code) };
                    if !cfg.eager && hot_count < super::opt_tier::OPT_CLOSURE_THRESHOLD {
                        return Ok(false);
                    }
                    // SAFETY: `fun`, `code`, `call`, `act`, and `out_slot` are live.
                    match unsafe {
                        super::opt_tier::try_call_contextual(cx, act, out_slot, fun, code, call, stamp, hot_count, cfg)
                    }? {
                        super::opt_tier::OptDispatch::Handled => return Ok(true),
                        super::opt_tier::OptDispatch::Retry => return Ok(false),
                        super::opt_tier::OptDispatch::RejectClosure => {}
                    }
                }
                super::record_closure_reject(cx, reason, analyze_ns);
                // SAFETY: `fun` and `code` are live; stamp both `NO_NATIVE` and `MARK_NATIVE_REJECT`.
                unsafe { reject_closure_permanently(cx, fun, code, hot_key) };
                if cfg.trace {
                    eprintln!("robigo-jit: reject closure stamp={stamp} reason={}", reason.name());
                }
                return Ok(false);
            }
        };
        let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
        // S9: Dynamic enclosure operator shadow is a retryable fallback (do not
        // permanently mark `MARK_NATIVE_REJECT` or `ClosureEntry::Rejected`).
        // SAFETY: `fun.tag()` is `fun`'s live enclosure; `guard_syms` are immortal symbols.
        let cloenv = unsafe { fun.tag() };
        // SAFETY: `cloenv` is live.
        if !unsafe { closure_guards_ok(cx, cloenv, &plan.guard_syms, &plan.free_scalars, &plan.sub_callee_guards) } {
            return Ok(false);
        }
        ensure_engine(cx);
        let outcome = {
            let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
            let mut inner = eng.inner.borrow_mut();
            inner.stats.analyze_ns += analyze_ns;
            if inner.prepare_for_compile(cx) == super::engine::PrepareOutcome::Deferred {
                None
            } else {
                // SAFETY: `code` is a live code object; top-level compile after `prepare_for_compile`.
                let compiled =
                    unsafe { compile_closure_in_active_gen(&mut inner, cx, fun, code, Some(call), &plan, cfg) };
                match compiled {
                    Some(cc) => {
                        inner.stats.closures_compiled += 1;
                        // Mark `Header::inline = 2 (NO)` and `MARK_NATIVE_READY` so future
                        // calls skip `inline::site` and `HotTable` and enter native code directly!
                        // SAFETY: `code` is a live code object; element 0 is its blob with `Header`.
                        unsafe {
                            let hdr = (*(code.inline_data() as *const Sexp)).inline_data() as *mut crate::ir::Header;
                            (*hdr).inline = 2;
                            (*hdr).marks |= crate::ir::MARK_NATIVE_READY;
                        }
                        if cfg.trace {
                            eprintln!(
                                "robigo-jit: compiled closure stamp={stamp} nargs={nargs} args={:?} ret={:?} self_rec={}",
                                &arg_types[..nargs],
                                cc.ret_ty,
                                cc.self_sym.is_some()
                            );
                        }
                        inner.closures.insert(key.clone(), ClosureEntry::Compiled(cc));
                        Some(true)
                    }
                    None => {
                        inner.closures.insert(key.clone(), ClosureEntry::Rejected);
                        if cfg.trace {
                            eprintln!("robigo-jit: codegen rejected closure stamp={stamp}");
                        }
                        Some(false)
                    }
                }
            }
        };
        match outcome {
            Some(true) => {}
            Some(false) => {
                super::record_closure_reject(cx, super::RejectReason::CodegenFailed, 0);
                crate::prims::state(cx).native_hot.reject(hot_key);
                return Ok(false);
            }
            None => return Ok(false),
        }
    }

    // 3. Validate self-recursion & operator bindings and invoke native closure!
    // SAFETY invariant (`#1332`): a live entry in `inner.closures` guarantees
    // its generation is active-or-sealed (never retired); nothing between this
    // fetch and `ActiveNativeGuard::push` below may allocate, run a safepoint,
    // or trigger compilation.
    let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
    let (gen_id, code_ptr, meta_idx, ret_ty, lgl_fresh, self_sym, guards_ok) = {
        let inner = eng.inner.borrow();
        let Some(ClosureEntry::Compiled(cc)) = inner.closures.get(&key) else {
            return Ok(false);
        };
        // SAFETY: `fun.tag()` is `fun`'s live enclosure; `guard_syms` are immortal symbols.
        let cloenv = unsafe { fun.tag() };
        // SAFETY: `cloenv` is live.
        let ok = unsafe { closure_guards_ok(cx, cloenv, &cc.guard_syms, &cc.free_scalars, &cc.sub_callees) };
        (cc.gen_id, cc.code_ptr, cc.meta_idx, cc.ret_ty, cc.lgl_fresh, cc.self_sym, ok)
    };
    if !guards_ok {
        return Ok(false);
    }

    if let Some(sym) = self_sym {
        // Verify `sym` in `fun`'s enclosure (`fun.tag()`) still resolves to `fun`!
        // SAFETY: `sym` is immortal, `fun.tag()` is the closure's live CLOENV.
        if unsafe { cx.fun_lookup_raw(sym, fun.tag()) } != Some(fun) {
            return Ok(false);
        }
    }

    let initial_depth = depth_avail.min(MAX_NATIVE_DEPTH);
    let cx_ref: &Cx = cx;
    let mut jctx = JitCtx {
        evalcount: 0,
        cx: std::ptr::from_ref(&cx_ref).cast(),
        poll_ptr: cx.poll_word_ptr(),
        bc_evalcount: cx.bc_evalcount().get(),
        depth_budget: initial_depth,
        deopt_pc: u32::MAX,
        status: STATUS_OK,
        visible: VIS_KEEP,
        no_inplace: u8::from(cx.no_inplace()),
        op_lost: 0,
        slice_out: [0; 3],
    };

    // SAFETY: `code_ptr` is finalized Cranelift code matching `ClosureFn`;
    // `active_frame` lives on this stack frame for the duration of `_guard`.
    let raw_res = {
        let head = &crate::prims::state(cx_ref).active_native;
        let active_frame = crate::framestate::ActiveNativeFrame {
            prev: head.get(),
            meta_idx,
            kind: crate::framestate::NativeCodeKind::Closure,
            code_stamp: stamp,
            entry_pc: code_ptr as usize,
            initial_depth,
            depth_budget_ptr: std::ptr::addr_of!(jctx.depth_budget),
            deopt_pc_ptr: std::ptr::addr_of!(jctx.deopt_pc),
        };
        // SAFETY: `active_frame` lives on this stack frame for the duration of `_guard`.
        let _guard = unsafe { crate::framestate::ActiveNativeGuard::push(head, &active_frame) };
        // SAFETY: `code_ptr` is finalized Cranelift code matching `ClosureFn`.
        let res = unsafe { code_ptr(&mut jctx, arg_vals[0], arg_vals[1], arg_vals[2], arg_vals[3]) };
        if cx_ref.prof_due() {
            crate::prof::serve_native_prof_due(cx_ref);
        }
        res
    };

    if let Some(eng) = cx.ext::<super::Engine>() {
        let mut inner = eng.inner.borrow_mut();
        if gen_id != inner.active_gen_id() {
            inner.touch_gen(gen_id);
        }
        inner.stats.closure_entries += 1;
        if jctx.status != STATUS_OK {
            inner.stats.closure_bails += 1;
            if cfg.trace {
                eprintln!("robigo-jit: bail closure stamp={stamp}");
            }
            return Ok(false);
        }
    } else if jctx.status != STATUS_OK {
        return Ok(false);
    }

    // Commit `bc_evalcount`, `R_Visible`, and unboxed return value.
    cx.bc_evalcount().set(jctx.bc_evalcount);
    match jctx.visible {
        VIS_TRUE => cx.set_visible(true),
        VIS_FALSE => cx.set_visible(false),
        _ => {}
    }
    let slot = match ret_ty {
        JType::Real => Slot::real(f64::from_bits(raw_res)),
        JType::Int => Slot::int(raw_res as u32 as i32),
        JType::Lgl => {
            let v = raw_res as u32 as i32;
            if lgl_fresh { Slot::logical_fresh(v) } else { Slot::logical(v) }
        }
        _ => return Ok(false),
    };
    // SAFETY: unboxed scalar slot into caller's empty `out_slot`.
    unsafe { out_slot.write(slot) };
    Ok(true)
}

pub(crate) struct ResolvedApplyClosure {
    pub(crate) code_ptr: ClosureFn,
    pub(crate) meta_idx: u32,
    pub(crate) code_stamp: u64,
    pub(crate) ret_ty: JType,
    pub(crate) lgl_fresh: bool,
    pub(crate) fresh_result: bool,
    pub(crate) fresh_or_arg: bool,
    pub(crate) eval_ticks: i32,
}

/// Resolve (compiling if hot and not yet compiled) a pure scalar closure for
/// `lapply` / `vapply`. Supports both `Profile::Bc` and `Profile::Eval` pure
/// scalar closures (closures created inside an uncompiled function frame are
/// skipped by GNU R's `R_CheckJIT` and stay in `Profile::Eval`).
///
/// Rejection and hotness are scoped to the apply entry path and keyed by
/// `(stamp, nargs, arg_types)` so direct-call rejections (`MARK_NATIVE_REJECT`
/// / `ClosureEntry::Rejected`) never disqualify eligible apply closures and
/// type-dependent failures stay on their specialization key.
///
/// # Safety
/// `fun` is a live `CLOSXP` of this isolate; `1 <= nargs <= MAX_ARGS`.
#[inline(never)]
pub(crate) unsafe fn resolve_apply_closure(
    cx: &mut Cx,
    fun: Sexp,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
) -> Option<ResolvedApplyClosure> {
    let st = crate::prims::state(cx);
    let cfg = st.native_jit_cfg.get();
    if !cfg.closures
        || st.materialize.get()
        || st.frame_profile_active.get()
        || st.forced == Some(Profile::Eval)
        || st.jit.get().disable_bytecode
    {
        return None;
    }
    // SAFETY: `fun` is a live closure.
    if unsafe { fun.extra() & extra::closure::DEBUG_BITS != 0 } || cx.any_fun_trace() {
        return None;
    }
    // SAFETY: `fun` is a live closure.
    let (code, is_bc) = unsafe {
        let c = fun.aux();
        if crate::code::is_closure_code(cx, c, Profile::Bc, fun.car()) {
            (c, true)
        } else if crate::code::is_closure_code(cx, c, Profile::Eval, fun.car()) {
            (c, false)
        } else {
            return None;
        }
    };
    // SAFETY: `code` is a live code object; element 0 is its pinned blob with `Header`.
    let hdr = unsafe { (*(code.inline_data() as *const Sexp)).inline_data() as *const crate::ir::Header };
    // SAFETY: `hdr` points to `code`'s live `Header`.
    let stamp = unsafe { (*hdr).stamp };
    let key = ClosureKey { stamp, nargs: nargs as u8, arg_types: *arg_types, policy: cx.numeric_policy() };
    let mut apply_hot_key = stamp ^ 0x9e37_79b9_7f4a_7c15 ^ ((nargs as u64) << 48);
    for (k, &ty) in arg_types.iter().take(nargs).enumerate() {
        apply_hot_key ^= (ty as u64).wrapping_mul(0x517c_c1b7_2722_0a95).rotate_left((k * 13) as u32);
    }

    // Check existing specialization cache first (ignores direct-call `Rejected`).
    let need_compile = if let Some(eng) = cx.ext::<super::Engine>() {
        let inner = eng.inner.borrow();
        match inner.closures.get(&key) {
            Some(ClosureEntry::ApplyRejected) => return None,
            Some(ClosureEntry::Compiled(cc)) => cc.watched != cx.watched_changes(),
            Some(ClosureEntry::Rejected) | None => true,
        }
    } else {
        true
    };

    if need_compile {
        if st.native_hot.is_rejected(apply_hot_key) {
            return None;
        }
        let threshold = if cfg.eager { 1 } else { CLOSURE_THRESHOLD };
        if st.native_hot.bump(apply_hot_key) < threshold {
            return None;
        }
    }
    if cx.safepoint_pending() || cx.has_pending_interrupt() || cx.finalizers_pending() {
        return None;
    }
    if cx.expressions() - cx.eval_depth() <= 2 {
        return None;
    }

    if need_compile {
        if is_bc {
            let t_analyze = super::jit_now();
            // SAFETY: `fun` and `code` are live objects.
            let plan = match unsafe { analyze_closure(cx, fun, code, nargs, arg_types, false, 0) } {
                Ok(p) => p,
                Err(reason) => {
                    let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
                    if let Some(eng) = cx.ext::<super::Engine>() {
                        eng.inner.borrow_mut().closures.insert(key, ClosureEntry::ApplyRejected);
                    }
                    super::record_closure_reject(cx, reason, analyze_ns);
                    crate::prims::state(cx).native_hot.reject(apply_hot_key);
                    return None;
                }
            };
            let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
            // SAFETY: `fun.tag()` is `fun`'s live enclosure.
            let cloenv = unsafe { fun.tag() };
            // SAFETY: `cloenv` is live.
            if !unsafe { closure_guards_ok(cx, cloenv, &plan.guard_syms, &plan.free_scalars, &plan.sub_callee_guards) }
            {
                return None;
            }
            ensure_engine(cx);
            let outcome = {
                let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
                let mut inner = eng.inner.borrow_mut();
                inner.stats.analyze_ns += analyze_ns;
                if inner.prepare_for_compile(cx) == super::engine::PrepareOutcome::Deferred {
                    None
                } else if let Some(cc) =
                    // SAFETY: `code` is live; top-level compile after `prepare_for_compile`.
                    unsafe { compile_closure_in_active_gen(&mut inner, cx, fun, code, None, &plan, cfg) }
                {
                    inner.stats.closures_compiled += 1;
                    if cfg.trace {
                        eprintln!(
                            "robigo-jit: compiled apply closure stamp={stamp} nargs={nargs} args={:?} ret={:?}",
                            &arg_types[..nargs],
                            cc.ret_ty
                        );
                    }
                    inner.closures.insert(key.clone(), ClosureEntry::Compiled(cc));
                    Some(true)
                } else {
                    inner.closures.insert(key.clone(), ClosureEntry::ApplyRejected);
                    Some(false)
                }
            };
            match outcome {
                Some(true) => {}
                Some(false) => {
                    super::record_closure_reject(cx, super::RejectReason::CodegenFailed, 0);
                    crate::prims::state(cx).native_hot.reject(apply_hot_key);
                    return None;
                }
                None => return None,
            }
        } else {
            let t_analyze = super::jit_now();
            // SAFETY: `fun` is a live closure.
            let (expr, guard_syms, eval_ticks, eval_depth_req) =
                match unsafe { analyze_ast_apply_closure(cx, fun, nargs, arg_types) } {
                    Ok(v) => v,
                    Err(reason) => {
                        let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
                        if let Some(eng) = cx.ext::<super::Engine>() {
                            eng.inner.borrow_mut().closures.insert(key, ClosureEntry::ApplyRejected);
                        }
                        super::record_closure_reject(cx, reason, analyze_ns);
                        crate::prims::state(cx).native_hot.reject(apply_hot_key);
                        return None;
                    }
                };
            let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
            // SAFETY: `fun.tag()` is `fun`'s live enclosure.
            let cloenv = unsafe { fun.tag() };
            // SAFETY: `cloenv` is live.
            if !unsafe { closure_guards_ok(cx, cloenv, &guard_syms, &[], &[]) } {
                return None;
            }
            ensure_engine(cx);
            let outcome = {
                let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
                let mut inner = eng.inner.borrow_mut();
                inner.stats.analyze_ns += analyze_ns;
                if inner.prepare_for_compile(cx) == super::engine::PrepareOutcome::Deferred {
                    None
                } else if let Some(cc) = compile_ast_apply_closure(
                    &mut inner,
                    cx,
                    fun,
                    stamp,
                    &expr,
                    nargs,
                    arg_types,
                    guard_syms,
                    eval_ticks,
                    eval_depth_req,
                    cfg,
                ) {
                    inner.stats.closures_compiled += 1;
                    if cfg.trace {
                        eprintln!(
                            "robigo-jit: compiled eval-apply closure stamp={stamp} nargs={nargs} args={:?} ret={:?}",
                            &arg_types[..nargs],
                            cc.ret_ty
                        );
                    }
                    inner.closures.insert(key.clone(), ClosureEntry::Compiled(cc));
                    Some(true)
                } else {
                    inner.closures.insert(key.clone(), ClosureEntry::ApplyRejected);
                    Some(false)
                }
            };
            match outcome {
                Some(true) => {}
                Some(false) => {
                    super::record_closure_reject(cx, super::RejectReason::CodegenFailed, 0);
                    crate::prims::state(cx).native_hot.reject(apply_hot_key);
                    return None;
                }
                None => return None,
            }
        }
    }

    let eng = cx.ext::<super::Engine>().expect("robigo: native JIT engine");
    let (
        code_ptr,
        meta_idx,
        code_stamp,
        ret_ty,
        lgl_fresh,
        fresh_result,
        fresh_or_arg,
        eval_ticks,
        eval_depth_req,
        self_sym,
        guards_ok,
    ) = {
        let inner = eng.inner.borrow();
        let Some(ClosureEntry::Compiled(cc)) = inner.closures.get(&key) else {
            return None;
        };
        // SAFETY: `fun.tag()` is `fun`'s live enclosure.
        let cloenv = unsafe { fun.tag() };
        // SAFETY: `cloenv` is live.
        let ok = unsafe { closure_guards_ok(cx, cloenv, &cc.guard_syms, &cc.free_scalars, &cc.sub_callees) };
        (
            cc.code_ptr,
            cc.meta_idx,
            cc.code_stamp,
            cc.ret_ty,
            cc.lgl_fresh,
            cc.fresh_result,
            cc.fresh_or_arg,
            cc.eval_ticks,
            cc.eval_depth_req,
            cc.self_sym,
            ok,
        )
    };
    if !guards_ok || cx.eval_depth().saturating_add(eval_depth_req).saturating_add(4) > cx.expressions() {
        return None;
    }
    if let Some(sym) = self_sym {
        // SAFETY: `sym` is immortal, `fun.tag()` is the closure's live enclosure.
        if unsafe { cx.fun_lookup_raw(sym, fun.tag()) } != Some(fun) {
            return None;
        }
    }
    Some(ResolvedApplyClosure {
        code_ptr,
        meta_idx,
        code_stamp,
        ret_ty,
        lgl_fresh,
        fresh_result,
        fresh_or_arg,
        eval_ticks,
    })
}

pub(crate) fn record_apply_stats(cx: &Cx, entries: u64, bails: u64) {
    if let Some(eng) = cx.ext::<super::Engine>() {
        let mut inner = eng.inner.borrow_mut();
        inner.stats.closure_entries += entries;
        inner.stats.closure_bails += bails;
    }
}

/// Fast-path hook called from `crate::apply::force_and_call_indexed` (`lapply`
/// and `vapply`) for a pure scalar closure with already-extracted unboxed
/// arguments `(arg_types[..nargs], arg_vals[..nargs])`.
///
/// Unless `fresh_args` (the arguments are new objects), falls back if the closure can
/// forward an existing input object unchanged (preserving `tracemem` / object
/// identity).
///
/// # Safety
/// `fun` is a live `CLOSXP` of this isolate; `1 <= nargs <= MAX_ARGS`.
#[inline(never)]
pub(crate) unsafe fn try_call_apply_scalars(
    cx: &mut Cx,
    fun: Sexp,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
    arg_vals: &[u64; MAX_ARGS],
    fresh_args: bool,
) -> Option<(JType, u64, i32, bool)> {
    // SAFETY: caller guarantees `fun` is live and `1 <= nargs <= MAX_ARGS`.
    let resolved = unsafe { resolve_apply_closure(cx, fun, nargs, arg_types) }?;
    if !matches!(resolved.ret_ty, JType::Real | JType::Int | JType::Lgl) {
        return None;
    }
    if !(resolved.fresh_result || fresh_args && resolved.fresh_or_arg) {
        return None;
    }
    if cx.evalcount().get() + 4 + resolved.eval_ticks > 1000 {
        return None;
    }
    let depth_avail = cx.expressions() - cx.eval_depth();
    let initial_depth = depth_avail.min(MAX_NATIVE_DEPTH);
    let cx_ref: &Cx = cx;
    let mut jctx = JitCtx {
        evalcount: 0,
        cx: std::ptr::from_ref(&cx_ref).cast(),
        poll_ptr: cx.poll_word_ptr(),
        bc_evalcount: cx.bc_evalcount().get(),
        depth_budget: initial_depth,
        deopt_pc: u32::MAX,
        status: STATUS_OK,
        visible: VIS_KEEP,
        no_inplace: u8::from(cx.no_inplace()),
        op_lost: 0,
        slice_out: [0; 3],
    };
    // SAFETY: `resolved.code_ptr` is finalized Cranelift code matching `ClosureFn`;
    // `active_frame` stays pinned on this stack frame while `_guard` is alive.
    let raw_res = {
        let head = &crate::prims::state(cx_ref).active_native;
        let active_frame = crate::framestate::ActiveNativeFrame {
            prev: head.get(),
            meta_idx: resolved.meta_idx,
            kind: crate::framestate::NativeCodeKind::Closure,
            code_stamp: resolved.code_stamp,
            entry_pc: resolved.code_ptr as usize,
            initial_depth,
            depth_budget_ptr: std::ptr::addr_of!(jctx.depth_budget),
            deopt_pc_ptr: std::ptr::addr_of!(jctx.deopt_pc),
        };
        // SAFETY: `active_frame` stays pinned on this stack frame while `_guard` is alive.
        let _guard = unsafe { crate::framestate::ActiveNativeGuard::push(head, &active_frame) };
        // SAFETY: `resolved.code_ptr` is finalized Cranelift code matching `ClosureFn`.
        let res = unsafe { (resolved.code_ptr)(&mut jctx, arg_vals[0], arg_vals[1], arg_vals[2], arg_vals[3]) };
        if cx_ref.prof_due() {
            crate::prof::serve_native_prof_due(cx_ref);
        }
        res
    };
    if jctx.status != STATUS_OK {
        record_apply_stats(cx, 1, 1);
        return None;
    }
    record_apply_stats(cx, 1, 0);
    cx.bc_evalcount().set(jctx.bc_evalcount);
    match jctx.visible {
        VIS_TRUE => cx.set_visible(true),
        VIS_FALSE => cx.set_visible(false),
        _ => {}
    }
    Some((resolved.ret_ty, raw_res, resolved.eval_ticks, resolved.lgl_fresh))
}

/// PCs reachable after checking base bindings on entry. A BaseGuard can
/// only fall through, so its EvalConst fallback is normally dead. Other
/// branches to the same PC still count.
///
/// # Safety
/// The code object behind `v` must be live and unmoved.
unsafe fn native_reachable(v: &View) -> Vec<bool> {
    let mut reachable = vec![false; v.nins];
    if v.nins > 0 {
        let mut stack = vec![0usize];
        reachable[0] = true;
        while let Some(pc) = stack.pop() {
            // SAFETY: `pc < v.nins`.
            let ins = unsafe { v.at(pc) };
            let mut add = |tgt: usize| {
                if tgt < v.nins && !reachable[tgt] {
                    reachable[tgt] = true;
                    stack.push(tgt);
                }
            };
            match ins.op {
                Op::Jmp | Op::BackJmp => add(ins.target()),
                Op::BrFalse | Op::AndOr1 => {
                    add(pc + 1);
                    add(ins.target());
                }
                Op::BaseGuard => add(pc + 1),
                Op::Ret | Op::Return => {}
                _ => add(pc + 1),
            }
        }
    }
    reachable
}

/// Whether every reachable `GetVar` of a frame slot reads a variable that is
/// an argument or assigned on every path there: otherwise the read may find
/// the variable of an enclosing frame, or none.
///
/// # Safety
/// `v` views a live code object, unmoved during the scan, whose reachable
/// `GetVar` and `SetVar` name slots `<= nslots`.
unsafe fn slots_assigned(v: &View, nargs: usize, nslots: usize) -> bool {
    if nslots > 64 {
        return false;
    }
    let args = (1u64 << nargs) - 1;
    // the slots assigned on every path to an instruction found so far
    let mut at: Vec<Option<u64>> = vec![None; v.nins];
    at[0] = Some(args);
    let mut work = vec![0usize];
    while let Some(pc) = work.pop() {
        // SAFETY: `pc < v.nins`.
        let ins = unsafe { v.at(pc) };
        let mut set = at[pc].expect("robigo: a visited instruction");
        if ins.op == Op::SetVar && ins.f != 0 {
            set |= 1 << (ins.f - 1);
        }
        let mut go = |tgt: usize| {
            if tgt < v.nins {
                let new = at[tgt].map_or(set, |old| old & set);
                if at[tgt] != Some(new) {
                    at[tgt] = Some(new);
                    work.push(tgt);
                }
            }
        };
        match ins.op {
            Op::Jmp | Op::BackJmp => go(ins.target()),
            Op::BrFalse | Op::AndOr1 => {
                go(pc + 1);
                go(ins.target());
            }
            Op::Ret | Op::Return => {}
            _ => go(pc + 1),
        }
    }
    (0..v.nins).all(|pc| {
        // SAFETY: `pc < v.nins`.
        let ins = unsafe { v.at(pc) };
        ins.op != Op::GetVar || ins.f == 0 || at[pc].is_none_or(|set| set & (1 << (ins.f - 1)) != 0)
    })
}

/// Quick static structural scan: true iff `fun`/`code` has 1..=MAX_ARGS
/// non-dots formals, only ops Tier 1 closures support, and at least one
/// `Op::Call` or `Op::BackJmp`. Runs BEFORE `ensure_engine` so ineligible
/// closures (`unlist`, `paste`, `paste0`, `area`, `make`, `check`, ...) are
/// permanently marked `MARK_NATIVE_REJECT` without allocating a `JITModule`.
///
/// # Safety
/// `fun` is a live closure and `code` is its live code object.
unsafe fn code_can_ever_be_native(cx: &Cx, fun: Sexp, code: Sexp) -> bool {
    let nil = cx.nil().sexp();
    let dots = crate::prims::state(cx).syms.dots;
    // SAFETY: `fun.car()` is the formals pairlist.
    unsafe {
        let mut f = fun.car();
        let mut nf = 0usize;
        while f != nil {
            if nf == MAX_ARGS || f.typ() != LISTSXP || f.tag() == dots {
                return false;
            }
            nf += 1;
            f = f.cdr();
        }
        if nf == 0 {
            return false;
        }
    }
    // SAFETY: `code` is a live code object.
    let v = unsafe { View::of(code) };
    if v.profile != Profile::Bc || v.nregs > 32 || v.nins > 128 {
        return false;
    }
    let mut has_call_or_loop = false;
    // Keep the common unguarded scan allocation-free.
    let mut reachable: Option<Vec<bool>> = None;
    for pc in 0..v.nins {
        if reachable.as_ref().is_some_and(|live| !live[pc]) {
            continue;
        }
        // SAFETY: `pc < v.nins`.
        let ins = unsafe { v.at(pc) };
        match ins.op {
            Op::Call | Op::BackJmp => has_call_or_loop = true,
            Op::BaseGuard => {
                // SAFETY: the code object is live and unmoved during the scan.
                reachable.get_or_insert_with(|| unsafe { native_reachable(&v) });
            }
            Op::LdScalar
            | Op::LdConst
            | Op::GetVar
            | Op::SetVar
            | Op::GetFun
            | Op::Arith
            | Op::Arith1
            | Op::CallBuiltin
            | Op::Math1
            | Op::Relop
            | Op::Not
            | Op::Logic
            | Op::AndOr1
            | Op::AndOr2
            | Op::BrFalse
            | Op::Jmp
            | Op::Move
            | Op::Clear
            | Op::ClearRange
            | Op::SetVis
            | Op::Nop
            | Op::Ret
            | Op::Return => {}
            // Pre-argument primitive trace check (`emit_prim_trace`): a no-op
            // because `try_call_native` guards `!cx.any_fun_trace()` on entry.
            Op::SpecialFn if ins.a == crate::ir::NO_REG => {}
            _ => return false,
        }
    }
    has_call_or_loop
}

pub(super) unsafe fn eval_pure_scalar_arg_with_prov(cx: &Cx, expr: Sexp, rho: Sexp) -> Option<(JType, u64, bool)> {
    // SAFETY: `expr` and `rho` are live; nothing collects.
    unsafe {
        if crate::code::plain_scalar(expr) {
            let d = expr.inline_data();
            return match expr.typ() {
                REALSXP => Some((JType::Real, (*(d as *const f64)).to_bits(), false)),
                INTSXP => Some((JType::Int, (*(d as *const i32)) as u32 as u64, false)),
                LGLSXP => {
                    let v = *(d as *const i32);
                    let fresh = expr != cx.logical_value(v).sexp();
                    Some((JType::Lgl, v as u32 as u64, fresh))
                }
                _ => None,
            };
        }
        let slot = match expr.typ() {
            SYMSXP => crate::early::symbol(cx, expr, rho)?,
            LANGSXP => crate::code::cached(cx, expr.aux(), Profile::Bc).and_then(|c| crate::early::run(cx, c, rho))?,
            _ => return None,
        };
        slot_to_jtype_raw_with_prov(cx, slot)
    }
}

pub(super) unsafe fn eval_pure_scalar_arg(cx: &Cx, expr: Sexp, rho: Sexp) -> Option<(JType, u64)> {
    // SAFETY: caller's contract.
    unsafe { eval_pure_scalar_arg_with_prov(cx, expr, rho) }.map(|(ty, raw, _)| (ty, raw))
}

unsafe fn slot_to_jtype_raw_with_prov(cx: &Cx, s: Slot) -> Option<(JType, u64, bool)> {
    match s.tag() {
        Tag::Real => Some((JType::Real, s.as_real()?.to_bits(), false)),
        Tag::Int => Some((JType::Int, s.as_int()? as u32 as u64, false)),
        Tag::Logical => Some((JType::Lgl, s.as_int()? as u32 as u64, s.is_fresh_logical())),
        Tag::Object => {
            let x = s.as_object()?;
            // SAFETY: live object of this isolate.
            unsafe {
                if !crate::code::plain_scalar(x) {
                    return None;
                }
                let d = x.inline_data();
                match x.typ() {
                    REALSXP => Some((JType::Real, (*(d as *const f64)).to_bits(), false)),
                    INTSXP => Some((JType::Int, (*(d as *const i32)) as u32 as u64, false)),
                    LGLSXP => {
                        let v = *(d as *const i32);
                        let fresh = x != cx.logical_value(v).sexp();
                        Some((JType::Lgl, v as u32 as u64, fresh))
                    }
                    _ => None,
                }
            }
        }
        Tag::Empty => None,
    }
}

#[derive(Clone, Debug)]
enum SelfArgExpr {
    ConstReal(f64),
    ConstInt(i32),
    ConstLgl(i32),
    Slot(usize, JType),
    Builtin(ScalarBuiltin, Box<SelfArgExpr>, Option<Box<SelfArgExpr>>),
    Unary(u8, Box<SelfArgExpr>),
    Binary(u8, Box<SelfArgExpr>, Box<SelfArgExpr>),
}

impl SelfArgExpr {
    /// Whether the value may be a constant of the body itself: a coercion
    /// and a unary plus may return their argument.
    fn may_be_const(&self) -> bool {
        match self {
            SelfArgExpr::ConstReal(_) | SelfArgExpr::ConstInt(_) | SelfArgExpr::ConstLgl(_) => true,
            SelfArgExpr::Slot(..) | SelfArgExpr::Binary(..) => false,
            SelfArgExpr::Builtin(kind, a, _) => !kind.fresh() && a.may_be_const(),
            SelfArgExpr::Unary(op, a) => *op != MINUSOP && a.may_be_const(),
        }
    }

    fn ty(&self) -> JType {
        match self {
            SelfArgExpr::ConstReal(_) => JType::Real,
            SelfArgExpr::ConstInt(_) => JType::Int,
            SelfArgExpr::ConstLgl(_) => JType::Lgl,
            SelfArgExpr::Slot(_, t) => *t,
            SelfArgExpr::Builtin(kind, a, b) => kind.result(a.ty(), b.as_ref().map(|x| x.ty())),
            SelfArgExpr::Unary(_, e) => {
                if e.ty() == JType::Real {
                    JType::Real
                } else {
                    JType::Int
                }
            }
            SelfArgExpr::Binary(op, a, b) => {
                if a.ty() == JType::Real || b.ty() == JType::Real || *op == DIVOP || *op == POWOP {
                    JType::Real
                } else {
                    JType::Int
                }
            }
        }
    }
}

struct SubCallPlan {
    sym: Sexp,
    fun: Sexp,
    code: Sexp,
    code_stamp: u64,
    nargs: usize,
    arg_types: [JType; MAX_ARGS],
    ret_ty: JType,
    lgl_fresh: bool,
    args: Vec<SelfArgExpr>,
}

struct ClosurePlan {
    builtins: Vec<Option<ScalarBuiltin>>,
    nargs: usize,
    nslots: usize,
    slot_types: Vec<Option<JType>>,
    ret_ty: JType,
    lgl_fresh: bool,
    self_sym: Option<Sexp>,
    guard_syms: Vec<Sexp>,
    free_scalars: Vec<FreeScalarGuard>,
    free_var_reads: HashMap<usize, (JType, u64)>,
    self_calls: HashMap<usize, Vec<SelfArgExpr>>,
    sub_calls: HashMap<usize, SubCallPlan>,
    sub_callee_guards: Vec<SubCalleeGuard>,
    fresh_result: bool,
    fresh_or_arg: bool,
    reachable: Vec<bool>,
    reg_types_before: Vec<Vec<Option<JType>>>,
    edge_promotes: HashMap<(usize, usize), Vec<Reg>>,
    bail_edges: HashMap<(usize, usize), ()>,
    has_bail_ret: bool,
}

/// # Safety
/// `fun` is a live `CLOSXP` of this isolate; `1 <= nargs <= MAX_ARGS`.
#[cold]
unsafe fn analyze_ast_apply_closure(
    cx: &Cx,
    fun: Sexp,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
) -> Result<(SelfArgExpr, Vec<Sexp>, i32, i32), super::RejectReason> {
    use super::RejectReason;
    let nil = cx.nil().sexp();
    let dots = crate::prims::state(cx).syms.dots;
    let mut formal_syms = Vec::with_capacity(nargs);
    let mut slot_types = Vec::with_capacity(nargs);
    // SAFETY: `fun.car()` is `fun`'s live formals pairlist.
    unsafe {
        let mut f = fun.car();
        while f != nil {
            if formal_syms.len() == MAX_ARGS || f.typ() != LISTSXP || f.tag() == dots {
                return Err(RejectReason::SizeOrArity);
            }
            formal_syms.push(f.tag());
            f = f.cdr();
        }
        if formal_syms.len() != nargs {
            return Err(RejectReason::SizeOrArity);
        }
    }
    for &ty in &arg_types[..nargs] {
        slot_types.push(Some(ty));
    }
    let mut guard_syms = Vec::new();
    let mut brace_extra = 0i32;
    // SAFETY: `fun.cdr()` is `fun`'s live body expression.
    let mut body = unsafe { fun.cdr() };
    // Unwrap single-expression `{ expr }` blocks.
    // SAFETY: `body` is a live AST node.
    unsafe {
        if body.typ() == LANGSXP && body.car().typ() == SYMSXP {
            let head = body.car();
            let sym_name = robigo_rtcore::Ref::from_sexp(head, cx).as_sym().map(|s| s.name(cx).bytes());
            if sym_name == Some(b"{") {
                let a1 = body.cdr();
                if a1 != nil && a1.typ() == LISTSXP && a1.cdr() == nil {
                    if formal_syms.contains(&head) {
                        return Err(RejectReason::GuardFailed);
                    }
                    guard_syms.push(head);
                    body = a1.car();
                    brace_extra = 1;
                }
            }
        }
    }
    let max_depth = (cx.expressions() - cx.eval_depth() - 6 - brace_extra).min(32);
    let mut budget = 128i32 - brace_extra;
    // SAFETY: `body` is a live AST node.
    let (expr, ticks, depth) = unsafe {
        parse_self_arg_expr_bounded(cx, body, &formal_syms, &slot_types, &mut guard_syms, max_depth, &mut budget)
    }
    .ok_or(RejectReason::UnsupportedOp)?;
    // Reserve `+ 2` margin for closure entry (`applyClosure`) + `evalList` frames.
    Ok((expr, guard_syms, ticks.saturating_add(brace_extra), depth.saturating_add(brace_extra).saturating_add(2)))
}

/// A short function like `function(x) abs(x)` normally stays in Eval
/// under R_CheckJIT. Only inline a direct primitive of the formals, in
/// order, so every argument is forced exactly once and all ticks are known.
#[derive(Clone, Debug)]
pub(super) struct EvalLeaf {
    pub kind: ScalarBuiltin,
    pub ticks: i32,
    pub depth: i32,
}

/// # Safety
/// `fun` is a live Eval closure with the given arity and argument types.
pub(super) unsafe fn probe_eval_leaf(
    cx: &Cx,
    fun: Sexp,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
) -> Option<(EvalLeaf, PureCalleeProbe)> {
    // SAFETY: caller's contract.
    let (expr, guard_syms, ticks, depth) = unsafe { analyze_ast_apply_closure(cx, fun, nargs, arg_types) }.ok()?;
    let SelfArgExpr::Builtin(kind, a, b) = expr else { return None };
    if !matches!(*a, SelfArgExpr::Slot(0, _))
        || !matches!((nargs, b.as_deref()), (1, None) | (2, Some(SelfArgExpr::Slot(1, _))))
    {
        return None;
    }
    let ret_ty = kind.result(arg_types[0], b.map(|_| arg_types[1]));
    if ret_ty == JType::Lgl && kind == ScalarBuiltin::AsLogical && arg_types[0] == JType::Lgl {
        return None;
    }
    Some((
        EvalLeaf { kind, ticks, depth },
        PureCalleeProbe {
            ret_ty,
            lgl_fresh: ret_ty == JType::Lgl,
            guard_syms,
            self_sym: None,
            free_scalars: Vec::new(),
            sub_callees: Vec::new(),
        },
    ))
}

/// Compile a single-expression pure scalar AST closure (`Profile::Eval`) to
/// native Cranelift code with the standard 5-arg `ClosureFn` ABI.
/// Caller must have run `inner.prepare_for_compile(cx)` beforehand (`#1332`).
#[cold]
#[allow(clippy::too_many_arguments)]
fn compile_ast_apply_closure(
    inner: &mut super::EngineInner,
    cx: &Cx,
    fun: Sexp,
    stamp: u64,
    expr: &SelfArgExpr,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
    guard_syms: Vec<Sexp>,
    eval_ticks: i32,
    eval_depth_req: i32,
    cfg: super::Config,
) -> Option<CompiledClosure> {
    let gen_id = inner.active_gen_id();
    let t_clif = super::jit_now();
    let ptr_ty = inner.module_mut().target_config().pointer_type();
    let mut sig = Signature::new(inner.module_mut().target_config().default_call_conv);
    sig.params.push(AbiParam::new(ptr_ty));
    for _ in 0..MAX_ARGS {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));

    let fn_id = inner.next_fn;
    inner.next_fn += 1;
    let name = format!("robigo_ast_clos_{fn_id}");
    let func_id: FuncId = inner.module_mut().declare_function(&name, Linkage::Local, &sig).ok()?;

    inner.cl_ctx.clear();
    inner.cl_ctx.func.signature = sig;

    let pow_id = inner.helpers().r_pow;
    let fmod_id = inner.helpers().myfmod;
    let floor_id = inner.helpers().myfloor;
    let logbase_id = inner.helpers().logbase;
    let pow_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(pow_id, &mut inner.cl_ctx.func);
    let fmod_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(fmod_id, &mut inner.cl_ctx.func);
    let floor_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(floor_id, &mut inner.cl_ctx.func);
    let logbase_ref =
        inner.active_gen.module.as_mut().unwrap().declare_func_in_func(logbase_id, &mut inner.cl_ctx.func);
    let ret_ty = expr.ty();

    {
        let mut fb = FunctionBuilder::new(&mut inner.cl_ctx.func, &mut inner.builder_ctx);
        let entry_blk = fb.create_block();
        fb.append_block_params_for_function_params(entry_blk);
        fb.switch_to_block(entry_blk);
        fb.set_srcloc(cranelift_codegen::ir::SourceLoc::new(0));

        let ctx_ptr = fb.block_params(entry_blk)[0];
        let raw_args = [
            fb.block_params(entry_blk)[1],
            fb.block_params(entry_blk)[2],
            fb.block_params(entry_blk)[3],
            fb.block_params(entry_blk)[4],
        ];
        let bail_blk = fb.create_block();

        let mut slot_vars: Vec<Option<Variable>> = Vec::with_capacity(nargs);
        for k in 0..nargs {
            let (ty, val) = match arg_types[k] {
                JType::Real => (types::F64, fb.ins().bitcast(types::F64, MemFlagsData::new(), raw_args[k])),
                _ => (types::I32, fb.ins().ireduce(types::I32, raw_args[k])),
            };
            let var = fb.declare_var(ty);
            fb.def_var(var, val);
            slot_vars.push(Some(var));
        }

        let res = emit_self_arg(
            &mut fb,
            ctx_ptr,
            expr,
            &slot_vars,
            false,
            bail_blk,
            pow_ref,
            fmod_ref,
            floor_ref,
            logbase_ref,
        );
        let vis_t = fb.ins().iconst(types::I8, VIS_TRUE as i64);
        fb.ins().store(MemFlagsData::trusted(), vis_t, ctx_ptr, OFF_CTX_VISIBLE);
        let raw_ret = match ret_ty {
            JType::Real => fb.ins().bitcast(types::I64, MemFlagsData::new(), res),
            _ => fb.ins().uextend(types::I64, res),
        };
        fb.ins().return_(&[raw_ret]);

        fb.switch_to_block(bail_blk);
        let st_bail = fb.ins().iconst(types::I8, STATUS_BAIL as i64);
        fb.ins().store(MemFlagsData::trusted(), st_bail, ctx_ptr, OFF_CTX_STATUS);
        let zero64 = fb.ins().iconst(types::I64, 0);
        fb.ins().return_(&[zero64]);
        fb.seal_all_blocks();
        fb.finalize(inner.active_gen.module.as_ref().unwrap().target_config());
    }

    if cfg.verify {
        cranelift_codegen::verify_function(&inner.cl_ctx.func, inner.module_ref().isa().flags()).unwrap();
    }
    let t_codegen = super::jit_now();
    inner.stats.clif_build_ns += t_codegen.duration_since(t_clif).as_nanos() as u64;
    inner.active_gen.module.as_mut().unwrap().define_function(func_id, &mut inner.cl_ctx).ok()?;
    let t_fin = super::jit_now();
    inner.stats.codegen_ns += t_fin.duration_since(t_codegen).as_nanos() as u64;
    let (code_bytes, code_size, srclocs) = super::engine::extract_compiled_pc_map(&inner.cl_ctx);
    inner.module_mut().finalize_definitions().ok()?;
    inner.stats.finalize_ns += t_fin.elapsed().as_nanos() as u64;
    let ptr = inner.module_ref().get_finalized_function(func_id);
    // SAFETY: finalized Cranelift function with `ClosureFn` signature.
    let code_ptr: ClosureFn = unsafe { std::mem::transmute(ptr) };
    let meta_idx = if let Some(reg) = crate::framestate::registry(cx) {
        // SAFETY: `fun` is a live CLOSXP.
        let def_span = unsafe { crate::framestate::closure_def_span(cx, reg, fun) };
        let name_id = reg.intern_name("<anonymous>");
        let frame = crate::framestate::LogicalFrameId { code_stamp: stamp, name_id, span: def_span };
        let slots: Vec<crate::framestate::SlotRecipe> = arg_types[..nargs]
            .iter()
            .enumerate()
            .map(|(k, &ty)| crate::framestate::SlotRecipe {
                vm_reg: k as u16,
                jtype: ty as u8,
                loc: crate::framestate::ValueLoc::FrameSlot(k as u16),
            })
            .collect();
        let deopt = crate::framestate::DeoptTable {
            recipes: Box::new([crate::framestate::DeoptRecipe {
                vm_pc: 0,
                frame,
                visible: VIS_TRUE,
                slots: slots.into_boxed_slice(),
            }]),
        };
        let pc_map = crate::framestate::build_pc_map(&srclocs, &[], def_span, &deopt);
        reg.register_native(crate::framestate::NativeCodeMeta {
            start_pc: ptr as usize,
            end_pc: (ptr as usize).saturating_add(code_size),
            kind: crate::framestate::NativeCodeKind::Closure,
            frame,
            pc_map,
            inline_sites: Box::new([]),
            deopt,
        })
    } else {
        crate::framestate::NO_INDEX
    };
    inner.register_compiled_fn(code_bytes, meta_idx);
    Some(CompiledClosure {
        gen_id,
        func_id,
        code_ptr,
        meta_idx,
        code_stamp: stamp,
        ret_ty,
        lgl_fresh: ret_ty == JType::Lgl,
        self_sym: None,
        guard_syms,
        free_scalars: Vec::new(),
        sub_callees: Vec::new(),
        fresh_result: matches!(expr, SelfArgExpr::Binary(_, _, _) | SelfArgExpr::Unary(MINUSOP, _))
            || matches!(expr, SelfArgExpr::Builtin(kind, _, _) if kind.fresh()),
        fresh_or_arg: !expr.may_be_const(),
        eval_ticks,
        eval_depth_req,
        watched: cx.watched_changes(),
    })
}

#[cold]
unsafe fn analyze_closure(
    cx: &Cx,
    fun: Sexp,
    code: Sexp,
    nargs: usize,
    arg_types: &[JType; MAX_ARGS],
    require_loop_or_rec: bool,
    depth: u8,
) -> Result<ClosurePlan, super::RejectReason> {
    use super::RejectReason;
    // SAFETY: `code` and `fun` are live objects.
    let v = unsafe { View::of(code) };
    if v.profile != Profile::Bc || v.nregs > 32 || v.nins > 128 {
        return Err(RejectReason::SizeOrArity);
    }
    let nil = cx.nil().sexp();
    let dots = crate::prims::state(cx).syms.dots;
    // SAFETY: `fun.car()` is `fun`'s live formals pairlist.
    unsafe {
        let mut f = fun.car();
        let mut nf = 0usize;
        while f != nil {
            if nf == MAX_ARGS || f.typ() != LISTSXP || f.tag() == dots {
                return Err(RejectReason::SizeOrArity);
            }
            nf += 1;
            f = f.cdr();
        }
        if nf == 0 || nf != nargs {
            return Err(RejectReason::SizeOrArity);
        }
    }
    let shape = v.shape;
    // SAFETY: `shape` is a live VECSXP of symbols.
    if unsafe { shape.typ() } != VECSXP {
        return Err(RejectReason::SizeOrArity);
    }
    // SAFETY: `shape` was verified to be a live `VECSXP`.
    let nslots = unsafe { shape.std_len() as usize };
    if nslots < nargs || nslots > 16 {
        return Err(RejectReason::SizeOrArity);
    }
    // SAFETY: `shape` is a live `VECSXP` of length `nslots`.
    let shape_syms: Vec<Sexp> = unsafe {
        let p = shape.std_data() as *const Sexp;
        (0..nslots).map(|k| *p.add(k)).collect()
    };

    let mut slot_types: Vec<Option<JType>> = vec![None; nslots];
    for k in 0..nargs {
        slot_types[k] = Some(arg_types[k]);
    }

    // Track which `GetFun` registers hold a self-recursive reference, and whether
    // the body contains a loop (`BackJmp`). Small non-recursive, loop-free closures
    // are already handled faster by `crate::inline::site` with zero FFI crossing.
    let mut self_sym: Option<Sexp> = None;
    let mut guard_syms: Vec<Sexp> = Vec::new();
    let mut free_scalars: Vec<FreeScalarGuard> = Vec::new();
    // At most 128 instructions. Index by pc like the reachability map.
    let mut builtins = vec![None; v.nins];
    let mut free_var_reads: HashMap<usize, (JType, u64)> = HashMap::new();
    let mut has_loop = false;
    let mut fun_reg_is_self: Vec<bool> = vec![false; v.nregs];
    let mut fun_reg_sub: Vec<Option<(Sexp, Sexp, Sexp, u64)>> = vec![None; v.nregs];
    let mut self_calls: HashMap<usize, Vec<SelfArgExpr>> = HashMap::new();
    let mut sub_calls: HashMap<usize, SubCallPlan> = HashMap::new();
    let mut sub_callee_guards: Vec<SubCalleeGuard> = Vec::new();

    // SAFETY: the code object is live and unmoved during analysis.
    let reachable = unsafe { native_reachable(&v) };

    // First pass: check ops, discover self-recursion, sub-callees, and free scalars.
    for pc in 0..v.nins {
        if !reachable[pc] {
            continue;
        }
        // SAFETY: `pc < v.nins`.
        let ins = unsafe { v.at(pc) };
        match ins.op {
            Op::LdScalar => {}
            Op::LdConst => {
                // SAFETY: constant.
                let k = unsafe { v.k(ins.e) };
                // Allow plain scalars or `R_NilValue` (e.g. dead `while` loop result).
                // SAFETY: `k` is a live constant in the code pool.
                if k != nil && !unsafe { crate::code::plain_scalar(k) } {
                    return Err(RejectReason::UnsupportedConst);
                }
            }
            Op::GetVar => {
                if ins.f == 0 {
                    // Guarded free scalar in `fun`'s enclosure (e.g. `F` / `T` in `base`).
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    // SAFETY: `fun.tag()` is `fun`'s live enclosure.
                    let cloenv = unsafe { fun.tag() };
                    // SAFETY: `sym` is immortal and `cloenv` is live.
                    let (ty, raw) =
                        unsafe { probe_free_scalar(cx, sym, cloenv) }.ok_or(RejectReason::UnsupportedType)?;
                    if !free_scalars.iter().any(|fg| fg.sym == sym) {
                        free_scalars.push(FreeScalarGuard { sym, ty, raw });
                    }
                    free_var_reads.insert(pc, (ty, raw));
                } else if (ins.f as usize) > nslots {
                    return Err(RejectReason::SizeOrArity);
                }
            }
            Op::SetVar => {
                // Allow both formal parameter slots (`1..=nargs`) and local slots (`<= nslots`).
                if ins.f == 0 || (ins.f as usize) > nslots {
                    return Err(RejectReason::UnsupportedType);
                }
            }
            Op::GetFun => {
                // SAFETY: symbol constant.
                let sym = unsafe { v.k(ins.e) };
                // SAFETY: `sym` is a live symbol and `fun.tag()` is `fun`'s live enclosure.
                let target_fun = unsafe { cx.fun_lookup_raw(sym, fun.tag()) }.ok_or(RejectReason::CallTarget)?;
                if target_fun == fun {
                    if let Some(prev) = self_sym {
                        if prev != sym {
                            return Err(RejectReason::CallTarget);
                        }
                    } else {
                        self_sym = Some(sym);
                    }
                    fun_reg_is_self[ins.a as usize] = true;
                    fun_reg_sub[ins.a as usize] = None;
                } else if depth < 3 {
                    let st = crate::prims::state(cx);
                    // SAFETY: `target_fun` is a live function object.
                    let (ccode, cstamp) = unsafe {
                        if target_fun.typ() != CLOSXP || target_fun.extra() & extra::closure::DEBUG_BITS != 0 {
                            return Err(RejectReason::CallTarget);
                        }
                        if !crate::jit::compiled(target_fun) && st.forced != Some(Profile::Bc) {
                            return Err(RejectReason::CallTarget);
                        }
                        let c = target_fun.aux();
                        if !crate::code::is_closure_code(cx, c, Profile::Bc, target_fun.car()) {
                            return Err(RejectReason::CallTarget);
                        }
                        (c, crate::code::stamp(c))
                    };
                    fun_reg_is_self[ins.a as usize] = false;
                    fun_reg_sub[ins.a as usize] = Some((sym, target_fun, ccode, cstamp));
                } else {
                    return Err(RejectReason::CallTarget);
                }
            }
            Op::Call => {
                // SAFETY: call constant.
                let call = unsafe { v.k(ins.e) };
                let callee = if fun_reg_is_self[ins.b as usize] {
                    fun
                } else {
                    fun_reg_sub[ins.b as usize].ok_or(RejectReason::CallTarget)?.1
                };
                // SAFETY: a live closure and a live `LANGSXP` constant.
                let args = unsafe { match_pure_args(cx, callee, call) }.ok_or(RejectReason::CallTarget)?;
                let mut exprs = Vec::with_capacity(MAX_ARGS);
                for a in args {
                    // SAFETY: a live argument of `call`, or a default of the callee.
                    let e = unsafe { parse_self_arg_expr(cx, a, &shape_syms, &slot_types, &mut guard_syms) }
                        .ok_or(RejectReason::CallTarget)?;
                    exprs.push(e);
                }
                if fun_reg_is_self[ins.b as usize] {
                    if exprs.len() != nargs {
                        return Err(RejectReason::CallTarget);
                    }
                    let same_types = (0..nargs).all(|k| exprs[k].ty() == arg_types[k]);
                    if same_types {
                        self_calls.insert(pc, exprs);
                    } else if depth < 3
                        && (0..nargs).all(|k| {
                            let et = exprs[k].ty();
                            let at = arg_types[k];
                            et == at
                                || (at == JType::Int && et == JType::Real)
                                || (at == JType::Lgl && matches!(et, JType::Int | JType::Real))
                        })
                    {
                        // Promote self-recursive call (e.g. `fib(30L)` calling `fib(n - 1)`
                        // with `Real` arg) to a specialized `sub_call` of `fun` with the
                        // widened argument types.
                        let mut promoted = [JType::Real; MAX_ARGS];
                        for k in 0..nargs {
                            promoted[k] = exprs[k].ty();
                        }
                        // SAFETY: `fun` and `code` are live objects of this isolate.
                        let cplan = unsafe { analyze_closure(cx, fun, code, nargs, &promoted, false, depth + 1) }
                            .map_err(|_| RejectReason::CallTarget)?;
                        // SAFETY: `fun.tag()` is `fun`'s live enclosure.
                        let c_cloenv = unsafe { fun.tag() };
                        // SAFETY: `c_cloenv` is live.
                        if !unsafe {
                            closure_guards_ok(
                                cx,
                                c_cloenv,
                                &cplan.guard_syms,
                                &cplan.free_scalars,
                                &cplan.sub_callee_guards,
                            )
                        } {
                            return Err(RejectReason::GuardFailed);
                        }
                        for gs in cplan.guard_syms {
                            if !guard_syms.contains(&gs) {
                                guard_syms.push(gs);
                            }
                        }
                        for fg in cplan.free_scalars {
                            if !free_scalars.iter().any(|x| x.sym == fg.sym) {
                                free_scalars.push(fg);
                            }
                        }
                        for scg in cplan.sub_callee_guards {
                            if !sub_callee_guards.iter().any(|g| g.sym == scg.sym && g.code_stamp == scg.code_stamp) {
                                sub_callee_guards.push(scg);
                            }
                        }
                        // SAFETY: `code` is a live verified code object.
                        let cstamp = unsafe { crate::code::stamp(code) };
                        sub_calls.insert(
                            pc,
                            SubCallPlan {
                                sym: self_sym.expect("self_sym set by GetFun"),
                                fun,
                                code,
                                code_stamp: cstamp,
                                nargs,
                                arg_types: promoted,
                                ret_ty: cplan.ret_ty,
                                lgl_fresh: cplan.lgl_fresh,
                                args: exprs,
                            },
                        );
                    } else {
                        return Err(RejectReason::CallTarget);
                    }
                } else if let Some((csym, cfun, ccode, cstamp)) = fun_reg_sub[ins.b as usize] {
                    let cnargs = exprs.len();
                    if cnargs == 0 || cnargs > MAX_ARGS {
                        return Err(RejectReason::CallTarget);
                    }
                    let mut c_arg_types = [JType::Real; MAX_ARGS];
                    for k in 0..cnargs {
                        c_arg_types[k] = exprs[k].ty();
                    }
                    // SAFETY: `cfun` and `ccode` are live objects of this isolate.
                    let cplan = unsafe { analyze_closure(cx, cfun, ccode, cnargs, &c_arg_types, false, depth + 1) }
                        .map_err(|_| RejectReason::CallTarget)?;
                    // SAFETY: `cfun.tag()` is `cfun`'s live enclosure.
                    let c_cloenv = unsafe { cfun.tag() };
                    // SAFETY: `c_cloenv` is live.
                    if !unsafe {
                        closure_guards_ok(
                            cx,
                            c_cloenv,
                            &cplan.guard_syms,
                            &cplan.free_scalars,
                            &cplan.sub_callee_guards,
                        )
                    } {
                        return Err(RejectReason::GuardFailed);
                    }
                    if !sub_callee_guards.iter().any(|g| g.sym == csym && g.code_stamp == cstamp) {
                        sub_callee_guards.push(SubCalleeGuard {
                            sym: csym,
                            code_stamp: cstamp,
                            self_sym: cplan.self_sym,
                            guard_syms: cplan.guard_syms,
                            free_scalars: cplan.free_scalars,
                            sub_callees: cplan.sub_callee_guards,
                        });
                    }
                    sub_calls.insert(
                        pc,
                        SubCallPlan {
                            sym: csym,
                            fun: cfun,
                            code: ccode,
                            code_stamp: cstamp,
                            nargs: cnargs,
                            arg_types: c_arg_types,
                            ret_ty: cplan.ret_ty,
                            lgl_fresh: cplan.lgl_fresh,
                            args: exprs,
                        },
                    );
                } else {
                    return Err(RejectReason::CallTarget);
                }
            }
            Op::Arith => {
                if !matches!(ins.g as u8, PLUSOP | MINUSOP | TIMESOP | DIVOP | POWOP | MODOP | IDIVOP) {
                    return Err(RejectReason::UnsupportedOp);
                }
            }
            Op::Arith1 => {
                if !matches!(ins.g as u8, PLUSOP | MINUSOP) {
                    return Err(RejectReason::UnsupportedOp);
                }
            }
            Op::CallBuiltin => {
                if ins.fl & F_NAMES != 0 {
                    return Err(RejectReason::UnsupportedBuiltin);
                }
                // SAFETY: verified primitive and constant pool indices. Translated
                // bytecode can lack the source call, so check before reading CAR.
                let (name, sym) = unsafe {
                    let call = v.k(ins.e);
                    if call.typ() != LANGSXP {
                        return Err(RejectReason::UnsupportedBuiltin);
                    }
                    (crate::prims::def(cx, v.k(ins.f)).name, call.car())
                };
                let kind = ScalarBuiltin::parse(name, ins.c).ok_or(RejectReason::UnsupportedBuiltin)?;
                // Guard even when the bytecode compiler elided BaseGuard.
                // SAFETY: sym is the live head of this call.
                if unsafe { sym.typ() } != SYMSXP || shape_syms.contains(&sym) {
                    return Err(RejectReason::GuardFailed);
                }
                if !guard_syms.contains(&sym) {
                    guard_syms.push(sym);
                }
                builtins[pc] = Some(kind);
            }
            Op::Math1 => {
                if !math1_supported(ins.g, ins.c) {
                    return Err(RejectReason::UnsupportedBuiltin);
                }
            }
            Op::Relop => {
                if !matches!(ins.g as u8, EQOP | NEOP | LTOP | LEOP | GEOP | GTOP) {
                    return Err(RejectReason::UnsupportedOp);
                }
            }
            Op::Not | Op::Logic | Op::AndOr1 | Op::AndOr2 => {}
            Op::BrFalse | Op::Jmp => {}
            Op::BackJmp => {
                has_loop = true;
            }
            Op::BaseGuard => {
                // SAFETY: call constant whose CAR is a symbol.
                let call = unsafe { v.k(ins.e) };
                // SAFETY: `call` is a live `LANGSXP` constant.
                let sym = unsafe { call.car() };
                if !guard_syms.contains(&sym) {
                    guard_syms.push(sym);
                }
            }
            Op::Move | Op::Clear | Op::ClearRange | Op::SetVis | Op::Nop | Op::Resume => {}
            Op::SpecialFn if ins.a == crate::ir::NO_REG => {}
            Op::Ret | Op::Return => {}
            _ => return Err(RejectReason::UnsupportedOp),
        }
    }

    if require_loop_or_rec && self_sym.is_none() && !has_loop {
        return Err(RejectReason::NoLoopOrRec);
    }

    // SAFETY: the code object is live and unmoved during analysis; the first
    // pass checked the slots.
    if !unsafe { slots_assigned(&v, nargs, nslots) } {
        return Err(RejectReason::UnsupportedType);
    }

    // Second pass: fixed-point type inference over registers, locals, and return type.
    // For self-recursive calls, iterate assuming `ret_ty` starts as `arg_types[0]` (or inferred from base case).
    let mut ret_ty: Option<JType> = None;
    let infer = (|| -> Option<ClosurePlan> {
        for _pass in 0..2 {
            // Each register slot holds `Option<ClosureRegTy>` (type + widened + whether any joined path was Lgl).
            let mut reg_in: Vec<Option<Vec<Option<ClosureRegTy>>>> = vec![None; v.nins];
            let mut reg_after: Vec<Option<Vec<Option<ClosureRegTy>>>> = vec![None; v.nins];
            reg_in[0] = Some(vec![None; v.nregs]);
            let mut work = vec![0usize];
            let mut in_work = vec![false; v.nins];
            in_work[0] = true;
            let mut found_ret: Option<JType> = None;
            let mut has_bail_ret = false;
            let mut any_ret_widened = false;

            while let Some(pc) = work.pop() {
                in_work[pc] = false;
                let mut state = reg_in[pc].clone().unwrap();
                // SAFETY: `pc < v.nins`.
                let ins = unsafe { v.at(pc) };

                let push = |tgt: usize,
                            st: &Vec<Option<ClosureRegTy>>,
                            work: &mut Vec<usize>,
                            in_work: &mut Vec<bool>,
                            reg_in: &mut Vec<Option<Vec<Option<ClosureRegTy>>>>|
                 -> Option<()> {
                    if tgt >= v.nins {
                        return None;
                    }
                    match &mut reg_in[tgt] {
                        None => {
                            reg_in[tgt] = Some(st.clone());
                            if !in_work[tgt] {
                                in_work[tgt] = true;
                                work.push(tgt);
                            }
                        }
                        Some(ex) => {
                            let mut changed = false;
                            for k in 0..ex.len() {
                                if ex[k] != st[k] {
                                    match (ex[k], st[k]) {
                                        (Some(r1), Some(r2)) => {
                                            let wt = if r1.ty == JType::Real || r2.ty == JType::Real {
                                                JType::Real
                                            } else {
                                                JType::Int
                                            };
                                            let joined = ClosureRegTy {
                                                ty: wt,
                                                widened: r1.widened || r2.widened || r1.ty != r2.ty,
                                                has_lgl: r1.has_lgl || r2.has_lgl,
                                            };
                                            if ex[k] != Some(joined) {
                                                ex[k] = Some(joined);
                                                changed = true;
                                            }
                                        }
                                        (Some(_), None) => {
                                            ex[k] = None;
                                            changed = true;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            if changed && !in_work[tgt] {
                                in_work[tgt] = true;
                                work.push(tgt);
                            }
                        }
                    }
                    Some(())
                };

                let clear_bc = |st: &mut Vec<Option<ClosureRegTy>>| {
                    if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                        st[ins.b as usize] = None;
                    }
                    if ins.fl & F_CLR_C != 0 && ins.c != ins.a {
                        st[ins.c as usize] = None;
                    }
                };

                match ins.op {
                    Op::LdScalar | Op::LdConst => {
                        // SAFETY: `ins.e` is a valid constant pool index in `v`.
                        let k = unsafe { v.k(ins.e) };
                        if k == nil {
                            state[ins.a as usize] = None;
                        } else {
                            // SAFETY: `k` is a live constant in `v`.
                            let ty = match unsafe { k.typ() } {
                                REALSXP => JType::Real,
                                INTSXP => JType::Int,
                                LGLSXP => JType::Lgl,
                                _ => return None,
                            };
                            state[ins.a as usize] = Some(ClosureRegTy::exact(ty));
                        }
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::GetVar => {
                        let ty = if ins.f == 0 { free_var_reads.get(&pc)?.0 } else { slot_types[ins.f as usize - 1]? };
                        state[ins.a as usize] = Some(ClosureRegTy::exact(ty));
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::SetVar => {
                        let rv = state[ins.a as usize]?;
                        if rv.widened {
                            return None;
                        }
                        let ty = rv.ty;
                        let slot = ins.f as usize - 1;
                        if let Some(prev) = slot_types[slot] {
                            if prev != ty {
                                return None;
                            }
                        } else {
                            slot_types[slot] = Some(ty);
                        }
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::GetFun => {
                        state[ins.a as usize] = None;
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Call => {
                        let ct = if let Some(sc) = sub_calls.get(&pc) {
                            sc.ret_ty
                        } else {
                            // Self-recursive call: use inferred `ret_ty` (or `arg_types[0]` on pass 0).
                            ret_ty.or(found_ret).unwrap_or(arg_types[0])
                        };
                        state[ins.a as usize] = Some(ClosureRegTy::exact(ct));
                        if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                            state[ins.b as usize] = None;
                        }
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Arith => {
                        let rb = state[ins.b as usize]?;
                        let rc = state[ins.c as usize]?;
                        let (tb, wb) = (rb.ty, rb.widened);
                        let (tc, wc) = (rc.ty, rc.widened);
                        let op = ins.g as u8;
                        let r = if tb == JType::Real || tc == JType::Real || op == DIVOP || op == POWOP {
                            if (wb && tb == JType::Real && tc != JType::Real && !matches!(op, DIVOP | POWOP))
                                || (wc && tc == JType::Real && tb != JType::Real && !matches!(op, DIVOP | POWOP))
                            {
                                return None;
                            }
                            JType::Real
                        } else {
                            JType::Int
                        };
                        state[ins.a as usize] = Some(ClosureRegTy::exact(r));
                        clear_bc(&mut state);
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Arith1 => {
                        let rb = state[ins.b as usize]?;
                        let (rt, rw) =
                            if rb.ty == JType::Real { (JType::Real, rb.widened) } else { (JType::Int, false) };
                        state[ins.a as usize] = Some(ClosureRegTy { ty: rt, widened: rw, has_lgl: false });
                        clear_bc(&mut state);
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::CallBuiltin => {
                        let kind = builtins[pc].expect("analyzed builtin");
                        let ra = state[ins.b as usize]?;
                        let (a, wa) = (ra.ty, ra.widened);
                        let b_pair = if ins.c == 2 { Some(state[ins.b as usize + 1]?) } else { None };
                        let b = b_pair.map(|x| x.ty);
                        let wb = b_pair.is_some_and(|x| x.widened);
                        let res_ty = kind.result(a, b);
                        let res_w = match kind {
                            ScalarBuiltin::Abs if a == JType::Real && wa => true,
                            ScalarBuiltin::Min | ScalarBuiltin::Max => {
                                if (wa && a == JType::Real && b != Some(JType::Real))
                                    || (wb && b == Some(JType::Real) && a != JType::Real)
                                {
                                    return None;
                                }
                                false
                            }
                            _ => false,
                        };
                        state[ins.b as usize..(ins.b + ins.c) as usize].fill(None);
                        state[ins.a as usize] =
                            Some(ClosureRegTy { ty: res_ty, widened: res_w, has_lgl: matches!(res_ty, JType::Lgl) });
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Math1 => {
                        let _ = state[ins.b as usize]?;
                        if ins.c == 2 {
                            let _ = state[(ins.b + 1) as usize]?;
                        }
                        for r in ins.b..ins.b + ins.c {
                            state[r as usize] = None;
                        }
                        state[ins.a as usize] = Some(ClosureRegTy::exact(JType::Real));
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Relop | Op::Logic => {
                        let _ = state[ins.b as usize]?;
                        let _ = state[ins.c as usize]?;
                        state[ins.a as usize] = Some(ClosureRegTy::exact(JType::Lgl));
                        clear_bc(&mut state);
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Not => {
                        let _ = state[ins.b as usize]?;
                        state[ins.a as usize] = Some(ClosureRegTy::exact(JType::Lgl));
                        clear_bc(&mut state);
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::AndOr1 => {
                        let _ = state[ins.b as usize]?;
                        state[ins.a as usize] = Some(ClosureRegTy::exact(JType::Lgl));
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                        push(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::AndOr2 => {
                        let _ = state[ins.b as usize]?;
                        state[ins.a as usize] = Some(ClosureRegTy::exact(JType::Lgl));
                        if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                            state[ins.b as usize] = None;
                        }
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::BrFalse => {
                        let _ = state[ins.b as usize]?;
                        if ins.fl & F_CLR_B != 0 {
                            state[ins.b as usize] = None;
                        }
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                        push(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Jmp | Op::BackJmp => {
                        reg_after[pc] = Some(state.clone());
                        push(ins.target(), &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Move => {
                        state[ins.a as usize] = state[ins.b as usize];
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Clear => {
                        state[ins.a as usize] = None;
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::ClearRange => {
                        for r in ins.a..ins.b {
                            state[r as usize] = None;
                        }
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::SetVis | Op::Nop | Op::Resume | Op::BaseGuard => {
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::SpecialFn if ins.a == crate::ir::NO_REG => {
                        reg_after[pc] = Some(state.clone());
                        push(pc + 1, &state, &mut work, &mut in_work, &mut reg_in)?;
                    }
                    Op::Ret | Op::Return => {
                        let rv = state[ins.b as usize]?;
                        let (rt, rw) = (rv.ty, rv.widened);
                        if rw {
                            if rt != JType::Real {
                                return None;
                            }
                            any_ret_widened = true;
                        }
                        if let Some(prev) = found_ret {
                            if prev != rt {
                                if prev == JType::Real || rt == JType::Real {
                                    found_ret = Some(JType::Real);
                                    has_bail_ret = true;
                                } else {
                                    return None;
                                }
                            }
                        } else {
                            found_ret = Some(rt);
                        }
                    }
                    _ => return None,
                }
            }

            let rt = found_ret?;
            if ret_ty == Some(rt) || self_sym.is_none() || self_calls.is_empty() {
                // Compute edge promotions (i32 -> f64) or bail edges (when a widened
                // register reaches `Ret`/`Return`, preserving exact R `typeof()` on
                // base cases like `fib(1L)` -> `1L` while `fib(30L)` -> `832040.0`).
                let mut edge_promotes: HashMap<(usize, usize), Vec<Reg>> = HashMap::new();
                let mut bail_edges: HashMap<(usize, usize), ()> = HashMap::new();
                for pc in 0..v.nins {
                    let Some(after) = &reg_after[pc] else { continue };
                    // SAFETY: `pc < v.nins`.
                    let ins = unsafe { v.at(pc) };
                    let mut succs = [usize::MAX; 2];
                    let mut nsucc = 0usize;
                    match ins.op {
                        Op::Jmp | Op::BackJmp => {
                            succs[0] = ins.target();
                            nsucc = 1;
                        }
                        Op::BrFalse | Op::AndOr1 => {
                            succs[0] = pc + 1;
                            succs[1] = ins.target();
                            nsucc = 2;
                        }
                        Op::Ret | Op::Return => {}
                        _ => {
                            succs[0] = pc + 1;
                            nsucc = 1;
                        }
                    }
                    for &tgt in &succs[..nsucc] {
                        let Some(dst) = &reg_in[tgt] else { continue };
                        let mut proms = Vec::new();
                        let mut need_bail = false;
                        for r in 0..v.nregs {
                            if let (Some(sr), Some(dr)) = (after[r], dst[r])
                                && dr.widened
                                && sr.ty != JType::Real
                                && dr.ty == JType::Real
                            {
                                if any_ret_widened {
                                    need_bail = true;
                                } else {
                                    proms.push(r as Reg);
                                }
                            }
                        }
                        if need_bail {
                            bail_edges.insert((pc, tgt), ());
                        } else if !proms.is_empty() {
                            edge_promotes.insert((pc, tgt), proms);
                        }
                    }
                }
                // Conservative freshness check: true iff every reachable `Ret`/`Return`
                // register is written solely by fresh-allocating compute ops (never
                // `GetVar` or `Move` from a formal/free var), so `lapply` never
                // loses `tracemem`/object identity on forwarded inputs.
                let mut reg_may_be_input = vec![false; v.nregs];
                let mut ret_regs = Vec::new();
                for pc in 0..v.nins {
                    if !reachable[pc] {
                        continue;
                    }
                    // SAFETY: `pc < v.nins`.
                    let ins = unsafe { v.at(pc) };
                    match ins.op {
                        Op::GetVar | Op::Move | Op::Call | Op::LdScalar | Op::LdConst => {
                            reg_may_be_input[ins.a as usize] = true;
                        }
                        Op::CallBuiltin if !builtins[pc].expect("analyzed builtin").fresh() => {
                            reg_may_be_input[ins.a as usize] = true
                        }
                        Op::Arith1 if ins.g as u8 == PLUSOP => {
                            reg_may_be_input[ins.a as usize] = true;
                        }
                        Op::Ret | Op::Return => ret_regs.push(ins.b as usize),
                        _ => {}
                    }
                }
                let fresh_result = !ret_regs.is_empty() && ret_regs.iter().all(|&r| !reg_may_be_input[r]);
                let lgl_fresh = if rt == JType::Lgl {
                    // SAFETY: `v` is a live verified `Profile::Bc` code object.
                    unsafe { compute_closure_lgl_fresh(&v, nargs, nslots, &reg_in, &builtins, &sub_calls, &reachable)? }
                } else {
                    false
                };
                // Which registers and variables may hold an object that
                // outlives the call: a free variable's value or what a call
                // returned, wherever it is copied to. (bcEval's LDCONST unboxes
                // a scalar constant: a number is a new object each time, a
                // logical the shared `R_TrueValue` and the like.)
                let mut reg_kept = vec![false; v.nregs];
                let mut slot_kept = vec![false; nslots];
                loop {
                    let mut grew = false;
                    let mut mark = |to: &mut bool, from: bool| {
                        grew |= from && !*to;
                        *to |= from;
                    };
                    for pc in (0..v.nins).filter(|&pc| reachable[pc]) {
                        // SAFETY: `pc < v.nins`.
                        let ins = unsafe { v.at(pc) };
                        let (a, b) = (ins.a as usize, ins.b as usize);
                        match ins.op {
                            Op::Call | Op::LdConst => mark(&mut reg_kept[a], true),
                            // SAFETY: a live constant of the code.
                            Op::LdScalar if unsafe { v.k(ins.e).typ() } == LGLSXP => {
                                mark(&mut reg_kept[a], true);
                            }
                            Op::GetVar => {
                                let kept = ins.f == 0 || slot_kept[ins.f as usize - 1];
                                mark(&mut reg_kept[a], kept);
                            }
                            Op::SetVar => mark(&mut slot_kept[ins.f as usize - 1], reg_kept[a]),
                            Op::Move => {
                                let kept = reg_kept[b];
                                mark(&mut reg_kept[a], kept);
                            }
                            Op::Arith1 if ins.g as u8 == PLUSOP => {
                                let kept = reg_kept[b];
                                mark(&mut reg_kept[a], kept);
                            }
                            Op::CallBuiltin if !builtins[pc].expect("analyzed builtin").fresh() => {
                                let kept = reg_kept[b..b + ins.c as usize].contains(&true);
                                mark(&mut reg_kept[a], kept);
                            }
                            _ => {}
                        }
                    }
                    if !grew {
                        break;
                    }
                }
                let fresh_or_arg = !ret_regs.is_empty() && ret_regs.iter().all(|&r| !reg_kept[r]);
                let reg_types_before: Vec<Vec<Option<JType>>> = reg_in
                    .into_iter()
                    .map(|opt| {
                        opt.map_or_else(|| vec![None; v.nregs], |s| s.into_iter().map(|x| x.map(|p| p.ty)).collect())
                    })
                    .collect();
                return Some(ClosurePlan {
                    builtins,
                    nargs,
                    nslots,
                    slot_types,
                    ret_ty: rt,
                    lgl_fresh,
                    self_sym,
                    guard_syms,
                    free_scalars,
                    free_var_reads,
                    self_calls,
                    sub_calls,
                    sub_callee_guards,
                    fresh_result,
                    fresh_or_arg,
                    reachable,
                    reg_types_before,
                    edge_promotes,
                    bail_edges,
                    has_bail_ret,
                });
            }
            ret_ty = Some(rt);
        }

        None
    })();
    infer.ok_or(RejectReason::TypeInference)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClosureRegTy {
    ty: JType,
    widened: bool,
    has_lgl: bool,
}

impl ClosureRegTy {
    #[inline]
    const fn exact(ty: JType) -> Self {
        Self { ty, widened: false, has_lgl: matches!(ty, JType::Lgl) }
    }

    #[inline]
    const fn is_exact_lgl(self) -> bool {
        !self.widened && matches!(self.ty, JType::Lgl)
    }
}

/// Forward dataflow over a `Profile::Bc` closure's CFG to determine whether a
/// `JType::Lgl` return value is always GNU R's shared `ScalarLogical` (`Some(false)`)
/// or always a fresh `allocVector(LGLSXP, 1)` (`Some(true)`). Returns `None` if
/// provenance is dynamic or mixed across return paths (e.g. forwarding a logical
/// formal parameter, or `Relop`/`Not`/`as.logical` on a widened `Lgl`/`Int`/`Real` join),
/// causing `analyze_closure` to fall back to the VM.
///
/// # Safety
/// `v` is a live verified `Profile::Bc` code object.
unsafe fn compute_closure_lgl_fresh(
    v: &View,
    nargs: usize,
    nslots: usize,
    reg_in_types: &[Option<Vec<Option<ClosureRegTy>>>],
    builtins: &[Option<ScalarBuiltin>],
    sub_calls: &HashMap<usize, SubCallPlan>,
    reachable: &[bool],
) -> Option<bool> {
    let mut reg_in: Vec<Option<Vec<Option<LglProv>>>> = vec![None; v.nins];
    let mut slot_prov: Vec<Option<LglProv>> = vec![None; nslots];
    for p in slot_prov.iter_mut().take(nargs) {
        *p = Some(LglProv::Unknown);
    }
    let mut ret_prov: Option<LglProv> = None;

    let merge_prov = |dst: &mut Option<LglProv>, src: LglProv| -> bool {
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

    reg_in[0] = Some(vec![None; v.nregs]);
    let mut changed_global = true;
    while changed_global {
        changed_global = false;
        for pc in 0..v.nins {
            if !reachable[pc] {
                continue;
            }
            let Some(mut st) = reg_in[pc].clone() else {
                continue;
            };
            let Some(rtypes) = reg_in_types[pc].as_deref() else {
                continue;
            };
            // SAFETY: `pc < v.nins`.
            let ins = unsafe { v.at(pc) };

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
                    // SAFETY: `k` is a live constant in `v`.
                    st[ins.a as usize] = if unsafe { k.typ() } == LGLSXP { Some(LglProv::Shared) } else { None };
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::GetVar => {
                    st[ins.a as usize] =
                        if ins.f == 0 { Some(LglProv::Unknown) } else { slot_prov[ins.f as usize - 1] };
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::SetVar => {
                    if let Some(p) = st[ins.a as usize]
                        && merge_prov(&mut slot_prov[ins.f as usize - 1], p)
                    {
                        changed_global = true;
                    }
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::Call => {
                    let p = if let Some(sc) = sub_calls.get(&pc) {
                        if sc.ret_ty == JType::Lgl {
                            Some(if sc.lgl_fresh { LglProv::Fresh } else { LglProv::Shared })
                        } else {
                            None
                        }
                    } else {
                        ret_prov
                    };
                    st[ins.a as usize] = p;
                    if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                        st[ins.b as usize] = None;
                    }
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
                Op::Relop => {
                    let rb = rtypes[ins.b as usize];
                    let rc = rtypes[ins.c as usize];
                    let is_exact_lgl = |rt: Option<ClosureRegTy>| rt.is_some_and(ClosureRegTy::is_exact_lgl);
                    let has_lgl = |rt: Option<ClosureRegTy>| rt.is_some_and(|x| x.has_lgl);
                    let p = if is_exact_lgl(rb) || is_exact_lgl(rc) {
                        LglProv::Fresh
                    } else if has_lgl(rb) || has_lgl(rc) {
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
                    let rb = rtypes[ins.b as usize];
                    let p = if rb.is_some_and(ClosureRegTy::is_exact_lgl) {
                        LglProv::Shared
                    } else if rb.is_some_and(|x| x.has_lgl) {
                        LglProv::Unknown
                    } else {
                        LglProv::Fresh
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
                Op::CallBuiltin => {
                    let kind = builtins[pc].expect("analyzed builtin");
                    let p = match kind {
                        ScalarBuiltin::IsNa
                        | ScalarBuiltin::IsNan
                        | ScalarBuiltin::IsFinite
                        | ScalarBuiltin::IsInfinite => Some(LglProv::Fresh),
                        ScalarBuiltin::AsLogical => {
                            let rb = rtypes[ins.b as usize];
                            if rb.is_some_and(ClosureRegTy::is_exact_lgl) {
                                st[ins.b as usize].or(Some(LglProv::Unknown))
                            } else if rb.is_some_and(|x| x.has_lgl) {
                                Some(LglProv::Unknown)
                            } else {
                                Some(LglProv::Fresh)
                            }
                        }
                        _ => None,
                    };
                    st[ins.b as usize..(ins.b + ins.c) as usize].fill(None);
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
                Op::GetFun => {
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
                Op::Ret | Op::Return => {
                    let p = st[ins.b as usize].unwrap_or(LglProv::Unknown);
                    if merge_prov(&mut ret_prov, p) {
                        changed_global = true;
                    }
                }
                _ => {
                    succs[0] = pc + 1;
                    nsucc = 1;
                }
            }

            for &tgt in &succs[..nsucc] {
                if tgt >= v.nins {
                    continue;
                }
                match &mut reg_in[tgt] {
                    None => {
                        reg_in[tgt] = Some(st.clone());
                        changed_global = true;
                    }
                    Some(ex) => {
                        for k in 0..ex.len() {
                            if let Some(p) = st[k]
                                && merge_prov(&mut ex[k], p)
                            {
                                changed_global = true;
                            }
                        }
                    }
                }
            }
        }
    }

    ret_prov?.is_fresh()
}

unsafe fn parse_self_arg_expr(
    cx: &Cx,
    expr: Sexp,
    shape_syms: &[Sexp],
    slot_types: &[Option<JType>],
    guard_syms: &mut Vec<Sexp>,
) -> Option<SelfArgExpr> {
    let mut budget = 128i32;
    // SAFETY: caller's contract on `expr`.
    unsafe { parse_self_arg_expr_bounded(cx, expr, shape_syms, slot_types, guard_syms, 32, &mut budget) }
        .map(|(e, _, _)| e)
}

unsafe fn parse_self_arg_expr_bounded(
    cx: &Cx,
    expr: Sexp,
    shape_syms: &[Sexp],
    slot_types: &[Option<JType>],
    guard_syms: &mut Vec<Sexp>,
    max_depth: i32,
    budget: &mut i32,
) -> Option<(SelfArgExpr, i32, i32)> {
    if max_depth <= 0 || *budget <= 0 {
        return None;
    }
    *budget -= 1;
    let nil = cx.nil().sexp();
    // SAFETY: `expr` is a live AST node of the call constant.
    unsafe {
        if crate::code::plain_scalar(expr) {
            let d = expr.inline_data();
            let e = match expr.typ() {
                REALSXP => SelfArgExpr::ConstReal(*(d as *const f64)),
                INTSXP => SelfArgExpr::ConstInt(*(d as *const i32)),
                LGLSXP => SelfArgExpr::ConstLgl(*(d as *const i32)),
                _ => return None,
            };
            return Some((e, 1, 1));
        }
        match expr.typ() {
            SYMSXP => {
                let idx = shape_syms.iter().position(|&s| s == expr)?;
                let ty = slot_types[idx]?;
                Some((SelfArgExpr::Slot(idx, ty), 1, 1))
            }
            LANGSXP => {
                let head = expr.car();
                if head.typ() != SYMSXP {
                    return None;
                }
                // Static reject if the operator is shadowed by a formal/local.
                // Dynamic enclosure shadowing is checked as a retryable guard in `try_call_hot`.
                if shape_syms.contains(&head) {
                    return None;
                }
                let st = crate::prims::state(cx);
                let off = st.by_sym.get(head)?;
                let def = &st.defs[off];
                let a1 = expr.cdr();
                if a1 == nil || a1.typ() != LISTSXP || a1.tag() != nil {
                    return None;
                }
                if !guard_syms.contains(&head) {
                    guard_syms.push(head);
                }
                if def.name == "(" {
                    if a1.cdr() != nil {
                        return None;
                    }
                    let (e, t, d) = parse_self_arg_expr_bounded(
                        cx,
                        a1.car(),
                        shape_syms,
                        slot_types,
                        guard_syms,
                        max_depth - 1,
                        budget,
                    )?;
                    return Some((e, t.saturating_add(1), d.saturating_add(1)));
                }
                let op = match def.name {
                    "+" => Some(PLUSOP),
                    "-" => Some(MINUSOP),
                    "*" => Some(TIMESOP),
                    "/" => Some(DIVOP),
                    "%%" => Some(MODOP),
                    "%/%" => Some(IDIVOP),
                    _ => None,
                };
                let builtin = ScalarBuiltin::parse(def.name, if a1.cdr() == nil { 1 } else { 2 });
                if op.is_none() && builtin.is_none() {
                    return None;
                }
                let (e1, t1, d1) = parse_self_arg_expr_bounded(
                    cx,
                    a1.car(),
                    shape_syms,
                    slot_types,
                    guard_syms,
                    max_depth - 1,
                    budget,
                )?;
                let a2 = a1.cdr();
                if a2 == nil {
                    if let Some(kind) = builtin {
                        return Some((SelfArgExpr::Builtin(kind, Box::new(e1), None), t1 + 1, d1 + 1));
                    }
                    let op = op?;
                    if op == PLUSOP || op == MINUSOP {
                        return Some((
                            SelfArgExpr::Unary(op, Box::new(e1)),
                            t1.saturating_add(1),
                            d1.saturating_add(1),
                        ));
                    }
                    return None;
                }
                if a2.typ() != LISTSXP || a2.tag() != nil || a2.cdr() != nil {
                    return None;
                }
                let (e2, t2, d2) = parse_self_arg_expr_bounded(
                    cx,
                    a2.car(),
                    shape_syms,
                    slot_types,
                    guard_syms,
                    max_depth - 1,
                    budget,
                )?;
                Some((
                    if let Some(kind) = builtin {
                        SelfArgExpr::Builtin(kind, Box::new(e1), Some(Box::new(e2)))
                    } else {
                        SelfArgExpr::Binary(op?, Box::new(e1), Box::new(e2))
                    },
                    t1.saturating_add(t2).saturating_add(1),
                    d1.max(d2).saturating_add(1),
                ))
            }
            _ => None,
        }
    }
}

fn cl_type(ty: JType) -> Type {
    match ty {
        JType::Real => types::F64,
        _ => types::I32,
    }
}

/// Compile `plan` directly into `inner.active_gen` without rolling over the
/// generation (so nested sub-callees stay co-located in the caller's generation).
///
/// # Safety
/// `fun`, `code`, and `call` must be live objects of `cx`'s isolate, and the
/// top-level caller must have run `inner.prepare_for_compile(cx)` before
/// starting the enclosing compile (`#1332`).
#[cold]
unsafe fn compile_closure_in_active_gen(
    inner: &mut super::EngineInner,
    cx: &Cx,
    fun: Sexp,
    code: Sexp,
    call: Option<Sexp>,
    plan: &ClosurePlan,
    cfg: super::Config,
) -> Option<CompiledClosure> {
    let gen_id = inner.active_gen_id();
    // Compile any non-self pure sub-callees BEFORE touching `inner.cl_ctx`, and
    // derive `sub_callees` guards directly from the emitted children so cached
    // children can never drift from parent guards.
    let mut sub_func_ids: HashMap<usize, FuncId> = HashMap::with_capacity(plan.sub_calls.len());
    let mut emitted_sub_callees: Vec<SubCalleeGuard> = Vec::with_capacity(plan.sub_calls.len());
    for (&pc, sc) in &plan.sub_calls {
        // SAFETY: `sc.fun` and `sc.code` are live objects of this isolate.
        let pc_compiled =
            unsafe { compile_pure_callee(inner, cx, sc.fun, sc.code, sc.code_stamp, sc.nargs, &sc.arg_types, cfg) }?;
        sub_func_ids.insert(pc, pc_compiled.func_id);
        if sc.fun != fun {
            emitted_sub_callees.push(SubCalleeGuard {
                sym: sc.sym,
                code_stamp: sc.code_stamp,
                self_sym: pc_compiled.self_sym,
                guard_syms: pc_compiled.guard_syms,
                free_scalars: pc_compiled.free_scalars,
                sub_callees: pc_compiled.sub_callees,
            });
        } else {
            for sub in pc_compiled.sub_callees {
                if !emitted_sub_callees.iter().any(|g| g.sym == sub.sym && g.code_stamp == sub.code_stamp) {
                    emitted_sub_callees.push(sub);
                }
            }
        }
    }

    let t_clif = super::jit_now();
    // SAFETY: `code` is a live code object.
    let v = unsafe { View::of(code) };
    let ptr_ty = inner.module_mut().target_config().pointer_type();

    // Uniform 5-param signature: `(ctx, a0, a1, a2, a3) -> u64`.
    let mut sig = Signature::new(inner.module_mut().target_config().default_call_conv);
    sig.params.push(AbiParam::new(ptr_ty));
    for _ in 0..MAX_ARGS {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));

    let fn_id = inner.next_fn;
    inner.next_fn += 1;
    let name = format!("robigo_clos_{fn_id}");
    let func_id: FuncId = inner.module_mut().declare_function(&name, Linkage::Local, &sig).ok()?;

    inner.cl_ctx.clear();
    inner.cl_ctx.func.signature = sig;

    let poll_id = inner.helpers().poll_check;
    let pow_id = inner.helpers().r_pow;
    let fmod_id = inner.helpers().myfmod;
    let floor_id = inner.helpers().myfloor;
    let math1_id = inner.helpers().math1;
    let logbase_id = inner.helpers().logbase;
    let self_ref: FuncRef =
        inner.active_gen.module.as_mut().unwrap().declare_func_in_func(func_id, &mut inner.cl_ctx.func);
    let sub_refs: HashMap<usize, FuncRef> = sub_func_ids
        .into_iter()
        .map(|(pc, fid)| {
            (pc, inner.active_gen.module.as_mut().unwrap().declare_func_in_func(fid, &mut inner.cl_ctx.func))
        })
        .collect();
    let poll_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(poll_id, &mut inner.cl_ctx.func);
    let pow_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(pow_id, &mut inner.cl_ctx.func);
    let fmod_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(fmod_id, &mut inner.cl_ctx.func);
    let floor_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(floor_id, &mut inner.cl_ctx.func);
    let math1_ref = inner.active_gen.module.as_mut().unwrap().declare_func_in_func(math1_id, &mut inner.cl_ctx.func);
    let logbase_ref =
        inner.active_gen.module.as_mut().unwrap().declare_func_in_func(logbase_id, &mut inner.cl_ctx.func);

    {
        let mut fb = FunctionBuilder::new(&mut inner.cl_ctx.func, &mut inner.builder_ctx);

        let entry_blk = fb.create_block();
        fb.append_block_params_for_function_params(entry_blk);
        fb.switch_to_block(entry_blk);

        let ctx_ptr = fb.block_params(entry_blk)[0];
        let raw_args = [
            fb.block_params(entry_blk)[1],
            fb.block_params(entry_blk)[2],
            fb.block_params(entry_blk)[3],
            fb.block_params(entry_blk)[4],
        ];

        let bail_blk = fb.create_block();

        // 1. Entry depth-budget, poll-word, and `bc_evalcount` checks.
        let budget = fb.ins().load(types::I32, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_DEPTH_BUDGET);
        let no_budget = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, budget, 0);
        let b_depth_ok = fb.create_block();
        fb.ins().brif(no_budget, bail_blk, &[], b_depth_ok, &[]);
        fb.switch_to_block(b_depth_ok);

        let p_ptr = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_POLL_PTR);
        let poll_val = fb.ins().load(types::I32, MemFlagsData::trusted(), p_ptr, 0);
        let poll_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, poll_val, 0);
        let b_poll_ok = fb.create_block();
        fb.ins().brif(poll_nz, bail_blk, &[], b_poll_ok, &[]);
        fb.switch_to_block(b_poll_ok);

        let cnt = fb.ins().load(types::I32, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_BC_EVALCOUNT);
        let cnt1 = fb.ins().iadd_imm_s(cnt, 1);
        fb.ins().store(MemFlagsData::trusted(), cnt1, ctx_ptr, OFF_CTX_BC_EVALCOUNT);
        let over = fb.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, cnt1, 1023);
        let b_slow_poll = fb.create_block();
        let b_body_init = fb.create_block();
        fb.ins().brif(over, b_slow_poll, &[], b_body_init, &[]);

        fb.switch_to_block(b_slow_poll);
        let cx_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
        let pcall = fb.ins().call(poll_ref, &[cx_p]);
        let need_vm = fb.inst_results(pcall)[0];
        let need_b = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm, 0);
        let b_reset_cnt = fb.create_block();
        fb.ins().brif(need_b, bail_blk, &[], b_reset_cnt, &[]);
        fb.switch_to_block(b_reset_cnt);
        let z32 = fb.ins().iconst(types::I32, 0);
        fb.ins().store(MemFlagsData::trusted(), z32, ctx_ptr, OFF_CTX_BC_EVALCOUNT);
        fb.ins().jump(b_body_init, &[]);

        fb.switch_to_block(b_body_init);

        // 2. Declare Cranelift variables for formals, locals, and VM registers.
        let mut slot_vars: Vec<Option<Variable>> = vec![None; plan.nslots];
        let zero_f64 = fb.ins().f64const(0.0);
        let zero_i32 = fb.ins().iconst(types::I32, 0);
        for k in 0..plan.nslots {
            if let Some(ty) = plan.slot_types[k] {
                let cv = fb.declare_var(cl_type(ty));
                if k < plan.nargs {
                    let v_init = match ty {
                        JType::Real => fb.ins().bitcast(types::F64, MemFlagsData::new(), raw_args[k]),
                        _ => fb.ins().ireduce(types::I32, raw_args[k]),
                    };
                    fb.def_var(cv, v_init);
                } else {
                    let z = if ty == JType::Real { zero_f64 } else { zero_i32 };
                    fb.def_var(cv, z);
                }
                slot_vars[k] = Some(cv);
            }
        }

        let mut reg_f64: Vec<Variable> = Vec::with_capacity(v.nregs);
        let mut reg_i32: Vec<Variable> = Vec::with_capacity(v.nregs);
        for _ in 0..v.nregs {
            let vf = fb.declare_var(types::F64);
            fb.def_var(vf, zero_f64);
            reg_f64.push(vf);
            let vi = fb.declare_var(types::I32);
            fb.def_var(vi, zero_i32);
            reg_i32.push(vi);
        }

        let vis_var = fb.declare_var(types::I8);
        let vis_init = fb.ins().iconst(types::I8, VIS_TRUE as i64);
        fb.def_var(vis_var, vis_init);

        let ins_blks: Vec<Block> = (0..v.nins).map(|_| fb.create_block()).collect();
        fb.ins().jump(ins_blks[0], &[]);

        let read_reg = |fb: &mut FunctionBuilder, r: Reg, ty: JType| -> CValue {
            match ty {
                JType::Real => fb.use_var(reg_f64[r as usize]),
                _ => fb.use_var(reg_i32[r as usize]),
            }
        };
        let write_reg = |fb: &mut FunctionBuilder, r: Reg, ty: JType, val: CValue| match ty {
            JType::Real => fb.def_var(reg_f64[r as usize], val),
            _ => fb.def_var(reg_i32[r as usize], val),
        };
        let emit_jump = |fb: &mut FunctionBuilder, from_pc: usize, tgt: usize| {
            if plan.bail_edges.contains_key(&(from_pc, tgt)) {
                fb.ins().jump(bail_blk, &[]);
                return;
            }
            if let Some(proms) = plan.edge_promotes.get(&(from_pc, tgt)) {
                for &r in proms {
                    let iv = fb.use_var(reg_i32[r as usize]);
                    let fv = emit_int_to_real(fb, iv);
                    fb.def_var(reg_f64[r as usize], fv);
                }
            }
            fb.ins().jump(ins_blks[tgt], &[]);
        };
        let emit_branch_tgt = |fb: &mut FunctionBuilder, from_pc: usize, tgt: usize| -> Block {
            if plan.bail_edges.contains_key(&(from_pc, tgt)) {
                return bail_blk;
            }
            if let Some(proms) = plan.edge_promotes.get(&(from_pc, tgt)) {
                let tramp = fb.create_block();
                let cur = fb.current_block().unwrap();
                fb.switch_to_block(tramp);
                for &r in proms {
                    let iv = fb.use_var(reg_i32[r as usize]);
                    let fv = emit_int_to_real(fb, iv);
                    fb.def_var(reg_f64[r as usize], fv);
                }
                fb.ins().jump(ins_blks[tgt], &[]);
                fb.switch_to_block(cur);
                tramp
            } else {
                ins_blks[tgt]
            }
        };

        // 3. Emit each instruction of the closure body.
        for pc in 0..v.nins {
            fb.switch_to_block(ins_blks[pc]);
            fb.set_srcloc(cranelift_codegen::ir::SourceLoc::new(pc as u32));
            if !plan.reachable[pc] {
                fb.ins().jump(bail_blk, &[]);
                continue;
            }
            // SAFETY: `pc < v.nins`.
            let ins = unsafe { v.at(pc) };
            let rtypes = &plan.reg_types_before[pc];

            match ins.op {
                Op::LdScalar | Op::LdConst => {
                    // SAFETY: plain scalar constant or `R_NilValue`.
                    unsafe {
                        let k = v.k(ins.e);
                        if k != cx.nil().sexp() {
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
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::GetVar => {
                    if ins.f == 0 {
                        let (ty, raw) = plan.free_var_reads[&pc];
                        let val = match ty {
                            JType::Real => fb.ins().f64const(f64::from_bits(raw)),
                            _ => fb.ins().iconst(types::I32, raw as u32 as i32 as i64),
                        };
                        write_reg(&mut fb, ins.a, ty, val);
                    } else {
                        let sidx = ins.f as usize - 1;
                        let ty = plan.slot_types[sidx].unwrap();
                        let val = fb.use_var(slot_vars[sidx].unwrap());
                        write_reg(&mut fb, ins.a, ty, val);
                    }
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::SetVar => {
                    let sidx = ins.f as usize - 1;
                    let ty = plan.slot_types[sidx].unwrap();
                    let val = read_reg(&mut fb, ins.a, ty);
                    fb.def_var(slot_vars[sidx].unwrap(), val);
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::GetFun => {
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::Call => {
                    // Direct native call (either self-recursive or to another pure scalar closure).
                    let (target_ref, exprs, call_ret_ty) = if let Some(sc) = plan.sub_calls.get(&pc) {
                        (sub_refs[&pc], &sc.args, sc.ret_ty)
                    } else {
                        (self_ref, &plan.self_calls[&pc], plan.ret_ty)
                    };
                    let mut call_args = [fb.ins().iconst(types::I64, 0); MAX_ARGS];
                    for (k, ex) in exprs.iter().enumerate() {
                        let val = emit_self_arg(
                            &mut fb,
                            ctx_ptr,
                            ex,
                            &slot_vars,
                            true,
                            bail_blk,
                            pow_ref,
                            fmod_ref,
                            floor_ref,
                            logbase_ref,
                        );
                        call_args[k] = match ex.ty() {
                            JType::Real => fb.ins().bitcast(types::I64, MemFlagsData::new(), val),
                            _ => fb.ins().uextend(types::I64, val),
                        };
                    }
                    // Decrement depth_budget around native call.
                    let cur_b = fb.ins().load(types::I32, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_DEPTH_BUDGET);
                    let dec_b = fb.ins().iadd_imm_s(cur_b, -1);
                    fb.ins().store(MemFlagsData::trusted(), dec_b, ctx_ptr, OFF_CTX_DEPTH_BUDGET);
                    let call =
                        fb.ins().call(target_ref, &[ctx_ptr, call_args[0], call_args[1], call_args[2], call_args[3]]);
                    let res_raw = fb.inst_results(call)[0];
                    fb.ins().store(MemFlagsData::trusted(), cur_b, ctx_ptr, OFF_CTX_DEPTH_BUDGET);

                    // Propagate bail if callee bailed.
                    let st = fb.ins().load(types::I8, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_STATUS);
                    let bailed = fb.ins().icmp_imm_s(IntCC::NotEqual, st, STATUS_OK as i64);
                    let ok_blk = fb.create_block();
                    fb.ins().brif(bailed, bail_blk, &[], ok_blk, &[]);
                    fb.switch_to_block(ok_blk);

                    let res_val = match call_ret_ty {
                        JType::Real => fb.ins().bitcast(types::F64, MemFlagsData::new(), res_raw),
                        _ => fb.ins().ireduce(types::I32, res_raw),
                    };
                    write_reg(&mut fb, ins.a, call_ret_ty, res_val);
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::Arith => {
                    let tb = rtypes[ins.b as usize].unwrap();
                    let tc = rtypes[ins.c as usize].unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let vc = read_reg(&mut fb, ins.c, tc);
                    let res_ty =
                        if tb == JType::Real || tc == JType::Real || ins.g as u8 == DIVOP || ins.g as u8 == POWOP {
                            JType::Real
                        } else {
                            JType::Int
                        };
                    let res = emit_arith(
                        &mut fb,
                        ctx_ptr,
                        ins.g as u8,
                        vb,
                        tb,
                        vc,
                        tc,
                        bail_blk,
                        pow_ref,
                        fmod_ref,
                        floor_ref,
                    );
                    write_reg(&mut fb, ins.a, res_ty, res);
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::Arith1 => {
                    let tb = rtypes[ins.b as usize].unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let res_ty = if tb == JType::Real { JType::Real } else { JType::Int };
                    let res = if ins.g as u8 == PLUSOP {
                        vb
                    } else if tb == JType::Real {
                        fb.ins().fneg(vb)
                    } else {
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
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::CallBuiltin => {
                    let kind = plan.builtins[pc].expect("analyzed builtin");
                    let mut arg = |r: Reg| {
                        let t = rtypes[r as usize].unwrap();
                        (read_reg(&mut fb, r, t), t)
                    };
                    let a = arg(ins.b);
                    let b = (ins.c == 2).then(|| arg(ins.b + 1));
                    let res = kind.emit(&mut fb, ctx_ptr, logbase_ref, a, b, &mut |_| bail_blk);
                    write_reg(&mut fb, ins.a, kind.result(a.1, b.map(|x| x.1)), res);
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::Math1 => {
                    let tb = rtypes[ins.b as usize].unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let arg2 = if ins.c == 2 {
                        let tc = rtypes[(ins.b + 1) as usize].unwrap();
                        Some((read_reg(&mut fb, ins.b + 1, tc), tc))
                    } else {
                        None
                    };
                    let res = emit_math1(&mut fb, ctx_ptr, ins.g, vb, tb, arg2, bail_blk, math1_ref, logbase_ref);
                    write_reg(&mut fb, ins.a, JType::Real, res);
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::Relop => {
                    let tb = rtypes[ins.b as usize].unwrap();
                    let tc = rtypes[ins.c as usize].unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let vc = read_reg(&mut fb, ins.c, tc);
                    let res = emit_relop(&mut fb, ins.g as u8, vb, tb, vc, tc);
                    write_reg(&mut fb, ins.a, JType::Lgl, res);
                    if ins.fl & F_VIS != 0 {
                        let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                        fb.def_var(vis_var, vt);
                    }
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::Not => {
                    let tb = rtypes[ins.b as usize].unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let lgl = emit_to_lgl(&mut fb, vb, tb);
                    let na = fb.ins().iconst(types::I32, NA_LOGICAL as i64);
                    let is_na = fb.ins().icmp(IntCC::Equal, lgl, na);
                    let is_z = fb.ins().icmp_imm_s(IntCC::Equal, lgl, 0);
                    let inv = fb.ins().uextend(types::I32, is_z);
                    let res = fb.ins().select(is_na, na, inv);
                    write_reg(&mut fb, ins.a, JType::Lgl, res);
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::Logic => {
                    let tb = rtypes[ins.b as usize].unwrap();
                    let tc = rtypes[ins.c as usize].unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let lb = emit_to_lgl(&mut fb, vb, tb);
                    let vc = read_reg(&mut fb, ins.c, tc);
                    let lc = emit_to_lgl(&mut fb, vc, tc);
                    let res = emit_logic(&mut fb, ins.g == 1, lb, lc);
                    write_reg(&mut fb, ins.a, JType::Lgl, res);
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::AndOr1 => {
                    let tb = rtypes[ins.b as usize].unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let lb = emit_to_lgl(&mut fb, vb, tb);
                    write_reg(&mut fb, ins.a, JType::Lgl, lb);
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    let dec_val = if ins.c == 1 { 0 } else { 1 };
                    let dec = fb.ins().icmp_imm_s(IntCC::Equal, lb, dec_val);
                    let taken_blk = emit_branch_tgt(&mut fb, pc, ins.target());
                    let fall_blk = emit_branch_tgt(&mut fb, pc, pc + 1);
                    fb.ins().brif(dec, taken_blk, &[], fall_blk, &[]);
                }
                Op::AndOr2 => {
                    let tb = rtypes[ins.b as usize].unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let lb = emit_to_lgl(&mut fb, vb, tb);
                    let prev = read_reg(&mut fb, ins.a, JType::Lgl);
                    let decides = if ins.c == 1 {
                        let is_z = fb.ins().icmp_imm_s(IntCC::Equal, lb, 0);
                        let is_na = fb.ins().icmp_imm_s(IntCC::Equal, lb, NA_LOGICAL as i64);
                        fb.ins().bor(is_z, is_na)
                    } else {
                        fb.ins().icmp_imm_s(IntCC::NotEqual, lb, 0)
                    };
                    let res = fb.ins().select(decides, lb, prev);
                    write_reg(&mut fb, ins.a, JType::Lgl, res);
                    let vt = fb.ins().iconst(types::I8, VIS_TRUE as i64);
                    fb.def_var(vis_var, vt);
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::BrFalse => {
                    let tb = rtypes[ins.b as usize].unwrap();
                    let vb = read_reg(&mut fb, ins.b, tb);
                    let false_blk = emit_branch_tgt(&mut fb, pc, ins.target());
                    let cont_blk = emit_branch_tgt(&mut fb, pc, pc + 1);
                    match tb {
                        JType::Lgl | JType::Int => {
                            let is_na = fb.ins().icmp_imm_s(IntCC::Equal, vb, NA_LOGICAL as i64);
                            let check_blk = fb.create_block();
                            fb.ins().brif(is_na, bail_blk, &[], check_blk, &[]);
                            fb.switch_to_block(check_blk);
                            let is_false = fb.ins().icmp_imm_s(IntCC::Equal, vb, 0);
                            fb.ins().brif(is_false, false_blk, &[], cont_blk, &[]);
                        }
                        JType::Real => {
                            let is_nan = fb.ins().fcmp(FloatCC::Unordered, vb, vb);
                            let check_blk = fb.create_block();
                            fb.ins().brif(is_nan, bail_blk, &[], check_blk, &[]);
                            fb.switch_to_block(check_blk);
                            let z = fb.ins().f64const(0.0);
                            let is_false = fb.ins().fcmp(FloatCC::Equal, vb, z);
                            fb.ins().brif(is_false, false_blk, &[], cont_blk, &[]);
                        }
                        _ => unreachable!(),
                    }
                }
                Op::Jmp => {
                    emit_jump(&mut fb, pc, ins.target());
                }
                Op::BackJmp => {
                    let p_ptr = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_POLL_PTR);
                    let poll_val = fb.ins().load(types::I32, MemFlagsData::trusted(), p_ptr, 0);
                    let poll_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, poll_val, 0);
                    let after_poll = fb.create_block();
                    fb.ins().brif(poll_nz, bail_blk, &[], after_poll, &[]);
                    fb.switch_to_block(after_poll);
                    let cnt = fb.ins().load(types::I32, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_BC_EVALCOUNT);
                    let cnt1 = fb.ins().iadd_imm_s(cnt, 1);
                    fb.ins().store(MemFlagsData::trusted(), cnt1, ctx_ptr, OFF_CTX_BC_EVALCOUNT);
                    let over = fb.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, cnt1, 1023);
                    let slow_poll = fb.create_block();
                    let tgt_blk = emit_branch_tgt(&mut fb, pc, ins.target());
                    fb.ins().brif(over, slow_poll, &[], tgt_blk, &[]);
                    fb.switch_to_block(slow_poll);
                    let cx_p = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_CTX_CX);
                    let call = fb.ins().call(poll_ref, &[cx_p]);
                    let need_vm = fb.inst_results(call)[0];
                    let need_b = fb.ins().icmp_imm_s(IntCC::NotEqual, need_vm, 0);
                    let reset_blk = fb.create_block();
                    fb.ins().brif(need_b, bail_blk, &[], reset_blk, &[]);
                    fb.switch_to_block(reset_blk);
                    let z = fb.ins().iconst(types::I32, 0);
                    fb.ins().store(MemFlagsData::trusted(), z, ctx_ptr, OFF_CTX_BC_EVALCOUNT);
                    fb.ins().jump(tgt_blk, &[]);
                }
                Op::Move => {
                    if let Some(t) = rtypes[ins.b as usize] {
                        let val = read_reg(&mut fb, ins.b, t);
                        write_reg(&mut fb, ins.a, t, val);
                    }
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::SetVis => {
                    let vv = fb.ins().iconst(types::I8, if ins.g != 0 { VIS_TRUE } else { VIS_FALSE } as i64);
                    fb.def_var(vis_var, vv);
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::Clear | Op::ClearRange | Op::Nop | Op::Resume | Op::BaseGuard => {
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::SpecialFn if ins.a == crate::ir::NO_REG => {
                    emit_jump(&mut fb, pc, pc + 1);
                }
                Op::Ret | Op::Return => {
                    let rt = rtypes[ins.b as usize].unwrap();
                    if rt != plan.ret_ty {
                        fb.ins().jump(bail_blk, &[]);
                        continue;
                    }
                    let val = read_reg(&mut fb, ins.b, plan.ret_ty);
                    let raw = match plan.ret_ty {
                        JType::Real => fb.ins().bitcast(types::I64, MemFlagsData::new(), val),
                        _ => fb.ins().uextend(types::I64, val),
                    };
                    let vis = if ins.op == Op::Ret && ins.g == 1 {
                        fb.ins().iconst(types::I8, VIS_TRUE as i64)
                    } else if ins.op == Op::Ret && ins.g == 2 {
                        fb.ins().iconst(types::I8, VIS_FALSE as i64)
                    } else {
                        fb.use_var(vis_var)
                    };
                    fb.ins().store(MemFlagsData::trusted(), vis, ctx_ptr, OFF_CTX_VISIBLE);
                    fb.ins().return_(&[raw]);
                }
                _ => unreachable!(),
            }
        }

        // Bail block: set `status = STATUS_BAIL` and return 0.
        fb.switch_to_block(bail_blk);
        let st_bail = fb.ins().iconst(types::I8, STATUS_BAIL as i64);
        fb.ins().store(MemFlagsData::trusted(), st_bail, ctx_ptr, OFF_CTX_STATUS);
        let z64 = fb.ins().iconst(types::I64, 0);
        fb.ins().return_(&[z64]);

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
    // SAFETY: `raw_ptr` is finalized Cranelift code matching `ClosureFn`.
    let code_ptr: ClosureFn = unsafe { std::mem::transmute(raw_ptr) };
    // SAFETY: `code` is a live verified code object.
    let code_stamp = unsafe { crate::code::stamp(code) };
    let meta_idx = if let Some(reg) = crate::framestate::registry(cx) {
        // SAFETY: `plan.self_sym` and `call` are live objects.
        let fname = unsafe { crate::framestate::resolve_closure_name(cx, plan.self_sym, call) };
        let name_id = reg.intern_name(&fname);
        // SAFETY: `fun` is a live CLOSXP.
        let def_span = unsafe { crate::framestate::closure_def_span(cx, reg, fun) };
        // SAFETY: `code` is a live verified bytecode object.
        let vm_spans = unsafe { crate::framestate::collect_code_vm_spans(cx, reg, code, def_span) };
        let frame = crate::framestate::LogicalFrameId { code_stamp, name_id, span: def_span };
        let slots: Vec<crate::framestate::SlotRecipe> = plan
            .slot_types
            .iter()
            .enumerate()
            .filter_map(|(k, opt)| {
                opt.map(|ty| crate::framestate::SlotRecipe {
                    vm_reg: k as u16,
                    jtype: ty as u8,
                    loc: crate::framestate::ValueLoc::FrameSlot(k as u16),
                })
            })
            .collect();
        let deopt = crate::framestate::DeoptTable {
            recipes: Box::new([crate::framestate::DeoptRecipe {
                vm_pc: 0,
                frame,
                visible: VIS_TRUE,
                slots: slots.into_boxed_slice(),
            }]),
        };
        let pc_map = crate::framestate::build_pc_map(&srclocs, &vm_spans, def_span, &deopt);
        reg.register_native(crate::framestate::NativeCodeMeta {
            start_pc: raw_ptr as usize,
            end_pc: (raw_ptr as usize).saturating_add(code_size),
            kind: crate::framestate::NativeCodeKind::Closure,
            frame,
            pc_map,
            inline_sites: Box::new([]),
            deopt,
        })
    } else {
        crate::framestate::NO_INDEX
    };

    inner.register_compiled_fn(code_bytes, meta_idx);

    Some(CompiledClosure {
        gen_id,
        func_id,
        code_ptr,
        meta_idx,
        code_stamp,
        ret_ty: plan.ret_ty,
        lgl_fresh: plan.lgl_fresh,
        self_sym: plan.self_sym,
        guard_syms: plan.guard_syms.clone(),
        free_scalars: plan.free_scalars.clone(),
        sub_callees: emitted_sub_callees,
        fresh_result: plan.fresh_result,
        fresh_or_arg: plan.fresh_or_arg,
        eval_ticks: 0,
        eval_depth_req: 0,
        watched: cx.watched_changes(),
    })
}

#[allow(clippy::too_many_arguments)]
fn emit_self_arg(
    fb: &mut FunctionBuilder,
    ctx_ptr: CValue,
    ex: &SelfArgExpr,
    slot_vars: &[Option<Variable>],
    bc_arith: bool,
    bail: Block,
    pow_ref: FuncRef,
    fmod_ref: FuncRef,
    floor_ref: FuncRef,
    logbase_ref: FuncRef,
) -> CValue {
    match ex {
        SelfArgExpr::ConstReal(d) => fb.ins().f64const(*d),
        SelfArgExpr::ConstInt(i) => fb.ins().iconst(types::I32, *i as i64),
        SelfArgExpr::ConstLgl(l) => fb.ins().iconst(types::I32, *l as i64),
        SelfArgExpr::Slot(idx, _) => fb.use_var(slot_vars[*idx].unwrap()),
        SelfArgExpr::Builtin(kind, a, b) => {
            let mut arg = |e: &SelfArgExpr| {
                (
                    emit_self_arg(fb, ctx_ptr, e, slot_vars, bc_arith, bail, pow_ref, fmod_ref, floor_ref, logbase_ref),
                    e.ty(),
                )
            };
            let left = arg(a);
            let right = b.as_deref().map(arg);
            kind.emit(fb, ctx_ptr, logbase_ref, left, right, &mut |_| bail)
        }
        SelfArgExpr::Unary(op, inner) => {
            let v =
                emit_self_arg(fb, ctx_ptr, inner, slot_vars, bc_arith, bail, pow_ref, fmod_ref, floor_ref, logbase_ref);
            let t = inner.ty();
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
        SelfArgExpr::Binary(op, a, b) => {
            let va =
                emit_self_arg(fb, ctx_ptr, a, slot_vars, bc_arith, bail, pow_ref, fmod_ref, floor_ref, logbase_ref);
            let vb =
                emit_self_arg(fb, ctx_ptr, b, slot_vars, bc_arith, bail, pow_ref, fmod_ref, floor_ref, logbase_ref);
            let ta = a.ty();
            let tb = b.ty();
            // Promote to real if needed by emit_arith_mode.
            let _ = emit_int_to_real;
            emit_arith_mode(fb, ctx_ptr, *op, va, ta, vb, tb, bc_arith, bail, pow_ref, fmod_ref, floor_ref)
        }
    }
}
