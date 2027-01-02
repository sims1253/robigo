//! The protect stack's logical account: GNU R's `R_PPStackTop` as its
//! evaluator would have it, for eval.c's `check_stack_balance` warnings
//! (the foreman's PPACCT decision; docs/g3.md §3, "kept off the hot path"
//! as L7's `gc()` account is).
//!
//! robigo's protect stack holds C's protections only: its evaluator roots
//! in the value stack. GNU R's holds its evaluator's too (`PROTECT(op)` in
//! `eval`, `evalList`'s head, `applyClosure`'s `newrho`, ...), so the depths
//! a C routine's imbalance is reported with are GNU R's evaluator depth plus
//! C's own protections. The account keeps the evaluator's part as an
//! *excess* over `R_EvalDepth`, `E = P - R_EvalDepth`, because byte code
//! never changes it: every transition `bcEval` makes protects one object for
//! each level of `eval` it nests (a closure call's `newrho` and its body's
//! `eval`; a promise's `PROTECT(e)` and its code's `eval`), and calls
//! builtins and specials with neither. Only the AST interpreter's positions
//! (each with a static offset the compiler derives, `robigo-rt`'s `Eval`
//! profile) and the builtins that protect before they evaluate (`lapply`,
//! `do_internal`, a promise's code evaluated by `eval`) move `E`, and each
//! restores it when it returns or an exit leaves it.
//!
//! GNU R's logical top at a point is then `R_EvalDepth + E` plus robigo's
//! real top ([`Cx::pp_top`]), C's protections.
use crate::isolate::Cx;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PpSave {
    pub save: i32,
    pub cpp: i32,
}

impl Cx {
    /// `E`, GNU R's evaluator protections at the current point minus
    /// `R_EvalDepth`.
    #[inline(always)]
    pub fn pp_excess(&self) -> i32 {
        self.ctxs().pp_excess.get()
    }

    #[inline(always)]
    pub fn set_pp_excess(&self, e: i32) {
        self.ctxs().pp_excess.set(e);
    }

    #[inline]
    pub fn with_pp_excess<R>(&mut self, delta: i32, f: impl FnOnce(&mut Cx) -> R) -> R {
        struct RestorePpExcess {
            iso: std::ptr::NonNull<crate::isolate::Isolate>,
            saved: i32,
        }
        impl Drop for RestorePpExcess {
            #[inline(always)]
            fn drop(&mut self) {
                #[allow(unsafe_code)]
                // SAFETY: `self.iso` stays live for the duration of
                // `with_pp_excess`; re-deriving `&Isolate` here keeps no borrow
                // of `Roots` live across `f`, so `roots_mut()` taken by a
                // collection inside `f` stays exclusive.
                let iso = unsafe { self.iso.as_ref() };
                iso.contexts().pp_excess.set(self.saved);
            }
        }
        let saved = self.pp_excess();
        self.set_pp_excess(saved + delta);
        let _guard = RestorePpExcess { iso: self.iso_ptr(), saved };
        f(self)
    }

    /// Underflow deficit eaten into GNU R's evaluator protections by C code
    /// calling `UNPROTECT(l)` past C's own `R_PPStackTop` (`>= 0`). Keeping
    /// this separate from `R_PPStackTop` keeps `R_PPStackTop >= 0` always so
    /// subsequent `PROTECT`/`R_ProtectWithIndex`/`R_Reprotect`/`Rf_unprotect_ptr`
    /// and precise GC tracing never see a negative C top.
    #[inline(always)]
    pub fn pp_deficit(&self) -> i32 {
        self.ctxs().pp_deficit.get()
    }

    #[inline(always)]
    pub fn set_pp_deficit(&self, d: i32) {
        self.ctxs().pp_deficit.set(d);
    }

    /// C's net protect-stack balance: `R_PPStackTop - pp_deficit` (signed).
    #[inline(always)]
    pub fn pp_net(&self) -> i32 {
        self.pp_top() - self.pp_deficit()
    }

    /// Snapshot of `(R_PPStackTop, pp_deficit)` for top-level statement resets.
    #[inline(always)]
    pub fn pp_state(&self) -> (i32, i32) {
        (self.pp_top(), self.pp_deficit())
    }

    /// Restore `(R_PPStackTop, pp_deficit)` captured by [`Cx::pp_state`].
    #[inline(always)]
    pub fn set_pp_state(&mut self, (top, deficit): (i32, i32)) {
        self.set_pp_top(top);
        self.set_pp_deficit(deficit);
    }

    /// GNU R's logical `R_PPStackTop`: the evaluator's depth plus its
    /// excess plus C's net protections ([`Cx::pp_net`]).
    #[inline(always)]
    pub fn pp_logical_top(&self) -> i32 {
        self.eval_depth() + self.pp_excess() + self.pp_net()
    }

    #[inline]
    pub fn pp_save(&self, off: i32) -> PpSave {
        let cpp = self.pp_net();
        PpSave { save: self.eval_depth() + self.pp_excess() + off + cpp, cpp }
    }

    // R: eval.c:check_stack_balance
    #[inline]
    pub fn check_stack_balance(&self, name: &[u8], s: PpSave) {
        let now = self.pp_net();
        if now != s.cpp {
            self.stack_imbalance(name, s.save, s.save + (now - s.cpp));
        }
    }

    #[cold]
    #[inline(never)]
    fn stack_imbalance(&self, name: &[u8], save: i32, now: i32) {
        let mut msg = b"Warning: stack imbalance in '".to_vec();
        msg.extend_from_slice(name);
        msg.extend_from_slice(format!("', {save} then {now}\n").as_bytes());
        self.reprintf(&msg);
    }

    /// The protect stack's top restored to the innermost record's, as the
    /// `longjmp` GNU R's AST interpreter takes to that record restores
    /// `R_PPStackTop` (`R_restore_globals`): `return` leaving a closure's
    /// body, `break` and `next` landing at their loop. robigo's VM leaves
    /// by returning there instead.
    // R: context.c:R_restore_globals
    pub fn pp_restore_innermost(&mut self) {
        let (top, deficit) = self.ctxs().innermost_pp_state();
        if self.pp_top() != top {
            self.set_pp_top(top);
        }
        if self.pp_deficit() != deficit {
            self.set_pp_deficit(deficit);
        }
    }
}
