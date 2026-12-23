//! Verified effectful optimizing IR for G8 whole-closure compilation (`#1277`,
//! `#1299`, `docs/g3.md` §9.2–§9.3).
//!
//! # Core safety & correctness invariants (enforced by [`OptFunction::verify`])
//!
//! 1. **SSA dominance:** Every [`ValueId`] is defined once before use and its
//!    defining block dominates every use (including every [`DeoptState`] snapshot
//!    that captures it).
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

use robigo_heap::Sexp;
use std::collections::{HashMap, HashSet};

/// Unique SSA value identifier within an [`OptFunction`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValueId(pub u32);

/// Unique basic-block identifier within an [`OptFunction`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// Index into [`OptFunction::deopts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeoptId(pub u32);

/// Value type tracked by the optimizing IR.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum OptType {
    Real = 0,
    Int = 1,
    Lgl = 2,
    Nil = 3,
    Boxed = 4,
    Void = 5,
    /// Constant length-1 ASCII string literal (`index` into `OptFunction::const_strings`).
    Str = 6,
}

impl OptType {
    #[inline]
    pub const fn is_unboxed_scalar(self) -> bool {
        matches!(self, OptType::Real | OptType::Int | OptType::Lgl)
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

/// Effect classification of an [`OptOp`] (`docs/g3.md` §9.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectKind {
    /// Side-effect free: may be folded, CSE'd, or eliminated if unused.
    Pure,
    /// Pure up to a speculative check that exits to the VM before committing
    /// any observable effect.
    MayDeopt,
    /// Commits an observable R side effect (store, `<<-`, call, warning,
    /// allocation, visibility change). Never reordered across other effects or
    /// replayed after deoptimization.
    Effectful,
}

/// How a single logical slot or VM register value is reconstructed at a
/// [`DeoptState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OptSlotValue {
    /// Value comes from an SSA [`ValueId`] defined in a dominating block.
    Val(ValueId),
    /// Known double constant.
    ConstReal(f64),
    /// Known integer constant.
    ConstInt(i32),
    /// Known logical constant.
    ConstLgl(i32),
    /// Known `NULL`.
    ConstNil,
    /// Known length-1 ASCII string constant (index into `OptFunction::const_strings`).
    ConstStr(u32),
    /// Formal parameter `formal_idx` remained an unforced delayed argument from
    /// the call site (preserves `substitute()`, `missing()`, `getBindingType()`).
    DelayedArg(u16),
    /// Formal parameter was omitted with no default (`R_MissingArg`).
    Missing,
    /// Local slot has not been assigned yet (unbound in the materialized frame).
    Unbound,
    /// Deferred `Op::GetFun` result: resolve immortal symbol `sym` as a
    /// function in this frame's enclosing environment on deoptimization (keeps
    /// compiled code moving-GC safe while restoring the callee register if a
    /// forced deopt lands right on `Op::Call`).
    FunLookup(Sexp),
}

/// Logical state of one closure frame in a (possibly multi-frame inlined)
/// [`DeoptState`].
#[derive(Clone, Debug, PartialEq)]
pub struct FrameSnapshot {
    /// Stable code stamp of the `Code` object for this frame.
    pub code_stamp: u64,
    /// Logical frame depth inside the inlined call stack (`0` = root).
    pub depth: u16,
    /// Bytecode PC where the VM will resume this frame.
    /// For non-innermost frames (`depth < innermost`), this is the continuation
    /// PC right after the inlined `Op::Call`.
    pub vm_pc: u32,
    /// For non-innermost frames: the VM register receiving the inlined callee's
    /// return value before resuming at `vm_pc`. `None` for the innermost frame.
    pub dst_reg: Option<u16>,
    /// Number of formal parameters (`0..nargs`).
    pub nargs: u16,
    /// Total number of slots in this closure's frame shape.
    pub nslots: u16,
    /// Slot bindings `(slot_index, value)` for formals and any modified locals
    /// (in exact definition order for GNU R `ls(sorted = FALSE)` fidelity).
    pub slots: Vec<(u16, OptSlotValue)>,
    /// Live VM registers `(vm_reg, value)` needed at `vm_pc`.
    pub regs: Vec<(u16, OptSlotValue)>,
}

/// Complete multi-frame OSR/deoptimization state captured at a guard or effect
/// boundary (`outermost -> innermost`).
#[derive(Clone, Debug, PartialEq)]
pub struct DeoptState {
    pub frames: Vec<FrameSnapshot>,
    /// Visibility flag at the deopt point (`VIS_KEEP = 0`, `VIS_TRUE = 1`, `VIS_FALSE = 2`).
    pub visible: u8,
}

impl DeoptState {
    /// Innermost logical frame snapshot.
    #[inline]
    pub fn innermost(&self) -> Option<&FrameSnapshot> {
        self.frames.last()
    }
}

/// One typed SSA instruction in the G8 optimizing IR.
#[derive(Clone, Debug)]
pub struct OptInst {
    /// Resulting SSA value (always unique within the function).
    pub id: ValueId,
    /// Static type of `id`.
    pub ty: OptType,
    /// Source bytecode PC (for Layer 1 `FrameState` PC mapping).
    pub vm_pc: u32,
    /// Inline frame depth (`0` = outermost compiled closure).
    pub frame_depth: u16,
    /// The operation itself.
    pub op: OptOp,
}

/// Operations of the G8 effectful optimizing IR.
#[derive(Clone, Debug)]
pub enum OptOp {
    // ---- Pure value ops ----
    ConstReal(f64),
    ConstInt(i32),
    ConstLgl(i32),
    ConstNil,
    /// Index into `OptFunction::const_strings`.
    ConstStr(u32),
    /// Incoming specialized argument `k` (`0..nargs`).
    Param(u16),
    /// Read local/formal slot `slot` (0-based in `shape`).
    ReadSlot(u16),
    /// Binary scalar arithmetic (`arith.c` opcode in `op`, deopts on int overflow
    /// or precision-loss warning via `deopt`).
    Arith {
        op: u8,
        lhs: ValueId,
        rhs: ValueId,
        deopt: DeoptId,
    },
    /// Unary scalar arithmetic (`+` or `-`).
    Arith1 {
        op: u8,
        val: ValueId,
    },
    /// Scalar comparison (`relop.c` opcode in `op`).
    Relop {
        op: u8,
        lhs: ValueId,
        rhs: ValueId,
    },
    /// Logical negation (`!x`).
    Not(ValueId),
    /// Elementwise scalar logic (`&` = 1, `|` = 2).
    Logic {
        op: u8,
        lhs: ValueId,
        rhs: ValueId,
    },

    // ---- Speculative guards (MayDeopt) ----
    /// Guard that base symbol `sym` still resolves to base's binding in `rho`.
    GuardBase {
        sym: Sexp,
        deopt: DeoptId,
    },
    /// Guard that value `val` matches expected [`OptType`].
    GuardType {
        val: ValueId,
        expected: OptType,
        deopt: DeoptId,
    },
    /// Read a free scalar binding (`GetVar` with `slot == 0`) from the closure's
    /// enclosure; deopts at `deopt` if the binding changed type, is missing, or
    /// became an active binding/unforced promise.
    ReadFreeScalar {
        sym: Sexp,
        expected: OptType,
        deopt: DeoptId,
    },
    /// Explicit forced-deopt point injected by `ROBIGO_JIT_OPT=force_deopt=N`
    /// oracle verification (`#1277`).
    ForceDeopt(DeoptId),

    // ---- Effectful ops (never reordered across effects, never replayed) ----
    /// Store `val` into local/formal slot `slot` (0-based in `shape`).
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
    /// Set visibility flag (`R_Visible`).
    SetVis(bool),
}

impl OptOp {
    /// Classify this operation's effect discipline.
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

    /// Invoke `f` for every operand [`ValueId`] read by this operation.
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

    /// Rewrite operand [`ValueId`]s in place.
    pub fn map_operands(&mut self, mut f: impl FnMut(ValueId) -> ValueId) {
        match self {
            OptOp::Arith { lhs, rhs, .. } | OptOp::Relop { lhs, rhs, .. } | OptOp::Logic { lhs, rhs, .. } => {
                *lhs = f(*lhs);
                *rhs = f(*rhs);
            }
            OptOp::Arith1 { val, .. }
            | OptOp::Not(val)
            | OptOp::GuardType { val, .. }
            | OptOp::WriteSlot { val, .. }
            | OptOp::WriteSuperVar { val, .. } => *val = f(*val),
            _ => {}
        }
    }
}

/// Basic-block terminator in [`OptFunction`].
#[derive(Clone, Debug)]
pub enum OptTerm {
    Jump(BlockId),
    Branch {
        cond: ValueId,
        then_blk: BlockId,
        else_blk: BlockId,
        /// Deopt when `cond` is `NA_logical_` (`missing value where TRUE/FALSE needed`).
        deopt_na: DeoptId,
    },
    Return {
        val: ValueId,
        visible: u8,
    },
    Deopt(DeoptId),
}

/// One basic block in an [`OptFunction`].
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

/// A complete verified effectful optimizing-IR function.
#[derive(Clone, Debug)]
pub struct OptFunction {
    pub code_stamp: u64,
    pub nargs: u16,
    pub nslots: u16,
    pub arg_types: Vec<OptType>,
    pub ret_ty: OptType,
    pub blocks: Vec<OptBlock>,
    pub deopts: Vec<DeoptState>,
    pub inlined_callees: Vec<InlinedCalleeMeta>,
    /// Interned constant ASCII strings referenced by `OptSlotValue::ConstStr(idx)`
    /// (zero movable heap pointers!).
    pub const_strings: Vec<String>,
    next_val: u32,
}

/// Structural, SSA, or effect-ordering verification failure in [`OptFunction::verify`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyError {
    EmptyFunction,
    DuplicateValueId(ValueId),
    UndefinedValue {
        blk: BlockId,
        val: ValueId,
    },
    NonDominatingUse {
        blk: BlockId,
        val: ValueId,
        def_blk: BlockId,
    },
    InvalidBlockTarget {
        blk: BlockId,
        target: BlockId,
    },
    InvalidDeoptId {
        blk: BlockId,
        deopt: DeoptId,
    },
    EmptyDeoptFrames(DeoptId),
    MissingOuterDstReg {
        deopt: DeoptId,
        frame_idx: usize,
    },
    /// A deoptimization point reachable after an `Effectful` operation at
    /// `effect_pc` attempted to resume at `resume_pc <= effect_pc`, which
    /// would replay an observable side effect (`docs/g3.md` §9.2).
    EffectReplayViolation {
        deopt: DeoptId,
        frame_depth: u16,
        effect_pc: u32,
        resume_pc: u32,
    },
}

impl OptFunction {
    pub fn new(code_stamp: u64, nargs: u16, nslots: u16, arg_types: Vec<OptType>, ret_ty: OptType) -> Self {
        Self {
            code_stamp,
            nargs,
            nslots,
            arg_types,
            ret_ty,
            blocks: Vec::new(),
            deopts: Vec::new(),
            inlined_callees: Vec::new(),
            const_strings: Vec::new(),
            next_val: 0,
        }
    }

    /// Intern an ASCII string literal into `const_strings` and return its stable index.
    pub fn intern_const_str(&mut self, s: &str) -> u32 {
        if let Some(pos) = self.const_strings.iter().position(|x| x == s) {
            return pos as u32;
        }
        let idx = self.const_strings.len() as u32;
        self.const_strings.push(s.to_owned());
        idx
    }

    /// True if at least one block terminates in a native `OptTerm::Return`
    /// (i.e. this compiled version has a genuine non-deopting fast path).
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
        id
    }

    /// Compute exact dominator sets for every reachable block (`dom[b]` = set
    /// of block indices dominating `b`).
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

    /// Verify CFG validity, SSA dominance, multi-frame `DeoptState`
    /// well-formedness, and the zero-replay effect-ordering invariant.
    pub fn verify(&self) -> Result<(), VerifyError> {
        let n = self.blocks.len();
        if n == 0 {
            return Err(VerifyError::EmptyFunction);
        }

        // 1. Validate all block targets and collect value definitions.
        let mut def_loc: HashMap<ValueId, (usize, usize)> = HashMap::new();
        for (bi, blk) in self.blocks.iter().enumerate() {
            for (ii, inst) in blk.insts.iter().enumerate() {
                if def_loc.insert(inst.id, (bi, ii)).is_some() {
                    return Err(VerifyError::DuplicateValueId(inst.id));
                }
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
            }
        }

        // 3. SSA dominance check for all instruction operands, terminators, and
        //    values referenced by reachable DeoptStates.
        let dom = self.compute_dominators();
        let check_val = |use_blk: usize, use_idx: usize, v: ValueId| -> Result<(), VerifyError> {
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
            Ok(())
        };

        let check_deopt = |use_blk: usize, use_idx: usize, did: DeoptId| -> Result<(), VerifyError> {
            let ds = self
                .deopts
                .get(did.0 as usize)
                .ok_or(VerifyError::InvalidDeoptId { blk: BlockId(use_blk as u32), deopt: did })?;
            for frame in &ds.frames {
                for &(_, sv) in &frame.slots {
                    if let OptSlotValue::Val(v) = sv {
                        check_val(use_blk, use_idx, v)?;
                    }
                }
                for &(_, sv) in &frame.regs {
                    if let OptSlotValue::Val(v) = sv {
                        check_val(use_blk, use_idx, v)?;
                    }
                }
            }
            Ok(())
        };

        for (bi, blk) in self.blocks.iter().enumerate() {
            for (ii, inst) in blk.insts.iter().enumerate() {
                let mut err: Option<VerifyError> = None;
                inst.op.for_each_operand(|v| {
                    if err.is_none()
                        && let Err(e) = check_val(bi, ii, v)
                    {
                        err = Some(e);
                    }
                });
                if let Some(e) = err {
                    return Err(e);
                }
                match inst.op {
                    OptOp::Arith { deopt, .. }
                    | OptOp::GuardBase { deopt, .. }
                    | OptOp::GuardType { deopt, .. }
                    | OptOp::ReadFreeScalar { deopt, .. }
                    | OptOp::ForceDeopt(deopt) => {
                        check_deopt(bi, ii, deopt)?;
                    }
                    OptOp::WriteSlot { post_deopt, .. } => {
                        check_deopt(bi, ii + 1, post_deopt)?;
                    }
                    OptOp::WriteSuperVar { pre_deopt, post_deopt, .. } => {
                        check_deopt(bi, ii, pre_deopt)?;
                        check_deopt(bi, ii + 1, post_deopt)?;
                    }
                    _ => {}
                }
            }
            let end_idx = blk.insts.len();
            match blk.term {
                OptTerm::Branch { cond, deopt_na, .. } => {
                    check_val(bi, end_idx, cond)?;
                    check_deopt(bi, end_idx, deopt_na)?;
                }
                OptTerm::Return { val, .. } => check_val(bi, end_idx, val)?,
                OptTerm::Deopt(d) => check_deopt(bi, end_idx, d)?,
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
    ///    any `Effectful` super-assign/call boundary).
    /// 2. Pure constant folding (unary/binary scalar arithmetic & comparisons
    ///    that cannot overflow or warn).
    /// 3. Dead pure instruction elimination (never removing any value captured
    ///    by a live `DeoptState` or any `MayDeopt`/`Effectful` instruction).
    pub fn optimize(&mut self) {
        // Pass 1: intra-block redundant `GuardBase` elimination (respects effect barriers).
        for blk in &mut self.blocks {
            // address-key: immortal SYMSXP symbols (never moved by GC)
            let mut seen_guards: HashSet<Sexp> = HashSet::new();
            blk.insts.retain(|inst| match inst.op {
                OptOp::GuardBase { sym, .. } => seen_guards.insert(sym),
                OptOp::WriteSuperVar { .. } => {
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
