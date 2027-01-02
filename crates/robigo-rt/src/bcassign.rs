//! Complex assignment in compiled code (docs/g3.md §9.1): what GNU R's
//! byte-code compiler makes of `f(x, args) <- value`, `x[i] <- value`,
//! `names(x)[2] <- value`, `x$a <<- value` (cmp.R's `cmpComplexAssign`,
//! `cmpGetterCall`, `cmpSetterCall`, the getter and setter inline handlers
//! of `$`, `[`, `[[`), run as bcEval runs it (`STARTASSIGN`,
//! `GETTER_CALL`, `SWAP`, `SETTER_CALL`, `DOLLAR`, `DOLLARGETS`, the
//! subset and subassign dispatch ops, `ENDASSIGN`). The AST's `applydefine`
//! ([`crate::assign`]) stays for the `Eval` profile.
//!
//! Where the two differ, observably:
//!
//! - **`*tmp*` is never bound.** The object goes to a getter or setter as
//!   an argument: an evaluated promise of `*tmp*` for a closure or a
//!   special, the value for a builtin.
//! - **The calls are the compiler's.** A getter's is the place with
//!   `*tmp*` (`` `[`(`*tmp*`, i) ``), a setter's is `` `f<-`(`*tmp*`,
//!   args, value = vexpr) `` with the right-hand side's *expression* (and
//!   `*vtmp*` for the inner setters), where the AST's holds a promise of
//!   the value. `sys.call()`, `match.call()` and errors reported against
//!   the call show it.
//! - **No `CTXT_CCODE` record.** `error()` in a setter reports what
//!   `getCurrentCall` finds: the setter's call on the original object,
//!   inflated back into an assignment (`R_getBCInterpreterExpression`).
//! - **`$`, `[`, `[[` and their setters are frozen** when base's at
//!   compile time (their handlers), with indices compiled into the code:
//!   an object dispatches (`tryDispatch`, `tryAssignDispatch`), anything
//!   else goes to the default methods with the evaluated indices.
//!
//! # The plan
//!
//! [`crate::compile`] makes a plan per assignment, a VECSXP the code's
//! pool keeps: the target symbol ([`P_SYM`]), the getter steps from the
//! inside out ([`P_GETTERS`]) and the setter steps from the outside in
//! ([`P_SETTERS`]). A step ([`make_step`]) is its kind, its call constant,
//! what it calls (a function symbol or expression; `$`'s member), the
//! setter's value expression, and the expression `error()` reports.
//!
//! An index's code is kept on its expression (its fourth word, as a
//! call's argument code is), except a code with a RETURN that ends the
//! code the assignment is part of (a translation's, [`S_PARTS`]): the
//! step holds that one, as bcEval's code holds the index's instructions
//! inline, so another compile of the same expression (a promise's, with
//! RETURNJMP) never replaces it.
#![allow(unsafe_code)]

use crate::ir::{Profile, R_CODE, R_ENV, Reg};
use crate::links;
use crate::prims::{self, Kind};
use crate::specials::{Evaluated, ev_promise};
use crate::vm::Act;
use robigo_heap::types::*;
use robigo_heap::{NeedGc, Sexp};
use robigo_rtcore::{Args, Cx, Out, RResult, RawBinding, Ref, Root, Scope};

// A plan's elements.
pub const P_SYM: usize = 0;
pub const P_GETTERS: usize = 1;
pub const P_SETTERS: usize = 2;
pub const PLAN_LEN: usize = 3;

// A step's elements.
const S_KIND: usize = 0;
const S_CALL: usize = 1;
const S_WHAT: usize = 2;
const S_VEXPR: usize = 3;
const S_REPORT: usize = 4;
const S_FINAL: usize = 5;
const S_CODES: usize = 6;
/// A translated step's own index codes by argument after the object (code
/// objects and R_NilValue), or R_NilValue: the codes with a RETURN
/// ([`crate::ir::Op::Return`]'s `g` 1, theirs or a part's inside them),
/// which only this step runs.
const S_PARTS: usize = 7;
const STEP_LEN: usize = 8;

pub const K_GENERIC: u8 = 0;
pub const K_SUB: u8 = 1;
pub const K_SUB2: u8 = 2;
pub const K_DOLLAR: u8 = 3;
pub const K_SUB_PUNT: u8 = 4;
pub const K_SUB2_PUNT: u8 = 5;

/// # Safety
/// `a` and `b` are live plans ([`PLAN_LEN`] elements, steps of
/// [`make_step`]).
pub unsafe fn same_but_codes(a: Sexp, b: Sexp, same: &dyn Fn(Sexp, Sexp) -> bool) -> bool {
    // SAFETY: the caller's contract: VECSXPs of live elements.
    unsafe {
        let elt = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        let list = |x: Sexp, n: usize| x.typ() == VECSXP && x.std_len() as usize == n;
        if !list(a, PLAN_LEN) || !list(b, PLAN_LEN) || !same(elt(a, P_SYM), elt(b, P_SYM)) {
            return list(a, PLAN_LEN) == list(b, PLAN_LEN) && same(a, b);
        }
        [P_GETTERS, P_SETTERS].into_iter().all(|p| {
            let (x, y) = (elt(a, p), elt(b, p));
            let n = x.std_len() as usize;
            list(x, n)
                && list(y, n)
                && (0..n).all(|j| {
                    let (s, t) = (elt(x, j), elt(y, j));
                    list(s, STEP_LEN)
                        && list(t, STEP_LEN)
                        && (0..STEP_LEN).all(|k| k == S_CODES || k == S_PARTS || same(elt(s, k), elt(t, k)))
                })
        })
    }
}

/// # Safety
/// `t` and `s` are live plans ([`PLAN_LEN`] elements, steps of
/// [`make_step`]) or other live constants (then none).
pub unsafe fn code_args(cx: &Cx, t: Sexp, s: Sexp) -> Vec<(String, Sexp, Sexp)> {
    let mut out = Vec::new();
    // SAFETY: the caller's contract: VECSXPs of live elements, read as
    // such only when they are.
    unsafe {
        let elt = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        let list = |x: Sexp, n: usize| x.typ() == VECSXP && x.std_len() as usize == n;
        if !list(t, PLAN_LEN) || !list(s, PLAN_LEN) {
            return out;
        }
        for (p, side) in [(P_GETTERS, "getter"), (P_SETTERS, "setter")] {
            let (x, y) = (elt(t, p), elt(s, p));
            let n = x.std_len() as usize;
            if !list(x, n) || !list(y, n) {
                continue;
            }
            for j in 0..n {
                let (ts, ss) = (elt(x, j), elt(y, j));
                if !list(ts, STEP_LEN) || !list(ss, STEP_LEN) {
                    continue;
                }
                let codes = elt(ts, S_CODES);
                if codes.typ() != VECSXP {
                    continue;
                }
                let call = elt(ss, S_CALL);
                let args = crate::cenv::elements(cx, call, true);
                for (k, &(arg, _)) in args.iter().skip(1).enumerate().take(codes.std_len() as usize) {
                    out.push((format!("the {side} step {j}'s argument {}", k + 2), elt(codes, k), arg));
                }
            }
        }
    }
    out
}

/// # Safety
/// As for [`code_args`].
pub unsafe fn own_codes(cx: &Cx, t: Sexp, s: Sexp) -> Vec<(String, Sexp, Sexp)> {
    let nil = cx.nil().sexp();
    let mut out = Vec::new();
    // SAFETY: the caller's contract, as in `code_args`.
    unsafe {
        let elt = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        let list = |x: Sexp, n: usize| x.typ() == VECSXP && x.std_len() as usize == n;
        if !list(t, PLAN_LEN) || !list(s, PLAN_LEN) {
            return out;
        }
        for (p, side) in [(P_GETTERS, "getter"), (P_SETTERS, "setter")] {
            let (x, y) = (elt(t, p), elt(s, p));
            let n = x.std_len() as usize;
            if !list(x, n) || !list(y, n) {
                continue;
            }
            for j in 0..n {
                let (ts, ss) = (elt(x, j), elt(y, j));
                if !list(ts, STEP_LEN) || !list(ss, STEP_LEN) {
                    continue;
                }
                let (a, b) = (elt(ts, S_PARTS), elt(ss, S_PARTS));
                let len = |v: Sexp| if v.typ() == VECSXP { v.std_len() as usize } else { 0 };
                for k in 0..len(a).max(len(b)) {
                    let at = |v: Sexp| if k < len(v) { elt(v, k) } else { nil };
                    let (u, w) = (at(a), at(b));
                    if u.typ() != NILSXP || w.typ() != NILSXP {
                        out.push((format!("the {side} step {j}'s argument {}", k + 2), u, w));
                    }
                }
            }
        }
    }
    out
}

/// # Safety
/// As for [`code_args`].
pub unsafe fn part_exprs(cx: &Cx, p: Sexp) -> Vec<Sexp> {
    // SAFETY: the caller's contract.
    unsafe { part_args(cx, p, p).into_iter().map(|(_, u, _, _)| u).collect() }
}

/// # Safety
/// As for [`code_args`].
pub unsafe fn part_args(cx: &Cx, t: Sexp, s: Sexp) -> Vec<(String, Sexp, Sexp, Sexp)> {
    let nil = cx.nil().sexp();
    let mut out = Vec::new();
    // SAFETY: the caller's contract, as in `code_args`.
    unsafe {
        let elt = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        let list = |x: Sexp, n: usize| x.typ() == VECSXP && x.std_len() as usize == n;
        if !list(t, PLAN_LEN) || !list(s, PLAN_LEN) {
            return out;
        }
        for (p, side) in [(P_GETTERS, "getter"), (P_SETTERS, "setter")] {
            let (x, y) = (elt(t, p), elt(s, p));
            let n = x.std_len() as usize;
            if !list(x, n) || !list(y, n) {
                continue;
            }
            for j in 0..n {
                let (ts, ss) = (elt(x, j), elt(y, j));
                if !list(ts, STEP_LEN) || !list(ss, STEP_LEN) {
                    continue;
                }
                out.push((format!("the {side} step {j}'s function"), elt(ts, S_WHAT), elt(ss, S_WHAT), nil));
                let kind = elt(ts, S_KIND);
                let is_generic =
                    kind.typ() == INTSXP && kind.std_len() >= 1 && *(kind.std_data() as *const i32) == K_GENERIC as i32;
                if is_generic {
                    continue;
                }
                let sp = elt(ss, S_PARTS);
                let splen = if sp.typ() == VECSXP { sp.std_len() as usize } else { 0 };
                let a = crate::cenv::elements(cx, elt(ts, S_CALL), true);
                let b = crate::cenv::elements(cx, elt(ss, S_CALL), true);
                // (a setter's last argument is `value = vexpr`, never an inline index)
                let end = if p == P_SETTERS { a.len().saturating_sub(1) } else { a.len() };
                for (k, (&(u, _), &(v, _))) in a[..end].iter().zip(&b).enumerate().skip(1) {
                    let own = if k - 1 < splen { elt(sp, k - 1) } else { nil };
                    out.push((format!("the {side} step {j}'s argument {}", k + 1), u, v, own));
                }
            }
        }
    }
    out
}

/// cmp.R's `checkAssign` for the target `place`: a symbol, or calls whose
/// functions are symbols (or `pkg::f`) down to a symbol. Otherwise the
/// compiler leaves the assignment to `<-` itself (`cmpSpecial`), the AST's.
/// Err where checkAssign stops: an empty target (`typeof(place)` reads it),
/// a call without an argument on the way down (`place[[2]]`: "subscript out
/// of bounds"), or one whose first argument is empty.
///
/// # Safety
/// `place` is live.
// R: cmp.R:checkAssign
pub unsafe fn check_assign(cx: &Cx, place: Sexp) -> Result<bool, ()> {
    let st = prims::state(cx);
    let nil = cx.nil().sexp();
    let missing = cx.missing_arg().sexp();
    // SAFETY: the caller's contract.
    unsafe {
        let mut p = place;
        if p == missing {
            return Err(());
        }
        if p.typ() == SYMSXP || (p.typ() == STRSXP && p.std_len() == 1) {
            return Ok(true);
        }
        while p.typ() == LANGSXP {
            let fun = p.car();
            let colon = fun.typ() == LANGSXP && {
                let el = crate::cenv::elements(cx, fun, false);
                el.len() == 3
                    && el[0].0.typ() == SYMSXP
                    && (el[0].0 == st.syms.double_colon || el[0].0 == st.syms.triple_colon)
            };
            if fun.typ() != SYMSXP && !colon {
                return Ok(false);
            }
            let rest = p.cdr();
            if rest == nil {
                return Err(());
            }
            p = rest.car();
            if p == missing {
                return Err(());
            }
        }
        Ok(p.typ() == SYMSXP)
    }
}

/// # Safety
/// The objects are live, reachable from the source or immortal.
#[allow(clippy::too_many_arguments)]
pub unsafe fn make_step(
    cx: &Cx,
    kind: u8,
    call: Sexp,
    what: Sexp,
    vexpr: Option<Sexp>,
    report: Sexp,
    fin: bool,
    codes: Option<Sexp>,
    parts: Option<Sexp>,
) -> Result<Sexp, crate::cenv::Need> {
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract; a fresh vector, nothing collects.
    unsafe {
        let k = cx.alloc_vector_raw(INTSXP, 1)?;
        *(k.std_data() as *mut i32) = kind as i32;
        let f = cx.alloc_vector_raw(LGLSXP, 1)?;
        *(f.std_data() as *mut i32) = fin as i32;
        let s = cx.alloc_vector_raw(VECSXP, STEP_LEN)?;
        s.set_elt(S_KIND, k);
        s.set_elt(S_CALL, call);
        s.set_elt(S_WHAT, what);
        s.set_elt(S_VEXPR, vexpr.unwrap_or(nil));
        s.set_elt(S_REPORT, report);
        s.set_elt(S_FINAL, f);
        s.set_elt(S_CODES, codes.unwrap_or(nil));
        s.set_elt(S_PARTS, parts.unwrap_or(nil));
        Ok(s)
    }
}

/// # Safety
/// `expr` is a live call whose function is a symbol.
// R: eval.c:inflateAssignmentCall
pub unsafe fn inflate_assignment_call(cx: &Cx, expr: Sexp) -> Result<Sexp, NeedGc> {
    let st = prims::state(cx);
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract.
    unsafe {
        if expr.cdr() == nil || expr.cdr().cdr() == nil {
            return Ok(expr);
        }
        let name = Ref::from_sexp(expr.car(), cx).as_sym().map(|s| s.name_bytes().to_vec()).unwrap_or_default();
        if name.len() <= 2 || !name.ends_with(b"<-") {
            return Ok(expr);
        }
        let args = crate::cenv::elements(cx, expr, true);
        let (rhs, rtag) = *args.last().unwrap();
        if rtag != st.syms.value {
            return Ok(expr);
        }
        let non = cx.install(&name[..name.len() - 2])?.as_ref().sexp();
        let mut l = nil;
        for &(a, t) in args[..args.len() - 1].iter().rev() {
            l = cx.alloc_node_raw(LISTSXP, a, l, t)?;
        }
        let lhs = cx.alloc_node_raw(LANGSXP, non, l, nil)?;
        let r = cx.alloc_node_raw(LISTSXP, rhs, nil, nil)?;
        let l = cx.alloc_node_raw(LISTSXP, lhs, r, nil)?;
        cx.alloc_node_raw(LANGSXP, st.syms.assign, l, nil)
    }
}

/// A `Ref` of `x`, a live object reachable from a root for this interval.
fn raw(cx: &Cx, x: Sexp) -> Ref<'_> {
    // SAFETY: each caller passes a cell of a rooted list, a binding's value
    // read in this interval, or a constant of the rooted plan.
    unsafe { Ref::from_sexp(x, cx) }
}

fn field<'g>(cx: &'g Cx, step: Root<'_>, i: usize) -> Ref<'g> {
    let s = step.bind(cx);
    s.as_vector::<Ref<'_>>().expect("robigo: a plan step").get(i)
}

fn step_code(cx: &Cx, step: Root<'_>, j: usize) -> Sexp {
    // SAFETY: a field of the rooted step: R_NilValue or a VECSXP of
    // BCODESXPs and R_NilValue.
    unsafe { crate::args::arg_code(field(cx, step, S_CODES).sexp(), j) }
}

fn step_part(cx: &Cx, step: Root<'_>, j: usize) -> Sexp {
    let parts = field(cx, step, S_PARTS).sexp();
    // SAFETY: a field of the rooted step: R_NilValue or a VECSXP of code
    // objects and R_NilValue.
    unsafe {
        if parts.typ() != VECSXP || j >= parts.std_len() as usize {
            return Sexp::NULL;
        }
        let c = *(parts.std_data() as *const Sexp).add(j);
        if c.typ() == NILSXP { Sexp::NULL } else { c }
    }
}

fn kind(cx: &Cx, step: Root<'_>) -> u8 {
    let k = field(cx, step, S_KIND);
    // SAFETY: a step's kind is an integer scalar.
    unsafe { *(k.sexp().std_data() as *const i32) as u8 }
}

/// # Safety
/// `plan` is a live assignment plan constant of a rooted code object.
/// Shared decoder for a simple 1- or 2-index subassignment plan (`x[i] <- v`,
/// `x[[i]] <- v`, `x[i, j] <- v`, `x[[i, j]] <- v`), returning
/// `(target_sym, first_arg_cell, is_sub2)`.
///
/// # Safety
/// `plan` is a live `Op::BcAssign` plan constant of this isolate.
pub(crate) unsafe fn simple_subassign_head(cx: &Cx, plan: Sexp) -> Option<(Sexp, Sexp, bool)> {
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract: `plan` is a live VECSXP plan from `compile`.
    unsafe {
        if plan.typ() != VECSXP || plan.std_len() as usize != PLAN_LEN {
            return None;
        }
        let el = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        let sym = el(plan, P_SYM);
        let getters = el(plan, P_GETTERS);
        let setters = el(plan, P_SETTERS);
        if sym.typ() != SYMSXP
            || getters.typ() != VECSXP
            || getters.std_len() != 0
            || setters.typ() != VECSXP
            || setters.std_len() != 1
        {
            return None;
        }
        let step = el(setters, 0);
        if step.typ() != VECSXP || step.std_len() as usize != STEP_LEN {
            return None;
        }
        let k_obj = el(step, S_KIND);
        if k_obj.typ() != INTSXP || k_obj.std_len() != 1 {
            return None;
        }
        let k = *(k_obj.std_data() as *const i32) as u8;
        if k != K_SUB && k != K_SUB2 {
            return None;
        }
        // call is `` `[<-`(`*tmp*`, idx..., value = vexpr) ``
        let call = el(step, S_CALL);
        if call.typ() != LANGSXP {
            return None;
        }
        let a1 = call.cdr(); // *tmp*
        if a1 == nil || a1.typ() != LISTSXP {
            return None;
        }
        let a2 = a1.cdr(); // first index
        if a2 == nil || a2.typ() != LISTSXP || a2.tag() != nil {
            return None;
        }
        Some((sym, a2, k == K_SUB2))
    }
}

#[cold]
#[inline(never)]
fn forced_promise_value(cx: &Cx, v: Sexp) -> Option<Sexp> {
    // SAFETY: a live PROMSXP read from a live frame in this `&Cx` interval.
    match unsafe { Ref::from_sexp(v, cx) }.view() {
        robigo_rtcore::View::Promise(pr) if !pr.is_unboxed() && pr.value() != cx.unbound() => Some(pr.value().sexp()),
        _ => None,
    }
}

/// The object a binding read holds without running anything: its value, or
/// a forced promise's.
#[inline(always)]
pub(crate) fn forced_value(cx: &Cx, b: robigo_rtcore::RawBinding) -> Option<Sexp> {
    let (robigo_rtcore::RawBinding::Value(v) | robigo_rtcore::RawBinding::Forced(v)) = b else { return None };
    // SAFETY: a live object read from a live frame in this `&Cx` interval.
    if unsafe { v.typ() } != PROMSXP {
        return Some(v);
    }
    forced_promise_value(cx, v)
}

/// Resolve a simple index AST expression (a local symbol or numeric literal)
/// to a positive 1-based `i64` index without allocating or running user code.
///
/// # Safety
/// `expr` and `rho` are live objects of this isolate.
#[inline]
pub(crate) unsafe fn fast_idx_expr(cx: &Cx, expr: Sexp, rho: Sexp) -> Option<i64> {
    // SAFETY: caller's contract.
    unsafe {
        let from_sexp = |v: Sexp| -> Option<i64> {
            if v.is_altrep() || v.is_object() || v.attrib_raw() != cx.nil().sexp() || raw(cx, v).is_s4() {
                return None;
            }
            match v.typ() {
                INTSXP if v.std_len() == 1 => {
                    let i = *(v.std_data() as *const i32);
                    (i > 0).then_some(i as i64)
                }
                REALSXP if v.std_len() == 1 => {
                    let d = *(v.std_data() as *const f64);
                    (d >= 1.0 && d <= i32::MAX as f64).then_some(d as i64)
                }
                _ => None,
            }
        };
        match expr.typ() {
            SYMSXP if expr.gp() & robigo_rtcore::DDVAL != 0 => None,
            SYMSXP => match cx.var_lookup_raw(expr, rho) {
                robigo_rtcore::RawBinding::Scalar(robigo_rtcore::Scalar::Int(i)) if i > 0 => Some(i as i64),
                robigo_rtcore::RawBinding::Scalar(robigo_rtcore::Scalar::Real(d))
                    if d >= 1.0 && d <= i32::MAX as f64 =>
                {
                    Some(d as i64)
                }
                b => forced_value(cx, b).and_then(from_sexp),
            },
            INTSXP | REALSXP => from_sexp(expr),
            _ => None,
        }
    }
}

/// The index `a + b` or `a - b` of two variables or numeric literals that
/// are plain numbers: `sign` gives the operation, 1 or -1, if it is base's.
///
/// # Safety
/// `args` is the live argument list of a call; otherwise as for
/// [`fast_idx_expr`].
#[inline(never)]
unsafe fn offset_idx_expr(cx: &Cx, args: Sexp, rho: Sexp, sign: impl Fn() -> Option<f64>) -> Option<i64> {
    // SAFETY: the caller's contract.
    unsafe {
        let nil = cx.nil().sexp();
        let rest = args.cdr();
        if rest == nil || rest.cdr() != nil {
            return None;
        }
        let num = |expr: Sexp| -> Option<f64> {
            let of = |v: Sexp| {
                if v.is_altrep() || v.is_object() {
                    return None;
                }
                match v.typ() {
                    INTSXP if v.std_len() == 1 => {
                        let i = *(v.std_data() as *const i32);
                        (i != i32::MIN).then_some(i as f64)
                    }
                    REALSXP if v.std_len() == 1 => Some(*(v.std_data() as *const f64)),
                    _ => None,
                }
            };
            match expr.typ() {
                SYMSXP if expr.gp() & robigo_rtcore::DDVAL != 0 => None,
                SYMSXP => match cx.var_lookup_raw(expr, rho) {
                    robigo_rtcore::RawBinding::Scalar(robigo_rtcore::Scalar::Int(i)) if i != i32::MIN => Some(i as f64),
                    robigo_rtcore::RawBinding::Scalar(robigo_rtcore::Scalar::Real(d)) => Some(d),
                    robigo_rtcore::RawBinding::Value(v) | robigo_rtcore::RawBinding::Forced(v) => of(v),
                    _ => None,
                },
                INTSXP | REALSXP => of(expr),
                _ => None,
            }
        };
        let (a, b) = (num(args.car())?, num(rest.car())?);
        let k = a + sign()? * b;
        // (an index past an integer's range, where two integers overflow, and
        // a NaN are the full assignment's)
        (k >= 1.0 && k <= i32::MAX as f64).then_some(k as i64)
    }
}

/// [`fast_idx_expr`], a sum or difference of two such ([`offset_idx_expr`]),
/// and `length(x) + 1`, the usual index of an append: a constant added to the
/// length of a plain vector `x`, by base's functions.
///
/// # Safety
/// As for [`fast_idx_expr`].
#[inline]
unsafe fn elt_idx_expr(cx: &Cx, expr: Sexp, rho: Sexp) -> Option<i64> {
    // SAFETY: the caller's contract; a live call's cells.
    unsafe {
        if expr.typ() != LANGSXP {
            return fast_idx_expr(cx, expr, rho);
        }
        let nil = cx.nil().sexp();
        let is_base = |head: Sexp, name: &str| {
            head.typ() == SYMSXP
                && Ref::from_sexp(head, cx).as_sym().is_some_and(|s| s.name_bytes() == name.as_bytes())
                && cx
                    .fun_lookup_raw(head, rho)
                    .is_some_and(|f| crate::prims::prim_name(cx, Ref::from_sexp(f, cx)) == Some(name))
        };
        let len = expr.cdr();
        if len == nil {
            return None;
        }
        if len.car().typ() != LANGSXP {
            return offset_idx_expr(cx, len, rho, || {
                if cx.any_fun_trace() {
                    None
                } else if is_base(expr.car(), "+") {
                    Some(1.0)
                } else if is_base(expr.car(), "-") {
                    Some(-1.0)
                } else {
                    None
                }
            });
        }
        if !is_base(expr.car(), "+") {
            return None;
        }
        let (add, of) = (len.cdr(), len.car().cdr());
        if add == nil
            || add.cdr() != nil
            || of == nil
            || of.cdr() != nil
            || of.tag() != nil
            || of.car().typ() != SYMSXP
            || of.car().gp() & robigo_rtcore::DDVAL != 0
        {
            return None;
        }
        if !matches!(add.car().typ(), INTSXP | REALSXP) || !is_base(len.car().car(), "length") || cx.any_fun_trace() {
            return None;
        }
        match cx.var_lookup_raw(of.car(), rho) {
            robigo_rtcore::RawBinding::Value(x) | robigo_rtcore::RawBinding::Forced(x)
                if robigo_heap::is_vector_type(x.typ()) && !x.is_object() && !x.is_altrep() =>
            {
                Some(x.std_len() as i64 + fast_idx_expr(cx, add.car(), rho)?)
            }
            _ => None,
        }
    }
}

/// A right-hand side of one element.
enum Elt {
    Real(f64),
    Int(i32),
    Lgl(i32),
    Str(Sexp),
    Other,
}

/// The one element a register's value is: a scalar, or a plain vector of
/// length one. A classed value is `Other`.
///
/// # Safety
/// `slot` is a register's, its object live.
#[inline]
unsafe fn scalar_of(slot: robigo_rtcore::Slot) -> Elt {
    use robigo_rtcore::Tag;
    match slot.tag() {
        Tag::Real => Elt::Real(slot.as_real().unwrap()),
        Tag::Int => Elt::Int(slot.as_int().unwrap()),
        Tag::Logical => Elt::Lgl(slot.as_int().unwrap()),
        Tag::Object => {
            let v = slot.as_object().unwrap();
            // SAFETY: the caller's contract; the payload is read by the
            // type, of a standard vector of one element.
            unsafe {
                if v.is_altrep() || v.is_object() {
                    return Elt::Other;
                }
                match v.typ() {
                    REALSXP if v.std_len() == 1 => Elt::Real(*(v.std_data() as *const f64)),
                    INTSXP if v.std_len() == 1 => Elt::Int(*(v.std_data() as *const i32)),
                    LGLSXP if v.std_len() == 1 => Elt::Lgl(*(v.std_data() as *const i32)),
                    STRSXP if v.std_len() == 1 => Elt::Str(*(v.std_data() as *const Sexp)),
                    _ => Elt::Other,
                }
            }
        }
        Tag::Empty => Elt::Other,
    }
}

/// The byte code's [`store_element`]: the simple assignment of `plan`,
/// without `links::commit`/`restore`, `default_args` and the default method.
///
/// # Safety
/// `plan` is a live `Op::BcAssign` plan constant of this isolate.
#[inline(never)]
unsafe fn try_simple_subassign_fast(cx: &mut Cx, act: &Act, dst: Reg, rhs: Reg, plan: Sexp) -> Store {
    let nil = cx.nil().sexp();
    // SAFETY: caller's contract.
    unsafe {
        let Some((sym, a2, sub2)) = simple_subassign_head(cx, plan) else {
            return Store::No;
        };
        // the cell after the first index: the second's, or the value's
        let a3 = a2.cdr();
        if a3 == nil || a3.typ() != LISTSXP {
            return Store::No;
        }
        let j = if a3.cdr() == nil {
            None
        } else {
            let a4 = a3.cdr();
            if a3.tag() != nil || a4.typ() != LISTSXP || a4.cdr() != nil {
                return Store::No;
            }
            Some(a3.car())
        };
        let store = store_element(cx, act, dst, rhs, sym, (a2.car(), j), sub2);
        if store == Store::Done {
            // the indices' GETVAR or LDCONST (cmpIndices)
            cx.set_visible(true);
        }
        store
    }
}

/// What [`store_element`] did.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Store {
    Done,
    /// Nothing: the general way must do it.
    No,
    /// Nothing: a scalar for a list must be boxed first ([`crate::vm::boxed`],
    /// which may collect), then it can be tried again.
    Box,
}

/// `sym[i] <- v`, `sym[i, j] <- v` (`sub2`: `[[`) for the value in register
/// `rhs` (then in `dst`), done in place when the variable holds an unshared
/// unclassed vector that takes the value as it is and `i` and `j` are
/// variables or numbers in range; `i` alone may also be a sum or a
/// `length(x) + 1` ([`elt_idx_expr`]). Allocates nothing.
/// `x[n + 1] <- v` grows a vector with room to spare, and `x[[i]] <- v`
/// stores what is [`storable`] in a list.
///
/// # Safety
/// `sym` is a symbol and `idx` live expressions of `act`'s code.
// R: subassign.c:do_subassign_dflt, do_subassign2_dflt
// (inlined into each of its two callers: the call would cost a tenth of a store)
#[inline(always)]
pub(crate) unsafe fn store_element(
    cx: &mut Cx,
    act: &Act,
    dst: Reg,
    rhs: Reg,
    sym: Sexp,
    idx: (Sexp, Option<Sexp>),
    sub2: bool,
) -> Store {
    if cx.no_inplace() {
        return Store::No;
    }
    let is_1d = idx.1.is_none();
    // SAFETY: caller's contract and live registers/environment.
    unsafe {
        // (only `[[<-` stores anything but a single element, in a list: told
        // from the register, before any variable is looked up)
        if !sub2
            && let Some(v) = act.get(rhs).as_object()
            && (v.is_altrep() || !matches!(v.typ(), LGLSXP | INTSXP | REALSXP | STRSXP) || v.std_len() != 1)
        {
            return Store::No;
        }
        let rho = act.obj(R_ENV);
        let Some(x) = cx.local_writable_vector_raw(rho, sym) else {
            return Store::No;
        };
        // (an S4 bit is the general setter's: subassign.c:do_subassign_dflt)
        if !sub2 && raw(cx, x).is_s4() {
            return Store::No;
        }
        let i = if is_1d { elt_idx_expr(cx, idx.0, rho) } else { fast_idx_expr(cx, idx.0, rho) };
        let Some(i) = i else {
            return Store::No;
        };
        let j = match idx.1 {
            Some(j) => match fast_idx_expr(cx, j, rho) {
                Some(j) => Some(j),
                None => return Store::No,
            },
            None => None,
        };
        if x.typ() == VECSXP && act.get(rhs).as_object().is_none() {
            if !(is_1d && sub2) {
                return Store::No;
            }
            return Store::Box;
        }
        if links::has_uncommitted_ref(cx, x) {
            return Store::No;
        }
        let k = if let Some(j) = j {
            let xr = Ref::from_sexp(x, cx);
            let Some(dim_ref) = robigo_rtbuiltins::attrib::get_sym(cx, xr, robigo_rtcore::RSym::Dim) else {
                return Store::No;
            };
            let Some(d) = dim_ref.as_ints() else {
                return Store::No;
            };
            if d.len() != 2 {
                return Store::No;
            }
            let (nrow, ncol) = (d[0] as i64, d[1] as i64);
            if i > nrow || j > ncol {
                return Store::No;
            }
            let k = (i - 1 + nrow * (j - 1)) as usize;
            if k >= x.std_len() as usize {
                return Store::No;
            }
            k
        } else {
            let n = x.std_len() as i64;
            if i > n + 1 || (i > n && Ref::from_sexp(x, cx).attrib().is_some_and(|a| a != cx.nil())) {
                return Store::No;
            }
            (i - 1) as usize
        };
        // the value as an element of `x`, if it is one with no coercion of
        // the vector
        let slot = act.get(rhs);
        let elt = if x.typ() == VECSXP { Elt::Other } else { scalar_of(slot) };
        let fits = match (x.typ(), &elt) {
            (REALSXP, Elt::Real(_) | Elt::Int(_) | Elt::Lgl(_))
            | (INTSXP, Elt::Int(_) | Elt::Lgl(_))
            | (LGLSXP, Elt::Lgl(_))
            | (STRSXP, Elt::Str(_)) => true,
            (VECSXP, _) => is_1d && sub2 && slot.as_object().is_some_and(|v| storable(cx, v)),
            _ => false,
        };
        if !fits {
            return Store::No;
        }
        if k >= x.std_len() as usize {
            if !grow_in_place_raw(cx, x, k + 1) {
                return Store::No;
            }
        } else if !matches!(elt, Elt::Other) {
            // (what `sort` recorded of the elements ends with the store, as
            // it does when the vector grows; a list records nothing)
            x.clear_sorted_meta();
        }
        match elt {
            Elt::Real(v) => *(x.std_data() as *mut f64).add(k) = v,
            // (NA is the same in an integer and a logical)
            Elt::Int(v) | Elt::Lgl(v) if x.typ() == REALSXP => {
                *(x.std_data() as *mut f64).add(k) = if v == i32::MIN { robigo_text::NA_REAL } else { v as f64 };
            }
            Elt::Int(v) | Elt::Lgl(v) => *(x.std_data() as *mut i32).add(k) = v,
            Elt::Str(c) => cx.set_str_elt_raw(x, k, c),
            // (only a list `fits` it, and then with an object to store)
            Elt::Other => x.set_elt(k, slot.as_object().unwrap()),
        }
        finish_fast(act, dst, rhs);
        Store::Done
    }
}

/// Out-of-line growth helper so `store_element`'s non-growing hot path does not
/// carry `cx.scope` frame overhead.
///
/// # Safety
/// `x` is a live, unshared standard vector of this isolate.
#[inline(never)]
unsafe fn grow_in_place_raw(cx: &mut Cx, x: Sexp, new_len: usize) -> bool {
    cx.scope(|cx, s| {
        // SAFETY: caller's contract.
        let xr = s.root(cx, unsafe { Ref::from_sexp(x, cx) });
        cx.grow_in_place(xr, new_len)
    })
}

/// Whether a list held by its variable only may hold `v` as it is.
/// `NULL` deletes an element instead. `R_FixupRHS` copies a value that
/// contains the list, which would be a cycle: a vector, closure or
/// environment holding the list counts as a reference to it, so the list
/// would be shared; values of the other types (calls, pairlists) are left to
/// the full assignment.
///
/// # Safety
/// `v` is a live object.
// R: memory.c:R_FixupRHS
unsafe fn storable(cx: &Cx, v: Sexp) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        v != cx.unbound().sexp()
            && matches!(
                v.typ(),
                LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP | CLOSXP | BUILTINSXP | ENVSXP
            )
    }
}

/// The assignment's value is its right-hand side.
fn finish_fast(act: &Act, dst: Reg, rhs: Reg) {
    if dst != rhs {
        // SAFETY: a register's live value, moved to another register.
        unsafe { act.set(dst, act.get(rhs)) };
        act.kill(rhs, u32::MAX);
    }
}

/// `x$name <- v` where it is one store: `x` is this frame's variable, and
/// either a list nothing else holds with an element of that name, or an
/// environment with an ordinary binding of it.
///
/// # Safety
/// `plan` is a live `Op::BcAssign` plan constant of this isolate, of one
/// `K_DOLLAR` step.
#[inline(never)]
unsafe fn try_dollar_fast(cx: &mut Cx, act: &Act, dst: Reg, rhs: Reg, plan: Sexp) -> bool {
    if cx.no_inplace() {
        return false;
    }
    cx.scope(|cx, s| {
        // SAFETY: the caller's contract. The value is boxed first, which may
        // collect: the plan is rooted over it, and all else is read after it.
        unsafe {
            let plan = s.root(cx, Ref::from_sexp(plan, cx));
            let Ok(v) = crate::vm::boxed(cx, act, rhs) else { return false };
            let el = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
            let plan = plan.bind(cx).sexp();
            let member = el(el(el(plan, P_SETTERS), 0), S_WHAT);
            let rho = act.obj(R_ENV);
            let Some(x) = cx.local_plain_value_raw(rho, el(plan, P_SYM)) else { return false };
            match x.typ() {
                ENVSXP => {
                    if v == cx.unbound().sexp() || !cx.store_existing_raw(x, member, v) {
                        return false;
                    }
                }
                VECSXP => {
                    if cx.shared(Ref::from_sexp(x, cx)) || !storable(cx, v) || links::has_uncommitted_ref(cx, x) {
                        return false;
                    }
                    let Some(i) = named_elt(cx, Ref::from_sexp(x, cx), Ref::from_sexp(member, cx)) else {
                        return false;
                    };
                    x.set_elt(i, v);
                }
                _ => return false,
            }
        }
        finish_fast(act, dst, rhs);
        true
    })
}

/// The first element of the list `x` named as the symbol `member`, found by
/// identity: equal ASCII strings are one CHARSXP. `None` says nothing (the
/// name may match in another encoding, or in part).
#[inline]
pub(crate) fn named_elt(cx: &Cx, x: Ref<'_>, member: Ref<'_>) -> Option<usize> {
    let sym = member.as_sym()?;
    if !sym.name_is_ascii() || sym.name_bytes().is_empty() {
        return None;
    }
    let names = robigo_rtbuiltins::attrib::get_sym(cx, x, robigo_rtcore::RSym::Names)?;
    if names.is_altrep() {
        return None;
    }
    let (names, want) = (names.as_vector::<robigo_rtcore::Char<'_>>()?, sym.name(cx));
    (0..names.len()).find(|&i| names.get(i) == want)
}

/// Cheap inline pre-filter before calling [`try_simple_subassign_fast`]:
/// rejects non-`[<-`/`[[<-`, multi-step, and expression-index plans in ~10
/// instructions with no out-of-line call. `x$name <- v` is
/// [`try_dollar_fast`]'s.
///
/// # Safety
/// `plan` is a live `Op::BcAssign` plan constant of this isolate.
#[inline(always)]
unsafe fn can_fast_subassign(cx: &Cx, plan: Sexp) -> Option<u8> {
    // SAFETY: caller's contract: `plan` is a compiled assignment plan (`PLAN_LEN`-element VECSXP
    // whose P_GETTERS and P_SETTERS are VECSXPs, and each setter step is a STEP_LEN-element VECSXP).
    unsafe {
        let el = |x: Sexp, i: usize| *(x.std_data() as *const Sexp).add(i);
        if el(plan, P_GETTERS).std_len() != 0 {
            return None;
        }
        let setters = el(plan, P_SETTERS);
        if setters.std_len() != 1 {
            return None;
        }
        let step = el(setters, 0);
        let k = *(el(step, S_KIND).std_data() as *const i32) as u8;
        if k == K_DOLLAR {
            return Some(k);
        }
        if k != K_SUB && k != K_SUB2 {
            return None;
        }
        let nil = cx.nil().sexp();
        let a1 = el(step, S_CALL).cdr();
        if a1 == nil {
            return None;
        }
        let a2 = a1.cdr();
        if a2 == nil || !matches!(a2.car().typ(), SYMSXP | INTSXP | REALSXP | LANGSXP) {
            return None;
        }
        let a3 = a2.cdr();
        if a3 == nil {
            return None;
        }
        (a3.cdr() == nil || matches!(a3.car().typ(), SYMSXP | INTSXP | REALSXP)).then_some(k)
    }
}

/// # Safety
/// `plan` is a live assignment plan of `act`'s code (its constant at `plan_k`).
// R: eval.c: STARTASSIGN, STARTASSIGN2, ENDASSIGN, ENDASSIGN2 (bcEval)
// (never inlined into the VM loop: its body would shape the loop's code)
#[inline(never)]
pub unsafe fn run(
    cx: &mut Cx,
    act: &mut Act,
    dst: Reg,
    rhs: Reg,
    plan: Sexp,
    plan_k: u16,
    super_: bool,
) -> RResult<()> {
    act.protect_callers(cx);
    // SAFETY: caller's contract; callers are now protected.
    unsafe { run_protected(cx, act, dst, rhs, plan, plan_k, super_) }
}

/// As [`run`], after `act.protect_callers(cx)` has already run (used by
/// `Op::BcAssignTop`, which borrows `act.root(R_ENV)` across the call).
///
/// # Safety
/// As [`run`].
#[inline]
pub(crate) unsafe fn run_protected(
    cx: &mut Cx,
    act: &Act,
    dst: Reg,
    rhs: Reg,
    plan: Sexp,
    plan_k: u16,
    super_: bool,
) -> RResult<()> {
    let mut box_retry = false;
    if !super_ {
        // SAFETY: `plan` is a live assignment plan constant of this isolate (caller's contract).
        match unsafe { can_fast_subassign(cx, plan) } {
            Some(K_DOLLAR) => {
                // SAFETY: caller's contract. Note `try_dollar_fast` may box/collect
                // before returning `false`, so `run_slow` reloads `plan` from the
                // rooted `R_CODE` constant pool via `plan_k`.
                if unsafe { try_dollar_fast(cx, act, dst, rhs, plan) } {
                    return Ok(());
                }
            }
            Some(_) => {
                // SAFETY: caller's contract.
                match unsafe { try_simple_subassign_fast(cx, act, dst, rhs, plan) } {
                    Store::Done => return Ok(()),
                    Store::Box => box_retry = true,
                    Store::No => {}
                }
            }
            None => {}
        }
    }
    // SAFETY: caller's contract; `run_slow` reloads `plan` from rooted `R_CODE`.
    unsafe { run_slow(cx, act, dst, rhs, plan_k, super_, box_retry) }
}

/// Slow path of [`run_protected`], kept out of line so the `Store::Done` fast
/// path pays no frame setup or register spills for `cx.scope` / `body`.
/// Reloads the assignment plan from `act`'s rooted code object (`plan_k`) so
/// any allocation/moving GC in `try_dollar_fast` or `try_simple_subassign_fast`
/// cannot leave a stale `plan` pointer.
///
/// # Safety
/// `plan_k` is a verified constant-pool index of `act`'s live code object
/// holding the assignment plan.
#[inline(never)]
unsafe fn run_slow(
    cx: &mut Cx,
    act: &Act,
    dst: Reg,
    rhs: Reg,
    plan_k: u16,
    super_: bool,
    box_retry: bool,
) -> RResult<()> {
    cx.scope(|cx, s| {
        // SAFETY: `act.obj(R_CODE)` is the rooted running code object and
        // `plan_k` is its verified assignment plan constant index.
        let (plan, as_eval) = unsafe {
            let v = crate::code::View::of(act.obj(R_CODE));
            (s.root(cx, Ref::from_sexp(v.k(plan_k), cx)), v.profile == Profile::AsEval)
        };
        if box_retry {
            crate::vm::boxed(cx, act, rhs)?;
            let p = plan.bind(cx).sexp();
            // SAFETY: the rooted plan.
            if unsafe { try_simple_subassign_fast(cx, act, dst, rhs, p) } == Store::Done {
                return Ok(());
            }
        }
        let saverhs = {
            let v = crate::vm::boxed(cx, act, rhs)?;
            // SAFETY: a register's live object.
            s.root(cx, unsafe { Ref::from_sexp(v, cx) })
        };
        act.kill(rhs, u32::MAX);
        let rho = act.root(R_ENV);
        // INCLNK_stack_commit: the stack's values hold links meanwhile
        let old = links::commit(cx);
        let r = if as_eval {
            body_as_eval(cx, s, plan, rho, saverhs, super_)
        } else {
            body(cx, s, plan, rho, saverhs, super_)
        };
        links::release(cx, old);
        r?;
        // (R_Visible as the setter calls left it: bcEval's ENDASSIGN; a
        // tail assignment's invisibility is the code's, cmp.R's INVISIBLE)
        act.out(dst).set(cx, saverhs.bind(cx));
        Ok(())
    })
}

/// [`body`] in code that runs in place of `Eval` code
/// ([`crate::eval_tier`]): inside applydefine's `CTXT_CCODE` record, whose
/// call, the assignment, `error()` and `warning()` report.
// R: eval.c:applydefine
#[cold]
#[inline(never)]
fn body_as_eval(
    cx: &mut Cx,
    s: Scope<'_>,
    plan: Root<'_>,
    rho: Root<'_>,
    saverhs: Root<'_>,
    super_: bool,
) -> RResult<()> {
    let setters = s.root(cx, field(cx, plan, P_SETTERS));
    if setters.bind(cx).len().is_none_or(|n| n == 0) {
        return body(cx, s, plan, rho, saverhs, super_);
    }
    let step = s.root(cx, field(cx, setters, 0));
    let call = s.root(cx, field(cx, step, S_REPORT));
    let base = s.root(cx, cx.base_env());
    match cx.with_context(robigo_rtcore::ctxt::CCODE, call, base, base, None, |cx, _| {
        body(cx, s, plan, rho, saverhs, super_)
    }) {
        Ok(()) => Ok(()),
        Err(robigo_rtcore::Left::Exit(e)) => Err(e),
        Err(robigo_rtcore::Left::Landed(_)) => unreachable!("robigo: an exit landed at an assignment's record"),
    }
}

// (inlined into `run`, the hot one of its two callers)
#[inline(always)]
fn body(cx: &mut Cx, s: Scope<'_>, plan: Root<'_>, rho: Root<'_>, saverhs: Root<'_>, super_: bool) -> RResult<()> {
    let sym = s.root(cx, field(cx, plan, P_SYM));
    // the right-hand side counts a reference meanwhile (STARTASSIGN's
    // `if (refrhs) INCREMENT_REFCNT`, STARTASSIGN2's always;
    // FIXUP_RHS_NAMED does nothing under reference counting), dropped on
    // every path out as the AST's applydefine drops it here
    let refrhs = (super_ || saverhs.bind(cx).maybe_referenced()).then(|| {
        let p = std::ptr::NonNull::new(saverhs.as_ptr() as *mut robigo_rtcore::Slot).unwrap();
        // SAFETY: a slot of the caller's scope, which outlives the guard,
        // holding the value.
        unsafe {
            let mut l = links::Linked::slots(p);
            l.link_next();
            l
        }
    });
    // STARTASSIGN: the target's binding cell and value
    let (cell, value) = if super_ {
        let cell = crate::assign::find_var_loc(cx, s, sym, rho)?;
        let en = crate::assign::enclos(cx, s, rho);
        let o = s.out(cx);
        let v = o.root();
        crate::eval::eval(cx, sym, en, o)?;
        (cell, v)
    } else {
        let o = s.out(cx);
        let cell = o.root();
        let found = cx.find_var_loc_in_frame(rho, sym, o)?;
        let v = s.out(cx).root();
        let o = v.reset(cx);
        // R: eval.c:BINDING_VALUE returns R_UnboundValue for active bindings
        // without calling the active-binding function, so STARTASSIGN routes
        // through EnsureLocal (which performs both reads and any dup write).
        if found {
            cx.var_loc_value_non_active(cell, o);
        } else {
            o.set(cx, cx.unbound());
        }
        let r = v.bind(cx);
        if r == cx.unbound() || r.sexptype() == PROMSXP {
            let (v, cell) = crate::assign::ensure_local(cx, s, sym, rho)?;
            (cell, v)
        } else {
            (cell, v)
        }
    };
    let has_cell = cell.bind(cx).sexptype() != NILSXP;
    let maybe_in_assign = has_cell && cx.assignment_pending(cell.bind(cx));
    if has_cell {
        cx.set_assignment_pending(cell, true);
    }
    if maybe_in_assign || cx.shared(value.bind(cx)) {
        dup(cx, s, value)?;
    }
    let getters = s.root(cx, field(cx, plan, P_GETTERS));
    let ng = getters.bind(cx).as_vector::<Ref<'_>>().unwrap().len();
    let setters = s.root(cx, field(cx, plan, P_SETTERS));
    let ns = setters.bind(cx).as_vector::<Ref<'_>>().unwrap().len();
    let mut rhs = saverhs;
    if ng == 0 && ns == 1 {
        let step = s.root(cx, setters.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0));
        rhs = with_expression(cx, step, |cx| setter(cx, s, step, value, rhs, rho))?;
    } else {
        let mut vals = vec![value];
        // the getter calls, from the inside out
        for j in 0..ng {
            let step = s.root(cx, getters.bind(cx).as_vector::<Ref<'_>>().unwrap().get(j));
            let lhs = *vals.last().unwrap();
            let v = with_expression(cx, step, |cx| getter(cx, s, step, lhs, rho))?;
            // SWAP: an extracted value that may be shared, or whose container
            // may be (it went through a closure), is copied
            let x = v.bind(cx);
            if cx.referenced(x) && (cx.shared(x) || cx.shared(lhs.bind(cx))) {
                dup(cx, s, v)?;
            }
            vals.push(v);
        }
        // the setter calls, from the outside in
        for k in 0..ns {
            let step = s.root(cx, setters.bind(cx).as_vector::<Ref<'_>>().unwrap().get(k));
            let lhs = vals[vals.len() - 1 - k];
            rhs = with_expression(cx, step, |cx| setter(cx, s, step, lhs, rhs, rho))?;
        }
    }
    // ENDASSIGN
    if has_cell {
        cx.set_assignment_pending(cell, false);
    }
    if super_ {
        let en = crate::assign::enclos(cx, s, rho);
        cx.set_var(sym, rhs, en)?;
    } else {
        cx.define_var(sym, rhs, rho)?;
    }
    if let Some(l) = refrhs {
        l.release();
    }
    Ok(())
}

fn with_expression<'s>(cx: &mut Cx, step: Root<'_>, f: impl FnOnce(&mut Cx) -> RResult<Root<'s>>) -> RResult<Root<'s>> {
    let report = field(cx, step, S_REPORT).sexp();
    let fin = {
        let f = field(cx, step, S_FINAL);
        // SAFETY: a logical scalar.
        unsafe { *(f.sexp().std_data() as *const i32) != 0 }
    };
    // SAFETY: a constant of the plan, which the rooted code keeps.
    unsafe { cx.set_bc_expression_final(report, fin) };
    let r = f(cx);
    // SAFETY: R_NilValue.
    unsafe { cx.set_bc_expression(cx.nil().sexp()) };
    r
}

fn dup(cx: &mut Cx, s: Scope<'_>, x: Root<'_>) -> RResult<()> {
    let o = s.out(cx);
    let d = o.root();
    cx.shallow_duplicate(x, o)?;
    x.replace_from(cx, d);
    Ok(())
}

// ---- getters ----------------------------------------------------------------------

fn getter<'s>(cx: &mut Cx, s: Scope<'s>, step: Root<'_>, lhs: Root<'_>, rho: Root<'_>) -> RResult<Root<'s>> {
    let call = s.root(cx, field(cx, step, S_CALL));
    let what = s.root(cx, field(cx, step, S_WHAT));
    let out = s.out(cx);
    let v = out.root();
    match kind(cx, step) {
        K_DOLLAR => dollar(cx, s, call, what, lhs, rho, out)?,
        k @ (K_SUB | K_SUB2 | K_SUB_PUNT | K_SUB2_PUNT) => {
            let sub2 = matches!(k, K_SUB2 | K_SUB2_PUNT);
            if lhs.bind(cx).is_object() && dispatch(cx, s, if sub2 { "[[" } else { "[" }, call, lhs, rho, &out)? {
                cx.set_visible(true);
                return Ok(v);
            }
            // an index bcEval loads (LDCONST) sets R_Visible; a punt step's
            // (PUSHCONSTARG) does not
            let ev = if matches!(k, K_SUB | K_SUB2) {
                default_args::<true>(cx, s, call, step, lhs, rho, None)?
            } else {
                default_args::<false>(cx, s, call, step, lhs, rho, None)?
            };
            let args = ev.args(cx);
            cx.materialize_subset_args(args)?;
            if sub2 {
                robigo_rtbuiltins::subset::do_subset2_dflt(cx, call, args, rho, out)?;
            } else {
                robigo_rtbuiltins::subset::do_subset_dflt(cx, call, args, rho, out)?;
            }
            cx.set_visible(true);
        }
        _ => generic(cx, s, call, what, step, lhs, None, rho, out)?,
    }
    Ok(v)
}

// ---- setters ----------------------------------------------------------------------

fn setter<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    step: Root<'_>,
    lhs: Root<'_>,
    rhs: Root<'_>,
    rho: Root<'_>,
) -> RResult<Root<'s>> {
    let call = s.root(cx, field(cx, step, S_CALL));
    let what = s.root(cx, field(cx, step, S_WHAT));
    let vexpr = s.root(cx, field(cx, step, S_VEXPR));
    let lhs = s.root(cx, lhs.bind(cx));
    let out = s.out(cx);
    let v = out.root();
    cx.mark_assignment_call(call);
    // (MAYBE_SHARED(lhs): shallow_duplicate, in every setter op)
    if cx.shared(lhs.bind(cx)) {
        dup(cx, s, lhs)?;
    }
    match kind(cx, step) {
        K_DOLLAR => {
            // DOLLARGETS
            if lhs.bind(cx).is_object() {
                let ncall = dollar_call(cx, s, call, what, Some(rhs))?;
                if dispatch(cx, s, "$<-", ncall, lhs, rho, &out)? {
                    return Ok(v);
                }
            }
            robigo_rtbuiltins::subassign::subassign3_dflt(cx, call, lhs, what, rhs, out)?;
        }
        k @ (K_SUB | K_SUB2 | K_SUB_PUNT | K_SUB2_PUNT) => {
            let sub2 = matches!(k, K_SUB2 | K_SUB2_PUNT);
            if lhs.bind(cx).is_object() {
                let ncall = rhs_call(cx, s, call, rhs)?;
                if dispatch(cx, s, if sub2 { "[[<-" } else { "[<-" }, ncall, lhs, rho, &out)? {
                    return Ok(v);
                }
            }
            // an index bcEval loads (LDCONST) sets R_Visible; a punt step's
            // (PUSHCONSTARG) does not
            let ev = if matches!(k, K_SUB | K_SUB2) {
                default_args::<true>(cx, s, call, step, lhs, rho, Some(rhs))?
            } else {
                default_args::<false>(cx, s, call, step, lhs, rho, Some(rhs))?
            };
            let args = ev.args(cx);
            cx.materialize_subset_args(args)?;
            if sub2 {
                robigo_rtbuiltins::subassign::do_subassign2_dflt(cx, call, args, rho, out)?;
            } else {
                robigo_rtbuiltins::subassign::do_subassign_dflt(cx, call, args, rho, out)?;
            }
        }
        _ => generic(cx, s, call, what, step, lhs, Some((vexpr, rhs)), rho, out)?,
    }
    Ok(v)
}

// R: eval.c:bcEval DOLLAR
pub(crate) fn dollar(
    cx: &mut Cx,
    s: Scope<'_>,
    call: Root<'_>,
    member: Root<'_>,
    x: Root<'_>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    if x.bind(cx).is_object() {
        let ncall = dollar_call(cx, s, call, member, None)?;
        if dispatch(cx, s, "$", ncall, x, rho, &out)? {
            cx.set_visible(true);
            return Ok(());
        }
    }
    if x.bind(cx).sexptype() == VECSXP
        && !x.bind(cx).is_altrep()
        && let Some(i) = named_elt(cx, x.bind(cx), member.bind(cx))
    {
        out.set(cx, x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
        cx.set_visible(true);
        return Ok(());
    }
    let sym = member.bind(cx).as_sym().unwrap();
    if x.bind(cx).sexptype() == ENVSXP && sym.name_is_ascii() {
        // R_subset3_dflt's lookup of installTrChar(name), the symbol itself
        robigo_rtbuiltins::subset::env_value_sym(cx, x, member, out)?;
    } else {
        let name = s.root(cx, sym.name(cx).as_ref());
        robigo_rtbuiltins::subset::subset3_dflt(cx, x, name, call, out)?;
    }
    cx.set_visible(true);
    Ok(())
}

// ---- dispatch -----------------------------------------------------------------------

// R: eval.c:tryDispatch
pub(crate) fn dispatch(
    cx: &mut Cx,
    s: Scope<'_>,
    generic: &'static str,
    call: Root<'_>,
    x: Root<'_>,
    rho: Root<'_>,
    out: &Out<'_>,
) -> RResult<bool> {
    let c = call.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap();
    let first_tag = (c.tag().sexptype() != NILSXP).then(|| s.root(cx, c.tag()));
    let (first_expr, rest) = (s.root(cx, c.car()), s.root(cx, c.cdr()));
    let first = ev_promise(cx, s, first_expr, x)?;
    crate::dispatch::dispatch_special_tagged(cx, generic, call, first, first_tag, rest, false, rho, out, None)
}

// R: eval.c:tryAssignDispatch
fn rhs_call<'s>(cx: &mut Cx, s: Scope<'s>, call: Root<'_>, rhs: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let n = o.root();
    cx.duplicate(call, o)?;
    let mut last = n.bind(cx).sexp();
    // SAFETY: a fresh copy of a call with arguments.
    unsafe {
        while last.cdr() != cx.nil().sexp() {
            last = last.cdr();
        }
    }
    let l = s.root(cx, raw(cx, last));
    // SAFETY: a cell of the rooted copy.
    let e = s.root(cx, unsafe { Ref::from_sexp(last.car(), cx) });
    let p = crate::assign::rhs_promise(cx, s, e, rhs)?;
    cx.set_car(l, p);
    Ok(n)
}

// R: eval.c: DOLLAR, DOLLARGETS
fn dollar_call<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    call: Root<'_>,
    member: Root<'_>,
    rhs: Option<Root<'_>>,
) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let n = o.root();
    cx.duplicate(call, o)?;
    let name = s.out(cx).root();
    let o = name.reset(cx);
    cx.build(o, |cx| {
        let nm = member.bind(cx).as_sym().unwrap();
        let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
        v.set(0, nm.name(cx));
        Ok(v.finish().into())
    })?;
    let third = s.root(cx, raw(cx, n.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr().sexp()));
    cx.set_car(third, name);
    if let Some(rhs) = rhs {
        let fourth = s.root(cx, raw(cx, third.bind(cx).as_cons().unwrap().cdr().sexp()));
        let e = s.root(cx, fourth.bind(cx).as_cons().unwrap().car());
        let p = crate::assign::rhs_promise(cx, s, e, rhs)?;
        cx.set_car(fourth, p);
    }
    Ok(n)
}

// ---- the default methods' arguments ------------------------------------------------

/// The arguments of a subset or subassign default method: the object,
/// then the call's arguments after `*tmp*` (but a setter's `value`),
/// evaluated as compiled code evaluates them (`cmpIndices`,
/// `cmpBuiltinArgs(missingOK = TRUE)`: an empty argument, or a symbol
/// bound to the missing argument, is R_MissingArg; tags kept), then the
/// setter's value tagged `value`. `LOAD_CONST`: a constant index is a
/// load that sets R_Visible (cmpIndices' LDCONST); not on a punt step
/// (empty or named arguments: cmpBuiltinArgs' PUSHCONSTARG). One instance
/// each, so the common one has no test. A call whose code the step holds
/// ([`S_PARTS`]) runs that code.
fn default_args<'s, const LOAD_CONST: bool>(
    cx: &mut Cx,
    s: Scope<'s>,
    call: Root<'_>,
    step: Root<'_>,
    x: Root<'_>,
    rho: Root<'_>,
    value: Option<Root<'_>>,
) -> RResult<Evaluated<'s>> {
    let st_value = prims::state(cx).syms.value;
    let nil = cx.nil().sexp();
    // A single index needs one root, even for growth or a coercion that
    // missed the in-place path. Keep its descriptor on the Rust stack.
    let first = call.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr();
    let single = first.as_cons().filter(|cell| {
        if value.is_some() {
            cell.cdr().as_cons().is_some_and(|last| last.cdr().sexp() == nil)
        } else {
            cell.cdr().sexp() == nil
        }
    });
    let single = single.map(|cell| (s.root(cx, cell.car()), cell.tag().sexp()));
    let many;
    let args = if let Some(arg) = &single {
        std::slice::from_ref(arg)
    } else {
        many = args_of(cx, s, call, value.is_some());
        &many
    };
    let mut ev = Evaluated::new(cx, s, args.len() + 1 + value.is_some() as usize);
    ev.next(nil).set(cx, x.bind(cx));
    // (read once: almost no step holds a code; direct read avoids an
    // out-of-line `field` call on the hot `x[i] <- v` path)
    // SAFETY: `step` is a rooted plan step VECSXP of length `STEP_LEN`.
    let has_parts = unsafe { *(step.bind(cx).sexp().std_data() as *const Sexp).add(S_PARTS) } != nil;
    if has_parts {
        eval_default_args_with_parts::<LOAD_CONST>(cx, step, args, rho, &mut ev)?;
    } else {
        for &(a, tag) in args {
            let o = ev.next(tag);
            eval_arg::<LOAD_CONST>(cx, a, rho, true, o)?;
        }
    }
    if let Some(v) = value {
        ev.next(st_value).set(cx, v.bind(cx));
    }
    Ok(ev)
}

/// [`default_args`]'s argument loop when the step carries its own index
/// codes ([`S_PARTS`]). Kept out of [`default_args`] so the common
/// no-parts path stays small.
#[cold]
#[inline(never)]
fn eval_default_args_with_parts<'s, const LOAD_CONST: bool>(
    cx: &mut Cx,
    step: Root<'_>,
    args: &[(Root<'s>, Sexp)],
    rho: Root<'_>,
    ev: &mut Evaluated<'s>,
) -> RResult<()> {
    for (j, &(a, tag)) in args.iter().enumerate() {
        let o = ev.next(tag);
        let part = step_part(cx, step, j);
        if !part.is_null() {
            cx.scope(|cx, s| {
                // SAFETY: a constant of the step, live with the plan.
                let c = s.root(cx, unsafe { Ref::from_sexp(part, cx) });
                crate::eval::eval_code_inline(cx, c, rho, o)
            })?;
            continue;
        }
        eval_arg::<LOAD_CONST>(cx, a, rho, true, o)?;
    }
    Ok(())
}

fn args_of<'s>(cx: &Cx, s: Scope<'s>, call: Root<'_>, setter: bool) -> Vec<(Root<'s>, Sexp)> {
    let mut v = Vec::new();
    let mut c = call.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr();
    while let Some(cell) = c.as_cons() {
        if setter && cell.cdr().sexp() == cx.nil().sexp() {
            break;
        }
        v.push((s.root(cx, cell.car()), cell.tag().sexp()));
        c = cell.cdr();
    }
    v
}

/// An argument expression evaluated as compiled code does in this frame:
/// a call by its code (compiled with the assignment), at the code's own
/// depth; a symbol looked up (`GETVAR`, or `GETVAR_MISSOK` with
/// `missing_ok`: a binding to the missing argument is R_MissingArg); an
/// empty argument R_MissingArg; a constant itself. R_Visible as bcEval
/// leaves it: a symbol's GETVAR sets it, a constant's LDCONST with
/// `LOAD_CONST` (PUSHCONSTARG does not), a call's code sets its own.
#[inline(always)]
fn eval_arg<const LOAD_CONST: bool>(
    cx: &mut Cx,
    a: Root<'_>,
    rho: Root<'_>,
    missing_ok: bool,
    out: Out<'_>,
) -> RResult<()> {
    let e = a.bind(cx);
    let missing = cx.missing_arg();
    if e == missing {
        out.set(cx, missing);
        return Ok(());
    }
    match e.sexptype() {
        LANGSXP => crate::eval::eval_bytecode_inline(cx, a, rho, out),
        SYMSXP => {
            let sym = e.sexp();
            // (GETVAR and GETVAR_MISSOK set R_Visible, before the lookup)
            cx.set_visible(true);
            // SAFETY: `e` is a rooted symbol.
            if missing_ok && unsafe { crate::eval::keepmiss_missing(cx, sym, rho) }? {
                out.set(cx, cx.missing_arg());
                return Ok(());
            }
            // SAFETY: `e` is a rooted symbol.
            unsafe { crate::eval::symbol_value(cx, sym, rho, out) }
        }
        _ => {
            // (an index's LDCONST sets R_Visible; a builtin's argument is
            // PUSHCONSTARG, which does not)
            out.set(cx, e);
            if LOAD_CONST {
                cx.set_visible(true);
            }
            Ok(())
        }
    }
}

// ---- GETTER_CALL, SETTER_CALL --------------------------------------------------------

// R: eval.c: GETFUN, CHECKFUN, GETTER_CALL, SETTER_CALL (bcEval)
#[allow(clippy::too_many_arguments)]
fn generic(
    cx: &mut Cx,
    s: Scope<'_>,
    call: Root<'_>,
    what: Root<'_>,
    step: Root<'_>,
    lhs: Root<'_>,
    value: Option<(Root<'_>, Root<'_>)>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let fun = s.out(cx).root();
    if what.bind(cx).sexptype() == SYMSXP {
        // "could not find function" reported as error() reports it
        let o = fun.reset(cx);
        cx.find_fun3(what, rho, None, o)?;
    } else {
        let o = fun.reset(cx);
        crate::eval::eval_bytecode_inline(cx, what, rho, o)?;
        if !matches!(fun.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP) {
            return Err(cx.error("attempt to apply non-function"));
        }
    }
    let tmp = prims::state(cx).syms.tmpval;
    // SAFETY: an immortal symbol.
    let tmpr = s.root(cx, unsafe { Ref::from_sexp(tmp, cx) });
    let setter = value.is_some();
    match fun.bind(cx).sexptype() {
        BUILTINSXP => {
            let args = args_of(cx, s, call, setter);
            let n = builtin_count(cx, &args, rho)?;
            let mut ev = Evaluated::new(cx, s, 1 + n + setter as usize);
            ev.next(cx.nil().sexp()).set(cx, lhs.bind(cx));
            builtin_args(cx, &mut ev, &args, step, rho)?;
            if let Some((_, rhs)) = value {
                let vs = prims::state(cx).syms.value;
                ev.next(vs).set(cx, rhs.bind(cx));
            }
            check_for_missings(cx, &ev, call)?;
            let a = ev.args(cx);
            call_builtin(cx, call, fun, a, rho, out)
        }
        SPECIALSXP => {
            let o = s.out(cx);
            let args = o.root();
            let rest = s.root(cx, call.bind(cx).as_cons().unwrap().cdr());
            cx.duplicate(rest, o)?;
            let p = ev_promise(cx, s, tmpr, lhs)?;
            cx.set_car(args, p);
            if let Some((vexpr, rhs)) = value {
                let mut last = args.bind(cx).sexp();
                // SAFETY: a fresh copy of the call's arguments.
                unsafe {
                    while last.cdr() != cx.nil().sexp() {
                        last = last.cdr();
                    }
                }
                let l = s.root(cx, raw(cx, last));
                let p = crate::assign::rhs_promise(cx, s, vexpr, rhs)?;
                cx.set_car(l, p);
            }
            // PRIMFUN(fun)(call, fun, args, rho): `@<-`, `[<-` and `[[<-` take
            // the two apart, so their methods see the compiler's call
            // (`*tmp*` in it); R_Visible as the special leaves it, no eval
            // around it
            // SAFETY: a rooted primitive of this isolate.
            let name = unsafe { prims::def(cx, fun.bind(cx).sexp()) }.name;
            if name == "@<-" {
                return crate::specials::slot_gets(cx, call, Some(args), rho, out);
            }
            let o = s.out(cx);
            let ncall = o.root();
            let head = s.root(cx, call.bind(cx).as_cons().unwrap().car());
            cx.build(o, |cx| cx.lcons(head.bind(cx), args.bind(cx)))?;
            match name {
                "[<-" => crate::specials::subassign_apart(cx, call, ncall, rho, out),
                "[[<-" => crate::specials::subassign2_apart(cx, call, ncall, rho, out),
                _ => crate::apply::apply_special(cx, ncall, fun, rho, out),
            }
        }
        _ => {
            let list = closure_args(cx, s, call, step, setter, rho)?;
            let first = mk_ev_promise(cx, s, tmpr, lhs)?;
            let o = s.out(cx);
            let full = o.root();
            cx.build(o, |cx| cx.cons(first.bind(cx), list.bind(cx)))?;
            if let Some((vexpr, rhs)) = value {
                let p = mk_ev_promise(cx, s, vexpr, rhs)?;
                append(cx, s, full, p, prims::state(cx).syms.value)?;
            }
            crate::call::apply_closure(cx, call, fun, full, rho, None, out)
        }
    }
}

fn mk_ev_promise<'s>(cx: &mut Cx, s: Scope<'s>, expr: Root<'_>, value: Root<'_>) -> RResult<Root<'s>> {
    let p = cx.retry_alloc(|cx| {
        // SAFETY: rooted objects; nothing collects in this interval.
        unsafe {
            let p = crate::args::mk_promise(cx, expr.bind(cx).sexp(), cx.nil().sexp())?;
            p.set_car(value.bind(cx).sexp());
            Ok(p)
        }
    })?;
    // SAFETY: fresh.
    Ok(s.root(cx, unsafe { Ref::from_sexp(p, cx) }))
}

fn append(cx: &mut Cx, s: Scope<'_>, list: Root<'_>, x: Root<'_>, tag: Sexp) -> RResult<()> {
    let o = s.out(cx);
    let cell = o.root();
    cx.build(o, |cx| {
        // SAFETY: an immortal symbol.
        let t = unsafe { Ref::from_sexp(tag, cx) }.as_sym().unwrap();
        cx.cons_tagged(x.bind(cx), cx.nil(), t)
    })?;
    let mut last = list.bind(cx).sexp();
    // SAFETY: a rooted pairlist.
    unsafe {
        while last.cdr() != cx.nil().sexp() {
            last = last.cdr();
        }
    }
    let l = s.root(cx, raw(cx, last));
    cx.set_cdr(l, cell);
    Ok(())
}

fn builtin_count(cx: &mut Cx, args: &[(Root<'_>, Sexp)], rho: Root<'_>) -> RResult<usize> {
    let dots = prims::state(cx).syms.dots;
    let mut n = 0;
    for (a, _) in args {
        if a.bind(cx).sexp() == dots {
            // SAFETY: an immortal symbol and a rooted environment.
            if let RawBinding::Value(h) = unsafe { cx.var_lookup_raw(dots, rho.bind(cx).sexp()) } {
                let h = raw(cx, h);
                if h.sexptype() == DOTSXP {
                    n += h.len().unwrap_or(0);
                }
            }
        } else {
            n += 1;
        }
    }
    Ok(n)
}

// R: eval.c: MAKEPROM, PUSHCONSTARG, DOMISSING, DODOTS (builtin frames)
fn builtin_args(
    cx: &mut Cx,
    ev: &mut Evaluated<'_>,
    args: &[(Root<'_>, Sexp)],
    step: Root<'_>,
    rho: Root<'_>,
) -> RResult<()> {
    let dots = prims::state(cx).syms.dots;
    for (j, &(a, tag)) in args.iter().enumerate() {
        if a.bind(cx).sexp() == dots {
            dots_values(cx, ev, rho)?;
            continue;
        }
        let o = ev.next(tag);
        let t = a.bind(cx).sexptype();
        if !matches!(t, SYMSXP | LANGSXP) {
            // SAFETY: a constant of the call.
            unsafe { crate::eval::mark_not_mutable(a.bind(cx).sexp()) };
        }
        if a.bind(cx) == cx.missing_arg() {
            o.set(cx, cx.missing_arg());
            continue;
        }
        let code = if matches!(t, SYMSXP | LANGSXP) { step_code(cx, step, j) } else { Sexp::NULL };
        if !code.is_null() {
            cx.scope(|cx, s| {
                // SAFETY: a constant of the step, live with the plan.
                let c = s.root(cx, unsafe { Ref::from_sexp(code, cx) });
                crate::eval::eval_bytecode_inline(cx, c, rho, o)
            })?;
            continue;
        }
        eval_arg::<false>(cx, a, rho, false, o)?;
    }
    Ok(())
}

fn dots_values(cx: &mut Cx, ev: &mut Evaluated<'_>, rho: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let dots = prims::state(cx).syms.dots;
        // SAFETY: an immortal symbol.
        let d = s.root(cx, unsafe { Ref::from_sexp(dots, cx) });
        let h = s.out(cx);
        let hr = h.root();
        cx.find_var(d, rho, h)?;
        let t = hr.bind(cx).sexptype();
        if !(t == DOTSXP || t == NILSXP) {
            if hr.bind(cx) != cx.missing_arg() {
                return Err(cx.error("'...' used in an incorrect context"));
            }
            return Ok(());
        }
        // (one root each for the cursor and the element: no slot per cell)
        let car = s.out(cx).root();
        while let Some(c) = hr.bind(cx).as_cons() {
            let tag = c.tag().sexp();
            car.replace_with(cx, |cx| Ok(hr.bind(cx).as_cons().unwrap().car()))?;
            let o = ev.next(tag);
            crate::eval::eval(cx, car, rho, o)?;
            hr.replace_with(cx, |cx| Ok(hr.bind(cx).as_cons().unwrap().cdr()))?;
        }
        Ok(())
    })
}

// R: eval.c:checkForMissings, signalMissingArgError
fn check_for_missings(cx: &mut Cx, ev: &Evaluated<'_>, call: Root<'_>) -> RResult<()> {
    let missing = cx.missing_arg();
    if !(0..ev.len()).any(|i| ev.root(i).bind(cx) == missing) {
        return Ok(());
    }
    let mut k = 1;
    let mut c = call.bind(cx).as_cons().unwrap().cdr();
    while let Some(cell) = c.as_cons() {
        if cell.car() == missing {
            return Err(cx.error_call(Some(call), &format!("argument {k} is empty")));
        }
        k += 1;
        c = cell.cdr();
    }
    Ok(())
}

// R: eval.c: MAKEPROM, PUSHCONSTARG, DOMISSING, DODOTS (closure frames)
fn closure_args<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    call: Root<'_>,
    step: Root<'_>,
    setter: bool,
    rho: Root<'_>,
) -> RResult<Root<'s>> {
    let args = args_of(cx, s, call, setter);
    let dots = prims::state(cx).syms.dots;
    let missing = cx.missing_arg().sexp();
    let mut items: Vec<(Root<'s>, Sexp)> = Vec::new();
    for (j, (a, tag)) in args.into_iter().enumerate() {
        let x = a.bind(cx).sexp();
        if x == dots {
            // SAFETY: an immortal symbol and a rooted environment.
            match unsafe { cx.var_lookup_raw(dots, rho.bind(cx).sexp()) } {
                RawBinding::Value(h) if raw(cx, h).sexptype() == DOTSXP || h == cx.nil().sexp() => {
                    let hr = s.root(cx, raw(cx, h));
                    let mut c = hr.bind(cx);
                    let mut elts = Vec::new();
                    while let Some(cell) = c.as_cons() {
                        elts.push((s.root(cx, cell.car()), cell.tag().sexp()));
                        c = cell.cdr();
                    }
                    for (e, t) in elts {
                        if e.bind(cx).sexp() == missing {
                            items.push((e, t));
                        } else {
                            let p = promise(cx, s, e, rho, false)?;
                            items.push((p, t));
                        }
                    }
                }
                RawBinding::Value(h) if h == missing => {}
                _ => return Err(cx.error("'...' used in an incorrect context")),
            }
            continue;
        }
        if x == missing {
            items.push((a, tag));
            continue;
        }
        // SAFETY: a live part of the call.
        match unsafe { x.typ() } {
            SYMSXP | LANGSXP => {
                // (a translated step's promise holds its own code)
                let code = step_code(cx, step, j);
                let e = if code.is_null() {
                    a
                } else {
                    // SAFETY: a constant of the step, live with the plan.
                    s.root(cx, unsafe { Ref::from_sexp(code, cx) })
                };
                let p = promise(cx, s, e, rho, true)?;
                items.push((p, tag));
            }
            _ => {
                // SAFETY: as above.
                unsafe { crate::eval::mark_not_mutable(x) };
                items.push((a, tag));
            }
        }
    }
    let o = s.out(cx);
    let l = o.root();
    cx.build(o, |cx| {
        let mut l = cx.nil();
        for (v, t) in items.iter().rev() {
            l = if *t == cx.nil().sexp() {
                cx.cons(v.bind(cx), l)?
            } else {
                // SAFETY: a tag is a symbol (immortal).
                let t = unsafe { Ref::from_sexp(*t, cx) }.as_sym().unwrap();
                cx.cons_tagged(v.bind(cx), l, t)?
            };
        }
        Ok(l)
    })?;
    Ok(l)
}

fn promise<'s>(cx: &mut Cx, s: Scope<'s>, e: Root<'_>, rho: Root<'_>, bytecode: bool) -> RResult<Root<'s>> {
    let p = cx.retry_alloc(|cx| {
        // SAFETY: rooted objects; nothing collects in this interval.
        unsafe {
            let p = crate::args::mk_promise(cx, e.bind(cx).sexp(), rho.bind(cx).sexp())?;
            if bytecode {
                p.set_extra(p.extra() | robigo_heap::extra::promise::BYTECODE);
            }
            Ok(p)
        }
    })?;
    // SAFETY: fresh.
    Ok(s.root(cx, unsafe { Ref::from_sexp(p, cx) }))
}

/// Call the builtin `fun` with `args` for `call`, `R_Visible` as the
/// builtin leaves it: GETTER_CALL and SETTER_CALL call `PRIMFUN` without
/// its `PRIMPRINT` (`return(attr(z, "a") <- invisible(9))` is invisible).
// R: eval.c:bcEval (GETTER_CALL, SETTER_CALL: BUILTINSXP)
fn call_builtin(
    cx: &mut Cx,
    call: Root<'_>,
    fun: Root<'_>,
    args: Args<'_>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    // SAFETY: a rooted primitive of this isolate.
    let def = *unsafe { prims::def(cx, fun.bind(cx).sexp()) };
    let Kind::Builtin(f, _) = def.kind else { unreachable!("robigo: a special called as a builtin") };
    crate::call::enter_builtin(cx, &def, args)?;
    // a builtin may change what an argument expression evaluates to or
    // look at an argument: values computed early are dropped (crate::early)
    cx.note_effect();
    f(cx, call, args, rho, out)
}
