//! Code objects: what the compiler makes and the VM runs (docs/g3.md §6.1,
//! §9.2), as ordinary heap objects, so a collection frees them with their
//! last user and moves them like any object.
//!
//! A code object is a VECSXP that counts no references (`NO_TRACKREFS`: the
//! constants it holds are the source's own objects, and GNU R's `REFCNT` of
//! them must not change because robigo compiled them, §4):
//!
//! | element | contents |
//! |---|---|
//! | 0 | a RAWSXP: the [`Header`], then the instructions at [`INS_OFFSET`] |
//! | 1 | the source: the expression compiled |
//! | 2 | a closure's formals (R_NilValue otherwise) |
//! | 3 | a closure's frame shape (R_NilValue otherwise) |
//! | 4 | the call sites' match plans: a RAWSXP of plain data (`args::Plan`), or R_NilValue |
//! | 5 | the same expression's code of the other profile, or R_NilValue ([`cached`]) |
//! | 6 | the shape the `GetVar`/`SetVar` slot indices are for: a closure's own; for other code, the shape of the frame it runs in, or R_NilValue ([`set_index_shape`]) |
//! | 7 | `Eval` code: a RAWSXP of one `i32` per instruction, its protect offset ([`View::ppk`]); R_NilValue for `Bc` code |
//! | 8.. | the constant pool, indexed by the instructions' `e`/`f` |
//!
//! A code object's header carries a stamp, a per-isolate counter that
//! never repeats: caches that depend on a code object (a call site's match
//! plan depends on the callee's formals, which its code was compiled for)
//! key on the stamp, never on an address (docs/g3.md §9.3).
//!
//! The stamp also dates the code against writes into what it was made
//! from (§9.3's tracked writes): [`build`] marks the cells of an
//! expression compiled for GNU R's AST, and of a closure's formals
//! (`Cx::mark_code_source`); a write into a marked cell through a setter
//! raises the isolate's floor for that kind of code, and [`is_code`] and
//! [`is_closure_code`] refuse code stamped below it, which is then compiled
//! again from the cells as they are. Byte code is never refused for a
//! write into its expression: GNU R's byte code is an object of its own,
//! which such a write does not change.
//!
//! Code objects are private: they hang off the 4th node word of the
//! expression they compile (a LANGSXP, as GNU R's byte code hangs off a
//! closure's body) or of a closure, which no R code and no C API reads, so
//! nothing but [`build`] ever writes an instruction blob ([`set_index_shape`]
//! writes the slot indices of one before it first runs). The VM derives
//! raw pointers into a code object only between safepoints and reloads them
//! from the rooted code register after each (docs/g3.md §3: no derived
//! pointer across a safepoint).

#![allow(unsafe_code)]

use crate::ir::{Header, INS_OFFSET, Ins, MAGIC, Profile};
use robigo_heap::types::*;
use robigo_heap::{NeedGc, Sexp, flags};
use robigo_rtcore::{CodeSource, Cx};

/// The pool index of the first constant.
pub const FIRST_CONST: usize = 8;
const FORMALS: usize = 2;
const SHAPE: usize = 3;
const PLANS: usize = 4;
const OTHER: usize = 5;
pub(crate) const IXSHAPE: usize = 6;
const PPK: usize = 7;

/// A compiled code object before it is allocated.
#[derive(Clone)]
pub struct Built {
    pub ins: Vec<Ins>,
    /// The pool from index [`FIRST_CONST`].
    pub consts: Vec<Sexp>,
    pub nregs: u16,
    pub max_depth: u16,
    pub profile: Profile,
    /// The symbols the code assigns with `<-`/`=` or binds by `for`, each
    /// once (a closure's locals).
    pub locals: Vec<Sexp>,
    /// Closure call sites ([`crate::ir::Op::Call`]'s `c`).
    pub nsites: u16,
    /// `Eval` code: each instruction's protect offset ([`View::ppk`]), one
    /// per instruction; empty for `Bc` code (byte code keeps the excess).
    pub ppk: Vec<i32>,
}

/// Code that passed [`Verified::new`]'s checks: the only input [`build`]
/// takes, so every code object the VM runs is well formed (#738).
///
/// Its invariant, which the VM's raw reads rely on: every register operand
/// (and every argument window) is in range and outside the fixed registers
/// `0..R_FIRST`, every constant index is in range and has the type and shape
/// the VM reads raw ([`typed_ok`]), every `LdScalar` constant is a plain
/// scalar, every jump target is an instruction, every call site is below
/// `nsites` (or `NO_SITE`), the last instruction is terminal, and every
/// stateful register invariant (`ForPrep`/`ForStep`/`ForDone`,
/// `PpSave`/`Guard`/`PpCheck`, `SetSrcref`, `Loop`/`LoopEnd`, `Switch`) holds
/// along all reachable CFG paths ([`check_cfg`]).
pub struct Verified(Built);

/// Why [`Verified::new`] refused code: the instruction and the check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Malformed {
    pub at: usize,
    pub why: &'static str,
}

impl std::fmt::Display for Malformed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "robigo: malformed code at instruction {}: {}", self.at, self.why)
    }
}

impl Verified {
    /// Check `b` in full (operand ranges, constant types, and CFG
    /// register-state invariants; #738, #976).
    ///
    /// # Safety
    /// Every `Sexp` in `b.consts` is live in the current isolate.
    pub unsafe fn new(b: Built) -> Result<Verified, Malformed> {
        // SAFETY: the caller's contract.
        unsafe { check::<false>(&b, None)? };
        Ok(Verified(b))
    }

    /// [`Verified::new`], giving `b` back on a refusal: a compile that
    /// refuses its own code returns the buffers to its scratch
    /// (`crate::compile`'s pool) as a built code does.
    ///
    /// # Safety
    /// Every `Sexp` in `b.consts` is live in the current isolate.
    pub unsafe fn try_new(b: Built) -> Result<Verified, (Malformed, Built)> {
        // SAFETY: the caller's contract.
        match unsafe { check::<false>(&b, None) } {
            Ok(()) => Ok(Verified(b)),
            Err(m) => Err((m, b)),
        }
    }

    /// [`Verified::try_new`], reusing the isolate's [`CfgScratch`] buffers.
    ///
    /// # Safety
    /// Every `Sexp` in `b.consts` is live in the current isolate.
    pub(crate) unsafe fn try_new_with(b: Built, scratch: &CfgScratch) -> Result<Verified, (Malformed, Built)> {
        // SAFETY: the caller's contract.
        match unsafe { check::<false>(&b, Some(scratch)) } {
            Ok(()) => Ok(Verified(b)),
            Err(m) => Err((m, b)),
        }
    }

    /// The code, its buffers back to the caller (a compile reuses them,
    /// [`crate::compile`]'s scratch).
    pub fn into_built(self) -> Built {
        self.0
    }

    /// Check `b`, code read back from the translation cache (`crate::tcache`),
    /// with the full [`Verified::new`] verifier plus the cache-only invariants
    /// (`MkClosure` `c == 0` and `BcAssign` without in-memory `S_PARTS` codes;
    /// #976), reusing `scratch`.
    ///
    /// # Safety
    /// Every `Sexp` in `b.consts` is live in the current isolate.
    pub(crate) unsafe fn from_cached_translation_with(b: Built, scratch: &CfgScratch) -> Result<Verified, Malformed> {
        // SAFETY: the caller's contract.
        unsafe { check::<true>(&b, Some(scratch))? };
        Ok(Verified(b))
    }

    /// The checked code.
    pub fn built(&self) -> &Built {
        &self.0
    }
}

/// [`Verified::new`]'s checks. When `FROM_CACHE` is `true`, also enforces the
/// translation-cache-only invariants (`MkClosure` `c == 0`, `BcAssign` without
/// in-memory `S_PARTS` codes) in the same pass.
///
/// # Safety
/// Every `Sexp` in `b.consts` is live in the current isolate.
unsafe fn check<const FROM_CACHE: bool>(b: &Built, scratch: Option<&CfgScratch>) -> Result<(), Malformed> {
    use crate::ir::{F_CLR_B, F_CLR_C, F_NAMES, NO_CONST, NO_REG, Op, R_FIRST, SPECIAL_INTERNAL};
    let n = b.ins.len();
    let nregs = b.nregs as usize;
    let nconsts = b.consts.len();
    let bad = |at: usize, why: &'static str| Err(Malformed { at, why });
    if nregs < R_FIRST as usize {
        return bad(0, "fewer registers than the fixed ones");
    }
    let nuser = nregs - R_FIRST as usize;
    if !b.ppk.is_empty() && b.ppk.len() != n {
        return bad(0, "protect offsets that do not match the instructions");
    }
    match b.ins.last().map(|i| i.op) {
        Some(Op::Ret | Op::Return | Op::LoopEnd | Op::Jmp | Op::BackJmp | Op::BreakJump | Op::ErrorCall) => {}
        _ => return bad(n.saturating_sub(1), "the code can run off its end"),
    }
    let mut has_for = false;
    let mut has_pp = false;
    let mut has_srcref = false;
    let mut has_loop_end = false;
    let mut has_moves = false;
    let mut has_jumps = false;
    let mut nloops = 0usize;
    for (at, i) in b.ins.iter().enumerate() {
        let reg = |r: u16| (r as usize).wrapping_sub(R_FIRST as usize) < nuser;
        let regs = |r: u16, k: usize| k == 0 || (r >= R_FIRST && r as usize + k <= nregs);
        let k = |x: u16| (x as usize).wrapping_sub(FIRST_CONST) < nconsts;
        let tgt = |t: usize| t < n;
        let window = |r: u16, c: u16| regs(r, c as usize * if i.fl & F_NAMES != 0 { 2 } else { 1 });
        let outside = |lo: u16, len: usize| !(lo as usize..lo as usize + len).contains(&(i.a as usize));
        // SAFETY: only called after `k(x)` succeeded.
        let ktyp = |x: u16| unsafe { b.consts.get_unchecked(x as usize - FIRST_CONST).typ() };
        // (F_CLR_B/F_CLR_C clear register b/c, wherever the op reads them)
        if i.fl & (F_CLR_B | F_CLR_C) != 0 && ((i.fl & F_CLR_B != 0 && !reg(i.b)) || (i.fl & F_CLR_C != 0 && !reg(i.c)))
        {
            return bad(at, "a cleared register out of range");
        }
        // Single `match i.op` checks operand ranges, value-outside-window,
        // constant types, and collects CFG pre-scan flags in one pass.
        match i.op {
            Op::Nop | Op::PpRestore | Op::SetVis | Op::BreakJump => {}
            Op::LoopEnd => has_loop_end = true,
            Op::LdConst | Op::Quote | Op::EvalConst => {
                if !(reg(i.a) && k(i.e)) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::GetVar | Op::GetDdVar | Op::GetVarMissOk | Op::SetVar | Op::SetVar2 => {
                if !(reg(i.a) && k(i.e)) {
                    return bad(at, "an operand out of range");
                }
                if ktyp(i.e) != SYMSXP {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::LdScalar => {
                // SAFETY: the pool's constants are live (the builder's contract).
                if !(reg(i.a) && k(i.e) && unsafe { plain_scalar(*b.consts.get_unchecked(i.e as usize - FIRST_CONST)) })
                {
                    return bad(at, "an operand out of range");
                }
            }
            Op::Jmp | Op::BackJmp => {
                has_jumps = true;
                if !tgt(i.target()) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::BrFalse => {
                has_jumps = true;
                if !(reg(i.b) && k(i.e) && tgt(i.target())) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::Guard => {
                has_jumps = true;
                if !((i.a == 0 || reg(i.a)) && k(i.e) && k(i.c) && tgt(i.target())) {
                    return bad(at, "an operand out of range");
                }
                if ktyp(i.e) != SYMSXP {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::GetFun => {
                if !(reg(i.a) && k(i.e) && k(i.c)) {
                    return bad(at, "an operand out of range");
                }
                if ktyp(i.e) != SYMSXP {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::Call => {
                if !(reg(i.a) && reg(i.b) && k(i.e) && (i.c < b.nsites || i.c == crate::ir::NO_SITE)) {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::CallCodes => {
                if !(reg(i.a) && reg(i.b) && k(i.e) && k(i.f) && (i.c < b.nsites || i.c == crate::ir::NO_SITE)) {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::CallBuiltin | Op::Internal => {
                if !(reg(i.a)
                    && k(i.e)
                    && k(i.f)
                    && (i.g == 0 || k(i.g))
                    && (i.c == SPECIAL_INTERNAL || i.c == u16::MAX || window(i.b, i.c)))
                {
                    return bad(at, "an operand out of range");
                }
                if i.c != SPECIAL_INTERNAL
                    && i.c != u16::MAX
                    && !outside(i.b, i.c as usize * if i.fl & F_NAMES != 0 { 2 } else { 1 })
                {
                    return bad(at, "a value register inside its operands' window");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::Arith | Op::Relop | Op::Logic => {
                if !(reg(i.a) && reg(i.b) && reg(i.c) && regs(i.b, 2) && k(i.e) && k(i.f)) {
                    return bad(at, "an operand out of range");
                }
                if !(i.c as usize == i.b as usize + 1 && outside(i.b, 2)) {
                    return bad(at, "a value register inside its operands' window");
                }
                if ktyp(i.f) != BUILTINSXP {
                    return bad(at, "a constant of the wrong type");
                }
                if !op_code_ok(i) {
                    return bad(at, "an operator code out of range");
                }
            }
            Op::Arith1 | Op::Not => {
                if !(reg(i.a) && reg(i.b) && k(i.e) && k(i.f)) {
                    return bad(at, "an operand out of range");
                }
                if !outside(i.b, 1) {
                    return bad(at, "a value register inside its operands' window");
                }
                if ktyp(i.f) != BUILTINSXP {
                    return bad(at, "a constant of the wrong type");
                }
                if !op_code_ok(i) {
                    return bad(at, "an operator code out of range");
                }
            }
            Op::AndOr1 => {
                has_jumps = true;
                if !(reg(i.a) && reg(i.b) && k(i.e) && tgt(i.target())) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::AndOr2 => {
                if !(reg(i.a) && reg(i.b) && k(i.e)) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::MkClosure => {
                if !(reg(i.a) && k(i.e) && k(i.f) && (i.c == 0 || k(i.c)) && (i.b == 0 || k(i.b))) {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::Missing => {
                if !(reg(i.a) && k(i.e) && k(i.f)) {
                    return bad(at, "an operand out of range");
                }
                if ktyp(i.e) != SYMSXP {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::Return => {
                if !(reg(i.b) && (i.e == 0 || k(i.e))) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::Ret => {
                if !reg(i.b) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::PpCheck => {
                has_pp = true;
                if !(reg(i.b) && k(i.e)) {
                    return bad(at, "an operand out of range");
                }
                if !matches!(ktyp(i.e), BUILTINSXP | SPECIALSXP) {
                    return bad(at, "a constant of the wrong type");
                }
            }
            // (the VM runs `at + 1 ..= end` and resumes at `end + 1`; `end`
            // must be a forward `LoopEnd` and `i.a` outside fixed registers)
            Op::Loop => {
                nloops += 1;
                let end = i.target();
                if !(i.a >= R_FIRST
                    && i.a as usize <= nregs
                    && end > at
                    && tgt(end + 1)
                    // SAFETY: `tgt(end + 1)` verified `end + 1 < n`.
                    && unsafe { b.ins.get_unchecked(end) }.op == Op::LoopEnd)
                {
                    return bad(at, "an operand out of range");
                }
            }
            Op::ForPrep => {
                if !(regs(i.a, crate::compile::FOR_STATE) && k(i.e) && k(i.c)) {
                    return bad(at, "an operand out of range");
                }
                if ktyp(i.e) != SYMSXP {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::ForStep => {
                has_for = true;
                if !(regs(i.a, crate::compile::FOR_STATE) && k(i.e) && k(i.c) && tgt(i.target())) {
                    return bad(at, "an operand out of range");
                }
                if ktyp(i.e) != SYMSXP {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::ForDone => {
                has_for = true;
                if !regs(i.a, crate::compile::FOR_STATE) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::Clear | Op::PpSave => {
                if !reg(i.a) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::ClearRange => {
                if !(i.a == i.b || (i.a >= R_FIRST && i.a < i.b && i.b as usize <= nregs)) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::Move => {
                has_moves = true;
                if !(reg(i.a) && reg(i.b)) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::SetSrcref => {
                let ok = match i.g {
                    0 => reg(i.a),
                    1 => i.e == 0 || k(i.e - 1),
                    2 => {
                        has_srcref = true;
                        reg(i.b)
                    }
                    _ => false,
                };
                if !ok {
                    return bad(at, "an operand out of range");
                }
            }
            Op::ErrorCall => {
                if !(k(i.e) && k(i.f) && (i.c == 0 || k(i.c))) {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::SpecialFn => {
                if !((i.a == NO_REG || reg(i.a)) && k(i.e) && k(i.c)) {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::ComplexAssign | Op::BcAssign | Op::BcAssignTop => {
                if !(reg(i.a) && reg(i.b) && k(i.e)) {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::BaseGuard => {
                has_jumps = true;
                if !(reg(i.a) && k(i.e) && tgt(i.target())) {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::TopLoop => {
                has_jumps = true;
                if !(reg(i.a) && k(i.e) && tgt(i.target())) {
                    return bad(at, "an operand out of range");
                }
            }
            Op::StartSubset => {
                has_jumps = true;
                if !(reg(i.a) && reg(i.b) && k(i.e) && tgt(i.target())) {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::DfltSubset => {
                if !(reg(i.a) && k(i.e) && window(i.b, i.c)) {
                    return bad(at, "an operand out of range");
                }
                if !outside(i.b, i.c as usize * if i.fl & F_NAMES != 0 { 2 } else { 1 }) {
                    return bad(at, "a value register inside its operands' window");
                }
            }
            Op::Dollar => {
                if !(reg(i.a) && reg(i.b) && k(i.e) && k(i.c)) {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::Math1 => {
                let kinds =
                    i.g < crate::ir::MATH_SQRT || (crate::ir::MATH_SQRT..=crate::ir::MATH_LOGBASE).contains(&i.g);
                let n = if i.g == crate::ir::MATH_LOGBASE { 2 } else { 1 };
                if !(reg(i.a)
                    && k(i.e)
                    && (i.f == 0 || k(i.f))
                    && (i.f != 0 || i.g >= crate::ir::MATH_LOG)
                    && i.c == n
                    && regs(i.b, n as usize)
                    && kinds
                    && (i.g >= crate::ir::MATH_SQRT || (i.g as usize) < robigo_rtbuiltins::math::BC_MATH1.len()))
                {
                    return bad(at, "an operand out of range");
                }
                if !outside(i.b, i.c as usize) {
                    return bad(at, "a value register inside its operands' window");
                }
                if i.f != 0 && ktyp(i.f) != BUILTINSXP {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::Resume => {
                has_jumps = true;
                let ok = if i.e == NO_CONST {
                    reg(i.a) && i.b == 0 && (i.c == 0 || i.c == 1) && tgt(i.target())
                } else if i.c == 2 || i.c == 3 {
                    i.a == 0 && (i.b == 0 || i.b == 1) && k(i.e) && tgt(i.target())
                } else {
                    reg(i.a)
                        && (i.b == NO_REG || reg(i.b))
                        && k(i.e)
                        && (i.c < 6 || i.c & 2 == 0 || k(i.c >> 2))
                        && tgt(i.target())
                };
                if !ok {
                    return bad(at, "an operand out of range");
                }
                // SAFETY: constants are live and `k(...)` verified in-bounds above.
                if !unsafe { ins_typed_ok::<true, FROM_CACHE>(b, i) } {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::LoopResume => {
                has_jumps = true;
                if !(reg(i.a) && k(i.e) && (i.c == NO_CONST || (k(i.c) && k(i.b))) && tgt(i.target() + 1)) {
                    return bad(at, "an operand out of range");
                }
                if i.c != NO_CONST && !matches!(ktyp(i.b), LISTSXP | LANGSXP) {
                    return bad(at, "a constant of the wrong type");
                }
            }
            Op::Switch => {
                has_jumps = true;
                if !(reg(i.b) && k(i.e) && k(i.c) && i.f >= 1) {
                    return bad(at, "an operand out of range");
                }
                // the jump tables that follow: one per name, then `f`
                // numeric entries, each a Jmp
                // SAFETY: `k(i.c)` verified `i.c` is in bounds above.
                let names = unsafe { *b.consts.get_unchecked(i.c as usize - FIRST_CONST) };
                // SAFETY: a live constant of the pool (as above).
                let nc = match unsafe { names.typ() } {
                    NILSXP => 0,
                    // SAFETY: checked `STRSXP` and `!is_altrep()` before `std_len()`.
                    STRSXP if !unsafe { names.is_altrep() } => unsafe { names.std_len() as usize },
                    _ => return bad(at, "a switch names constant of the wrong type"),
                };
                let end = at + 1 + nc + i.f as usize;
                if end > n || !b.ins[at + 1..end].iter().all(|j| j.op == Op::Jmp) {
                    return bad(at, "a switch without its jump tables");
                }
            }
        }
    }
    if has_for | has_pp | has_srcref | has_loop_end {
        check_cfg(b, scratch, has_for, has_pp, has_srcref, has_loop_end, has_moves, has_jumps, nloops)?;
    }
    Ok(())
}

/// Check that every constant pool entry read raw by `vm.rs` has the SEXP type
/// and shape the VM assumes (#976). Returns `None` if all instructions pass, or
/// `Some(at)` for the first instruction whose constant operand has the wrong
/// type.
///
/// # Safety
/// `b`'s constants are live.
pub(crate) unsafe fn typed_ok(b: &Built) -> Option<usize> {
    // SAFETY: the caller's contract.
    b.ins.iter().position(|i| !unsafe { ins_typed_ok::<false, false>(b, i) })
}

/// Whether an `Arith`, `Arith1` or `Relop`'s operator code (`g`) is one the
/// VM's scalar paths decode (`ArithOp::from_code`, `RelOp::from_code`, which
/// panic on any other). The translator writes only these; a forged
/// translation cache entry is refused (scripts/rt-tcache-mutate.py --rehash
/// on an installed package's cache, whose every entry a start runs, found
/// one). Any other operation: true.
fn op_code_ok(i: &Ins) -> bool {
    use crate::ir::Op;
    use robigo_rtbuiltins::kernel::{arith, relop};
    match i.op {
        Op::Arith | Op::Arith1 => (arith::PLUSOP as u16..=arith::IDIVOP as u16).contains(&i.g),
        Op::Relop => (relop::EQOP as u16..=relop::GTOP as u16).contains(&i.g),
        _ => true,
    }
}

/// Check `BcAssign`/`BcAssignTop`'s plan constant (outlined from `ins_typed_ok`).
///
/// # Safety
/// `p` is live in the current isolate.
#[inline(never)]
unsafe fn plan_ok<const FROM_CACHE: bool>(p: Sexp) -> bool {
    let call_sexp = |c: Sexp, n: usize| -> bool {
        // SAFETY: caller's contract (`c` is live); each cell tested before reading.
        unsafe {
            if c.typ() != LANGSXP {
                return false;
            }
            let mut a = c.cdr();
            let mut m = 0usize;
            while a.typ() == LISTSXP || a.typ() == LANGSXP {
                m += 1;
                if m > 1 << 20 {
                    return false;
                }
                a = a.cdr();
            }
            a.typ() == NILSXP && m >= n
        }
    };
    let is_code_any = |x: Sexp| -> bool {
        // SAFETY: caller's contract (`x` is live).
        unsafe { is_code_object(x, Profile::Bc) || is_code_object(x, Profile::Eval) }
    };
    // SAFETY: caller's contract (`p` is live).
    unsafe {
        let vlen = |v: Sexp| if v.typ() == VECSXP && !v.is_altrep() { v.std_len() } else { -1 };
        let el = |v: Sexp, i: usize| *(v.std_data() as *const Sexp).add(i);
        if vlen(p) != 3 || el(p, 0).typ() != SYMSXP {
            return false;
        }
        for j in [1, 2] {
            let steps = el(p, j);
            let n = vlen(steps);
            if n < 0 {
                return false;
            }
            for i in 0..n as usize {
                let s = el(steps, i);
                if vlen(s) != 8 {
                    return false;
                }
                let (kind, sc, what, fin, codes, parts) = (el(s, 0), el(s, 1), el(s, 2), el(s, 5), el(s, 6), el(s, 7));
                if kind.typ() != INTSXP
                    || kind.is_altrep()
                    || kind.std_len() < 1
                    || fin.typ() != LGLSXP
                    || fin.is_altrep()
                    || fin.std_len() < 1
                {
                    return false;
                }
                // SAFETY: checked a plain INTSXP of length >= 1 just above.
                let kind_val = *(kind.std_data() as *const i32);
                let min_args = match kind_val {
                    x if x == crate::bcassign::K_DOLLAR as i32 => {
                        if what.typ() != SYMSXP {
                            return false;
                        }
                        if j == 2 { 3 } else { 2 }
                    }
                    x if x == crate::bcassign::K_GENERIC as i32
                        || x == crate::bcassign::K_SUB as i32
                        || x == crate::bcassign::K_SUB2 as i32
                        || x == crate::bcassign::K_SUB_PUNT as i32
                        || x == crate::bcassign::K_SUB2_PUNT as i32 =>
                    {
                        1
                    }
                    _ => return false,
                };
                if !call_sexp(sc, min_args) {
                    return false;
                }
                if codes.typ() != NILSXP {
                    let m = vlen(codes);
                    if m < 0 || (0..m as usize).any(|i| !matches!(el(codes, i).typ(), NILSXP | BCODESXP)) {
                        return false;
                    }
                }
                if parts.typ() != NILSXP {
                    if FROM_CACHE {
                        return false;
                    }
                    let m = vlen(parts);
                    if m < 0
                        || (0..m as usize).any(|i| {
                            let e = el(parts, i);
                            !matches!(e.typ(), NILSXP | BCODESXP) && !is_code_any(e)
                        })
                    {
                        return false;
                    }
                }
            }
        }
        true
    }
}

/// Per-instruction constant-type check shared by [`check`] and [`typed_ok`].
///
/// # Safety
/// `b`'s constants are live. When `CHECKED` is `true`, every constant operand
/// of `i` has already been verified to lie in `FIRST_CONST..FIRST_CONST + b.consts.len()`.
#[inline(always)]
unsafe fn ins_typed_ok<const CHECKED: bool, const FROM_CACHE: bool>(b: &Built, i: &Ins) -> bool {
    use crate::ir::{NO_CONST, Op, SPECIAL_INTERNAL};
    let k = |x: u16| -> Option<Sexp> {
        if CHECKED {
            // SAFETY: caller verified `FIRST_CONST <= x < FIRST_CONST + b.consts.len()`.
            Some(unsafe { *b.consts.get_unchecked(x as usize - FIRST_CONST) })
        } else {
            let idx = (x as usize).checked_sub(FIRST_CONST)?;
            b.consts.get(idx).copied()
        }
    };
    // SAFETY: the caller's contract: each object tested is live.
    let typ = |x: Option<Sexp>| x.map(|s| unsafe { s.typ() });
    let is_sym = |x: u16| typ(k(x)) == Some(SYMSXP);
    let is_builtin = |x: u16| typ(k(x)) == Some(BUILTINSXP);
    let is_special = |x: u16| typ(k(x)) == Some(SPECIALSXP);
    let is_prim = |x: u16| matches!(typ(k(x)), Some(BUILTINSXP | SPECIALSXP));
    let is_pair = |x: u16| matches!(typ(k(x)), Some(LANGSXP | LISTSXP));
    let is_pair_or_nil = |x: u16| matches!(typ(k(x)), Some(LISTSXP | NILSXP));
    // a call: a LANGSXP whose argument list is a pairlist ending in NULL,
    // with at least `n` arguments
    let call_sexp = |c: Sexp, n: usize| -> bool {
        // SAFETY: as above; each cell is tested before its words are read.
        unsafe {
            if c.typ() != LANGSXP {
                return false;
            }
            let mut a = c.cdr();
            let mut m = 0usize;
            while a.typ() == LISTSXP || a.typ() == LANGSXP {
                m += 1;
                if m > 1 << 20 {
                    return false;
                }
                a = a.cdr();
            }
            a.typ() == NILSXP && m >= n
        }
    };
    let call = |x: u16, n: usize| -> bool { k(x).is_some_and(|c| call_sexp(c, n)) };
    let is_code_any = |x: Sexp| -> bool {
        // SAFETY: the caller's contract (`x` is live).
        unsafe { is_code_object(x, Profile::Bc) || is_code_object(x, Profile::Eval) }
    };
    // BcAssign's plan: VECSXP[3] = {symbol, steps, steps}
    let plan = |x: u16| -> bool {
        let Some(p) = k(x) else { return false };
        // SAFETY: `p` is live (caller's contract).
        unsafe { plan_ok::<FROM_CACHE>(p) }
    };
    let codes_vec = |x: u16| -> bool {
        let Some(v) = k(x) else { return false };
        // SAFETY: as above.
        unsafe {
            if v.typ() != VECSXP || v.is_altrep() {
                return false;
            }
            let n = v.std_len() as usize;
            (0..n).all(|i| {
                let e = *(v.std_data() as *const Sexp).add(i);
                matches!(e.typ(), NILSXP | BCODESXP)
            })
        }
    };
    match i.op {
        Op::GetVar | Op::GetVarMissOk | Op::GetDdVar | Op::SetVar | Op::SetVar2 | Op::Missing => is_sym(i.e),
        Op::ForPrep | Op::ForStep => is_sym(i.e),
        Op::Guard => is_sym(i.e),
        Op::GetFun => is_sym(i.e),
        Op::Call => call(i.e, 0),
        Op::CallCodes => call(i.e, 0) && codes_vec(i.f),
        Op::CallBuiltin => is_builtin(i.f) && (i.c != u16::MAX || call(i.e, 0)),
        Op::Internal => {
            is_prim(i.f)
                && (i.c != u16::MAX || call(i.e, 0))
                && (i.c != SPECIAL_INTERNAL || !is_builtin(i.f) || {
                    call(i.e, 1) && {
                        // SAFETY: checked a call with an argument just above.
                        let a = unsafe { k(i.e).unwrap().cdr().car() };
                        // SAFETY: as above.
                        matches!(unsafe { a.typ() }, LANGSXP | LISTSXP)
                    }
                })
        }
        Op::Arith | Op::Arith1 | Op::Relop | Op::Not | Op::Logic => is_builtin(i.f) && op_code_ok(i),
        Op::Math1 => i.f == 0 || is_builtin(i.f),
        Op::SpecialFn => {
            if i.a == crate::ir::NO_REG {
                is_prim(i.c)
            } else {
                is_special(i.c) && call(i.e, 0)
            }
        }
        Op::PpCheck => is_prim(i.e),
        Op::ErrorCall => k(i.f).is_some_and(|c| {
            // SAFETY: `c` is a live constant in `b.consts` (the caller's contract).
            unsafe { c.typ() == CHARSXP && !c.is_altrep() }
        }),
        Op::Resume => {
            if i.e == NO_CONST {
                true
            } else if i.c == 2 || i.c == 3 {
                i.b == 0 || is_pair(i.e)
            } else if i.c == 4 || i.c == 5 {
                is_pair(i.e) && {
                    // SAFETY: checked cons cell just above; its car is `prev`.
                    let prev = unsafe { k(i.e).unwrap().car() };
                    // SAFETY: as above.
                    matches!(unsafe { prev.typ() }, LANGSXP | LISTSXP)
                }
            } else {
                is_pair(i.e)
            }
        }
        Op::BaseGuard => {
            call(i.e, 0) && {
                // SAFETY: a call, checked above.
                let f = unsafe { k(i.e).unwrap().car() };
                // SAFETY: as above.
                unsafe { f.typ() == SYMSXP }
            }
        }
        Op::ComplexAssign => call(i.e, 2),
        Op::StartSubset => call(i.e, 1),
        Op::Dollar => call(i.e, 2) && is_sym(i.c),
        Op::BcAssign | Op::BcAssignTop => plan(i.e),
        Op::Switch => k(i.c).is_some_and(|s| {
            // SAFETY: live constant of the pool.
            unsafe { s.typ() == NILSXP || (s.typ() == STRSXP && !s.is_altrep()) }
        }),
        Op::LoopResume => i.c == NO_CONST || is_pair(i.b),
        Op::MkClosure => {
            is_pair_or_nil(i.e)
                && (i.c == 0
                    || (!FROM_CACHE
                        && k(i.c).is_some_and(|c| {
                            // SAFETY: live constant of the pool.
                            let is_bc = unsafe { c.typ() == BCODESXP };
                            is_bc || is_code_any(c)
                        })))
                && (i.b == 0 || k(i.b).is_some())
        }
        _ => true,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RegState {
    Any,
    For { base: u16, off: u8 },
    PpSaved,
    Srcref,
}

#[derive(Clone, Copy)]
struct StructSpan {
    p: u32,
    q: u32,
}

struct CfgScratchBuf {
    spans: Vec<StructSpan>,
    jumps: Vec<(u32, u32)>,
    loop_stack: Vec<(u32, u32)>,
    def_pc: [u32; 64],
    tracked: Vec<u16>,
    block_id: Vec<u32>,
    block_pc: Vec<usize>,
    loops: Vec<usize>,
    loop_id: Vec<u32>,
    in_st: Vec<RegState>,
    in_st_bits: Vec<u64>,
    in_loops: Vec<u64>,
    min_depth: Vec<u32>,
    in_work: Vec<bool>,
    work: Vec<usize>,
    st_clobbered: Vec<RegState>,
    st_clr: Vec<RegState>,
    active: Vec<u64>,
    edge_loops: Vec<u64>,
}

impl Default for CfgScratchBuf {
    fn default() -> Self {
        Self {
            spans: Vec::with_capacity(32),
            jumps: Vec::with_capacity(64),
            loop_stack: Vec::new(),
            def_pc: [0; 64],
            tracked: Vec::new(),
            block_id: Vec::new(),
            block_pc: Vec::new(),
            loops: Vec::new(),
            loop_id: Vec::new(),
            in_st: Vec::new(),
            in_st_bits: Vec::new(),
            in_loops: Vec::new(),
            min_depth: Vec::new(),
            in_work: Vec::new(),
            work: Vec::new(),
            st_clobbered: Vec::new(),
            st_clr: Vec::new(),
            active: Vec::new(),
            edge_loops: Vec::new(),
        }
    }
}

/// Per-isolate reusable scratch buffers for [`check_cfg`] (holds no `Sexp`,
/// kept in `RtState` per docs/g3.md §11).
#[derive(Default)]
pub(crate) struct CfgScratch(std::cell::OnceCell<Box<std::cell::RefCell<CfgScratchBuf>>>);

impl CfgScratch {
    fn with<R>(&self, f: impl FnOnce(&mut CfgScratchBuf) -> R) -> R {
        let cell = self.0.get_or_init(|| Box::new(std::cell::RefCell::new(CfgScratchBuf::default())));
        let mut sc = cell.borrow_mut();
        let res = f(&mut sc);
        // Release oversized scratch tables from unusually large functions so
        // isolate memory stays bounded.
        const MAX_KEEP: usize = 65_536;
        if sc.in_st.capacity() > MAX_KEEP {
            sc.in_st = Vec::new();
        }
        if sc.in_st_bits.capacity() > MAX_KEEP {
            sc.in_st_bits = Vec::new();
        }
        if sc.in_loops.capacity() > MAX_KEEP {
            sc.in_loops = Vec::new();
        }
        res
    }
}

/// Verify that no recorded jump/branch/loop target in `sc.jumps` enters any
/// structured `(p, q]` span in `sc.spans` from outside `[p, q)`.
#[inline(always)]
fn verify_struct_spans(sc: &CfgScratchBuf, disjoint: bool, min_p: u32, max_q: u32) -> bool {
    let spans = &sc.spans;
    let jumps = &sc.jumps;
    if spans.is_empty() || jumps.is_empty() {
        return true;
    }
    if spans.len() == 1 {
        let sp = spans[0];
        return !jumps.iter().any(|&(pc32, t32)| t32 > sp.p && t32 <= sp.q && (pc32 < sp.p || pc32 >= sp.q));
    }
    if spans.len() <= 8 {
        for &(pc32, t32) in jumps.iter() {
            if t32 <= min_p || t32 > max_q {
                continue;
            }
            for sp in spans.iter() {
                if t32 > sp.p && t32 <= sp.q && (pc32 < sp.p || pc32 >= sp.q) {
                    return false;
                }
            }
        }
        return true;
    }
    if disjoint {
        for &(pc32, t32) in jumps.iter() {
            if t32 <= min_p || t32 > max_q {
                continue;
            }
            let idx = spans.partition_point(|sp| sp.q < t32);
            if idx < spans.len() {
                let sp = spans[idx];
                if t32 > sp.p && (pc32 < sp.p || pc32 >= sp.q) {
                    return false;
                }
            }
        }
    } else {
        for &(pc32, t32) in jumps.iter() {
            if t32 <= min_p || t32 > max_q {
                continue;
            }
            let start = spans.partition_point(|sp| sp.q < t32);
            if spans[start..].iter().any(|sp| t32 > sp.p && (pc32 < sp.p || pc32 >= sp.q)) {
                return false;
            }
        }
    }
    true
}

/// Fast-path structured check for functions that only have `PpCheck` (no `for`,
/// no `srcref`, no `Op::Loop`), tracking a single `pp_mask: u64`.
fn check_cfg_pp_structured(b: &Built, sc: &mut CfgScratchBuf, has_jumps: bool) -> bool {
    use crate::ir::{F_CLR_B, F_CLR_C, F_NAMES, NO_CONST, NO_REG, Op, R_FIRST, SPECIAL_INTERNAL};

    if (b.nregs as usize) > (R_FIRST as usize) + 64 {
        return false;
    }
    let spans = &mut sc.spans;
    let jumps = &mut sc.jumps;
    let def_pc = &mut sc.def_pc;
    if has_jumps {
        spans.clear();
        jumps.clear();
    }

    let mut pp_mask = 0u64;
    let mut disjoint = true;
    let mut last_q = 0u32;
    let mut min_p = u32::MAX;
    let mut max_q = 0u32;

    #[inline(always)]
    fn rbit(r: u16) -> u64 {
        1u64 << (r - R_FIRST)
    }
    #[inline(always)]
    fn range_mask(lo: u16, len: usize) -> u64 {
        if len == 0 {
            0
        } else if len >= 64 {
            u64::MAX << (lo - R_FIRST)
        } else {
            ((1u64 << len) - 1) << (lo - R_FIRST)
        }
    }

    for (pc, ins) in b.ins.iter().enumerate() {
        let pc32 = pc as u32;
        if pp_mask == 0 {
            match ins.op {
                Op::PpCheck => return false,
                Op::PpSave => {
                    pp_mask = rbit(ins.a);
                    def_pc[(ins.a - R_FIRST) as usize] = pc32;
                }
                Op::Guard => {
                    let t = ins.target() as u32;
                    if has_jumps && t != pc32 + 1 {
                        jumps.push((pc32, t));
                    }
                    if ins.a != 0 {
                        pp_mask = rbit(ins.a);
                        def_pc[(ins.a - R_FIRST) as usize] = pc32;
                    }
                }
                Op::Jmp
                | Op::BackJmp
                | Op::BrFalse
                | Op::AndOr1
                | Op::BaseGuard
                | Op::TopLoop
                | Op::StartSubset
                | Op::Resume
                    if has_jumps =>
                {
                    let t = ins.target() as u32;
                    if t != pc32 + 1 {
                        jumps.push((pc32, t));
                    }
                }
                Op::LoopResume if has_jumps => {
                    let t = ins.target() as u32;
                    if t != pc32 + 1 {
                        jumps.push((pc32, t));
                    }
                    jumps.push((pc32, t + 1));
                }
                Op::Switch if has_jumps => {
                    let names = b.consts[ins.c as usize - FIRST_CONST];
                    // SAFETY: checked NILSXP or non-ALTREP STRSXP in `check`.
                    let nc = unsafe { if names.typ() == NILSXP { 0 } else { names.std_len() as usize } };
                    let end = pc + 1 + nc + ins.f as usize;
                    for j in pc + 1..end {
                        jumps.push((pc32, j as u32));
                    }
                }
                _ => {}
            }
            continue;
        }
        let mut clob = 0u64;
        match ins.op {
            Op::PpCheck => {
                let bit = rbit(ins.b);
                if pp_mask & bit == 0 {
                    return false;
                }
                let p32 = def_pc[(ins.b - R_FIRST) as usize];
                let p = p32 as usize;
                // SAFETY: `p < pc < b.ins.len()`.
                let def_ins = unsafe { b.ins.get_unchecked(p) };
                if def_ins.op == Op::Guard && def_ins.target() > p && def_ins.target() <= pc {
                    return false;
                }
                if has_jumps {
                    if p32 < last_q {
                        disjoint = false;
                    }
                    last_q = pc32;
                    min_p = min_p.min(p32);
                    max_q = pc32;
                    spans.push(StructSpan { p: p32, q: pc32 });
                }
            }
            Op::PpSave => {
                pp_mask |= rbit(ins.a);
                def_pc[(ins.a - R_FIRST) as usize] = pc32;
            }
            Op::Guard => {
                let t = ins.target() as u32;
                if has_jumps && t != pc32 + 1 {
                    jumps.push((pc32, t));
                }
                if ins.a != 0 {
                    pp_mask |= rbit(ins.a);
                    def_pc[(ins.a - R_FIRST) as usize] = pc32;
                }
            }
            Op::Jmp | Op::BackJmp | Op::BrFalse => {
                let t = ins.target() as u32;
                if has_jumps && t != pc32 + 1 {
                    jumps.push((pc32, t));
                }
            }
            Op::AndOr1 | Op::BaseGuard | Op::TopLoop => {
                let t = ins.target() as u32;
                if has_jumps && t != pc32 + 1 {
                    jumps.push((pc32, t));
                }
                clob = rbit(ins.a);
            }
            Op::StartSubset => {
                let t = ins.target() as u32;
                if has_jumps && t != pc32 + 1 {
                    jumps.push((pc32, t));
                }
                clob = rbit(ins.a) | rbit(ins.b);
            }
            Op::Resume => {
                let t = ins.target() as u32;
                if has_jumps && t != pc32 + 1 {
                    jumps.push((pc32, t));
                }
                if ins.a >= R_FIRST {
                    clob = rbit(ins.a);
                }
                if ins.e != NO_CONST && ins.c != 2 && ins.c != 3 && ins.b != NO_REG {
                    clob |= rbit(ins.b);
                }
            }
            Op::LoopResume => {
                let t = ins.target() as u32;
                if has_jumps {
                    if t != pc32 + 1 {
                        jumps.push((pc32, t));
                    }
                    jumps.push((pc32, t + 1));
                }
                clob = rbit(ins.a);
            }
            Op::Switch => {
                if has_jumps {
                    let names = b.consts[ins.c as usize - FIRST_CONST];
                    // SAFETY: checked NILSXP or non-ALTREP STRSXP in `check`.
                    let nc = unsafe { if names.typ() == NILSXP { 0 } else { names.std_len() as usize } };
                    let end = pc + 1 + nc + ins.f as usize;
                    for j in pc + 1..end {
                        jumps.push((pc32, j as u32));
                    }
                }
                clob = rbit(ins.b);
            }
            Op::LdConst
            | Op::LdScalar
            | Op::GetVar
            | Op::GetDdVar
            | Op::GetVarMissOk
            | Op::SetVar
            | Op::SetVar2
            | Op::Quote
            | Op::EvalConst
            | Op::GetFun
            | Op::Call
            | Op::CallCodes
            | Op::AndOr2
            | Op::MkClosure
            | Op::Missing
            | Op::Move
            | Op::Clear => clob = rbit(ins.a),
            Op::CallBuiltin | Op::Internal => {
                clob = rbit(ins.a);
                if ins.c != SPECIAL_INTERNAL && ins.c != u16::MAX {
                    let wmul = if ins.fl & F_NAMES != 0 { 2 } else { 1 };
                    clob |= range_mask(ins.b, ins.c as usize * wmul);
                }
            }
            Op::Dollar | Op::ComplexAssign | Op::BcAssign | Op::BcAssignTop | Op::Arith1 | Op::Not => {
                clob = rbit(ins.a) | rbit(ins.b);
            }
            Op::Arith | Op::Relop | Op::Logic => {
                clob = rbit(ins.a) | range_mask(ins.b, 2);
            }
            Op::DfltSubset => {
                let wmul = if ins.fl & F_NAMES != 0 { 2 } else { 1 };
                clob = rbit(ins.a) | range_mask(ins.b, ins.c as usize * wmul);
            }
            Op::Math1 => {
                clob = rbit(ins.a) | range_mask(ins.b, ins.c as usize);
            }
            Op::Ret => clob = rbit(ins.b),
            Op::ClearRange => {
                if ins.a < ins.b {
                    clob = range_mask(ins.a, (ins.b - ins.a) as usize);
                }
            }
            Op::SpecialFn => {
                if ins.a != NO_REG {
                    clob = rbit(ins.a);
                }
            }
            Op::SetSrcref => {
                if ins.g == 0 {
                    clob = rbit(ins.a);
                }
            }
            Op::ForPrep => clob = range_mask(ins.a, crate::compile::FOR_STATE),
            Op::Nop
            | Op::Return
            | Op::Loop
            | Op::LoopEnd
            | Op::ForStep
            | Op::ForDone
            | Op::PpRestore
            | Op::SetVis
            | Op::BreakJump
            | Op::ErrorCall => {}
        }
        if ins.fl & (F_CLR_B | F_CLR_C) != 0 {
            if ins.fl & F_CLR_B != 0 && ins.b >= R_FIRST {
                clob |= rbit(ins.b);
            }
            if ins.fl & F_CLR_C != 0 && ins.c >= R_FIRST {
                clob |= rbit(ins.c);
            }
        }
        pp_mask &= !clob;
    }
    !has_jumps || verify_struct_spans(sc, disjoint, min_p, max_q)
}

/// General structured fast path for [`check_cfg`] handling `PpCheck`,
/// `SetSrcref`, `ForPrep`/`ForStep`/`ForDone`, and `Loop`/`LoopEnd`.
fn check_cfg_structured(b: &Built, sc: &mut CfgScratchBuf, nloops: usize) -> bool {
    use crate::compile::FOR_STATE;
    use crate::ir::{F_CLR_B, F_CLR_C, F_NAMES, NO_CONST, NO_REG, Op, R_FIRST, SPECIAL_INTERNAL};

    if (b.nregs as usize) > (R_FIRST as usize) + 64 {
        return false;
    }
    let spans = &mut sc.spans;
    let jumps = &mut sc.jumps;
    let loop_stack = &mut sc.loop_stack;
    let def_pc = &mut sc.def_pc;
    spans.clear();
    jumps.clear();
    loop_stack.clear();

    let mut pp_mask = 0u64;
    let mut srcref_mask = 0u64;
    let mut for_mask = 0u64;
    let mut for_base_mask = 0u64;
    let mut disjoint = true;
    let mut last_q = 0u32;
    let mut min_p = u32::MAX;
    let mut max_q = 0u32;

    #[inline(always)]
    fn rbit(r: u16) -> u64 {
        1u64 << (r - R_FIRST)
    }
    #[inline(always)]
    fn range_mask(lo: u16, len: usize) -> u64 {
        if len == 0 {
            0
        } else if len >= 64 {
            u64::MAX << (lo - R_FIRST)
        } else {
            ((1u64 << len) - 1) << (lo - R_FIRST)
        }
    }

    for (pc, ins) in b.ins.iter().enumerate() {
        let pc32 = pc as u32;
        let all_mask = pp_mask | srcref_mask | for_mask;
        let mut clob = 0u64;

        match ins.op {
            Op::PpCheck => {
                let bit = rbit(ins.b);
                if pp_mask & bit == 0 {
                    return false;
                }
                let p32 = def_pc[(ins.b - R_FIRST) as usize];
                let p = p32 as usize;
                // SAFETY: `p < pc < b.ins.len()`.
                let def_ins = unsafe { b.ins.get_unchecked(p) };
                if def_ins.op == Op::Guard && def_ins.target() > p && def_ins.target() <= pc {
                    return false;
                }
                if p32 < last_q {
                    disjoint = false;
                }
                last_q = pc32;
                min_p = min_p.min(p32);
                max_q = pc32;
                spans.push(StructSpan { p: p32, q: pc32 });
            }
            Op::SetSrcref => {
                if ins.g == 2 {
                    let bit = rbit(ins.b);
                    if srcref_mask & bit == 0 {
                        return false;
                    }
                    let p32 = def_pc[(ins.b - R_FIRST) as usize];
                    if p32 < last_q {
                        disjoint = false;
                    }
                    last_q = pc32;
                    min_p = min_p.min(p32);
                    max_q = pc32;
                    spans.push(StructSpan { p: p32, q: pc32 });
                } else if ins.g == 0 {
                    let bit = rbit(ins.a);
                    if all_mask & bit != 0 {
                        if for_mask & bit != 0 {
                            return false;
                        }
                        pp_mask &= !bit;
                    }
                    srcref_mask |= bit;
                    def_pc[(ins.a - R_FIRST) as usize] = pc32;
                }
            }
            Op::PpSave => {
                let bit = rbit(ins.a);
                if all_mask & bit != 0 {
                    if for_mask & bit != 0 {
                        return false;
                    }
                    srcref_mask &= !bit;
                }
                pp_mask |= bit;
                def_pc[(ins.a - R_FIRST) as usize] = pc32;
            }
            Op::Guard => {
                jumps.push((pc32, ins.target() as u32));
                if ins.a != 0 {
                    let bit = rbit(ins.a);
                    if all_mask & bit != 0 {
                        if for_mask & bit != 0 {
                            return false;
                        }
                        srcref_mask &= !bit;
                    }
                    pp_mask |= bit;
                    def_pc[(ins.a - R_FIRST) as usize] = pc32;
                }
            }
            Op::ForPrep => {
                let w = range_mask(ins.a, FOR_STATE);
                if all_mask & w != 0 {
                    if for_mask & w != 0 {
                        return false;
                    }
                    pp_mask &= !w;
                    srcref_mask &= !w;
                }
                for_mask |= w;
                for_base_mask |= rbit(ins.a);
                def_pc[(ins.a - R_FIRST) as usize] = pc32;
            }
            Op::ForStep => {
                if for_base_mask & rbit(ins.a) == 0 {
                    return false;
                }
                jumps.push((pc32, ins.target() as u32));
            }
            Op::ForDone => {
                let bit = rbit(ins.a);
                if for_base_mask & bit == 0 {
                    return false;
                }
                let p32 = def_pc[(ins.a - R_FIRST) as usize];
                if p32 < last_q {
                    disjoint = false;
                }
                last_q = pc32;
                min_p = min_p.min(p32);
                max_q = pc32;
                spans.push(StructSpan { p: p32, q: pc32 });
                for_base_mask &= !bit;
                for_mask &= !range_mask(ins.a, FOR_STATE);
            }
            Op::Loop if nloops > 0 => {
                let end = ins.target() as u32;
                if all_mask != 0 && ins.a < R_FIRST + 64 && (all_mask >> (ins.a - R_FIRST)) != 0 {
                    return false;
                }
                loop_stack.push((pc32, end));
                jumps.push((pc32, end + 1));
            }
            Op::LoopEnd => {
                let Some((lp, end)) = loop_stack.pop() else { return false };
                if end != pc32 {
                    return false;
                }
                if lp < last_q {
                    disjoint = false;
                }
                last_q = pc32;
                min_p = min_p.min(lp);
                max_q = pc32;
                spans.push(StructSpan { p: lp, q: pc32 });
                jumps.push((pc32 - 1, lp + 1));
            }
            Op::Jmp | Op::BackJmp | Op::BrFalse => {
                jumps.push((pc32, ins.target() as u32));
            }
            Op::AndOr1 | Op::BaseGuard | Op::TopLoop => {
                jumps.push((pc32, ins.target() as u32));
                if all_mask != 0 {
                    clob = rbit(ins.a);
                }
            }
            Op::StartSubset => {
                jumps.push((pc32, ins.target() as u32));
                if all_mask != 0 {
                    clob = rbit(ins.a) | rbit(ins.b);
                }
            }
            Op::Resume => {
                jumps.push((pc32, ins.target() as u32));
                if all_mask != 0 {
                    if ins.a >= R_FIRST {
                        clob = rbit(ins.a);
                    }
                    if ins.e != NO_CONST && ins.c != 2 && ins.c != 3 && ins.b != NO_REG {
                        clob |= rbit(ins.b);
                    }
                }
            }
            Op::LoopResume => {
                let t = ins.target() as u32;
                jumps.push((pc32, t));
                jumps.push((pc32, t + 1));
                if all_mask != 0 {
                    clob = rbit(ins.a);
                }
            }
            Op::Switch => {
                let names = b.consts[ins.c as usize - FIRST_CONST];
                // SAFETY: checked NILSXP or non-ALTREP STRSXP in `check`.
                let nc = unsafe { if names.typ() == NILSXP { 0 } else { names.std_len() as usize } };
                let end = pc + 1 + nc + ins.f as usize;
                for j in pc + 1..end {
                    jumps.push((pc32, j as u32));
                }
                if all_mask != 0 {
                    clob = rbit(ins.b);
                }
            }
            Op::Move | Op::Clear => {
                if all_mask != 0 {
                    clob = rbit(ins.a);
                }
            }
            Op::ClearRange => {
                if all_mask != 0 && ins.a < ins.b {
                    clob = range_mask(ins.a, (ins.b - ins.a) as usize);
                }
            }
            Op::Ret => {
                if all_mask != 0 {
                    clob = rbit(ins.b);
                }
            }
            Op::Dollar | Op::ComplexAssign | Op::BcAssign | Op::BcAssignTop | Op::Arith1 | Op::Not => {
                if all_mask != 0 {
                    clob = rbit(ins.a) | rbit(ins.b);
                }
            }
            Op::Arith | Op::Relop | Op::Logic => {
                if all_mask != 0 {
                    clob = rbit(ins.a) | range_mask(ins.b, 2);
                }
            }
            Op::DfltSubset => {
                if all_mask != 0 {
                    let wmul = if ins.fl & F_NAMES != 0 { 2 } else { 1 };
                    clob = rbit(ins.a) | range_mask(ins.b, ins.c as usize * wmul);
                }
            }
            Op::Math1 => {
                if all_mask != 0 {
                    clob = rbit(ins.a) | range_mask(ins.b, ins.c as usize);
                }
            }
            Op::CallBuiltin | Op::Internal => {
                if all_mask != 0 {
                    clob = rbit(ins.a);
                    if ins.c != SPECIAL_INTERNAL && ins.c != u16::MAX {
                        let wmul = if ins.fl & F_NAMES != 0 { 2 } else { 1 };
                        clob |= range_mask(ins.b, ins.c as usize * wmul);
                    }
                }
            }
            Op::LdConst
            | Op::LdScalar
            | Op::GetVar
            | Op::GetDdVar
            | Op::GetVarMissOk
            | Op::SetVar
            | Op::SetVar2
            | Op::Quote
            | Op::EvalConst
            | Op::GetFun
            | Op::Call
            | Op::CallCodes
            | Op::AndOr2
            | Op::MkClosure
            | Op::Missing => {
                if all_mask != 0 {
                    clob = rbit(ins.a);
                }
            }
            Op::SpecialFn => {
                if all_mask != 0 && ins.a != NO_REG {
                    clob = rbit(ins.a);
                }
            }
            Op::Nop | Op::Return | Op::Loop | Op::PpRestore | Op::SetVis | Op::BreakJump | Op::ErrorCall => {}
        }

        if all_mask != 0 {
            if ins.fl & (F_CLR_B | F_CLR_C) != 0 {
                if ins.fl & F_CLR_B != 0 && ins.b >= R_FIRST {
                    clob |= rbit(ins.b);
                }
                if ins.fl & F_CLR_C != 0 && ins.c >= R_FIRST {
                    clob |= rbit(ins.c);
                }
            }
            if clob != 0 {
                if clob & for_mask != 0 {
                    return false;
                }
                pp_mask &= !clob;
                srcref_mask &= !clob;
            }
        }
    }

    if !loop_stack.is_empty() || for_base_mask != 0 {
        return false;
    }
    verify_struct_spans(sc, disjoint, min_p, max_q)
}

#[allow(clippy::too_many_arguments)]
fn check_cfg(
    b: &Built,
    scratch: Option<&CfgScratch>,
    has_for: bool,
    has_pp: bool,
    has_srcref: bool,
    has_loop_end: bool,
    has_moves: bool,
    has_jumps: bool,
    nloops: usize,
) -> Result<(), Malformed> {
    let run = |sc: &mut CfgScratchBuf| {
        let fast_ok = if !has_for && !has_srcref && !has_loop_end && nloops == 0 {
            check_cfg_pp_structured(b, sc, has_jumps)
        } else {
            check_cfg_structured(b, sc, nloops)
        };
        if fast_ok {
            return Ok(());
        }
        check_cfg_with(b, sc, has_for, has_pp, has_srcref, has_loop_end, has_moves, nloops)
    };
    match scratch {
        Some(s) => s.with(run),
        None => {
            let mut sc = CfgScratchBuf::default();
            run(&mut sc)
        }
    }
}

/// Forward CFG dataflow check for stateful register invariants (#976):
/// - Every `ForStep(a)` / `ForDone(a)` sees an intact `FOR_STATE` window
///   initialized by `ForPrep(a)` on all incoming paths, and `ForDone(a)`
///   invalidates it so the sequence cannot be decref'd twice.
/// - Every `PpCheck(b)` sees an integer saved by `PpSave` or `Guard`.
/// - Every `SetSrcref(g == 2, b)` sees an object saved by `SetSrcref(g == 0)`.
/// - Every `LoopEnd` is inside at least one active `Op::Loop`.
#[allow(clippy::too_many_arguments)]
fn check_cfg_with(
    b: &Built,
    sc: &mut CfgScratchBuf,
    has_for: bool,
    has_pp: bool,
    has_srcref: bool,
    has_loop_end: bool,
    has_moves: bool,
    nloops: usize,
) -> Result<(), Malformed> {
    use crate::compile::FOR_STATE;
    use crate::ir::{F_CLR_B, F_CLR_C, F_DEPTH, F_NAMES, F_TICK, NO_CONST, NO_REG, Op, R_FIRST, SPECIAL_INTERNAL};

    // Only track registers actually checked by `ForStep`/`ForDone`/`PpCheck`/
    // `SetSrcref(g == 2)` (plus any transitive `Op::Move` sources that can feed
    // them). Unchecked `Guard`/`PpSave` registers cannot affect any precondition.
    let tracked = &mut sc.tracked;
    tracked.clear();
    if has_for || has_pp || has_srcref {
        for ins in &b.ins {
            match ins.op {
                Op::ForStep | Op::ForDone => {
                    for off in 0..FOR_STATE {
                        tracked.push(ins.a + off as u16);
                    }
                }
                Op::PpCheck => tracked.push(ins.b),
                Op::SetSrcref if ins.g == 2 => tracked.push(ins.b),
                _ => {}
            }
        }
        tracked.sort_unstable();
        tracked.dedup();
        if has_moves
            && !tracked.is_empty()
            && b.ins.iter().any(|i| i.op == Op::Move && tracked.binary_search(&i.a).is_ok())
        {
            let mut seen: std::collections::HashSet<u16> = tracked.iter().copied().collect();
            let mut adj: std::collections::HashMap<u16, Vec<u16>> = std::collections::HashMap::new();
            for ins in &b.ins {
                if ins.op == Op::Move {
                    adj.entry(ins.a).or_default().push(ins.b);
                }
            }
            let mut q = tracked.clone();
            while let Some(r) = q.pop() {
                if let Some(srcs) = adj.get(&r) {
                    for &s in srcs {
                        if seen.insert(s) {
                            tracked.push(s);
                            q.push(s);
                        }
                    }
                }
            }
            tracked.sort_unstable();
        }
    }

    // Ops that cannot evaluate R code or raise an error (and therefore cannot
    // run a calling handler that signals `NEXT`/`BREAK` into an enclosing
    // `Op::Loop`'s `loop_region`). Any op with `F_DEPTH` or `F_TICK` can raise
    // before running and is treated as able to signal.
    let may_signal_loop = |i: &Ins| {
        i.fl & (F_DEPTH | F_TICK) != 0
            || !matches!(
                i.op,
                Op::Nop
                    | Op::LdConst
                    | Op::LdScalar
                    | Op::Quote
                    | Op::Jmp
                    | Op::Loop
                    | Op::LoopEnd
                    | Op::ForDone
                    | Op::Clear
                    | Op::ClearRange
                    | Op::Move
                    | Op::PpSave
                    | Op::PpCheck
                    | Op::PpRestore
                    | Op::SetVis
                    | Op::SetSrcref
                    | Op::BreakJump
            )
    };

    let n = b.ins.len();
    let slots = tracked.len();
    let bad = |at: usize, why: &'static str| Err(Malformed { at, why });
    let min_r = tracked.first().copied().unwrap_or(u16::MAX);
    let max_r = tracked.last().copied().unwrap_or(0);
    let slot_of = |r: u16| -> Option<usize> {
        if r < min_r || r > max_r {
            return None;
        }
        if slots <= 8 { tracked.iter().position(|&t| t == r) } else { tracked.binary_search(&r).ok() }
    };

    // Fast 1-bit-per-register bitset path for the common `PpCheck`-only,
    // loop-free case (`slots <= 62` so bit 63 holds `IN_WORK` and `u64::MAX`
    // is a unique unvisited sentinel). Semantically identical to the general
    // solver below.
    if has_pp && !has_for && !has_srcref && !has_loop_end && nloops == 0 && slots <= 62 {
        return check_cfg_pp_fast(b, sc, min_r, max_r);
    }
    let clobber_from = |st: &mut [RegState], lo: u16| {
        if lo <= max_r {
            let start = tracked.partition_point(|&r| r < lo);
            for s in &mut st[start..] {
                *s = RegState::Any;
            }
        }
    };

    // Identify basic-block headers so `in_st`/`in_loops`/`min_depth`/`in_work`
    // are sized to `nblocks` instead of `n`, and straight-line instructions
    // step in place without worklist/edge overhead.
    let block_id = &mut sc.block_id;
    let block_pc = &mut sc.block_pc;
    block_id.clear();
    block_id.resize(n, u32::MAX);
    block_id[0] = 0;
    for (pc, ins) in b.ins.iter().enumerate() {
        match ins.op {
            Op::Jmp | Op::BackJmp => {
                block_id[ins.target()] = 0;
            }
            Op::Guard
            | Op::BrFalse
            | Op::AndOr1
            | Op::ForStep
            | Op::BaseGuard
            | Op::TopLoop
            | Op::StartSubset
            | Op::Resume => {
                block_id[ins.target()] = 0;
                if pc + 1 < n {
                    block_id[pc + 1] = 0;
                }
            }
            Op::LoopResume => {
                block_id[ins.target()] = 0;
                block_id[ins.target() + 1] = 0;
                if pc + 1 < n {
                    block_id[pc + 1] = 0;
                }
            }
            Op::Loop => {
                // `pc` itself (for outer loop context + re-queue), body `pc + 1`,
                // and exit `end + 1` are all block headers.
                block_id[pc] = 0;
                block_id[pc + 1] = 0;
                block_id[ins.target() + 1] = 0;
            }
            Op::Switch => {
                let names = b.consts[ins.c as usize - FIRST_CONST];
                // SAFETY: checked NILSXP or non-ALTREP STRSXP in `check`.
                let nc = unsafe { if names.typ() == NILSXP { 0 } else { names.std_len() as usize } };
                let end = pc + 1 + nc + ins.f as usize;
                for id in &mut block_id[pc + 1..end] {
                    *id = 0;
                }
            }
            _ => {}
        }
    }
    block_pc.clear();
    for (pc, slot) in block_id.iter_mut().enumerate() {
        if *slot == 0 {
            *slot = block_pc.len() as u32;
            block_pc.push(pc);
        }
    }
    let nblocks = block_pc.len();

    let loops = &mut sc.loops;
    let loop_id = &mut sc.loop_id;
    loops.clear();
    loop_id.clear();
    if nloops > 0 {
        loop_id.resize(nblocks, u32::MAX);
        for (pc, ins) in b.ins.iter().enumerate() {
            if ins.op == Op::Loop {
                loop_id[block_id[pc] as usize] = loops.len() as u32;
                loops.push(pc);
            }
        }
    }
    // Flat bitset for active loops per block header: `words` u64s per block
    // (0 words when `nloops == 0`, 1 word for the common `1..=64` loops).
    let words = nloops.div_ceil(64);

    // Flat state tables (reused via `RtState::cfg_scratch`, zero heap
    // allocations on repeated calls; fallible reservation prevents OOM abort).
    let Some(st_cells) = nblocks.checked_mul(slots) else {
        return bad(0, "too many stateful registers");
    };
    let in_st = &mut sc.in_st;
    in_st.clear();
    if st_cells > in_st.capacity() && in_st.try_reserve_exact(st_cells).is_err() {
        return bad(0, "too many stateful registers");
    }
    in_st.resize(st_cells, RegState::Any);

    let Some(loop_cells) = nblocks.checked_mul(words) else {
        return bad(0, "too many loops");
    };
    let in_loops = &mut sc.in_loops;
    in_loops.clear();
    if loop_cells > in_loops.capacity() && in_loops.try_reserve_exact(loop_cells).is_err() {
        return bad(0, "too many loops");
    }
    in_loops.resize(loop_cells, 0u64);
    let min_depth = &mut sc.min_depth;
    let in_work = &mut sc.in_work;
    let work = &mut sc.work;
    min_depth.clear();
    min_depth.resize(nblocks, u32::MAX);
    in_work.clear();
    in_work.resize(nblocks, false);
    work.clear();
    min_depth[0] = 0;
    in_work[0] = true;
    work.push(0);

    // Reusable per-block scratch buffers.
    let st_clobbered = &mut sc.st_clobbered;
    let st_clr = &mut sc.st_clr;
    let active = &mut sc.active;
    let edge_loops = &mut sc.edge_loops;
    st_clobbered.clear();
    st_clobbered.resize(slots, RegState::Any);
    st_clr.clear();
    st_clr.resize(slots, RegState::Any);
    active.clear();
    active.resize(words, 0u64);
    edge_loops.clear();
    edge_loops.resize(words, 0u64);

    #[allow(clippy::too_many_arguments)]
    let edge = |to_pc: usize,
                st: &[RegState],
                act_loops: &[u64],
                depth: u32,
                in_st: &mut [RegState],
                in_loops: &mut [u64],
                min_depth: &mut [u32],
                in_work: &mut [bool],
                work: &mut Vec<usize>| {
        let to = block_id[to_pc] as usize;
        let was_visited = min_depth[to] != u32::MAX;
        let mut changed = false;
        let mut loop_meta_changed = false;
        let st_off = to * slots;
        if !was_visited {
            if slots > 0 {
                in_st[st_off..st_off + slots].copy_from_slice(st);
            }
            if words > 0 {
                let l_off = to * words;
                in_loops[l_off..l_off + words].copy_from_slice(act_loops);
            }
            min_depth[to] = depth;
            changed = true;
        } else {
            if slots > 0 {
                for (c, &s) in in_st[st_off..st_off + slots].iter_mut().zip(st) {
                    if *c != s && *c != RegState::Any {
                        *c = RegState::Any;
                        changed = true;
                    }
                }
            }
            if words > 0 {
                let l_off = to * words;
                for (c, &l) in in_loops[l_off..l_off + words].iter_mut().zip(act_loops) {
                    let next = *c | l;
                    if next != *c {
                        *c = next;
                        changed = true;
                        loop_meta_changed = true;
                    }
                }
            }
            if depth < min_depth[to] {
                min_depth[to] = depth;
                changed = true;
                loop_meta_changed = true;
            }
        }
        if changed && !in_work[to] {
            in_work[to] = true;
            work.push(to);
        }
        // If a previously-visited `Op::Loop`'s enclosing loop set or minimum
        // depth changed, re-queue every reachable block inside its body so its
        // exit edges recompute with the updated outer context.
        if was_visited && loop_meta_changed && nloops > 0 {
            let k = loop_id[to];
            if k != u32::MAX {
                let w = (k as usize) / 64;
                let bit = 1u64 << ((k as usize) % 64);
                for p in 0..nblocks {
                    if min_depth[p] != u32::MAX && (in_loops[p * words + w] & bit) != 0 && !in_work[p] {
                        in_work[p] = true;
                        work.push(p);
                    }
                }
            }
        }
    };

    while let Some(bid) = work.pop() {
        in_work[bid] = false;
        let mut has_fact = false;
        if slots > 0 {
            let st_off = bid * slots;
            st_clobbered.copy_from_slice(&in_st[st_off..st_off + slots]);
            has_fact = st_clobbered.iter().any(|&s| s != RegState::Any);
        }
        if words > 0 {
            let l_off = bid * words;
            active.copy_from_slice(&in_loops[l_off..l_off + words]);
        }
        let depth_here = min_depth[bid];
        let mut at = block_pc[bid];
        // Once `may_signal_loop` has emitted edges for the current
        // `st_clobbered` in this block, subsequent signaling ops with the
        // exact same `st_clobbered` would emit identical (idempotent) edges.
        let mut signal_emitted = false;

        loop {
            let i = &b.ins[at];

            // 1. Check stateful register preconditions and LoopEnd nesting.
            match i.op {
                Op::ForStep | Op::ForDone => {
                    for off in 0..FOR_STATE {
                        let ok = has_fact
                            && slot_of(i.a + off as u16)
                                .is_some_and(|idx| st_clobbered[idx] == (RegState::For { base: i.a, off: off as u8 }));
                        if !ok {
                            return bad(at, "for-loop state register not initialized by ForPrep");
                        }
                    }
                }
                Op::PpCheck => {
                    if !has_fact || !slot_of(i.b).is_some_and(|idx| st_clobbered[idx] == RegState::PpSaved) {
                        return bad(at, "PpCheck register not initialized by PpSave or Guard");
                    }
                }
                Op::SetSrcref
                    if i.g == 2
                        && (!has_fact || !slot_of(i.b).is_some_and(|idx| st_clobbered[idx] == RegState::Srcref)) =>
                {
                    return bad(at, "SetSrcref restore register not initialized by SetSrcref save");
                }
                Op::LoopEnd if depth_here == 0 => {
                    return bad(at, "LoopEnd outside any Loop");
                }
                _ => {}
            }

            // Capture pre-clobber state for `Op::Guard` jump-taken and `Op::Move`.
            if i.op == Op::Guard {
                edge(i.target(), st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
            }
            let move_src = if has_fact && i.op == Op::Move { slot_of(i.b).map(|src| st_clobbered[src]) } else { None };

            // 2. Clobber every register that `i` may write, box, or clear (in
            // place in `st_clobbered`, without installing new stateful facts).
            if has_fact {
                let mut clobbered_any = false;
                let mut clobber_hit = |st: &mut [RegState], r: u16| {
                    if let Some(idx) = slot_of(r)
                        && st[idx] != RegState::Any
                    {
                        st[idx] = RegState::Any;
                        clobbered_any = true;
                    }
                };
                if i.fl & F_CLR_B != 0 && i.b >= R_FIRST {
                    clobber_hit(st_clobbered, i.b);
                }
                if i.fl & F_CLR_C != 0 && i.c >= R_FIRST {
                    clobber_hit(st_clobbered, i.c);
                }
                let wmul = if i.fl & F_NAMES != 0 { 2 } else { 1 };
                match i.op {
                    Op::ForPrep | Op::ForDone => {
                        for off in 0..FOR_STATE {
                            clobber_hit(st_clobbered, i.a + off as u16);
                        }
                    }
                    Op::PpSave | Op::Move | Op::Clear => clobber_hit(st_clobbered, i.a),
                    Op::SetSrcref => {
                        if i.g == 0 {
                            clobber_hit(st_clobbered, i.a);
                        }
                    }
                    Op::ClearRange => {
                        let lo = tracked.partition_point(|&r| r < i.a);
                        let hi = tracked.partition_point(|&r| r < i.b);
                        for s in &mut st_clobbered[lo..hi] {
                            if *s != RegState::Any {
                                *s = RegState::Any;
                                clobbered_any = true;
                            }
                        }
                    }
                    Op::Ret | Op::Switch => clobber_hit(st_clobbered, i.b),
                    Op::StartSubset | Op::Dollar | Op::ComplexAssign | Op::BcAssign | Op::BcAssignTop => {
                        clobber_hit(st_clobbered, i.a);
                        clobber_hit(st_clobbered, i.b);
                    }
                    Op::Arith | Op::Relop | Op::Logic => {
                        clobber_hit(st_clobbered, i.a);
                        clobber_hit(st_clobbered, i.b);
                        clobber_hit(st_clobbered, i.b + 1);
                    }
                    Op::Arith1 | Op::Not => {
                        clobber_hit(st_clobbered, i.a);
                        clobber_hit(st_clobbered, i.b);
                    }
                    Op::DfltSubset => {
                        clobber_hit(st_clobbered, i.a);
                        for off in 0..i.c as usize * wmul {
                            clobber_hit(st_clobbered, i.b + off as u16);
                        }
                    }
                    Op::Math1 => {
                        clobber_hit(st_clobbered, i.a);
                        for off in 0..i.c as usize {
                            clobber_hit(st_clobbered, i.b + off as u16);
                        }
                    }
                    Op::CallBuiltin | Op::Internal => {
                        clobber_hit(st_clobbered, i.a);
                        if i.c != SPECIAL_INTERNAL && i.c != u16::MAX {
                            for off in 0..i.c as usize * wmul {
                                clobber_hit(st_clobbered, i.b + off as u16);
                            }
                        }
                    }
                    Op::Guard => {
                        if i.a != 0 {
                            clobber_hit(st_clobbered, i.a);
                        }
                    }
                    Op::LdConst
                    | Op::LdScalar
                    | Op::GetVar
                    | Op::GetDdVar
                    | Op::GetVarMissOk
                    | Op::SetVar
                    | Op::SetVar2
                    | Op::Quote
                    | Op::EvalConst
                    | Op::GetFun
                    | Op::Call
                    | Op::CallCodes
                    | Op::AndOr1
                    | Op::AndOr2
                    | Op::MkClosure
                    | Op::Missing
                    | Op::BaseGuard
                    | Op::TopLoop
                    | Op::LoopResume => {
                        clobber_hit(st_clobbered, i.a);
                    }
                    Op::Resume => {
                        if i.a >= R_FIRST {
                            clobber_hit(st_clobbered, i.a);
                        }
                        if i.e != NO_CONST && i.c != 2 && i.c != 3 && i.b != NO_REG {
                            clobber_hit(st_clobbered, i.b);
                        }
                    }
                    Op::SpecialFn => {
                        if i.a != NO_REG {
                            clobber_hit(st_clobbered, i.a);
                        }
                    }
                    Op::Nop
                    | Op::Jmp
                    | Op::BackJmp
                    | Op::BrFalse
                    | Op::Return
                    | Op::Loop
                    | Op::LoopEnd
                    | Op::ForStep
                    | Op::PpCheck
                    | Op::PpRestore
                    | Op::SetVis
                    | Op::BreakJump
                    | Op::ErrorCall => {}
                }
                if clobbered_any {
                    signal_emitted = false;
                    has_fact = st_clobbered.iter().any(|&s| s != RegState::Any);
                }
            }

            // 2b. Propagate dynamic exits/re-entries into enclosing `Op::Loop`s
            // using `st_clobbered`.
            if nloops > 0 {
                let is_end_ret = matches!(i.op, Op::LoopEnd | Op::Ret);
                let is_brk = i.op == Op::BreakJump;
                let is_sig = !is_end_ret && !is_brk && !signal_emitted && may_signal_loop(i);
                if is_end_ret || is_brk || is_sig {
                    if is_sig {
                        signal_emitted = true;
                    }
                    for w in 0..words {
                        let mut bits = active[w];
                        while bits != 0 {
                            let tz = bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            let k = w * 64 + tz;
                            let lp = loops[k];
                            let lp_bid = block_id[lp] as usize;
                            let end = b.ins[lp].target();
                            let regs = b.ins[lp].a;
                            let lp_off = lp_bid * words;
                            let outer_depth = min_depth[lp_bid];
                            let body_depth = outer_depth.saturating_add(1);
                            if is_end_ret {
                                edge_loops.copy_from_slice(&in_loops[lp_off..lp_off + words]);
                                edge(
                                    end + 1,
                                    st_clobbered,
                                    edge_loops,
                                    outer_depth,
                                    in_st,
                                    in_loops,
                                    min_depth,
                                    in_work,
                                    work,
                                );
                            } else if is_brk {
                                if slots > 0 {
                                    st_clr.copy_from_slice(st_clobbered);
                                    clobber_from(st_clr, regs);
                                }
                                edge_loops.copy_from_slice(&in_loops[lp_off..lp_off + words]);
                                if i.g == 2 {
                                    edge(
                                        end + 1,
                                        st_clr,
                                        edge_loops,
                                        outer_depth,
                                        in_st,
                                        in_loops,
                                        min_depth,
                                        in_work,
                                        work,
                                    );
                                } else {
                                    edge_loops[w] |= 1u64 << tz;
                                    edge(
                                        lp + 1,
                                        st_clr,
                                        edge_loops,
                                        body_depth,
                                        in_st,
                                        in_loops,
                                        min_depth,
                                        in_work,
                                        work,
                                    );
                                }
                            } else {
                                if slots > 0 {
                                    st_clr.copy_from_slice(st_clobbered);
                                    clobber_from(st_clr, regs);
                                }
                                edge_loops.copy_from_slice(&in_loops[lp_off..lp_off + words]);
                                edge(
                                    end + 1,
                                    st_clr,
                                    edge_loops,
                                    outer_depth,
                                    in_st,
                                    in_loops,
                                    min_depth,
                                    in_work,
                                    work,
                                );
                                if slots > 0 {
                                    edge_loops[w] |= 1u64 << tz;
                                    edge(
                                        lp + 1,
                                        st_clr,
                                        edge_loops,
                                        body_depth,
                                        in_st,
                                        in_loops,
                                        min_depth,
                                        in_work,
                                        work,
                                    );
                                }
                            }
                        }
                    }
                }
            }

            // 3. Install new stateful register facts for normal execution.
            if slots > 0 {
                match i.op {
                    Op::ForPrep => {
                        for off in 0..FOR_STATE {
                            if let Some(idx) = slot_of(i.a + off as u16) {
                                st_clobbered[idx] = RegState::For { base: i.a, off: off as u8 };
                                has_fact = true;
                                signal_emitted = false;
                            }
                        }
                    }
                    Op::PpSave => {
                        if let Some(idx) = slot_of(i.a) {
                            st_clobbered[idx] = RegState::PpSaved;
                            has_fact = true;
                            signal_emitted = false;
                        }
                    }
                    Op::SetSrcref if i.g == 0 => {
                        if let Some(idx) = slot_of(i.a) {
                            st_clobbered[idx] = RegState::Srcref;
                            has_fact = true;
                            signal_emitted = false;
                        }
                    }
                    Op::Move => {
                        if let Some(dst) = slot_of(i.a) {
                            let next = match move_src {
                                Some(RegState::PpSaved) => RegState::PpSaved,
                                Some(RegState::Srcref) => RegState::Srcref,
                                _ => RegState::Any,
                            };
                            if st_clobbered[dst] != next {
                                st_clobbered[dst] = next;
                                signal_emitted = false;
                                if next != RegState::Any {
                                    has_fact = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            // 4. Propagate to normal CFG successors, or continue straight-line
            // within the same basic block.
            match i.op {
                Op::Ret | Op::Return | Op::LoopEnd | Op::BreakJump | Op::ErrorCall => break,
                Op::Jmp | Op::BackJmp => {
                    edge(i.target(), st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
                    break;
                }
                Op::Switch => {
                    let names = b.consts[i.c as usize - FIRST_CONST];
                    // SAFETY: checked NILSXP or non-ALTREP STRSXP above.
                    let nc = unsafe { if names.typ() == NILSXP { 0 } else { names.std_len() as usize } };
                    let end = at + 1 + nc + i.f as usize;
                    for j in at + 1..end {
                        edge(j, st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
                    }
                    break;
                }
                Op::Guard => {
                    // Jump-taken was already propagated before clobbering.
                    // Fallthrough: `i.a` gets `PpSaved` when non-zero.
                    if i.a != 0
                        && let Some(idx) = slot_of(i.a)
                    {
                        st_clobbered[idx] = RegState::PpSaved;
                    }
                    edge(at + 1, st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
                    break;
                }
                Op::Loop => {
                    // Enter loop body with this loop active. Exits to `end + 1`
                    // are propagated from `LoopEnd`/`Ret`/`BreakJump`/calls above.
                    edge_loops.copy_from_slice(active);
                    let k = loop_id[block_id[at] as usize] as usize;
                    edge_loops[k / 64] |= 1u64 << (k % 64);
                    edge(
                        at + 1,
                        st_clobbered,
                        edge_loops,
                        depth_here.saturating_add(1),
                        in_st,
                        in_loops,
                        min_depth,
                        in_work,
                        work,
                    );
                    break;
                }
                Op::BrFalse | Op::AndOr1 | Op::ForStep | Op::BaseGuard | Op::TopLoop | Op::StartSubset | Op::Resume => {
                    edge(i.target(), st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
                    edge(at + 1, st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
                    break;
                }
                Op::LoopResume => {
                    edge(i.target(), st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
                    edge(i.target() + 1, st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
                    edge(at + 1, st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
                    break;
                }
                _ => {
                    let next = at + 1;
                    if block_id[next] != u32::MAX {
                        edge(next, st_clobbered, active, depth_here, in_st, in_loops, min_depth, in_work, work);
                        break;
                    }
                    at = next;
                }
            }
        }
    }
    Ok(())
}

/// Bitset fast path for [`check_cfg_with`] when only `PpCheck` invariants
/// exist, there are no `Op::Loop`s, and `sc.tracked.len() <= 63`.
///
/// Each tracked register is 1 bit (`1` = `PpSaved`, `0` = `Any`) in a `u64`
/// (`u64::MAX` = unvisited). When `st == 0` (no `PpSaved` register is live),
/// clobbering is a no-op and skipped in one branch.
fn check_cfg_pp_fast(b: &Built, sc: &mut CfgScratchBuf, min_r: u16, max_r: u16) -> Result<(), Malformed> {
    use crate::compile::FOR_STATE;
    use crate::ir::{F_CLR_B, F_CLR_C, F_NAMES, NO_CONST, NO_REG, Op, R_FIRST, SPECIAL_INTERNAL};

    let n = b.ins.len();
    let tracked = &sc.tracked;
    let slots = tracked.len();
    let mask_of = |r: u16| -> u64 {
        if r < min_r || r > max_r {
            return 0;
        }
        let idx = if slots <= 8 { tracked.iter().position(|&t| t == r) } else { tracked.binary_search(&r).ok() };
        match idx {
            Some(i) => 1u64 << i,
            None => 0,
        }
    };

    const IN_WORK: u64 = 1u64 << 63;
    let in_st = &mut sc.in_st_bits;
    let work = &mut sc.work;
    in_st.clear();
    in_st.resize(n, u64::MAX);
    work.clear();
    in_st[0] = IN_WORK;
    work.push(0);

    #[inline(always)]
    fn push(to: usize, st: u64, in_st: &mut [u64], work: &mut Vec<usize>) {
        let raw = in_st[to];
        if raw == u64::MAX {
            in_st[to] = st | IN_WORK;
            work.push(to);
        } else {
            let cur = raw & !IN_WORK;
            let next = cur & st;
            if next != cur {
                if raw & IN_WORK == 0 {
                    in_st[to] = next | IN_WORK;
                    work.push(to);
                } else {
                    in_st[to] = next | IN_WORK;
                }
            }
        }
    }

    while let Some(mut at) = work.pop() {
        let mut st = in_st[at] & !IN_WORK;
        in_st[at] = st;
        loop {
            let i = &b.ins[at];
            if st == 0 {
                match i.op {
                    Op::PpCheck => {
                        return Err(Malformed { at, why: "PpCheck register not initialized by PpSave or Guard" });
                    }
                    Op::PpSave => st = mask_of(i.a),
                    Op::Guard => {
                        push(i.target(), 0, in_st, work);
                        if i.a != 0 {
                            st = mask_of(i.a);
                        }
                    }
                    Op::Ret | Op::Return | Op::LoopEnd | Op::BreakJump | Op::ErrorCall => break,
                    Op::Jmp | Op::BackJmp => {
                        push(i.target(), 0, in_st, work);
                        break;
                    }
                    Op::Switch => {
                        let names = b.consts[i.c as usize - FIRST_CONST];
                        // SAFETY: checked NILSXP or non-ALTREP STRSXP above.
                        let nc = unsafe { if names.typ() == NILSXP { 0 } else { names.std_len() as usize } };
                        let end = at + 1 + nc + i.f as usize;
                        for j in at + 1..end {
                            push(j, 0, in_st, work);
                        }
                        break;
                    }
                    Op::BrFalse
                    | Op::AndOr1
                    | Op::ForStep
                    | Op::BaseGuard
                    | Op::TopLoop
                    | Op::StartSubset
                    | Op::Resume => {
                        push(i.target(), 0, in_st, work);
                    }
                    Op::LoopResume => {
                        push(i.target(), 0, in_st, work);
                        push(i.target() + 1, 0, in_st, work);
                    }
                    _ => {}
                }
            } else {
                if i.op == Op::PpCheck && (st & mask_of(i.b)) == 0 {
                    return Err(Malformed { at, why: "PpCheck register not initialized by PpSave or Guard" });
                }
                if i.op == Op::Guard {
                    push(i.target(), st, in_st, work);
                }
                let move_saved = i.op == Op::Move && (st & mask_of(i.b)) != 0;
                if i.fl & F_CLR_B != 0 && i.b >= R_FIRST {
                    st &= !mask_of(i.b);
                }
                if i.fl & F_CLR_C != 0 && i.c >= R_FIRST {
                    st &= !mask_of(i.c);
                }
                if st != 0 {
                    let wmul = if i.fl & F_NAMES != 0 { 2 } else { 1 };
                    match i.op {
                        Op::ForPrep | Op::ForDone => {
                            for off in 0..FOR_STATE {
                                st &= !mask_of(i.a + off as u16);
                            }
                        }
                        Op::PpSave | Op::Move | Op::Clear => st &= !mask_of(i.a),
                        Op::SetSrcref => {
                            if i.g == 0 {
                                st &= !mask_of(i.a);
                            }
                        }
                        Op::ClearRange => {
                            if i.a <= max_r && i.b > min_r {
                                let lo = tracked.partition_point(|&r| r < i.a);
                                let hi = tracked.partition_point(|&r| r < i.b);
                                for idx in lo..hi {
                                    st &= !(1u64 << idx);
                                }
                            }
                        }
                        Op::Ret | Op::Switch => st &= !mask_of(i.b),
                        Op::StartSubset | Op::Dollar | Op::ComplexAssign | Op::BcAssign | Op::BcAssignTop => {
                            st &= !(mask_of(i.a) | mask_of(i.b));
                        }
                        Op::Arith | Op::Relop | Op::Logic => {
                            st &= !(mask_of(i.a) | mask_of(i.b) | mask_of(i.b + 1));
                        }
                        Op::Arith1 | Op::Not => {
                            st &= !(mask_of(i.a) | mask_of(i.b));
                        }
                        Op::DfltSubset => {
                            st &= !mask_of(i.a);
                            for off in 0..i.c as usize * wmul {
                                st &= !mask_of(i.b + off as u16);
                            }
                        }
                        Op::Math1 => {
                            st &= !mask_of(i.a);
                            for off in 0..i.c as usize {
                                st &= !mask_of(i.b + off as u16);
                            }
                        }
                        Op::CallBuiltin | Op::Internal => {
                            st &= !mask_of(i.a);
                            if i.c != SPECIAL_INTERNAL && i.c != u16::MAX {
                                for off in 0..i.c as usize * wmul {
                                    st &= !mask_of(i.b + off as u16);
                                }
                            }
                        }
                        Op::Guard => {
                            if i.a != 0 {
                                st &= !mask_of(i.a);
                            }
                        }
                        Op::LdConst
                        | Op::LdScalar
                        | Op::GetVar
                        | Op::GetDdVar
                        | Op::GetVarMissOk
                        | Op::SetVar
                        | Op::SetVar2
                        | Op::Quote
                        | Op::EvalConst
                        | Op::GetFun
                        | Op::Call
                        | Op::CallCodes
                        | Op::AndOr1
                        | Op::AndOr2
                        | Op::MkClosure
                        | Op::Missing
                        | Op::BaseGuard
                        | Op::TopLoop
                        | Op::LoopResume => {
                            st &= !mask_of(i.a);
                        }
                        Op::Resume => {
                            if i.a >= R_FIRST {
                                st &= !mask_of(i.a);
                            }
                            if i.e != NO_CONST && i.c != 2 && i.c != 3 && i.b != NO_REG {
                                st &= !mask_of(i.b);
                            }
                        }
                        Op::SpecialFn => {
                            if i.a != NO_REG {
                                st &= !mask_of(i.a);
                            }
                        }
                        Op::Nop
                        | Op::Jmp
                        | Op::BackJmp
                        | Op::BrFalse
                        | Op::Return
                        | Op::Loop
                        | Op::LoopEnd
                        | Op::ForStep
                        | Op::PpCheck
                        | Op::PpRestore
                        | Op::SetVis
                        | Op::BreakJump
                        | Op::ErrorCall => {}
                    }
                }
                if move_saved {
                    st |= mask_of(i.a);
                }
                match i.op {
                    Op::PpSave => st |= mask_of(i.a),
                    Op::Guard if i.a != 0 => st |= mask_of(i.a),
                    Op::Ret | Op::Return | Op::LoopEnd | Op::BreakJump | Op::ErrorCall => break,
                    Op::Jmp | Op::BackJmp => {
                        push(i.target(), st, in_st, work);
                        break;
                    }
                    Op::Switch => {
                        let names = b.consts[i.c as usize - FIRST_CONST];
                        // SAFETY: checked NILSXP or non-ALTREP STRSXP above.
                        let nc = unsafe { if names.typ() == NILSXP { 0 } else { names.std_len() as usize } };
                        let end = at + 1 + nc + i.f as usize;
                        for j in at + 1..end {
                            push(j, st, in_st, work);
                        }
                        break;
                    }
                    Op::BrFalse
                    | Op::AndOr1
                    | Op::ForStep
                    | Op::BaseGuard
                    | Op::TopLoop
                    | Op::StartSubset
                    | Op::Resume => {
                        push(i.target(), st, in_st, work);
                    }
                    Op::LoopResume => {
                        push(i.target(), st, in_st, work);
                        push(i.target() + 1, st, in_st, work);
                    }
                    _ => {}
                }
            }
            let next = at + 1;
            let raw = in_st[next];
            if raw == u64::MAX {
                in_st[next] = st;
            } else {
                let cur = raw & !IN_WORK;
                let merged = cur & st;
                if merged == cur {
                    break;
                }
                in_st[next] = merged | (raw & IN_WORK);
                st = merged;
            }
            at = next;
        }
    }
    Ok(())
}

/// A plain length-1 double, integer or logical with no attributes, its
/// payload inline: what `LdScalar` reads.
///
/// # Safety
/// `x` is live.
pub(crate) unsafe fn plain_scalar(x: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        matches!(x.typ(), REALSXP | INTSXP | LGLSXP)
            && !x.is_altrep()
            && !x.has_flag(flags::EXTDATA)
            && x.std_len() == 1
            && x.attrib_raw().typ() == NILSXP
    }
}

/// Allocate the code object of the verified code `v` for `source`, under
/// `&Cx`; with `formals`, a closure's, with the frame shape of its formals
/// and locals.
///
/// # Safety
/// `source`, `formals` and every constant are live objects of `cx`'s
/// isolate, reachable from roots (or immortal) for this call.
pub unsafe fn build(cx: &Cx, v: &Verified, source: Sexp, formals: Option<Sexp>) -> Result<Sexp, NeedGc> {
    let b = &v.0;
    let nil = cx.nil().sexp();
    let shape = match formals {
        // SAFETY: the caller's contract: a live pairlist of formals.
        Some(f) => unsafe { make_shape(cx, f, &b.locals)? },
        None => nil,
    };
    debug_assert!(b.ppk.is_empty() || b.ppk.len() == b.ins.len());
    let bytes = INS_OFFSET + b.ins.len() * size_of::<Ins>();
    let blob = cx.alloc_vector_raw(RAWSXP, bytes)?;
    let ppk = if b.ppk.is_empty() {
        nil
    } else {
        let t = cx.alloc_vector_raw(RAWSXP, b.ppk.len() * size_of::<i32>())?;
        // SAFETY: fresh plain data of that many bytes (16-aligned).
        unsafe { std::ptr::copy_nonoverlapping(b.ppk.as_ptr(), t.std_data() as *mut i32, b.ppk.len()) };
        t
    };
    let plans = if b.nsites > 0 {
        let p = cx.alloc_vector_raw(RAWSXP, b.nsites as usize * crate::args::PLAN_BYTES)?;
        // SAFETY: fresh plain data: every plan starts empty (stamp 0)
        unsafe { std::ptr::write_bytes(p.std_data(), 0, b.nsites as usize * crate::args::PLAN_BYTES) };
        p
    } else {
        nil
    };
    let code = cx.alloc_vector_raw(VECSXP, FIRST_CONST + b.consts.len())?;
    // the cells this code stands for (docs/g3.md §9.3): GNU R walks an AST
    // live, and reads a closure's formals at every call
    // SAFETY: the caller's contract: live objects of this isolate.
    unsafe {
        if b.profile == Profile::Eval {
            cx.mark_code_source(robigo_rtcore::Ref::from_sexp(source, cx), CodeSource::Ast);
        }
        if let Some(f) = formals {
            cx.mark_code_source(robigo_rtcore::Ref::from_sexp(f, cx), CodeSource::Formals);
        }
    }
    let has_backjmp = b.ins.iter().any(|i| i.op == crate::ir::Op::BackJmp);
    let hdr = Header {
        magic: MAGIC,
        profile: b.profile,
        inline: 0,
        inline_formals: 0,
        marks: if is_single_read(b) { crate::ir::MARK_SINGLE_READ } else { 0 }
            | if is_early_pure(b) { crate::ir::MARK_EARLY_PURE } else { 0 }
            | if has_backjmp { crate::ir::MARK_HAS_BACKJMP } else { 0 },
        nregs: b.nregs as u32,
        nins: b.ins.len() as u32,
        max_depth: b.max_depth as u32,
        nsites: b.nsites as u32,
        stamp: cx.next_code_stamp(),
    };
    // SAFETY: both are fresh: the blob has `bytes` bytes (16-aligned data),
    // the pool its elements; the elements are live objects (the caller's
    // contract), stored into a fresh VECSXP that counts no references, so
    // the stores neither count nor take the barrier.
    unsafe {
        code.set_flag(flags::NO_TRACKREFS, true);
        let p = blob.std_data();
        (p as *mut Header).write(hdr);
        let ins = p.add(INS_OFFSET) as *mut Ins;
        std::ptr::copy_nonoverlapping(b.ins.as_ptr(), ins, b.ins.len());
        index_slots(cx, ins, b.ins.len(), shape, |e| b.consts[e - FIRST_CONST]);
        if has_backjmp {
            // Assign each `Op::BackJmp` a static, immutable one-hot bit mask
            // (`1 << 0` .. `1 << 14`, saturating at `HOT_BIT_OVERFLOW = 0x8000`
            // for code with >15 loops) so `bc_tick_backjmp` tests
            // `(act.backjmp_hot() & i.c) != 0` with zero shifts and without
            // mutating instruction blobs after `build` (#1274).
            let mut loop_bit: u16 = 1;
            for k in 0..b.ins.len() {
                let i = &mut *ins.add(k);
                if i.op == crate::ir::Op::BackJmp {
                    i.c = loop_bit;
                    if loop_bit != crate::feedback::HOT_BIT_OVERFLOW {
                        loop_bit <<= 1;
                    }
                }
            }
        }
        code.set_elt(0, blob);
        code.set_elt(1, source);
        code.set_elt(FORMALS, formals.unwrap_or(nil));
        code.set_elt(SHAPE, shape);
        code.set_elt(PLANS, plans);
        code.set_elt(OTHER, nil);
        code.set_elt(IXSHAPE, shape);
        code.set_elt(PPK, ppk);
        for (i, &k) in b.consts.iter().enumerate() {
            code.set_elt(FIRST_CONST + i, k);
        }
    }
    Ok(code)
}

/// The instructions and constants of code object `code` as a [`Built`],
/// its frame indices undone (each `GetVar`'s, `SetVar`'s and `GetFun`'s
/// `f` 0, as the compile emits them before [`build`] writes them): the
/// routing witness's view of the code V2 kept ([`crate::witness`]). Its
/// `locals` are empty and `ppk` too.
///
/// # Safety
/// `code` is a live code object ([`build`]); the constants are read raw.
pub unsafe fn decode(code: Sexp) -> Built {
    // SAFETY: the caller's contract: element 0 the blob, its header and
    // instructions written by `build`, the pool after FIRST_CONST.
    unsafe {
        let v = View::of(code);
        let pool = code.inline_data() as *const Sexp;
        let hdr = &*((*pool).inline_data() as *const Header);
        let mut ins: Vec<Ins> = (0..v.nins).map(|k| v.at(k)).collect();
        for i in &mut ins {
            if matches!(i.op, crate::ir::Op::GetVar | crate::ir::Op::SetVar | crate::ir::Op::GetFun) {
                i.f = 0;
            }
        }
        let n = code.std_len() as usize;
        Built {
            ins,
            consts: (FIRST_CONST..n).map(|k| *pool.add(k)).collect(),
            nregs: hdr.nregs as u16,
            max_depth: hdr.max_depth as u16,
            profile: hdr.profile,
            locals: Vec::new(),
            nsites: hdr.nsites as u16,
            ppk: Vec::new(),
        }
    }
}

/// Write each `GetVar` and `SetVar` instruction's slot index (plus one)
/// into its `f`: the position of its symbol (`sym_of(e)`) in `shape`, or 0
/// when the symbol has no slot there (or `shape` is R_NilValue). The VM
/// reads and stores the slot directly when the frame is of this shape. A
/// `GetFun`'s `f` is 1 when `shape` holds symbols and not its name.
///
/// # Safety
/// `ins` points to `n` instructions; `shape` is R_NilValue or a live shape
/// (a VECSXP of symbols).
unsafe fn index_slots(cx: &Cx, ins: *mut Ins, n: usize, shape: Sexp, sym_of: impl Fn(usize) -> Sexp) {
    // SAFETY: the caller's contract.
    unsafe {
        let syms: &[Sexp] = if shape == cx.nil().sexp() {
            &[]
        } else {
            std::slice::from_raw_parts(shape.std_data() as *const Sexp, shape.std_len() as usize)
        };
        for k in 0..n {
            let i = &mut *ins.add(k);
            if matches!(i.op, crate::ir::Op::GetVar | crate::ir::Op::SetVar) {
                let sym = sym_of(i.e as usize);
                i.f = match syms.iter().position(|&s| s == sym) {
                    Some(at) if at < u16::MAX as usize => at as u16 + 1,
                    _ => 0,
                };
            } else if i.op == crate::ir::Op::GetFun {
                // 1: the shape lacks the name (the lookup may start in the
                // frame's enclosure, `Cx::fun_lookup_skip_raw`)
                let sym = sym_of(i.e as usize);
                i.f = u16::from(!syms.is_empty() && !syms.contains(&sym));
            }
        }
    }
}

/// Make the slot indices of `code`, code that is not a closure's (a
/// promise's or an argument's), those of `shape`: the shape of the frames
/// it runs in (the closure frame its expression belongs to). Its
/// `GetVar`/`SetVar` then read and store those frames' slots directly, and
/// its `GetFun`s pass over such a frame when it lacks the name, as a
/// closure's code does in its own frame; in a frame of another shape the
/// VM's one compare fails and the full lookup runs. Before `code` first
/// runs.
///
/// # Safety
/// `code` is a live code object of `cx`'s isolate that has not run, and
/// `shape` a live shape (a VECSXP of symbols) or R_NilValue.
pub unsafe fn set_index_shape(cx: &Cx, code: Sexp, shape: Sexp) {
    // SAFETY: the caller's contract; the blob's instructions are written in
    // place (plain data), the element stored into a VECSXP that counts no
    // references.
    unsafe {
        let blob = *(code.std_data() as *const Sexp);
        let nins = (*(blob.std_data() as *const Header)).nins as usize;
        index_slots(cx, blob.std_data().add(INS_OFFSET) as *mut Ins, nins, shape, |e| {
            *(code.std_data() as *const Sexp).add(e)
        });
        code.set_elt(IXSHAPE, shape);
    }
}

/// A copy of closure code object `code` for the formals `formals` (the
/// JIT cache's reuse of a body's code by a closure whose formals are other
/// objects, `R_cmpfun`): the same instructions and constants, a new stamp
/// (match plans key on it), empty match plans, and the frame shape of the
/// new formals followed by the code's locals.
///
/// # Safety
/// `code` is a live closure code object and `formals` a live pairlist of
/// symbol-tagged cells, both of `cx`'s isolate and reachable from roots.
pub unsafe fn reshape(cx: &Cx, code: Sexp, formals: Sexp) -> Result<Sexp, NeedGc> {
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract.
    unsafe {
        let el = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        let old_formals = el(code, FORMALS);
        let old_shape = el(code, SHAPE);
        let mut ftags = Vec::new();
        let mut f = old_formals;
        while f != nil {
            ftags.push(f.tag());
            f = f.cdr();
        }
        let locals: Vec<Sexp> =
            (0..old_shape.std_len() as usize).map(|i| el(old_shape, i)).filter(|s| !ftags.contains(s)).collect();
        let shape = make_shape(cx, formals, &locals)?;
        cx.mark_code_source(robigo_rtcore::Ref::from_sexp(formals, cx), CodeSource::Formals);
        copy_closure_code(cx, code, formals, shape, shape)
    }
}

/// A copy of closure code object `code` whose slot indices are for frames
/// of `shape`, a frame shape other than its own: the frame the call that
/// compiled it made for the closure's code before (R_CheckJIT in the call,
/// [`crate::jit::check_in_call`]), which the code then runs in. Its
/// `GetVar`/`SetVar` read and store that frame's slots directly, as
/// [`set_index_shape`] makes another code's, instead of every read taking
/// the full lookup. The same instructions, constants, formals and frame
/// shape, a new stamp, empty match plans; for that one call (the closure
/// keeps `code`, whose frames are made of its own shape).
///
/// # Safety
/// `code` is a live closure code object and `shape` a live shape (a VECSXP
/// of symbols), both of `cx`'s isolate and reachable from roots.
pub unsafe fn indexed_for(cx: &Cx, code: Sexp, shape: Sexp) -> Result<Sexp, NeedGc> {
    // SAFETY: the caller's contract.
    unsafe {
        let el = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        copy_closure_code(cx, code, el(code, FORMALS), el(code, SHAPE), shape)
    }
}

/// Whether closure code object `code` was made for frames of shape `shape`
/// (its own frame shape).
///
/// # Safety
/// `code` is a live closure code object.
pub unsafe fn has_shape(code: Sexp, shape: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe { *(code.std_data() as *const Sexp).add(SHAPE) == shape }
}

/// Make `shape`, the frame shape of the closure's other code (whose frame
/// a call may have made already), the frame shape of closure code object
/// `code`, which has not run: when `shape` has `code`'s formals first and
/// every symbol of `code`'s own shape (the `Eval` code's shape has
/// `*tmp*` too, where the AST binds it), `code`'s slot indices are made
/// `shape`'s ([`set_index_shape`]) and the frames of both codes are of one
/// shape, which the VM's reads compare by identity. Before its argument
/// codes are indexed for its shape (`index_codes`). False, and nothing
/// changed, otherwise.
///
/// # Safety
/// `code` is a live closure code object that has not run and `shape` a
/// live shape (a VECSXP of symbols), both of `cx`'s isolate.
pub unsafe fn adopt_shape(cx: &Cx, code: Sexp, shape: Sexp) -> bool {
    // SAFETY: the caller's contract: two VECSXPs of symbols, a pairlist of
    // formals; the elements stored into a VECSXP that counts no references.
    unsafe {
        let el = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        let own = el(code, SHAPE);
        if own == shape || el(code, IXSHAPE) != own {
            return own == shape;
        }
        let (n, m) = (own.std_len() as usize, shape.std_len() as usize);
        let mut nf = 0;
        let mut f = el(code, FORMALS);
        while f != cx.nil().sexp() {
            nf += 1;
            f = f.cdr();
        }
        let syms = |x: Sexp, k: usize| (0..k).map(move |i| el(x, i));
        if m < n || (0..nf).any(|i| el(own, i) != el(shape, i)) || syms(own, n).any(|s| !syms(shape, m).any(|t| t == s))
        {
            return false;
        }
        if m != n || (0..n).any(|i| el(own, i) != el(shape, i)) {
            set_index_shape(cx, code, shape);
        }
        code.set_elt(SHAPE, shape);
        code.set_elt(IXSHAPE, shape);
        true
    }
}

/// [`reshape`]'s and [`indexed_for`]'s copy of closure code object `code`:
/// its formals `formals`, frame shape `shape` and slot indices for frames of
/// `ixshape`.
///
/// # Safety
/// As for [`reshape`]; `shape` and `ixshape` live shapes.
unsafe fn copy_closure_code(cx: &Cx, code: Sexp, formals: Sexp, shape: Sexp, ixshape: Sexp) -> Result<Sexp, NeedGc> {
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract.
    unsafe {
        let el = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        let blob = el(code, 0);
        let bytes = blob.std_len() as usize;
        let nb = cx.alloc_vector_raw(RAWSXP, bytes)?;
        std::ptr::copy_nonoverlapping(el(code, 0).std_data(), nb.std_data(), bytes);
        (*(nb.std_data() as *mut Header)).stamp = cx.next_code_stamp();
        // the inline verdict (and its formal count) was the old formals':
        // the copy is judged again for its own (crate::inline; a fresh
        // header's 0). Also clear `MARK_NATIVE_READY`: `Engine::closures` is
        // keyed by stamp, so the new stamp has no compiled native entry yet.
        (*(nb.std_data() as *mut Header)).inline = 0;
        (*(nb.std_data() as *mut Header)).marks &=
            !(crate::ir::MARK_NATIVE_READY | crate::ir::MARK_OPT_READY | crate::ir::MARK_TIER1_REJECT);
        // the slot indices are the old shape's: index them for the new one
        let nins = (*(nb.std_data() as *const Header)).nins as usize;
        index_slots(cx, nb.std_data().add(INS_OFFSET) as *mut Ins, nins, ixshape, |e| el(code, e));
        let plans = el(code, PLANS);
        let np = if plans.typ() == RAWSXP {
            let n = plans.std_len() as usize;
            let p = cx.alloc_vector_raw(RAWSXP, n)?;
            std::ptr::write_bytes(p.std_data(), 0, n);
            p
        } else {
            nil
        };
        let len = code.std_len() as usize;
        let c = cx.alloc_vector_raw(VECSXP, len)?;
        c.set_flag(flags::NO_TRACKREFS, true);
        for i in 0..len {
            let v = match i {
                0 => nb,
                FORMALS => formals,
                SHAPE => shape,
                IXSHAPE => ixshape,
                PLANS => np,
                OTHER => nil,
                _ => el(code, i),
            };
            c.set_elt(i, v);
        }
        Ok(c)
    }
}

/// Whether verified code is one variable read and its return:
/// `[GetVar a=R_FIRST, Ret b=R_FIRST]` of the `Bc` profile, the read's only
/// flag `F_VIS` and the return's none, its visibility untouched (`g` 0).
/// The translation of a byte-code promise of a plain symbol.
fn is_single_read(b: &Built) -> bool {
    use crate::ir::{F_VIS, Op, R_FIRST};
    matches!(&b.ins[..], [r, t]
        if b.profile == Profile::Bc
            && r.op == Op::GetVar && r.a == R_FIRST && r.fl & !F_VIS == 0
            && t.op == Op::Ret && t.b == R_FIRST && t.fl == 0 && t.g == 0)
}

/// The read of a live code object marked [`Header::single_read`]: its one
/// instruction, or None for any other code. Read from the header directly,
/// not through [`View`] (`vm::run` reads that, and stays as it is).
///
/// # Safety
/// `code` is a live code object ([`build`]).
#[inline]
pub unsafe fn single_read(code: Sexp) -> Option<Ins> {
    // SAFETY: the caller's contract: element 0 is the blob, its header
    // written by `build`, its first instruction after it.
    unsafe {
        let blob = *(code.inline_data() as *const Sexp);
        let p = blob.inline_data();
        let hdr = &*(p as *const Header);
        debug_assert_eq!(hdr.magic, MAGIC);
        (hdr.marks & crate::ir::MARK_SINGLE_READ != 0).then(|| *(p.add(INS_OFFSET) as *const Ins))
    }
}

/// Whether verified code is all `crate::early`'s evaluator runs: the `Bc`
/// profile, at most its registers, every instruction a constant load, a
/// variable read of no `..N`, arithmetic, a clear, or a visible `Ret`, none
/// with a tick or depth step (`early::run`'s checks, made once here).
fn is_early_pure(b: &Built) -> bool {
    use crate::ir::{F_DEPTH, F_TICK, Op};
    b.profile == Profile::Bc
        && usize::from(b.nregs) <= crate::early::MAX_REGS
        && b.ins.iter().all(|i| {
            i.fl & (F_TICK | F_DEPTH) == 0
                && match i.op {
                    Op::LdConst | Op::LdScalar | Op::GetVar | Op::Arith | Op::Arith1 => true,
                    Op::Clear | Op::ClearRange | Op::Nop => true,
                    Op::Ret => i.g != 2,
                    _ => false,
                }
        })
}

/// Whether a live code object is marked [`crate::ir::MARK_EARLY_PURE`].
/// Read from the header directly, as [`single_read`].
///
/// # Safety
/// `code` is a live code object ([`build`]).
#[inline]
pub unsafe fn early_pure(code: Sexp) -> bool {
    // SAFETY: the caller's contract: element 0 is the blob, its header
    // written by `build`.
    unsafe {
        let blob = *(code.inline_data() as *const Sexp);
        let hdr = &*(blob.inline_data() as *const Header);
        debug_assert_eq!(hdr.magic, MAGIC);
        hdr.marks & crate::ir::MARK_EARLY_PURE != 0
    }
}

/// The raw view of a live code object, valid until the next safepoint.
#[derive(Clone, Copy)]
pub struct View {
    pub ins: *const Ins,
    /// The shape the slot indices are for: a closure's frame shape, the
    /// shape of the frames other code runs in ([`set_index_shape`]), or
    /// R_NilValue.
    pub shape: Sexp,
    pub consts: *const Sexp,
    pub nregs: usize,
    pub nins: usize,
    pub stamp: u64,
    pub profile: Profile,
    pub has_backjmp: bool,
}

impl View {
    /// The view of `code`.
    ///
    /// # Safety
    /// `code` is a live code object ([`build`]).
    #[inline(always)]
    pub unsafe fn of(code: Sexp) -> View {
        // SAFETY: the caller's contract: element 0 is the blob, written by
        // `build` from valid instructions, and nothing writes it after.
        unsafe {
            // (a code object and its blob keep their payloads inline:
            // `build` allocates them)
            let consts = code.inline_data() as *const Sexp;
            let blob = *consts;
            let p = blob.inline_data();
            let hdr = &*(p as *const Header);
            debug_assert_eq!(hdr.magic, MAGIC);
            View {
                ins: p.add(INS_OFFSET) as *const Ins,
                shape: *consts.add(IXSHAPE),
                consts,
                nregs: hdr.nregs as usize,
                nins: hdr.nins as usize,
                stamp: hdr.stamp,
                profile: hdr.profile,
                has_backjmp: hdr.marks & crate::ir::MARK_HAS_BACKJMP != 0,
            }
        }
    }

    /// Instruction `pc`.
    ///
    /// # Safety
    /// `pc` is below `nins`, and the code object is still live and unmoved.
    #[inline(always)]
    pub unsafe fn at(&self, pc: usize) -> Ins {
        debug_assert!(pc < self.nins);
        // SAFETY: the caller's contract.
        unsafe { *self.ins.add(pc) }
    }

    /// Instruction `pc` if the code has one there.
    ///
    /// # Safety
    /// The code object is still live and unmoved.
    #[inline(always)]
    pub unsafe fn ins_at(&self, pc: usize) -> Option<&Ins> {
        // SAFETY: the caller's contract; `pc` is below `nins`.
        (pc < self.nins).then(|| unsafe { &*self.ins.add(pc) })
    }

    /// Constant `k` of the pool.
    ///
    /// # Safety
    /// As for [`View::at`]; `k` is a pool index the compiler wrote.
    #[inline(always)]
    pub unsafe fn k(&self, k: u16) -> Sexp {
        // SAFETY: the caller's contract.
        unsafe { *self.consts.add(k as usize) }
    }

    /// `Eval` code's protect offset of instruction `pc`: GNU R's
    /// evaluator protections minus `R_EvalDepth` where it calls out, less
    /// the activation's at its root ([`crate::vm::Act::e0`];
    /// `robigo_rtcore`'s ppacct).
    ///
    /// # Safety
    /// As for [`View::at`], and the code is `Eval` code.
    #[inline(always)]
    pub unsafe fn ppk(&self, pc: usize) -> i32 {
        debug_assert!(pc < self.nins && self.profile == Profile::Eval);
        // SAFETY: the caller's contract: `build` made the element, one per
        // instruction (a code object's elements are fixed).
        unsafe { *((*self.consts.add(PPK)).std_data() as *const i32).add(pc) }
    }
}

/// Whether `x` (the 4th word of an expression or closure) is a code object
/// of `profile` that still stands for what GNU R runs: code for GNU R's
/// AST is stale once a cell of its source was written
/// (`Cx::code_is_current`, docs/g3.md §9.3).
///
/// # Safety
/// `x` is live (or R_NilValue).
#[inline(always)]
pub unsafe fn is_code(cx: &Cx, x: Sexp, profile: Profile) -> bool {
    // SAFETY: the caller's contract.
    unsafe { is_code_object(x, profile) && cx.code_is_current(stamp(x), profile == Profile::Eval, false) }
}

/// Whether `x` is a code object of `profile`, current or not.
///
/// # Safety
/// `x` is live (or R_NilValue).
#[inline(always)]
unsafe fn is_code_object(x: Sexp, profile: Profile) -> bool {
    // SAFETY: the caller's contract; only `build` makes NO_TRACKREFS
    // VECSXPs that hang off a node's 4th word.
    unsafe {
        x.typ() == VECSXP && x.has_flag(flags::NO_TRACKREFS) && x.std_len() >= FIRST_CONST as isize && {
            // (`build`'s objects keep their payloads inline)
            let blob = *(x.inline_data() as *const Sexp);
            blob.typ() == RAWSXP && {
                let hdr = &*(blob.inline_data() as *const Header);
                hdr.magic == MAGIC && hdr.profile == profile
            }
        }
    }
}

/// The code of `profile` that `x` (a call's 4th word: R_NilValue or a code
/// object) holds: itself, or the code of the other profile it carries. A
/// call evaluated by both the AST and byte code (an argument's expression
/// once its function is compiled) keeps both, so neither replaces the
/// other's decisions.
///
/// # Safety
/// `x` is live (or R_NilValue).
#[inline(always)]
pub unsafe fn cached(cx: &Cx, x: Sexp, profile: Profile) -> Option<Sexp> {
    // SAFETY: the caller's contract; a code object's elements are live.
    unsafe {
        if is_code_object(x, profile) {
            return cx.code_is_current(stamp(x), profile == Profile::Eval, false).then_some(x);
        }
        if is_code_object(x, other(profile)) {
            let o = *(x.std_data() as *const Sexp).add(OTHER);
            if is_code(cx, o, profile) {
                return Some(o);
            }
        }
        None
    }
}

/// Keep `code` (of its profile) in the 4th word of the call `e`, beside the
/// other profile's code it holds ([`cached`]).
///
/// # Safety
/// `e` is a live call and `code` a live code object of the same heap.
pub unsafe fn cache_on(e: Sexp, code: Sexp) {
    // SAFETY: the caller's contract; traced words, stores with the barrier.
    unsafe {
        let p = View::of(code).profile;
        let x = e.aux();
        if is_code_object(x, other(p)) {
            x.set_elt(OTHER, code);
        } else {
            if is_code_object(x, p) {
                // a stale code object of this profile: the other profile's
                // code it holds stays
                code.set_elt(OTHER, *(x.std_data() as *const Sexp).add(OTHER));
            }
            e.set_aux(code);
        }
    }
}

fn other(p: Profile) -> Profile {
    match p {
        Profile::Eval => Profile::Bc,
        Profile::Bc => Profile::Eval,
    }
}

/// A closure's frame shape: its formals' symbols, then `locals` not among
/// them (N1b's `new_shape`).
///
/// # Safety
/// `formals` is a live pairlist whose tags are symbols; `locals` live
/// symbols.
pub(crate) unsafe fn make_shape(cx: &Cx, formals: Sexp, locals: &[Sexp]) -> Result<Sexp, NeedGc> {
    let nil = cx.nil().sexp();
    let mut syms: Vec<robigo_rtcore::Sym<'_>> = Vec::new();
    let mut f = formals;
    // SAFETY: the caller's contract; symbols are immortal.
    unsafe {
        while f != nil {
            let s = robigo_rtcore::Ref::from_sexp(f.tag(), cx).as_sym().expect("robigo: a formal that is not a symbol");
            if !syms.contains(&s) {
                syms.push(s);
            }
            f = f.cdr();
        }
        for &l in locals {
            let s = robigo_rtcore::Ref::from_sexp(l, cx).as_sym().expect("robigo: a local that is not a symbol");
            if !syms.contains(&s) {
                syms.push(s);
            }
        }
    }
    Ok(cx.new_shape(&syms)?.sexp())
}

/// Whether `x` is a closure's code object of `profile` compiled for the
/// formals `formals` (the same pairlist object), current: no cell of any
/// closure's formals was written since ([`is_code`]'s rule for the AST
/// too).
///
/// # Safety
/// `x` is live (or R_NilValue).
#[inline(always)]
pub unsafe fn is_closure_code(cx: &Cx, x: Sexp, profile: Profile, formals: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        is_code_object(x, profile) && cx.code_is_current(stamp(x), profile == Profile::Eval, true) && {
            let el = x.inline_data() as *const Sexp;
            let shape = *el.add(SHAPE);
            *el.add(FORMALS) == formals && shape != Sexp::NULL && shape.typ() == VECSXP
        }
    }
}

/// Whether `x` is a closure's byte code for `formals` that a write into a
/// closure's formals made stale, and nothing else: GNU R keeps such byte
/// code (its body), and reads the formals at the call, so [`reshape`]
/// makes the code for them again with the same instructions.
///
/// # Safety
/// `x` is live (or R_NilValue).
pub unsafe fn formals_stale_bc(cx: &Cx, x: Sexp, formals: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        is_code_object(x, Profile::Bc) && !cx.code_is_current(stamp(x), false, true) && {
            // (`build`'s objects keep their payloads inline)
            let el = x.inline_data() as *const Sexp;
            let shape = *el.add(SHAPE);
            *el.add(FORMALS) == formals && shape != Sexp::NULL && shape.typ() == VECSXP
        }
    }
}

/// Whether the code object `x`, of a closure with formals `formals`, is
/// still current: [`is_closure_code`]'s checks that change after the code
/// was judged once (its stamp's currency, the formals it was made for), for
/// a site that remembers which code it judged ([`stamp`]; stamps are never
/// reused).
///
/// # Safety
/// `x` is a live code object of the byte-code profile.
#[inline(always)]
pub unsafe fn is_still_closure_code(cx: &Cx, x: Sexp, formals: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe { cx.code_is_current(stamp(x), false, true) && *(x.inline_data() as *const Sexp).add(FORMALS) == formals }
}

/// A closure's code object's frame shape.
///
/// # Safety
/// `code` is a live closure code object ([`is_closure_code`]).
#[inline(always)]
pub unsafe fn shape(code: Sexp) -> Sexp {
    // SAFETY: the caller's contract.
    unsafe { *(code.inline_data() as *const Sexp).add(SHAPE) }
}

/// A code object's stamp ([`Header::stamp`]).
///
/// # Safety
/// `code` is a live code object.
#[inline(always)]
pub unsafe fn stamp(code: Sexp) -> u64 {
    // SAFETY: the caller's contract: element 0 is the blob with its header.
    unsafe { (*((*(code.inline_data() as *const Sexp)).inline_data() as *const Header)).stamp }
}

/// Call site `site`'s match-plan bytes in `code`, or None if it has none.
///
/// # Safety
/// `code` is a live code object; the pointer is valid until the next
/// safepoint (the RAWSXP may move then).
#[inline(always)]
pub unsafe fn plan_bytes(code: Sexp, site: u16) -> Option<*mut u8> {
    // SAFETY: the caller's contract.
    unsafe {
        let plans = *(code.std_data() as *const Sexp).add(PLANS);
        if plans.typ() != RAWSXP {
            return None;
        }
        let at = site as usize * crate::args::PLAN_BYTES;
        if at + crate::args::PLAN_BYTES > plans.std_len() as usize {
            return None;
        }
        Some(plans.std_data().add(at))
    }
}

/// Identity and FNV-1a 64-bit hash of a closure's cached `Code` instruction
/// bytes (`[Ins]`), returned by [`closure_ins_checksum`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InsChecksum {
    /// The code object's monotonic stamp (`Header::stamp`).
    pub stamp: u64,
    /// FNV-1a 64-bit hash of the `[Ins]` bytes after `INS_OFFSET`.
    pub hash: u64,
}

/// FNV-1a 64-bit checksum of a closure's cached `Code` instruction bytes
/// (`[Ins]`), paired with the code object's stamp, or `None` if `fun` is not a
/// closure with cached code. Used to verify that instruction blobs remain
/// strictly immutable after [`build`] (`#1274`).
#[doc(hidden)]
pub fn closure_ins_checksum(cx: &Cx, fun: robigo_rtcore::Root<'_>) -> Option<InsChecksum> {
    let s = fun.bind(cx).sexp();
    // SAFETY: `s` is a live rooted object of `cx`'s heap.
    let code = unsafe {
        if s.typ() != CLOSXP {
            return None;
        }
        let aux = s.aux();
        if is_code_object(aux, Profile::Bc) || is_code_object(aux, Profile::Eval) {
            aux
        } else {
            return None;
        }
    };
    // SAFETY: `code` is a live code object verified by `is_code_object` above.
    let v = unsafe { View::of(code) };
    let nbytes = v.nins * size_of::<Ins>();
    // SAFETY: `v.ins` points to `v.nins` initialized `Ins` values (`#[repr(C)]`,
    // no padding bytes) inside `code`'s live blob.
    let bytes = unsafe { std::slice::from_raw_parts(v.ins as *const u8, nbytes) };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    Some(InsChecksum { stamp: v.stamp, hash: h })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Op, R_FIRST};

    fn built(ins: Vec<Ins>, nregs: u16, nsites: u16) -> Built {
        Built {
            ins,
            consts: Vec::new(),
            nregs,
            max_depth: 0,
            profile: Profile::Bc,
            locals: Vec::new(),
            nsites,
            ppk: Vec::new(),
        }
    }

    fn ins(op: Op, a: u16, b: u16, c: u16) -> Ins {
        let mut i = Ins::new(op);
        i.a = a;
        i.b = b;
        i.c = c;
        i
    }

    fn why(b: Built) -> Option<&'static str> {
        // SAFETY: test Built objects use empty const pools or immortal placeholders.
        unsafe { Verified::new(b) }.err().map(|m| m.why)
    }

    #[test]
    fn well_formed_code_passes() {
        let r = R_FIRST;
        let code = vec![ins(Op::Move, r, r + 1, 0), ins(Op::Ret, 0, r, 0)];
        assert_eq!(why(built(code, r + 2, 0)), None);
    }

    #[test]
    fn the_verifier_refuses_what_the_vm_would_misread() {
        let r = R_FIRST;
        let ret = ins(Op::Ret, 0, r, 0);
        // the fixed registers, a register past the frame, a pool index past
        // the pool, a call site past the sites, a jump past the code
        assert!(why(built(vec![ret], r - 1, 0)).is_some());
        assert!(why(built(vec![ins(Op::Move, r + 5, r, 0), ret], r + 1, 0)).is_some());
        let mut ld = ins(Op::LdConst, r, 0, 0);
        ld.e = FIRST_CONST as u16;
        assert!(why(built(vec![ld, ret], r + 1, 0)).is_some());
        assert!(why(built(vec![ins(Op::Call, r, r, 1), ret], r + 1, 1)).is_some());
        let mut j = Ins::new(Op::Jmp);
        j.set_target(7);
        assert!(why(built(vec![j], r, 0)).is_some());
        // a builtin's argument window past the frame, names doubling it
        let mut cb = ins(Op::CallBuiltin, r, r, 2);
        cb.fl = crate::ir::F_NAMES;
        assert!(why(built(vec![cb, ret], r + 3, 0)).is_some());
        // code that runs off its end
        assert_eq!(why(built(vec![ins(Op::Move, r, r, 0)], r + 1, 0)), Some("the code can run off its end"));
        // a loop region whose end is the last instruction: nothing to go on
        // to
        let mut lp = Ins::new(Op::Loop);
        lp.a = r;
        lp.set_target(1);
        assert!(why(built(vec![lp, Ins::new(Op::LoopEnd)], r + 1, 0)).is_some());
    }

    #[test]
    fn the_verifier_enforces_cfg_and_fixed_register_invariants() {
        let r = R_FIRST;
        let ret = ins(Op::Ret, 0, r, 0);

        // Writing to fixed registers (R_ENV = 0, R_CODE = 1) is refused.
        assert_eq!(why(built(vec![ins(Op::Move, 0, r, 0), ret], r + 1, 0)), Some("an operand out of range"));
        assert_eq!(why(built(vec![ins(Op::Clear, 1, 0, 0), ret], r + 1, 0)), Some("an operand out of range"));
        assert_eq!(why(built(vec![ins(Op::ClearRange, 0, r + 1, 0), ret], r + 1, 0)), Some("an operand out of range"));

        // ForDone without a full FOR_STATE window is refused.
        assert_eq!(why(built(vec![ins(Op::ForDone, r, 0, 0), ret], r + 2, 0)), Some("an operand out of range"));

        // ForDone without dominating ForPrep is refused by CFG check.
        assert_eq!(
            why(built(vec![ins(Op::ForDone, r, 0, 0), ret], r + crate::compile::FOR_STATE as u16, 0)),
            Some("for-loop state register not initialized by ForPrep")
        );

        // SetSrcref restore (g == 2) without dominating save (g == 0) is refused.
        let mut restore = Ins::new(Op::SetSrcref);
        restore.b = r;
        restore.g = 2;
        assert_eq!(
            why(built(vec![restore, ret], r + 1, 0)),
            Some("SetSrcref restore register not initialized by SetSrcref save")
        );
        let mut save = Ins::new(Op::SetSrcref);
        save.a = r;
        save.g = 0;
        assert_eq!(why(built(vec![save, restore, ret], r + 1, 0)), None);

        // Op::Loop whose target is not a forward LoopEnd is refused.
        let mut bad_lp = Ins::new(Op::Loop);
        bad_lp.a = r;
        bad_lp.set_target(1);
        assert_eq!(why(built(vec![bad_lp, Ins::new(Op::Nop), ret], r + 1, 0)), Some("an operand out of range"));

        // Clobbering a pre-loop stateful register (`< Op::Loop.a`) inside the loop
        // body must invalidate it at `end + 1` on LoopEnd, BreakJump, and Ret.
        let mut lp = Ins::new(Op::Loop);
        lp.a = r + 1;
        lp.set_target(3);
        let clr = ins(Op::Clear, r, 0, 0);
        assert_eq!(
            why(built(vec![save, lp, clr, Ins::new(Op::LoopEnd), restore, ret], r + 2, 0)),
            Some("SetSrcref restore register not initialized by SetSrcref save")
        );
        let mut brk = Ins::new(Op::BreakJump);
        brk.g = 2;
        lp.set_target(4);
        assert_eq!(
            why(built(vec![save, lp, clr, brk, Ins::new(Op::LoopEnd), restore, ret], r + 2, 0)),
            Some("SetSrcref restore register not initialized by SetSrcref save")
        );
        lp.set_target(4);
        assert_eq!(
            why(built(vec![save, lp, clr, ret, Ins::new(Op::LoopEnd), restore, ret], r + 2, 0)),
            Some("SetSrcref restore register not initialized by SetSrcref save")
        );

        // Ret inside a Loop clears its `b` register before resuming at `end + 1`.
        lp.set_target(3);
        assert_eq!(
            why(built(vec![save, lp, ret, Ins::new(Op::LoopEnd), restore, ret], r + 2, 0)),
            Some("SetSrcref restore register not initialized by SetSrcref save")
        );

        // LoopEnd outside any enclosing Loop (both bare and reachable via jump
        // from after the loop exits) is refused.
        assert_eq!(why(built(vec![Ins::new(Op::LoopEnd)], r + 1, 0)), Some("LoopEnd outside any Loop"));
        let mut lp2 = Ins::new(Op::Loop);
        lp2.a = r;
        lp2.set_target(2);
        let mut bj = Ins::new(Op::BackJmp);
        bj.set_target(2);
        assert_eq!(
            why(built(vec![lp2, Ins::new(Op::Nop), Ins::new(Op::LoopEnd), bj, ret], r + 1, 0)),
            Some("LoopEnd outside any Loop")
        );
        // Nested Loop L2 reached first from inside L1 and later from top level
        // must propagate the drop in nesting depth past L2's LoopEnd to pc 7.
        let mut br = Ins::new(Op::Resume);
        br.a = r;
        br.e = crate::ir::NO_CONST;
        br.set_target(11);
        let mut l1 = Ins::new(Op::Loop);
        l1.a = r;
        l1.set_target(9);
        let mut j4 = Ins::new(Op::Jmp);
        j4.set_target(4);
        let mut l2 = Ins::new(Op::Loop);
        l2.a = r;
        l2.set_target(6);
        assert_eq!(
            why(built(
                vec![
                    br,
                    l1,
                    j4,
                    Ins::new(Op::Nop),
                    l2,
                    Ins::new(Op::Nop),
                    Ins::new(Op::LoopEnd),
                    Ins::new(Op::LoopEnd),
                    ret,
                    Ins::new(Op::LoopEnd),
                    ret,
                    j4,
                ],
                r + 1,
                0,
            )),
            Some("LoopEnd outside any Loop")
        );
        // Same as above, but pc 2 jumps directly into L2's body (pc 5) at
        // depth 1 so lowering L2's outer depth from 1 to 0 does not change
        // pc 5's own min_depth; the loop-metadata re-queue must still re-visit
        // pc 6 and propagate depth 0 to pc 7.
        let mut br5 = Ins::new(Op::Resume);
        br5.a = r;
        br5.e = crate::ir::NO_CONST;
        br5.set_target(5);
        assert_eq!(
            why(built(
                vec![
                    br,
                    l1,
                    br5,
                    j4,
                    l2,
                    Ins::new(Op::Nop),
                    Ins::new(Op::LoopEnd),
                    Ins::new(Op::LoopEnd),
                    ret,
                    Ins::new(Op::LoopEnd),
                    ret,
                    j4,
                ],
                r + 1,
                0,
            )),
            Some("LoopEnd outside any Loop")
        );

        // Op::BrFalse inside Op::Loop can raise (via as_logical_no_na) and a
        // calling handler can signal BREAK to the loop's end + 1, clobbering
        // registers >= loop.a (such as a saved srcref register).
        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let nil = iso.cx().nil().sexp();
        let mut lp_br = Ins::new(Op::Loop);
        lp_br.a = r + 1;
        lp_br.set_target(3);
        let mut save_br = Ins::new(Op::SetSrcref);
        save_br.a = r + 1;
        save_br.g = 0;
        let mut brf = Ins::new(Op::BrFalse);
        brf.b = r;
        brf.e = FIRST_CONST as u16;
        brf.set_target(3);
        let mut rest_br = Ins::new(Op::SetSrcref);
        rest_br.b = r + 1;
        rest_br.g = 2;
        let mut b_brf = built(vec![lp_br, save_br, brf, Ins::new(Op::LoopEnd), rest_br, ret], r + 2, 0);
        b_brf.consts.push(nil);
        assert_eq!(why(b_brf), Some("SetSrcref restore register not initialized by SetSrcref save"));

        // Op::LoopResume targeting fixed register R_ENV (0) is refused.
        let mut lr = Ins::new(Op::LoopResume);
        lr.a = 0;
        lr.c = crate::ir::NO_CONST;
        lr.e = FIRST_CONST as u16;
        lr.set_target(0);
        assert_eq!(why(built(vec![lr, ret], r + 1, 1)), Some("an operand out of range"));
    }
}
