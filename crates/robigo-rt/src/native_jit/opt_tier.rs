#![allow(unsafe_code)]

use super::abi::{JType, LglProv, STATUS_DEOPT, STATUS_OK, VIS_FALSE, VIS_KEEP, VIS_TRUE};
use super::closures::MAX_ARGS;
use super::deopt::{DeoptFrame, MaterializedSlot, materialize_and_resume};
use super::opt_ir::{
    BlockId, DeoptId, DeoptState, FrameSnapshot, InlinedCalleeMeta, LOGIC_AND, LOGIC_OR, OptFunction, OptOp,
    OptSlotValue, OptTerm, OptType, ValueId, arith_result_ty, check_refinement,
};
use super::{Engine, EngineInner, RejectReason, ensure_engine, jit_now};
use crate::code::View;
use crate::ir::{F_CLR_B, F_CLR_C, Op, Profile, Reg};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{AbiParam, Block, InstBuilder, MemFlagsData, Signature, Value as CValue, types};
use cranelift_frontend::FunctionBuilder;
use cranelift_module::{FuncId, Linkage, Module};
use robigo_heap::Sexp;
use robigo_heap::extra;
use robigo_heap::types::*;
use robigo_rtbuiltins::kernel::arith::{DIVOP, MINUSOP, NA_INTEGER, NA_REAL, PLUSOP, TIMESOP};
use robigo_rtbuiltins::kernel::relop::{EQOP, GEOP, GTOP, LEOP, LTOP, NEOP};
use robigo_rtcore::{Cx, RResult, Slot};
use std::collections::HashMap;
use std::ptr::NonNull;

const MAX_INLINE_DEPTH: u16 = 3;

/// Minimum call count in `HotTable` before compiling a specialized contextual
/// version in the G8 optimizing tier (`#1299`). Set above typical package-load
/// startup helper counts so `base`/`utils`/`stats` startup triggers zero
/// Cranelift compiles while hot loops (`n >= 1000`) compile well before steady
/// state. (`cfg.eager` still compiles on call 1 for tests.)
pub(crate) const OPT_CLOSURE_THRESHOLD: u32 = 256;

const OPT_SECONDARY_CTX_THRESHOLD: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OptDispatch {
    Handled,
    Retry,
    RejectClosure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OptClosureKey {
    pub stamp: u64,
    pub ctx: crate::feedback::CallContext,
    pub policy: robigo_rtcore::NumericPolicy,
}

#[repr(C)]
pub(crate) struct OptCtx {
    /// Thin pointer to an exclusive `&mut Cx` on the caller's stack for
    /// non-collecting effect helpers (`<<-`, free reads).
    pub cx: *mut (),
    /// Live `CLOENV` addresses indexed by `frame_depth` (`0..=MAX_INLINE_DEPTH`),
    /// populated fresh on every entry so moving GC never invalidates compiled code.
    pub enclos_table: *const u64,
    pub status: u8,
    pub visible: u8,
    pub _pad: u16,
    pub deopt_id: u32,
    pub free_out: u64,
}

const OFF_OPT_CX: i32 = std::mem::offset_of!(OptCtx, cx) as i32;
const OFF_OPT_ENCLOS_TABLE: i32 = std::mem::offset_of!(OptCtx, enclos_table) as i32;
const OFF_OPT_STATUS: i32 = std::mem::offset_of!(OptCtx, status) as i32;
const OFF_OPT_VISIBLE: i32 = std::mem::offset_of!(OptCtx, visible) as i32;
const OFF_OPT_DEOPT_ID: i32 = std::mem::offset_of!(OptCtx, deopt_id) as i32;
const OFF_OPT_FREE_OUT: i32 = std::mem::offset_of!(OptCtx, free_out) as i32;

type OptClosureFn = unsafe extern "C" fn(*mut OptCtx, *mut u64, u64, u64, u64, u64) -> u64;

pub struct CompiledOptClosure {
    pub(crate) gen_id: u64,
    code_ptr: OptClosureFn,
    pub(crate) meta_idx: u32,
    pub(crate) opt_fn: OptFunction,
    pub(crate) spill_len: usize,
    pub(crate) spill_map: HashMap<ValueId, usize>,
    pub eligible_deopt_steps: usize,
    pub(crate) guard_syms: Vec<Sexp>,
    pub(crate) watched: u64,
    /// Exact `(formal_idx, text)` bindings for constant-string / default-string
    /// specializations so dispatch never trusts a 32-bit hash alone (`#1299`).
    pub(crate) expected_const_strs: Vec<(usize, String)>,
    /// True iff any instruction performs `<<-` (`WriteSuperVar`), in which case
    /// non-literal caller arguments (`SYMSXP`/`LANGSXP`) must not be forced
    /// eagerly before entry because `<<-` can mutate variables they read.
    pub(crate) has_super_assign: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct OptArgInput {
    pub ty: OptType,
    pub raw_bits: u64,
    pub slot_state: MaterializedSlot,
}

struct LowerFrame {
    code_stamp: u64,
    depth: u16,
    nargs: u16,
    nslots: u16,
    /// Current SSA values in VM registers (`None` = dead/empty).
    regs: Vec<Option<(OptSlotValue, OptType)>>,
    slots: Vec<Option<(OptSlotValue, OptType)>>,
    /// Order in which local slots (`>= nargs`) were first assigned, for GNU R
    /// `ls(sorted = FALSE)` fidelity.
    local_def_order: Vec<u16>,
    fun_regs: Vec<Option<(Sexp, Sexp, Sexp, u64)>>,
}

impl LowerFrame {
    fn snapshot(&self, vm_pc: u32, dst_reg: Option<u16>) -> FrameSnapshot {
        let mut snap_slots = Vec::with_capacity(self.nslots as usize);
        // Formals `0..nargs` in order.
        for k in 0..self.nargs {
            let sv = match self.slots[k as usize] {
                Some((v, _)) => v,
                None => OptSlotValue::DelayedArg(k),
            };
            snap_slots.push((k, sv));
        }
        // Assigned locals in exact definition order.
        for &slot_idx in &self.local_def_order {
            if let Some((v, _)) = self.slots[slot_idx as usize] {
                snap_slots.push((slot_idx, v));
            }
        }
        let mut snap_regs = Vec::new();
        for (r, opt) in self.regs.iter().enumerate() {
            if let Some((sv, _)) = opt {
                snap_regs.push((r as u16, *sv));
            }
        }
        FrameSnapshot {
            code_stamp: self.code_stamp,
            depth: self.depth,
            vm_pc,
            dst_reg,
            nargs: self.nargs,
            nslots: self.nslots,
            slots: snap_slots,
            regs: snap_regs,
        }
    }
}

struct Lowerer<'a> {
    cx: &'a Cx,
    opt_fn: OptFunction,
    guard_syms: Vec<Sexp>,
    force_deopt_step: Option<usize>,
    step_counter: usize,
    committed_ret_ty: Option<OptType>,
    committed_ret_lgl_fresh: Option<bool>,
}

impl<'a> Lowerer<'a> {
    fn capture_deopt(&mut self, outer_frames: &[FrameSnapshot], cur: &LowerFrame, vm_pc: u32, visible: u8) -> DeoptId {
        let mut frames = Vec::with_capacity(outer_frames.len() + 1);
        frames.extend_from_slice(outer_frames);
        frames.push(cur.snapshot(vm_pc, None));
        self.opt_fn.add_deopt(DeoptState { frames, visible })
    }

    fn maybe_inject_force_deopt(
        &mut self,
        blk: BlockId,
        outer_frames: &[FrameSnapshot],
        cur: &LowerFrame,
        vm_pc: u32,
        visible: u8,
    ) {
        let step = self.step_counter;
        self.step_counter += 1;
        if self.force_deopt_step == Some(step) {
            let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
            self.opt_fn.push_inst(blk, OptType::Void, vm_pc, cur.depth, OptOp::ForceDeopt(did));
        }
    }

    fn materialize_val(
        &mut self,
        blk: BlockId,
        sv: OptSlotValue,
        ty: OptType,
        vm_pc: u32,
        depth: u16,
    ) -> Option<ValueId> {
        match sv {
            OptSlotValue::Val(v) => Some(v),
            OptSlotValue::ConstReal(d) => {
                Some(self.opt_fn.push_inst(blk, OptType::Real, vm_pc, depth, OptOp::ConstReal(d)))
            }
            OptSlotValue::ConstInt(i) => {
                Some(self.opt_fn.push_inst(blk, OptType::Int, vm_pc, depth, OptOp::ConstInt(i)))
            }
            OptSlotValue::ConstLgl(l) => {
                Some(self.opt_fn.push_inst(blk, OptType::Lgl, vm_pc, depth, OptOp::ConstLgl(l)))
            }
            OptSlotValue::ConstLglFresh(l) => {
                let vid = self.opt_fn.push_inst(blk, OptType::Lgl, vm_pc, depth, OptOp::ConstLgl(l));
                self.opt_fn.set_lgl_prov(vid, LglProv::Fresh);
                Some(vid)
            }
            OptSlotValue::ConstNil => Some(self.opt_fn.push_inst(blk, OptType::Nil, vm_pc, depth, OptOp::ConstNil)),
            OptSlotValue::ConstStr(idx) => {
                Some(self.opt_fn.push_inst(blk, OptType::Str, vm_pc, depth, OptOp::ConstStr(idx)))
            }
            _ => {
                let _ = ty;
                None
            }
        }
    }

    /// Lower a straight-line/branching `Profile::Bc` closure body starting at
    /// `start_pc = 0`, returning `(ret_val, ret_ty, ret_vis, exit_blk)` when
    /// inlining a callee, or terminating blocks directly for the root closure.
    ///
    /// To keep SSA dominance airtight without phi-node insertion complexity in
    /// the vertical slice, any control-flow join that falls back or exceeds
    /// simple if/else lowers cleanly to a verified mid-closure `OptTerm::Deopt`
    /// at the exact target `vm_pc`!
    #[allow(clippy::too_many_arguments)]
    unsafe fn lower_region(
        &mut self,
        blk: BlockId,
        fun: Sexp,
        code: Sexp,
        outer_frames: &[FrameSnapshot],
        cur: &mut LowerFrame,
        mut pc: usize,
        mut visible: u8,
        inlining_into: Option<&mut Option<(ValueId, OptType, BlockId)>>,
    ) -> Result<(), RejectReason> {
        // SAFETY: `code` is a live verified `Code` object.
        let v = unsafe { View::of(code) };
        let nil = self.cx.nil().sexp();
        let mut cur_blk = blk;
        let mut steps_budget = 512usize;

        while pc < v.nins && steps_budget > 0 {
            steps_budget -= 1;
            // SAFETY: `pc < v.nins`.
            let ins = unsafe { v.at(pc) };
            let vm_pc = pc as u32;

            if !matches!(ins.op, Op::Clear | Op::ClearRange | Op::Nop | Op::Resume | Op::SpecialFn) {
                self.maybe_inject_force_deopt(cur_blk, outer_frames, cur, vm_pc, visible);
            }

            let clear_bc = |frame: &mut LowerFrame| {
                if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                    frame.regs[ins.b as usize] = None;
                }
                if ins.fl & F_CLR_C != 0 && ins.c != ins.a {
                    frame.regs[ins.c as usize] = None;
                }
            };

            match ins.op {
                Op::LdScalar | Op::LdConst => {
                    // SAFETY: constant pool index.
                    let k = unsafe { v.k(ins.e) };
                    if k == nil {
                        cur.regs[ins.a as usize] = Some((OptSlotValue::ConstNil, OptType::Nil));
                    // SAFETY: `k` is a live constant in `v`.
                    } else if unsafe { opt_plain_scalar(k) } {
                        // SAFETY: plain scalar payload.
                        let (sv, ty) = unsafe {
                            let d = k.inline_data();
                            match k.typ() {
                                REALSXP => (OptSlotValue::ConstReal(*(d as *const f64)), OptType::Real),
                                INTSXP => (OptSlotValue::ConstInt(*(d as *const i32)), OptType::Int),
                                LGLSXP => (OptSlotValue::ConstLgl(*(d as *const i32)), OptType::Lgl),
                                _ => {
                                    let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                                    self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                                    return Ok(());
                                }
                            }
                        };
                        cur.regs[ins.a as usize] = Some((sv, ty));
                    // SAFETY: `k` is a live constant in `v`.
                    } else if let Some(s) = unsafe { extract_plain_ascii_str(self.cx, k) } {
                        let idx = self.opt_fn.intern_const_str(&s);
                        cur.regs[ins.a as usize] = Some((OptSlotValue::ConstStr(idx), OptType::Str));
                    } else {
                        // Non-scalar constant (e.g. vector): deopt cleanly at `vm_pc`!
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    cur.fun_regs[ins.a as usize] = None;
                    pc += 1;
                }
                Op::GetVar => {
                    if ins.f == 0 {
                        // Free scalar read from closure's enclosure (e.g. `hits <<- hits + 1L`).
                        // SAFETY: symbol constant.
                        let sym = unsafe { v.k(ins.e) };
                        // SAFETY: `sym` is immortal, `fun.tag()` is live `CLOENV`.
                        let probed = unsafe {
                            match self.cx.var_lookup_raw(sym, fun.tag()) {
                                robigo_rtcore::RawBinding::Value(val) if opt_plain_scalar(val) => match val.typ() {
                                    REALSXP => Some(OptType::Real),
                                    INTSXP => Some(OptType::Int),
                                    LGLSXP => Some(OptType::Lgl),
                                    _ => None,
                                },
                                _ => None,
                            }
                        };
                        let pre_deopt = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        if let Some(expected) = probed {
                            let vid = self.opt_fn.push_inst(
                                cur_blk,
                                expected,
                                vm_pc,
                                cur.depth,
                                OptOp::ReadFreeScalar { sym, expected, deopt: pre_deopt },
                            );
                            if expected == OptType::Lgl {
                                self.opt_fn.set_lgl_prov(vid, LglProv::Unknown);
                            }
                            cur.regs[ins.a as usize] = Some((OptSlotValue::Val(vid), expected));
                            cur.fun_regs[ins.a as usize] = None;
                            pc += 1;
                        } else {
                            self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(pre_deopt);
                            return Ok(());
                        }
                    } else if (ins.f as usize) > cur.nslots as usize {
                        // Overflow slot: deopt cleanly at `vm_pc`!
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    } else {
                        let slot = ins.f as usize - 1;
                        match cur.slots[slot] {
                            Some((sv, ty)) if ty.is_unboxed_scalar() || matches!(ty, OptType::Str | OptType::Nil) => {
                                cur.regs[ins.a as usize] = Some((sv, ty));
                                cur.fun_regs[ins.a as usize] = None;
                                pc += 1;
                            }
                            _ => {
                                // Unforced delayed formal, missing, or unbound local:
                                // deopt cleanly at `vm_pc` so VM forces/errors verbatim!
                                let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                                self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                                return Ok(());
                            }
                        }
                    }
                }
                Op::SetVar => {
                    if ins.f == 0 || (ins.f as usize) > cur.nslots as usize {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let slot = ins.f - 1;
                    let Some((sv, ty)) = cur.regs[ins.a as usize] else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if !ty.is_unboxed_scalar() {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let Some(val) = self.materialize_val(cur_blk, sv, ty, vm_pc, cur.depth) else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if ty == OptType::Lgl && self.opt_fn.lgl_prov(val) == LglProv::Unknown {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    // Record local definition order on first assignment.
                    if slot >= cur.nargs && !cur.local_def_order.contains(&slot) {
                        cur.local_def_order.push(slot);
                    }
                    cur.slots[slot as usize] = Some((OptSlotValue::Val(val), ty));
                    let post_deopt = self.capture_deopt(outer_frames, cur, vm_pc + 1, visible);
                    self.opt_fn.push_inst(
                        cur_blk,
                        OptType::Void,
                        vm_pc,
                        cur.depth,
                        OptOp::WriteSlot { slot, val, post_deopt },
                    );
                    pc += 1;
                }
                Op::SetVar2 => {
                    // `<<-` super-assignment: real observable side effect!
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    let Some((sv, ty)) = cur.regs[ins.a as usize] else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if !ty.is_unboxed_scalar() {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let Some(val) = self.materialize_val(cur_blk, sv, ty, vm_pc, cur.depth) else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if ty == OptType::Lgl && self.opt_fn.lgl_prov(val) == LglProv::Unknown {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    // Pre-deopt resumes AT `vm_pc` (before store commits);
                    // Post-deopt resumes STRICTLY PAST `vm_pc` (`vm_pc + 1`, never replaying store!).
                    let pre_deopt = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                    let post_deopt = self.capture_deopt(outer_frames, cur, vm_pc + 1, visible);
                    self.opt_fn.push_inst(
                        cur_blk,
                        OptType::Void,
                        vm_pc,
                        cur.depth,
                        OptOp::WriteSuperVar { sym, val, pre_deopt, post_deopt },
                    );
                    // Allow forced-deopt right AFTER the committed `<<-` store too!
                    self.maybe_inject_force_deopt(cur_blk, outer_frames, cur, vm_pc + 1, visible);
                    pc += 1;
                }
                Op::Arith => {
                    let op = ins.g as u8;
                    if !matches!(op, PLUSOP | MINUSOP | TIMESOP | DIVOP) {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let (Some((sv_b, tb)), Some((sv_c, tc))) = (cur.regs[ins.b as usize], cur.regs[ins.c as usize])
                    else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if !tb.is_unboxed_scalar() || !tc.is_unboxed_scalar() {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let pre_deopt = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                    let Some(lhs) = self.materialize_val(cur_blk, sv_b, tb, vm_pc, cur.depth) else {
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(pre_deopt);
                        return Ok(());
                    };
                    let Some(rhs) = self.materialize_val(cur_blk, sv_c, tc, vm_pc, cur.depth) else {
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(pre_deopt);
                        return Ok(());
                    };
                    let res_ty = arith_result_ty(op, tb, tc);
                    let vid = self.opt_fn.push_inst(
                        cur_blk,
                        res_ty,
                        vm_pc,
                        cur.depth,
                        OptOp::Arith { op, lhs, rhs, deopt: pre_deopt },
                    );
                    clear_bc(cur);
                    cur.regs[ins.a as usize] = Some((OptSlotValue::Val(vid), res_ty));
                    cur.fun_regs[ins.a as usize] = None;
                    pc += 1;
                }
                Op::Arith1 => {
                    let op = ins.g as u8;
                    if !matches!(op, PLUSOP | MINUSOP) {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let Some((sv_b, tb)) = cur.regs[ins.b as usize] else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if !tb.is_unboxed_scalar() {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let Some(val) = self.materialize_val(cur_blk, sv_b, tb, vm_pc, cur.depth) else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    let res_ty = if tb == OptType::Real { OptType::Real } else { OptType::Int };
                    let vid = self.opt_fn.push_inst(cur_blk, res_ty, vm_pc, cur.depth, OptOp::Arith1 { op, val });
                    clear_bc(cur);
                    cur.regs[ins.a as usize] = Some((OptSlotValue::Val(vid), res_ty));
                    cur.fun_regs[ins.a as usize] = None;
                    pc += 1;
                }
                Op::Relop => {
                    let op = ins.g as u8;
                    let (Some((sv_b, tb)), Some((sv_c, tc))) = (cur.regs[ins.b as usize], cur.regs[ins.c as usize])
                    else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    // Contextual string-literal constant folding (`label == "zz"`, `label == "bc"`).
                    if matches!(op, EQOP | NEOP)
                        && let (OptSlotValue::ConstStr(s1), OptSlotValue::ConstStr(s2)) = (sv_b, sv_c)
                    {
                        let eq = s1 == s2;
                        let res = if op == EQOP { eq } else { !eq };
                        clear_bc(cur);
                        // R: relop.c:string_relop allocates a fresh LGLSXP(1).
                        cur.regs[ins.a as usize] = Some((OptSlotValue::ConstLglFresh(i32::from(res)), OptType::Lgl));
                        cur.fun_regs[ins.a as usize] = None;
                        pc += 1;
                        continue;
                    }
                    if !matches!(op, EQOP | NEOP | LTOP | LEOP | GEOP | GTOP)
                        || !tb.is_unboxed_scalar()
                        || !tc.is_unboxed_scalar()
                    {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let Some(lhs) = self.materialize_val(cur_blk, sv_b, tb, vm_pc, cur.depth) else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    let Some(rhs) = self.materialize_val(cur_blk, sv_c, tc, vm_pc, cur.depth) else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    let vid =
                        self.opt_fn.push_inst(cur_blk, OptType::Lgl, vm_pc, cur.depth, OptOp::Relop { op, lhs, rhs });
                    // R: eval.c:FastRelop2 (`ScalarLogical`) for numeric-numeric;
                    // relop.c:do_relop_dflt (`allocVector`) when either operand is logical.
                    let prov = if tb == OptType::Lgl || tc == OptType::Lgl { LglProv::Fresh } else { LglProv::Shared };
                    self.opt_fn.set_lgl_prov(vid, prov);
                    clear_bc(cur);
                    cur.regs[ins.a as usize] = Some((OptSlotValue::Val(vid), OptType::Lgl));
                    cur.fun_regs[ins.a as usize] = None;
                    pc += 1;
                }
                Op::Not => {
                    let Some((sv_b, tb)) = cur.regs[ins.b as usize] else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if !tb.is_unboxed_scalar() {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let Some(val) = self.materialize_val(cur_blk, sv_b, tb, vm_pc, cur.depth) else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    let vid = self.opt_fn.push_inst(cur_blk, OptType::Lgl, vm_pc, cur.depth, OptOp::Not(val));
                    // R: logic.c:lnot (`ScalarLogical`) for Lgl, lunary (`allocVector`) for numeric.
                    let prov = if tb == OptType::Lgl { LglProv::Shared } else { LglProv::Fresh };
                    self.opt_fn.set_lgl_prov(vid, prov);
                    clear_bc(cur);
                    cur.regs[ins.a as usize] = Some((OptSlotValue::Val(vid), OptType::Lgl));
                    cur.fun_regs[ins.a as usize] = None;
                    pc += 1;
                }
                Op::Logic => {
                    let op = ins.g as u8;
                    if !matches!(op, LOGIC_AND | LOGIC_OR) {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let (Some((sv_b, tb)), Some((sv_c, tc))) = (cur.regs[ins.b as usize], cur.regs[ins.c as usize])
                    else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if !tb.is_int_or_lgl() || !tc.is_int_or_lgl() {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let Some(lhs) = self.materialize_val(cur_blk, sv_b, tb, vm_pc, cur.depth) else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    let Some(rhs) = self.materialize_val(cur_blk, sv_c, tc, vm_pc, cur.depth) else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    let vid =
                        self.opt_fn.push_inst(cur_blk, OptType::Lgl, vm_pc, cur.depth, OptOp::Logic { op, lhs, rhs });
                    // R: logic.c:lbinary allocates a fresh LGLSXP(1).
                    self.opt_fn.set_lgl_prov(vid, LglProv::Fresh);
                    clear_bc(cur);
                    cur.regs[ins.a as usize] = Some((OptSlotValue::Val(vid), OptType::Lgl));
                    cur.fun_regs[ins.a as usize] = None;
                    pc += 1;
                }
                Op::BaseGuard => {
                    // SAFETY: call constant whose CAR is a symbol.
                    let call = unsafe { v.k(ins.e) };
                    // SAFETY: live `LANGSXP` constant.
                    let sym = unsafe { call.car() };
                    if !self.guard_syms.contains(&sym) {
                        self.guard_syms.push(sym);
                    }
                    let pre_deopt = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                    self.opt_fn.push_inst(
                        cur_blk,
                        OptType::Void,
                        vm_pc,
                        cur.depth,
                        OptOp::GuardBase { sym, deopt: pre_deopt },
                    );
                    pc += 1;
                }
                Op::BrFalse => {
                    let Some((sv_b, tb)) = cur.regs[ins.b as usize] else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if !tb.is_unboxed_scalar() {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    // Dead-branch elimination when condition folded to a compile-time constant!
                    if let OptSlotValue::ConstLgl(c) | OptSlotValue::ConstLglFresh(c) = sv_b
                        && c != NA_INTEGER
                    {
                        if ins.fl & F_CLR_B != 0 {
                            cur.regs[ins.b as usize] = None;
                        }
                        pc = if c != 0 { pc + 1 } else { ins.target() };
                        continue;
                    }
                    let deopt_na = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                    let Some(cond) = self.materialize_val(cur_blk, sv_b, tb, vm_pc, cur.depth) else {
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(deopt_na);
                        return Ok(());
                    };
                    if ins.fl & F_CLR_B != 0 {
                        cur.regs[ins.b as usize] = None;
                    }
                    let false_tgt = ins.target();
                    let then_blk = self.opt_fn.add_block(OptTerm::Deopt(deopt_na));
                    let else_blk = self.opt_fn.add_block(OptTerm::Deopt(deopt_na));
                    self.opt_fn.blocks[cur_blk.0 as usize].term =
                        OptTerm::Branch { cond, then_blk, else_blk, deopt_na };

                    // If we are inside an inlined callee, deopt cleanly on the
                    // taken/fallthrough branch if complex; for root closures,
                    // lower BOTH arms recursively (tree-shaped SSA, 100% dominating!).
                    if inlining_into.is_some() {
                        let then_deopt = self.capture_deopt(outer_frames, cur, (pc + 1) as u32, visible);
                        let else_deopt = self.capture_deopt(outer_frames, cur, false_tgt as u32, visible);
                        self.opt_fn.blocks[then_blk.0 as usize].term = OptTerm::Deopt(then_deopt);
                        self.opt_fn.blocks[else_blk.0 as usize].term = OptTerm::Deopt(else_deopt);
                        return Ok(());
                    }

                    let mut else_frame = LowerFrame {
                        code_stamp: cur.code_stamp,
                        depth: cur.depth,
                        nargs: cur.nargs,
                        nslots: cur.nslots,
                        regs: cur.regs.clone(),
                        slots: cur.slots.clone(),
                        local_def_order: cur.local_def_order.clone(),
                        fun_regs: cur.fun_regs.clone(),
                    };
                    // Lower `then` arm (`pc + 1`) and `else` arm (`false_tgt`).
                    // SAFETY: caller's contract on `fun` and `code`.
                    unsafe {
                        self.lower_region(then_blk, fun, code, outer_frames, cur, pc + 1, visible, None)?;
                        self.lower_region(
                            else_blk,
                            fun,
                            code,
                            outer_frames,
                            &mut else_frame,
                            false_tgt,
                            visible,
                            None,
                        )?;
                    }
                    return Ok(());
                }
                Op::Jmp => {
                    let tgt = ins.target();
                    if tgt <= pc {
                        // Backward jump (loop): deopt cleanly at loop head!
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    pc = tgt;
                }
                Op::GetFun => {
                    // SAFETY: symbol constant.
                    let sym = unsafe { v.k(ins.e) };
                    // SAFETY: `fun.tag()` is `fun`'s live enclosure.
                    let target_fun = unsafe { self.cx.fun_lookup_raw(sym, fun.tag()) };
                    let mut inline_target = None;
                    if let Some(tf) = target_fun {
                        // SAFETY: `tf` is a live function object.
                        if unsafe { is_base_invisible(self.cx, tf) } {
                            if !self.guard_syms.contains(&sym) {
                                self.guard_syms.push(sym);
                            }
                            let pre_deopt = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                            self.opt_fn.push_inst(
                                cur_blk,
                                OptType::Void,
                                vm_pc,
                                cur.depth,
                                OptOp::GuardBase { sym, deopt: pre_deopt },
                            );
                            inline_target = Some((sym, tf, Sexp::NULL, 0));
                        } else if cur.depth < MAX_INLINE_DEPTH {
                            let st = crate::prims::state(self.cx);
                            // SAFETY: `tf` is a live function object.
                            unsafe {
                                if tf.typ() == CLOSXP
                                    && tf.extra() & extra::closure::DEBUG_BITS == 0
                                    && tf != fun
                                    && (crate::jit::compiled(tf) || st.forced == Some(Profile::Bc))
                                {
                                    let c = tf.aux();
                                    if crate::code::is_closure_code(self.cx, c, Profile::Bc, tf.car()) {
                                        inline_target = Some((sym, tf, c, crate::code::stamp(c)));
                                    }
                                }
                            }
                        }
                    }
                    if let Some(it) = inline_target {
                        cur.fun_regs[ins.a as usize] = Some(it);
                        cur.regs[ins.a as usize] = Some((OptSlotValue::FunLookup(sym), OptType::Boxed));
                        pc += 1;
                    } else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                }
                Op::Call => {
                    let Some((csym, cfun, ccode, cstamp)) = cur.fun_regs[ins.b as usize] else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    // Handle guarded `base::invisible(x)` calls directly!
                    // SAFETY: `cfun` is a live function object; `v.k(ins.e)` is live call expr.
                    if ccode.is_null() && unsafe { is_base_invisible(self.cx, cfun) } {
                        // SAFETY: live call constant.
                        let call_expr = unsafe { v.k(ins.e) };
                        // SAFETY: walk 0 or 1 unnamed arg of `invisible(...)`.
                        let inv_arg = unsafe {
                            let a = call_expr.cdr();
                            if a == nil {
                                Some((OptSlotValue::ConstNil, OptType::Nil))
                            } else if a.typ() == LISTSXP && a.tag() == nil && a.cdr() == nil {
                                let expr = a.car();
                                if expr == nil {
                                    Some((OptSlotValue::ConstNil, OptType::Nil))
                                } else if opt_plain_scalar(expr) {
                                    let d = expr.inline_data();
                                    match expr.typ() {
                                        REALSXP => Some((OptSlotValue::ConstReal(*(d as *const f64)), OptType::Real)),
                                        INTSXP => Some((OptSlotValue::ConstInt(*(d as *const i32)), OptType::Int)),
                                        LGLSXP => Some((OptSlotValue::ConstLgl(*(d as *const i32)), OptType::Lgl)),
                                        _ => None,
                                    }
                                } else if expr.typ() == SYMSXP {
                                    // Local slot or free scalar in closure's enclosure (e.g. `invisible(bal)`).
                                    let mut found = None;
                                    if v.shape.typ() == VECSXP {
                                        let n = v.shape.std_len() as usize;
                                        let p = v.shape.std_data() as *const Sexp;
                                        for k in 0..n {
                                            if *p.add(k) == expr {
                                                found = cur.slots[k];
                                                break;
                                            }
                                        }
                                    }
                                    if found.is_some() {
                                        found
                                    } else {
                                        match self.cx.var_lookup_raw(expr, fun.tag()) {
                                            robigo_rtcore::RawBinding::Value(val) if opt_plain_scalar(val) => {
                                                let expected = match val.typ() {
                                                    REALSXP => Some(OptType::Real),
                                                    INTSXP => Some(OptType::Int),
                                                    LGLSXP => Some(OptType::Lgl),
                                                    _ => None,
                                                };
                                                expected.map(|ty| {
                                                    let pre_deopt =
                                                        self.capture_deopt(outer_frames, cur, vm_pc, visible);
                                                    let vid = self.opt_fn.push_inst(
                                                        cur_blk,
                                                        ty,
                                                        vm_pc,
                                                        cur.depth,
                                                        OptOp::ReadFreeScalar {
                                                            sym: expr,
                                                            expected: ty,
                                                            deopt: pre_deopt,
                                                        },
                                                    );
                                                    if ty == OptType::Lgl {
                                                        self.opt_fn.set_lgl_prov(vid, LglProv::Unknown);
                                                    }
                                                    (OptSlotValue::Val(vid), ty)
                                                })
                                            }
                                            _ => None,
                                        }
                                    }
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        };
                        if let Some(pair) = inv_arg {
                            if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                                cur.regs[ins.b as usize] = None;
                                cur.fun_regs[ins.b as usize] = None;
                            }
                            cur.regs[ins.a as usize] = Some(pair);
                            cur.fun_regs[ins.a as usize] = None;
                            visible = VIS_FALSE;
                            self.opt_fn.push_inst(cur_blk, OptType::Void, vm_pc, cur.depth, OptOp::SetVis(false));
                            pc += 1;
                            continue;
                        }
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    // Try to inline this callee! Parse positional scalar/var args.
                    // SAFETY: call constant.
                    let call_expr = unsafe { v.k(ins.e) };
                    // SAFETY: `cfun`, `ccode`, `call_expr` are live objects.
                    let inlined = unsafe {
                        self.try_inline_call(
                            cur_blk,
                            code,
                            cur,
                            outer_frames,
                            pc,
                            ins.a,
                            ins.e,
                            visible,
                            csym,
                            cfun,
                            ccode,
                            cstamp,
                            call_expr,
                        )?
                    };
                    match inlined {
                        InlineOutcome::Returned { val: ret_val, ty: ret_ty, exit_blk: next_blk } => {
                            if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                                cur.regs[ins.b as usize] = None;
                                cur.fun_regs[ins.b as usize] = None;
                            }
                            let ret_sv = if ret_ty == OptType::Nil {
                                OptSlotValue::ConstNil
                            } else {
                                OptSlotValue::Val(ret_val)
                            };
                            cur.regs[ins.a as usize] = Some((ret_sv, ret_ty));
                            cur.fun_regs[ins.a as usize] = None;
                            cur_blk = next_blk;
                            pc += 1;
                        }
                        InlineOutcome::AlwaysDeopts => {
                            return Ok(());
                        }
                        InlineOutcome::NotInlined => {
                            return Err(RejectReason::CallTarget);
                        }
                    }
                }
                Op::Move => {
                    cur.regs[ins.a as usize] = cur.regs[ins.b as usize];
                    cur.fun_regs[ins.a as usize] = cur.fun_regs[ins.b as usize];
                    pc += 1;
                }
                Op::Clear => {
                    cur.regs[ins.a as usize] = None;
                    cur.fun_regs[ins.a as usize] = None;
                    pc += 1;
                }
                Op::ClearRange => {
                    for r in ins.a..ins.b {
                        cur.regs[r as usize] = None;
                        cur.fun_regs[r as usize] = None;
                    }
                    pc += 1;
                }
                Op::SetVis => {
                    visible = if ins.g != 0 { VIS_TRUE } else { VIS_FALSE };
                    self.opt_fn.push_inst(cur_blk, OptType::Void, vm_pc, cur.depth, OptOp::SetVis(ins.g != 0));
                    pc += 1;
                }
                Op::Nop | Op::Resume => {
                    pc += 1;
                }
                Op::SpecialFn if ins.a == crate::ir::NO_REG => {
                    pc += 1;
                }
                Op::CallBuiltin
                    if ins.c == 1
                        && ins.fl & crate::ir::F_NAMES == 0
                        // SAFETY: `v.k(ins.f)` is live builtin constant.
                        && unsafe { is_base_invisible(self.cx, v.k(ins.f)) } =>
                {
                    if let Some(pair) = cur.regs[ins.b as usize] {
                        if ins.fl & F_CLR_B != 0 && ins.b != ins.a {
                            cur.regs[ins.b as usize] = None;
                        }
                        cur.regs[ins.a as usize] = Some(pair);
                        cur.fun_regs[ins.a as usize] = None;
                        visible = VIS_FALSE;
                        self.opt_fn.push_inst(cur_blk, OptType::Void, vm_pc, cur.depth, OptOp::SetVis(false));
                        pc += 1;
                    } else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                }
                Op::Ret | Op::Return => {
                    let Some((sv, ty)) = cur.regs[ins.b as usize] else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    if !ty.is_unboxed_scalar() && !matches!(ty, OptType::Nil | OptType::Str) {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    let Some(val) = self.materialize_val(cur_blk, sv, ty, vm_pc, cur.depth) else {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    };
                    let ret_vis = if ins.op == Op::Ret && ins.g == 1 {
                        VIS_TRUE
                    } else if ins.op == Op::Ret && ins.g == 2 {
                        VIS_FALSE
                    } else {
                        visible
                    };
                    if let Some(slot_out) = inlining_into {
                        *slot_out = Some((val, ty, cur_blk));
                        return Ok(());
                    }
                    // Callers decode `raw_res` via the single `opt_fn.ret_ty`;
                    // mixed return types across branches would mis-decode, so
                    // deopt instead of committing a conflicting return type.
                    if let Some(prev_ty) = self.committed_ret_ty
                        && prev_ty != ty
                    {
                        let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                        return Ok(());
                    }
                    if ty == OptType::Lgl {
                        let Some(is_fresh) = self.opt_fn.lgl_prov(val).is_fresh() else {
                            let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                            self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                            return Ok(());
                        };
                        if let Some(prev_f) = self.committed_ret_lgl_fresh
                            && prev_f != is_fresh
                        {
                            let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                            self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                            return Ok(());
                        }
                        self.committed_ret_lgl_fresh = Some(is_fresh);
                        self.opt_fn.ret_lgl_fresh = is_fresh;
                    }
                    self.committed_ret_ty = Some(ty);
                    self.opt_fn.ret_ty = ty;
                    self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Return { val, visible: ret_vis };
                    return Ok(());
                }
                _ => {
                    let did = self.capture_deopt(outer_frames, cur, vm_pc, visible);
                    self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
                    return Ok(());
                }
            }
        }

        // Fallback if PC ran past end or budget exhausted.
        let did = self.capture_deopt(outer_frames, cur, pc.min(v.nins.saturating_sub(1)) as u32, visible);
        self.opt_fn.blocks[cur_blk.0 as usize].term = OptTerm::Deopt(did);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn try_inline_call(
        &mut self,
        blk: BlockId,
        caller_code: Sexp,
        caller: &LowerFrame,
        outer_frames: &[FrameSnapshot],
        call_pc: usize,
        dst_reg: Reg,
        call_const_idx: u16,
        visible: u8,
        csym: Sexp,
        cfun: Sexp,
        ccode: Sexp,
        cstamp: u64,
        call_expr: Sexp,
    ) -> Result<InlineOutcome, RejectReason> {
        // SAFETY: `ccode` is a live `Code` object.
        let cv = unsafe { View::of(ccode) };
        // SAFETY: `caller_code` is a live `Code` object.
        let caller_v = unsafe { View::of(caller_code) };
        if cv.profile != Profile::Bc || cv.nregs > 32 || cv.nins > 128 {
            return Ok(InlineOutcome::NotInlined);
        }
        let nil = self.cx.nil().sexp();
        let dots = crate::prims::state(self.cx).syms.dots;
        // Count callee formals (exact positional, no `...`).
        let mut cnargs = 0usize;
        // SAFETY: `cfun.car()` is callee's live formals pairlist.
        unsafe {
            let mut f = cfun.car();
            while f != nil {
                if cnargs >= MAX_ARGS || f.typ() != LISTSXP || f.tag() == dots {
                    return Ok(InlineOutcome::NotInlined);
                }
                cnargs += 1;
                f = f.cdr();
            }
        }
        // SAFETY: `cv.shape` is callee's live VECSXP shape.
        if unsafe { cv.shape.typ() } != VECSXP {
            return Ok(InlineOutcome::NotInlined);
        }
        // SAFETY: live VECSXP.
        let cnslots = unsafe { cv.shape.std_len() as usize };
        if cnslots < cnargs || cnslots > 16 {
            return Ok(InlineOutcome::NotInlined);
        }
        // Read caller's shape symbols to resolve simple symbol arguments in `call_expr`.
        // SAFETY: `caller_v.shape` is live VECSXP.
        let caller_syms: Vec<Sexp> = unsafe {
            if caller_v.shape.typ() != VECSXP {
                return Ok(InlineOutcome::NotInlined);
            }
            let n = caller_v.shape.std_len() as usize;
            let p = caller_v.shape.std_data() as *const Sexp;
            (0..n).map(|k| *p.add(k)).collect()
        };

        // Evaluate positional call arguments from caller's current SSA state.
        let mut callee_slots: Vec<Option<(OptSlotValue, OptType)>> = vec![None; cnslots];
        let mut arg_idx = 0usize;
        // SAFETY: walk `call_expr`'s argument pairlist.
        unsafe {
            let mut a = call_expr.cdr();
            while a != nil {
                if a.typ() != LISTSXP || a.tag() != nil || arg_idx >= cnargs {
                    return Ok(InlineOutcome::NotInlined);
                }
                let expr = a.car();
                if opt_plain_scalar(expr) {
                    let d = expr.inline_data();
                    let pair = match expr.typ() {
                        REALSXP => (OptSlotValue::ConstReal(*(d as *const f64)), OptType::Real),
                        INTSXP => (OptSlotValue::ConstInt(*(d as *const i32)), OptType::Int),
                        LGLSXP => (OptSlotValue::ConstLgl(*(d as *const i32)), OptType::Lgl),
                        _ => return Ok(InlineOutcome::NotInlined),
                    };
                    callee_slots[arg_idx] = Some(pair);
                } else if expr.typ() == SYMSXP {
                    let Some(slot_i) = caller_syms.iter().position(|&s| s == expr) else {
                        return Ok(InlineOutcome::NotInlined);
                    };
                    let Some((sv, ty)) = caller.slots[slot_i] else {
                        return Ok(InlineOutcome::NotInlined);
                    };
                    if !ty.is_unboxed_scalar() {
                        return Ok(InlineOutcome::NotInlined);
                    }
                    callee_slots[arg_idx] = Some((sv, ty));
                } else {
                    return Ok(InlineOutcome::NotInlined);
                }
                arg_idx += 1;
                a = a.cdr();
            }
        }
        if arg_idx != cnargs {
            return Ok(InlineOutcome::NotInlined);
        }

        let callee_depth = caller.depth + 1;
        // Record inlined callee metadata (immortal symbol + stable stamp only,
        // zero movable heap pointers!) so runtime deopt validates & materializes
        // its `RCNTXT` safely across moving GC.
        self.opt_fn.inlined_callees.push(InlinedCalleeMeta {
            frame_depth: callee_depth,
            parent_depth: caller.depth,
            code_stamp: cstamp,
            call_vm_pc: call_pc as u32,
            call_const_idx,
            callee_sym: csym,
            nargs: cnargs as u16,
            nslots: cnslots as u16,
        });

        // Snapshot caller frame at continuation `call_pc + 1` with `dst_reg = Some(dst_reg)`!
        let mut callee_outer = Vec::with_capacity(outer_frames.len() + 1);
        callee_outer.extend_from_slice(outer_frames);
        callee_outer.push(caller.snapshot((call_pc + 1) as u32, Some(dst_reg)));

        let mut callee_frame = LowerFrame {
            code_stamp: cstamp,
            depth: callee_depth,
            nargs: cnargs as u16,
            nslots: cnslots as u16,
            regs: vec![None; cv.nregs],
            slots: callee_slots,
            local_def_order: Vec::new(),
            fun_regs: vec![None; cv.nregs],
        };
        let mut ret_info: Option<(ValueId, OptType, BlockId)> = None;
        // SAFETY: `cfun` and `ccode` are live.
        unsafe {
            self.lower_region(blk, cfun, ccode, &callee_outer, &mut callee_frame, 0, VIS_TRUE, Some(&mut ret_info))?;
        }
        let _ = visible;
        Ok(match ret_info {
            Some((val, ty, exit_blk)) => InlineOutcome::Returned { val, ty, exit_blk },
            None => InlineOutcome::AlwaysDeopts,
        })
    }
}

enum InlineOutcome {
    NotInlined,
    Returned { val: ValueId, ty: OptType, exit_blk: BlockId },
    AlwaysDeopts,
}

struct LoweredOptClosure {
    opt_fn: OptFunction,
    guard_syms: Vec<Sexp>,
    eligible_deopt_steps: usize,
}

/// Verify `opt_fn` before optimization, run `optimize()`, verify again, and
/// under `debug_assertions` or `cfg.verify` assert `check_refinement`.
fn check_opt_ir_invariants(opt_fn: &mut OptFunction, cfg: super::Config) -> Result<(), RejectReason> {
    let check_ir = cfg!(debug_assertions) || cfg.verify;
    if let Err(e) = opt_fn.verify() {
        if check_ir {
            panic!("robigo-opt-ir: pre-opt verification failed: {e:?}");
        }
        return Err(RejectReason::CodegenFailed);
    }
    let before_opt = check_ir.then(|| opt_fn.clone());
    opt_fn.optimize();
    if let Err(e) = opt_fn.verify() {
        if check_ir {
            panic!("robigo-opt-ir: post-opt verification failed: {e:?}");
        }
        return Err(RejectReason::CodegenFailed);
    }
    if let Some(ref before) = before_opt
        && let Err(e) = check_refinement(before, opt_fn)
    {
        panic!("robigo-opt-ir: optimization refinement check failed: {e:?}");
    }
    Ok(())
}

/// Lower a closure to pre-optimization [`OptFunction`] IR for testing.
///
/// # Safety
/// `fun` and `code` must be live objects of `cx`'s isolate.
#[cold]
pub unsafe fn lower_opt_closure_for_test(
    cx: &mut Cx,
    fun: Sexp,
    code: Sexp,
    arg_types: &[OptType],
    force_deopt_step: Option<usize>,
) -> Result<OptFunction, RejectReason> {
    // SAFETY: caller guarantees `fun` and `code` are live objects of `cx`'s isolate.
    let lowered = unsafe { lower_opt_closure_inner(cx, fun, code, arg_types, force_deopt_step)? };
    Ok(lowered.opt_fn)
}

/// # Safety
/// `fun` and `code` must be live objects of `cx`'s isolate.
#[cold]
unsafe fn lower_opt_closure_inner(
    cx: &mut Cx,
    fun: Sexp,
    code: Sexp,
    arg_types: &[OptType],
    force_deopt_step: Option<usize>,
) -> Result<LoweredOptClosure, RejectReason> {
    // SAFETY: `code` is a live `Code` object.
    let v = unsafe { View::of(code) };
    if v.profile != Profile::Bc || v.nregs > 32 || v.nins > 256 || arg_types.len() > MAX_ARGS {
        return Err(RejectReason::SizeOrArity);
    }
    let nil = cx.nil().sexp();
    let dots = crate::prims::state(cx).syms.dots;
    let mut nargs = 0usize;
    // SAFETY: `fun.car()` is live formals pairlist.
    unsafe {
        let mut f = fun.car();
        while f != nil {
            if nargs >= MAX_ARGS || f.typ() != LISTSXP || f.tag() == dots {
                return Err(RejectReason::SizeOrArity);
            }
            nargs += 1;
            f = f.cdr();
        }
    }
    if nargs != arg_types.len() {
        return Err(RejectReason::SizeOrArity);
    }
    // SAFETY: `v.shape` is live VECSXP.
    if unsafe { v.shape.typ() } != VECSXP {
        return Err(RejectReason::SizeOrArity);
    }
    // SAFETY: live VECSXP.
    let nslots = unsafe { v.shape.std_len() as usize };
    if nslots < nargs || nslots > 16 {
        return Err(RejectReason::SizeOrArity);
    }

    let mut opt_fn = OptFunction::new(v.stamp, nargs as u16, nslots as u16, arg_types.to_vec(), OptType::Real);
    let entry_blk = opt_fn.add_block(OptTerm::Return { val: ValueId(0), visible: VIS_TRUE });

    let mut root_slots: Vec<Option<(OptSlotValue, OptType)>> = vec![None; nslots];
    for (k, &ty) in arg_types.iter().enumerate() {
        if ty.is_unboxed_scalar() {
            let pid = opt_fn.push_inst(entry_blk, ty, 0, 0, OptOp::Param(k as u16));
            if ty == OptType::Lgl {
                opt_fn.set_lgl_prov(pid, LglProv::Unknown);
            }
            root_slots[k] = Some((OptSlotValue::Val(pid), ty));
        } else {
            // Delayed / non-scalar formal: stays `None` (captured as `DelayedArg(k)` on deopt!).
            root_slots[k] = None;
        }
    }

    let mut root_frame = LowerFrame {
        code_stamp: v.stamp,
        depth: 0,
        nargs: nargs as u16,
        nslots: nslots as u16,
        regs: vec![None; v.nregs],
        slots: root_slots,
        local_def_order: Vec::new(),
        fun_regs: vec![None; v.nregs],
    };

    let mut lowerer = Lowerer {
        cx,
        opt_fn,
        guard_syms: Vec::new(),
        force_deopt_step,
        step_counter: 0,
        committed_ret_ty: None,
        committed_ret_lgl_fresh: None,
    };
    // SAFETY: `fun` and `code` are live.
    unsafe {
        lowerer.lower_region(entry_blk, fun, code, &[], &mut root_frame, 0, VIS_TRUE, None)?;
    }

    Ok(LoweredOptClosure {
        opt_fn: lowerer.opt_fn,
        guard_syms: lowerer.guard_syms,
        eligible_deopt_steps: lowerer.step_counter,
    })
}

/// # Safety
/// `fun` and `code` must be live objects of `cx`'s isolate.
#[cold]
pub unsafe fn compile_opt_closure_for_test(
    cx: &mut Cx,
    fun: Sexp,
    code: Sexp,
    call: Option<Sexp>,
    arg_types: &[OptType],
    force_deopt_step: Option<usize>,
) -> Result<CompiledOptClosure, RejectReason> {
    let t_analyze = jit_now();
    // SAFETY: caller guarantees `fun` and `code` are live objects of `cx`'s isolate.
    let mut lowered = unsafe { lower_opt_closure_inner(cx, fun, code, arg_types, force_deopt_step)? };

    let cfg = crate::prims::state(cx).native_jit_cfg.get();
    check_opt_ir_invariants(&mut lowered.opt_fn, cfg)?;

    let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
    ensure_engine(cx);
    let eng = cx.ext::<Engine>().expect("robigo: native JIT engine");
    let mut inner = eng.inner.borrow_mut();
    inner.stats.analyze_ns += analyze_ns;

    // SAFETY: `fun`, `code`, `call` are live.
    let compiled = unsafe {
        compile_opt_ir_to_cranelift(
            &mut inner,
            cx,
            fun,
            code,
            call,
            lowered.opt_fn,
            lowered.guard_syms,
            lowered.eligible_deopt_steps,
            cfg,
        )
    }
    .ok_or(RejectReason::CodegenFailed)?;
    inner.stats.closures_compiled += 1;
    Ok(compiled)
}

#[allow(clippy::too_many_arguments)]
unsafe fn compile_opt_ir_to_cranelift(
    inner: &mut EngineInner,
    cx: &Cx,
    fun: Sexp,
    code: Sexp,
    call: Option<Sexp>,
    opt_fn: OptFunction,
    guard_syms: Vec<Sexp>,
    eligible_deopt_steps: usize,
    cfg: super::Config,
) -> Option<CompiledOptClosure> {
    if inner.prepare_for_compile(cx) != super::engine::PrepareOutcome::Proceed {
        return None;
    }
    let gen_id = inner.active_gen_id();
    let t_clif = jit_now();

    // Assign a stable spill slot to every `ValueId` referenced by any `DeoptState`.
    let mut spill_map: HashMap<ValueId, usize> = HashMap::new();
    let mut val_types: HashMap<ValueId, OptType> = HashMap::new();
    let mut param_map: HashMap<ValueId, u16> = HashMap::new();
    for blk in &opt_fn.blocks {
        for inst in &blk.insts {
            val_types.insert(inst.id, inst.ty);
            if let OptOp::Param(k) = inst.op {
                param_map.insert(inst.id, k);
            }
        }
    }
    for ds in &opt_fn.deopts {
        for frame in &ds.frames {
            for &(_, sv) in frame.slots.iter().chain(frame.regs.iter()) {
                if let OptSlotValue::Val(vid) = sv {
                    // Reject compilation if any non-Param `LglProv::Unknown` value
                    // (e.g. a free logical read) is live at a deopt point, so
                    // `resolve_opt_slot` can reconstruct every live `Lgl` faithfully.
                    if val_types.get(&vid) == Some(&OptType::Lgl)
                        && opt_fn.lgl_prov(vid) == LglProv::Unknown
                        && !param_map.contains_key(&vid)
                    {
                        return None;
                    }
                    if !spill_map.contains_key(&vid) {
                        let idx = spill_map.len();
                        spill_map.insert(vid, idx);
                    }
                }
            }
        }
    }
    let spill_len = spill_map.len().max(1);

    let ptr_ty = inner.module_mut().target_config().pointer_type();
    let mut sig = Signature::new(inner.module_mut().target_config().default_call_conv);
    // (opt_ctx, spill_buf, a0, a1, a2, a3) -> u64
    sig.params.push(AbiParam::new(ptr_ty));
    sig.params.push(AbiParam::new(ptr_ty));
    for _ in 0..MAX_ARGS {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));

    let fn_id = inner.next_fn;
    inner.next_fn += 1;
    let name = format!("robigo_opt_clos_{fn_id}");
    let func_id: FuncId = inner.module_mut().declare_function(&name, Linkage::Local, &sig).ok()?;

    inner.cl_ctx.clear();
    inner.cl_ctx.func.signature = sig;

    let super_assign_id = inner.helpers().super_assign_scalar;
    let read_free_id = inner.helpers().read_free_scalar;
    let super_assign_ref =
        inner.active_gen.module.as_mut().unwrap().declare_func_in_func(super_assign_id, &mut inner.cl_ctx.func);
    let read_free_ref =
        inner.active_gen.module.as_mut().unwrap().declare_func_in_func(read_free_id, &mut inner.cl_ctx.func);

    {
        let mut fb = FunctionBuilder::new(&mut inner.cl_ctx.func, &mut inner.builder_ctx);
        let cl_blocks: Vec<Block> = (0..opt_fn.blocks.len()).map(|_| fb.create_block()).collect();
        let entry_blk = cl_blocks[0];
        fb.append_block_params_for_function_params(entry_blk);
        fb.switch_to_block(entry_blk);
        let ctx_ptr = fb.block_params(entry_blk)[0];
        let spill_ptr = fb.block_params(entry_blk)[1];
        let raw_args = [
            fb.block_params(entry_blk)[2],
            fb.block_params(entry_blk)[3],
            fb.block_params(entry_blk)[4],
            fb.block_params(entry_blk)[5],
        ];

        let mut cvals: HashMap<ValueId, CValue> = HashMap::new();
        let mut deopt_blocks: Vec<(Block, DeoptId)> = Vec::new();

        let to_raw64 = |fb: &mut FunctionBuilder, v: CValue, ty: OptType| -> CValue {
            match ty {
                OptType::Real => fb.ins().bitcast(types::I64, MemFlagsData::new(), v),
                OptType::Int | OptType::Lgl => fb.ins().uextend(types::I64, v),
                OptType::Str => v,
                _ => fb.ins().iconst(types::I64, 0),
            }
        };

        let to_f64 = |fb: &mut FunctionBuilder, v: CValue, ty: OptType| -> CValue {
            match ty {
                OptType::Real => v,
                OptType::Int | OptType::Lgl => {
                    let is_na = fb.ins().icmp_imm_s(IntCC::Equal, v, NA_INTEGER as i64);
                    let conv = fb.ins().fcvt_from_sint(types::F64, v);
                    let na_f = fb.ins().f64const(NA_REAL);
                    fb.ins().select(is_na, na_f, conv)
                }
                _ => fb.ins().f64const(NA_REAL),
            }
        };

        let emit_deopt_jump = |fb: &mut FunctionBuilder,
                               did: DeoptId,
                               cvals: &HashMap<ValueId, CValue>,
                               val_types: &HashMap<ValueId, OptType>,
                               spill_map: &HashMap<ValueId, usize>,
                               deopt_blocks: &mut Vec<(Block, DeoptId)>|
         -> Block {
            let db = fb.create_block();
            deopt_blocks.push((db, did));
            // Spill values needed by `did` right at the dominating point!
            let ds = &opt_fn.deopts[did.0 as usize];
            let mut spilled: Vec<usize> = Vec::new();
            for frame in &ds.frames {
                for &(_, sv) in frame.slots.iter().chain(frame.regs.iter()) {
                    if let OptSlotValue::Val(vid) = sv
                        && let Some(&sidx) = spill_map.get(&vid)
                        && !spilled.contains(&sidx)
                        && let Some(&cv) = cvals.get(&vid)
                    {
                        spilled.push(sidx);
                        let raw = to_raw64(fb, cv, val_types[&vid]);
                        fb.ins().store(MemFlagsData::trusted(), raw, spill_ptr, (sidx * 8) as i32);
                    }
                }
            }
            db
        };

        // Compute reverse post-order of blocks reachable from entry (stopping a
        // block's outgoing CFG edges at `ForceDeopt` so dead blocks downstream
        // of a forced deopt are never emitted with undefined SSA operands).
        let mut visited = vec![false; opt_fn.blocks.len()];
        let mut postorder: Vec<usize> = Vec::with_capacity(opt_fn.blocks.len());
        fn dfs_rpo(bi: usize, opt_fn: &OptFunction, visited: &mut [bool], postorder: &mut Vec<usize>) {
            if visited[bi] {
                return;
            }
            visited[bi] = true;
            let blk = &opt_fn.blocks[bi];
            let has_force_deopt = blk.insts.iter().any(|i| matches!(i.op, OptOp::ForceDeopt(_)));
            if !has_force_deopt {
                match blk.term {
                    OptTerm::Jump(t) => dfs_rpo(t.0 as usize, opt_fn, visited, postorder),
                    OptTerm::Branch { then_blk, else_blk, .. } => {
                        dfs_rpo(else_blk.0 as usize, opt_fn, visited, postorder);
                        dfs_rpo(then_blk.0 as usize, opt_fn, visited, postorder);
                    }
                    OptTerm::Return { .. } | OptTerm::Deopt(_) => {}
                }
            }
            postorder.push(bi);
        }
        dfs_rpo(0, &opt_fn, &mut visited, &mut postorder);
        postorder.reverse();

        for bi in postorder {
            let blk = &opt_fn.blocks[bi];
            fb.switch_to_block(cl_blocks[bi]);
            let mut terminated = false;
            for inst in &blk.insts {
                fb.set_srcloc(cranelift_codegen::ir::SourceLoc::new(inst.vm_pc));
                match inst.op {
                    OptOp::ConstReal(d) => {
                        cvals.insert(inst.id, fb.ins().f64const(d));
                    }
                    OptOp::ConstInt(i) | OptOp::ConstLgl(i) => {
                        cvals.insert(inst.id, fb.ins().iconst(types::I32, i as i64));
                    }
                    OptOp::ConstNil => {
                        cvals.insert(inst.id, fb.ins().iconst(types::I64, 0));
                    }
                    OptOp::ConstStr(idx) => {
                        cvals.insert(inst.id, fb.ins().iconst(types::I64, idx as i64));
                    }
                    OptOp::Param(k) => {
                        let raw = raw_args[k as usize];
                        let cv = match inst.ty {
                            OptType::Real => fb.ins().bitcast(types::F64, MemFlagsData::new(), raw),
                            OptType::Int | OptType::Lgl => fb.ins().ireduce(types::I32, raw),
                            _ => raw,
                        };
                        cvals.insert(inst.id, cv);
                    }
                    OptOp::ReadSlot(_) | OptOp::GuardBase { .. } | OptOp::GuardType { .. } | OptOp::SetVis(_) => {}
                    OptOp::ReadFreeScalar { sym, expected, deopt } => {
                        let db = emit_deopt_jump(&mut fb, deopt, &cvals, &val_types, &spill_map, &mut deopt_blocks);
                        let cont_blk = fb.create_block();
                        let cx_val = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_OPT_CX);
                        let enclos_tbl = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_OPT_ENCLOS_TABLE);
                        let enclos_c = fb.ins().load(
                            types::I64,
                            MemFlagsData::trusted(),
                            enclos_tbl,
                            (inst.frame_depth * 8) as i32,
                        );
                        let sym_c = fb.ins().iconst(types::I64, sym.addr() as i64);
                        let jtype_c = fb.ins().iconst(types::I32, expected.to_jtype_byte() as i64);
                        let out_ptr = fb.ins().iadd_imm_s(ctx_ptr, OFF_OPT_FREE_OUT as i64);
                        let call_ins = fb.ins().call(read_free_ref, &[cx_val, enclos_c, sym_c, jtype_c, out_ptr]);
                        let ok = fb.inst_results(call_ins)[0];
                        fb.ins().brif(ok, cont_blk, &[], db, &[]);
                        fb.switch_to_block(cont_blk);
                        let raw = fb.ins().load(types::I64, MemFlagsData::trusted(), ctx_ptr, OFF_OPT_FREE_OUT);
                        let cv = match expected {
                            OptType::Real => fb.ins().bitcast(types::F64, MemFlagsData::new(), raw),
                            OptType::Int | OptType::Lgl => fb.ins().ireduce(types::I32, raw),
                            _ => raw,
                        };
                        cvals.insert(inst.id, cv);
                    }
                    OptOp::WriteSlot { .. } => {
                        // Value is tracked in SSA and spilled into `spill_buf` on any subsequent deopt.
                    }
                    OptOp::ForceDeopt(did) => {
                        let db = emit_deopt_jump(&mut fb, did, &cvals, &val_types, &spill_map, &mut deopt_blocks);
                        fb.ins().jump(db, &[]);
                        terminated = true;
                        break;
                    }
                    OptOp::WriteSuperVar { sym, val, pre_deopt, .. } => {
                        let db = emit_deopt_jump(&mut fb, pre_deopt, &cvals, &val_types, &spill_map, &mut deopt_blocks);
                        let cont_blk = fb.create_block();
                        let cx_val = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_OPT_CX);
                        let enclos_tbl = fb.ins().load(ptr_ty, MemFlagsData::trusted(), ctx_ptr, OFF_OPT_ENCLOS_TABLE);
                        let enclos_c = fb.ins().load(
                            types::I64,
                            MemFlagsData::trusted(),
                            enclos_tbl,
                            (inst.frame_depth * 8) as i32,
                        );
                        let sym_c = fb.ins().iconst(types::I64, sym.addr() as i64);
                        let vty = val_types[&val];
                        let raw_v = to_raw64(&mut fb, cvals[&val], vty);
                        let jtype_byte = if vty == OptType::Lgl && opt_fn.lgl_prov(val) == LglProv::Fresh {
                            3i64
                        } else {
                            vty.to_jtype_byte() as i64
                        };
                        let jtype_c = fb.ins().iconst(types::I32, jtype_byte);
                        let call_ins = fb.ins().call(super_assign_ref, &[cx_val, enclos_c, sym_c, raw_v, jtype_c]);
                        let ok = fb.inst_results(call_ins)[0];
                        fb.ins().brif(ok, cont_blk, &[], db, &[]);
                        fb.switch_to_block(cont_blk);
                    }
                    OptOp::Arith { op, lhs, rhs, deopt } => {
                        let tl = val_types[&lhs];
                        let tr = val_types[&rhs];
                        let lv = cvals[&lhs];
                        let rv = cvals[&rhs];
                        if inst.ty == OptType::Real {
                            let lf = to_f64(&mut fb, lv, tl);
                            let rf = to_f64(&mut fb, rv, tr);
                            let res = match op {
                                PLUSOP => fb.ins().fadd(lf, rf),
                                MINUSOP => fb.ins().fsub(lf, rf),
                                TIMESOP => fb.ins().fmul(lf, rf),
                                DIVOP => fb.ins().fdiv(lf, rf),
                                _ => unreachable!(),
                            };
                            cvals.insert(inst.id, res);
                        } else {
                            // Exact R integer arithmetic: NA propagates; overflow deopts BEFORE committing!
                            let db = emit_deopt_jump(&mut fb, deopt, &cvals, &val_types, &spill_map, &mut deopt_blocks);
                            let cont = fb.create_block();
                            let l64 = fb.ins().sextend(types::I64, lv);
                            let r64 = fb.ins().sextend(types::I64, rv);
                            let l_na = fb.ins().icmp_imm_s(IntCC::Equal, lv, NA_INTEGER as i64);
                            let r_na = fb.ins().icmp_imm_s(IntCC::Equal, rv, NA_INTEGER as i64);
                            let any_na = fb.ins().bor(l_na, r_na);
                            let wide = match op {
                                PLUSOP => fb.ins().iadd(l64, r64),
                                MINUSOP => fb.ins().isub(l64, r64),
                                TIMESOP => fb.ins().imul(l64, r64),
                                _ => unreachable!(),
                            };
                            let lo = fb.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, wide, NA_INTEGER as i64);
                            let hi = fb.ins().icmp_imm_s(IntCC::SignedGreaterThan, wide, i32::MAX as i64);
                            let ovf = fb.ins().bor(lo, hi);
                            let not_na = fb.ins().bnot(any_na);
                            let need_deopt = fb.ins().band(ovf, not_na);
                            fb.ins().brif(need_deopt, db, &[], cont, &[]);
                            fb.switch_to_block(cont);
                            let narrow = fb.ins().ireduce(types::I32, wide);
                            let na_c = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                            let res = fb.ins().select(any_na, na_c, narrow);
                            cvals.insert(inst.id, res);
                        }
                    }
                    OptOp::Arith1 { op, val } => {
                        let tv = val_types[&val];
                        let v = cvals[&val];
                        let res = if op == PLUSOP {
                            v
                        } else if tv == OptType::Real {
                            fb.ins().fneg(v)
                        } else {
                            let is_na = fb.ins().icmp_imm_s(IntCC::Equal, v, NA_INTEGER as i64);
                            let neg = fb.ins().ineg(v);
                            let na_c = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                            fb.ins().select(is_na, na_c, neg)
                        };
                        cvals.insert(inst.id, res);
                    }
                    OptOp::Relop { op, lhs, rhs } => {
                        let tl = val_types[&lhs];
                        let tr = val_types[&rhs];
                        let lv = cvals[&lhs];
                        let rv = cvals[&rhs];
                        let res = if tl == OptType::Real || tr == OptType::Real {
                            let lf = to_f64(&mut fb, lv, tl);
                            let rf = to_f64(&mut fb, rv, tr);
                            let l_nan = fb.ins().fcmp(FloatCC::Unordered, lf, lf);
                            let r_nan = fb.ins().fcmp(FloatCC::Unordered, rf, rf);
                            let any_nan = fb.ins().bor(l_nan, r_nan);
                            let cc = match op {
                                EQOP => FloatCC::Equal,
                                NEOP => FloatCC::NotEqual,
                                LTOP => FloatCC::LessThan,
                                LEOP => FloatCC::LessThanOrEqual,
                                GTOP => FloatCC::GreaterThan,
                                GEOP => FloatCC::GreaterThanOrEqual,
                                _ => unreachable!(),
                            };
                            let cmp = fb.ins().fcmp(cc, lf, rf);
                            let b32 = fb.ins().uextend(types::I32, cmp);
                            let na_c = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                            fb.ins().select(any_nan, na_c, b32)
                        } else {
                            let l_na = fb.ins().icmp_imm_s(IntCC::Equal, lv, NA_INTEGER as i64);
                            let r_na = fb.ins().icmp_imm_s(IntCC::Equal, rv, NA_INTEGER as i64);
                            let any_na = fb.ins().bor(l_na, r_na);
                            let cc = match op {
                                EQOP => IntCC::Equal,
                                NEOP => IntCC::NotEqual,
                                LTOP => IntCC::SignedLessThan,
                                LEOP => IntCC::SignedLessThanOrEqual,
                                GTOP => IntCC::SignedGreaterThan,
                                GEOP => IntCC::SignedGreaterThanOrEqual,
                                _ => unreachable!(),
                            };
                            let cmp = fb.ins().icmp(cc, lv, rv);
                            let b32 = fb.ins().uextend(types::I32, cmp);
                            let na_c = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                            fb.ins().select(any_na, na_c, b32)
                        };
                        cvals.insert(inst.id, res);
                    }
                    OptOp::Not(val) => {
                        let tv = val_types[&val];
                        let v = cvals[&val];
                        let res = if tv == OptType::Real {
                            let is_nan = fb.ins().fcmp(FloatCC::Unordered, v, v);
                            let z = fb.ins().f64const(0.0);
                            let is_zero = fb.ins().fcmp(FloatCC::Equal, v, z);
                            let b32 = fb.ins().uextend(types::I32, is_zero);
                            let na_c = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                            fb.ins().select(is_nan, na_c, b32)
                        } else {
                            let is_na = fb.ins().icmp_imm_s(IntCC::Equal, v, NA_INTEGER as i64);
                            let is_zero = fb.ins().icmp_imm_s(IntCC::Equal, v, 0);
                            let b32 = fb.ins().uextend(types::I32, is_zero);
                            let na_c = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                            fb.ins().select(is_na, na_c, b32)
                        };
                        cvals.insert(inst.id, res);
                    }
                    OptOp::Logic { op, lhs, rhs } => {
                        let lv = cvals[&lhs];
                        let rv = cvals[&rhs];
                        let l_na = fb.ins().icmp_imm_s(IntCC::Equal, lv, NA_INTEGER as i64);
                        let r_na = fb.ins().icmp_imm_s(IntCC::Equal, rv, NA_INTEGER as i64);
                        let l_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, lv, 0);
                        let r_nz = fb.ins().icmp_imm_s(IntCC::NotEqual, rv, 0);
                        let one = fb.ins().iconst(types::I32, 1);
                        let zero = fb.ins().iconst(types::I32, 0);
                        let na_c = fb.ins().iconst(types::I32, NA_INTEGER as i64);
                        let res = match op {
                            LOGIC_AND => {
                                // `&`: FALSE & NA => FALSE
                                let l_false = fb.ins().icmp_imm_s(IntCC::Equal, lv, 0);
                                let r_false = fb.ins().icmp_imm_s(IntCC::Equal, rv, 0);
                                let any_false = fb.ins().bor(l_false, r_false);
                                let any_na = fb.ins().bor(l_na, r_na);
                                let both_true = fb.ins().band(l_nz, r_nz);
                                let t_or_f = fb.ins().select(both_true, one, zero);
                                let non_false = fb.ins().select(any_na, na_c, t_or_f);
                                fb.ins().select(any_false, zero, non_false)
                            }
                            LOGIC_OR => {
                                // `|`: TRUE | NA => TRUE
                                let not_l_na = fb.ins().bnot(l_na);
                                let not_r_na = fb.ins().bnot(r_na);
                                let l_true = fb.ins().band(l_nz, not_l_na);
                                let r_true = fb.ins().band(r_nz, not_r_na);
                                let any_true = fb.ins().bor(l_true, r_true);
                                let any_na = fb.ins().bor(l_na, r_na);
                                let non_true = fb.ins().select(any_na, na_c, zero);
                                fb.ins().select(any_true, one, non_true)
                            }
                            _ => unreachable!(),
                        };
                        cvals.insert(inst.id, res);
                    }
                }
            }
            if terminated {
                continue;
            }
            match blk.term {
                OptTerm::Jump(t) => {
                    fb.ins().jump(cl_blocks[t.0 as usize], &[]);
                }
                OptTerm::Branch { cond, then_blk, else_blk, deopt_na } => {
                    let db = emit_deopt_jump(&mut fb, deopt_na, &cvals, &val_types, &spill_map, &mut deopt_blocks);
                    let tv = val_types[&cond];
                    let cv = cvals[&cond];
                    let check_blk = fb.create_block();
                    if tv == OptType::Real {
                        let is_nan = fb.ins().fcmp(FloatCC::Unordered, cv, cv);
                        fb.ins().brif(is_nan, db, &[], check_blk, &[]);
                        fb.switch_to_block(check_blk);
                        let z = fb.ins().f64const(0.0);
                        let nz = fb.ins().fcmp(FloatCC::NotEqual, cv, z);
                        fb.ins().brif(nz, cl_blocks[then_blk.0 as usize], &[], cl_blocks[else_blk.0 as usize], &[]);
                    } else {
                        let is_na = fb.ins().icmp_imm_s(IntCC::Equal, cv, NA_INTEGER as i64);
                        fb.ins().brif(is_na, db, &[], check_blk, &[]);
                        fb.switch_to_block(check_blk);
                        fb.ins().brif(cv, cl_blocks[then_blk.0 as usize], &[], cl_blocks[else_blk.0 as usize], &[]);
                    }
                }
                OptTerm::Return { val, visible } => {
                    let st_ok = fb.ins().iconst(types::I8, STATUS_OK as i64);
                    fb.ins().store(MemFlagsData::trusted(), st_ok, ctx_ptr, OFF_OPT_STATUS);
                    let vis_c = fb.ins().iconst(types::I8, visible as i64);
                    fb.ins().store(MemFlagsData::trusted(), vis_c, ctx_ptr, OFF_OPT_VISIBLE);
                    let raw = to_raw64(&mut fb, cvals[&val], val_types[&val]);
                    fb.ins().return_(&[raw]);
                }
                OptTerm::Deopt(did) => {
                    let db = emit_deopt_jump(&mut fb, did, &cvals, &val_types, &spill_map, &mut deopt_blocks);
                    fb.ins().jump(db, &[]);
                }
            }
        }

        // Emit deopt exit blocks returning `(STATUS_DEOPT, deopt_id)`.
        for (db, did) in deopt_blocks {
            fb.switch_to_block(db);
            let st_deopt = fb.ins().iconst(types::I8, STATUS_DEOPT as i64);
            fb.ins().store(MemFlagsData::trusted(), st_deopt, ctx_ptr, OFF_OPT_STATUS);
            let did_c = fb.ins().iconst(types::I32, did.0 as i64);
            fb.ins().store(MemFlagsData::trusted(), did_c, ctx_ptr, OFF_OPT_DEOPT_ID);
            let z64 = fb.ins().iconst(types::I64, 0);
            fb.ins().return_(&[z64]);
        }

        fb.seal_all_blocks();
        fb.finalize(inner.active_gen.module.as_ref().unwrap().target_config());
    }

    if cfg.dump {
        eprintln!("=== Cranelift IR for {name} ===\n{}", inner.cl_ctx.func.display());
    }

    let t_codegen = jit_now();
    inner.stats.clif_build_ns += t_codegen.duration_since(t_clif).as_nanos() as u64;
    if let Err(e) = inner.active_gen.module.as_mut().unwrap().define_function(func_id, &mut inner.cl_ctx) {
        if cfg.verify {
            panic!("robigo-opt-tier: Cranelift define failed for {name}: {e:?}");
        }
        return None;
    }
    let t_fin = jit_now();
    inner.stats.codegen_ns += t_fin.duration_since(t_codegen).as_nanos() as u64;
    let (code_bytes, code_size, srclocs) = super::engine::extract_compiled_pc_map(&inner.cl_ctx);
    if inner.module_mut().finalize_definitions().is_err() {
        return None;
    }
    inner.stats.finalize_ns += t_fin.elapsed().as_nanos() as u64;
    let raw_ptr = inner.module_mut().get_finalized_function(func_id);
    // SAFETY: finalized Cranelift code matching `OptClosureFn`.
    let code_ptr: OptClosureFn = unsafe { std::mem::transmute(raw_ptr) };

    let meta_idx = if let Some(reg) = crate::framestate::registry(cx) {
        // SAFETY: `call` is live if present.
        let fname = unsafe { crate::framestate::resolve_closure_name(cx, None, call) };
        let name_id = reg.intern_name(&fname);
        // SAFETY: `fun` is live.
        let def_span = unsafe { crate::framestate::closure_def_span(cx, reg, fun) };
        // SAFETY: `code` is live.
        let vm_spans = unsafe { crate::framestate::collect_code_vm_spans(cx, reg, code, def_span) };
        let root_frame = crate::framestate::LogicalFrameId { code_stamp: opt_fn.code_stamp, name_id, span: def_span };

        let mut resolved_funs: Vec<Option<Sexp>> = vec![None; (MAX_INLINE_DEPTH as usize) + 1];
        resolved_funs[0] = Some(fun);
        let inline_sites: Vec<crate::framestate::InlineSite> = opt_fn
            .inlined_callees
            .iter()
            .map(|ic| {
                // SAFETY: `ic.callee_sym` is an immortal symbol.
                let cname = unsafe { robigo_rtcore::Ref::from_sexp(ic.callee_sym, cx) }
                    .as_sym()
                    .map(|s| String::from_utf8_lossy(s.name(cx).bytes()).into_owned())
                    .unwrap_or_else(|| "<inlined>".to_string());
                let cid = reg.intern_name(&cname);
                let cspan = resolved_funs
                    .get(ic.parent_depth as usize)
                    .copied()
                    .flatten()
                    .and_then(|pf| {
                        // SAFETY: `pf` is a live closure; `ic.callee_sym` is immortal.
                        unsafe { cx.fun_lookup_raw(ic.callee_sym, pf.tag()) }
                    })
                    .map(|cf| {
                        if (ic.frame_depth as usize) < resolved_funs.len() {
                            resolved_funs[ic.frame_depth as usize] = Some(cf);
                        }
                        // SAFETY: `cf` is a live closure.
                        unsafe { crate::framestate::closure_def_span(cx, reg, cf) }
                    })
                    .unwrap_or(def_span);
                crate::framestate::InlineSite {
                    frame: crate::framestate::LogicalFrameId { code_stamp: ic.code_stamp, name_id: cid, span: cspan },
                    call_vm_pc: ic.call_vm_pc,
                    call_span: def_span,
                    parent: if ic.frame_depth <= 1 { crate::framestate::NO_INDEX } else { (ic.frame_depth - 2) as u32 },
                }
            })
            .collect();

        let recipes: Vec<crate::framestate::DeoptRecipe> = opt_fn
            .deopts
            .iter()
            .filter_map(|ds| {
                let inner_f = ds.innermost()?;
                let slots: Vec<crate::framestate::SlotRecipe> = inner_f
                    .regs
                    .iter()
                    .map(|&(reg_id, sv)| {
                        let (jtype, loc) = match sv {
                            OptSlotValue::Val(vid) => {
                                let jt = val_types.get(&vid).map_or(0xFF, |t| t.to_jtype_byte());
                                let sidx = spill_map.get(&vid).copied().unwrap_or(0) as u16;
                                (jt, crate::framestate::ValueLoc::SpillSlot(sidx))
                            }
                            OptSlotValue::ConstReal(d) => {
                                (JType::Real as u8, crate::framestate::ValueLoc::ConstReal(d))
                            }
                            OptSlotValue::ConstInt(i) => (JType::Int as u8, crate::framestate::ValueLoc::ConstInt(i)),
                            OptSlotValue::ConstLgl(l) | OptSlotValue::ConstLglFresh(l) => {
                                (JType::Lgl as u8, crate::framestate::ValueLoc::ConstLgl(l))
                            }
                            OptSlotValue::ConstNil => (0xFF, crate::framestate::ValueLoc::ConstNil),
                            OptSlotValue::DelayedArg(k) => (0xFF, crate::framestate::ValueLoc::FrameSlot(k)),
                            OptSlotValue::Missing
                            | OptSlotValue::Unbound
                            | OptSlotValue::FunLookup(_)
                            | OptSlotValue::ConstStr(_) => (0xFF, crate::framestate::ValueLoc::ConstNil),
                        };
                        crate::framestate::SlotRecipe { vm_reg: reg_id, jtype, loc }
                    })
                    .collect();
                Some(crate::framestate::DeoptRecipe {
                    vm_pc: inner_f.vm_pc,
                    frame: crate::framestate::LogicalFrameId {
                        code_stamp: inner_f.code_stamp,
                        name_id,
                        span: def_span,
                    },
                    visible: ds.visible,
                    slots: slots.into_boxed_slice(),
                })
            })
            .collect();
        let deopt = crate::framestate::DeoptTable { recipes: recipes.into_boxed_slice() };
        let pc_map = crate::framestate::build_pc_map(&srclocs, &vm_spans, def_span, &deopt);
        reg.register_native(crate::framestate::NativeCodeMeta {
            start_pc: raw_ptr as usize,
            end_pc: (raw_ptr as usize).saturating_add(code_size),
            kind: crate::framestate::NativeCodeKind::Closure,
            frame: root_frame,
            pc_map,
            inline_sites: inline_sites.into_boxed_slice(),
            deopt,
        })
    } else {
        crate::framestate::NO_INDEX
    };

    inner.register_compiled_fn(code_bytes, meta_idx);

    let has_super_assign =
        opt_fn.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i.op, OptOp::WriteSuperVar { .. })));

    Some(CompiledOptClosure {
        gen_id,
        code_ptr,
        meta_idx,
        opt_fn,
        spill_len,
        spill_map,
        eligible_deopt_steps,
        guard_syms,
        watched: cx.watched_changes(),
        expected_const_strs: Vec::new(),
        has_super_assign,
    })
}

fn resolve_opt_slot(
    sv: OptSlotValue,
    opt_fn: &OptFunction,
    val_types: &HashMap<ValueId, OptType>,
    param_map: &HashMap<ValueId, u16>,
    args: &[OptArgInput],
    spill_map: &HashMap<ValueId, usize>,
    spill_buf: &[u64],
) -> Option<Slot> {
    match sv {
        OptSlotValue::Val(vid) => {
            let sidx = *spill_map.get(&vid)?;
            let raw = spill_buf[sidx];
            match val_types.get(&vid).copied()? {
                OptType::Real => Some(Slot::real(f64::from_bits(raw))),
                OptType::Int => Some(Slot::int(raw as u32 as i32)),
                OptType::Lgl => match opt_fn.lgl_prov(vid) {
                    LglProv::Shared => Some(Slot::logical(raw as u32 as i32)),
                    LglProv::Fresh => Some(Slot::logical_fresh(raw as u32 as i32)),
                    LglProv::Unknown => {
                        let k = *param_map.get(&vid).expect("robigo: non-Param LglProv::Unknown reached opt deopt");
                        match args.get(k as usize).map(|a| a.slot_state) {
                            Some(MaterializedSlot::Forced { value, .. } | MaterializedSlot::Value(value)) => {
                                Some(value)
                            }
                            other => {
                                unreachable!("robigo: opt-tier Param({k}) has non-scalar slot_state {other:?} on deopt")
                            }
                        }
                    }
                },
                _ => None,
            }
        }
        OptSlotValue::ConstReal(d) => Some(Slot::real(d)),
        OptSlotValue::ConstInt(i) => Some(Slot::int(i)),
        OptSlotValue::ConstLgl(l) => Some(Slot::logical(l)),
        OptSlotValue::ConstLglFresh(l) => Some(Slot::logical_fresh(l)),
        OptSlotValue::ConstNil => None,
        OptSlotValue::DelayedArg(_)
        | OptSlotValue::Missing
        | OptSlotValue::Unbound
        | OptSlotValue::FunLookup(_)
        | OptSlotValue::ConstStr(_) => None,
    }
}

fn resolve_opt_str_idx(
    sv: OptSlotValue,
    val_types: &HashMap<ValueId, OptType>,
    spill_map: &HashMap<ValueId, usize>,
    spill_buf: &[u64],
) -> Option<u32> {
    match sv {
        OptSlotValue::ConstStr(idx) => Some(idx),
        OptSlotValue::Val(vid) if val_types.get(&vid).copied() == Some(OptType::Str) => {
            let sidx = *spill_map.get(&vid)?;
            Some(spill_buf[sidx] as u32)
        }
        _ => None,
    }
}

impl CompiledOptClosure {
    pub fn gen_id(&self) -> u64 {
        self.gen_id
    }

    /// # Safety
    /// `fun` must be a live `CLOSXP` of `cx`'s isolate.
    pub unsafe fn base_guards_ok(&self, cx: &Cx, fun: Sexp) -> bool {
        if self.watched == 0 {
            return true;
        }
        // SAFETY: `fun` is a live `CLOSXP`; `tag()` is its `CLOENV`.
        let enclos = unsafe { fun.tag() };
        self.guard_syms.iter().all(|&sym| super::loops::base_guard_ok(cx, sym, enclos))
    }
}

/// Execute `compiled` natively, seamlessly materializing the full multi-frame
/// R stack (`RCNTXT`, slot frames, delayed promises, `Act` windows, `R_Visible`,
/// `R_EvalDepth`) via [`materialize_and_resume`] whenever a guard, cold call,
/// or forced-deopt fires (`#1277`).
///
/// Returns `Ok(did_deopt)` with the finalized return value written to `out_slot`.
///
/// # Safety
/// `fun`, `code`, `call`, `caller_rho`, and any `Sexp`s in `args` must be live
/// objects of `cx`'s isolate; `out_slot` must be a live empty value-stack slot.
#[allow(clippy::too_many_arguments)]
pub unsafe fn execute_opt_closure(
    cx: &mut Cx,
    compiled: &CompiledOptClosure,
    fun: Sexp,
    code: Sexp,
    call: Sexp,
    caller_rho: Sexp,
    args: &[OptArgInput],
    out_slot: NonNull<Slot>,
) -> RResult<bool> {
    let mut raw_args = [0u64; MAX_ARGS];
    for (k, a) in args.iter().enumerate().take(MAX_ARGS) {
        raw_args[k] = a.raw_bits;
    }
    let mut spill_buf = vec![0u64; compiled.spill_len];
    // Freshly resolve & validate all inlined callees from live enclosures so
    // moving GC never leaves stale heap pointers AND redefined/debugged callees
    // immediately deopt safely at entry before running any native code.
    let mut enclos_table = [0u64; (MAX_INLINE_DEPTH as usize) + 1];
    let mut resolved_callees: Vec<(u16, u64, Sexp, Sexp)> = Vec::with_capacity(compiled.opt_fn.inlined_callees.len());
    // SAFETY: `fun.tag()` is `fun`'s live enclosure (`CLOENV`).
    enclos_table[0] = unsafe { fun.tag().addr() as u64 };
    // SAFETY: `fun` is a live `CLOSXP` of `cx`'s isolate.
    let mut guards_ok = unsafe { compiled.base_guards_ok(cx, fun) };
    if guards_ok {
        for ic in &compiled.opt_fn.inlined_callees {
            let Some(&parent_enclos_bits) = enclos_table.get(ic.parent_depth as usize) else {
                guards_ok = false;
                break;
            };
            if parent_enclos_bits == 0 {
                guards_ok = false;
                break;
            }
            // SAFETY: `parent_enclos_bits` is a live `ENVSXP` from `enclos_table`.
            let parent_enclos = unsafe { Sexp::from_ptr(parent_enclos_bits as usize as *mut u8) };
            // SAFETY: `ic.callee_sym` is immortal, `parent_enclos` is live.
            let Some(cfun) = (unsafe { cx.fun_lookup_raw(ic.callee_sym, parent_enclos) }) else {
                guards_ok = false;
                break;
            };
            // SAFETY: `cfun` is a live function object.
            let ok = unsafe {
                if cfun.typ() != CLOSXP || cfun.extra() & extra::closure::DEBUG_BITS != 0 {
                    false
                } else {
                    let ccode = cfun.aux();
                    if crate::code::is_closure_code(cx, ccode, Profile::Bc, cfun.car())
                        && crate::code::stamp(ccode) == ic.code_stamp
                    {
                        if (ic.frame_depth as usize) < enclos_table.len() {
                            enclos_table[ic.frame_depth as usize] = cfun.tag().addr() as u64;
                        }
                        resolved_callees.push((ic.frame_depth, ic.code_stamp, cfun, ccode));
                        true
                    } else {
                        false
                    }
                }
            };
            if !ok {
                guards_ok = false;
                break;
            }
        }
    }

    if !guards_ok {
        // Guard invalidated (shadowed base op or redefined/debugged inlined callee)
        // BEFORE any native instruction ran: materialize a clean single-frame entry
        // at `resume_pc = 0` without touching `compiled.opt_fn.deopts[0]` (which may
        // belong to an inlined callee whose `resolved_callees` was not populated).
        let entry_frame = DeoptFrame {
            fun,
            code,
            call,
            resume_pc: 0,
            dst_reg: None,
            formals: args.iter().map(|a| a.slot_state).collect(),
            locals: Vec::new(),
            str_locals: Vec::new(),
            regs: Vec::new(),
            str_regs: Vec::new(),
            visible: VIS_KEEP,
        };
        // SAFETY: all Sexps in `entry_frame` and `caller_rho` are live; `out_slot` is empty.
        let _unboxed = unsafe { materialize_and_resume(cx, &[entry_frame], &[], caller_rho, out_slot, true) }?;
        return Ok(true);
    }

    let (raw_res, status, visible, deopt_id) = {
        let head = &crate::prims::state(cx).active_native;
        let active_frame = crate::framestate::ActiveNativeFrame {
            prev: head.get(),
            meta_idx: compiled.meta_idx,
            kind: crate::framestate::NativeCodeKind::Closure,
            code_stamp: compiled.opt_fn.code_stamp,
            entry_pc: compiled.code_ptr as usize,
            initial_depth: 1,
            depth_budget_ptr: std::ptr::null(),
            deopt_pc_ptr: std::ptr::null(),
        };
        // SAFETY: `active_frame` stays pinned on stack until `_guard` drops;
        // `code_ptr` is finalized Cranelift code matching `OptClosureFn`.
        let _guard = unsafe { crate::framestate::ActiveNativeGuard::push(head, &active_frame) };
        let mut cx_ref: &mut Cx = cx;
        let mut octx = OptCtx {
            cx: std::ptr::from_mut(&mut cx_ref).cast(),
            enclos_table: enclos_table.as_ptr(),
            status: STATUS_OK,
            visible: VIS_KEEP,
            _pad: 0,
            deopt_id: 0,
            free_out: 0,
        };
        // SAFETY: `octx`, `enclos_table`, and `spill_buf` are valid for the call.
        let r = unsafe {
            (compiled.code_ptr)(&mut octx, spill_buf.as_mut_ptr(), raw_args[0], raw_args[1], raw_args[2], raw_args[3])
        };
        (r, octx.status, octx.visible, octx.deopt_id)
    };

    if status == STATUS_OK {
        match visible {
            VIS_TRUE => cx.set_visible(true),
            VIS_FALSE => cx.set_visible(false),
            _ => {}
        }
        let slot = match compiled.opt_fn.ret_ty {
            OptType::Real => Slot::real(f64::from_bits(raw_res)),
            OptType::Int => Slot::int(raw_res as u32 as i32),
            OptType::Lgl => {
                let v = raw_res as u32 as i32;
                if compiled.opt_fn.ret_lgl_fresh { Slot::logical_fresh(v) } else { Slot::logical(v) }
            }
            OptType::Str => {
                let Some(text) = compiled.opt_fn.const_strings.get(raw_res as usize) else {
                    return Err(cx.error("robigo: opt-tier string constant index out of range"));
                };
                let s = text.as_bytes();
                let sexp = cx.retry_alloc(|cx| Ok(cx.mk_string(s, robigo_rtcore::Encoding::Native)?.sexp()))?;
                // SAFETY: `sexp` was just allocated on `cx`.
                unsafe { Slot::object(sexp) }
            }
            // SAFETY: `cx.nil().sexp()` is the immortal `R_NilValue` of this isolate.
            _ => unsafe { Slot::object(cx.nil().sexp()) },
        };
        // SAFETY: `out_slot` is caller's empty live value-stack slot.
        unsafe { out_slot.write(slot) };
        return Ok(false);
    }

    // Deoptimization path: reconstruct EVERY logical frame (`outermost -> innermost`)!
    // SAFETY: all Sexps in `args`, `resolved_callees`, and `caller_rho` are live.
    unsafe {
        materialize_opt_deopt(
            cx,
            compiled,
            fun,
            code,
            call,
            caller_rho,
            args,
            &resolved_callees,
            &spill_buf,
            deopt_id,
            out_slot,
        )
    }?;
    Ok(true)
}

/// # Safety
/// `fun`, `code`, `call`, `caller_rho`, `args`, and `resolved_callees` must be
/// live objects of `cx`'s isolate; `out_slot` must be a live empty value-stack slot.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn materialize_opt_deopt(
    cx: &mut Cx,
    compiled: &CompiledOptClosure,
    fun: Sexp,
    code: Sexp,
    call: Sexp,
    caller_rho: Sexp,
    args: &[OptArgInput],
    resolved_callees: &[(u16, u64, Sexp, Sexp)],
    spill_buf: &[u64],
    deopt_id: u32,
    out_slot: NonNull<Slot>,
) -> RResult<()> {
    let ds = &compiled.opt_fn.deopts[deopt_id as usize];
    let mut val_types: HashMap<ValueId, OptType> = HashMap::new();
    let mut param_map: HashMap<ValueId, u16> = HashMap::new();
    for blk in &compiled.opt_fn.blocks {
        for inst in &blk.insts {
            val_types.insert(inst.id, inst.ty);
            if let OptOp::Param(k) = inst.op {
                param_map.insert(inst.id, k);
            }
        }
    }
    let nil = cx.nil().sexp();
    let mut deopt_frames: Vec<DeoptFrame> = Vec::with_capacity(ds.frames.len());
    for (fi, fs) in ds.frames.iter().enumerate() {
        let (f_fun, f_code, f_call) = if fs.depth == 0 {
            (fun, code, call)
        } else {
            let ic = compiled
                .opt_fn
                .inlined_callees
                .iter()
                .find(|c| c.frame_depth == fs.depth && c.code_stamp == fs.code_stamp)
                .expect("inlined callee metadata missing for DeoptState frame");
            let &(_, _, r_fun, r_code) = resolved_callees
                .iter()
                .find(|&&(d, st, _, _)| d == fs.depth && st == fs.code_stamp)
                .expect("resolved inlined callee missing for DeoptState frame");
            // Read the `call` constant from the parent frame's `Code` object!
            let parent_code = if fi == 1 { code } else { deopt_frames[fi - 1].code };
            // SAFETY: `parent_code` is a live `Code` object; `ic.call_const_idx` is valid.
            let c_expr = unsafe { View::of(parent_code).k(ic.call_const_idx) };
            (r_fun, r_code, c_expr)
        };

        let mut formals: Vec<MaterializedSlot> = Vec::with_capacity(fs.nargs as usize);
        let mut locals: Vec<(usize, Slot)> = Vec::new();
        let mut str_locals: Vec<(usize, u32)> = Vec::new();
        for &(slot_idx, sv) in &fs.slots {
            if slot_idx < fs.nargs {
                let ms = match sv {
                    OptSlotValue::DelayedArg(k) if fs.depth == 0 => args[k as usize].slot_state,
                    OptSlotValue::Missing => MaterializedSlot::Missing,
                    OptSlotValue::ConstNil => {
                        // SAFETY: `nil` is `R_NilValue` of this isolate.
                        MaterializedSlot::Value(unsafe { Slot::object(nil) })
                    }
                    other => {
                        if fs.depth == 0
                            && let OptSlotValue::Val(vid) = other
                            && param_map.get(&vid) == Some(&slot_idx)
                        {
                            // Preserve original root `Forced { expr, value }` for `substitute()`.
                            args[slot_idx as usize].slot_state
                        } else if let Some(sl) = resolve_opt_slot(
                            other,
                            &compiled.opt_fn,
                            &val_types,
                            &param_map,
                            args,
                            &compiled.spill_map,
                            spill_buf,
                        ) {
                            MaterializedSlot::Value(sl)
                        } else if let Some(str_idx) =
                            resolve_opt_str_idx(other, &val_types, &compiled.spill_map, spill_buf)
                        {
                            if fs.depth == 0 && (slot_idx as usize) < args.len() {
                                args[slot_idx as usize].slot_state
                            } else {
                                MaterializedSlot::ConstStr(str_idx)
                            }
                        } else if fs.depth == 0 {
                            args[slot_idx as usize].slot_state
                        } else {
                            MaterializedSlot::Missing
                        }
                    }
                };
                formals.push(ms);
            } else if let Some(sl) =
                resolve_opt_slot(sv, &compiled.opt_fn, &val_types, &param_map, args, &compiled.spill_map, spill_buf)
            {
                locals.push((slot_idx as usize, sl));
            } else if let Some(str_idx) = resolve_opt_str_idx(sv, &val_types, &compiled.spill_map, spill_buf) {
                str_locals.push((slot_idx as usize, str_idx));
            } else if matches!(sv, OptSlotValue::ConstNil) {
                // SAFETY: `nil` is `R_NilValue` of this isolate.
                locals.push((slot_idx as usize, unsafe { Slot::object(nil) }));
            }
        }

        let mut regs: Vec<(Reg, Slot)> = Vec::with_capacity(fs.regs.len());
        let mut str_regs: Vec<(Reg, u32)> = Vec::new();
        for &(r, sv) in &fs.regs {
            if let Some(sl) =
                resolve_opt_slot(sv, &compiled.opt_fn, &val_types, &param_map, args, &compiled.spill_map, spill_buf)
            {
                regs.push((r, sl));
            } else if let Some(str_idx) = resolve_opt_str_idx(sv, &val_types, &compiled.spill_map, spill_buf) {
                str_regs.push((r, str_idx));
            } else if matches!(sv, OptSlotValue::ConstNil) {
                // SAFETY: `nil` is `R_NilValue` of this isolate.
                regs.push((r, unsafe { Slot::object(nil) }));
            } else if let OptSlotValue::FunLookup(sym) = sv {
                // SAFETY: `sym` is immortal and `f_fun.tag()` is `f_fun`'s live enclosure.
                if let Some(found) = unsafe { cx.fun_lookup_raw(sym, f_fun.tag()) } {
                    // SAFETY: `found` is a live function `Sexp` of this isolate.
                    regs.push((r, unsafe { Slot::object(found) }));
                }
            }
        }

        deopt_frames.push(DeoptFrame {
            fun: f_fun,
            code: f_code,
            call: f_call,
            resume_pc: fs.vm_pc as usize,
            dst_reg: fs.dst_reg,
            formals,
            locals,
            str_locals,
            regs,
            str_regs,
            visible: if fi + 1 == ds.frames.len() { ds.visible } else { VIS_KEEP },
        });
    }

    // SAFETY: all Sexps in `deopt_frames` and `caller_rho` are live; `out_slot` is empty.
    let _unboxed = unsafe {
        materialize_and_resume(cx, &deopt_frames, &compiled.opt_fn.const_strings, caller_rho, out_slot, true)
    }?;
    Ok(())
}

/// # Safety
/// `s` must be a live `Sexp` of `cx`'s isolate.
#[inline]
unsafe fn extract_plain_ascii_charsxp(cx: &Cx, s: Sexp) -> Option<Sexp> {
    // SAFETY: caller's contract on `s`.
    unsafe {
        if s.typ() != STRSXP || s.is_object() || s.std_len() != 1 {
            return None;
        }
        let ch = *(s.std_data() as *const Sexp);
        if ch == cx.na_string().as_ref().sexp() {
            return None;
        }
        let cref = robigo_rtcore::Ref::from_sexp(ch, cx).as_char()?;
        if !cref.is_ascii() || cref.enc() == robigo_rtcore::Encoding::Bytes {
            return None;
        }
        Some(ch)
    }
}

/// # Safety
/// `ch` must be a live `CHARSXP` of `cx`'s isolate.
#[inline]
unsafe fn charsxp_bytes(cx: &Cx, ch: Sexp) -> &[u8] {
    // SAFETY: `ch` is a live `CHARSXP` of `cx`'s isolate.
    unsafe { robigo_rtcore::Ref::from_sexp(ch, cx).as_char().expect("validated CHARSXP").bytes() }
}

/// # Safety
/// `s` must be a live `Sexp` of `cx`'s isolate.
unsafe fn extract_plain_ascii_str(cx: &Cx, s: Sexp) -> Option<String> {
    // SAFETY: caller's contract on `s`.
    let ch = unsafe { extract_plain_ascii_charsxp(cx, s)? };
    // SAFETY: `ch` is a live validated ASCII `CHARSXP`.
    std::str::from_utf8(unsafe { charsxp_bytes(cx, ch) }).ok().map(str::to_owned)
}

/// # Safety
/// `builtin_sexp` must be a live `Sexp` of `cx`'s isolate.
unsafe fn is_base_invisible(cx: &Cx, builtin_sexp: Sexp) -> bool {
    let Some(sym) = cx.find_symbol(b"invisible") else {
        return false;
    };
    cx.symvalue(sym).sexp() == builtin_sexp
}

#[inline]
fn op_is_opt_supported(op: Op) -> bool {
    matches!(
        op,
        Op::LdScalar
            | Op::LdConst
            | Op::GetVar
            | Op::SetVar
            | Op::SetVar2
            | Op::Arith
            | Op::Arith1
            | Op::Relop
            | Op::Not
            | Op::Logic
            | Op::BaseGuard
            | Op::BrFalse
            | Op::Jmp
            | Op::GetFun
            | Op::Call
            | Op::CallBuiltin
            | Op::Move
            | Op::Clear
            | Op::ClearRange
            | Op::SetVis
            | Op::Nop
            | Op::Resume
            | Op::SpecialFn
            | Op::Ret
            | Op::Return
    )
}

/// Fast static eligibility pre-check for G8 whole-closure optimizing tier
/// (`#1299`). Returns `false` for closures that can never produce a native
/// fast path (base-namespace closures, `...` formals, `> MAX_ARGS` formals,
/// huge bodies, or bodies whose entry basic block unconditionally hits an
/// unsupported op like `Internal`/`Dollar`/`Sub2`/`ForPrep`), so those closures
/// get stamped `NO_NATIVE` on first cold hit with zero steady-state overhead.
///
/// # Safety
/// `fun` and `code` must be live objects of `cx`'s isolate.
pub(crate) unsafe fn code_can_ever_be_opt(cx: &Cx, fun: Sexp, code: Sexp) -> bool {
    // Base-namespace closures are handled by `intrinsic.rs` or base R; skipping
    // them avoids startup analysis churn on base helpers.
    // SAFETY: `fun` is a live `CLOSXP`; `tag()` is its `CLOENV`.
    if unsafe { fun.tag() } == cx.base_namespace().sexp() {
        return false;
    }
    // SAFETY: `code` is a live `Code` object.
    let v = unsafe { View::of(code) };
    if v.profile != Profile::Bc || v.nregs > 32 || v.nins == 0 || v.nins > 128 {
        return false;
    }
    // SAFETY: `v.shape` is live.
    if unsafe { v.shape.typ() } != VECSXP {
        return false;
    }
    // SAFETY: live VECSXP.
    let nslots = unsafe { v.shape.std_len() as usize };
    if nslots > 16 {
        return false;
    }
    let nil = cx.nil().sexp();
    let dots = crate::prims::state(cx).syms.dots;
    let mut nargs = 0usize;
    // SAFETY: `fun.car()` is live formals pairlist.
    unsafe {
        let mut f = fun.car();
        while f != nil {
            if nargs >= MAX_ARGS || f.typ() != LISTSXP || f.tag() == dots {
                return false;
            }
            nargs += 1;
            f = f.cdr();
        }
    }
    if nslots < nargs {
        return false;
    }
    // Scan `0..v.nins`: track which registers (`< 32`) can hold a supported
    // value, require at least one `Ret`/`Return` of such a register, AND
    // require every op in the entry basic block (up to the first branch
    // `BrFalse`/`Jmp`) to be supported by `lower_region` (immediately rejecting
    // `make`, `check`, `unlist`, `area.sq`, etc. on call #64 with zero
    // steady-state overhead).
    let mut has_ret = false;
    let mut in_entry_bb = true;
    let mut supported_defs = 0u32;
    for pc in 0..v.nins {
        // SAFETY: `pc < v.nins`.
        let ins = unsafe { v.at(pc) };
        // SAFETY: `v.k(ins.f)` is a live constant for `Op::CallBuiltin`.
        let unsupported_builtin = ins.op == Op::CallBuiltin && !unsafe { is_base_invisible(cx, v.k(ins.f)) };
        if matches!(ins.op, Op::Ret | Op::Return) {
            let b = ins.b as u32;
            if b < 32 && (supported_defs & (1u32 << b)) != 0 {
                has_ret = true;
            }
        } else if ins.op == Op::Move {
            let a = ins.a as u32;
            let b = ins.b as u32;
            if a < 32 && b < 32 && (supported_defs & (1u32 << b)) != 0 {
                supported_defs |= 1u32 << a;
            }
        } else if !unsupported_builtin && ins.op != Op::Internal && op_is_opt_supported(ins.op) {
            let a = ins.a as u32;
            if a < 32 {
                supported_defs |= 1u32 << a;
            }
        }
        if in_entry_bb {
            if !op_is_opt_supported(ins.op) || unsupported_builtin {
                return false;
            }
            if matches!(ins.op, Op::BrFalse | Op::Jmp) {
                in_entry_bb = false;
            }
        }
    }
    has_ret
}

#[inline]
fn mix_const_hash(mut h: u32, formal_idx: usize, tag: u8, bytes: &[u8]) -> u32 {
    if h == 0 {
        h = 0x811c_9dc5;
    }
    h = (h ^ formal_idx as u32).wrapping_mul(0x0100_0193);
    h = (h ^ tag as u32).wrapping_mul(0x0100_0193);
    for &b in bytes {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    if h == 0 { 1 } else { h }
}

#[derive(Clone, Copy)]
enum ResolvedArg {
    Empty,
    Scalar { ty: OptType, raw_bits: u64, expr: Sexp, lgl_fresh: bool },
    ConstStr { charsxp: Sexp, expr: Sexp, obj: Sexp },
    DefaultReal { val: f64, default_expr: Sexp },
    DefaultInt { val: i32, default_expr: Sexp },
    DefaultLgl { val: i32, default_expr: Sexp },
    DefaultStr { charsxp: Sexp, default_expr: Sexp },
    DefaultNil { default_expr: Sexp },
}

/// # Safety
/// `expr` and `rho` must be live objects of `cx`'s isolate.
#[inline]
unsafe fn eval_pure_opt_arg(cx: &Cx, expr: Sexp, rho: Sexp) -> Option<ResolvedArg> {
    // SAFETY: `expr` and `rho` are live.
    if let Some((jty, raw_bits, lgl_fresh)) = unsafe { super::closures::eval_pure_scalar_arg_with_prov(cx, expr, rho) }
    {
        let ty = match jty {
            JType::Real => OptType::Real,
            JType::Int => OptType::Int,
            JType::Lgl => OptType::Lgl,
            _ => return None,
        };
        return Some(ResolvedArg::Scalar { ty, raw_bits, expr, lgl_fresh });
    }
    // Check length-1 ASCII string literal or local symbol bound to one.
    // SAFETY: `expr` is live.
    if let Some(charsxp) = unsafe { extract_plain_ascii_charsxp(cx, expr) } {
        return Some(ResolvedArg::ConstStr { charsxp, expr, obj: expr });
    }
    // SAFETY: `expr` and `rho` are live.
    if unsafe { expr.typ() } == SYMSXP {
        // SAFETY: `expr` is an immortal symbol and `rho` is a live environment.
        let slot = unsafe { opt_early_symbol(cx, expr, rho) };
        if let Some(obj) = slot.and_then(|s| s.as_object()) {
            // SAFETY: `obj` is a live object of `cx`'s isolate.
            if let Some(charsxp) = unsafe { extract_plain_ascii_charsxp(cx, obj) } {
                return Some(ResolvedArg::ConstStr { charsxp, expr, obj });
            }
        }
    }
    None
}

/// Local plain-scalar check mirroring `crate::code::plain_scalar` without adding
/// call sites to `code::plain_scalar` in the shared `robigo-rt` codegen unit.
///
/// # Safety
/// `x` must be a live `Sexp`.
#[inline]
unsafe fn opt_plain_scalar(x: Sexp) -> bool {
    // SAFETY: caller guarantees `x` is live.
    unsafe {
        matches!(x.typ(), REALSXP | INTSXP | LGLSXP)
            && !x.is_altrep()
            && !x.has_flag(robigo_heap::flags::EXTDATA)
            && x.std_len() == 1
            && x.attrib_raw().typ() == NILSXP
    }
}

/// Local cold symbol-slot lookup mirroring `crate::early::symbol` without adding
/// call sites to `early::symbol` / `early::read` (preserving LLVM inlining into
/// `early::value`).
///
/// # Safety
/// `sym` must be an immortal `SYMSXP` and `rho` a live environment of `cx`.
#[cold]
unsafe fn opt_early_symbol(cx: &Cx, sym: Sexp, rho: Sexp) -> Option<Slot> {
    // SAFETY: caller guarantees `sym` and `rho` are live.
    unsafe {
        if sym.gp() & robigo_rtcore::DDVAL != 0 {
            return None;
        }
        let v = match cx.var_lookup_raw(sym, rho) {
            robigo_rtcore::RawBinding::Value(v) => v,
            robigo_rtcore::RawBinding::Forced(v) => return Some(Slot::object(v)),
            robigo_rtcore::RawBinding::Scalar(x) => {
                return Some(match x {
                    robigo_rtcore::Scalar::Real(r) => Slot::real(r),
                    robigo_rtcore::Scalar::Int(i) => Slot::int(i),
                    robigo_rtcore::Scalar::Lgl(l) => Slot::logical(l.0),
                });
            }
            _ => return None,
        };
        let v = if v.typ() == PROMSXP {
            let pv = v.car();
            if pv == cx.unbound().sexp() || v.promise_tag() != 0 {
                return None;
            }
            pv
        } else {
            if v == cx.missing_arg().sexp() || v == cx.unbound().sexp() || v.typ() == DOTSXP {
                return None;
            }
            v
        };
        Some(Slot::object(v))
    }
}

/// # Safety
/// `default_expr` must be a live `Sexp` of `cx`'s isolate.
#[inline]
unsafe fn eval_const_default(cx: &Cx, default_expr: Sexp) -> Option<ResolvedArg> {
    if default_expr == cx.missing_arg().sexp() {
        return None;
    }
    if default_expr == cx.nil().sexp() {
        return Some(ResolvedArg::DefaultNil { default_expr });
    }
    // SAFETY: `default_expr` is live.
    if unsafe { opt_plain_scalar(default_expr) } {
        // SAFETY: plain scalar payload.
        return unsafe {
            let d = default_expr.inline_data();
            match default_expr.typ() {
                REALSXP => Some(ResolvedArg::DefaultReal { val: *(d as *const f64), default_expr }),
                INTSXP => Some(ResolvedArg::DefaultInt { val: *(d as *const i32), default_expr }),
                LGLSXP => Some(ResolvedArg::DefaultLgl { val: *(d as *const i32), default_expr }),
                _ => None,
            }
        };
    }
    // SAFETY: `default_expr` is live.
    if let Some(charsxp) = unsafe { extract_plain_ascii_charsxp(cx, default_expr) } {
        return Some(ResolvedArg::DefaultStr { charsxp, default_expr });
    }
    None
}

/// # Safety
/// `fun` and `code` must be live objects of `cx`'s isolate.
#[cold]
unsafe fn compile_opt_closure_contextual(
    cx: &mut Cx,
    fun: Sexp,
    code: Sexp,
    call: Option<Sexp>,
    resolved: &[ResolvedArg],
) -> Result<CompiledOptClosure, RejectReason> {
    let t_analyze = jit_now();
    // SAFETY: `code` is a live `Code` object.
    let v = unsafe { View::of(code) };
    if v.profile != Profile::Bc || v.nregs > 32 || v.nins > 128 || resolved.len() > MAX_ARGS {
        return Err(RejectReason::SizeOrArity);
    }
    // SAFETY: `v.shape` is live VECSXP.
    if unsafe { v.shape.typ() } != VECSXP {
        return Err(RejectReason::SizeOrArity);
    }
    // SAFETY: live VECSXP.
    let nslots = unsafe { v.shape.std_len() as usize };
    let nargs = resolved.len();
    if nslots < nargs || nslots > 16 {
        return Err(RejectReason::SizeOrArity);
    }

    let arg_types: Vec<OptType> = resolved
        .iter()
        .map(|a| match a {
            ResolvedArg::Scalar { ty, .. } => *ty,
            ResolvedArg::ConstStr { .. } | ResolvedArg::DefaultStr { .. } => OptType::Str,
            ResolvedArg::DefaultReal { .. } => OptType::Real,
            ResolvedArg::DefaultInt { .. } => OptType::Int,
            ResolvedArg::DefaultLgl { .. } => OptType::Lgl,
            ResolvedArg::DefaultNil { .. } => OptType::Nil,
            ResolvedArg::Empty => OptType::Boxed,
        })
        .collect();

    let mut opt_fn = OptFunction::new(v.stamp, nargs as u16, nslots as u16, arg_types, OptType::Real);
    let entry_blk = opt_fn.add_block(OptTerm::Return { val: ValueId(0), visible: VIS_TRUE });

    let mut root_slots: Vec<Option<(OptSlotValue, OptType)>> = vec![None; nslots];
    let mut expected_const_strs: Vec<(usize, String)> = Vec::new();
    for (k, a) in resolved.iter().enumerate() {
        match *a {
            ResolvedArg::Scalar { ty, .. } => {
                let pid = opt_fn.push_inst(entry_blk, ty, 0, 0, OptOp::Param(k as u16));
                if ty == OptType::Lgl {
                    opt_fn.set_lgl_prov(pid, LglProv::Unknown);
                }
                root_slots[k] = Some((OptSlotValue::Val(pid), ty));
            }
            ResolvedArg::ConstStr { charsxp, .. } | ResolvedArg::DefaultStr { charsxp, .. } => {
                // SAFETY: `charsxp` is a live validated ASCII `CHARSXP`.
                let s = std::str::from_utf8(unsafe { charsxp_bytes(cx, charsxp) })
                    .map_err(|_| RejectReason::UnsupportedType)?
                    .to_owned();
                let idx = opt_fn.intern_const_str(&s);
                expected_const_strs.push((k, s));
                root_slots[k] = Some((OptSlotValue::ConstStr(idx), OptType::Str));
            }
            ResolvedArg::DefaultReal { val, .. } => {
                root_slots[k] = Some((OptSlotValue::ConstReal(val), OptType::Real));
            }
            ResolvedArg::DefaultInt { val, .. } => {
                root_slots[k] = Some((OptSlotValue::ConstInt(val), OptType::Int));
            }
            ResolvedArg::DefaultLgl { val, .. } => {
                // Formal default literals evaluate via AST `eval()` -> fresh LGLSXP(1).
                root_slots[k] = Some((OptSlotValue::ConstLglFresh(val), OptType::Lgl));
            }
            ResolvedArg::DefaultNil { .. } => {
                root_slots[k] = Some((OptSlotValue::ConstNil, OptType::Nil));
            }
            ResolvedArg::Empty => return Err(RejectReason::SizeOrArity),
        }
    }

    let mut root_frame = LowerFrame {
        code_stamp: v.stamp,
        depth: 0,
        nargs: nargs as u16,
        nslots: nslots as u16,
        regs: vec![None; v.nregs],
        slots: root_slots,
        local_def_order: Vec::new(),
        fun_regs: vec![None; v.nregs],
    };

    let cfg = crate::prims::state(cx).native_jit_cfg.get();
    let mut lowerer = Lowerer {
        cx,
        opt_fn,
        guard_syms: Vec::new(),
        force_deopt_step: cfg.force_deopt_step,
        step_counter: 0,
        committed_ret_ty: None,
        committed_ret_lgl_fresh: None,
    };
    // SAFETY: `fun` and `code` are live.
    unsafe {
        lowerer.lower_region(entry_blk, fun, code, &[], &mut root_frame, 0, VIS_TRUE, None)?;
    }

    let eligible_deopt_steps = lowerer.step_counter;
    let guard_syms = lowerer.guard_syms;
    let mut opt_fn = lowerer.opt_fn;

    // Require at least one genuine native return path so we never compile a
    // closure that always deoptimizes on every invocation!
    if !opt_fn.has_native_return() {
        return Err(RejectReason::UnsupportedOp);
    }

    check_opt_ir_invariants(&mut opt_fn, cfg)?;

    let analyze_ns = t_analyze.elapsed().as_nanos() as u64;
    ensure_engine(cx);
    let eng = cx.ext::<Engine>().expect("robigo: native JIT engine");
    let mut inner = eng.inner.borrow_mut();
    inner.stats.analyze_ns += analyze_ns;

    // SAFETY: `fun`, `code`, `call` are live.
    let mut compiled = unsafe {
        compile_opt_ir_to_cranelift(&mut inner, cx, fun, code, call, opt_fn, guard_syms, eligible_deopt_steps, cfg)
    }
    .ok_or(RejectReason::CodegenFailed)?;
    compiled.expected_const_strs = expected_const_strs;
    inner.stats.closures_compiled += 1;
    Ok(compiled)
}

#[inline]
fn build_arg_inputs(resolved: &[ResolvedArg], nil: Sexp) -> [OptArgInput; MAX_ARGS] {
    let default_inp = OptArgInput { ty: OptType::Boxed, raw_bits: 0, slot_state: MaterializedSlot::Missing };
    let mut out = [default_inp; MAX_ARGS];
    for (k, a) in resolved.iter().enumerate().take(MAX_ARGS) {
        out[k] = match *a {
            ResolvedArg::Scalar { ty, raw_bits, expr, lgl_fresh } => {
                let sl = match ty {
                    OptType::Real => Slot::real(f64::from_bits(raw_bits)),
                    OptType::Int => Slot::int(raw_bits as u32 as i32),
                    OptType::Lgl => {
                        let v = raw_bits as u32 as i32;
                        if lgl_fresh { Slot::logical_fresh(v) } else { Slot::logical(v) }
                    }
                    // SAFETY: `nil` is immortal `R_NilValue`.
                    _ => unsafe { Slot::object(nil) },
                };
                OptArgInput { ty, raw_bits, slot_state: MaterializedSlot::Forced { expr, value: sl } }
            }
            ResolvedArg::ConstStr { expr, obj, .. } => OptArgInput {
                ty: OptType::Str,
                raw_bits: 0,
                // SAFETY: `obj` is a live STRSXP of `cx`'s isolate, preserving
                // the dispatch-time value if the body mutates a variable before deopt.
                slot_state: MaterializedSlot::Forced { expr, value: unsafe { Slot::object(obj) } },
            },
            ResolvedArg::DefaultReal { default_expr, .. }
            | ResolvedArg::DefaultInt { default_expr, .. }
            | ResolvedArg::DefaultLgl { default_expr, .. }
            | ResolvedArg::DefaultStr { default_expr, .. }
            | ResolvedArg::DefaultNil { default_expr } => {
                OptArgInput { ty: OptType::Boxed, raw_bits: 0, slot_state: MaterializedSlot::Default(default_expr) }
            }
            ResolvedArg::Empty => default_inp,
        };
    }
    out
}

/// True iff any resolved non-default argument is a non-literal expression
/// (`SYMSXP`/`LANGSXP`/`BCODESXP`/`PROMSXP`) whose forcing order could observe
/// a `<<-` super-assignment inside the callee.
#[inline]
unsafe fn resolved_has_non_literal(resolved: &[ResolvedArg]) -> bool {
    resolved.iter().any(|a| match *a {
        ResolvedArg::Scalar { expr, .. } | ResolvedArg::ConstStr { expr, .. } => {
            // SAFETY: `expr` is a live call argument expression.
            let ty = unsafe { expr.typ() };
            ty == SYMSXP || ty == LANGSXP || ty == BCODESXP || ty == PROMSXP
        }
        _ => false,
    })
}

/// Ř-style contextual dispatch entry point for hot `Profile::Bc` closures
/// (`#1299`). Specializes compiled closure versions per [`CallContext`]
/// (argument types, named-argument reordering, constant defaults, string
/// literals, 0-arg closures, and effectful `<<-` / multi-frame inlined bodies)
/// backed by per-isolate [`crate::feedback::FeedbackVector`] and `#1332`
/// generational executable memory.
///
/// The steady-state cache-hit path is **100% heap-allocation-free** (stack
/// argument/spill arrays, `FastMap` lookup, no `Rc::clone`, no `String` alloc).
///
/// # Safety
/// `fun`, `code`, `call`, and `act.rho()` must be live objects of `cx`'s
/// isolate; `out_slot` must be a live empty value-stack slot.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn try_call_contextual(
    cx: &mut Cx,
    act: &crate::vm::Act,
    out_slot: NonNull<Slot>,
    fun: Sexp,
    code: Sexp,
    call: Sexp,
    stamp: u64,
    hot_count: u32,
    cfg: super::Config,
) -> RResult<OptDispatch> {
    if cx.safepoint_pending() || cx.has_pending_interrupt() || cx.finalizers_pending() {
        return Ok(OptDispatch::Retry);
    }
    if cx.expressions() - cx.eval_depth() <= 2 {
        return Ok(OptDispatch::Retry);
    }

    let has_version = crate::prims::state(cx).feedback.has_opt_version(stamp);
    if !has_version {
        if !cfg.eager && hot_count < OPT_CLOSURE_THRESHOLD {
            return Ok(OptDispatch::Retry);
        }
        if crate::prims::state(cx).feedback.is_opt_exhausted(stamp) {
            return Ok(OptDispatch::RejectClosure);
        }
    }

    let nil = cx.nil().sexp();
    let dots = crate::prims::state(cx).syms.dots;

    // 1. Collect formals `(sym, default_expr)` (0..=MAX_ARGS, no `...`).
    let mut formal_syms = [Sexp::NULL; MAX_ARGS];
    let mut formal_defaults = [Sexp::NULL; MAX_ARGS];
    let mut nargs = 0usize;
    // SAFETY: `fun.car()` is live formals pairlist.
    unsafe {
        let mut f = fun.car();
        while f != nil {
            if nargs >= MAX_ARGS || f.typ() != LISTSXP || f.tag() == dots {
                return Ok(if has_version { OptDispatch::Retry } else { OptDispatch::RejectClosure });
            }
            formal_syms[nargs] = f.tag();
            formal_defaults[nargs] = f.car();
            nargs += 1;
            f = f.cdr();
        }
    }

    let miss = |cx: &Cx| -> OptDispatch {
        if has_version {
            OptDispatch::Retry
        } else if crate::prims::state(cx).feedback.record_opt_miss(stamp) {
            OptDispatch::RejectClosure
        } else {
            OptDispatch::Retry
        }
    };

    // 2. Match `call.cdr()` actuals to formal positions (exact named + positional).
    let mut matched_exprs: [Option<Sexp>; MAX_ARGS] = [None; MAX_ARGS];
    let mut pos_exprs: [Sexp; MAX_ARGS] = [Sexp::NULL; MAX_ARGS];
    let mut npos = 0usize;
    let mut has_named = false;
    // SAFETY: walk `call.cdr()` pairlist.
    unsafe {
        let mut a = call.cdr();
        while a != nil {
            if a.typ() != LISTSXP {
                return Ok(miss(cx));
            }
            let expr = a.car();
            if expr == dots || expr == cx.missing_arg().sexp() {
                return Ok(miss(cx));
            }
            let tag = a.tag();
            if tag != nil {
                has_named = true;
                // Exact symbol match against formals (partial/unknown falls back to VM).
                let Some(idx) = (0..nargs).find(|&k| formal_syms[k] == tag) else {
                    return Ok(miss(cx));
                };
                if matched_exprs[idx].is_some() {
                    return Ok(miss(cx));
                }
                matched_exprs[idx] = Some(expr);
            } else {
                if npos >= MAX_ARGS {
                    return Ok(miss(cx));
                }
                pos_exprs[npos] = expr;
                npos += 1;
            }
            a = a.cdr();
        }
    }
    let mut pi = 0usize;
    for slot in matched_exprs.iter_mut().take(nargs) {
        if slot.is_none() && pi < npos {
            *slot = Some(pos_exprs[pi]);
            pi += 1;
        }
    }
    if pi < npos {
        return Ok(miss(cx));
    }

    // 3. Purely evaluate matched arguments & constant defaults into stack array.
    let rho = act.rho();
    let mut resolved = [ResolvedArg::Empty; MAX_ARGS];
    let mut raw_args = [0u64; MAX_ARGS];
    let mut arg_kinds = [crate::feedback::ArgContext::Missing; MAX_ARGS];
    let mut flags = crate::feedback::CTX_ALL_PLAIN | crate::feedback::CTX_NO_DOTS;
    if !has_named {
        flags |= crate::feedback::CTX_NO_NAMED;
    }
    let mut const_hash = 0u32;

    for k in 0..nargs {
        if let Some(expr) = matched_exprs[k] {
            // SAFETY: `expr` and `rho` are live.
            let Some(ra) = (unsafe { eval_pure_opt_arg(cx, expr, rho) }) else {
                return Ok(miss(cx));
            };
            match ra {
                ResolvedArg::Scalar { ty: OptType::Real, raw_bits, .. } => {
                    arg_kinds[k] = crate::feedback::ArgContext::Real;
                    raw_args[k] = raw_bits;
                }
                ResolvedArg::Scalar { ty: OptType::Int, raw_bits, .. } => {
                    arg_kinds[k] = crate::feedback::ArgContext::Int;
                    raw_args[k] = raw_bits;
                }
                ResolvedArg::Scalar { ty: OptType::Lgl, raw_bits, .. } => {
                    arg_kinds[k] = crate::feedback::ArgContext::Lgl;
                    raw_args[k] = raw_bits;
                }
                ResolvedArg::ConstStr { charsxp, .. } => {
                    arg_kinds[k] = crate::feedback::ArgContext::Str;
                    // SAFETY: `charsxp` is a live validated ASCII `CHARSXP`.
                    const_hash = mix_const_hash(const_hash, k, 1, unsafe { charsxp_bytes(cx, charsxp) });
                }
                _ => return Ok(miss(cx)),
            }
            resolved[k] = ra;
        } else {
            // Omitted formal: resolve constant default expression.
            // SAFETY: `formal_defaults[k]` is live.
            let Some(ra) = (unsafe { eval_const_default(cx, formal_defaults[k]) }) else {
                return Ok(miss(cx));
            };
            flags |= crate::feedback::CTX_HAS_DEFAULT;
            arg_kinds[k] = crate::feedback::ArgContext::Default;
            match ra {
                ResolvedArg::DefaultReal { val, .. } => {
                    const_hash = mix_const_hash(const_hash, k, 2, &val.to_bits().to_le_bytes());
                }
                ResolvedArg::DefaultInt { val, .. } => {
                    const_hash = mix_const_hash(const_hash, k, 3, &val.to_le_bytes());
                }
                ResolvedArg::DefaultLgl { val, .. } => {
                    const_hash = mix_const_hash(const_hash, k, 4, &val.to_le_bytes());
                }
                ResolvedArg::DefaultStr { charsxp, .. } => {
                    // SAFETY: `charsxp` is a live validated ASCII `CHARSXP`.
                    const_hash = mix_const_hash(const_hash, k, 5, unsafe { charsxp_bytes(cx, charsxp) });
                }
                ResolvedArg::DefaultNil { .. } => {
                    const_hash = mix_const_hash(const_hash, k, 6, b"NULL");
                }
                _ => {}
            }
            resolved[k] = ra;
        }
    }

    let resolved_slice = &resolved[..nargs];
    let ctx = crate::feedback::CallContext::new(nargs as u8, arg_kinds, flags, const_hash);
    let key = OptClosureKey { stamp, ctx, policy: cx.numeric_policy() };

    // 4. Contextual dispatch cache lookup in `EngineInner::opt_closures`.
    let const_strs_match = |oc: &CompiledOptClosure| -> bool {
        oc.expected_const_strs.iter().all(|(idx, want)| match resolved_slice.get(*idx) {
            Some(ResolvedArg::ConstStr { charsxp, .. } | ResolvedArg::DefaultStr { charsxp, .. }) => {
                // SAFETY: `charsxp` is a live validated ASCII `CHARSXP`.
                unsafe { charsxp_bytes(cx, *charsxp) == want.as_bytes() }
            }
            _ => false,
        })
    };

    #[derive(Clone, Copy)]
    struct FastOptExec {
        code_ptr: OptClosureFn,
        meta_idx: u32,
        code_stamp: u64,
        ret_ty: OptType,
        ret_lgl_fresh: bool,
        spill_len: usize,
    }

    let mut fast_exec: Option<FastOptExec> = None;
    let mut cached: Option<std::rc::Rc<CompiledOptClosure>> = None;
    if let Some(eng) = cx.ext::<Engine>() {
        let mut inner = eng.inner.borrow_mut();
        if let Some(oc) = inner.opt_closures.get(&key) {
            if oc.watched == cx.watched_changes() {
                if !const_strs_match(oc) {
                    // 32-bit FNV-1a hash collision on distinct string arguments: fall back safely to VM.
                    return Ok(OptDispatch::Retry);
                }
                // Preserve R's lazy argument forcing order when the callee performs `<<-`.
                // SAFETY: `resolved_slice` contains live argument expressions.
                if oc.has_super_assign && unsafe { resolved_has_non_literal(resolved_slice) } {
                    return Ok(OptDispatch::Retry);
                }
                let gen_id = oc.gen_id;
                let can_fast = oc.opt_fn.inlined_callees.is_empty()
                    && oc.spill_len <= 32
                    // SAFETY: `fun` is a live `CLOSXP` of `cx`'s isolate.
                    && unsafe { oc.base_guards_ok(cx, fun) };
                if can_fast {
                    fast_exec = Some(FastOptExec {
                        code_ptr: oc.code_ptr,
                        meta_idx: oc.meta_idx,
                        code_stamp: oc.opt_fn.code_stamp,
                        ret_ty: oc.opt_fn.ret_ty,
                        ret_lgl_fresh: oc.opt_fn.ret_lgl_fresh,
                        spill_len: oc.spill_len,
                    });
                } else {
                    cached = Some(std::rc::Rc::clone(oc));
                }
                if gen_id != inner.active_gen_id() {
                    inner.touch_gen(gen_id);
                }
                inner.stats.closure_entries += 1;
            } else {
                inner.opt_closures.remove(&key);
            }
        }
    }

    // 4a. Zero-allocation fast execution path!
    if let Some(fe) = fast_exec {
        let mut spill_stack = [0u64; 32];
        // SAFETY: `fun.tag()` is `fun`'s live enclosure (`CLOENV`).
        let enclos0 = unsafe { fun.tag().addr() as u64 };
        let (raw_res, status, visible, deopt_id) = {
            let head = &crate::prims::state(cx).active_native;
            let active_frame = crate::framestate::ActiveNativeFrame {
                prev: head.get(),
                meta_idx: fe.meta_idx,
                kind: crate::framestate::NativeCodeKind::Closure,
                code_stamp: fe.code_stamp,
                entry_pc: fe.code_ptr as usize,
                initial_depth: 1,
                depth_budget_ptr: std::ptr::null(),
                deopt_pc_ptr: std::ptr::null(),
            };
            // SAFETY: `active_frame` stays pinned on stack until `_guard` drops.
            let _guard = unsafe { crate::framestate::ActiveNativeGuard::push(head, &active_frame) };
            let mut cx_ref: &mut Cx = cx;
            let mut octx = OptCtx {
                cx: std::ptr::from_mut(&mut cx_ref).cast(),
                enclos_table: std::ptr::addr_of!(enclos0),
                status: STATUS_OK,
                visible: VIS_KEEP,
                _pad: 0,
                deopt_id: 0,
                free_out: 0,
            };
            // SAFETY: `octx`, `enclos0`, and `spill_stack` are valid for the call.
            let r = unsafe {
                (fe.code_ptr)(&mut octx, spill_stack.as_mut_ptr(), raw_args[0], raw_args[1], raw_args[2], raw_args[3])
            };
            (r, octx.status, octx.visible, octx.deopt_id)
        };

        if status == STATUS_OK {
            match visible {
                VIS_TRUE => cx.set_visible(true),
                VIS_FALSE => cx.set_visible(false),
                _ => {}
            }
            let slot = match fe.ret_ty {
                OptType::Real => Slot::real(f64::from_bits(raw_res)),
                OptType::Int => Slot::int(raw_res as u32 as i32),
                OptType::Lgl => {
                    let v = raw_res as u32 as i32;
                    if fe.ret_lgl_fresh { Slot::logical_fresh(v) } else { Slot::logical(v) }
                }
                OptType::Str => {
                    let s_owned: Option<String> = {
                        let eng = cx.ext::<Engine>().expect("robigo: native JIT engine");
                        let inner = eng.inner.borrow();
                        inner
                            .opt_closures
                            .get(&key)
                            .and_then(|oc| oc.opt_fn.const_strings.get(raw_res as usize))
                            .cloned()
                    };
                    let Some(text) = s_owned else {
                        return Err(cx.error("robigo: opt-tier string constant index out of range"));
                    };
                    let sexp = cx
                        .retry_alloc(|cx| Ok(cx.mk_string(text.as_bytes(), robigo_rtcore::Encoding::Native)?.sexp()))?;
                    // SAFETY: `sexp` was just allocated on `cx`.
                    unsafe { Slot::object(sexp) }
                }
                // SAFETY: `nil` is immortal `R_NilValue` of this isolate.
                _ => unsafe { Slot::object(nil) },
            };
            // SAFETY: `out_slot` is caller's empty live value-stack slot.
            unsafe { out_slot.write(slot) };
            return Ok(OptDispatch::Handled);
        }

        // Cold deoptimization from the zero-allocation fast path!
        let rc = cx
            .ext::<Engine>()
            .and_then(|eng| eng.inner.borrow().opt_closures.get(&key).map(std::rc::Rc::clone))
            .expect("robigo: active opt closure missing on deopt");
        let arg_inputs = build_arg_inputs(resolved_slice, nil);
        // SAFETY: all Sexps are live; `out_slot` is empty.
        unsafe {
            materialize_opt_deopt(
                cx,
                &rc,
                fun,
                code,
                call,
                rho,
                &arg_inputs[..nargs],
                &[],
                &spill_stack[..fe.spill_len],
                deopt_id,
                out_slot,
            )
        }?;
        let rejected = crate::prims::state(cx).feedback.record_opt_deopt(stamp, ctx);
        if rejected && let Some(eng) = cx.ext::<Engine>() {
            eng.inner.borrow_mut().opt_closures.remove(&key);
        }
        return Ok(OptDispatch::Handled);
    }

    if cached.is_none() {
        // Consult `FeedbackVector` before compiling a new specialized version.
        let fb_state = crate::prims::state(cx).feedback.opt_context_state(stamp, ctx);
        if fb_state == crate::feedback::OptContextState::Rejected {
            return Ok(if has_version { OptDispatch::Retry } else { OptDispatch::RejectClosure });
        }
        if has_version && !cfg.eager {
            let calls = crate::prims::state(cx).feedback.bump_opt_call(stamp, ctx);
            if calls < OPT_SECONDARY_CTX_THRESHOLD || !crate::prims::state(cx).feedback.can_specialize_more(stamp) {
                return Ok(OptDispatch::Retry);
            }
        } else if !crate::prims::state(cx).feedback.can_specialize_more(stamp) {
            return Ok(if has_version { OptDispatch::Retry } else { OptDispatch::RejectClosure });
        }
        // SAFETY: `fun` and `code` are live.
        if !unsafe { code_can_ever_be_opt(cx, fun, code) } {
            crate::prims::state(cx).feedback.mark_opt_rejected(stamp, ctx);
            return Ok(if has_version { OptDispatch::Retry } else { OptDispatch::RejectClosure });
        }
        // SAFETY: `fun`, `code`, `call` are live.
        match unsafe { compile_opt_closure_contextual(cx, fun, code, Some(call), resolved_slice) } {
            Ok(compiled) => {
                let rc = std::rc::Rc::new(compiled);
                if let Some(eng) = cx.ext::<Engine>() {
                    let mut inner = eng.inner.borrow_mut();
                    inner.opt_closures.insert(key, std::rc::Rc::clone(&rc));
                    inner.stats.closure_entries += 1;
                }
                crate::prims::state(cx).feedback.mark_opt_compiled(stamp, ctx);
                // Stamp `MARK_OPT_READY` on `Header::marks` so `closures::try_call`
                // takes the O(1) contextual fast path without consulting
                // `FeedbackVector` on unrelated closures.
                // SAFETY: `code` is a live code object; element 0 is its blob with `Header`.
                unsafe {
                    let hdr = (*(code.inline_data() as *const Sexp)).inline_data() as *mut crate::ir::Header;
                    (*hdr).marks |= crate::ir::MARK_OPT_READY;
                }
                if cfg.trace {
                    eprintln!(
                        "robigo-opt-tier: compiled contextual closure stamp={stamp} nargs={nargs} ctx={:#x} ret={:?}",
                        ctx.0, rc.opt_fn.ret_ty
                    );
                }
                cached = Some(rc);
            }
            Err(reason) => {
                crate::prims::state(cx).feedback.mark_opt_rejected(stamp, ctx);
                super::record_closure_reject(cx, reason, 0);
                return Ok(if has_version { OptDispatch::Retry } else { OptDispatch::RejectClosure });
            }
        }
    }

    let compiled = cached.expect("compiled opt closure");

    // Preserve R's lazy argument forcing order when the callee performs `<<-`.
    // SAFETY: `resolved_slice` contains live argument expressions.
    if compiled.has_super_assign && unsafe { resolved_has_non_literal(resolved_slice) } {
        return Ok(OptDispatch::Retry);
    }

    // 5. General path (inlined callees, large spill frame, or first compiled call).
    let arg_inputs = build_arg_inputs(resolved_slice, nil);
    // SAFETY: `fun`, `code`, `call`, `rho`, and `arg_inputs` are live; `out_slot` is empty.
    let did_deopt =
        unsafe { execute_opt_closure(cx, &compiled, fun, code, call, rho, &arg_inputs[..nargs], out_slot) }?;
    if did_deopt {
        let rejected = crate::prims::state(cx).feedback.record_opt_deopt(stamp, ctx);
        if rejected && let Some(eng) = cx.ext::<Engine>() {
            eng.inner.borrow_mut().opt_closures.remove(&key);
        }
    }
    Ok(OptDispatch::Handled)
}
