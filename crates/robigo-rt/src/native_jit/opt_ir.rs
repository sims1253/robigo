//! Verified effectful optimizing IR for G8 whole-closure compilation (`#1277`,
//! `#1299`, `docs/g3.md` §9.2–§9.3).
//!
//! # Core safety & correctness invariants (enforced by [`OptFunction::verify`])
//!
//! 1. **SSA dominance & well-typedness:** Every [`ValueId`] is defined once
//!    before use, its defining block dominates every use (including every
//!    [`DeoptState`] snapshot that captures it), and every instruction operand,
//!    result, terminator operand, and deopt capture satisfies its [`OptOp`] /
//!    [`OptTerm`] [`OptType`] contract.
//! 2. **Effect-ordered zero-replay deoptimization:** Every [`OptOp`] is
//!    classified by [`EffectKind`] (`Pure`, `MayDeopt`, `Effectful`). Whenever a
//!    deoptimization edge is reachable after an `Effectful` operation at
//!    `vm_pc = e` in logical frame `d`, that frame's resumed `vm_pc` in the
//!    [`DeoptState`] MUST be strictly greater than `e` (`vm_pc > e`). Thus no
//!    committed warning, callback, promise force, or visible store can ever be
//!    replayed on deoptimization.
//! 3. **Multi-frame inlining soundness:** Every [`DeoptState`] carries an
//!    ordered stack of [`FrameSnapshot`]s (`outermost -> innermost`). Every
//!    non-innermost frame specifies the exact caller register (`dst_reg`) and
//!    post-call continuation PC (`vm_pc`) where the inner callee's result lands
//!    when materialized via [`super::deopt::materialize_and_resume`].
//! 4. **Optimization refinement ([`check_refinement`]):** Optimizing passes
//!    must preserve all observable effect ordering, deoptimization states,
//!    terminators, and surviving instruction definitions, and may only drop a
//!    guard when a dominating identical guard survives with no intervening
//!    invalidating effect.
use robigo_heap::Sexp;
use robigo_rtbuiltins::kernel::arith::{DIVOP, MINUSOP, PLUSOP, TIMESOP};
use robigo_rtbuiltins::kernel::relop::{EQOP, GEOP, GTOP, LEOP, LTOP, NEOP};
use std::collections::{HashMap, HashSet};

/// Opcode discriminant for `OptOp::Logic` (`&`, matching `Inline::Logic(1)` / `Op::Logic`).
pub const LOGIC_AND: u8 = 1;
/// Opcode discriminant for `OptOp::Logic` (`|`, matching `Inline::Logic(2)` / `Op::Logic`).
pub const LOGIC_OR: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValueId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeoptId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum OptType {
    Real = 0,
    Int = 1,
    Lgl = 2,
    Nil = 3,
    Boxed = 4,
    Void = 5,
    Str = 6,
}

impl OptType {
    #[inline]
    pub const fn is_unboxed_scalar(self) -> bool {
        matches!(self, OptType::Real | OptType::Int | OptType::Lgl)
    }

    #[inline]
    pub const fn is_int_or_lgl(self) -> bool {
        matches!(self, OptType::Int | OptType::Lgl)
    }

    /// Map to `native_jit::abi::JType` discriminant (or `0xFF` for boxed/nil/str).
    #[inline]
    pub const fn to_jtype_byte(self) -> u8 {
        match self {
            OptType::Real => super::abi::JType::Real as u8,
            OptType::Int => super::abi::JType::Int as u8,
            OptType::Lgl => super::abi::JType::Lgl as u8,
            OptType::Nil | OptType::Boxed | OptType::Void | OptType::Str => 0xFF,
        }
    }
}

/// Result type of binary [`OptOp::Arith`] on two unboxed scalar operands.
#[inline]
pub const fn arith_result_ty(op: u8, lhs: OptType, rhs: OptType) -> OptType {
    if matches!(lhs, OptType::Real) || matches!(rhs, OptType::Real) || op == DIVOP {
        OptType::Real
    } else {
        OptType::Int
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectKind {
    Pure,
    MayDeopt,
    /// Commits an observable R side effect (store, `<<-`, call, warning,
    /// allocation, visibility change). Never reordered across other effects or
    /// replayed after deoptimization.
    Effectful,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OptSlotValue {
    Val(ValueId),
    ConstReal(f64),
    ConstInt(i32),
    ConstLgl(i32),
    ConstLglFresh(i32),
    ConstNil,
    ConstStr(u32),
    DelayedArg(u16),
    Missing,
    Unbound,
    /// Deferred `Op::GetFun` result: resolve immortal symbol `sym` as a
    /// function in this frame's enclosing environment on deoptimization (keeps
    /// compiled code moving-GC safe while restoring the callee register if a
    /// forced deopt lands right on `Op::Call`).
    FunLookup(Sexp),
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameSnapshot {
    pub code_stamp: u64,
    pub depth: u16,
    /// Bytecode PC where the VM will resume this frame.
    /// For non-innermost frames (`depth < innermost`), this is the continuation
    /// PC right after the inlined `Op::Call`.
    pub vm_pc: u32,
    pub dst_reg: Option<u16>,
    pub nargs: u16,
    pub nslots: u16,
    /// Slot bindings `(slot_index, value)` for formals and any modified locals
    /// (in exact definition order for GNU R `ls(sorted = FALSE)` fidelity).
    pub slots: Vec<(u16, OptSlotValue)>,
    pub regs: Vec<(u16, OptSlotValue)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeoptState {
    pub frames: Vec<FrameSnapshot>,
    /// Visibility flag at the deopt point (`VIS_KEEP = 0`, `VIS_TRUE = 1`, `VIS_FALSE = 2`).
    pub visible: u8,
}

impl DeoptState {
    #[inline]
    pub fn innermost(&self) -> Option<&FrameSnapshot> {
        self.frames.last()
    }
}

#[derive(Clone, Debug)]
pub struct OptInst {
    /// Resulting SSA value (always unique within the function).
    pub id: ValueId,
    pub ty: OptType,
    pub vm_pc: u32,
    pub frame_depth: u16,
    pub op: OptOp,
}

#[derive(Clone, Debug)]
pub enum OptOp {
    // ---- Pure value ops ----
    ConstReal(f64),
    ConstInt(i32),
    ConstLgl(i32),
    ConstNil,
    ConstStr(u32),
    Param(u16),
    /// Read local/formal slot `slot` (0-based in `shape`).
    ReadSlot(u16),
    Arith {
        op: u8,
        lhs: ValueId,
        rhs: ValueId,
        deopt: DeoptId,
    },
    Arith1 {
        op: u8,
        val: ValueId,
    },
    Relop {
        op: u8,
        lhs: ValueId,
        rhs: ValueId,
    },
    Not(ValueId),
    Logic {
        op: u8,
        lhs: ValueId,
        rhs: ValueId,
    },

    // ---- Speculative guards (MayDeopt) ----
    GuardBase {
        sym: Sexp,
        deopt: DeoptId,
    },
    GuardType {
        val: ValueId,
        expected: OptType,
        deopt: DeoptId,
    },
    ReadFreeScalar {
        sym: Sexp,
        expected: OptType,
        deopt: DeoptId,
    },
    ForceDeopt(DeoptId),

    // ---- Effectful ops (never reordered across effects, never replayed) ----
    WriteSlot {
        slot: u16,
        val: ValueId,
        post_deopt: DeoptId,
    },
    /// Super-assign `sym <<- val` in the closure's enclosing environment
    /// (`setVar` via runtime ABI helper). Deopts at `pre_deopt` BEFORE
    /// committing if the binding is locked/active/missing; once committed,
    /// subsequent deopts resume strictly past `vm_pc` (`post_deopt`).
    WriteSuperVar {
        sym: Sexp,
        val: ValueId,
        pre_deopt: DeoptId,
        post_deopt: DeoptId,
    },
    SetVis(bool),
}

impl OptOp {
    #[inline]
    pub const fn effect(&self) -> EffectKind {
        match self {
            OptOp::ConstReal(_)
            | OptOp::ConstInt(_)
            | OptOp::ConstLgl(_)
            | OptOp::ConstNil
            | OptOp::ConstStr(_)
            | OptOp::Param(_)
            | OptOp::ReadSlot(_)
            | OptOp::Arith1 { .. }
            | OptOp::Relop { .. }
            | OptOp::Not(_)
            | OptOp::Logic { .. } => EffectKind::Pure,
            OptOp::Arith { .. }
            | OptOp::GuardBase { .. }
            | OptOp::GuardType { .. }
            | OptOp::ReadFreeScalar { .. }
            | OptOp::ForceDeopt(_) => EffectKind::MayDeopt,
            OptOp::WriteSlot { .. } | OptOp::WriteSuperVar { .. } | OptOp::SetVis(_) => EffectKind::Effectful,
        }
    }

    /// True iff executing this op may mutate an enclosing environment binding
    /// and therefore invalidate previously checked `GuardBase` assumptions.
    #[inline]
    pub const fn invalidates_base_guard(&self) -> bool {
        matches!(self, OptOp::WriteSuperVar { .. })
    }

    pub fn for_each_operand(&self, mut f: impl FnMut(ValueId)) {
        match *self {
            OptOp::ConstReal(_)
            | OptOp::ConstInt(_)
            | OptOp::ConstLgl(_)
            | OptOp::ConstNil
            | OptOp::ConstStr(_)
            | OptOp::Param(_)
            | OptOp::ReadSlot(_)
            | OptOp::GuardBase { .. }
            | OptOp::ReadFreeScalar { .. }
            | OptOp::ForceDeopt(_)
            | OptOp::SetVis(_) => {}
            OptOp::Arith { lhs, rhs, .. } | OptOp::Relop { lhs, rhs, .. } | OptOp::Logic { lhs, rhs, .. } => {
                f(lhs);
                f(rhs);
            }
            OptOp::Arith1 { val, .. }
            | OptOp::Not(val)
            | OptOp::GuardType { val, .. }
            | OptOp::WriteSlot { val, .. }
            | OptOp::WriteSuperVar { val, .. } => f(val),
        }
    }
}

#[derive(Clone, Debug)]
pub enum OptTerm {
    Jump(BlockId),
    Branch { cond: ValueId, then_blk: BlockId, else_blk: BlockId, deopt_na: DeoptId },
    Return { val: ValueId, visible: u8 },
    Deopt(DeoptId),
}

#[derive(Clone, Debug)]
pub struct OptBlock {
    pub id: BlockId,
    pub insts: Vec<OptInst>,
    pub term: OptTerm,
}

/// Descriptor of an inlined callee attached to an [`OptFunction`].
///
/// Stores ONLY immortal symbols and stable `code_stamp`s (never movable heap
/// `CLOSXP` / `Code` pointers), so a compiled unit stays 100% safe across
/// moving GC (`ROBIGO_GC_MOVE=1`) and automatically validates callee identity
/// on entry!
#[derive(Clone, Debug)]
pub struct InlinedCalleeMeta {
    pub frame_depth: u16,
    pub parent_depth: u16,
    pub code_stamp: u64,
    pub call_vm_pc: u32,
    pub call_const_idx: u16,
    pub callee_sym: Sexp,
    pub nargs: u16,
    pub nslots: u16,
}

#[derive(Clone, Debug)]
pub struct OptFunction {
    pub code_stamp: u64,
    pub nargs: u16,
    pub nslots: u16,
    pub arg_types: Vec<OptType>,
    pub ret_ty: OptType,
    /// When `ret_ty == OptType::Lgl`, true iff the return value is a fresh
    /// `allocVector(LGLSXP, 1)` rather than GNU R's shared `ScalarLogical`.
    pub ret_lgl_fresh: bool,
    /// Per-`ValueId` static logical provenance (indexed by `ValueId.0`).
    pub(crate) val_lgl_prov: Vec<super::abi::LglProv>,
    pub blocks: Vec<OptBlock>,
    pub deopts: Vec<DeoptState>,
    pub inlined_callees: Vec<InlinedCalleeMeta>,
    /// Interned constant ASCII strings referenced by `OptSlotValue::ConstStr(idx)`
    /// (zero movable heap pointers!).
    pub const_strings: Vec<String>,
    next_val: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeExpectation {
    Exact(OptType),
    /// Any unboxed scalar (`Real | Int | Lgl`).
    UnboxedScalar,
    /// Integer or logical scalar (`Int | Lgl`).
    IntOrLgl,
    /// Any non-`Void` value type.
    NonVoid,
    /// Value type that `materialize_opt_deopt` can reconstruct from a spill slot (`Real | Int | Lgl | Str`).
    DeoptMaterializable,
    /// Returnable value type (`Real | Int | Lgl | Nil | Str`).
    Returnable,
}

impl TypeExpectation {
    #[inline]
    const fn matches(self, actual: OptType) -> bool {
        match self {
            TypeExpectation::Exact(t) => actual as u8 == t as u8,
            TypeExpectation::UnboxedScalar => actual.is_unboxed_scalar(),
            TypeExpectation::IntOrLgl => actual.is_int_or_lgl(),
            TypeExpectation::NonVoid => !matches!(actual, OptType::Void),
            TypeExpectation::DeoptMaterializable => actual.is_unboxed_scalar() || matches!(actual, OptType::Str),
            TypeExpectation::Returnable => actual.is_unboxed_scalar() || matches!(actual, OptType::Nil | OptType::Str),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyError {
    EmptyFunction,
    BlockIdMismatch { index: usize, found: BlockId },
    DuplicateValueId(ValueId),
    UndefinedValue { blk: BlockId, val: ValueId },
    NonDominatingUse { blk: BlockId, val: ValueId, def_blk: BlockId },
    InvalidBlockTarget { blk: BlockId, target: BlockId },
    InvalidDeoptId { blk: BlockId, deopt: DeoptId },
    EmptyDeoptFrames(DeoptId),
    MissingOuterDstReg { deopt: DeoptId, frame_idx: usize },
    InvalidFrameMeta { deopt: DeoptId, frame_idx: usize },
    UnknownFrameDepth { blk: BlockId, inst: ValueId, frame_depth: u16 },
    InvalidOpcode { blk: BlockId, inst: ValueId, op_kind: &'static str, op: u8 },
    TypeMismatch { blk: BlockId, inst: Option<ValueId>, role: &'static str, expected: TypeExpectation, actual: OptType },
    InvalidParamIndex { blk: BlockId, inst: ValueId, index: u16, nargs: u16 },
    InvalidSlotIndex { blk: BlockId, inst: ValueId, slot: u16, nslots: u16 },
    InvalidConstStrIndex { idx: u32, len: usize },
    EffectReplayViolation { deopt: DeoptId, frame_depth: u16, effect_pc: u32, resume_pc: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefinementError {
    InvalidBefore(VerifyError),
    InvalidAfter(VerifyError),
    SignatureMismatch(&'static str),
    BlockCountMismatch { before: usize, after: usize },
    DeoptCountMismatch { before: usize, after: usize },
    DeoptStateMismatch { deopt: DeoptId },
    TerminatorMismatch { blk: BlockId },
    EffectOrderMismatch { blk: BlockId, before_inst: Option<ValueId>, after_inst: Option<ValueId> },
    RemovedRequiredGuard { blk: BlockId, inst: ValueId },
    InstructionMismatch { blk: BlockId, inst: ValueId },
}

impl OptFunction {
    pub fn new(code_stamp: u64, nargs: u16, nslots: u16, arg_types: Vec<OptType>, ret_ty: OptType) -> Self {
        Self {
            code_stamp,
            nargs,
            nslots,
            arg_types,
            ret_ty,
            ret_lgl_fresh: false,
            val_lgl_prov: Vec::new(),
            blocks: Vec::new(),
            deopts: Vec::new(),
            inlined_callees: Vec::new(),
            const_strings: Vec::new(),
            next_val: 0,
        }
    }

    pub fn intern_const_str(&mut self, s: &str) -> u32 {
        if let Some(pos) = self.const_strings.iter().position(|x| x == s) {
            return pos as u32;
        }
        let idx = self.const_strings.len() as u32;
        self.const_strings.push(s.to_owned());
        idx
    }

    pub fn has_native_return(&self) -> bool {
        self.blocks.iter().any(|b| matches!(b.term, OptTerm::Return { .. }))
    }

    pub fn alloc_val(&mut self) -> ValueId {
        let id = ValueId(self.next_val);
        self.next_val += 1;
        id
    }

    pub fn add_deopt(&mut self, state: DeoptState) -> DeoptId {
        let id = DeoptId(self.deopts.len() as u32);
        self.deopts.push(state);
        id
    }

    pub fn add_block(&mut self, term: OptTerm) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(OptBlock { id, insts: Vec::new(), term });
        id
    }

    pub fn push_inst(&mut self, blk: BlockId, ty: OptType, vm_pc: u32, frame_depth: u16, op: OptOp) -> ValueId {
        let id = self.alloc_val();
        self.blocks[blk.0 as usize].insts.push(OptInst { id, ty, vm_pc, frame_depth, op });
        if self.val_lgl_prov.len() <= id.0 as usize {
            self.val_lgl_prov.resize(id.0 as usize + 1, super::abi::LglProv::Shared);
        }
        id
    }

    #[inline]
    pub(crate) fn set_lgl_prov(&mut self, id: ValueId, prov: super::abi::LglProv) {
        if self.val_lgl_prov.len() <= id.0 as usize {
            self.val_lgl_prov.resize(id.0 as usize + 1, super::abi::LglProv::Shared);
        }
        self.val_lgl_prov[id.0 as usize] = prov;
    }

    #[inline]
    pub(crate) fn lgl_prov(&self, id: ValueId) -> super::abi::LglProv {
        self.val_lgl_prov.get(id.0 as usize).copied().unwrap_or(super::abi::LglProv::Shared)
    }

    fn compute_dominators(&self) -> Vec<HashSet<usize>> {
        let n = self.blocks.len();
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (i, b) in self.blocks.iter().enumerate() {
            match b.term {
                OptTerm::Jump(t) => {
                    if (t.0 as usize) < n {
                        preds[t.0 as usize].push(i);
                    }
                }
                OptTerm::Branch { then_blk, else_blk, .. } => {
                    if (then_blk.0 as usize) < n {
                        preds[then_blk.0 as usize].push(i);
                    }
                    if (else_blk.0 as usize) < n {
                        preds[else_blk.0 as usize].push(i);
                    }
                }
                OptTerm::Return { .. } | OptTerm::Deopt(_) => {}
            }
        }
        let all: HashSet<usize> = (0..n).collect();
        let mut dom: Vec<HashSet<usize>> = vec![all; n];
        if n == 0 {
            return dom;
        }
        dom[0] = HashSet::from([0]);
        let mut changed = true;
        while changed {
            changed = false;
            for b in 1..n {
                if preds[b].is_empty() {
                    continue;
                }
                let mut iter = preds[b].iter();
                let first = *iter.next().unwrap();
                let mut next = dom[first].clone();
                for &p in iter {
                    next.retain(|x| dom[p].contains(x));
                }
                next.insert(b);
                if next != dom[b] {
                    dom[b] = next;
                    changed = true;
                }
            }
        }
        dom
    }

    pub fn verify(&self) -> Result<(), VerifyError> {
        let n = self.blocks.len();
        if n == 0 {
            return Err(VerifyError::EmptyFunction);
        }

        // 1. Validate block IDs, block targets, and collect value definitions & types.
        let mut def_loc: HashMap<ValueId, (usize, usize)> = HashMap::new();
        let mut def_ty: HashMap<ValueId, OptType> = HashMap::new();
        for (bi, blk) in self.blocks.iter().enumerate() {
            if blk.id != BlockId(bi as u32) {
                return Err(VerifyError::BlockIdMismatch { index: bi, found: blk.id });
            }
            for (ii, inst) in blk.insts.iter().enumerate() {
                if def_loc.insert(inst.id, (bi, ii)).is_some() {
                    return Err(VerifyError::DuplicateValueId(inst.id));
                }
                def_ty.insert(inst.id, inst.ty);
            }
            match blk.term {
                OptTerm::Jump(t) => {
                    if (t.0 as usize) >= n {
                        return Err(VerifyError::InvalidBlockTarget { blk: blk.id, target: t });
                    }
                }
                OptTerm::Branch { then_blk, else_blk, deopt_na, .. } => {
                    if (then_blk.0 as usize) >= n {
                        return Err(VerifyError::InvalidBlockTarget { blk: blk.id, target: then_blk });
                    }
                    if (else_blk.0 as usize) >= n {
                        return Err(VerifyError::InvalidBlockTarget { blk: blk.id, target: else_blk });
                    }
                    if (deopt_na.0 as usize) >= self.deopts.len() {
                        return Err(VerifyError::InvalidDeoptId { blk: blk.id, deopt: deopt_na });
                    }
                }
                OptTerm::Deopt(d) => {
                    if (d.0 as usize) >= self.deopts.len() {
                        return Err(VerifyError::InvalidDeoptId { blk: blk.id, deopt: d });
                    }
                }
                OptTerm::Return { .. } => {}
            }
        }

        // 2. Validate DeoptState structural invariants.
        for (di, ds) in self.deopts.iter().enumerate() {
            let did = DeoptId(di as u32);
            if ds.frames.is_empty() {
                return Err(VerifyError::EmptyDeoptFrames(did));
            }
            for (fi, frame) in ds.frames.iter().enumerate() {
                if fi + 1 < ds.frames.len() && frame.dst_reg.is_none() {
                    return Err(VerifyError::MissingOuterDstReg { deopt: did, frame_idx: fi });
                }
                let frame_meta_ok = if frame.depth == 0 {
                    frame.code_stamp == self.code_stamp
                } else {
                    self.inlined_callees
                        .iter()
                        .any(|c| c.frame_depth == frame.depth && c.code_stamp == frame.code_stamp)
                };
                if !frame_meta_ok {
                    return Err(VerifyError::InvalidFrameMeta { deopt: did, frame_idx: fi });
                }
                for &(_, sv) in frame.slots.iter().chain(frame.regs.iter()) {
                    if let OptSlotValue::ConstStr(idx) = sv
                        && (idx as usize) >= self.const_strings.len()
                    {
                        return Err(VerifyError::InvalidConstStrIndex { idx, len: self.const_strings.len() });
                    }
                }
            }
        }

        let dom = self.compute_dominators();
        let check_val = |use_blk: usize, use_idx: usize, v: ValueId| -> Result<OptType, VerifyError> {
            let Some(&(def_blk, def_idx)) = def_loc.get(&v) else {
                return Err(VerifyError::UndefinedValue { blk: BlockId(use_blk as u32), val: v });
            };
            if def_blk == use_blk {
                if def_idx >= use_idx {
                    return Err(VerifyError::NonDominatingUse {
                        blk: BlockId(use_blk as u32),
                        val: v,
                        def_blk: BlockId(def_blk as u32),
                    });
                }
            } else if !dom[use_blk].contains(&def_blk) {
                return Err(VerifyError::NonDominatingUse {
                    blk: BlockId(use_blk as u32),
                    val: v,
                    def_blk: BlockId(def_blk as u32),
                });
            }
            Ok(def_ty[&v])
        };

        let expect_ty = |blk: BlockId,
                         inst: Option<ValueId>,
                         role: &'static str,
                         expected: TypeExpectation,
                         actual: OptType|
         -> Result<(), VerifyError> {
            if expected.matches(actual) {
                Ok(())
            } else {
                Err(VerifyError::TypeMismatch { blk, inst, role, expected, actual })
            }
        };

        let check_deopt =
            |use_blk: usize, use_idx: usize, inst: Option<ValueId>, did: DeoptId| -> Result<(), VerifyError> {
                let blk_id = BlockId(use_blk as u32);
                let ds =
                    self.deopts.get(did.0 as usize).ok_or(VerifyError::InvalidDeoptId { blk: blk_id, deopt: did })?;
                for frame in &ds.frames {
                    for &(_, sv) in frame.slots.iter().chain(frame.regs.iter()) {
                        if let OptSlotValue::Val(v) = sv {
                            let ty = check_val(use_blk, use_idx, v)?;
                            expect_ty(blk_id, inst, "deopt", TypeExpectation::DeoptMaterializable, ty)?;
                        }
                    }
                }
                Ok(())
            };

        let frame_max_nslots = |blk: BlockId, inst: ValueId, frame_depth: u16| -> Result<u16, VerifyError> {
            if frame_depth == 0 {
                Ok(self.nslots)
            } else {
                // Multiple distinct callees may be inlined at the same depth;
                // take the maximum `nslots` across callees at `frame_depth` so
                // valid multi-callee IR is accepted while unknown depths and
                // out-of-bounds slots are rejected.
                self.inlined_callees
                    .iter()
                    .filter(|c| c.frame_depth == frame_depth)
                    .map(|c| c.nslots)
                    .max()
                    .ok_or(VerifyError::UnknownFrameDepth { blk, inst, frame_depth })
            }
        };

        // 3. SSA dominance + operand & result type checking across all ops and terminators.
        for (bi, blk) in self.blocks.iter().enumerate() {
            let blk_id = BlockId(bi as u32);
            for (ii, inst) in blk.insts.iter().enumerate() {
                if inst.frame_depth > 0 && !self.inlined_callees.iter().any(|c| c.frame_depth == inst.frame_depth) {
                    return Err(VerifyError::UnknownFrameDepth {
                        blk: blk_id,
                        inst: inst.id,
                        frame_depth: inst.frame_depth,
                    });
                }
                let iid = Some(inst.id);
                match inst.op {
                    OptOp::ConstReal(_) => {
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Real), inst.ty)?;
                    }
                    OptOp::ConstInt(_) => {
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Int), inst.ty)?;
                    }
                    OptOp::ConstLgl(_) => {
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Lgl), inst.ty)?;
                    }
                    OptOp::ConstNil => {
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Nil), inst.ty)?;
                    }
                    OptOp::ConstStr(idx) => {
                        if (idx as usize) >= self.const_strings.len() {
                            return Err(VerifyError::InvalidConstStrIndex { idx, len: self.const_strings.len() });
                        }
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Str), inst.ty)?;
                    }
                    OptOp::Param(k) => {
                        let Some(&arg_ty) = self.arg_types.get(k as usize) else {
                            return Err(VerifyError::InvalidParamIndex {
                                blk: blk_id,
                                inst: inst.id,
                                index: k,
                                nargs: self.arg_types.len() as u16,
                            });
                        };
                        expect_ty(blk_id, iid, "param", TypeExpectation::NonVoid, arg_ty)?;
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(arg_ty), inst.ty)?;
                    }
                    OptOp::ReadSlot(slot) => {
                        let max_slots = frame_max_nslots(blk_id, inst.id, inst.frame_depth)?;
                        if slot >= max_slots {
                            return Err(VerifyError::InvalidSlotIndex {
                                blk: blk_id,
                                inst: inst.id,
                                slot,
                                nslots: max_slots,
                            });
                        }
                        expect_ty(blk_id, iid, "result", TypeExpectation::NonVoid, inst.ty)?;
                    }
                    OptOp::Arith { op, lhs, rhs, deopt } => {
                        if !matches!(op, PLUSOP | MINUSOP | TIMESOP | DIVOP) {
                            return Err(VerifyError::InvalidOpcode {
                                blk: blk_id,
                                inst: inst.id,
                                op_kind: "arith",
                                op,
                            });
                        }
                        let lhs_ty = check_val(bi, ii, lhs)?;
                        let rhs_ty = check_val(bi, ii, rhs)?;
                        expect_ty(blk_id, iid, "lhs", TypeExpectation::UnboxedScalar, lhs_ty)?;
                        expect_ty(blk_id, iid, "rhs", TypeExpectation::UnboxedScalar, rhs_ty)?;
                        let expected_res = arith_result_ty(op, lhs_ty, rhs_ty);
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(expected_res), inst.ty)?;
                        check_deopt(bi, ii, iid, deopt)?;
                    }
                    OptOp::Arith1 { op, val } => {
                        if !matches!(op, PLUSOP | MINUSOP) {
                            return Err(VerifyError::InvalidOpcode {
                                blk: blk_id,
                                inst: inst.id,
                                op_kind: "arith1",
                                op,
                            });
                        }
                        let val_ty = check_val(bi, ii, val)?;
                        expect_ty(blk_id, iid, "val", TypeExpectation::UnboxedScalar, val_ty)?;
                        let expected_res = if val_ty == OptType::Real { OptType::Real } else { OptType::Int };
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(expected_res), inst.ty)?;
                    }
                    OptOp::Relop { op, lhs, rhs } => {
                        if !matches!(op, EQOP | NEOP | LTOP | LEOP | GEOP | GTOP) {
                            return Err(VerifyError::InvalidOpcode {
                                blk: blk_id,
                                inst: inst.id,
                                op_kind: "relop",
                                op,
                            });
                        }
                        let lhs_ty = check_val(bi, ii, lhs)?;
                        let rhs_ty = check_val(bi, ii, rhs)?;
                        expect_ty(blk_id, iid, "lhs", TypeExpectation::UnboxedScalar, lhs_ty)?;
                        expect_ty(blk_id, iid, "rhs", TypeExpectation::UnboxedScalar, rhs_ty)?;
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Lgl), inst.ty)?;
                    }
                    OptOp::Not(val) => {
                        let val_ty = check_val(bi, ii, val)?;
                        expect_ty(blk_id, iid, "val", TypeExpectation::UnboxedScalar, val_ty)?;
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Lgl), inst.ty)?;
                    }
                    OptOp::Logic { op, lhs, rhs } => {
                        if !matches!(op, LOGIC_AND | LOGIC_OR) {
                            return Err(VerifyError::InvalidOpcode {
                                blk: blk_id,
                                inst: inst.id,
                                op_kind: "logic",
                                op,
                            });
                        }
                        let lhs_ty = check_val(bi, ii, lhs)?;
                        let rhs_ty = check_val(bi, ii, rhs)?;
                        expect_ty(blk_id, iid, "lhs", TypeExpectation::IntOrLgl, lhs_ty)?;
                        expect_ty(blk_id, iid, "rhs", TypeExpectation::IntOrLgl, rhs_ty)?;
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Lgl), inst.ty)?;
                    }
                    OptOp::GuardBase { deopt, .. } => {
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Void), inst.ty)?;
                        check_deopt(bi, ii, iid, deopt)?;
                    }
                    OptOp::GuardType { val, expected, deopt } => {
                        let val_ty = check_val(bi, ii, val)?;
                        expect_ty(blk_id, iid, "val", TypeExpectation::NonVoid, val_ty)?;
                        expect_ty(blk_id, iid, "guard_expected", TypeExpectation::NonVoid, expected)?;
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Void), inst.ty)?;
                        check_deopt(bi, ii, iid, deopt)?;
                    }
                    OptOp::ReadFreeScalar { expected, deopt, .. } => {
                        expect_ty(blk_id, iid, "expected", TypeExpectation::UnboxedScalar, expected)?;
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(expected), inst.ty)?;
                        check_deopt(bi, ii, iid, deopt)?;
                    }
                    OptOp::ForceDeopt(deopt) => {
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Void), inst.ty)?;
                        check_deopt(bi, ii, iid, deopt)?;
                    }
                    OptOp::WriteSlot { slot, val, post_deopt } => {
                        let mut max_slots = frame_max_nslots(blk_id, inst.id, inst.frame_depth)?;
                        if inst.frame_depth > 0
                            && let Some(ds) = self.deopts.get(post_deopt.0 as usize)
                            && let Some(frame) = ds.frames.iter().find(|f| f.depth == inst.frame_depth)
                            && let Some(callee) = self
                                .inlined_callees
                                .iter()
                                .find(|c| c.frame_depth == frame.depth && c.code_stamp == frame.code_stamp)
                        {
                            max_slots = callee.nslots;
                        }
                        if slot >= max_slots {
                            return Err(VerifyError::InvalidSlotIndex {
                                blk: blk_id,
                                inst: inst.id,
                                slot,
                                nslots: max_slots,
                            });
                        }
                        let val_ty = check_val(bi, ii, val)?;
                        expect_ty(blk_id, iid, "val", TypeExpectation::UnboxedScalar, val_ty)?;
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Void), inst.ty)?;
                        check_deopt(bi, ii + 1, iid, post_deopt)?;
                    }
                    OptOp::WriteSuperVar { val, pre_deopt, post_deopt, .. } => {
                        let val_ty = check_val(bi, ii, val)?;
                        expect_ty(blk_id, iid, "val", TypeExpectation::UnboxedScalar, val_ty)?;
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Void), inst.ty)?;
                        check_deopt(bi, ii, iid, pre_deopt)?;
                        check_deopt(bi, ii + 1, iid, post_deopt)?;
                    }
                    OptOp::SetVis(_) => {
                        expect_ty(blk_id, iid, "result", TypeExpectation::Exact(OptType::Void), inst.ty)?;
                    }
                }
            }
            let end_idx = blk.insts.len();
            match blk.term {
                OptTerm::Branch { cond, deopt_na, .. } => {
                    let cond_ty = check_val(bi, end_idx, cond)?;
                    expect_ty(blk_id, None, "cond", TypeExpectation::UnboxedScalar, cond_ty)?;
                    check_deopt(bi, end_idx, None, deopt_na)?;
                }
                OptTerm::Return { val, .. } => {
                    let val_ty = check_val(bi, end_idx, val)?;
                    expect_ty(blk_id, None, "return_signature", TypeExpectation::Returnable, self.ret_ty)?;
                    expect_ty(blk_id, None, "return", TypeExpectation::Exact(self.ret_ty), val_ty)?;
                }
                OptTerm::Deopt(d) => check_deopt(bi, end_idx, None, d)?,
                OptTerm::Jump(_) => {}
            }
        }

        // 4. Effect-ordering zero-replay verification (forward dataflow):
        //    Track the highest committed effect `vm_pc` per frame depth along
        //    every reachable CFG path. At every deopt reachable after an effect
        //    in frame `d` at `effect_pc`, that frame's resume PC MUST satisfy
        //    `resume_pc > effect_pc`.
        let mut in_eff: Vec<Option<HashMap<u16, u32>>> = vec![None; n];
        in_eff[0] = Some(HashMap::new());
        let mut work = vec![0usize];
        while let Some(bi) = work.pop() {
            let mut cur = in_eff[bi].clone().unwrap();
            let blk = &self.blocks[bi];

            let verify_no_replay = |did: DeoptId, committed: &HashMap<u16, u32>| -> Result<(), VerifyError> {
                let ds = &self.deopts[did.0 as usize];
                for frame in &ds.frames {
                    if let Some(&eff_pc) = committed.get(&frame.depth)
                        && frame.vm_pc <= eff_pc
                    {
                        return Err(VerifyError::EffectReplayViolation {
                            deopt: did,
                            frame_depth: frame.depth,
                            effect_pc: eff_pc,
                            resume_pc: frame.vm_pc,
                        });
                    }
                }
                Ok(())
            };

            for inst in &blk.insts {
                match inst.op {
                    OptOp::Arith { deopt, .. }
                    | OptOp::GuardBase { deopt, .. }
                    | OptOp::GuardType { deopt, .. }
                    | OptOp::ReadFreeScalar { deopt, .. }
                    | OptOp::ForceDeopt(deopt) => {
                        verify_no_replay(deopt, &cur)?;
                    }
                    OptOp::WriteSuperVar { pre_deopt, post_deopt, .. } => {
                        // `pre_deopt` fires BEFORE the store commits.
                        verify_no_replay(pre_deopt, &cur)?;
                        // Commit the effect, then verify `post_deopt` is strictly past it.
                        cur.entry(inst.frame_depth).and_modify(|p| *p = (*p).max(inst.vm_pc)).or_insert(inst.vm_pc);
                        verify_no_replay(post_deopt, &cur)?;
                    }
                    OptOp::WriteSlot { post_deopt, .. } => {
                        cur.entry(inst.frame_depth).and_modify(|p| *p = (*p).max(inst.vm_pc)).or_insert(inst.vm_pc);
                        verify_no_replay(post_deopt, &cur)?;
                    }
                    OptOp::SetVis(_) => {
                        cur.entry(inst.frame_depth).and_modify(|p| *p = (*p).max(inst.vm_pc)).or_insert(inst.vm_pc);
                    }
                    _ => {}
                }
            }

            match blk.term {
                OptTerm::Branch { deopt_na, then_blk, else_blk, .. } => {
                    verify_no_replay(deopt_na, &cur)?;
                    for tgt in [then_blk.0 as usize, else_blk.0 as usize] {
                        Self::merge_effects(&mut in_eff, &mut work, tgt, &cur);
                    }
                }
                OptTerm::Deopt(d) => {
                    verify_no_replay(d, &cur)?;
                }
                OptTerm::Jump(t) => {
                    Self::merge_effects(&mut in_eff, &mut work, t.0 as usize, &cur);
                }
                OptTerm::Return { .. } => {}
            }
        }

        Ok(())
    }

    fn merge_effects(
        in_eff: &mut [Option<HashMap<u16, u32>>],
        work: &mut Vec<usize>,
        tgt: usize,
        cur: &HashMap<u16, u32>,
    ) {
        match &mut in_eff[tgt] {
            None => {
                in_eff[tgt] = Some(cur.clone());
                work.push(tgt);
            }
            Some(ex) => {
                let mut changed = false;
                for (&d, &pc) in cur {
                    match ex.get_mut(&d) {
                        Some(old) if pc > *old => {
                            *old = pc;
                            changed = true;
                        }
                        None => {
                            ex.insert(d, pc);
                            changed = true;
                        }
                        _ => {}
                    }
                }
                if changed {
                    work.push(tgt);
                }
            }
        }
    }

    /// Run effect-preserving optimizing passes on this IR function:
    /// 1. Redundant `GuardBase` elimination within basic blocks (reset across
    ///    any enclosing-environment-mutating boundary such as `WriteSuperVar`).
    /// 2. Dead pure instruction elimination (never removing any value captured
    ///    by a live `DeoptState` or any `MayDeopt`/`Effectful` instruction).
    pub fn optimize(&mut self) {
        // Pass 1: intra-block redundant `GuardBase` elimination (respects effect barriers).
        for blk in &mut self.blocks {
            // address-key: immortal SYMSXP symbols (never moved by GC)
            let mut seen_guards: HashSet<Sexp> = HashSet::new();
            blk.insts.retain(|inst| match inst.op {
                OptOp::GuardBase { sym, .. } => seen_guards.insert(sym),
                ref op if op.invalidates_base_guard() => {
                    // `<<-` could shadow a base symbol in an enclosing frame!
                    seen_guards.clear();
                    true
                }
                _ => true,
            });
        }

        // Pass 2: dead pure instruction elimination.
        let mut live: HashSet<ValueId> = HashSet::new();
        for ds in &self.deopts {
            for f in &ds.frames {
                for &(_, sv) in &f.slots {
                    if let OptSlotValue::Val(v) = sv {
                        live.insert(v);
                    }
                }
                for &(_, sv) in &f.regs {
                    if let OptSlotValue::Val(v) = sv {
                        live.insert(v);
                    }
                }
            }
        }
        for blk in &self.blocks {
            match blk.term {
                OptTerm::Branch { cond, .. } => {
                    live.insert(cond);
                }
                OptTerm::Return { val, .. } => {
                    live.insert(val);
                }
                OptTerm::Jump(_) | OptTerm::Deopt(_) => {}
            }
            for inst in &blk.insts {
                if inst.op.effect() != EffectKind::Pure {
                    live.insert(inst.id);
                }
            }
        }
        // Fixed-point backward liveness over pure operands.
        let mut changed = true;
        while changed {
            changed = false;
            for blk in &self.blocks {
                for inst in blk.insts.iter().rev() {
                    if live.contains(&inst.id) {
                        inst.op.for_each_operand(|op_v| {
                            if live.insert(op_v) {
                                changed = true;
                            }
                        });
                    }
                }
            }
        }
        for blk in &mut self.blocks {
            blk.insts.retain(|inst| inst.op.effect() != EffectKind::Pure || live.contains(&inst.id));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum GuardKey {
    Base(Sexp),
    Type(ValueId, OptType),
}

fn slot_value_eq(a: OptSlotValue, b: OptSlotValue) -> bool {
    match (a, b) {
        (OptSlotValue::Val(x), OptSlotValue::Val(y)) => x == y,
        (OptSlotValue::ConstReal(x), OptSlotValue::ConstReal(y)) => x.to_bits() == y.to_bits(),
        (OptSlotValue::ConstInt(x), OptSlotValue::ConstInt(y)) => x == y,
        (OptSlotValue::ConstLgl(x), OptSlotValue::ConstLgl(y)) => x == y,
        (OptSlotValue::ConstLglFresh(x), OptSlotValue::ConstLglFresh(y)) => x == y,
        (OptSlotValue::ConstNil, OptSlotValue::ConstNil) => true,
        (OptSlotValue::ConstStr(x), OptSlotValue::ConstStr(y)) => x == y,
        (OptSlotValue::DelayedArg(x), OptSlotValue::DelayedArg(y)) => x == y,
        (OptSlotValue::Missing, OptSlotValue::Missing) => true,
        (OptSlotValue::Unbound, OptSlotValue::Unbound) => true,
        (OptSlotValue::FunLookup(x), OptSlotValue::FunLookup(y)) => x == y,
        _ => false,
    }
}

fn frame_snapshot_eq(a: &FrameSnapshot, b: &FrameSnapshot) -> bool {
    a.code_stamp == b.code_stamp
        && a.depth == b.depth
        && a.vm_pc == b.vm_pc
        && a.dst_reg == b.dst_reg
        && a.nargs == b.nargs
        && a.nslots == b.nslots
        && a.slots.len() == b.slots.len()
        && a.regs.len() == b.regs.len()
        && a.slots.iter().zip(&b.slots).all(|((s1, v1), (s2, v2))| s1 == s2 && slot_value_eq(*v1, *v2))
        && a.regs.iter().zip(&b.regs).all(|((r1, v1), (r2, v2))| r1 == r2 && slot_value_eq(*v1, *v2))
}

fn deopt_state_eq(a: &DeoptState, b: &DeoptState) -> bool {
    a.visible == b.visible
        && a.frames.len() == b.frames.len()
        && a.frames.iter().zip(&b.frames).all(|(f1, f2)| frame_snapshot_eq(f1, f2))
}

fn inlined_callee_eq(a: &InlinedCalleeMeta, b: &InlinedCalleeMeta) -> bool {
    a.frame_depth == b.frame_depth
        && a.parent_depth == b.parent_depth
        && a.code_stamp == b.code_stamp
        && a.call_vm_pc == b.call_vm_pc
        && a.call_const_idx == b.call_const_idx
        && a.callee_sym == b.callee_sym
        && a.nargs == b.nargs
        && a.nslots == b.nslots
}

fn op_eq(a: &OptOp, b: &OptOp) -> bool {
    match (a, b) {
        (OptOp::ConstReal(x), OptOp::ConstReal(y)) => x.to_bits() == y.to_bits(),
        (OptOp::ConstInt(x), OptOp::ConstInt(y)) => x == y,
        (OptOp::ConstLgl(x), OptOp::ConstLgl(y)) => x == y,
        (OptOp::ConstNil, OptOp::ConstNil) => true,
        (OptOp::ConstStr(x), OptOp::ConstStr(y)) => x == y,
        (OptOp::Param(x), OptOp::Param(y)) => x == y,
        (OptOp::ReadSlot(x), OptOp::ReadSlot(y)) => x == y,
        (
            OptOp::Arith { op: o1, lhs: l1, rhs: r1, deopt: d1 },
            OptOp::Arith { op: o2, lhs: l2, rhs: r2, deopt: d2 },
        ) => o1 == o2 && l1 == l2 && r1 == r2 && d1 == d2,
        (OptOp::Arith1 { op: o1, val: v1 }, OptOp::Arith1 { op: o2, val: v2 }) => o1 == o2 && v1 == v2,
        (OptOp::Relop { op: o1, lhs: l1, rhs: r1 }, OptOp::Relop { op: o2, lhs: l2, rhs: r2 }) => {
            o1 == o2 && l1 == l2 && r1 == r2
        }
        (OptOp::Not(v1), OptOp::Not(v2)) => v1 == v2,
        (OptOp::Logic { op: o1, lhs: l1, rhs: r1 }, OptOp::Logic { op: o2, lhs: l2, rhs: r2 }) => {
            o1 == o2 && l1 == l2 && r1 == r2
        }
        (OptOp::GuardBase { sym: s1, deopt: d1 }, OptOp::GuardBase { sym: s2, deopt: d2 }) => s1 == s2 && d1 == d2,
        (
            OptOp::GuardType { val: v1, expected: e1, deopt: d1 },
            OptOp::GuardType { val: v2, expected: e2, deopt: d2 },
        ) => v1 == v2 && e1 == e2 && d1 == d2,
        (
            OptOp::ReadFreeScalar { sym: s1, expected: e1, deopt: d1 },
            OptOp::ReadFreeScalar { sym: s2, expected: e2, deopt: d2 },
        ) => s1 == s2 && e1 == e2 && d1 == d2,
        (OptOp::ForceDeopt(d1), OptOp::ForceDeopt(d2)) => d1 == d2,
        (
            OptOp::WriteSlot { slot: s1, val: v1, post_deopt: d1 },
            OptOp::WriteSlot { slot: s2, val: v2, post_deopt: d2 },
        ) => s1 == s2 && v1 == v2 && d1 == d2,
        (
            OptOp::WriteSuperVar { sym: s1, val: v1, pre_deopt: p1, post_deopt: q1 },
            OptOp::WriteSuperVar { sym: s2, val: v2, pre_deopt: p2, post_deopt: q2 },
        ) => s1 == s2 && v1 == v2 && p1 == p2 && q1 == q2,
        (OptOp::SetVis(v1), OptOp::SetVis(v2)) => v1 == v2,
        _ => false,
    }
}

fn inst_eq(a: &OptInst, b: &OptInst) -> bool {
    a.id == b.id && a.ty == b.ty && a.vm_pc == b.vm_pc && a.frame_depth == b.frame_depth && op_eq(&a.op, &b.op)
}

fn term_eq(a: &OptTerm, b: &OptTerm) -> bool {
    match (a, b) {
        (OptTerm::Jump(t1), OptTerm::Jump(t2)) => t1 == t2,
        (
            OptTerm::Branch { cond: c1, then_blk: t1, else_blk: e1, deopt_na: d1 },
            OptTerm::Branch { cond: c2, then_blk: t2, else_blk: e2, deopt_na: d2 },
        ) => c1 == c2 && t1 == t2 && e1 == e2 && d1 == d2,
        (OptTerm::Return { val: v1, visible: vis1 }, OptTerm::Return { val: v2, visible: vis2 }) => {
            v1 == v2 && vis1 == vis2
        }
        (OptTerm::Deopt(d1), OptTerm::Deopt(d2)) => d1 == d2,
        _ => false,
    }
}

/// Deterministic refinement verifier asserting that `after` is a sound
/// optimization of `before`:
/// 1. Both `before` and `after` pass [`OptFunction::verify`].
/// 2. Function signature, block structure, deoptimization states, and
///    terminators are preserved.
/// 3. Every `Effectful` and non-guard `MayDeopt` instruction is preserved
///    unchanged and in exact relative order.
/// 4. Every removed guard (`GuardBase` or `GuardType`) is dominated along all
///    CFG paths in `after` by an identical surviving guard with no intervening
///    invalidating effect (such as `WriteSuperVar`).
/// 5. Every surviving instruction in `after` matches its definition in `before`.
pub fn check_refinement(before: &OptFunction, after: &OptFunction) -> Result<(), RefinementError> {
    before.verify().map_err(RefinementError::InvalidBefore)?;
    after.verify().map_err(RefinementError::InvalidAfter)?;

    if before.code_stamp != after.code_stamp {
        return Err(RefinementError::SignatureMismatch("code_stamp"));
    }
    if before.nargs != after.nargs {
        return Err(RefinementError::SignatureMismatch("nargs"));
    }
    if before.nslots != after.nslots {
        return Err(RefinementError::SignatureMismatch("nslots"));
    }
    if before.arg_types != after.arg_types {
        return Err(RefinementError::SignatureMismatch("arg_types"));
    }
    if before.ret_ty != after.ret_ty {
        return Err(RefinementError::SignatureMismatch("ret_ty"));
    }
    if before.const_strings != after.const_strings {
        return Err(RefinementError::SignatureMismatch("const_strings"));
    }
    if before.inlined_callees.len() != after.inlined_callees.len()
        || !before.inlined_callees.iter().zip(&after.inlined_callees).all(|(a, b)| inlined_callee_eq(a, b))
    {
        return Err(RefinementError::SignatureMismatch("inlined_callees"));
    }
    if after.next_val < before.next_val {
        return Err(RefinementError::SignatureMismatch("next_val"));
    }

    let n = before.blocks.len();
    if n != after.blocks.len() {
        return Err(RefinementError::BlockCountMismatch { before: n, after: after.blocks.len() });
    }

    if before.deopts.len() != after.deopts.len() {
        return Err(RefinementError::DeoptCountMismatch { before: before.deopts.len(), after: after.deopts.len() });
    }
    for (di, (bd, ad)) in before.deopts.iter().zip(&after.deopts).enumerate() {
        if !deopt_state_eq(bd, ad) {
            return Err(RefinementError::DeoptStateMismatch { deopt: DeoptId(di as u32) });
        }
    }

    for (b, a) in before.blocks.iter().zip(&after.blocks) {
        if !term_eq(&b.term, &a.term) {
            return Err(RefinementError::TerminatorMismatch { blk: b.id });
        }
    }

    // Forward must-dataflow analysis over `after` computing the set of guards
    // guaranteed to hold at entry to every reachable basic block with no
    // intervening invalidating effect.
    let mut reachable = vec![false; n];
    let mut stack = vec![0usize];
    reachable[0] = true;
    while let Some(bi) = stack.pop() {
        match after.blocks[bi].term {
            OptTerm::Jump(t) => {
                let ti = t.0 as usize;
                if !reachable[ti] {
                    reachable[ti] = true;
                    stack.push(ti);
                }
            }
            OptTerm::Branch { then_blk, else_blk, .. } => {
                for tgt in [then_blk.0 as usize, else_blk.0 as usize] {
                    if !reachable[tgt] {
                        reachable[tgt] = true;
                        stack.push(tgt);
                    }
                }
            }
            OptTerm::Return { .. } | OptTerm::Deopt(_) => {}
        }
    }

    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (bi, blk) in after.blocks.iter().enumerate() {
        if !reachable[bi] {
            continue;
        }
        match blk.term {
            OptTerm::Jump(t) => preds[t.0 as usize].push(bi),
            OptTerm::Branch { then_blk, else_blk, .. } => {
                preds[then_blk.0 as usize].push(bi);
                if else_blk != then_blk {
                    preds[else_blk.0 as usize].push(bi);
                }
            }
            OptTerm::Return { .. } | OptTerm::Deopt(_) => {}
        }
    }

    let apply_guard_transfer = |start: &HashSet<GuardKey>, insts: &[OptInst]| -> HashSet<GuardKey> {
        // address-key: GuardKey::Base holds immortal SYMSXP symbols (never moved by GC)
        let mut cur = start.clone();
        for inst in insts {
            match inst.op {
                OptOp::GuardBase { sym, .. } => {
                    cur.insert(GuardKey::Base(sym));
                }
                OptOp::GuardType { val, expected, .. } => {
                    cur.insert(GuardKey::Type(val, expected));
                }
                ref op if op.invalidates_base_guard() => {
                    cur.retain(|k| !matches!(k, GuardKey::Base(_)));
                }
                _ => {}
            }
        }
        cur
    };

    // address-key: GuardKey::Base holds immortal SYMSXP symbols (never moved by GC)
    let mut avail_in: Vec<Option<HashSet<GuardKey>>> = vec![None; n];
    // address-key: GuardKey::Base holds immortal SYMSXP symbols (never moved by GC)
    let mut avail_out: Vec<Option<HashSet<GuardKey>>> = vec![None; n];
    avail_in[0] = Some(HashSet::new());

    let mut changed = true;
    while changed {
        changed = false;
        for bi in 0..n {
            if !reachable[bi] {
                continue;
            }
            if bi != 0 {
                let mut iter = preds[bi].iter().filter_map(|&p| avail_out[p].as_ref());
                if let Some(first) = iter.next() {
                    // address-key: GuardKey::Base holds immortal SYMSXP symbols (never moved by GC)
                    let mut next = first.clone();
                    for other in iter {
                        next.retain(|k| other.contains(k));
                    }
                    if avail_in[bi].as_ref() != Some(&next) {
                        avail_in[bi] = Some(next);
                        changed = true;
                    }
                }
            }
            if let Some(ref in_set) = avail_in[bi] {
                let out_set = apply_guard_transfer(in_set, &after.blocks[bi].insts);
                if avail_out[bi].as_ref() != Some(&out_set) {
                    avail_out[bi] = Some(out_set);
                    changed = true;
                }
            }
        }
    }

    // Per-block check: non-pure order + guard dominance, and surviving instruction identity.
    for (bi, (b_blk, a_blk)) in before.blocks.iter().zip(&after.blocks).enumerate() {
        // address-key: GuardKey::Base holds immortal SYMSXP symbols (never moved by GC)
        let Some(mut cur_guards) = avail_in[bi].clone() else {
            // Unreachable block: never executed at runtime, so dead-block guard
            // or instruction cleanup cannot change observable behavior.
            continue;
        };
        let before_np: Vec<&OptInst> = b_blk.insts.iter().filter(|i| i.op.effect() != EffectKind::Pure).collect();
        let after_np: Vec<&OptInst> = a_blk.insts.iter().filter(|i| i.op.effect() != EffectKind::Pure).collect();

        let mut ai = 0usize;
        for &b_inst in &before_np {
            if let Some(&a_inst) = after_np.get(ai)
                && inst_eq(b_inst, a_inst)
            {
                match a_inst.op {
                    OptOp::GuardBase { sym, .. } => {
                        cur_guards.insert(GuardKey::Base(sym));
                    }
                    OptOp::GuardType { val, expected, .. } => {
                        cur_guards.insert(GuardKey::Type(val, expected));
                    }
                    ref op if op.invalidates_base_guard() => {
                        cur_guards.retain(|k| !matches!(k, GuardKey::Base(_)));
                    }
                    _ => {}
                }
                ai += 1;
                continue;
            }
            match b_inst.op {
                OptOp::GuardBase { sym, .. } => {
                    if !cur_guards.contains(&GuardKey::Base(sym)) {
                        return Err(RefinementError::RemovedRequiredGuard { blk: b_blk.id, inst: b_inst.id });
                    }
                }
                OptOp::GuardType { val, expected, .. } => {
                    if !cur_guards.contains(&GuardKey::Type(val, expected)) {
                        return Err(RefinementError::RemovedRequiredGuard { blk: b_blk.id, inst: b_inst.id });
                    }
                }
                _ => {
                    return Err(RefinementError::EffectOrderMismatch {
                        blk: b_blk.id,
                        before_inst: Some(b_inst.id),
                        after_inst: after_np.get(ai).map(|i| i.id),
                    });
                }
            }
        }
        if ai < after_np.len() {
            return Err(RefinementError::EffectOrderMismatch {
                blk: b_blk.id,
                before_inst: None,
                after_inst: Some(after_np[ai].id),
            });
        }

        let before_by_id: HashMap<ValueId, &OptInst> = b_blk.insts.iter().map(|i| (i.id, i)).collect();
        for a_inst in &a_blk.insts {
            let Some(&b_inst) = before_by_id.get(&a_inst.id) else {
                return Err(RefinementError::InstructionMismatch { blk: b_blk.id, inst: a_inst.id });
            };
            if !inst_eq(b_inst, a_inst) {
                return Err(RefinementError::InstructionMismatch { blk: b_blk.id, inst: a_inst.id });
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtbuiltins::kernel::arith::POWOP;
    use robigo_rtcore::OwnedIsolate;

    fn mk_syms(iso: &mut OwnedIsolate) -> (Sexp, Sexp, Sexp) {
        iso.cx().scope(|cx, sc| {
            let x = cx.install_rooted(sc, b"x").unwrap().bind(cx).sexp();
            let y = cx.install_rooted(sc, b"y").unwrap().bind(cx).sexp();
            let plus = cx.install_rooted(sc, b"+").unwrap().bind(cx).sexp();
            (x, y, plus)
        })
    }

    fn frame(vm_pc: u32, slots: Vec<(u16, OptSlotValue)>, regs: Vec<(u16, OptSlotValue)>) -> FrameSnapshot {
        FrameSnapshot { code_stamp: 1, depth: 0, vm_pc, dst_reg: None, nargs: 1, nslots: 2, slots, regs }
    }

    fn deopt(vm_pc: u32, slots: Vec<(u16, OptSlotValue)>) -> DeoptState {
        DeoptState { frames: vec![frame(vm_pc, slots, vec![])], visible: 1 }
    }

    fn base_effectful_fn(sym_x: Sexp, sym_y: Sexp, sym_plus: Sexp) -> OptFunction {
        let mut f = OptFunction::new(1, 1, 2, vec![OptType::Int], OptType::Int);
        let b0 = f.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p0 = f.push_inst(b0, OptType::Int, 0, 0, OptOp::Param(0));
        let c1 = f.push_inst(b0, OptType::Int, 1, 0, OptOp::ConstInt(1));
        let d_pre_g1 = f.add_deopt(deopt(2, vec![(0, OptSlotValue::Val(p0))]));
        f.push_inst(b0, OptType::Void, 2, 0, OptOp::GuardBase { sym: sym_plus, deopt: d_pre_g1 });
        let d_pre_g2 = f.add_deopt(deopt(3, vec![(0, OptSlotValue::Val(p0))]));
        f.push_inst(b0, OptType::Void, 3, 0, OptOp::GuardBase { sym: sym_plus, deopt: d_pre_g2 });
        let d_arith = f.add_deopt(deopt(4, vec![(0, OptSlotValue::Val(p0))]));
        let sum = f.push_inst(b0, OptType::Int, 4, 0, OptOp::Arith { op: PLUSOP, lhs: p0, rhs: c1, deopt: d_arith });
        let _dead = f.push_inst(b0, OptType::Int, 5, 0, OptOp::ConstInt(99));
        let d_pre_w1 = f.add_deopt(deopt(6, vec![(0, OptSlotValue::Val(p0))]));
        let d_post_w1 = f.add_deopt(deopt(7, vec![(0, OptSlotValue::Val(sum))]));
        f.push_inst(
            b0,
            OptType::Void,
            6,
            0,
            OptOp::WriteSuperVar { sym: sym_x, val: sum, pre_deopt: d_pre_w1, post_deopt: d_post_w1 },
        );
        let d_pre_g3 = f.add_deopt(deopt(8, vec![(0, OptSlotValue::Val(sum))]));
        f.push_inst(b0, OptType::Void, 8, 0, OptOp::GuardBase { sym: sym_plus, deopt: d_pre_g3 });
        let d_pre_w2 = f.add_deopt(deopt(9, vec![(0, OptSlotValue::Val(sum))]));
        let d_post_w2 = f.add_deopt(deopt(10, vec![(0, OptSlotValue::Val(sum))]));
        f.push_inst(
            b0,
            OptType::Void,
            9,
            0,
            OptOp::WriteSuperVar { sym: sym_y, val: sum, pre_deopt: d_pre_w2, post_deopt: d_post_w2 },
        );
        f.blocks[b0.0 as usize].term = OptTerm::Return { val: sum, visible: 1 };
        f
    }

    #[test]
    fn verify_mutation_covers_all_structural_and_ssa_errors() {
        let mut iso = OwnedIsolate::new();
        let (sym_x, sym_y, sym_plus) = mk_syms(&mut iso);
        let base = base_effectful_fn(sym_x, sym_y, sym_plus);
        assert_eq!(base.verify(), Ok(()));

        // 1. EmptyFunction
        let empty = OptFunction::new(1, 0, 0, vec![], OptType::Int);
        assert_eq!(empty.verify(), Err(VerifyError::EmptyFunction));

        // 2. BlockIdMismatch
        let mut m = base.clone();
        m.blocks[0].id = BlockId(7);
        assert_eq!(m.verify(), Err(VerifyError::BlockIdMismatch { index: 0, found: BlockId(7) }));

        // 3. DuplicateValueId
        let mut m = base.clone();
        m.blocks[0].insts[1].id = m.blocks[0].insts[0].id;
        assert_eq!(m.verify(), Err(VerifyError::DuplicateValueId(ValueId(0))));

        // 4. UndefinedValue (operand, terminator, deopt)
        let mut m = base.clone();
        m.blocks[0].term = OptTerm::Return { val: ValueId(999), visible: 1 };
        assert_eq!(m.verify(), Err(VerifyError::UndefinedValue { blk: BlockId(0), val: ValueId(999) }));
        let mut m = base.clone();
        m.deopts[0].frames[0].slots.push((1, OptSlotValue::Val(ValueId(888))));
        assert_eq!(m.verify(), Err(VerifyError::UndefinedValue { blk: BlockId(0), val: ValueId(888) }));

        // 5. NonDominatingUse (same block use-before-def & cross-block sibling branch)
        let mut m = base.clone();
        // Move `Arith` (uses p0, c1) before `c1`
        let arith_idx = m.blocks[0].insts.iter().position(|i| matches!(i.op, OptOp::Arith { .. })).unwrap();
        let arith_inst = m.blocks[0].insts.remove(arith_idx);
        m.blocks[0].insts.insert(1, arith_inst);
        assert!(matches!(m.verify(), Err(VerifyError::NonDominatingUse { blk: BlockId(0), def_blk: BlockId(0), .. })));

        // Cross-block non-dominating use: value defined in `then_blk` used in `else_blk`
        let mut cf = OptFunction::new(1, 1, 1, vec![OptType::Lgl], OptType::Int);
        let b0 = cf.add_block(OptTerm::Jump(BlockId(0)));
        let b1 = cf.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let b2 = cf.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let cond = cf.push_inst(b0, OptType::Lgl, 0, 0, OptOp::Param(0));
        let d_na = cf.add_deopt(deopt(1, vec![(0, OptSlotValue::Val(cond))]));
        cf.blocks[b0.0 as usize].term = OptTerm::Branch { cond, then_blk: b1, else_blk: b2, deopt_na: d_na };
        let v_then = cf.push_inst(b1, OptType::Int, 2, 0, OptOp::ConstInt(10));
        cf.blocks[b1.0 as usize].term = OptTerm::Return { val: v_then, visible: 1 };
        cf.blocks[b2.0 as usize].term = OptTerm::Return { val: v_then, visible: 1 };
        assert_eq!(cf.verify(), Err(VerifyError::NonDominatingUse { blk: b2, val: v_then, def_blk: b1 }));

        // 6. InvalidBlockTarget (Jump, Branch then/else)
        let mut m = base.clone();
        m.blocks[0].term = OptTerm::Jump(BlockId(5));
        assert_eq!(m.verify(), Err(VerifyError::InvalidBlockTarget { blk: BlockId(0), target: BlockId(5) }));

        let mut m = cf.clone();
        let v_else = m.push_inst(b2, OptType::Int, 3, 0, OptOp::ConstInt(20));
        m.blocks[b2.0 as usize].term = OptTerm::Return { val: v_else, visible: 1 };
        assert_eq!(m.verify(), Ok(()));
        let mut bad_then = m.clone();
        bad_then.blocks[0].term = OptTerm::Branch { cond, then_blk: BlockId(9), else_blk: b2, deopt_na: d_na };
        assert_eq!(bad_then.verify(), Err(VerifyError::InvalidBlockTarget { blk: BlockId(0), target: BlockId(9) }));
        let mut bad_else = m.clone();
        bad_else.blocks[0].term = OptTerm::Branch { cond, then_blk: b1, else_blk: BlockId(9), deopt_na: d_na };
        assert_eq!(bad_else.verify(), Err(VerifyError::InvalidBlockTarget { blk: BlockId(0), target: BlockId(9) }));

        // 7. InvalidDeoptId (instruction & terminator)
        let mut m = base.clone();
        m.blocks[0].term = OptTerm::Deopt(DeoptId(99));
        assert_eq!(m.verify(), Err(VerifyError::InvalidDeoptId { blk: BlockId(0), deopt: DeoptId(99) }));
        let mut m = base.clone();
        let g_idx = m.blocks[0].insts.iter().position(|i| matches!(i.op, OptOp::GuardBase { .. })).unwrap();
        m.blocks[0].insts[g_idx].op = OptOp::GuardBase { sym: sym_plus, deopt: DeoptId(77) };
        assert_eq!(m.verify(), Err(VerifyError::InvalidDeoptId { blk: BlockId(0), deopt: DeoptId(77) }));

        // 8. EmptyDeoptFrames
        let mut m = base.clone();
        m.deopts[0].frames.clear();
        assert_eq!(m.verify(), Err(VerifyError::EmptyDeoptFrames(DeoptId(0))));

        // 9. MissingOuterDstReg
        let mut m = base.clone();
        m.deopts[0].frames.push(FrameSnapshot {
            code_stamp: 2,
            depth: 1,
            vm_pc: 0,
            dst_reg: None,
            nargs: 0,
            nslots: 0,
            slots: vec![],
            regs: vec![],
        });
        assert_eq!(m.verify(), Err(VerifyError::MissingOuterDstReg { deopt: DeoptId(0), frame_idx: 0 }));

        // 9b. InvalidFrameMeta (root frame stamp mismatch, missing inlined callee, and stamp mismatch)
        let mut m = base.clone();
        m.deopts[0].frames[0].code_stamp = 99;
        assert_eq!(m.verify(), Err(VerifyError::InvalidFrameMeta { deopt: DeoptId(0), frame_idx: 0 }));

        let mut m = base.clone();
        m.deopts[0].frames[0].dst_reg = Some(0);
        m.deopts[0].frames.push(FrameSnapshot {
            code_stamp: 200,
            depth: 1,
            vm_pc: 0,
            dst_reg: None,
            nargs: 0,
            nslots: 2,
            slots: vec![],
            regs: vec![],
        });
        assert_eq!(m.verify(), Err(VerifyError::InvalidFrameMeta { deopt: DeoptId(0), frame_idx: 1 }));

        m.inlined_callees.push(InlinedCalleeMeta {
            frame_depth: 1,
            parent_depth: 0,
            code_stamp: 201,
            call_vm_pc: 1,
            call_const_idx: 0,
            callee_sym: sym_x,
            nargs: 0,
            nslots: 2,
        });
        assert_eq!(m.verify(), Err(VerifyError::InvalidFrameMeta { deopt: DeoptId(0), frame_idx: 1 }));

        m.inlined_callees[0].code_stamp = 200;
        assert_eq!(m.verify(), Ok(()));

        // 9c. UnknownFrameDepth & multi-callee slot bounds
        let mut m = OptFunction::new(1, 1, 2, vec![OptType::Int], OptType::Int);
        let b = m.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let r = m.push_inst(b, OptType::Int, 0, 1, OptOp::ReadSlot(0));
        m.blocks[0].term = OptTerm::Return { val: r, visible: 1 };
        assert_eq!(m.verify(), Err(VerifyError::UnknownFrameDepth { blk: b, inst: r, frame_depth: 1 }));

        let mut m = OptFunction::new(1, 1, 2, vec![OptType::Int], OptType::Int);
        let b = m.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p = m.push_inst(b, OptType::Int, 0, 0, OptOp::Param(0));
        let d_post = m.add_deopt(deopt(2, vec![(0, OptSlotValue::Val(p))]));
        let w = m.push_inst(b, OptType::Void, 1, 1, OptOp::WriteSlot { slot: 0, val: p, post_deopt: d_post });
        m.blocks[0].term = OptTerm::Return { val: p, visible: 1 };
        assert_eq!(m.verify(), Err(VerifyError::UnknownFrameDepth { blk: b, inst: w, frame_depth: 1 }));

        // Multi-callee slot bounds: two distinct callees at depth 1 (nslots 2 vs 4).
        let mut mc = OptFunction::new(1, 1, 2, vec![OptType::Int], OptType::Int);
        mc.inlined_callees.push(InlinedCalleeMeta {
            frame_depth: 1,
            parent_depth: 0,
            code_stamp: 10,
            call_vm_pc: 1,
            call_const_idx: 0,
            callee_sym: sym_x,
            nargs: 0,
            nslots: 2,
        });
        mc.inlined_callees.push(InlinedCalleeMeta {
            frame_depth: 1,
            parent_depth: 0,
            code_stamp: 20,
            call_vm_pc: 2,
            call_const_idx: 1,
            callee_sym: sym_y,
            nargs: 0,
            nslots: 4,
        });
        let b = mc.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let r_ok = mc.push_inst(b, OptType::Int, 0, 1, OptOp::ReadSlot(3));
        mc.blocks[0].term = OptTerm::Return { val: r_ok, visible: 1 };
        assert_eq!(mc.verify(), Ok(()));

        let mut mc_oob = mc.clone();
        mc_oob.blocks[0].insts[0].op = OptOp::ReadSlot(4);
        assert_eq!(mc_oob.verify(), Err(VerifyError::InvalidSlotIndex { blk: b, inst: r_ok, slot: 4, nslots: 4 }));

        // WriteSlot uses exact callee's nslots when post_deopt identifies the depth-1 callee.
        let mut mc_w = mc.clone();
        let d_small = mc_w.add_deopt(DeoptState {
            frames: vec![
                FrameSnapshot {
                    code_stamp: 1,
                    depth: 0,
                    vm_pc: 2,
                    dst_reg: Some(0),
                    nargs: 1,
                    nslots: 2,
                    slots: vec![],
                    regs: vec![],
                },
                FrameSnapshot {
                    code_stamp: 10,
                    depth: 1,
                    vm_pc: 2,
                    dst_reg: None,
                    nargs: 0,
                    nslots: 2,
                    slots: vec![],
                    regs: vec![],
                },
            ],
            visible: 1,
        });
        let w_oob =
            mc_w.push_inst(b, OptType::Void, 1, 1, OptOp::WriteSlot { slot: 2, val: r_ok, post_deopt: d_small });
        assert_eq!(mc_w.verify(), Err(VerifyError::InvalidSlotIndex { blk: b, inst: w_oob, slot: 2, nslots: 2 }));

        // 10. InvalidParamIndex
        let mut m = base.clone();
        m.blocks[0].insts[0].op = OptOp::Param(3);
        assert_eq!(
            m.verify(),
            Err(VerifyError::InvalidParamIndex { blk: BlockId(0), inst: ValueId(0), index: 3, nargs: 1 })
        );

        // 11. InvalidSlotIndex (ReadSlot & WriteSlot)
        let mut m = OptFunction::new(1, 1, 2, vec![OptType::Int], OptType::Int);
        let b = m.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let r = m.push_inst(b, OptType::Int, 0, 0, OptOp::ReadSlot(2));
        m.blocks[0].term = OptTerm::Return { val: r, visible: 1 };
        assert_eq!(m.verify(), Err(VerifyError::InvalidSlotIndex { blk: b, inst: r, slot: 2, nslots: 2 }));

        let mut m = OptFunction::new(1, 1, 2, vec![OptType::Int], OptType::Int);
        let b = m.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p = m.push_inst(b, OptType::Int, 0, 0, OptOp::Param(0));
        let d_post = m.add_deopt(deopt(2, vec![(0, OptSlotValue::Val(p))]));
        let w = m.push_inst(b, OptType::Void, 1, 0, OptOp::WriteSlot { slot: 2, val: p, post_deopt: d_post });
        m.blocks[0].term = OptTerm::Return { val: p, visible: 1 };
        assert_eq!(m.verify(), Err(VerifyError::InvalidSlotIndex { blk: b, inst: w, slot: 2, nslots: 2 }));

        // 12. InvalidConstStrIndex (op & DeoptState)
        let mut m = OptFunction::new(1, 0, 0, vec![], OptType::Str);
        let b = m.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let s = m.push_inst(b, OptType::Str, 0, 0, OptOp::ConstStr(0));
        m.blocks[0].term = OptTerm::Return { val: s, visible: 1 };
        assert_eq!(m.verify(), Err(VerifyError::InvalidConstStrIndex { idx: 0, len: 0 }));

        let mut m = base.clone();
        m.deopts[0].frames[0].regs.push((0, OptSlotValue::ConstStr(5)));
        assert_eq!(m.verify(), Err(VerifyError::InvalidConstStrIndex { idx: 5, len: 0 }));

        // 13. EffectReplayViolation
        let mut m = base.clone();
        // `d_post_w1` is index 4 (after `WriteSuperVar` at vm_pc = 6)
        let post_idx = m.deopts.iter().position(|d| d.frames[0].vm_pc == 7).unwrap();
        m.deopts[post_idx].frames[0].vm_pc = 6;
        assert_eq!(
            m.verify(),
            Err(VerifyError::EffectReplayViolation {
                deopt: DeoptId(post_idx as u32),
                frame_depth: 0,
                effect_pc: 6,
                resume_pc: 6,
            })
        );
    }

    #[test]
    fn verify_mutation_covers_all_op_and_term_type_contracts() {
        let mut iso = OwnedIsolate::new();
        let (sym_x, _, sym_plus) = mk_syms(&mut iso);

        // Build a rich well-typed function exercising every OptOp and OptTerm variant.
        let mut f = OptFunction::new(1, 3, 4, vec![OptType::Int, OptType::Real, OptType::Lgl], OptType::Int);
        let s_idx = f.intern_const_str("hello");
        let b0 = f.add_block(OptTerm::Jump(BlockId(0)));
        let b1 = f.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let b2 = f.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });

        let p_int = f.push_inst(b0, OptType::Int, 0, 0, OptOp::Param(0));
        let p_real = f.push_inst(b0, OptType::Real, 0, 0, OptOp::Param(1));
        let p_lgl = f.push_inst(b0, OptType::Lgl, 0, 0, OptOp::Param(2));
        let c_real = f.push_inst(b0, OptType::Real, 1, 0, OptOp::ConstReal(2.5));
        let c_int = f.push_inst(b0, OptType::Int, 1, 0, OptOp::ConstInt(3));
        let c_lgl = f.push_inst(b0, OptType::Lgl, 1, 0, OptOp::ConstLgl(1));
        let c_nil = f.push_inst(b0, OptType::Nil, 1, 0, OptOp::ConstNil);
        let c_str = f.push_inst(b0, OptType::Str, 1, 0, OptOp::ConstStr(s_idx));
        let r_slot = f.push_inst(b0, OptType::Int, 1, 0, OptOp::ReadSlot(0));
        let d0 = f.add_deopt(deopt(2, vec![(0, OptSlotValue::Val(p_int))]));
        let a_int = f.push_inst(b0, OptType::Int, 2, 0, OptOp::Arith { op: PLUSOP, lhs: p_int, rhs: c_int, deopt: d0 });
        let a_div = f.push_inst(b0, OptType::Real, 3, 0, OptOp::Arith { op: DIVOP, lhs: p_int, rhs: c_int, deopt: d0 });
        let a_mix =
            f.push_inst(b0, OptType::Real, 4, 0, OptOp::Arith { op: PLUSOP, lhs: p_int, rhs: p_real, deopt: d0 });
        let u_int = f.push_inst(b0, OptType::Int, 5, 0, OptOp::Arith1 { op: MINUSOP, val: p_lgl });
        let u_real = f.push_inst(b0, OptType::Real, 6, 0, OptOp::Arith1 { op: MINUSOP, val: c_real });
        let cmp = f.push_inst(b0, OptType::Lgl, 7, 0, OptOp::Relop { op: GTOP, lhs: a_mix, rhs: a_div });
        let not_v = f.push_inst(b0, OptType::Lgl, 8, 0, OptOp::Not(u_real));
        let log_v = f.push_inst(b0, OptType::Lgl, 9, 0, OptOp::Logic { op: LOGIC_AND, lhs: p_lgl, rhs: c_lgl });
        let g_base = f.push_inst(b0, OptType::Void, 10, 0, OptOp::GuardBase { sym: sym_plus, deopt: d0 });
        let g_ty =
            f.push_inst(b0, OptType::Void, 11, 0, OptOp::GuardType { val: r_slot, expected: OptType::Int, deopt: d0 });
        let free_v = f.push_inst(
            b0,
            OptType::Real,
            12,
            0,
            OptOp::ReadFreeScalar { sym: sym_x, expected: OptType::Real, deopt: d0 },
        );
        let d_post_slot = f.add_deopt(deopt(14, vec![(0, OptSlotValue::Val(a_int))]));
        let w_slot =
            f.push_inst(b0, OptType::Void, 13, 0, OptOp::WriteSlot { slot: 3, val: u_int, post_deopt: d_post_slot });
        let d_pre_sup = f.add_deopt(deopt(15, vec![(0, OptSlotValue::Val(a_int))]));
        let d_post_sup = f.add_deopt(deopt(16, vec![(0, OptSlotValue::Val(a_int))]));
        let w_sup = f.push_inst(
            b0,
            OptType::Void,
            15,
            0,
            OptOp::WriteSuperVar { sym: sym_x, val: free_v, pre_deopt: d_pre_sup, post_deopt: d_post_sup },
        );
        let set_vis = f.push_inst(b0, OptType::Void, 17, 0, OptOp::SetVis(true));
        let d_br = f.add_deopt(deopt(18, vec![(0, OptSlotValue::Val(a_int))]));
        f.blocks[b0.0 as usize].term = OptTerm::Branch { cond: log_v, then_blk: b1, else_blk: b2, deopt_na: d_br };
        let d_force = f.add_deopt(deopt(19, vec![(0, OptSlotValue::Val(a_int))]));
        let f_deopt = f.push_inst(b1, OptType::Void, 19, 0, OptOp::ForceDeopt(d_force));
        f.blocks[b1.0 as usize].term = OptTerm::Return { val: a_int, visible: 1 };
        f.blocks[b2.0 as usize].term = OptTerm::Return { val: u_int, visible: 1 };

        // Silence unused locals while confirming they are valid in `f`.
        let _ = (c_nil, c_str, cmp, not_v, g_base, g_ty, w_slot, w_sup, set_vis, f_deopt);
        assert_eq!(f.verify(), Ok(()));

        // Helper to locate instruction by ValueId and mutate it.
        let mutate_inst = |id: ValueId, mutate: &dyn Fn(&mut OptInst)| -> Result<(), VerifyError> {
            let mut m = f.clone();
            for blk in &mut m.blocks {
                if let Some(inst) = blk.insts.iter_mut().find(|i| i.id == id) {
                    mutate(inst);
                    return m.verify();
                }
            }
            panic!("missing {id:?}");
        };

        // Result type corruptions on EVERY op class:
        for (id, bad_ty) in [
            (p_int, OptType::Real),
            (c_real, OptType::Int),
            (c_int, OptType::Real),
            (c_lgl, OptType::Int),
            (c_nil, OptType::Boxed),
            (c_str, OptType::Boxed),
            (r_slot, OptType::Void),
            (a_int, OptType::Real),
            (a_div, OptType::Int),
            (a_mix, OptType::Int),
            (u_int, OptType::Real),
            (u_real, OptType::Int),
            (cmp, OptType::Int),
            (not_v, OptType::Int),
            (log_v, OptType::Int),
            (g_base, OptType::Int),
            (g_ty, OptType::Int),
            (free_v, OptType::Int),
            (w_slot, OptType::Int),
            (w_sup, OptType::Int),
            (set_vis, OptType::Lgl),
            (f_deopt, OptType::Int),
        ] {
            let res = mutate_inst(id, &|inst| inst.ty = bad_ty);
            assert!(
                matches!(res, Err(VerifyError::TypeMismatch { inst: Some(got), role: "result", .. }) if got == id),
                "expected result TypeMismatch for {id:?}, got {res:?}"
            );
        }

        // Operand type corruptions:
        assert!(matches!(
            mutate_inst(a_int, &|i| i.op = OptOp::Arith { op: PLUSOP, lhs: c_str, rhs: c_int, deopt: d0 }),
            Err(VerifyError::TypeMismatch {
                role: "lhs",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Str,
                ..
            })
        ));
        assert!(matches!(
            mutate_inst(a_int, &|i| i.op = OptOp::Arith { op: PLUSOP, lhs: p_int, rhs: c_nil, deopt: d0 }),
            Err(VerifyError::TypeMismatch {
                role: "rhs",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Nil,
                ..
            })
        ));
        assert!(matches!(
            mutate_inst(u_int, &|i| i.op = OptOp::Arith1 { op: MINUSOP, val: c_str }),
            Err(VerifyError::TypeMismatch {
                role: "val",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Str,
                ..
            })
        ));
        assert!(matches!(
            mutate_inst(cmp, &|i| i.op = OptOp::Relop { op: GTOP, lhs: c_str, rhs: a_div }),
            Err(VerifyError::TypeMismatch {
                role: "lhs",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Str,
                ..
            })
        ));
        assert!(matches!(
            mutate_inst(not_v, &|i| i.op = OptOp::Not(c_nil)),
            Err(VerifyError::TypeMismatch {
                role: "val",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Nil,
                ..
            })
        ));
        // Logic rejects Real operands (codegen uses I32 icmp).
        assert!(matches!(
            mutate_inst(log_v, &|i| i.op = OptOp::Logic { op: LOGIC_AND, lhs: p_real, rhs: c_lgl }),
            Err(VerifyError::TypeMismatch {
                role: "lhs",
                expected: TypeExpectation::IntOrLgl,
                actual: OptType::Real,
                ..
            })
        ));
        assert!(matches!(
            mutate_inst(log_v, &|i| i.op = OptOp::Logic { op: LOGIC_OR, lhs: p_lgl, rhs: p_real }),
            Err(VerifyError::TypeMismatch {
                role: "rhs",
                expected: TypeExpectation::IntOrLgl,
                actual: OptType::Real,
                ..
            })
        ));
        // Logic accepts LOGIC_OR (2) as well as LOGIC_AND (1).
        assert_eq!(mutate_inst(log_v, &|i| i.op = OptOp::Logic { op: LOGIC_OR, lhs: p_lgl, rhs: c_lgl }), Ok(()));

        // Opcode discriminant corruptions:
        assert_eq!(
            mutate_inst(a_int, &|i| i.op = OptOp::Arith { op: POWOP, lhs: p_int, rhs: c_int, deopt: d0 }),
            Err(VerifyError::InvalidOpcode { blk: b0, inst: a_int, op_kind: "arith", op: POWOP })
        );
        assert_eq!(
            mutate_inst(u_int, &|i| i.op = OptOp::Arith1 { op: TIMESOP, val: p_lgl }),
            Err(VerifyError::InvalidOpcode { blk: b0, inst: u_int, op_kind: "arith1", op: TIMESOP })
        );
        assert_eq!(
            mutate_inst(cmp, &|i| i.op = OptOp::Relop { op: 0, lhs: a_mix, rhs: a_div }),
            Err(VerifyError::InvalidOpcode { blk: b0, inst: cmp, op_kind: "relop", op: 0 })
        );
        assert_eq!(
            mutate_inst(log_v, &|i| i.op = OptOp::Logic { op: 0, lhs: p_lgl, rhs: c_lgl }),
            Err(VerifyError::InvalidOpcode { blk: b0, inst: log_v, op_kind: "logic", op: 0 })
        );
        assert_eq!(
            mutate_inst(log_v, &|i| i.op = OptOp::Logic { op: 3, lhs: p_lgl, rhs: c_lgl }),
            Err(VerifyError::InvalidOpcode { blk: b0, inst: log_v, op_kind: "logic", op: 3 })
        );
        // GuardType rejects Void val or Void expected.
        assert!(matches!(
            mutate_inst(g_ty, &|i| i.op = OptOp::GuardType { val: g_base, expected: OptType::Int, deopt: d0 }),
            Err(VerifyError::TypeMismatch {
                role: "val",
                expected: TypeExpectation::NonVoid,
                actual: OptType::Void,
                ..
            })
        ));
        assert!(matches!(
            mutate_inst(g_ty, &|i| i.op = OptOp::GuardType { val: r_slot, expected: OptType::Void, deopt: d0 }),
            Err(VerifyError::TypeMismatch {
                role: "guard_expected",
                expected: TypeExpectation::NonVoid,
                actual: OptType::Void,
                ..
            })
        ));
        // ReadFreeScalar rejects non-scalar expected.
        assert!(matches!(
            mutate_inst(free_v, &|i| {
                i.ty = OptType::Str;
                i.op = OptOp::ReadFreeScalar { sym: sym_x, expected: OptType::Str, deopt: d0 };
            }),
            Err(VerifyError::TypeMismatch {
                role: "expected",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Str,
                ..
            })
        ));
        // WriteSlot & WriteSuperVar reject non-scalar val.
        assert!(matches!(
            mutate_inst(w_slot, &|i| i.op = OptOp::WriteSlot { slot: 3, val: c_str, post_deopt: d_post_slot }),
            Err(VerifyError::TypeMismatch {
                role: "val",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Str,
                ..
            })
        ));
        assert!(matches!(
            mutate_inst(w_sup, &|i| i.op =
                OptOp::WriteSuperVar { sym: sym_x, val: c_nil, pre_deopt: d_pre_sup, post_deopt: d_post_sup }),
            Err(VerifyError::TypeMismatch {
                role: "val",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Nil,
                ..
            })
        ));

        // Terminator type corruptions:
        let mut bad_br = f.clone();
        bad_br.blocks[0].term = OptTerm::Branch { cond: c_str, then_blk: b1, else_blk: b2, deopt_na: d_br };
        assert!(matches!(
            bad_br.verify(),
            Err(VerifyError::TypeMismatch {
                inst: None,
                role: "cond",
                expected: TypeExpectation::UnboxedScalar,
                actual: OptType::Str,
                ..
            })
        ));

        let mut bad_ret_val = f.clone();
        bad_ret_val.blocks[1].term = OptTerm::Return { val: p_real, visible: 1 };
        assert!(matches!(
            bad_ret_val.verify(),
            Err(VerifyError::TypeMismatch {
                inst: None,
                role: "return",
                expected: TypeExpectation::Exact(OptType::Int),
                actual: OptType::Real,
                ..
            })
        ));

        let mut bad_ret_sig = f.clone();
        bad_ret_sig.ret_ty = OptType::Void;
        assert!(matches!(
            bad_ret_sig.verify(),
            Err(VerifyError::TypeMismatch {
                inst: None,
                role: "return_signature",
                expected: TypeExpectation::Returnable,
                actual: OptType::Void,
                ..
            })
        ));

        // DeoptState capturing non-materializable values (Void, Nil, Boxed) is rejected,
        // while Str is accepted.
        let mut bad_deopt_void = f.clone();
        bad_deopt_void.deopts[d_br.0 as usize].frames[0].regs.push((0, OptSlotValue::Val(g_base)));
        let res = bad_deopt_void.verify();
        assert!(
            matches!(
                res,
                Err(VerifyError::TypeMismatch {
                    role: "deopt",
                    expected: TypeExpectation::DeoptMaterializable,
                    actual: OptType::Void,
                    ..
                })
            ),
            "expected DeoptMaterializable mismatch for Void, got {res:?}"
        );

        let mut bad_deopt_nil = f.clone();
        bad_deopt_nil.deopts[d_br.0 as usize].frames[0].regs.push((0, OptSlotValue::Val(c_nil)));
        let res = bad_deopt_nil.verify();
        assert!(
            matches!(
                res,
                Err(VerifyError::TypeMismatch {
                    role: "deopt",
                    expected: TypeExpectation::DeoptMaterializable,
                    actual: OptType::Nil,
                    ..
                })
            ),
            "expected DeoptMaterializable mismatch for Nil, got {res:?}"
        );

        let mut bad_deopt_boxed = f.clone();
        let boxed_v = bad_deopt_boxed.push_inst(b0, OptType::Boxed, 17, 0, OptOp::ReadSlot(0));
        bad_deopt_boxed.deopts[d_br.0 as usize].frames[0].regs.push((0, OptSlotValue::Val(boxed_v)));
        let res = bad_deopt_boxed.verify();
        assert!(
            matches!(
                res,
                Err(VerifyError::TypeMismatch {
                    role: "deopt",
                    expected: TypeExpectation::DeoptMaterializable,
                    actual: OptType::Boxed,
                    ..
                })
            ),
            "expected DeoptMaterializable mismatch for Boxed, got {res:?}"
        );

        let mut ok_deopt_str = f.clone();
        ok_deopt_str.deopts[d_br.0 as usize].frames[0].regs.push((0, OptSlotValue::Val(c_str)));
        assert_eq!(ok_deopt_str.verify(), Ok(()));
    }

    #[test]
    fn check_refinement_accepts_valid_optimizations_and_nan_bits() {
        let mut iso = OwnedIsolate::new();
        let (sym_x, sym_y, sym_plus) = mk_syms(&mut iso);
        let before = base_effectful_fn(sym_x, sym_y, sym_plus);
        let mut after = before.clone();
        after.optimize();
        assert_eq!(check_refinement(&before, &after), Ok(()));
        // Duplicate GuardBase before WriteSuperVar and dead ConstInt(99) were removed,
        // while the GuardBase AFTER WriteSuperVar was preserved.
        let g_before = before.blocks[0].insts.iter().filter(|i| matches!(i.op, OptOp::GuardBase { .. })).count();
        let g_after = after.blocks[0].insts.iter().filter(|i| matches!(i.op, OptOp::GuardBase { .. })).count();
        assert_eq!(g_before, 3);
        assert_eq!(g_after, 2);

        // NaN bit-equality in both `OptOp::ConstReal(f64::NAN)` and `OptSlotValue::ConstReal(f64::NAN)`.
        let mut nan_fn = OptFunction::new(1, 0, 1, vec![], OptType::Real);
        let b0 = nan_fn.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let d0 = nan_fn.add_deopt(deopt(0, vec![(0, OptSlotValue::ConstReal(f64::NAN))]));
        let v_nan = nan_fn.push_inst(b0, OptType::Real, 0, 0, OptOp::ConstReal(f64::NAN));
        nan_fn.push_inst(b0, OptType::Void, 1, 0, OptOp::GuardBase { sym: sym_plus, deopt: d0 });
        nan_fn.blocks[0].term = OptTerm::Return { val: v_nan, visible: 1 };
        assert_eq!(check_refinement(&nan_fn, &nan_fn), Ok(()));

        // Cross-block dominated duplicate GuardBase removal is accepted.
        let mut dom_before = OptFunction::new(1, 1, 1, vec![OptType::Int], OptType::Int);
        let b0 = dom_before.add_block(OptTerm::Jump(BlockId(1)));
        let b1 = dom_before.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p0 = dom_before.push_inst(b0, OptType::Int, 0, 0, OptOp::Param(0));
        let d0 = dom_before.add_deopt(deopt(1, vec![(0, OptSlotValue::Val(p0))]));
        dom_before.push_inst(b0, OptType::Void, 1, 0, OptOp::GuardBase { sym: sym_plus, deopt: d0 });
        let d1 = dom_before.add_deopt(deopt(2, vec![(0, OptSlotValue::Val(p0))]));
        let dup_g = dom_before.push_inst(b1, OptType::Void, 2, 0, OptOp::GuardBase { sym: sym_plus, deopt: d1 });
        dom_before.blocks[1].term = OptTerm::Return { val: p0, visible: 1 };
        let mut dom_after = dom_before.clone();
        dom_after.blocks[1].insts.retain(|i| i.id != dup_g);
        assert_eq!(check_refinement(&dom_before, &dom_after), Ok(()));

        // Dominated duplicate GuardType removal is accepted.
        let mut gt_before = OptFunction::new(1, 1, 1, vec![OptType::Int], OptType::Int);
        let b0 = gt_before.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p0 = gt_before.push_inst(b0, OptType::Int, 0, 0, OptOp::Param(0));
        let d0 = gt_before.add_deopt(deopt(1, vec![(0, OptSlotValue::Val(p0))]));
        gt_before.push_inst(b0, OptType::Void, 1, 0, OptOp::GuardType { val: p0, expected: OptType::Int, deopt: d0 });
        let gt2 = gt_before.push_inst(
            b0,
            OptType::Void,
            2,
            0,
            OptOp::GuardType { val: p0, expected: OptType::Int, deopt: d0 },
        );
        gt_before.blocks[0].term = OptTerm::Return { val: p0, visible: 1 };
        let mut gt_after = gt_before.clone();
        gt_after.blocks[0].insts.retain(|i| i.id != gt2);
        assert_eq!(check_refinement(&gt_before, &gt_after), Ok(()));

        // Guard removal in an unreachable (dead) block is accepted.
        let mut dead_before = OptFunction::new(1, 1, 1, vec![OptType::Int], OptType::Int);
        let b0 = dead_before.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let b1 = dead_before.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p0 = dead_before.push_inst(b0, OptType::Int, 0, 0, OptOp::Param(0));
        let d0 = dead_before.add_deopt(deopt(1, vec![(0, OptSlotValue::Val(p0))]));
        dead_before.blocks[0].term = OptTerm::Return { val: p0, visible: 1 };
        let dead_g = dead_before.push_inst(b1, OptType::Void, 1, 0, OptOp::GuardBase { sym: sym_plus, deopt: d0 });
        dead_before.blocks[1].term = OptTerm::Return { val: p0, visible: 1 };
        let mut dead_after = dead_before.clone();
        dead_after.blocks[1].insts.retain(|i| i.id != dead_g);
        assert_eq!(check_refinement(&dead_before, &dead_after), Ok(()));
    }

    #[test]
    fn check_refinement_rejects_all_unsound_mutants() {
        let mut iso = OwnedIsolate::new();
        let (sym_x, sym_y, sym_plus) = mk_syms(&mut iso);
        let before = base_effectful_fn(sym_x, sym_y, sym_plus);
        let mut opt = before.clone();
        opt.optimize();
        assert_eq!(check_refinement(&before, &opt), Ok(()));

        // 1. InvalidBefore / InvalidAfter
        let mut bad_before = before.clone();
        bad_before.blocks.clear();
        assert_eq!(
            check_refinement(&bad_before, &opt),
            Err(RefinementError::InvalidBefore(VerifyError::EmptyFunction))
        );
        let mut bad_after = opt.clone();
        bad_after.blocks.clear();
        assert_eq!(
            check_refinement(&before, &bad_after),
            Err(RefinementError::InvalidAfter(VerifyError::EmptyFunction))
        );

        // 2. SignatureMismatch (all signature & metadata fields)
        let mut m = opt.clone();
        m.code_stamp = 999;
        for ds in &mut m.deopts {
            for fr in &mut ds.frames {
                if fr.depth == 0 {
                    fr.code_stamp = 999;
                }
            }
        }
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::SignatureMismatch("code_stamp")));

        let mut m = opt.clone();
        m.nargs += 1;
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::SignatureMismatch("nargs")));

        let mut m = opt.clone();
        m.nslots += 1;
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::SignatureMismatch("nslots")));

        let mut m = opt.clone();
        m.arg_types.push(OptType::Real);
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::SignatureMismatch("arg_types")));

        let mut deopt_only = OptFunction::new(1, 1, 1, vec![OptType::Int], OptType::Int);
        let db0 = deopt_only.add_block(OptTerm::Deopt(DeoptId(0)));
        let dp0 = deopt_only.push_inst(db0, OptType::Int, 0, 0, OptOp::Param(0));
        let dd0 = deopt_only.add_deopt(deopt(0, vec![(0, OptSlotValue::Val(dp0))]));
        deopt_only.blocks[0].term = OptTerm::Deopt(dd0);
        let mut deopt_only_bad_ret = deopt_only.clone();
        deopt_only_bad_ret.ret_ty = OptType::Real;
        assert_eq!(
            check_refinement(&deopt_only, &deopt_only_bad_ret),
            Err(RefinementError::SignatureMismatch("ret_ty"))
        );

        let mut m = opt.clone();
        m.intern_const_str("extra");
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::SignatureMismatch("const_strings")));

        let mut m = opt.clone();
        m.inlined_callees.push(InlinedCalleeMeta {
            frame_depth: 1,
            parent_depth: 0,
            code_stamp: 77,
            call_vm_pc: 0,
            call_const_idx: 0,
            callee_sym: sym_x,
            nargs: 0,
            nslots: 1,
        });
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::SignatureMismatch("inlined_callees")));

        let mut m = opt.clone();
        m.next_val = before.next_val - 1;
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::SignatureMismatch("next_val")));

        // 3. BlockCountMismatch
        let mut m = opt.clone();
        m.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::BlockCountMismatch { before: 1, after: 2 }));

        // 4. DeoptCountMismatch & DeoptStateMismatch
        let mut m = opt.clone();
        m.add_deopt(deopt(99, vec![]));
        assert_eq!(
            check_refinement(&before, &m),
            Err(RefinementError::DeoptCountMismatch { before: before.deopts.len(), after: before.deopts.len() + 1 })
        );
        let mut m = opt.clone();
        m.deopts[0].visible = 2;
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::DeoptStateMismatch { deopt: DeoptId(0) }));

        // 5. TerminatorMismatch (wrong return value)
        let mut m = opt.clone();
        m.blocks[0].term = OptTerm::Return { val: ValueId(0), visible: 1 };
        assert_eq!(check_refinement(&before, &m), Err(RefinementError::TerminatorMismatch { blk: BlockId(0) }));

        // 6. RemovedRequiredGuard: drop the first GuardBase
        let mut m = opt.clone();
        let first_g = m.blocks[0].insts.iter().position(|i| matches!(i.op, OptOp::GuardBase { .. })).unwrap();
        let first_g_id = m.blocks[0].insts[first_g].id;
        m.blocks[0].insts.remove(first_g);
        assert_eq!(
            check_refinement(&before, &m),
            Err(RefinementError::RemovedRequiredGuard { blk: BlockId(0), inst: first_g_id })
        );

        // 7. RemovedRequiredGuard: drop the GuardBase AFTER WriteSuperVar (invalidated!)
        let mut m = opt.clone();
        let second_g = m.blocks[0].insts.iter().rposition(|i| matches!(i.op, OptOp::GuardBase { .. })).unwrap();
        let second_g_id = m.blocks[0].insts[second_g].id;
        m.blocks[0].insts.remove(second_g);
        assert_eq!(
            check_refinement(&before, &m),
            Err(RefinementError::RemovedRequiredGuard { blk: BlockId(0), inst: second_g_id })
        );

        // 8. RemovedRequiredGuard: diamond CFG where only one branch guards `sym_plus`
        let mut dia = OptFunction::new(1, 1, 1, vec![OptType::Lgl], OptType::Lgl);
        let b0 = dia.add_block(OptTerm::Jump(BlockId(0)));
        let b1 = dia.add_block(OptTerm::Jump(BlockId(3)));
        let b2 = dia.add_block(OptTerm::Jump(BlockId(3)));
        let b3 = dia.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p0 = dia.push_inst(b0, OptType::Lgl, 0, 0, OptOp::Param(0));
        let d0 = dia.add_deopt(deopt(1, vec![(0, OptSlotValue::Val(p0))]));
        dia.blocks[0].term = OptTerm::Branch { cond: p0, then_blk: b1, else_blk: b2, deopt_na: d0 };
        dia.push_inst(b1, OptType::Void, 2, 0, OptOp::GuardBase { sym: sym_plus, deopt: d0 });
        let join_g = dia.push_inst(b3, OptType::Void, 3, 0, OptOp::GuardBase { sym: sym_plus, deopt: d0 });
        dia.blocks[3].term = OptTerm::Return { val: p0, visible: 1 };
        let mut dia_bad = dia.clone();
        dia_bad.blocks[3].insts.retain(|i| i.id != join_g);
        assert_eq!(
            check_refinement(&dia, &dia_bad),
            Err(RefinementError::RemovedRequiredGuard { blk: b3, inst: join_g })
        );

        // 9. RemovedRequiredGuard: drop sole GuardType
        let mut gt = OptFunction::new(1, 1, 1, vec![OptType::Int], OptType::Int);
        let b0 = gt.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p0 = gt.push_inst(b0, OptType::Int, 0, 0, OptOp::Param(0));
        let d0 = gt.add_deopt(deopt(1, vec![(0, OptSlotValue::Val(p0))]));
        let g_id =
            gt.push_inst(b0, OptType::Void, 1, 0, OptOp::GuardType { val: p0, expected: OptType::Int, deopt: d0 });
        gt.blocks[0].term = OptTerm::Return { val: p0, visible: 1 };
        let mut gt_bad = gt.clone();
        gt_bad.blocks[0].insts.retain(|i| i.id != g_id);
        assert_eq!(check_refinement(&gt, &gt_bad), Err(RefinementError::RemovedRequiredGuard { blk: b0, inst: g_id }));

        // 10. EffectOrderMismatch: drop WriteSuperVar
        let mut m = opt.clone();
        let w2_idx = m.blocks[0].insts.iter().rposition(|i| matches!(i.op, OptOp::WriteSuperVar { .. })).unwrap();
        let w2_id = m.blocks[0].insts[w2_idx].id;
        m.blocks[0].insts.remove(w2_idx);
        assert_eq!(
            check_refinement(&before, &m),
            Err(RefinementError::EffectOrderMismatch { blk: BlockId(0), before_inst: Some(w2_id), after_inst: None })
        );

        // 11. EffectOrderMismatch: swap two WriteSuperVar effects (with valid deopt PCs)
        let mut swap_before = OptFunction::new(1, 1, 1, vec![OptType::Int], OptType::Int);
        let b0 = swap_before.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p0 = swap_before.push_inst(b0, OptType::Int, 0, 0, OptOp::Param(0));
        let d_hi = swap_before.add_deopt(deopt(10, vec![(0, OptSlotValue::Val(p0))]));
        let w1 = swap_before.push_inst(
            b0,
            OptType::Void,
            2,
            0,
            OptOp::WriteSuperVar { sym: sym_x, val: p0, pre_deopt: d_hi, post_deopt: d_hi },
        );
        let w2 = swap_before.push_inst(
            b0,
            OptType::Void,
            2,
            0,
            OptOp::WriteSuperVar { sym: sym_y, val: p0, pre_deopt: d_hi, post_deopt: d_hi },
        );
        swap_before.blocks[0].term = OptTerm::Return { val: p0, visible: 1 };
        let mut swap_after = swap_before.clone();
        swap_after.blocks[0].insts.swap(1, 2);
        assert_eq!(swap_after.verify(), Ok(()));
        assert_eq!(
            check_refinement(&swap_before, &swap_after),
            Err(RefinementError::EffectOrderMismatch { blk: b0, before_inst: Some(w1), after_inst: Some(w2) })
        );

        // 12. EffectOrderMismatch: hoist GuardBase across WriteSuperVar
        let mut hoist_before = OptFunction::new(1, 1, 1, vec![OptType::Int], OptType::Int);
        let b0 = hoist_before.add_block(OptTerm::Return { val: ValueId(0), visible: 1 });
        let p0 = hoist_before.push_inst(b0, OptType::Int, 0, 0, OptOp::Param(0));
        let d_hi = hoist_before.add_deopt(deopt(10, vec![(0, OptSlotValue::Val(p0))]));
        let w = hoist_before.push_inst(
            b0,
            OptType::Void,
            2,
            0,
            OptOp::WriteSuperVar { sym: sym_x, val: p0, pre_deopt: d_hi, post_deopt: d_hi },
        );
        let g = hoist_before.push_inst(b0, OptType::Void, 3, 0, OptOp::GuardBase { sym: sym_plus, deopt: d_hi });
        hoist_before.blocks[0].term = OptTerm::Return { val: p0, visible: 1 };
        let mut hoist_after = hoist_before.clone();
        hoist_after.blocks[0].insts.swap(1, 2);
        assert_eq!(hoist_after.verify(), Ok(()));
        assert_eq!(
            check_refinement(&hoist_before, &hoist_after),
            Err(RefinementError::EffectOrderMismatch { blk: b0, before_inst: Some(w), after_inst: Some(g) })
        );

        // 13. InstructionMismatch: mutate surviving pure ConstInt payload
        let mut m = opt.clone();
        let c_idx = m.blocks[0].insts.iter().position(|i| matches!(i.op, OptOp::ConstInt(1))).unwrap();
        let c_id = m.blocks[0].insts[c_idx].id;
        m.blocks[0].insts[c_idx].op = OptOp::ConstInt(2);
        assert_eq!(
            check_refinement(&before, &m),
            Err(RefinementError::InstructionMismatch { blk: BlockId(0), inst: c_id })
        );
    }
}
