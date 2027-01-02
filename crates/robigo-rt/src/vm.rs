//! The VM: one loop over a code object's instructions, its registers in the
//! value stack (docs/g3.md §9.2).
//!
//! An activation ([`Act`]) is one run of one code object: the body of a
//! closure call, a promise's code, an expression `eval`uated. Its registers
//! are slots of a root scope it opens ([`robigo_rtcore::Scope::frame`]), so
//! everything it holds is a precise root, and nothing in a Rust local
//! survives a safepoint: after every instruction that may collect, the loop
//! reloads its view of the code object from the code register (the
//! contract of docs/g3.md §3 that lets a moving collector run, and that
//! deopt needs).
//!
//! Closure calls recurse in Rust (`call.rs`): a call's context record lives
//! in that Rust frame (C2's model), and the perf-vm ledger measured a
//! non-recursive VM call as no faster (`docs/ledger/perf-vm.md`, "VM-to-VM
//! calls").
#![allow(unsafe_code)]

use crate::code::View;
use crate::ir::*;
use crate::native_jit::Tier as _;
use crate::ops::{self, Num};

use robigo_heap::types::*;
use robigo_heap::{NeedGc, Safepoint, Sexp};
use robigo_rtbuiltins::kernel::relop::{EQOP, NEOP};
use robigo_rtcore::{Cx, Lgl, Out, RResult, Ref, Root, Slot, Tag, ctxt};
use std::ptr::NonNull;

/// # Safety invariant
/// `base` points to `nregs` (at least [`R_FIRST`]) value-stack slots of this
/// isolate that stay live as long as the activation, and the code it runs
/// names no register at or past `nregs` ([`Act::new`]'s contract). The
/// compiler keeps that today; #738's verifier (C1, V3) is to prove it.
pub struct Act {
    base: NonNull<Slot>,
    nregs: u32,
    /// `old + 1` once this activation has linked its callers (`0` while
    /// unlinked); plain `u32` (not `Cell`, keeping `Act` `Freeze` so `&Act`
    /// stays `noalias readonly`) in the padding after `nregs`.
    caller_links: u32,
    /// Where the value goes: an empty object slot of the caller.
    out: NonNull<Slot>,
    /// `R_EvalDepth` when the activation began: an evaluation point of depth
    /// `d` runs at `depth + d`.
    depth: i32,
    body: bool,
    unboxed: bool,
    left_unboxed: bool,
    /// `Eval` code: GNU R's evaluator protections at the root's `eval`
    /// minus `depth` (robigo_rtcore's ppacct): an instruction calling out
    /// sets the excess to this plus its offset ([`View::ppk`]).
    e0: i32,
    /// `Bc` code: per-activation back-edge mask cached for [`Op::BackJmp`]'s
    /// fast path (`1023` once every loop in this code object is hot or
    /// rejected, else `Cx::native_loop_mask()`).
    backjmp_mask: u16,
    /// `Bc` code: one-hot bitset of compiled hot loops (matching `Op::BackJmp`'s
    /// immutable pre-shifted `Ins::c` bit mask).
    backjmp_hot: u16,
}

const _: () = assert!(size_of::<Act>() <= 40);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Ret,
    RegionEnd,
    Return,
    /// At a back-edge of an `Eval` loop, to be looked at
    /// ([`crate::eval_tier::back_edge`]). Only the loop's own region run sees
    /// it (`call.rs`'s `loop_context`): `Eval` code's loops all have one, and
    /// [`exec_from_pc`] resumes inside a loop in byte code only.
    BackEdge,
}

impl Act {
    /// # Safety
    /// `base` points to `nregs` (at least [`R_FIRST`]) value-stack slots of
    /// this isolate, live and initialized for as long as the activation is
    /// used; the code run on it names no register at or past `nregs`; `out`
    /// is an empty value-stack slot of this isolate that stays live.
    #[inline(always)]
    unsafe fn new(
        base: NonNull<Slot>,
        nregs: usize,
        out: NonNull<Slot>,
        depth: i32,
        body: bool,
        unboxed: bool,
        e0: i32,
    ) -> Act {
        debug_assert!(
            nregs >= R_FIRST as usize && nregs <= u32::MAX as usize,
            "robigo: an activation of {nregs} registers"
        );
        Act {
            base,
            nregs: nregs as u32,
            caller_links: 0,
            out,
            depth,
            body,
            unboxed,
            left_unboxed: false,
            e0,
            backjmp_mask: 0,
            backjmp_hot: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn depth(&self) -> i32 {
        self.depth
    }

    #[inline]
    pub(crate) fn protect_callers(&mut self, cx: &Cx) {
        if self.caller_links == 0 {
            let old = crate::links::commit_callers(cx, self);
            debug_assert!(old < u32::MAX as usize, "robigo: value stack depth {old} overflows u32 mark");
            self.caller_links = old as u32 + 1;
        }
    }

    /// R: eval.c:restore_bcEval_globals. Run on both normal and nonlocal
    /// exits, while the frame and every suspended caller are still live.
    #[inline]
    fn execute(&mut self, cx: &mut Cx, pc: usize) -> RResult<Flow> {
        let flow = run(cx, self, pc);
        let mark = self.caller_links;
        if mark != 0 {
            // SAFETY: `mark - 1` was returned by `commit_callers` for this
            // activation and `self.out` is still the caller's live result slot.
            unsafe { self.release_caller_links(cx, (mark - 1) as usize) };
        }
        flow
    }

    /// # Safety
    /// `old` was returned by [`crate::links::commit_callers`] for this
    /// activation, and `self.out` is still the caller's live result slot.
    #[cold]
    #[inline(never)]
    unsafe fn release_caller_links(&self, cx: &Cx, old: usize) {
        // SAFETY: the only caller register the activation can write
        // is its initially empty result slot. Hide the newly returned
        // value during the non-allocating walk: it never gained a link.
        unsafe {
            let result = std::ptr::replace(self.out.as_ptr(), Slot::EMPTY);
            crate::links::release(cx, old);
            self.out.write(result);
        }
    }

    #[inline(always)]
    pub(crate) fn backjmp_mask(&self) -> u16 {
        self.backjmp_mask
    }

    #[inline(always)]
    pub(crate) fn backjmp_hot(&self) -> u16 {
        self.backjmp_hot
    }

    #[inline(always)]
    pub(crate) fn set_backjmp_state(&mut self, mask: u16, hot_bits: u16) {
        self.backjmp_mask = mask;
        self.backjmp_hot = hot_bits;
    }

    #[inline(always)]
    pub(crate) fn base(&self) -> NonNull<Slot> {
        self.base
    }

    /// The slot of register `r`. Its bound is the type's invariant: checked
    /// in debug builds, and in release builds by the code's construction.
    #[inline(always)]
    pub fn slot(&self, r: Reg) -> NonNull<Slot> {
        debug_assert!(u32::from(r) < self.nregs, "robigo: VM register {r} past the activation's {}", self.nregs);
        // SAFETY: `r` is below `nregs` (the invariant), so the slot is in
        // the activation's frame.
        unsafe { self.base.add(r as usize) }
    }

    /// The first slot of the `len` registers from `base`, a call's argument
    /// window. It may be empty: `base` is then at most `nregs`, the slot one
    /// past the last register, which nothing reads or writes.
    #[inline(always)]
    pub(crate) fn window(&self, base: Reg, len: usize) -> NonNull<Slot> {
        debug_assert!(
            u32::from(base) as usize + len <= self.nregs as usize,
            "robigo: VM registers {base}..+{len} past the activation's {}",
            self.nregs
        );
        // SAFETY: `base + len <= nregs` (the invariant), so the window is in
        // the activation's frame or, when empty, one past its end.
        unsafe { self.base.add(base as usize) }
    }

    #[inline(always)]
    pub fn get(&self, r: Reg) -> Slot {
        // SAFETY: a live slot of this activation.
        let s = unsafe { self.slot(r).read() };
        s.check_live();
        s
    }

    /// # Safety
    /// An object written is a live object of this isolate.
    #[inline(always)]
    pub unsafe fn set(&self, r: Reg, s: Slot) {
        // SAFETY: a live slot of this activation; the caller's contract.
        unsafe { self.slot(r).write(s) }
    }

    #[inline(always)]
    pub fn clear(&self, r: Reg) {
        // SAFETY: EMPTY holds no object.
        unsafe { self.set(r, Slot::EMPTY) }
    }

    /// Register `r` is dead (D9): its last use was instruction `pc`
    /// (`u32::MAX` where no one instruction is). Empty, or under
    /// robigo-rtcore's `poison-dead` feature with `ROBIGO_POISON_DEAD=1` a
    /// poison naming `r`, `pc` and the caller's line, which a checked read
    /// panics on ([`Slot::dead`]): [`Act::get`], every `Root`, `Args` and
    /// `Out` read (`ValueStack::read`), `Slot::tag`, `as_real` and `as_int`.
    /// A raw read of the slot's memory (the collector's, the link walk's) is
    /// not checked.
    #[inline(always)]
    #[track_caller]
    pub fn kill(&self, r: Reg, pc: u32) {
        // SAFETY: a dead slot holds no object.
        unsafe { self.set(r, Slot::dead(r, pc)) }
    }

    #[inline(always)]
    pub fn obj(&self, r: Reg) -> Sexp {
        match self.get(r).as_object() {
            Some(x) => x,
            None => not_an_object(r),
        }
    }

    #[inline(always)]
    pub fn root(&self, r: Reg) -> Root<'_> {
        // SAFETY: a live slot of this activation, which outlives the borrow.
        unsafe { Root::from_raw(self.slot(r)) }
    }

    #[inline(always)]
    pub fn out(&self, r: Reg) -> Out<'_> {
        self.clear(r);
        // SAFETY: as in `root`; the slot is empty.
        unsafe { Out::from_raw(self.slot(r)) }
    }

    #[inline(always)]
    pub fn rho(&self) -> Sexp {
        self.obj(R_ENV)
    }

    /// # Safety
    /// `x` is a live object of this isolate.
    #[inline(always)]
    pub unsafe fn scratch(&self, r: Reg, x: Sexp) -> Root<'_> {
        // SAFETY: the caller's contract.
        unsafe { self.set(r, Slot::object(x)) };
        self.root(r)
    }
}

#[cold]
#[inline(never)]
fn not_an_object(r: Reg) -> ! {
    panic!("robigo: VM register {r} holds an unboxed value where an object is needed")
}

/// Run `code` (rooted) in `rho` (rooted), its value written to the empty
/// slot `out`. `body`: the body of a closure call; `unboxed`: the value may
/// go to `out` unboxed ([`Act::unboxed`]). True when it did.
///
/// # Safety
/// `code` is a live code object and `rho` a live environment, both rooted
/// by the caller for the call; `out` is an empty value-stack slot of this
/// isolate that stays live.
pub unsafe fn exec(cx: &mut Cx, code: Sexp, rho: Sexp, out: NonNull<Slot>, body: bool, unboxed: bool) -> RResult<bool> {
    // (`Ret` leaves a scalar unboxed on `unboxed` alone: only a closure's
    // body may have it)
    debug_assert!(body || !unboxed, "robigo: an unboxed result for code that is not a closure's body");
    // SAFETY: the caller's contract.
    let v = unsafe { View::of(code) };
    let entry = cx.eval_depth();
    cx.check_value_stack(crate::links::FRAME_HEAD + v.nregs)?;
    // an `Eval` activation's protections at its root: the caller's excess,
    // and a closure's `newrho` (applyClosure_core's PROTECT); a promise's
    // PROTECT(e) is forcePromise's (`Cx::eval_promise_code`). Byte code
    // keeps the excess: its `eval` nests a level for that protection.
    let excess = cx.pp_excess();
    let r = cx.scope(|cx, s| {
        // the registers, headed by the marks that put them on the node
        // stack while the activation runs (`crate::links`)
        let frame = s.frame(cx, crate::links::FRAME_HEAD + v.nregs);
        // SAFETY: fresh empty slots of this scope; the registers follow the
        // head.
        let base = unsafe {
            crate::links::mark_frame(frame, v.nregs);
            frame.add(crate::links::FRAME_HEAD)
        };
        // SAFETY: `v.nregs` fresh slots of this scope follow the head, live
        // until the scope ends with the activation; the compiler names only
        // registers below `v.nregs`; `out` as the caller's contract says.
        let mut act = unsafe { Act::new(base, v.nregs, out, entry, body, unboxed, excess + body as i32) };
        // SAFETY: `rho` and `code` are live and rooted by the caller, and
        // nothing collected since they were read (no safepoint between):
        // from here on the registers hold them.
        unsafe {
            act.set(R_ENV, Slot::object(rho));
            act.set(R_CODE, Slot::object(code));
        }
        if v.profile.is_bc_compiled() {
            // R: eval.c:eval (the BCODESXP case's INCREMENT_EVAL_DEPTH), and
            // bcEval's entry poll (eval.c:7539)
            act.depth = entry + 1;
            cx.eval_depth_at(act.depth)?;
            crate::eval::bc_tick(cx)?;
            if v.has_backjmp {
                crate::eval::init_backjmp_state(cx, &mut act, v.stamp);
            }
        } else {
            cx.check_c_stack()?;
        }
        cx.safepoint(Safepoint::Entry)?;
        // R_BCIntActive: set by bcEval, cleared by eval
        let flow = cx.bc_activation(v.profile == Profile::Bc, |cx| act.execute(cx, 0))?;
        if flow == Flow::Return && v.profile == Profile::Eval {
            // R: eval.c:do_return, findcontext's longjmp to the function's
            // record (the innermost now) restores R_PPStackTop
            cx.pp_restore_innermost();
        }
        Ok(act.left_unboxed)
    });
    cx.set_eval_depth(entry);
    if v.profile == Profile::Eval {
        cx.set_pp_excess(excess);
    }
    r
}

/// [`exec`] of a loop's [`Profile::AsEval`] code in place of `Eval` code
/// ([`crate::eval_tier`]): `R_BCIntActive` stays 0, `act.depth` is set to the
/// loop's exact AST `eval_depth`, and `for_entry` (if any) seeds a cached `for`
/// loop's sequence register and starts directly at `Op::ForPrep`.
///
/// Kept `#[cold]` and `#[inline(never)]` with its own `cx.scope` closure so
/// `vm::exec`'s single hot `cx.scope` closure inlines without an extra C stack
/// frame.
///
/// # Safety
/// As for [`exec`]; if `for_entry` is `Some((start_pc, reg, seq))`, then
/// `start_pc < View::of(code).nins`, `reg < View::of(code).nregs`, and `seq`
/// is a live rooted object of this isolate.
#[cold]
#[inline(never)]
pub(crate) unsafe fn exec_as_eval(
    cx: &mut Cx,
    code: Sexp,
    rho: Sexp,
    out: NonNull<Slot>,
    depth: i32,
    for_entry: Option<(usize, Reg, Sexp)>,
) -> RResult<bool> {
    // SAFETY: the caller's contract.
    let v = unsafe { View::of(code) };
    debug_assert_ne!(v.profile, Profile::Bc, "robigo: exec_as_eval must not run Profile::Bc");
    let entry = cx.eval_depth();
    cx.check_value_stack(crate::links::FRAME_HEAD + v.nregs)?;
    let excess = cx.pp_excess();
    let r = cx.scope(|cx, s| {
        let frame = s.frame(cx, crate::links::FRAME_HEAD + v.nregs);
        // SAFETY: fresh empty slots of this scope; the registers follow the
        // head.
        let base = unsafe {
            crate::links::mark_frame(frame, v.nregs);
            frame.add(crate::links::FRAME_HEAD)
        };
        // SAFETY: `v.nregs` fresh slots of this scope follow the head, live
        // until the scope ends with the activation; the compiler names only
        // registers below `v.nregs`; `out` as the caller's contract says.
        let mut act = unsafe { Act::new(base, v.nregs, out, entry, false, false, excess) };
        // SAFETY: `rho`, `code`, and any `for_entry` sequence are live and
        // rooted by the caller, and nothing collected since they were read
        // (no safepoint between): from here on the registers hold them.
        let start_pc = unsafe {
            act.set(R_ENV, Slot::object(rho));
            act.set(R_CODE, Slot::object(code));
            if let Some((pc, reg, seq)) = for_entry {
                act.set(reg, Slot::object(seq));
                pc
            } else {
                0
            }
        };
        if v.profile.is_bc_compiled() {
            act.depth = depth;
            cx.eval_depth_at(act.depth)?;
            crate::eval::bc_tick(cx)?;
            if v.has_backjmp {
                crate::eval::init_backjmp_state(cx, &mut act, v.stamp);
            }
        } else {
            cx.check_c_stack()?;
        }
        cx.safepoint(Safepoint::Entry)?;
        // R_BCIntActive stays 0 for AsEval (and Eval).
        let flow = cx.bc_activation(false, |cx| act.execute(cx, start_pc))?;
        if flow == Flow::Return && v.profile == Profile::Eval {
            cx.pp_restore_innermost();
        }
        Ok(act.left_unboxed)
    });
    cx.set_eval_depth(entry);
    if v.profile == Profile::Eval {
        cx.set_pp_excess(excess);
    }
    r
}

/// Resume a bytecode activation at an arbitrary instruction index `start_pc`
/// with pre-populated VM registers (`init_regs`), visibility state, and base
/// `eval_depth`, used by G8 OSR/deoptimization materialization (`#1277`).
///
/// Kept `#[cold]` and `#[inline(never)]` so the hot `vm::exec` / `vm::run`
/// path stays completely untouched.
///
/// # Safety
/// Same as [`exec`]; additionally every `(r, slot)` in `init_regs` must name
/// a valid register `r < View::of(code).nregs`, any object in `slot` must be a
/// live object of this isolate, and `start_pc < View::of(code).nins`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub unsafe fn exec_from_pc(
    cx: &mut Cx,
    code: Sexp,
    rho: Sexp,
    out: NonNull<Slot>,
    body: bool,
    unboxed: bool,
    start_pc: usize,
    init_regs: &[(Reg, Slot)],
    visible: u8,
) -> RResult<bool> {
    debug_assert!(body || !unboxed, "robigo: an unboxed result for code that is not a closure's body");
    // SAFETY: caller's contract.
    let v = unsafe { View::of(code) };
    let entry = cx.eval_depth();
    cx.check_value_stack(crate::links::FRAME_HEAD + v.nregs)?;
    let excess = cx.pp_excess();
    let r = cx.scope(|cx, s| {
        let frame = s.frame(cx, crate::links::FRAME_HEAD + v.nregs);
        // SAFETY: fresh empty slots of this scope; registers follow the head.
        let base = unsafe {
            crate::links::mark_frame(frame, v.nregs);
            frame.add(crate::links::FRAME_HEAD)
        };
        // SAFETY: `v.nregs` fresh slots of this scope live until `scope` ends.
        let mut act = unsafe { Act::new(base, v.nregs, out, entry, body, unboxed, excess + body as i32) };
        // SAFETY: `rho`, `code`, and any object slots in `init_regs` are live
        // and rooted by the caller; no safepoint has occurred yet.
        unsafe {
            act.set(R_ENV, Slot::object(rho));
            act.set(R_CODE, Slot::object(code));
            for &(reg, slot) in init_regs {
                act.set(reg, slot);
            }
        }
        if v.profile.is_bc_compiled() {
            act.depth = entry + 1;
            cx.eval_depth_at(act.depth)?;
            if v.has_backjmp {
                crate::eval::init_backjmp_state(cx, &mut act, v.stamp);
            }
        } else {
            cx.check_c_stack()?;
        }
        match visible {
            1 => cx.set_visible(true),
            2 => cx.set_visible(false),
            _ => {}
        }
        let flow = cx.bc_activation(v.profile == Profile::Bc, |cx| act.execute(cx, start_pc))?;
        debug_assert_ne!(flow, Flow::BackEdge, "robigo: `Eval` code resumed inside a loop");
        if flow == Flow::Return && v.profile == Profile::Eval {
            cx.pp_restore_innermost();
        }
        Ok(act.left_unboxed)
    });
    cx.set_eval_depth(entry);
    if v.profile == Profile::Eval {
        cx.set_pp_excess(excess);
    }
    r
}

/// An `Eval` instruction's call out (`pc`, its index): the protect
/// excess where GNU R's AST runs code there (robigo_rtcore's ppacct). Byte
/// code keeps the excess its activation started with.
#[inline(always)]
pub(crate) fn pp_point(cx: &Cx, act: &Act, v: &View, pc: usize) {
    if v.profile == Profile::Eval {
        // SAFETY: `pc` is an instruction of the live `Eval` code.
        cx.set_pp_excess(act.e0 + unsafe { v.ppk(pc) });
    }
}

#[inline(always)]
fn is_unboxed(s: Slot) -> bool {
    matches!(s.tag(), Tag::Real | Tag::Int | Tag::Logical)
}

/// Box register `r` if it holds an unboxed scalar (the box is written back,
/// so later reads see the one object); its object.
pub fn boxed(cx: &mut Cx, act: &Act, r: Reg) -> RResult<Sexp> {
    let s = act.get(r);
    if let Some(x) = s.as_object() {
        return Ok(x);
    }
    let x = cx.retry_alloc(|cx| box_slot(cx, s))?;
    // SAFETY: fresh, of this isolate; nothing collected since.
    unsafe { act.set(r, Slot::object(x)) };
    Ok(x)
}

/// The unboxed `s` as an object: a new length-1 double or integer vector,
/// or for a logical the shared `ScalarLogical` value, as GNU R boxes a
/// stack logical (an object slot's object itself, not read). A logical
/// marked fresh ([`Slot::logical_fresh`]) allocates a new vector.
// R: eval.c:GETSTACK_PTR_TAG
pub fn box_slot(cx: &Cx, s: Slot) -> Result<Sexp, NeedGc> {
    Ok(match s.tag() {
        Tag::Real => cx.alloc_with(1, |_| s.as_real().unwrap())?.finish().as_ref().sexp(),
        Tag::Int => cx.alloc_with(1, |_| s.as_int().unwrap())?.finish().as_ref().sexp(),
        Tag::Logical if s.is_fresh_logical() => {
            cx.alloc_with(1, |_| Lgl(s.as_int().unwrap()))?.finish().as_ref().sexp()
        }
        Tag::Logical => cx.logical_value(s.as_int().unwrap()).sexp(),
        Tag::Object => s.as_object().unwrap(),
        Tag::Empty => cx.nil().sexp(),
    })
}

/// # Safety
/// If `s` holds an object, that object is live while `num` reads its
/// header and payload: it was live when `s` was read, and nothing has
/// collected since. That rules out an object pointer kept unrooted across
/// anything that can collect, since a collection may free or move it. Two
/// kinds of caller meet the contract today:
/// - the VM, reading a register of the running activation (rooted);
/// - the inline runs (`inline::pure`, `body_loop`, `fused`) and early
///   evaluation (`early.rs`), reading their local register arrays during a
///   run, while nothing collects.
///
/// Any other caller has to show the same: the object is live and has not
/// been through a collection since the slot was read.
#[inline(always)]
pub unsafe fn num(cx: &Cx, s: Slot) -> Option<Num> {
    match s.tag() {
        Tag::Real => Some(Num::Real(s.as_real().unwrap())),
        Tag::Int => Some(Num::Int(s.as_int().unwrap())),
        Tag::Logical => Some(Num::Lgl(s.as_int().unwrap())),
        Tag::Object => {
            let x = s.as_object().unwrap();
            // SAFETY: the caller's contract, the object is live while it is
            // read; a vector that is not ALTREP has its length and payload in
            // its own words.
            unsafe {
                let t = x.typ();
                if matches!(t, REALSXP | INTSXP | LGLSXP) && !x.is_altrep() {
                    if x.std_len() != 1 || x.attrib_raw() != cx.nil().sexp() {
                        return None;
                    }
                    let p = x.std_data();
                    return Some(match t {
                        REALSXP => Num::Real(*(p as *const f64)),
                        INTSXP => Num::Int(*(p as *const i32)),
                        _ => Num::Lgl(*(p as *const i32)),
                    });
                }
                // anything else (not a real, integer or logical vector, or
                // ALTREP: no instance of robigo's classes has length 1, and
                // a package class's is not standard storage) is not a plain
                // scalar, `ops::plain_num`'s None
                None
            }
        }
        Tag::Empty => None,
    }
}

#[inline(always)]
pub(crate) fn num_slot(v: Num) -> Slot {
    match v {
        Num::Real(x) => Slot::real(x),
        Num::Int(x) => Slot::int(x),
        Num::Lgl(x) => Slot::logical(x),
    }
}

/// A byte-code relop's value: `ScalarLogical`, the shared value, when both
/// operands are integer or double scalars (FastRelop2), a new vector when
/// either is a logical (do_relop_dflt's allocVector).
// R: eval.c:FastRelop2, relop.c:numeric_relop
#[inline(always)]
pub(crate) fn relop_slot(x: Num, y: Num, r: i32) -> Slot {
    if matches!(x, Num::Lgl(_)) || matches!(y, Num::Lgl(_)) { Slot::logical_fresh(r) } else { Slot::logical(r) }
}

/// A byte-code `!`'s value: a logical scalar's is `ScalarLogical`'s shared
/// value, a number's a new vector (lunary's allocVector).
// R: logic.c:lnot / lunary
#[inline(always)]
pub(crate) fn not_slot(x: Num) -> Slot {
    let r = ops::not1(x);
    if matches!(x, Num::Lgl(_)) { Slot::logical(r) } else { Slot::logical_fresh(r) }
}

/// Byte code's dedicated `ISNULL` ... `ISOBJECT` test on a register slot
/// without boxing or allocating (R: `eval.c:DO_ISTEST`, `DO_ISTYPE`).
///
/// # Safety
/// If `x` is a `Tag::Object`, its `Sexp` is a live object of `cx`'s isolate.
#[inline]
pub(crate) unsafe fn istest_slot(cx: &Cx, x: Slot, kind: u16) -> bool {
    match kind {
        ISTEST_NULL => x.as_object() == Some(cx.nil().sexp()),
        ISTEST_LOGICAL => match x.tag() {
            Tag::Logical => true,
            // SAFETY: caller's contract on live `Tag::Object`.
            Tag::Object => unsafe { x.as_object().unwrap_unchecked().typ() == LGLSXP },
            _ => false,
        },
        ISTEST_INTEGER => match x.tag() {
            Tag::Int => true,
            Tag::Object => {
                // SAFETY: caller's contract on live `Tag::Object`.
                let obj = unsafe { x.as_object().unwrap_unchecked() };
                // SAFETY: `obj` is live; `inherits` does not allocate.
                unsafe {
                    obj.typ() == INTSXP
                        && (!obj.is_object()
                            || !robigo_rtbuiltins::attrib::inherits(Ref::from_sexp(obj, cx), b"factor"))
                }
            }
            _ => false,
        },
        ISTEST_DOUBLE => match x.tag() {
            Tag::Real => true,
            // SAFETY: caller's contract on live `Tag::Object`.
            Tag::Object => unsafe { x.as_object().unwrap_unchecked().typ() == REALSXP },
            _ => false,
        },
        // SAFETY: caller's contract on live `Tag::Object`.
        ISTEST_COMPLEX => x.as_object().is_some_and(|o| unsafe { o.typ() == CPLXSXP }),
        // SAFETY: caller's contract on live `Tag::Object`.
        ISTEST_CHARACTER => x.as_object().is_some_and(|o| unsafe { o.typ() == STRSXP }),
        // SAFETY: caller's contract on live `Tag::Object`.
        ISTEST_SYMBOL => x.as_object().is_some_and(|o| unsafe { o.typ() == SYMSXP }),
        // ISTEST_OBJECT
        // SAFETY: caller's contract on live `Tag::Object`.
        _ => x.as_object().is_some_and(|o| unsafe { o.is_object() }),
    }
}

#[inline(never)]
fn exec_is_test(cx: &mut Cx, act: &Act, i: Ins, pc: usize) {
    // SAFETY: register `i.b` holds a live slot of this activation.
    let ans = unsafe { istest_slot(cx, act.get(i.b), i.g) };
    // SAFETY: an unboxed shared logical (R: eval.c:DO_ISTEST / DO_ISTYPE).
    unsafe { act.set(i.a, Slot::logical(ans as i32)) };
    clear_operands(act, &i, pc);
    cx.set_visible(true);
}

#[cold]
#[inline(never)]
fn exec_set_srcref(cx: &mut Cx, act: &mut Act, v: &View, i: Ins) {
    match i.g {
        // SAFETY: register `i.a`/`i.b` is a live slot of this activation;
        // `v.k(i.e - 1)` is a constant of the rooted code object.
        0 => unsafe { act.set(i.a, Slot::object(cx.srcref().sexp())) },
        1 => {
            let sr = if i.e == 0 {
                cx.nil()
            } else {
                // SAFETY: constant of the rooted code object.
                unsafe { Ref::from_sexp(v.k(i.e - 1), cx) }
            };
            cx.set_srcref(sr);
        }
        _ => {
            // SAFETY: register `i.b` holds the saved srcref object.
            let sr = unsafe { Ref::from_sexp(act.obj(i.b), cx) };
            cx.set_srcref(sr);
        }
    }
}

// Keeping the dispatch loop in a closure called from an `#[inline(always)]`
// wrapper keeps `pc` in a stack slot instead of burning callee-saved registers
// (`pc` + `pc * 16`) that otherwise force `act` to reload on every opcode.
#[inline(always)]
pub(crate) fn run(cx: &mut Cx, act: &mut Act, mut pc: usize) -> RResult<Flow> {
    (|| {
        // SAFETY: the code register holds the activation's live code object.
        let mut v = unsafe { View::of(act.obj(R_CODE)) };
        macro_rules! reload {
            () => {{
                // SAFETY: as above: the code register is rooted, and its object
                // may have moved.
                v = unsafe { View::of(act.obj(R_CODE)) };
            }};
        }
        loop {
            // SAFETY: the compiler ends every path in Ret, Return or LoopEnd,
            // and its jump targets are instructions of the code.
            let i = unsafe { v.at(pc) };
            pc += 1;
            if i.fl & (F_TICK | F_DEPTH) != 0 {
                if i.fl & F_TICK != 0 && crate::eval::tick(cx)? {
                    reload!();
                }
                if i.fl & F_DEPTH != 0 {
                    let d = act.depth + i.d as i32;
                    if d > cx.expressions() {
                        // R: eval.c:INCREMENT_EVAL_DEPTH
                        cx.eval_depth_at(d)?;
                    }
                }
            }
            match i.op {
                Op::Nop => {}
                Op::LdConst => {
                    // SAFETY: a constant of the live code object.
                    unsafe { act.set(i.a, Slot::object(v.k(i.e))) };
                    if i.fl & F_VIS != 0 {
                        cx.set_visible(true);
                    }
                }
                Op::LdScalar => {
                    // SAFETY: the compiler loads plain scalar constants only, with
                    // their payloads inline (`compile::plain_scalar_const`).
                    let s = unsafe {
                        let k = v.k(i.e);
                        let d = k.inline_data();
                        match k.typ() {
                            REALSXP => Slot::real(*(d as *const f64)),
                            INTSXP => Slot::int(*(d as *const i32)),
                            _ => Slot::logical(*(d as *const i32)),
                        }
                    };
                    // SAFETY: unboxed values hold no object.
                    unsafe { act.set(i.a, s) };
                }
                Op::GetVar => {
                    // SAFETY: the symbol is a constant of the code.
                    let sym = unsafe { v.k(i.e) };
                    if i.fl & F_VIS != 0 {
                        cx.set_visible(true);
                    }
                    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                    if !unsafe { crate::eval::get_var_fast(cx, act, i.a, sym, i.f, v.shape) } {
                        cx.set_eval_depth(act.depth + i.d as i32);
                        pp_point(cx, act, &v, pc - 1);
                        let at = i.f as usize;
                        let thunk = at != 0 && {
                            // SAFETY: the activation's rooted environment and the
                            // code's shape, for which the index was compiled.
                            let b = unsafe { cx.frame_slot_raw(act.rho(), v.shape, at - 1) };
                            matches!(b, Some(robigo_rtcore::RawBinding::Thunk(_)))
                        };
                        if thunk {
                            cx.force_arg(act.root(R_ENV), at - 1, act.out(i.a))?;
                        } else {
                            // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                            unsafe { crate::eval::get_var(cx, act, i.a, sym, false, v.profile == Profile::Bc) }?;
                        }
                        reload!();
                    }
                }
                Op::GetDdVar => {
                    // SAFETY: as above.
                    let sym = unsafe { v.k(i.e) };
                    if i.fl & F_VIS != 0 {
                        cx.set_visible(true);
                    }
                    cx.set_eval_depth(act.depth + i.d as i32);
                    pp_point(cx, act, &v, pc - 1);
                    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                    unsafe { crate::eval::get_var(cx, act, i.a, sym, true, v.profile == Profile::Bc) }?;
                    reload!();
                }
                Op::SetVar | Op::SetVar2 => {
                    // SAFETY: as above.
                    let sym = unsafe { v.k(i.e) };
                    set_var(cx, act, i.a, sym, i.op == Op::SetVar2, i.f, v.shape)?;
                    reload!();
                }
                Op::Jmp => pc = i.target(),
                Op::StartSubset => {
                    // SAFETY: a constant of the live code object.
                    let call = unsafe { v.k(i.e) };
                    // SAFETY: a register's object is live.
                    let plain = act.get(i.b).as_object().is_some_and(|x| unsafe { !x.is_object() });
                    if !plain {
                        let done = start_subset(cx, act, i.a, i.b, call, i.c == 2)?;
                        reload!();
                        if done {
                            pc = i.target();
                        }
                    }
                }
                Op::DfltSubset => {
                    // SAFETY: as above.
                    let call = unsafe { v.k(i.e) };
                    let (names, sub2) = (i.fl & F_NAMES != 0, i.g == 2);
                    // (neither allocates: the code object stays where it is)
                    let done = !names
                        && match i.c {
                            2 => vec_elt(cx, act, i.a, i.b, sub2),
                            3 => mat_subset_fast(cx, act, i.a, i.b, sub2),
                            _ => false,
                        };
                    if !done {
                        dflt_subset(cx, act, i.a, call, i.b, i.c as usize, names, sub2)?;
                        reload!();
                    }
                }
                Op::Dollar => {
                    // SAFETY: as above.
                    let (call, sym) = unsafe { (v.k(i.e), v.k(i.c)) };
                    dollar(cx, act, i.a, i.b, call, sym)?;
                    reload!();
                }
                Op::GetVarMissOk => {
                    // SAFETY: as above.
                    let sym = unsafe { v.k(i.e) };
                    if i.fl & F_VIS != 0 {
                        cx.set_visible(true);
                    }
                    // (a value that is there is not missing; a `..n` has no
                    // binding of its own)
                    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                    let found = unsafe {
                        sym.gp() & robigo_rtcore::DDVAL == 0
                            && crate::eval::get_var_fast(cx, act, i.a, sym, i.f, v.shape)
                    };
                    if !found {
                        // SAFETY: as above.
                        unsafe { crate::eval::get_var_missok(cx, act, i.a, sym, v.profile == Profile::Bc) }?;
                        reload!();
                    }
                }
                Op::Switch => {
                    // SAFETY: constants of the live code object.
                    let (call, names) = unsafe { (v.k(i.e), v.k(i.c)) };
                    let at = switch_entry(cx, act, i.b, call, names, i.f as usize);
                    act.kill(i.b, pc as u32 - 1);
                    reload!();
                    pc += at?;
                }
                Op::BrFalse => {
                    let s = act.get(i.b);
                    // SAFETY: as above.
                    let call = unsafe { v.k(i.e) };
                    let c = match s.tag() {
                        Tag::Logical if s.as_int() != Some(ops::NA_LOGICAL) => s.as_int().unwrap() != 0,
                        _ => {
                            let c = as_logical_no_na(cx, act, i.b, call)?;
                            reload!();
                            c
                        }
                    };
                    if i.fl & F_CLR_B != 0 {
                        act.kill(i.b, pc as u32 - 1);
                    }
                    if !c {
                        pc = i.target();
                    }
                }
                Op::Guard => {
                    // SAFETY: constants of the code; the environment is rooted.
                    let ok = unsafe {
                        let sym = v.k(i.e);
                        let want = v.k(i.c);
                        cx.fun_lookup_raw(sym, act.rho()) == Some(want)
                    };
                    if !ok {
                        pc = i.target();
                    } else if i.a != 0 {
                        // a check site's `save` (eval's, after PROTECT(op))
                        // SAFETY: an unboxed value.
                        unsafe { act.set(i.a, Slot::int(cx.pp_top())) };
                    }
                }
                Op::GetFun => {
                    // SAFETY: as above.
                    let (sym, call) = unsafe { (v.k(i.e), v.k(i.c)) };
                    // (`f` 1: the code's shape lacks the name, so a frame of that
                    // shape binding nothing else is passed over)
                    let shape = if i.f != 0 { v.shape } else { cx.nil().sexp() };
                    // SAFETY: as above; `shape` (if not R_NilValue) lacks `sym`.
                    match unsafe { cx.fun_lookup_skip_raw(sym, act.rho(), shape) } {
                        // SAFETY: a function bound in a live frame.
                        Some(f) => unsafe { act.set(i.a, Slot::object(f)) },
                        None => {
                            cx.set_eval_depth(act.depth + i.d as i32);
                            pp_point(cx, act, &v, pc - 1);
                            // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                            unsafe { crate::call::find_fun(cx, act, i.a, sym, call) }?;
                            reload!();
                        }
                    }
                }
                Op::Call => {
                    // SAFETY: as above.
                    let call = unsafe { v.k(i.e) };
                    cx.set_eval_depth(act.depth + i.d as i32);
                    pp_point(cx, act, &v, pc - 1);
                    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                    unsafe { crate::call::call(cx, act, i.a, i.b, call, i.c, v.profile == Profile::Bc) }?;
                    if i.fl & F_CLR_B != 0 && i.b != i.a {
                        act.kill(i.b, pc as u32 - 1);
                    }
                    reload!();
                }
                Op::CallCodes => {
                    // `Call` with the call's promise codes (`consts[f]`), which
                    // the promises it makes hold (translated code: `Bc`)
                    // SAFETY: a constant of the code.
                    let call = unsafe { v.k(i.e) };
                    cx.set_eval_depth(act.depth + i.d as i32);
                    pp_point(cx, act, &v, pc - 1);
                    // (the codes by their pool index `f`: read where used)
                    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                    unsafe { crate::call::call_codes(cx, act, i.a, i.b, call, i.f, i.c) }?;
                    if i.fl & F_CLR_B != 0 && i.b != i.a {
                        act.kill(i.b, pc as u32 - 1);
                    }
                    reload!();
                }
                Op::SpecialFn => {
                    if i.a == NO_REG && !cx.any_fun_trace() {
                        continue;
                    }
                    // SAFETY: constants of the code.
                    let (call, prim) = unsafe { (v.k(i.e), v.k(i.c)) };
                    cx.set_eval_depth(act.depth + i.d as i32);
                    pp_point(cx, act, &v, pc - 1);
                    if i.g == 1 {
                        // R: names.c:do_internal (save, PROTECT(args), check);
                        // the name read now (the call may move the primitive)
                        // SAFETY: a primitive constant of the code.
                        let name = unsafe { crate::prims::def(cx, prim) }.name;
                        let save = cx.pp_save(0);
                        // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                        cx.with_pp_excess(1, |cx| unsafe { crate::apply::special_fn(cx, act, i.a, prim, call) })?;
                        cx.check_stack_balance(name.as_bytes(), save);
                    } else {
                        // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                        unsafe { crate::apply::special_fn(cx, act, i.a, prim, call) }?;
                    }
                    reload!();
                }
                Op::BcAssign => {
                    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                    unsafe { crate::bcassign::run(cx, act, i.a, i.b, i.e, i.g == 1) }?;
                    reload!();
                }
                Op::BcAssignTop => {
                    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                    if unsafe { bc_assign_top(cx, act, i.a, i.b, i.e, i.g == 1) }? {
                        return Ok(Flow::Ret);
                    }
                    reload!();
                }
                Op::BaseGuard => {
                    // SAFETY: a constant of the code.
                    let call = unsafe { v.k(i.e) };
                    if !base_guard(cx, act, i.a, call, i.c != 0)? {
                        pc = i.target();
                    }
                    reload!();
                }
                Op::TopLoop => {
                    if crate::jit::compiles_top_loop(cx, act.root(R_ENV).bind(cx)) {
                        // SAFETY: a constant of the code.
                        let call = unsafe { v.k(i.e) };
                        pp_point(cx, act, &v, pc - 1);
                        if top_loop(cx, act, i.a, call, act.depth + i.d as i32)? {
                            pc = i.target();
                        }
                        reload!();
                    }
                }
                Op::ComplexAssign => {
                    // SAFETY: a constant of the code.
                    let call = unsafe { v.k(i.e) };
                    cx.set_eval_depth(act.depth + i.d as i32);
                    pp_point(cx, act, &v, pc - 1);
                    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                    unsafe { crate::assign::applydefine(cx, act, i.a, i.b, call, i.g) }?;
                    reload!();
                }
                Op::CallBuiltin | Op::Internal => {
                    // SAFETY: as above.
                    let (call, fun) = unsafe { (v.k(i.e), v.k(i.f)) };
                    cx.set_eval_depth(act.depth + i.d as i32);
                    if v.profile == Profile::Bc {
                        // the expression bcEval is at, for error() and
                        // warning() (R_getBCInterpreterExpression)
                        // SAFETY: a constant of the rooted code object.
                        unsafe { cx.set_bc_expression(if i.g != 0 { v.k(i.g) } else { call }) };
                    } else {
                        pp_point(cx, act, &v, pc - 1);
                    }
                    let r = if i.c == crate::ir::SPECIAL_INTERNAL {
                        // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                        unsafe { crate::call::call_special_internal(cx, act, i.a, fun, call) }
                    } else if i.c == u16::MAX {
                        // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                        unsafe { crate::call::call_builtin_list(cx, act, i.a, fun, call, v.profile == Profile::Bc) }
                    } else {
                        // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                        unsafe {
                            crate::call::call_builtin_regs(
                                cx,
                                act,
                                i.a,
                                fun,
                                call,
                                i.b,
                                i.c as usize,
                                i.fl & F_NAMES != 0,
                            )
                        }
                    };
                    if v.profile == Profile::Bc {
                        // SAFETY: R_NilValue.
                        unsafe { cx.set_bc_expression(cx.nil().sexp()) };
                    }
                    r?;
                    reload!();
                }
                Op::Arith => {
                    // SAFETY: registers of the running activation: their objects are live, rooted.
                    let (x, y) = (unsafe { num(cx, act.get(i.b)) }, unsafe { num(cx, act.get(i.c)) });
                    let fast = match (x, y) {
                        (Some(x), Some(y)) => {
                            match ops::arith2(i.g as u8, x, y, v.profile == Profile::Bc) {
                                (r, false) => Some(r),
                                // an overflow's or a lost modulus's warning is the
                                // builtin's to signal
                                (_, true) => None,
                            }
                        }
                        _ => None,
                    };
                    match fast {
                        Some(r) => {
                            // SAFETY: an unboxed value.
                            unsafe { act.set(i.a, num_slot(r)) };
                            clear_operands(act, &i, pc);
                            if i.fl & F_VIS != 0 {
                                cx.set_visible(true);
                            }
                        }
                        None => {
                            slow_builtin(cx, act, &mut pc, 2)?;
                            reload!();
                        }
                    }
                }
                // SAFETY: registers of the running activation: their objects are live, rooted.
                Op::Arith1 => match unsafe { num(cx, act.get(i.b)) } {
                    Some(x) => {
                        // SAFETY: an unboxed value.
                        unsafe { act.set(i.a, num_slot(ops::arith1(i.g as u8, x))) };
                        clear_operands(act, &i, pc);
                        if i.fl & F_VIS != 0 {
                            cx.set_visible(true);
                        }
                    }
                    None => {
                        slow_builtin(cx, act, &mut pc, 1)?;
                        reload!();
                    }
                },
                Op::Relop => {
                    // SAFETY: registers of the running activation: their objects are live, rooted.
                    let (x, y) = (unsafe { num(cx, act.get(i.b)) }, unsafe { num(cx, act.get(i.c)) });
                    let fast = match (x, y) {
                        (Some(x), Some(y)) => Some(relop_slot(x, y, ops::relop2(i.g as u8, x, y))),
                        _ if matches!(i.g as u8, EQOP | NEOP) => {
                            match (act.get(i.b).as_object(), act.get(i.c).as_object()) {
                                // SAFETY: registers' objects are live.
                                (Some(a), Some(b)) => unsafe {
                                    // R: relop.c:do_relop_dflt (string_relop's allocVector)
                                    ops::str_eq(cx, Ref::from_sexp(a, cx), Ref::from_sexp(b, cx)).map(|e| {
                                        Slot::logical_fresh(match e {
                                            None => ops::NA_LOGICAL,
                                            Some(eq) => (eq == (i.g as u8 == EQOP)) as i32,
                                        })
                                    })
                                },
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    match fast {
                        Some(r) => {
                            // SAFETY: an unboxed value.
                            unsafe { act.set(i.a, r) };
                            clear_operands(act, &i, pc);
                            if i.fl & F_VIS != 0 {
                                cx.set_visible(true);
                            }
                        }
                        None => {
                            slow_builtin(cx, act, &mut pc, 2)?;
                            reload!();
                        }
                    }
                }
                // SAFETY: registers of the running activation: their objects are live, rooted.
                Op::Not => match unsafe { num(cx, act.get(i.b)) } {
                    Some(x) => {
                        // SAFETY: an unboxed value.
                        unsafe { act.set(i.a, not_slot(x)) };
                        clear_operands(act, &i, pc);
                        if i.fl & F_VIS != 0 {
                            cx.set_visible(true);
                        }
                    }
                    None => {
                        slow_builtin(cx, act, &mut pc, 1)?;
                        reload!();
                    }
                },
                Op::IsTest => exec_is_test(cx, act, i, pc),
                // SAFETY: registers of the running activation: their objects are live, rooted.
                Op::Logic => match (unsafe { num(cx, act.get(i.b)) }, unsafe { num(cx, act.get(i.c)) }) {
                    (Some(x), Some(y)) => {
                        let r = ops::logic2(i.g, x, y);
                        // SAFETY: an unboxed value (R: logic.c:lbinary's
                        // allocVector, through FastLogic2's do_logic).
                        unsafe { act.set(i.a, Slot::logical_fresh(r)) };
                        clear_operands(act, &i, pc);
                        if i.fl & F_VIS != 0 {
                            cx.set_visible(true);
                        }
                    }
                    _ => {
                        slow_builtin(cx, act, &mut pc, 2)?;
                        reload!();
                    }
                },
                Op::Math1 => {
                    // (out of line: the arm leaves vm::run's own code as it was)
                    math1(cx, act, &mut pc)?;
                    reload!();
                }
                Op::AndOr1 | Op::AndOr2 => {
                    // SAFETY: as above.
                    let call = unsafe { v.k(i.e) };
                    let x = and_or_operand(cx, act, i.b, call, i.c, i.op == Op::AndOr1)?;
                    let r = if i.op == Op::AndOr1 {
                        let decided = if i.c == 1 { x == 0 } else { x == 1 };
                        if decided {
                            pc = i.target();
                        }
                        Some(x)
                    } else {
                        // R: eval.c:bcEval's AND2ND/OR2ND: the second operand's
                        // value replaces the first's where it decides (`&&`:
                        // FALSE or NA; `||`: not FALSE), and the first's stays
                        // otherwise, unread: what AND1ST left there, or in
                        // byte code from elsewhere whatever is there (#976)
                        let decides = if i.c == 1 { x == 0 || x == ops::NA_LOGICAL } else { x != 0 };
                        decides.then_some(x)
                    };
                    if i.op == Op::AndOr2 && i.fl & F_CLR_B != 0 {
                        act.kill(i.b, pc as u32 - 1);
                    }
                    if let Some(r) = r {
                        // SAFETY: an unboxed value.
                        unsafe { act.set(i.a, Slot::logical(r)) };
                    }
                    // R_Visible = TRUE whatever the flag, as bcEval's AND1ST,
                    // AND2ND, OR1ST and OR2ND set it (the AST's do_logic2 is
                    // visible too); the IR's F_VIS says where it is observed. A
                    // store, not a test: a branch here shifted vm::run's code
                    // (~1% on perf-rt's closure-call rows)
                    cx.set_visible(true);
                }
                Op::MkClosure => {
                    mk_closure(cx, act, i)?;
                    if i.fl & F_VIS != 0 {
                        cx.set_visible(true);
                    }
                    reload!();
                }
                Op::Quote => {
                    // SAFETY: a constant of the code: MARK_NOT_MUTABLE, then the
                    // value.
                    unsafe {
                        let x = v.k(i.e);
                        x.mark_not_mutable();
                        act.set(i.a, Slot::object(x));
                    }
                    if i.fl & F_VIS != 0 {
                        cx.set_visible(true);
                    }
                }
                Op::Missing => {
                    // SAFETY: as above.
                    let sym = unsafe { v.k(i.e) };
                    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
                    let m = unsafe { crate::missing::r_missing(cx, act, sym) }?;
                    // SAFETY: an unboxed value (R: builtin.c:do_missing's
                    // allocVector).
                    unsafe { act.set(i.a, Slot::logical_fresh(m as i32)) };
                    if i.fl & F_VIS != 0 {
                        cx.set_visible(true);
                    }
                    reload!();
                }
                Op::Return => {
                    if act.body && act.unboxed && is_unboxed(act.get(i.b)) {
                        // SAFETY: an unboxed value into the empty out slot, whose
                        // reader takes it so (`Act::unboxed`).
                        unsafe { act.out.write(act.get(i.b)) };
                        act.left_unboxed = true;
                        act.kill(i.b, pc as u32 - 1);
                        return Ok(Flow::Return);
                    }
                    let x = boxed(cx, act, i.b)?;
                    if act.body {
                        // SAFETY: a live object (rooted in register b) into the
                        // empty out slot.
                        unsafe { act.out.write(Slot::object(x)) };
                        act.kill(i.b, pc as u32 - 1);
                        return Ok(Flow::Return);
                    }
                    if i.g != 0 {
                        return Err(part_return(cx, act, i.b));
                    }
                    // Reload `v` from rooted `R_CODE`: `boxed()` above may have
                    // triggered moving GC.
                    // SAFETY: `act.obj(R_CODE)` is the rooted running code object.
                    let v = unsafe { View::of(act.obj(R_CODE)) };
                    if v.profile == Profile::Bc && i.e != 0 {
                        // Pass the `return(...)` expression through the standard
                        // bytecode error-context mechanism so `getCurrentCall`
                        // selects the enclosing function call (e.g. a promise's
                        // `identity(return(i))`) or falls back to `return(i)` at
                        // top level (R: errors.c:getCurrentCall).
                        // SAFETY: `v` was just reloaded from rooted `R_CODE`;
                        // `i.e` is a verified constant index of `v`.
                        unsafe { cx.set_bc_expression(v.k(i.e)) };
                        let err = cx.find_context(ctxt::BROWSER | ctxt::FUNCTION, act.root(R_ENV), Some(act.root(i.b)));
                        // SAFETY: `nil` is a static object.
                        unsafe { cx.set_bc_expression(cx.nil().sexp()) };
                        return Err(err);
                    }
                    // R: eval.c:do_return, findcontext(CTXT_BROWSER | CTXT_FUNCTION, rho, v)
                    return Err(cx.find_context(ctxt::BROWSER | ctxt::FUNCTION, act.root(R_ENV), Some(act.root(i.b))));
                }
                Op::Ret => {
                    let r = act.get(i.b);
                    if act.unboxed && is_unboxed(r) {
                        // SAFETY: as in `Return`.
                        unsafe { act.out.write(r) };
                        act.left_unboxed = true;
                    } else {
                        let x = boxed(cx, act, i.b)?;
                        // SAFETY: as above.
                        unsafe { act.out.write(Slot::object(x)) };
                    }
                    act.kill(i.b, pc as u32 - 1);
                    match i.g {
                        1 => cx.set_visible(true),
                        2 => cx.set_visible(false),
                        _ => {}
                    }
                    return Ok(Flow::Ret);
                }
                Op::LoopEnd => return Ok(Flow::RegionEnd),
                Op::Loop => {
                    let end = i.target();
                    match crate::call::loop_region(cx, act, pc, i.a, act.nregs as Reg, v.profile)? {
                        Flow::Return => return Ok(Flow::Return),
                        _ => pc = end + 1,
                    }
                    reload!();
                }
                Op::ForPrep => {
                    // SAFETY: as above.
                    let (sym, call) = unsafe { (v.k(i.e), v.k(i.c)) };
                    for_prep(cx, act, i.a, sym, call)?;
                    reload!();
                }
                Op::ForStep => {
                    // SAFETY: as above.
                    let (sym, call) = unsafe { (v.k(i.e), v.k(i.c)) };
                    if !for_step(cx, act, i.a, sym, call, v.profile)? {
                        pc = i.target();
                    }
                    reload!();
                }
                Op::ForDone => {
                    // R: eval.c:do_for, DECREMENT_LINKS(val): the sequence's
                    // (a compact one's is in `a + 5`, its buffer in `a`)
                    let seq = match act.get(i.a + 5).as_object() {
                        // SAFETY: a live object.
                        Some(s) if unsafe { s.typ() } != NILSXP => Some(s),
                        _ => act.get(i.a).as_object(),
                    };
                    if let Some(x) = seq {
                        // SAFETY: a live object.
                        unsafe { x.decref() };
                    }
                }
                Op::BackJmp => {
                    if cx.safepoint_pending() {
                        cx.safepoint(Safepoint::Loop)?;
                        reload!();
                    }
                    if v.profile.is_bc_compiled() {
                        if let Some(next_pc) = crate::eval::bc_tick_backjmp(cx, act, i.target(), pc - 1, i.c)? {
                            pc = next_pc;
                            reload!();
                        } else {
                            pc = i.target();
                        }
                    } else if crate::eval_tier::tick(cx, pc - 1) {
                        return Ok(Flow::BackEdge);
                    } else {
                        pc = i.target();
                    }
                }
                Op::Resume | Op::LoopResume => {
                    // the check inline, the deopt out of line
                    // SAFETY: the code register holds the running code object.
                    if !cx.ast_resume_is_current(unsafe { crate::code::stamp(act.obj(R_CODE)) }) {
                        pp_point(cx, act, &v, pc - 1);
                        pc = boundary(cx, act, i, pc)?;
                        reload!();
                    }
                }
                Op::BreakJump => {
                    // R: eval.c:do_break, findcontext(PRIMVAL(op), rho, R_NilValue)
                    let mask = if i.g == 2 { ctxt::BREAK } else { ctxt::NEXT };
                    return Err(cx.find_context(mask, act.root(R_ENV), None));
                }
                Op::Clear => act.kill(i.a, pc as u32 - 1),
                Op::ClearRange => {
                    for r in i.a..i.b {
                        act.kill(r, pc as u32 - 1);
                    }
                }
                Op::Move => {
                    // SAFETY: a copy of a register of this activation.
                    unsafe { act.set(i.a, act.get(i.b)) };
                }
                Op::SetVis => cx.set_visible(i.g != 0),
                Op::SetSrcref => exec_set_srcref(cx, act, &v, i),
                Op::EvalConst => {
                    // SAFETY: a constant of the rooted code.
                    let e = unsafe { act.scratch(R_SCRATCH, v.k(i.e)) };
                    // (byte code's `eval` runs one level below bcEval's)
                    let base = if v.profile.is_bc_compiled() { act.depth } else { act.depth + i.d as i32 - 1 };
                    cx.set_eval_depth(base);
                    pp_point(cx, act, &v, pc - 1);
                    let r = crate::eval::eval(cx, e, act.root(R_ENV), act.out(i.a));
                    act.kill(R_SCRATCH, pc as u32 - 1);
                    r?;
                    reload!();
                }
                Op::PpCheck => {
                    let saved = act.get(i.b).as_int().unwrap();
                    if cx.pp_top() != saved {
                        // SAFETY: a primitive constant of the `Eval` code, and
                        // its instruction's offset.
                        unsafe { pp_imbalance(cx, act, v.k(i.e), v.ppk(pc - 1), saved) };
                    }
                }
                Op::PpRestore => cx.pp_restore_innermost(),
                // SAFETY: an unboxed value.
                Op::PpSave => unsafe { act.set(i.a, Slot::int(cx.pp_top())) },
                Op::ErrorCall => return Err(exec_error_call(cx, act, &v, i)),
            }
        }
    })()
}

#[cold]
#[inline(never)]
fn exec_error_call(cx: &mut Cx, act: &mut Act, v: &View, i: crate::ir::Ins) -> robigo_rtcore::RError {
    // SAFETY: constants of the code.
    let (call, msg) = unsafe { (v.k(i.e), v.k(i.f)) };
    let with_call = (i.g & crate::prims::ERROR_CALL_BIT) != 0;
    let kind = i.g >> 1;
    // SAFETY: a CHARSXP of the code.
    let raw = unsafe { msg.char_bytes() };
    let msg = crate::prims::resolve_error_call_msg(cx, kind, raw);
    if with_call {
        // SAFETY: the call is a live constant.
        let c = unsafe { act.scratch(R_SCRATCH, call) };
        cx.error_call_bytes(Some(c), &msg)
    } else if i.c != 0 && v.profile == Profile::Bc {
        // the expression bcEval is at, for error()
        // (R_getBCInterpreterExpression)
        // SAFETY: a constant of the rooted code object.
        unsafe { cx.set_bc_expression(v.k(i.c)) };
        let e = cx.error_bytes(&msg);
        // SAFETY: R_NilValue.
        unsafe { cx.set_bc_expression(cx.nil().sexp()) };
        e
    } else {
        cx.error_bytes(&msg)
    }
}

// R: eval.c:check_stack_balance
#[cold]
#[inline(never)]
fn pp_imbalance(cx: &Cx, act: &Act, prim: Sexp, off: i32, cpp: i32) {
    // SAFETY: a primitive of this isolate.
    let name = unsafe { crate::prims::def(cx, prim) }.name;
    let save = act.depth + act.e0 + off + cpp;
    cx.check_stack_balance(name.as_bytes(), robigo_rtcore::PpSave { save, cpp });
}

#[inline(always)]
#[track_caller]
fn clear_operands(act: &Act, i: &Ins, pc: usize) {
    if i.fl & F_CLR_B != 0 && i.b != i.a {
        act.kill(i.b, pc as u32 - 1);
    }
    if i.fl & F_CLR_C != 0 && i.c != i.a {
        act.kill(i.c, pc as u32 - 1);
    }
}

/// bcEval's scalar math ([`Op::Math1`]) of kind `kind` on the operands
/// `x` (and `y`), read as bcStackScalar reads them: the value and whether
/// it warns "NaNs produced"; None for the builtin. `SQRT` and `EXP` take a
/// double or a non-NA integer; `MATH1`, `LOG` and `LOGBASE` a double or an
/// integer as a double, NA too (bcStackScalarReal). A NaN of a NaN operand
/// is that operand; of others it warns.
// R: eval.c:FastMath1, DO_MATH1, DO_LOG, DO_LOGBASE, bcStackScalarReal
fn math1_fast(kind: u16, x: Option<Num>, y: Option<Num>) -> Option<(f64, bool)> {
    use robigo_rtbuiltins::kernel::arith::{NA_INTEGER, NA_REAL};
    let real = |n: Option<Num>| match n {
        Some(Num::Real(d)) => Some(d),
        Some(Num::Int(i)) => Some(if i == NA_INTEGER { NA_REAL } else { i as f64 }),
        _ => None,
    };
    let of = |v: f64, a: f64| if v.is_nan() { if a.is_nan() { (a, false) } else { (v, true) } } else { (v, false) };
    match kind {
        MATH_SQRT | MATH_EXP => {
            let f = if kind == MATH_SQRT { f64::sqrt } else { f64::exp };
            match x? {
                Num::Real(a) => Some(of(f(a), a)),
                Num::Int(i) if i != NA_INTEGER => {
                    let v = f(i as f64);
                    Some((v, v.is_nan()))
                }
                _ => None,
            }
        }
        MATH_LOG => {
            let a = real(x)?;
            Some(of(robigo_rtbuiltins::math::bc_log(a), a))
        }
        MATH_LOGBASE => {
            let (a, b) = (real(x)?, real(y)?);
            let v = robigo_rtbuiltins::math::bc_logbase(a, b);
            Some(match v.is_nan() {
                true if a.is_nan() => (a, false),
                true if b.is_nan() => (b, false),
                nan => (v, nan),
            })
        }
        k => {
            let a = real(x)?;
            let f = robigo_rtbuiltins::math::BC_MATH1.get(k as usize)?.1;
            Some(of(f(a), a))
        }
    }
}

/// [`Op::Math1`]: bcEval's scalar math on the operands' registers
/// ([`math1_fast`]), nmath's queued warnings and "NaNs produced" after it
/// ([`math1_warnings`]); else guarded single-expression vector fusion (`#380`,
/// `sqrt` on plain `REALSXP` vectors) or the builtin ([`math1_slow`]). Out of
/// `vm::run`, whose register allocation an inline arm shifted (every
/// closure-call row of perf-rt paid ~8 instructions a call).
// R: eval.c:FastMath1, DO_MATH1, DO_LOG, DO_LOGBASE
#[inline(never)]
fn math1(cx: &mut Cx, act: &mut Act, pc_after: &mut usize) -> RResult<()> {
    let pc = *pc_after - 1;
    // SAFETY: `act.obj(R_CODE)` is the live rooted code object and `pc < v.nins`.
    let mut v = unsafe { View::of(act.obj(R_CODE)) };
    // SAFETY: `pc` is the executing `Op::Math1` instruction index.
    let i = unsafe { v.at(pc) };
    // SAFETY: registers of the running activation: their objects are live, rooted.
    let (x, y) = unsafe { (num(cx, act.get(i.b)), if i.c == 2 { num(cx, act.get(i.b + 1)) } else { None }) };
    // nmath's functions queue their warnings (ML_WARNING): those of this
    // number only
    let nmath = robigo_rtbuiltins::math::BC_MATH1.get(i.g as usize).is_some_and(|e| e.2);
    if nmath {
        robigo_rtbuiltins::math::take_nmath_warnings();
    }
    let Some((val, warn)) = math1_fast(i.g, x, y) else {
        if v.profile == Profile::Bc
            && i.c == 1
            && i.g == MATH_SQRT
            && let Some(o) = act.get(i.b).as_object()
            // SAFETY: `o` is a live rooted operand object in `act`.
            && unsafe {
                if o.is_altrep() {
                    o.is_compact_seq()
                        && robigo_rtcore::altrep::own::own_len(o) >= crate::native_jit::FUSION_MIN_LEN
                } else {
                    o.typ() == REALSXP && o.std_len() >= crate::native_jit::FUSION_MIN_LEN as isize
                }
            }
        {
            if let Some(next_pc) = crate::native_jit::Active::try_fuse_vec(cx, act, pc)? {
                *pc_after = next_pc;
                return Ok(());
            }
            // Reload `v` in case `try_fuse_vec` allocated and triggered a moving GC
            // before bailing back to the unfused path.
            // SAFETY: `act.obj(R_CODE)` is rooted across `try_fuse_vec`.
            v = unsafe { View::of(act.obj(R_CODE)) };
        }
        return math1_slow(cx, act, &v, &i, pc);
    };
    let queued = if nmath { robigo_rtbuiltins::math::take_nmath_warnings() } else { Vec::new() };
    if warn || !queued.is_empty() {
        // SAFETY: a constant of the code.
        let call = unsafe { v.k(i.e) };
        math1_warnings(cx, act, call, &queued, warn)?;
    }
    // SAFETY: an unboxed value.
    unsafe { act.set(i.a, Slot::real(val)) };
    for r in i.b..i.b + i.c {
        act.kill(r, pc as u32);
    }
    cx.set_visible(true);
    Ok(())
}

/// [`Op::Math1`]'s warnings, in bcEval's order: nmath's (`queued`, raised
/// by `MATHLIB_WARNING`'s `warning()` while the function ran, so against
/// the expression bcEval is at, the call), then "NaNs produced" if `nan`,
/// against the call (`warningcall(call, R_MSG_NA)`).
#[inline(never)]
fn math1_warnings(cx: &mut Cx, act: &Act, call: Sexp, queued: &[String], nan: bool) -> RResult<()> {
    // SAFETY: a constant of the rooted code.
    unsafe { act.scratch(R_SCRATCH, call) };
    let r = (|| {
        for w in queued {
            // SAFETY: the rooted call.
            unsafe { cx.set_bc_expression(act.obj(R_SCRATCH)) };
            let r = cx.warning(w.strip_suffix('\n').unwrap_or(w));
            // SAFETY: R_NilValue.
            unsafe { cx.set_bc_expression(cx.nil().sexp()) };
            r?;
        }
        if nan {
            cx.warning_call(Some(act.root(R_SCRATCH)), "NaNs produced")?;
        }
        Ok(())
    })();
    act.kill(R_SCRATCH, u32::MAX);
    r
}

fn math1_slow(cx: &mut Cx, act: &mut Act, v: &View, i: &Ins, pc: usize) -> RResult<()> {
    // SAFETY: constants of the code.
    let call = unsafe { v.k(i.e) };
    cx.set_eval_depth(act.depth + i.d as i32);
    pp_point(cx, act, v, pc);
    if v.profile == Profile::Bc {
        // the expression bcEval is at, for error() and warning()
        // SAFETY: a constant of the rooted code object.
        unsafe { cx.set_bc_expression(call) };
    }
    let r = if i.f != 0 {
        // SAFETY: a primitive constant of the code.
        let fun = unsafe { v.k(i.f) };
        // SAFETY: the running code's constants: live, of this isolate.
        unsafe { crate::call::call_builtin_regs(cx, act, i.a, fun, call, i.b, i.c as usize, false) }
    } else {
        // SAFETY: as above.
        unsafe {
            crate::call::call_fn_regs(cx, act, i.a, robigo_rtbuiltins::math::do_log_builtin, call, i.b, i.c as usize)
        }
    };
    if v.profile == Profile::Bc {
        // SAFETY: R_NilValue.
        unsafe { cx.set_bc_expression(cx.nil().sexp()) };
    }
    r
}

/// An inlined builtin's slow path: tries guarded single-expression vector
/// fusion (`#380`) for `Op::Arith`/`Op::Arith1` on plain `REALSXP` vectors of
/// length >= `FUSION_MIN_LEN`, otherwise calls the builtin `consts[f]` with
/// the `n` operands from register `b` (boxed) for the call `consts[e]`.
#[inline(never)]
fn slow_builtin(cx: &mut Cx, act: &mut Act, pc_after: &mut usize, n: usize) -> RResult<()> {
    let pc = *pc_after - 1;
    // SAFETY: `act.obj(R_CODE)` is the live rooted code object of this activation.
    let mut v = unsafe { View::of(act.obj(R_CODE)) };
    // SAFETY: `pc` is the executing instruction index.
    let i = unsafe { v.at(pc) };
    if matches!(i.op, Op::Arith | Op::Arith1) {
        let is_fusable_vec = |s: Slot| {
            s.as_object().is_some_and(|o| {
                // SAFETY: `o` is a live rooted operand object in `act`.
                unsafe {
                    if o.is_altrep() {
                        o.is_compact_seq()
                            && robigo_rtcore::altrep::own::own_len(o) >= crate::native_jit::FUSION_MIN_LEN
                    } else {
                        o.typ() == REALSXP && o.std_len() >= crate::native_jit::FUSION_MIN_LEN as isize
                    }
                }
            })
        };
        let has_long_real = is_fusable_vec(act.get(i.b)) || (n == 2 && is_fusable_vec(act.get(i.c)));
        if !has_long_real {
            if i.op == Op::Arith && short_vec_arith(cx, act, &i)? {
                clear_operands(act, &i, pc + 1);
                cx.set_visible(true);
                return Ok(());
            }
        } else if v.profile == Profile::Bc {
            if let Some(next_pc) = crate::native_jit::Active::try_fuse_vec(cx, act, pc)? {
                *pc_after = next_pc;
                return Ok(());
            }
            // Reload `v` in case `try_fuse_vec` allocated and triggered a moving GC
            // before bailing back to the unfused path.
            // SAFETY: `act.obj(R_CODE)` is rooted across `try_fuse_vec`.
            v = unsafe { View::of(act.obj(R_CODE)) };
        }
    }
    // SAFETY: constants of the code.
    let (call, fun) = unsafe { (v.k(i.e), v.k(i.f)) };
    cx.set_eval_depth(act.depth + i.d as i32);
    pp_point(cx, act, &v, pc);
    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
    unsafe { crate::call::call_builtin_regs(cx, act, i.a, fun, call, i.b, n, false) }
}

/// `R_binary` of `+ - * /` on a plain double vector shorter than
/// `FUSION_MIN_LEN` and one of its length or a number, where the call
/// around the arithmetic would cost more than the arithmetic: the value into
/// the instruction's destination. False, with nothing done, for any other.
// R: arithmetic.c:R_binary, arithmetic.c:real_binary
#[inline(never)]
fn short_vec_arith(cx: &mut Cx, act: &Act, i: &Ins) -> RResult<bool> {
    use robigo_rtbuiltins::kernel::arith::{self as k, ArithOp, RealArg};
    let op = ArithOp::from_code(i.g as u8);
    if !matches!(op, ArithOp::Plus | ArithOp::Minus | ArithOp::Times | ArithOp::Div) {
        return Ok(false);
    }
    // the length of a plain double vector of standard storage
    let vector = |cx: &Cx, r: Reg| {
        let x = act.get(r).as_object()?;
        // SAFETY: a register's object is live.
        unsafe {
            (x.typ() == REALSXP && !x.is_altrep() && x.attrib_raw() == cx.nil().sexp()).then(|| x.std_len() as usize)
        }
    };
    let number = |r: Reg| matches!(act.get(r).tag(), Tag::Real | Tag::Int);
    let (nx, ny) = (vector(cx, i.b), vector(cx, i.c));
    let n = match (nx, ny) {
        (Some(a), Some(b)) if a == b || b == 1 => a,
        (Some(1), Some(b)) => b,
        (Some(a), None) if number(i.c) => a,
        (None, Some(b)) if number(i.b) => b,
        _ => return Ok(false),
    };
    if n == 0 || n >= crate::native_jit::FUSION_MIN_LEN {
        return Ok(false);
    }
    let (b, c) = (act.get(i.b), act.get(i.c));
    let int_operand = b.tag() == Tag::Int || c.tag() == Tag::Int;
    // (an unboxed number, copied out of its register)
    let real = |s: Slot| [s.as_real().unwrap_or(0.0)];
    let int = |s: Slot| [s.as_int().unwrap_or(0)];
    let (br, bi, cr, ci) = (real(b), int(b), real(c), int(c));
    let x = cx.retry_alloc(|cx| {
        let mut v = cx.alloc_vector::<f64>(n)?;
        let doubles = |r: Reg| {
            // SAFETY: an object register holds a live vector of doubles in
            // standard storage (`vector` above), read again here since a
            // retry follows a collection; nothing collects or writes it
            // while the kernel reads it, and the result is a fresh vector.
            act.get(r)
                .as_object()
                .map(|x| unsafe { std::slice::from_raw_parts(x.std_data() as *const f64, x.std_len() as usize) })
        };
        let is_int = |s: Slot| s.tag() == Tag::Int;
        let xs = doubles(i.b).map_or(if is_int(b) { RealArg::Int(&bi) } else { RealArg::Real(&br) }, RealArg::Real);
        let ys = doubles(i.c).map_or(if is_int(c) { RealArg::Int(&ci) } else { RealArg::Real(&cr) }, RealArg::Real);
        k::real_binary(op, xs, ys, int_operand, v.as_mut_slice());
        Ok(v.finish().as_ref().sexp())
    })?;
    // SAFETY: fresh, of this isolate; nothing collected since.
    unsafe { act.set(i.a, Slot::object(x)) };
    Ok(true)
}

/// `defineVar(sym, value, rho)` (`<-`) or `setVar(sym, value, ENCLOS(rho))`
/// (`<<-`), with register `r` (boxed) the value: bcEval's SETVAR and
/// SETVAR2, which leave R_Visible as the value left it. do_set's and a tail
/// assignment's invisibility is the code's: a SetVis, or its Ret's (cmp.R's
/// INVISIBLE).
// R: eval.c:bcEval SETVAR, SETVAR2; eval.c:do_set
fn set_var(cx: &mut Cx, act: &Act, r: Reg, sym: Sexp, super_assign: bool, slot: u16, shape: Sexp) -> RResult<()> {
    if !super_assign {
        let v = act.get(r);
        let scalar = match v.tag() {
            Tag::Real => Some(robigo_rtcore::Scalar::Real(v.as_real().unwrap())),
            Tag::Int => Some(robigo_rtcore::Scalar::Int(v.as_int().unwrap())),
            // a fresh logical (allocVector in GNU R) is bound boxed, as its own
            Tag::Logical if !v.is_fresh_logical() => Some(robigo_rtcore::Scalar::Lgl(Lgl(v.as_int().unwrap()))),
            _ => None,
        };
        // a local of the running closure: its slot, directly
        if slot != 0 {
            // SAFETY: an immortal symbol, the rooted environment and the
            // code's shape; the slot index was compiled for that shape; a
            // register's object is live.
            let stored = unsafe {
                match (scalar, v.as_object()) {
                    (Some(x), _) => cx.frame_store_scalar_raw(act.rho(), shape, slot as usize - 1, sym, x),
                    (None, Some(o)) => store_object_slot(cx, act.rho(), shape, slot as usize - 1, sym, o),
                    (None, None) => false,
                }
            };
            if stored {
                return Ok(());
            }
        }
        if let Some(x) = scalar {
            // an unboxed value stays unboxed in a slot frame's slot (N1b's
            // `define_scalar`; elsewhere it is boxed and defined)
            // SAFETY: an immortal symbol.
            let s = unsafe { act.scratch(R_SCRATCH, sym) };
            let res = cx.define_scalar(s, x, act.root(R_ENV));
            act.kill(R_SCRATCH, u32::MAX);
            res?;
            return Ok(());
        }
    }
    boxed(cx, act, r)?;
    // SAFETY: an immortal symbol.
    let s = unsafe { act.scratch(R_SCRATCH, sym) };
    let res = if super_assign {
        // SAFETY: ENCLOS of the live environment.
        let enclos = unsafe { act.scratch(R_SCRATCH2, robigo_heap::env::enclos(act.rho())) };
        if cx.has_frame_event_hook() {
            cx.emit_frame_event(robigo_rtcore::FrameEvent::FrameReflect {
                env: enclos.bind(cx),
                op: robigo_rtcore::FrameReflectOp::Assign,
            });
            cx.emit_frame_event(robigo_rtcore::FrameEvent::SideEffect);
        }
        cx.set_var(s, act.root(r), enclos)
    } else {
        cx.define_var(s, act.root(r), act.root(R_ENV))
    };
    act.kill(R_SCRATCH, u32::MAX);
    act.kill(R_SCRATCH2, u32::MAX);
    res?;
    Ok(())
}

/// [`Cx::frame_store_object_raw`] for [`set_var`], out of `run`'s way (an
/// inline object store cost every call row two instructions).
///
/// # Safety
/// As for [`Cx::frame_store_object_raw`].
#[inline(never)]
unsafe fn store_object_slot(cx: &Cx, rho: Sexp, shape: Sexp, index: usize, sym: Sexp, o: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe { cx.frame_store_object_raw(rho, shape, index, sym, o) }
}

// R: eval.c:asLogicalNoNA
#[cold]
#[inline(never)]
fn boundary(cx: &mut Cx, act: &Act, i: Ins, pc: usize) -> RResult<usize> {
    // SAFETY: the code register holds the running code object.
    let v = unsafe { View::of(act.obj(R_CODE)) };
    // SAFETY: the code register holds the running code object; `act.rho()` is live.
    let stale = !cx.code_is_current(unsafe { crate::code::stamp(act.obj(R_CODE)) }, true, false);
    // SAFETY: `act.rho()` is the activation's live environment.
    let rho_dbg = unsafe { act.rho().extra() & robigo_heap::extra::env::DEBUG != 0 };
    // Both RDEBUG save (`c == 0`) and restore (`c == 1`) must always run so
    // the restore never reads an uninitialized/poisoned slot when another frame
    // holds a debug flag.
    if !stale && !rho_dbg && !(i.op == Op::Resume && i.e == NO_CONST) {
        return Ok(pc);
    }
    cx.set_eval_depth(act.depth + i.d as i32 - 1);
    if i.op == Op::Resume {
        if i.e == NO_CONST {
            if i.c == 1 {
                // R: eval.c:2883: restore RDEBUG(rho) saved before `for`'s sequence eval.
                let saved = act.get(i.a).as_int() == Some(1);
                // SAFETY: `act.rho()` is the activation's live ENVSXP.
                unsafe {
                    let rho = act.rho();
                    let ex = rho.extra();
                    let was = ex & robigo_heap::extra::env::DEBUG != 0;
                    if was != saved {
                        rho.set_extra(if saved {
                            ex | robigo_heap::extra::env::DEBUG
                        } else {
                            ex & !robigo_heap::extra::env::DEBUG
                        });
                        cx.adjust_debug_count(saved);
                    }
                }
                if saved {
                    cx.adjust_debug_count(false);
                }
                return Ok(i.target());
            }
            // Save RDEBUG(rho) before `for`'s sequence expression runs.
            let on = act.root(R_ENV).bind(cx).rdebug();
            if on {
                // Keep `ast_resume_floor` active until the matching restore at loop exit.
                cx.adjust_debug_count(true);
            }
            // SAFETY: an unboxed integer into a register of this activation.
            unsafe { act.set(i.a, Slot::int(i32::from(on))) };
            return Ok(i.target());
        }
        if i.c == 2 || i.c == 3 {
            if act.root(R_ENV).bind(cx).rdebug() && !cx.current_browserfinish() {
                // SAFETY: a constant of the rooted code object.
                let raw = unsafe { v.k(i.e) };
                let (stmt, sr) = if i.b == 1 {
                    // SAFETY: `raw` is `(stmt . srcref)` made by `if_step` / `while_step`.
                    (unsafe { raw.car() }, Some(unsafe { raw.cdr() }))
                } else {
                    (raw, None)
                };
                cx.scope(|cx, s| {
                    // SAFETY: `stmt` is kept live by the rooted code object.
                    let stmt = s.root(cx, unsafe { Ref::from_sexp(stmt, cx) });
                    let saved = if let Some(sr) = sr
                        && cx.srcref() == cx.nil()
                    {
                        let prev = s.root(cx, cx.srcref());
                        // SAFETY: `sr` is kept live by the rooted code object.
                        cx.set_srcref(unsafe { Ref::from_sexp(sr, cx) });
                        Some(prev)
                    } else {
                        None
                    };
                    let r = crate::debug::debug_step(cx, stmt, stmt, act.root(R_ENV), i.c == 3);
                    if let Some(prev) = saved {
                        cx.set_srcref(prev.bind(cx));
                    }
                    r
                })?;
            }
            return Ok(i.target());
        }
        // SAFETY: constants of the code.
        let (prev, block_e) = if i.c == 4 || i.c == 5 {
            // SAFETY: `v.k(i.e)` is the `(prev . block_e)` pair for large blocks.
            let pair = unsafe { v.k(i.e) };
            // SAFETY: `pair` is a live cons cell of the rooted code object.
            (unsafe { pair.car() }, Some(unsafe { pair.cdr() }))
        } else {
            // SAFETY: `i.e` is a verified constant index of the code.
            let prev = unsafe { v.k(i.e) };
            let block_e = if i.c >= 6 && i.c & 2 != 0 {
                // SAFETY: `i.c >> 2` is a verified constant index of the code.
                Some(unsafe { v.k(i.c >> 2) })
            } else {
                None
            };
            (prev, block_e)
        };
        resume_begin(cx, act, prev, block_e, i.b, i.a, (i.c & 1) != 0)?;
        return Ok(i.target());
    }
    // SAFETY: constants of the code.
    let (body, cond) = unsafe { (v.k(i.e), (i.c != NO_CONST).then(|| (v.k(i.b), v.k(i.c)))) };
    let is_repeat = i.c == NO_CONST && i.b == 1;
    Ok(if resume_iteration(cx, act, body, cond, i.a, is_repeat)? { i.target() } else { i.target() + 1 })
}

/// [`Op::Resume`]: the rest of a `{` as GNU R's `do_begin` runs it, from
/// the cell after `prev` (re-read after each statement: the list is live),
/// the value so far in register `val` ([`NO_REG`]: NULL); the last value
/// into `dst`. `assign`: the statement done was an assignment, so when no
/// statement follows its value is invisible (do_set's; the code leaves it
/// to this point).
// R: eval.c:do_begin
#[cold]
#[inline(never)]
fn resume_begin(
    cx: &mut Cx,
    act: &Act,
    prev: Sexp,
    block_e: Option<Sexp>,
    val: Reg,
    dst: Reg,
    assign: bool,
) -> RResult<()> {
    // SAFETY: `prev` is a cell of the source, a constant of the rooted code.
    if assign && unsafe { prev.cdr().typ() } != LISTSXP {
        cx.set_visible(false);
    }
    if val == NO_REG {
        let nil = cx.nil().sexp();
        // SAFETY: R_NilValue into a register of this activation.
        unsafe { act.set(dst, Slot::object(nil)) };
    } else if val != dst {
        // SAFETY: a copy of a register of this activation.
        unsafe { act.set(dst, act.get(val)) };
        act.kill(val, u32::MAX);
    }
    cx.scope(|cx, s| {
        // SAFETY: `prev` and `block_e` are constants of the rooted code object.
        let cur = s.root(cx, unsafe { Ref::from_sexp(prev.cdr(), cx) });
        let (sr_root, mut stmt_idx) = match block_e {
            // SAFETY: `be` and `prev` are constants of the rooted code object.
            Some(be) => unsafe {
                let sr = robigo_rtbuiltins::attrib::get_value(Ref::from_sexp(be, cx), b"srcref");
                if let Some(sr) = sr {
                    let mut idx = 1usize;
                    let mut walk = be;
                    while walk != prev && matches!(walk.typ(), LANGSXP | LISTSXP) {
                        walk = walk.cdr();
                        idx += 1;
                    }
                    (Some(s.root(cx, sr)), idx)
                } else {
                    (None, 0)
                }
            },
            None => (None, 0),
        };
        let saved_srcref = sr_root.map(|_| s.root(cx, cx.srcref()));
        let res = (|| -> RResult<()> {
            while cur.bind(cx).as_cons().is_some() {
                if let Some(sr) = sr_root {
                    let sref = sr
                        .bind(cx)
                        .as_vector::<Ref<'_>>()
                        .and_then(|v| (stmt_idx < v.len()).then(|| v.get(stmt_idx)))
                        .unwrap_or_else(|| cx.nil());
                    cx.set_srcref(sref);
                    stmt_idx += 1;
                }
                // (a scope per statement: a statement done is not kept alive)
                cx.scope(|cx, s| {
                    let e = s.root(cx, cur.bind(cx).as_cons().unwrap().car());
                    if act.root(R_ENV).bind(cx).rdebug() && !cx.current_browserfinish() {
                        crate::debug::debug_step(cx, e, e, act.root(R_ENV), false)?;
                    }
                    crate::eval::eval(cx, e, act.root(R_ENV), act.out(dst))
                })?;
                cur.replace_with(cx, |cx| Ok(cur.bind(cx).as_cons().map_or(cx.nil(), |c| c.cdr())))?;
            }
            Ok(())
        })();
        if let Some(prev_sr) = saved_srcref {
            cx.set_srcref(prev_sr.bind(cx));
        }
        res
    })
}

// R: eval.c:do_for, do_while, do_repeat
#[cold]
#[inline(never)]
fn resume_iteration(
    cx: &mut Cx,
    act: &Act,
    body: Sexp,
    cond: Option<(Sexp, Sexp)>,
    r: Reg,
    is_repeat: bool,
) -> RResult<bool> {
    cx.scope(|cx, s| {
        // all rooted before anything runs: an evaluation may move them
        // SAFETY: constants of the rooted code object.
        let body = s.root(cx, unsafe { Ref::from_sexp(body, cx) });
        // SAFETY: as above.
        let cond = cond.map(|(a, c)| unsafe { (s.root(cx, Ref::from_sexp(a, cx)), s.root(cx, Ref::from_sexp(c, cx))) });
        if let Some((args, call)) = cond {
            if act.root(R_ENV).bind(cx).rdebug() && !cx.current_browserfinish() {
                let cond_expr = s.root(cx, args.bind(cx).as_cons().unwrap().car());
                crate::debug::debug_step(cx, call, cond_expr, act.root(R_ENV), true)?;
            }
            // the condition `CAR(args)`, read now, in a scope of its own: as
            // in do_while, nothing of its evaluation stays protected while
            // the body runs
            let go = cx.scope(|cx, s| {
                let cond = s.root(cx, args.bind(cx).as_cons().unwrap().car());
                crate::eval::eval(cx, cond, act.root(R_ENV), act.out(r))
                    .and_then(|()| as_logical_no_na(cx, act, r, call.bind(cx).sexp()))
            });
            act.kill(r, u32::MAX);
            if !go? {
                return Ok(false);
            }
        }
        if !is_repeat
            && !crate::debug::body_has_braces(cx, body.bind(cx))
            && act.root(R_ENV).bind(cx).rdebug()
            && !cx.current_browserfinish()
        {
            crate::debug::debug_step(cx, body, body, act.root(R_ENV), false)?;
        }
        let res = crate::eval::eval(cx, body, act.root(R_ENV), act.out(r));
        act.kill(r, u32::MAX);
        res?;
        Ok(true)
    })
}

#[cold]
#[inline(never)]
fn uninit_reg_error(cx: &mut Cx, msg: &str) -> robigo_rtcore::RError {
    cx.error(msg)
}

fn as_logical_no_na(cx: &mut Cx, act: &Act, r: Reg, call: Sexp) -> RResult<bool> {
    let s = act.get(r);
    let (cond, len, is_lgl) = match s.tag() {
        Tag::Logical => (s.as_int().unwrap(), 1, true),
        Tag::Int => (s.as_int().unwrap(), 1, false),
        Tag::Real => (ops::as_lgl(Num::Real(s.as_real().unwrap())), 1, false),
        _ => {
            let Some(o) = s.as_object() else {
                return Err(uninit_reg_error(cx, "robigo: uninitialized register in condition"));
            };
            // SAFETY: a register's object is live.
            let x = unsafe { Ref::from_sexp(o, cx) };
            let len = match x.len() {
                Some(n) => n,
                None if x.needs_rooted_altrep() => return as_logical_no_na_package_altrep(cx, act, r, call),
                None => match x.sexptype() {
                    NILSXP => 0,
                    LISTSXP | LANGSXP | DOTSXP => {
                        let mut n = 0usize;
                        let mut c = x;
                        while let Some(cell) = c.as_cons() {
                            n += 1;
                            c = cell.cdr();
                        }
                        n
                    }
                    ENVSXP => match x.view() {
                        robigo_rtcore::View::Env(e) => cx.frame_bindings(e, true).map_or(1, |b| b.len()),
                        _ => 1,
                    },
                    _ => 1,
                },
            };
            if len > 1 {
                // SAFETY: a live constant.
                let c = unsafe { act.scratch(R_SCRATCH, call) };
                return Err(cx.error_call(Some(c), "the condition has length > 1"));
            }
            let cond = if len == 0 { ops::NA_LOGICAL } else { as_logical(cx, x) };
            (cond, len, x.sexptype() == LGLSXP)
        }
    };
    if cond == ops::NA_LOGICAL {
        let msg = if len == 0 {
            "argument is of length zero"
        } else if is_lgl {
            "missing value where TRUE/FALSE needed"
        } else {
            "argument is not interpretable as logical"
        };
        // SAFETY: a live constant.
        let c = unsafe { act.scratch(R_SCRATCH, call) };
        return Err(cx.error_call(Some(c), msg));
    }
    Ok(cond != 0)
}

// R: coerce.c:asLogical2 (checking = 0)
pub(crate) fn as_logical(cx: &Cx, x: Ref<'_>) -> i32 {
    use robigo_rtcore::View as V;
    match x.view() {
        V::Lgl(v) => v.get(0).0,
        V::Int(v) => ops::as_lgl(Num::Int(v.get(0))),
        V::Real(v) => ops::as_lgl(Num::Real(v.get(0))),
        V::Cplx(v) => {
            let c = v.get(0);
            if c.r.is_nan() || c.i.is_nan() { ops::NA_LOGICAL } else { (c.r != 0.0 || c.i != 0.0) as i32 }
        }
        V::Str(v) => logical_from_string(cx, v.get(0)),
        V::Raw(v) => (v.get(0) != 0) as i32,
        V::Char(c) => logical_from_string(cx, c),
        _ => ops::NA_LOGICAL,
    }
}

#[cold]
#[inline(never)]
fn as_logical_no_na_package_altrep(cx: &mut Cx, act: &Act, r: Reg, call: Sexp) -> RResult<bool> {
    let is_lgl = act.root(r).bind(cx).sexptype() == LGLSXP;
    let len = cx.altrep_length(act.root(r))?;
    if len > 1 {
        // SAFETY: a live constant.
        let c = unsafe { act.scratch(R_SCRATCH, call) };
        return Err(cx.error_call(Some(c), "the condition has length > 1"));
    }
    let cond = if len == 0 { ops::NA_LOGICAL } else { as_logical_package_altrep(cx, act.root(r))? };
    if cond == ops::NA_LOGICAL {
        let msg = if len == 0 {
            "argument is of length zero"
        } else if is_lgl {
            "missing value where TRUE/FALSE needed"
        } else {
            "argument is not interpretable as logical"
        };
        // SAFETY: a live constant.
        let c = unsafe { act.scratch(R_SCRATCH, call) };
        return Err(cx.error_call(Some(c), msg));
    }
    Ok(cond != 0)
}

#[cold]
#[inline(never)]
fn and_or_operand_package_altrep(cx: &mut Cx, act: &Act, r: Reg, call: Sexp) -> RResult<i32> {
    let len = cx.altrep_length(act.root(r))?;
    if len < 1 {
        return Ok(ops::NA_LOGICAL);
    }
    if len > 1 {
        let msg = format!("'length = {len}' in coercion to 'logical(1)'");
        // SAFETY: a live constant.
        let c = unsafe { act.scratch(R_SCRATCH, call) };
        return Err(cx.error_call(Some(c), &msg));
    }
    as_logical_package_altrep(cx, act.root(r))
}

// R: coerce.c:asLogical2
#[cold]
#[inline(never)]
fn as_logical_package_altrep(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    match x.bind(cx).sexptype() {
        LGLSXP => cx.altlogical_elt(x, 0),
        INTSXP => Ok(ops::as_lgl(Num::Int(cx.altinteger_elt(x, 0)?))),
        REALSXP => Ok(ops::as_lgl(Num::Real(cx.altreal_elt(x, 0)?))),
        CPLXSXP => {
            let c = cx.altcomplex_elt(x, 0)?;
            Ok(if c.r.is_nan() || c.i.is_nan() { ops::NA_LOGICAL } else { (c.r != 0.0 || c.i != 0.0) as i32 })
        }
        RAWSXP => Ok((cx.altraw_elt(x, 0)? != 0) as i32),
        STRSXP => cx.scope(|cx, s| {
            let ch = s.capture(cx, |cx, o| cx.altstring_elt_root(x, 0, o))?;
            let Some(c) = ch.bind(cx).as_char() else {
                return Err(cx.error("robigo: an ALTSTRING's Elt method returned a non-CHARSXP"));
            };
            Ok(logical_from_string(cx, c))
        }),
        _ => Ok(ops::NA_LOGICAL),
    }
}

// R: coerce.c:LogicalFromString, util.c:StringTrue
fn logical_from_string(cx: &Cx, c: robigo_rtcore::Char<'_>) -> i32 {
    if c == cx.na_string() {
        return ops::NA_LOGICAL;
    }
    match c.bytes() {
        b"T" | b"True" | b"TRUE" | b"true" => 1,
        b"F" | b"False" | b"FALSE" | b"false" => 0,
        _ => ops::NA_LOGICAL,
    }
}

// R: logic.c:do_logic2
fn and_or_operand(cx: &mut Cx, act: &Act, r: Reg, call: Sexp, op: u16, first: bool) -> RResult<i32> {
    let s = act.get(r);
    match s.tag() {
        Tag::Logical | Tag::Int => return Ok(ops::as_lgl(Num::Int(s.as_int().unwrap()))),
        Tag::Real => return Ok(ops::as_lgl(Num::Real(s.as_real().unwrap()))),
        _ => {}
    }
    // Fast path for a standard length-1 LGLSXP (e.g. boxed TRUE/FALSE defaults).
    let Some(o) = s.as_object() else {
        return Err(uninit_reg_error(cx, "robigo: uninitialized register in logical operand"));
    };
    // SAFETY: live object header; standard length-1 LGLSXP has an i32 at std_data.
    if unsafe { o.typ() == LGLSXP && !o.is_altrep() && o.std_len() == 1 } {
        // SAFETY: `o` is a live standard LGLSXP of length 1.
        return Ok(unsafe { *(o.std_data() as *const i32) });
    }
    and_or_operand_boxed(cx, act, r, call, op, first)
}

#[cold]
#[inline(never)]
fn and_or_operand_boxed(cx: &mut Cx, act: &Act, r: Reg, call: Sexp, op: u16, first: bool) -> RResult<i32> {
    // SAFETY: a register's object is live.
    let x = unsafe { Ref::from_sexp(act.obj(r), cx) };
    let opname = if op == 1 { "&&" } else { "||" };
    // isNumber: integer (not a factor), logical, double, complex
    let number = match x.sexptype() {
        INTSXP => !inherits(cx, x, b"factor"),
        LGLSXP | REALSXP | CPLXSXP => true,
        _ => false,
    };
    if !number {
        let which = if first { 'x' } else { 'y' };
        let msg = format!("invalid '{which}' type in 'x {opname} y'");
        // SAFETY: a live constant.
        let c = unsafe { act.scratch(R_SCRATCH, call) };
        return Err(cx.error_call(Some(c), &msg));
    }
    let len = match x.len() {
        Some(n) => n,
        None if x.needs_rooted_altrep() => return and_or_operand_package_altrep(cx, act, r, call),
        None => 0,
    };
    if len < 1 {
        return Ok(ops::NA_LOGICAL);
    }
    if len > 1 {
        let msg = format!("'length = {len}' in coercion to 'logical(1)'");
        // SAFETY: a live constant.
        let c = unsafe { act.scratch(R_SCRATCH, call) };
        return Err(cx.error_call(Some(c), &msg));
    }
    Ok(as_logical(cx, x))
}

pub fn inherits(cx: &Cx, x: Ref<'_>, what: &[u8]) -> bool {
    if !x.is_object() {
        return false;
    }
    let mut a = match x.attrib() {
        Some(a) => a,
        None => return false,
    };
    while let Some(c) = a.as_cons() {
        if let Some(t) = c.tag().as_sym()
            && t.name_bytes() == b"class"
        {
            if let Some(v) = c.car().as_vector::<robigo_rtcore::Char<'_>>() {
                return v.as_slice().unwrap_or(&[]).iter().any(|s| s.bytes() == what && *s != cx.na_string());
            }
            return false;
        }
        a = c.cdr();
    }
    false
}

/// MkClosure's srcref (keep.source = TRUE): the new closure in register
/// `a` gets the "srcref" attribute `consts[ks]` when that is not NULL, as
/// do_function and MAKECLOSURE set it. The very constant, no copy (the
/// translation cache replays it from the record's own pool).
// R: eval.c:do_function, MAKECLOSURE
#[cold]
#[inline(never)]
fn closure_srcref(cx: &mut Cx, act: &Act, a: Reg, ks: u16) -> RResult<()> {
    cx.retry_alloc(|cx| {
        // SAFETY: the closure is rooted in register `a`, the srcref is a
        // constant of the rooted code; a fresh closure has no attributes.
        unsafe {
            let srcref = View::of(act.obj(R_CODE)).k(ks);
            if srcref == cx.nil().sexp() {
                return Ok(());
            }
            let sym = cx.install(b"srcref")?.as_ref().sexp();
            let node = cx.alloc_node_raw(LISTSXP, srcref, cx.nil().sexp(), sym)?;
            act.obj(a).set_attrib(node);
            Ok(())
        }
    })
}

/// `mkCLOSXP(formals, body, rho)` into register `a`, the formals and body
/// the code's constants `kf` and `kb` (read afresh on each attempt: a
/// refused allocation collects).
// R: dstruct.c:mkCLOSXP
fn mk_closure(cx: &mut Cx, act: &Act, i: Ins) -> RResult<()> {
    // (the instruction whole: its fields read here, not at the call)
    let (a, kf, kb, kc, ks) = (i.a, i.e, i.f, i.c, i.b);
    // SAFETY: the rooted code object's constant.
    let body = unsafe { View::of(act.obj(R_CODE)).k(kb) };
    // (do_function's mkCLOSXP check; MAKECLOSURE's body is the code
    // object, which it accepts whatever the source body is)
    // R: eval.c:do_function, bcEval MAKECLOSURE; memory.c:mkCLOSXP
    // SAFETY: as above.
    if kc == 0 && matches!(unsafe { body.typ() }, CLOSXP | BUILTINSXP | SPECIALSXP | DOTSXP | ANYSXP) {
        return Err(cx.error("invalid body argument for 'function'"));
    }
    let x = cx.retry_alloc(|cx| {
        // SAFETY: the formals and body are constants of the rooted code, the
        // environment is rooted; nothing collects in this interval.
        unsafe {
            let v = View::of(act.obj(R_CODE));
            cx.alloc_node_raw(CLOSXP, v.k(kf), v.k(kb), act.rho())
        }
    })?;
    // SAFETY: fresh, of this isolate; the code is a constant of the rooted
    // code object, compiled for the closure's formals and body.
    unsafe {
        if kc != 0 {
            crate::jit::set_compiled(x, View::of(act.obj(R_CODE)).k(kc));
        }
        act.set(a, Slot::object(x));
    }
    if ks != 0 {
        closure_srcref(cx, act, a, ks)?;
    }
    Ok(())
}

// R: eval.c:DO_BASEGUARD, SymbolValue
fn base_guard(cx: &mut Cx, act: &Act, r: Reg, call: Sexp, trace_builtin: bool) -> RResult<bool> {
    // SAFETY: a constant call of the rooted code: its head is a symbol.
    let sym = unsafe { call.car() };
    // both found without running code: one compare (when a traced primitive
    // may be active, take the slow path so `trace_builtin` fires even in
    // package namespaces whose enclosing chain does not pass through globalenv)
    if !(trace_builtin && cx.any_fun_trace()) {
        // SAFETY: an immortal symbol and the rooted environment; base is
        // immortal.
        unsafe {
            let base = cx.base_env().sexp();
            if let (Some(f), robigo_rtcore::RawBinding::Value(b)) =
                (cx.fun_lookup_raw(sym, act.rho()), cx.var_lookup_raw(sym, base))
            {
                let b = if b.typ() == PROMSXP && b.promise_tag() == 0 { b.car() } else { b };
                if b != cx.unbound().sexp() {
                    return Ok(f == b);
                }
            }
        }
    }
    base_guard_slow(cx, act, r, sym, call, trace_builtin)
}

#[cold]
#[inline(never)]
fn base_guard_slow(cx: &mut Cx, act: &Act, r: Reg, sym: Sexp, call: Sexp, trace_builtin: bool) -> RResult<bool> {
    // findFun (it may force a promise), then base's value (forced)
    // SAFETY: the running code's constants (or rooted values): live, of this isolate.
    unsafe { crate::call::find_fun_notrace(cx, act, r, sym, call) }?;
    let same = cx.scope(|cx, s| {
        let o = s.out(cx);
        let v = o.root();
        let base = s.root(cx, cx.base_env());
        // SAFETY: the running code's constants (or rooted values): live, of this isolate.
        unsafe { crate::eval::symbol_value(cx, sym, base, o) }?;
        Ok(v.bind(cx).sexp() == act.obj(r))
    })?;
    // R: eval.c:7952 (GETBUILTIN guarded by BASEGUARD traces live RTRACE before
    // argument evaluation)
    if same && trace_builtin {
        // SAFETY: `act.obj(r)` is the live resolved function in register `r`.
        if unsafe { act.obj(r).extra() & robigo_heap::extra::prim::TRACE != 0 } {
            // SAFETY: `sym` is an immortal symbol.
            unsafe { crate::call::trace_call_raw(cx, act, sym, true) }?;
        }
    }
    act.kill(r, u32::MAX);
    Ok(same)
}

// R: eval.c:DO_STARTDISPATCH_N, DO_STARTDISPATCH, tryDispatch
fn start_subset(cx: &mut Cx, act: &Act, dst: Reg, r: Reg, call: Sexp, sub2: bool) -> RResult<bool> {
    // SAFETY: a constant of the rooted code, kept where a collection
    // updates it.
    unsafe { act.scratch(R_SCRATCH, call) };
    let x = boxed(cx, act, r)?;
    // SAFETY: a register's object is live.
    if !unsafe { Ref::from_sexp(x, cx) }.is_object() {
        act.kill(R_SCRATCH, u32::MAX);
        return Ok(false);
    }
    let generic = if sub2 { "[[" } else { "[" };
    let done = cx.scope(|cx, s| {
        let out = act.out(dst);
        crate::bcassign::dispatch(cx, s, generic, act.root(R_SCRATCH), act.root(r), act.root(R_ENV), &out)
    });
    act.kill(R_SCRATCH, u32::MAX);
    if matches!(done, Ok(true)) {
        act.kill(r, u32::MAX);
    }
    done
}

const NA_INTEGER: i32 = i32::MIN;

// R: eval.c:bcStackIndex
fn stack_index(act: &Act, r: Reg) -> i64 {
    let s = act.get(r);
    match s.tag() {
        Tag::Int => s.as_int().map_or(-1, |i| if i != NA_INTEGER { i as i64 } else { -1 }),
        Tag::Real => s.as_real().map_or(-1, real_index),
        Tag::Object => {
            let x = s.as_object().unwrap();
            // SAFETY: a register's object is live; its length and data are
            // read only once it is an integer or double vector in standard
            // storage.
            unsafe {
                // IS_SCALAR(idx, INTSXP | REALSXP): the type first, then
                // the length; an ALTREP index is never IS_SCALAR (only
                // allocVector3 sets the scalar bit)
                let t = x.typ();
                if !matches!(t, INTSXP | REALSXP) || x.is_altrep() || x.std_len() != 1 {
                    return -1;
                }
                if t == INTSXP {
                    let i = *(x.std_data() as *const i32);
                    if i != NA_INTEGER { i as i64 } else { -1 }
                } else {
                    real_index(*(x.std_data() as *const f64))
                }
            }
        }
        _ => -1,
    }
}

fn real_index(d: f64) -> i64 {
    const R_XLEN_T_MAX: f64 = 4503599627370496.0;
    if !d.is_nan() && d <= R_XLEN_T_MAX && d > 0.0 { d as i64 } else { -1 }
}

/// bcEval's `DO_VECSUBSET` and `VECSUBSET_PTR`'s `DO_FAST_VECELT`: `x[i]`
/// or `x[[i]]` (`sub2`) with the vector `x` in register `base` and one
/// scalar index in `base + 1`, without the default. It applies to a vector
/// of type REAL, INT, LGL, CPLX, RAW or VECSXP; for `[`, the vector must
/// have no attributes, or only `dim` (`FAST_VECELT_OK`). The index must be
/// in range. A REAL, INT or LGL element goes into `dst` unboxed. A CPLX or
/// RAW element is a new scalar. A list element is the element itself for
/// `[[`, a new list of one for `[`. True when it did that; false leaves
/// the call to the default.
///
/// An ALTREP vector takes the default too. GNU R's fast path reads one
/// through its class's `Elt` method; here no ALTREP method runs from the
/// byte-code loop, and the default gives the same values.
// R: eval.c:DO_VECSUBSET, VECSUBSET_PTR, DO_FAST_VECELT, FAST_VECELT_OK
#[inline(never)]
fn vec_subset_fast(cx: &mut Cx, act: &Act, dst: Reg, base: Reg, sub2: bool) -> RResult<bool> {
    use robigo_rtcore::View as V;
    let Some(x) = act.get(base).as_object() else {
        return Ok(false);
    };
    // SAFETY: a register's object is live.
    if unsafe { x.is_altrep() && !x.is_compact_seq() } {
        return Ok(false);
    }
    let i = stack_index(act, base + 1) - 1;
    // SAFETY: a register's object is live, of this isolate.
    let xr = unsafe { Ref::from_sexp(x, cx) };
    if !sub2 {
        // FAST_VECELT_OK(vec): ATTRIB(vec) == R_NilValue, or a single `dim`
        let ok = match xr.attrib().filter(|a| a.sexptype() != NILSXP) {
            None => true,
            Some(a) => {
                a.as_cons().is_some_and(|c| c.tag() == cx.sym(robigo_rtcore::RSym::Dim).into() && c.cdr() == cx.nil())
            }
        };
        if !ok {
            return Ok(false);
        }
    }
    let in_range = |n: usize| i >= 0 && (i as usize) < n;
    let k = i as usize;
    let slot = match xr.view() {
        V::Real(v) if in_range(v.len()) => Slot::real(v.get(k)),
        V::Int(v) if in_range(v.len()) => Slot::int(v.get(k)),
        V::Lgl(v) if in_range(v.len()) => Slot::logical(v.get(k).0),
        // VECTOR_ELT(vec, i) for `[[`: the element itself (RAISE_NAMED
        // changes no count)
        // SAFETY: a live element of the list a register keeps.
        V::List(v) if sub2 && in_range(v.len()) => unsafe { Slot::object(v.get(k).sexp()) },
        // ScalarComplex, ScalarRaw, and mkVector1(elt) for `[`: the
        // operands stay rooted in their registers while it allocates
        V::Cplx(_) | V::Raw(_) | V::List(_) | V::Str(_) if in_range(xr.len().unwrap_or(0)) => {
            cx.build(act.out(dst), |cx| {
                // SAFETY: the register's live object.
                let xr = unsafe { Ref::from_sexp(act.obj(base), cx) };
                Ok(match xr.view() {
                    V::Cplx(v) => {
                        let c = v.get(k);
                        cx.alloc_with(1, |_| c)?.finish().as_ref()
                    }
                    V::Raw(v) => {
                        let b = v.get(k);
                        cx.alloc_with(1, |_| b)?.finish().as_ref()
                    }
                    V::List(v) => {
                        let e = v.get(k);
                        let mut l = cx.alloc_vector::<Ref<'_>>(1)?;
                        l.set(0, e);
                        l.finish().as_ref()
                    }
                    V::Str(v) => {
                        let c = v.get(k);
                        let mut sv = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
                        sv.set(0, c);
                        sv.finish().as_ref()
                    }
                    _ => unreachable!(),
                })
            })?;
            clear_subset_operands(cx, act, base);
            return Ok(true);
        }
        _ => return Ok(false),
    };
    // SAFETY: an unboxed value holds no object; a list element is live.
    unsafe { act.set(dst, slot) };
    clear_subset_operands(cx, act, base);
    Ok(true)
}

/// The two operand registers of a subset cleared, `R_Visible` on: what
/// `DFVE_NEXT` leaves (`R_BCNodeStackTop--`, `R_Visible = TRUE`).
fn clear_subset_operands(cx: &mut Cx, act: &Act, base: Reg) {
    act.kill(base, u32::MAX);
    act.kill(base + 1, u32::MAX);
    cx.set_visible(true);
}

/// [`vec_subset_fast`]'s commonest case, which allocates nothing: an element
/// of a plain double, integer or logical vector.
// R: eval.c:DO_FAST_VECELT
#[inline(never)]
fn vec_elt(cx: &mut Cx, act: &Act, dst: Reg, base: Reg, sub2: bool) -> bool {
    let Some(x) = act.get(base).as_object() else {
        return false;
    };
    // SAFETY: a register's object is live; the length and payload of a
    // vector in standard storage are read below its length.
    unsafe {
        let t = x.typ();
        if !matches!(t, REALSXP | INTSXP | LGLSXP) || x.is_altrep() || !sub2 && x.attrib_raw() != cx.nil().sexp() {
            return false;
        }
        let i = stack_index(act, base + 1) - 1;
        if i < 0 || i >= x.std_len() as i64 {
            return false;
        }
        let p = x.std_data();
        let slot = match t {
            REALSXP => Slot::real(*(p as *const f64).add(i as usize)),
            INTSXP => Slot::int(*(p as *const i32).add(i as usize)),
            _ => Slot::logical(*(p as *const i32).add(i as usize)),
        };
        act.set(dst, slot);
    }
    clear_subset_operands(cx, act, base);
    true
}

#[inline(never)]
fn mat_subset_fast(cx: &mut Cx, act: &Act, dst: Reg, base: Reg, sub2: bool) -> bool {
    use robigo_rtcore::View as V;
    let Some(x) = act.get(base).as_object() else {
        return false;
    };
    // SAFETY: a register's object is live.
    if unsafe { x.is_altrep() } {
        return false;
    }
    let i = stack_index(act, base + 1);
    let j = stack_index(act, base + 2);
    if i <= 0 || j <= 0 {
        return false;
    }
    // SAFETY: a register's object is live, of this isolate.
    let xr = unsafe { Ref::from_sexp(x, cx) };
    // For `[`, require only `dim` attribute (so `drop = TRUE` produces an unnamed scalar);
    // for `[[`, any attributes are fine as long as `dim` is a 2-element INTSXP.
    let dim_ref = if !sub2 {
        match xr.attrib().filter(|a| a.sexptype() != NILSXP) {
            Some(a) => match a.as_cons() {
                Some(c) if c.tag() == cx.sym(robigo_rtcore::RSym::Dim).into() && c.cdr() == cx.nil() => c.car(),
                _ => return false,
            },
            None => return false,
        }
    } else {
        match robigo_rtbuiltins::attrib::get_sym(cx, xr, robigo_rtcore::RSym::Dim) {
            Some(d) => d,
            None => return false,
        }
    };
    let Some(d) = dim_ref.as_ints() else {
        return false;
    };
    if d.len() != 2 {
        return false;
    }
    let (nrow, ncol) = (d[0] as i64, d[1] as i64);
    if i > nrow || j > ncol {
        return false;
    }
    let k = (i - 1 + nrow * (j - 1)) as usize;
    let slot = match xr.view() {
        V::Real(v) if k < v.len() => Slot::real(v.get(k)),
        V::Int(v) if k < v.len() => Slot::int(v.get(k)),
        V::Lgl(v) if k < v.len() => Slot::logical(v.get(k).0),
        _ => return false,
    };
    // SAFETY: unboxed scalar slot.
    unsafe { act.set(dst, slot) };
    act.kill(base, u32::MAX);
    act.kill(base + 1, u32::MAX);
    act.kill(base + 2, u32::MAX);
    cx.set_visible(true);
    true
}

// R: eval.c:VECSUBSET_PTR, DO_SUBSET_N, DO_DFLTDISPATCH
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn dflt_subset(
    cx: &mut Cx,
    act: &Act,
    dst: Reg,
    call: Sexp,
    base: Reg,
    n: usize,
    names: bool,
    sub2: bool,
) -> RResult<()> {
    // VECSUBSET's and VECSUBSET2's fast path: one index, no names (cmp.R
    // compiles any other form to MATSUBSET, SUBSET_N or DFLTSUBSET); `run`
    // has tried [`vec_elt`] and [`mat_subset_fast`]
    if n == 2 && !names && vec_subset_fast(cx, act, dst, base, sub2)? {
        return Ok(());
    }
    // SAFETY: as in `start_subset`.
    unsafe { act.scratch(R_SCRATCH, call) };
    let mut any_alt = false;
    for r in base..base + n as Reg {
        let x = boxed(cx, act, r)?;
        // SAFETY: a register's object is live.
        any_alt |= unsafe { x.is_altrep() };
    }
    // SAFETY: `n` object slots from `base` (and `n` name slots after them),
    // rooted by the activation for the call.
    let args = unsafe {
        let p = act.window(base, if names { 2 * n } else { n });
        robigo_rtcore::Args::from_raw(p, names.then(|| p.add(n)), n as u32, any_alt)
    };
    // the expression bcEval is at, for error() and warning()
    // SAFETY: the rooted call.
    unsafe { cx.set_bc_expression(act.obj(R_SCRATCH)) };
    let (call, rho, out) = (act.root(R_SCRATCH), act.root(R_ENV), act.out(dst));
    // (the operands stay on the node stack while the default runs, as
    // GNU R's byte code keeps the object below the call frame,
    // DO_STARTDISPATCH, and BUILTIN_CALL_FRAME_ARGS drops only the
    // argument list's links: tests/rt/assign/link-walk-subset.R)
    let r = cx.materialize_subset_args(args).and_then(|()| {
        if sub2 {
            robigo_rtbuiltins::subset::do_subset2_dflt(cx, call, args, rho, out)
        } else {
            robigo_rtbuiltins::subset::do_subset_dflt(cx, call, args, rho, out)
        }
    });
    // SAFETY: R_NilValue.
    unsafe { cx.set_bc_expression(cx.nil().sexp()) };
    for r in base..base + if names { 2 * n } else { n } as Reg {
        act.kill(r, u32::MAX);
    }
    act.kill(R_SCRATCH, u32::MAX);
    cx.set_visible(true);
    r
}

// R: eval.c:bcEval DOLLAR
fn dollar(cx: &mut Cx, act: &Act, dst: Reg, r: Reg, call: Sexp, sym: Sexp) -> RResult<()> {
    // SAFETY: a register's object, the code's constant (a symbol, or not:
    // tested) and the activation's environment are live; the value found is
    // stored at once.
    let found = unsafe {
        match act.get(r).as_object() {
            Some(x) if sym.typ() == SYMSXP => crate::inline::dollar(cx, x, sym, None, (act.rho(), None)),
            _ => None,
        }
    };
    if let Some(v) = found {
        // SAFETY: as above.
        unsafe { act.set(dst, v) };
        if dst != r {
            act.kill(r, u32::MAX);
        }
        cx.set_visible(true);
        return Ok(());
    }
    // SAFETY: constants of the rooted code, kept where a collection
    // updates them.
    unsafe {
        act.scratch(R_SCRATCH, call);
        act.scratch(R_SCRATCH2, sym);
    }
    let res = boxed(cx, act, r).and_then(|_| {
        cx.scope(|cx, s| {
            let (call, sym, x, rho) = (act.root(R_SCRATCH), act.root(R_SCRATCH2), act.root(r), act.root(R_ENV));
            crate::bcassign::dollar(cx, s, call, sym, x, rho, act.out(dst))
        })
    });
    act.kill(R_SCRATCH, u32::MAX);
    act.kill(R_SCRATCH2, u32::MAX);
    act.kill(r, u32::MAX);
    res
}

/// bcEval's `SWITCH` for the call `call`: the entry of the jump tables the
/// value in register `r` selects, given the character table's names
/// (`names`, R_NilValue for none) and the numeric table's length `ni`. A
/// string matches a name exactly, as `pmatch(STRING_ELT(value, 0), name,
/// TRUE)` compares their bytes (so NA matches "NA", unlike `do_switch`).
// R: eval.c:bcEval SWITCH
fn switch_entry(cx: &mut Cx, act: &Act, r: Reg, call: Sexp, names: Sexp, ni: usize) -> RResult<usize> {
    cx.scope(|cx, s| {
        // SAFETY: constants of the rooted code; nothing collected since
        // they were read.
        let (call, names) = unsafe { (s.root(cx, Ref::from_sexp(call, cx)), s.root(cx, Ref::from_sexp(names, cx))) };
        boxed(cx, act, r)?;
        let value = act.root(r);
        if value.bind(cx).own_class() == Some(robigo_rtcore::altrep::own::OwnClass::DeferredString) {
            cx.materialize(value)?;
        }
        let x = value.bind(cx);
        if !robigo_rtbuiltins::attrib::is_vector(x) || x.len() != Some(1) {
            return Err(cx.error_call(Some(call), "EXPR must be a length 1 vector"));
        }
        if x.sexptype() == INTSXP && robigo_rtbuiltins::attrib::inherits(x, b"factor") {
            cx.warning_call(
                Some(call),
                "EXPR is a \"factor\", treated as integer.\n Consider using 'switch(as.character( * ), ...)' instead.",
            )?;
        }
        let nc = names.bind(cx).len().unwrap_or(0);
        if value.bind(cx).sexptype() == STRSXP {
            if nc == 0 {
                if ni == 1 {
                    cx.warning_call(Some(call), "'switch' with no alternatives")?;
                    return Ok(0);
                }
                return Err(cx.error_call(Some(call), "numeric EXPR required for 'switch' without named alternatives"));
            }
            let (x, nm) = (value.bind(cx), names.bind(cx));
            let key = x.as_vector::<robigo_rtcore::Char<'_>>().unwrap().get(0).bytes();
            let nm = nm.as_vector::<robigo_rtcore::Char<'_>>().expect("robigo: switch names are a character vector");
            return Ok((0..nc - 1).find(|&i| nm.get(i).bytes() == key).unwrap_or(nc - 1));
        }
        let w = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, value)?;
        let which = if w == i32::MIN || w < 1 || w as usize > ni { ni - 1 } else { w as usize - 1 };
        if ni == 1 {
            cx.warning_call(Some(call), "'switch' with no alternatives")?;
        }
        Ok(nc + which)
    })
}

/// `R_compileAndExecute(call, rho)` for a loop the `Eval` profile meets in
/// the global environment: compiled (`Bc`) and run there at the loop's
/// evaluation depth `depth`, its value (NULL) in register `dst`; false
/// when the compiler leaves it uncompiled (it runs as it is).
// R: eval.c:R_compileAndExecute
fn top_loop(cx: &mut Cx, act: &Act, dst: Reg, call: Sexp, depth: i32) -> RResult<bool> {
    cx.scope(|cx, s| {
        // SAFETY: a constant of the rooted code.
        let c = s.root(cx, unsafe { Ref::from_sexp(call, cx) });
        let Some(code) = crate::compile::compile_top_loop(cx, c, act.root(R_ENV))? else { return Ok(false) };
        // SAFETY: fresh.
        let code = s.root(cx, unsafe { Ref::from_sexp(code, cx) });
        // bcEval runs at the loop's own depth (no `eval` of the code)
        cx.set_eval_depth(depth - 1);
        let out = act.out(dst);
        let slot = NonNull::new(out.root().as_ptr() as *mut Slot).unwrap();
        // SAFETY: rooted code and environment; an empty slot of the
        // activation.
        unsafe { exec(cx, code.bind(cx).sexp(), act.rho(), slot, false, false)? };
        Ok(true)
    })
}

/// [`Op::BcAssignTop`]: the plan `plan` run as [`Op::BcAssign`] runs it,
/// in a record its argument codes' RETURN ([`part_return`]) ends; true
/// when one did, the code's value (the RETURN's operand) then in its out
/// slot, as the code's end leaves it (bcEval's RETURN, inline in the
/// code: `goto done`, R_Visible as the operand left it).
///
/// # Safety
/// As [`crate::bcassign::run`]'s.
// R: eval.c:bcEval (RETURN)
#[cold]
#[inline(never)]
unsafe fn bc_assign_top(cx: &mut Cx, act: &mut Act, dst: Reg, rhs: Reg, plan_k: u16, super_: bool) -> RResult<bool> {
    act.protect_callers(cx);
    cx.scope(|cx, s| {
        // (the RETURN's operand: `dst` is the right-hand side's register
        // until the plan is done)
        let value = s.out(cx);
        let landed = value.root();
        let r = {
            // (the outer record restored on every path out, a panic's
            // unwinding too, as rtcore restores the record chain)
            let _outer = PartHost::save(cx);
            cx.with_hidden_target(act.root(R_ENV), Some(value), |cx, id| {
                crate::prims::state(cx).part_host.set(Some(id));
                // SAFETY: the caller's contract; `act.protect_callers(cx)` ran above.
                unsafe { crate::bcassign::run_protected(cx, act, dst, rhs, plan_k, super_) }
            })
        };
        match r {
            Ok(()) => Ok(false),
            Err(robigo_rtcore::Left::Landed(_)) => {
                // SAFETY: a live object (rooted in this scope) into the
                // empty out slot, as `Ret` writes it.
                unsafe { act.out.write(Slot::object(landed.bind(cx).sexp())) };
                Ok(true)
            }
            Err(robigo_rtcore::Left::Exit(e)) => Err(e),
        }
    })
}

struct PartHost {
    cell: std::rc::Rc<std::cell::Cell<Option<robigo_rtcore::ContextId>>>,
    outer: Option<robigo_rtcore::ContextId>,
}

impl PartHost {
    fn save(cx: &Cx) -> PartHost {
        let cell = crate::prims::state(cx).part_host.clone();
        let outer = cell.get();
        PartHost { cell, outer }
    }
}

impl Drop for PartHost {
    fn drop(&mut self) {
        self.cell.set(self.outer);
    }
}

/// A RETURN in an argument's code ([`crate::compile::Comp::part`]: a
/// complex assignment's index; [`Op::Return`]'s `g` 1): bcEval's RETURN,
/// inline in the code the argument's is part of, ends that code, at the
/// record its [`Op::BcAssignTop`] runs the plan in: the innermost one with
/// the code's environment (a plan another such code runs inside the index
/// has ended by the time this RETURN runs; a function's frame is a new
/// environment). Such a code is its step's own (`bcassign::S_PARTS`), V2's
/// and the translation's, which only that plan runs, so there is always
/// one; none is malformed code, raised loudly.
// R: eval.c:bcEval (RETURN)
#[cold]
#[inline(never)]
fn part_return(cx: &mut Cx, act: &Act, b: Reg) -> robigo_rtcore::RError {
    let rho = act.root(R_ENV);
    let host =
        crate::prims::state(cx).part_host.get().filter(|&id| cx.context(id).is_some_and(|c| c.cloenv_is(rho.bind(cx))));
    match host {
        Some(id) => cx.jump_to(id, ctxt::FUNCTION, Some(act.root(b))),
        None => cx.error("robigo: malformed code: a RETURN of an argument's code outside its complex assignment"),
    }
}

#[cold]
#[inline(never)]
fn for_prep_factor(cx: &mut Cx, act: &Act, a: Reg) -> RResult<()> {
    // R: eval.c:2787 (asCharacterFactor)
    cx.scope(|cx, s| {
        let v = act.root(a);
        let o = s.out(cx);
        let r = o.root();
        cx.build_with(o, |cx| {
            Ok(match robigo_rtbuiltins::coerce::vector::as_character_factor(cx, v.bind(cx))? {
                Ok(c) => robigo_rtcore::Built::done(c),
                Err(m) => robigo_rtcore::Built::fail(robigo_rtcore::Diag::error(m)),
            })
        })?;
        // SAFETY: `r` is a rooted fresh STRSXP of this heap.
        unsafe { act.set(a, Slot::object(r.bind(cx).sexp())) };
        Ok(())
    })
}

/// `do_for`'s set-up: the sequence is in register `a`; registers `a..a+5`
/// become (sequence or pairlist node, index, length, loop value, binding
/// cell).
// R: eval.c:do_for
#[inline(never)]
fn for_prep(cx: &mut Cx, act: &Act, a: Reg, sym: Sexp, call: Sexp) -> RResult<()> {
    let val = boxed(cx, act, a)?;
    // SAFETY: a register's object is live.
    let x = unsafe { Ref::from_sexp(val, cx) };
    if inherits(cx, x, b"factor") {
        for_prep_factor(cx, act, a)?;
    }
    let val = act.obj(a);
    // SAFETY: a register's object is live.
    let x = unsafe { Ref::from_sexp(val, cx) };
    let n = match x.sexptype() {
        NILSXP | LISTSXP | LANGSXP | DOTSXP => x.len().unwrap(),
        _ if robigo_heap::is_vector_type(x.sexptype()) => match x.len() {
            Some(n) => n,
            None => cx.altrep_length(act.root(a))?,
        },
        _ => 1,
    };
    let _ = call;
    // defineVar(sym, R_NilValue, rho)
    let nil = cx.nil().sexp();
    // SAFETY: an immortal symbol and object.
    unsafe {
        let s = act.scratch(R_SCRATCH, sym);
        let v = act.scratch(R_SCRATCH2, nil);
        let r = cx.define_var(s, v, act.root(R_ENV));
        act.kill(R_SCRATCH, u32::MAX);
        act.kill(R_SCRATCH2, u32::MAX);
        r?;
    }
    // cell = GET_BINDING_CELL(sym, rho): R_findVarLocInFrame (a slot
    // binding becomes cell-backed, as N1b's varloc does), R_NilValue for
    // base, a user database or an active binding
    // SAFETY: an immortal symbol.
    let found = unsafe {
        let s = act.scratch(R_SCRATCH, sym);
        let r = cx.find_var_loc_in_frame(act.root(R_ENV), s, act.out(a + 4));
        act.kill(R_SCRATCH, u32::MAX);
        r?
    };
    let cell = match act.get(a + 4).as_object() {
        // SAFETY: a live cell or symbol of the frame.
        Some(c) if found && unsafe { c.typ() == LISTSXP && c.gp() & (1 << 15) == 0 } => c,
        _ => nil,
    };
    // INCREMENT_LINKS(val)
    // SAFETY: a live object.
    unsafe { act.obj(a).incref() };
    // SAFETY: unboxed values, and a live cell of the frame (or nil).
    unsafe {
        act.set(a + 1, Slot::real(0.0));
        act.set(a + 2, Slot::real(n as f64));
        act.set(a + 3, Slot::object(nil));
        act.set(a + 4, Slot::object(cell));
        act.set(a + 5, Slot::object(nil));
        act.set(a + 6, Slot::real(0.0));
    }
    // one of robigo's compact sequences: read by region; a package ALTREP
    // stays in `act[a]` with fast-path chunk end `act[a + 2] = 0` and real
    // length in `act[a + 6]` so `for_step_in` routes every step into
    // `#[cold] for_next_chunk` without any ALTREP check on the hot loop path.
    // SAFETY: a live object.
    if unsafe { act.obj(a).is_altrep() } {
        // SAFETY: a live ALTREP object.
        if unsafe { act.obj(a).is_compact_seq() } {
            compact_prep(cx, act, a)?;
        } else {
            // SAFETY: unboxed f64 loop state slots.
            unsafe {
                act.set(a + 2, Slot::real(0.0));
                act.set(a + 6, Slot::real(n as f64));
            }
        }
    }
    Ok(())
}

/// The elements a `for` loop over one of robigo's compact sequences reads
/// at a time: GNU R's `ITERATE_BY_REGION` reads the class's `Get_region`
/// into a buffer as this does. A multiple of `BC_LOOP_COUNT_MASK + 1`
/// (1024), so that a chunk-relative index ticks the loop
/// (`BC_CHECK_SIGINT_LOOP`) exactly when the sequence's index does.
const FOR_CHUNK: usize = 1024;

/// [`for_prep`] of one of robigo's compact sequences: the sequence moves to
/// the loop's register `a + 5` (where [`for_refill`] reads it, and the loop's
/// count of it is dropped), and the loop reads a buffer of its elements
/// instead, one chunk at a time, through [`for_step`]'s standard path (no
/// expansion and nothing of the sequence's length allocated). One already
/// expanded is read in place: INTEGER_ELT reads the expansion.
// R: eval.c:bcEval (STARTFOR, STEPFOR), R_ext/Itermacros.h:ITERATE_BY_REGION
#[cold]
#[inline(never)]
fn compact_prep(cx: &mut Cx, act: &Act, a: Reg) -> RResult<()> {
    let seq = act.obj(a);
    // SAFETY: a live compact sequence (`for_prep` admits no other ALTREP
    // vector) of this isolate, rooted in the loop's registers.
    unsafe {
        act.set(a + 5, Slot::object(seq));
        if let Some(e) = robigo_rtcore::altrep::own::expanded(seq) {
            act.set(a, Slot::object(e));
            return Ok(());
        }
        let len = robigo_rtcore::altrep::own::own_len(seq).min(FOR_CHUNK);
        let t = seq.typ();
        let buf = cx.retry_alloc(|cx| cx.alloc_vector_raw(t, len))?;
        act.set(a, Slot::object(buf));
        fill_chunk(act, a, 0, len);
        act.set(a + 2, Slot::real(len as f64));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn for_refill(act: &Act, a: Reg) -> bool {
    let Some(seq) = act.get(a + 5).as_object() else { return false };
    // SAFETY: the sequence `compact_prep` put in the register, live and
    // rooted, or R_NilValue for another loop.
    unsafe {
        if seq.typ() == NILSXP {
            return false;
        }
        let base = (act.get(a + 6).as_real().unwrap() + act.get(a + 2).as_real().unwrap()) as usize;
        let total = robigo_rtcore::altrep::own::own_len(seq);
        if base >= total {
            return false;
        }
        if let Some(e) = robigo_rtcore::altrep::own::expanded(seq) {
            // expanded since (C's DATAPTR): the rest read in place, by the
            // sequence's own index
            act.set(a, Slot::object(e));
            act.set(a + 1, Slot::real(base as f64));
            act.set(a + 2, Slot::real(total as f64));
            act.set(a + 6, Slot::real(0.0));
            return true;
        }
        let len = (total - base).min(FOR_CHUNK);
        fill_chunk(act, a, base, len);
        act.set(a + 1, Slot::real(0.0));
        act.set(a + 2, Slot::real(len as f64));
        act.set(a + 6, Slot::real(base as f64));
    }
    true
}

/// # Safety
/// Register `a + 5` holds a live compact sequence of at least `base + len`
/// elements and register `a` a standard vector of its type, at least `len`
/// long and payload inline (`alloc_vector_raw`'s).
unsafe fn fill_chunk(act: &Act, a: Reg, base: usize, len: usize) {
    let (seq, buf) = (act.obj(a + 5), act.obj(a));
    // SAFETY: the caller's contract; only INTSXP and REALSXP have classes,
    // and the sequence is not expanded (`compact_prep` and `for_refill`
    // read an expanded one in place): its info is its elements' formula.
    unsafe {
        let (_, n1, inc) = robigo_rtcore::altrep::own::compact_info(seq);
        if seq.typ() == INTSXP {
            // an integer sequence's first element and increment (1 or -1)
            // are ints, and so is each of its elements: this one in int
            // arithmetic, which vectorizes
            let mut v = (n1 as i64 + inc as i64 * base as i64) as i32;
            let inc = inc as i32;
            let d = std::slice::from_raw_parts_mut(buf.inline_data() as *mut i32, len);
            for x in d {
                *x = v;
                // (past the last element only: an int wraps there)
                v = v.wrapping_add(inc);
            }
        } else {
            let d = buf.inline_data() as *mut f64;
            for k in 0..len {
                *d.add(k) = n1 + inc * (base + k) as f64;
            }
        }
    }
}

/// `do_for`'s iteration: bind the next element; false when done.
// R: eval.c:do_for
fn for_step(cx: &mut Cx, act: &Act, a: Reg, sym: Sexp, call: Sexp, profile: Profile) -> RResult<bool> {
    for_step_in::<true>(cx, act, a, sym, call, profile)
}

#[cold]
#[inline(never)]
fn for_next_chunk(cx: &mut Cx, act: &Act, a: Reg, sym: Sexp, call: Sexp, profile: Profile) -> RResult<bool> {
    // SAFETY: `act.obj(a)` is the live rooted loop sequence.
    if unsafe { act.obj(a).is_altrep() } {
        let i = act.get(a + 1).as_real().unwrap();
        let total = act.get(a + 6).as_real().unwrap();
        if i >= total {
            return Ok(false);
        }
        let idx = i as usize;
        // SAFETY: unboxed f64 slot.
        unsafe { act.set(a + 1, Slot::real(i + 1.0)) };
        if profile.is_bc_compiled() {
            // R: eval.c:BC_CHECK_SIGINT_LOOP(i)
            crate::eval::bc_tick_loop(cx, idx)?;
        }
        return for_step_package_altrep(cx, act, a, idx, sym, call);
    }
    if !for_refill(act, a) {
        return Ok(false);
    }
    // Nudge `bc_evalcount` by +1 on each 1024-element compact chunk boundary so
    // a loop whose body executes an even number of `bc_tick`s per iteration
    // cannot stay permanently phase-locked away from `(c & native_loop_mask) == 0`.
    if profile.is_bc_compiled() {
        let c = cx.bc_evalcount().get();
        if c < 1023 {
            cx.bc_evalcount().set(c + 1);
        }
    }
    for_step_in::<false>(cx, act, a, sym, call, profile)
}

#[inline(always)]
fn for_step_in<const FIRST: bool>(
    cx: &mut Cx,
    act: &Act,
    a: Reg,
    sym: Sexp,
    call: Sexp,
    profile: Profile,
) -> RResult<bool> {
    let i = act.get(a + 1).as_real().unwrap();
    let n = act.get(a + 2).as_real().unwrap();
    if i >= n {
        if FIRST {
            return for_next_chunk(cx, act, a, sym, call, profile);
        }
        return Ok(false);
    }
    let idx = i as usize;
    // SAFETY: an unboxed value.
    unsafe { act.set(a + 1, Slot::real(i + 1.0)) };
    if profile.is_bc_compiled() {
        // R: eval.c:BC_CHECK_SIGINT_LOOP(i)
        crate::eval::bc_tick_loop(cx, idx)?;
    }
    let val = act.obj(a);
    // SAFETY: the sequence is live and rooted.
    let t = unsafe { val.typ() };
    match t {
        EXPRSXP | VECSXP => {
            // SAFETY: an element of a live list.
            // R: eval.c:STEPFOR: ENSURE_NAMEDMAX(value) is a no-op under REFCNT (Defn.h:334-336).
            let e = unsafe { *(val.std_data() as *const Sexp).add(idx) };
            define_loop_var(cx, act, sym, e)?;
        }
        LISTSXP => {
            // SAFETY: a live pairlist node.
            // R: eval.c:STEPFOR: ENSURE_NAMEDMAX(value) is a no-op under REFCNT.
            let (e, next) = unsafe { (val.car(), val.cdr()) };
            define_loop_var(cx, act, sym, e)?;
            // `val = CDR(val)` (its link count stays on the head, as GNU R
            // leaves it)
            // SAFETY: the rest of a live pairlist.
            unsafe { act.set(a, Slot::object(next)) };
        }
        LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP => {
            // ALLOC_LOOP_VAR(v, val_type, vpi)
            let vv = act.obj(a + 3);
            let cell = act.obj(a + 4);
            let nil = cx.nil().sexp();
            // SAFETY: live objects.
            // (never under ROBIGO_NO_INPLACE: a new value each step)
            let reuse = !cx.no_inplace()
                && unsafe {
                    vv != nil && vv.refcnt() <= 1 && vv.attrib_raw() == nil && cell != nil && vv == cell.car()
                };
            let v = if reuse {
                vv
            } else {
                let nv = cx.retry_alloc(|cx| cx.alloc_vector_raw(t, 1))?;
                // SAFETY: fresh, of this isolate.
                unsafe { act.set(a + 3, Slot::object(nv)) };
                nv
            };
            let val = act.obj(a);
            // SAFETY: `v` is a length-1 vector of the sequence's type, `val`
            // a live vector longer than `idx`.
            unsafe {
                match t {
                    LGLSXP | INTSXP => *(v.std_data() as *mut i32) = *(val.std_data() as *const i32).add(idx),
                    REALSXP => *(v.std_data() as *mut f64) = *(val.std_data() as *const f64).add(idx),
                    CPLXSXP => {
                        *(v.std_data() as *mut robigo_heap::Rcomplex) =
                            *(val.std_data() as *const robigo_heap::Rcomplex).add(idx)
                    }
                    RAWSXP => *v.std_data() = *val.std_data().add(idx),
                    _ => v.set_elt(0, *(val.std_data() as *const Sexp).add(idx)),
                }
            }
            let cell = act.obj(a + 4);
            // SAFETY: live objects of this isolate.
            let stored = unsafe {
                cell != nil && cell.car() != cx.unbound().sexp() && cx.set_cell_value_raw(act.rho(), cell, v)
            };
            if !stored {
                define_loop_var(cx, act, sym, v)?;
            }
        }
        _ => {
            // SAFETY: a live constant.
            let c = unsafe { act.scratch(R_SCRATCH, call) };
            return Err(cx.error_call(Some(c), "invalid for() loop sequence"));
        }
    }
    Ok(true)
}

/// One step of a `for` loop over a package ALTREP vector: reads element `idx`
/// via the class's `Elt` method (which may run R code, collect, or error),
/// then binds `sym` in `rho` reusing the scalar cell when unshared.
// R: eval.c:do_for, bcEval (STEPFOR)
#[cold]
#[inline(never)]
fn for_step_package_altrep(cx: &mut Cx, act: &Act, a: Reg, idx: usize, sym: Sexp, call: Sexp) -> RResult<bool> {
    // SAFETY: `act.obj(a)` is a live rooted package ALTREP vector.
    let t = unsafe { act.obj(a).typ() };
    if t == VECSXP || t == EXPRSXP {
        return cx.scope(|cx, s| {
            let el = s.capture(cx, |cx, o| cx.altlist_elt(act.root(a), idx, o))?;
            let e = el.bind(cx).sexp();
            // SAFETY: `e` is a live rooted object.
            unsafe { e.mark_not_mutable() };
            define_loop_var(cx, act, sym, e)?;
            Ok(true)
        });
    }
    // Read the element first (before mutating any reused scalar) so an error
    // in `Elt` leaves the loop variable's previous value intact.
    enum EltVal {
        Int(i32),
        Real(f64),
        Cplx(robigo_heap::Rcomplex),
        Raw(u8),
        Str(Sexp),
    }
    let elem = match t {
        LGLSXP => EltVal::Int(cx.altlogical_elt(act.root(a), idx)?),
        INTSXP => EltVal::Int(cx.altinteger_elt(act.root(a), idx)?),
        REALSXP => EltVal::Real(cx.altreal_elt(act.root(a), idx)?),
        CPLXSXP => EltVal::Cplx(cx.altcomplex_elt(act.root(a), idx)?),
        RAWSXP => EltVal::Raw(cx.altraw_elt(act.root(a), idx)?),
        STRSXP => {
            let ch = cx.altstring_elt(act.root(a), idx)?;
            // SAFETY: `ch` is a non-null SEXP returned by `ALTSTRING_ELT`.
            if unsafe { ch.typ() } != CHARSXP {
                return Err(cx.error("robigo: an ALTSTRING's Elt method returned a non-CHARSXP"));
            }
            EltVal::Str(ch)
        }
        _ => {
            // SAFETY: a live constant.
            let c = unsafe { act.scratch(R_SCRATCH, call) };
            return Err(cx.error_call(Some(c), "invalid for() loop sequence"));
        }
    };
    let nil = cx.nil().sexp();
    let vv = act.obj(a + 3);
    let cell = act.obj(a + 4);
    // SAFETY: `vv` and `cell` are live rooted objects (or `R_NilValue`).
    let reuse = !cx.no_inplace()
        && unsafe { vv != nil && vv.refcnt() <= 1 && vv.attrib_raw() == nil && cell != nil && vv == cell.car() };
    let v = if reuse {
        vv
    } else {
        // Root `Str` across allocation in `R_SCRATCH2` if needed.
        let str_keep = if let EltVal::Str(ch) = elem {
            // SAFETY: `ch` is a live CHARSXP returned by `ALTSTRING_ELT`.
            unsafe { act.set(R_SCRATCH2, Slot::object(ch)) };
            true
        } else {
            false
        };
        let nv = cx.retry_alloc(|cx| cx.alloc_vector_raw(t, 1));
        if str_keep {
            let nv = match nv {
                Ok(nv) => nv,
                Err(e) => {
                    act.kill(R_SCRATCH2, u32::MAX);
                    return Err(e);
                }
            };
            let ch = act.obj(R_SCRATCH2);
            act.kill(R_SCRATCH2, u32::MAX);
            // SAFETY: fresh length-1 STRSXP and live CHARSXP.
            unsafe {
                act.set(a + 3, Slot::object(nv));
                nv.set_elt(0, ch);
            }
            let cell = act.obj(a + 4);
            // SAFETY: `cell` and `nv` are live objects of this isolate.
            let stored = unsafe {
                cell != nil && cell.car() != cx.unbound().sexp() && cx.set_cell_value_raw(act.rho(), cell, nv)
            };
            if !stored {
                define_loop_var(cx, act, sym, nv)?;
            }
            return Ok(true);
        }
        let nv = nv?;
        // SAFETY: fresh, of this isolate.
        unsafe { act.set(a + 3, Slot::object(nv)) };
        nv
    };
    // SAFETY: `v` is a length-1 vector of type `t`.
    unsafe {
        match elem {
            EltVal::Int(x) => *(v.std_data() as *mut i32) = x,
            EltVal::Real(x) => *(v.std_data() as *mut f64) = x,
            EltVal::Cplx(x) => *(v.std_data() as *mut robigo_heap::Rcomplex) = x,
            EltVal::Raw(x) => *v.std_data() = x,
            EltVal::Str(ch) => v.set_elt(0, ch),
        }
    }
    let cell = act.obj(a + 4);
    // SAFETY: live objects of this isolate.
    let stored =
        unsafe { cell != nil && cell.car() != cx.unbound().sexp() && cx.set_cell_value_raw(act.rho(), cell, v) };
    if !stored {
        define_loop_var(cx, act, sym, v)?;
    }
    Ok(true)
}

fn define_loop_var(cx: &mut Cx, act: &Act, sym: Sexp, value: Sexp) -> RResult<()> {
    // SAFETY: an immortal symbol, and an object reachable from the rooted
    // sequence (or rooted in a register).
    unsafe {
        let s = act.scratch(R_SCRATCH, sym);
        let v = act.scratch(R_SCRATCH2, value);
        let r = cx.define_var(s, v, act.root(R_ENV));
        act.kill(R_SCRATCH, u32::MAX);
        act.kill(R_SCRATCH2, u32::MAX);
        r
    }
}
