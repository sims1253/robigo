#![allow(unsafe_code)]

mod batch;

use crate::call::{builtin_evallist, call_special};
use crate::compile;
use crate::ir::Reg;
use crate::native_jit::{Active, Tier};
use crate::prims::{self, Kind};
use crate::vm::{self, Act};
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{Cx, Out, RResult, Ref, Root, Slot, ctxt};
use std::ptr::NonNull;

/// # Safety
/// `fun` is a live SPECIALSXP and `call` a live call of `cx`'s isolate
/// (constants of `act`'s code, or rooted).
pub unsafe fn special_fn(cx: &mut Cx, act: &Act, dst: Reg, fun: Sexp, call: Sexp) -> RResult<()> {
    if dst == crate::ir::NO_REG && !cx.any_fun_trace() {
        return Ok(());
    }
    if cx.any_fun_trace() || dst == crate::ir::NO_REG {
        // SAFETY: the caller's contract: `fun` and `call` are live.
        return unsafe { crate::call::call_special_fn(cx, act, dst, fun, call) };
    }
    // SAFETY: the caller's contract: `fun` and `call` are live.
    unsafe { call_special(cx, act, dst, fun, call) }
}

// R: eval.c:eval (SPECIALSXP)
pub fn apply_special(cx: &mut Cx, call: Root<'_>, fun: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    apply_special_args(cx, call, None, fun, rho, out)
}

// R: objects.c:applyMethod (SPECIALSXP)
pub fn apply_special_args(
    cx: &mut Cx,
    call: Root<'_>,
    args: Option<Root<'_>>,
    fun: Root<'_>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    // SAFETY: a rooted primitive of this isolate.
    let off = unsafe { prims::offset(fun.bind(cx).sexp()) };
    let def = prims::state(cx).defs[off];
    match def.kind {
        Kind::Fn(f) => {
            let flag = def.print();
            // a builtin may change what an argument expression evaluates to or
            // look at an argument: values computed early are dropped (crate::early)
            cx.note_effect();
            cx.set_visible(flag != 1);
            f(cx, call, fun, args, rho, out)?;
            if flag < 2 {
                cx.set_visible(flag != 1);
            }
            Ok(())
        }
        Kind::Special(sp) => {
            if prims::state(cx).ref_eval.get() {
                return crate::ref_eval::run_special(cx, call, args, fun, sp, def, rho, out);
            }
            if sp == prims::Special::Quote {
                cx.set_visible(true);
                return do_quote(cx, call, args, out);
            }
            cx.scope(|cx, s| {
                let code = compile::compile_special_with(cx, call, args, off)?;
                // SAFETY: fresh.
                let code = s.root(cx, unsafe { Ref::from_sexp(code, cx) });
                let slot = NonNull::new(out.root().as_ptr() as *mut Slot).unwrap();
                // the code's root is the call's own `eval` (its operands are
                // compiled under eval's PROTECT(op) and PROTECT(e)), two
                // protections below the special's entry
                cx.with_pp_excess(-2, |cx| {
                    // SAFETY: the code and environment rooted; the destination
                    // is an empty slot.
                    unsafe { vm::exec(cx, code.bind(cx).sexp(), rho.bind(cx).sexp(), slot, false, false) }.map(drop)
                })
            })
        }
        Kind::Builtin(f, _) => cx.scope(|cx, s| {
            let (vals, names) = {
                let c = call.bind(cx);
                let (mut vals, mut names) = (Vec::new(), Vec::new());
                let mut a = match args {
                    Some(a) => a.bind(cx).as_cons(),
                    None => c.as_cons().and_then(|c| c.cdr().as_cons()),
                };
                while let Some(cell) = a {
                    vals.push(cell.car());
                    names.push(cell.tag().as_sym());
                    a = cell.cdr().as_cons();
                }
                (vals, names)
            };
            let named = names.iter().any(Option::is_some);
            let args = s.args(cx, &vals, named.then_some(&names[..]));
            crate::call::check_internal_arity(cx, &def, args.len())?;
            let flag = def.print();
            cx.note_effect();
            if flag < 2 {
                cx.set_visible(flag != 1);
            }
            f(cx, call, args, rho, out)?;
            if flag < 2 {
                cx.set_visible(flag != 1);
            }
            Ok(())
        }),
    }
}

// R: coerce.c:do_quote
fn do_quote(cx: &mut Cx, call: Root<'_>, args: Option<Root<'_>>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let arglist = match args {
            Some(a) => a,
            None => s.root(cx, call.bind(cx).as_cons().map_or(cx.nil(), |c| c.cdr())),
        };
        let n = arglist.bind(cx).len().unwrap_or(0);
        prims::check_arity(cx, call, n, "quote", 1, false)?;
        if let Some(tag) = arglist.bind(cx).as_cons().and_then(|c| c.tag().as_sym()) {
            let supplied = tag.name_bytes();
            if !b"expr".starts_with(supplied) {
                let msg = cx.tr_r_fmt("supplied argument name '%s' does not match '%s'", &[supplied, b"expr"]);
                return Err(cx.error_call_bytes(Some(call), &msg));
            }
            if !supplied.is_empty() && supplied.len() < b"expr".len() && cx.warn_partial_match_args() {
                let supplied = supplied.to_vec();
                cx.partial_match_warning(Some(call), &supplied, b"expr")?;
            }
        }
        let val = s.root(cx, arglist.bind(cx).as_cons().unwrap().car());
        cx.mark_not_mutable(val);
        out.set(cx, val.bind(cx));
        Ok(())
    })
}

/// The isolate's `force_and_call` hook: `R_forceAndCall(call, n, rho)`
/// (`lapply`'s and `vapply`'s `FUN(X[[i]], ...)` with `n` 1, `mapply`'s
/// call, `forceAndCall`), under its PROTECT(fun) and the arguments' or
/// the call's: the function is `findFun` of a symbol head, else the head
/// evaluated; a primitive is called as `eval` calls it but with no
/// `check_stack_balance`; a closure is applied to the call's promised
/// arguments, the first `n` forced before its body runs.
// R: eval.c:R_forceAndCall
pub fn force_and_call(cx: &mut Cx, call: Root<'_>, n: i32, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    force_and_call_with(cx, call, n, rho, None, out)
}

pub fn force_and_call_indexed(
    cx: &mut Cx,
    call: Root<'_>,
    rho: Root<'_>,
    x: Root<'_>,
    ind: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    if cx.ext::<robigo_rtbuiltins::apply::ApplyBatch>().is_none() {
        cx.set_ext(batch::hooks());
    }
    force_and_call_with(cx, call, 1, rho, Some((x, ind)), out)
}

fn force_and_call_with(
    cx: &mut Cx,
    call: Root<'_>,
    n: i32,
    rho: Root<'_>,
    direct: Option<(Root<'_>, Root<'_>)>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        // SAFETY: the head of the rooted call.
        let head = s.root(cx, unsafe { Ref::from_sexp(call.bind(cx).sexp().car(), cx) });
        let f = s.out(cx);
        let fr = f.root();
        if head.bind(cx).sexptype() == SYMSXP {
            // findFun: an error if there is none
            // SAFETY: an immortal symbol and a rooted environment.
            match unsafe { cx.fun_lookup_raw(head.bind(cx).sexp(), rho.bind(cx).sexp()) } {
                // SAFETY: a function bound in a live frame.
                Some(fun) => f.set(cx, unsafe { Ref::from_sexp(fun, cx) }),
                None => cx.find_fun3(head, rho, None, f)?,
            }
        } else {
            crate::eval::eval(cx, head, rho, f)?;
        }
        // SAFETY: a rooted object.
        let t = unsafe { fr.bind(cx).sexp().typ() };
        cx.with_pp_excess(2, |cx| match t {
            SPECIALSXP => apply_special(cx, call, fr, rho, out),
            BUILTINSXP => builtin_evallist(cx, call, fr, rho, out, false, None),
            CLOSXP => {
                let out = match direct {
                    Some((x, ind)) => match <Active as Tier>::try_apply(cx, call, fr, rho, x, ind, out)? {
                        None => return Ok(()),
                        Some(out) => out,
                    },
                    None => out,
                };
                let pargs = s.out(cx).root();
                let o = pargs.reset(cx);
                crate::dispatch::promise_call_args(cx, call, rho, o)?;
                // the first n arguments forced: promises, else GNU R's errors
                let mut i = 0;
                while i < n {
                    // the i-th cell, read again after each forcing (which
                    // may collect)
                    let p = {
                        let mut a = pargs.bind(cx).as_cons();
                        for _ in 0..i {
                            a = a.and_then(|c| c.cdr().as_cons());
                        }
                        match a {
                            Some(c) => c.car().sexp(),
                            None => break,
                        }
                    };
                    // SAFETY: a live element of the rooted list (nothing
                    // collected since it was read).
                    if unsafe { p.typ() } == PROMSXP {
                        cx.scope(|cx, s2| {
                            // SAFETY: as above; rooted at once.
                            let pr = s2.root(cx, unsafe { Ref::from_sexp(p, cx) });
                            if i == 0
                                && let Some((x, ind)) = direct
                                && force_x_i(cx, s2, call, pr, rho, x, ind)?
                            {
                                return Ok(());
                            }
                            if force_plain(cx, s2, pr, rho)? {
                                return Ok(());
                            }
                            let o = s2.out(cx);
                            // R: eval(p, rho)
                            crate::eval::eval_promise(cx, pr, o)
                        })?;
                    } else if p == cx.missing_arg().sexp() {
                        let msg = format!("argument {} is empty", i + 1);
                        return Err(cx.error_call(Some(call), &msg));
                    } else {
                        return Err(cx.error("something weird happened"));
                    }
                    i += 1;
                }
                crate::call::apply_closure(cx, call, fr, pargs, rho, None, out)
            }
            _ => Err(cx.error("attempt to apply non-function")),
        })
    })
}

/// The levels below the caller the general force of `X[[i]]`'s promise
/// reaches: `eval` of the promise, of `X[[i]]`, and of `[[`'s argument `X`
/// (or `i`), each `INCREMENT_EVAL_DEPTH` (S1 checked them against eval.c
/// and subset.c). The guard asks one level more, a margin: at exactly the
/// limit the general path runs, and is exact there.
pub(crate) const X_I_DEPTH: i32 = 3;

/// C stack a general force of `X[[i]]` may use, at least: below this
/// headroom the general path runs (its `R_CheckStack` raises where GNU R's
/// does).
pub(crate) const X_I_STACK: usize = 256 * 1024;

/// `forcePromise` of lapply's `X[[i]]` promise `p` with its value computed
/// directly, when GNU R's force of it is unobservable (true; false: the
/// caller forces it as usual, nothing done here that it would not do).
///
/// GNU R's `R_forceAndCall` forces the first argument before the closure's
/// frame is made: `eval(p)` → `forcePromise` → `eval(X[[i]])` →
/// `do_subset2` → `R_DispatchOrEvalSP`, which evaluates `X` and `i` and
/// dispatches on nothing for an unclassed `X` → `do_subset2_dflt`. Four
/// `eval`s, so four evaluation-count ticks.
///
/// Taken only when none of that can be seen, all decided before anything
/// is done (otherwise the general path, untouched):
/// - none of the four ticks polls (`evalcount + 4 <= 1000`): no interrupt
///   check or finalizer could run between the reads GNU R makes, so the
///   ticks are the count alone, added at once;
/// - no safepoint work is pending (the general force serves it at its
///   entry: a collection, then the finalizers it makes pending, run at
///   GNU R's next poll);
/// - the depth and C stack checks of the four `eval`s cannot fail
///   (headroom first; the general path raises where GNU R does);
/// - the guards: `p` is the call's own unforced `X[[i]]` in `rho`, `X` in
///   `rho` is still `x` with no class, `i` still `ind`, and `[[` from `rho`
///   is base's primitive.
///
/// The value is `do_subset2_dflt`'s own, after the special's
/// `materialize_subset_args`; the promise is left as `forcePromise` leaves
/// it (PRVALUE, PRSEEN 0, PRENV R_NilValue; PRCODE the call's `X[[i]]`,
/// which `substitute` and `sys.call()` show).
// R: eval.c:R_forceAndCall, forcePromise, eval; subset.c:do_subset2
#[allow(clippy::too_many_arguments)]
fn force_x_i(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'_>,
    call: Root<'_>,
    p: Root<'_>,
    rho: Root<'_>,
    x: Root<'_>,
    ind: Root<'_>,
) -> RResult<bool> {
    // the promise is the call's X[[i]] (an AST one, unforced, in rho)
    let Some(tmp) = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()).map(|c| c.car()) else { return Ok(false) };
    let pv = p.bind(cx);
    let plain = cx.promise_unforced_ast(pv)
        && match pv.view() {
            robigo_rtcore::View::Promise(pr) => pr.code() == tmp && pr.env() == rho.bind(cx),
            _ => false,
        };
    if !plain
        || cx.eval_depth() + X_I_DEPTH + 1 > cx.expressions()
        || !cx.c_stack_headroom(X_I_STACK)
        || cx.safepoint_pending()
        // (`eval::tick` polls when the count passes 1000)
        || cx.evalcount().get() + 4 > 1000
        || !x_i_guards(cx, call, rho, x, ind)
    {
        return Ok(false);
    }
    // the four evaluations' ticks, none of which polls
    cx.evalcount().set(cx.evalcount().get() + 4);
    let v = s.out(cx);
    let vr = v.root();
    // R: subset.c:do_subset2 (the special's default, as specials.rs calls
    // it), at the depth GNU R runs it: eval(p) and eval(X[[i]]) active, so
    // a calling handler of an error signalled there (e.g. an allocation that
    // fails under a lowered mem.maxVSize) sees GNU R's depth on both the
    // direct path and the fallback.
    let depth = cx.eval_depth();
    cx.set_eval_depth(depth + 2);
    let r: RResult<()> = (|| {
        // Fast path: direct element extraction for plain unclassed vectors
        // (standard storage or robigo's compact_intseq) with in-bounds scalar
        // integer `ind`, bypassing `do_subset2_dflt` and `materialize_subset_args`.
        let idx = ind.bind(cx).as_std_ints().filter(|s| s.len() == 1).map(|s| s[0]).filter(|&i| i >= 1);
        let v = match idx {
            Some(i) => element(cx, x, (i - 1) as usize, v)?,
            None => Some(v),
        };
        if let Some(v) = v {
            let tmp = s.root(cx, call.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().car());
            let args = s.args(cx, &[x.bind(cx), ind.bind(cx)], None);
            cx.materialize_subset_args(args)
                .and_then(|()| robigo_rtbuiltins::subset::do_subset2_dflt(cx, tmp, args, rho, v))?;
        }
        Ok(())
    })();
    cx.set_eval_depth(depth);
    r?;
    cx.set_promise_forced(p, vr);
    Ok(true)
}

/// `x[[i + 1]]` of an unclassed vector into `out`, when `x` is in standard
/// storage or a compact sequence and has the element; else `out` back.
/// The caller rejects a classed `x`: it is not looked for here, and its
/// `[[` method would be passed over.
// R: subset.c:do_subset2_dflt
#[inline]
pub(crate) fn element<'o>(cx: &mut Cx, x: Root<'_>, i: usize, out: Out<'o>) -> RResult<Option<Out<'o>>> {
    use robigo_rtcore::View as V;
    let xv = x.bind(cx);
    if xv.needs_rooted_altrep()
        || (xv.is_altrep() && !(xv.is_compact_seq() && xv.attrib().is_none_or(|a| a == cx.nil())))
    {
        return Ok(Some(out));
    }
    match xv.view() {
        V::Int(v) if i < v.len() => {
            let e = v.get(i);
            cx.build_scalar(out, e)?;
        }
        V::Real(v) if i < v.len() => {
            let e = v.get(i);
            cx.build_scalar(out, e)?;
        }
        V::Lgl(v) if i < v.len() => {
            let e = v.get(i);
            cx.build_scalar(out, e)?;
        }
        V::Raw(v) if i < v.len() => {
            let e = v.get(i);
            cx.build_scalar(out, e)?;
        }
        V::Cplx(v) if i < v.len() => {
            let e = v.get(i);
            cx.build_scalar(out, e)?;
        }
        V::List(v) if i < v.len() => out.set(cx, v.get(i)),
        V::Str(v) if i < v.len() => cx.build(out, |cx| {
            let mut u = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
            let V::Str(s) = x.bind(cx).view() else { unreachable!() };
            u.set(0, s.get(i));
            Ok(u.finish().into())
        })?,
        _ => return Ok(Some(out)),
    }
    Ok(None)
}

pub(crate) fn x_i_guards(cx: &Cx, call: Root<'_>, rho: Root<'_>, x: Root<'_>, ind: Root<'_>) -> bool {
    let tmp = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()).map(|c| c.car());
    let Some(t) = tmp.and_then(|t| t.as_cons()) else { return false };
    let Some(t1) = t.cdr().as_cons() else { return false };
    let Some(t2) = t1.cdr().as_cons() else { return false };
    let (b2, xs, is) = (t.car().sexp(), t1.car().sexp(), t2.car().sexp());
    let (xv, rv) = (x.bind(cx), rho.bind(cx).sexp());
    if xv.is_object() {
        return false;
    }
    // SAFETY: the call's symbols, immortal, and a rooted environment.
    unsafe {
        bound_value(cx, xs, rv) == Some(xv.sexp())
            && bound_value(cx, is, rv) == Some(ind.bind(cx).sexp())
            && is_base_subset2(cx, b2, rv)
    }
}

/// Whether the function `sym` names from `rho` is base's `[[`.
///
/// # Safety
/// `sym` is a live symbol and `rho` a live environment of this isolate.
unsafe fn is_base_subset2(cx: &Cx, sym: Sexp, rho: Sexp) -> bool {
    // SAFETY: the caller's contract; read only.
    match unsafe { cx.fun_lookup_raw(sym, rho) } {
        // SAFETY: a function bound in a live frame.
        Some(f) => prims::prim_name(cx, unsafe { Ref::from_sexp(f, cx) }) == Some("[["),
        None => false,
    }
}

/// The object evaluating the symbol `sym` in `rho` reads, when that runs
/// nothing: its binding's value, or a forced promise's.
///
/// # Safety
/// As for [`is_base_subset2`].
unsafe fn bound_value(cx: &Cx, sym: Sexp, rho: Sexp) -> Option<Sexp> {
    // SAFETY: the caller's contract; read only.
    crate::bcassign::forced_value(cx, unsafe { cx.var_lookup_raw(sym, rho) })
}

/// What evaluating an argument reads, as [`plain_read`] finds it.
#[derive(Clone, Copy)]
enum Read {
    /// an object some variable or list holds
    Obj(Sexp),
    /// the element of this vector at this 0-based index
    Elt(Sexp, usize),
}

/// What `expr` evaluates to in `rho` when it is a variable, or `[[` of one
/// element of such an expression by a variable or constant (`x[[i]]`,
/// `mapply`'s `dots[[1L]][[i]]`), its vectors unclassed, so that
/// evaluating it runs no code and allocates its value at most. `ticks` counts
/// the `eval`s GNU R makes, `depth` how deep they nest.
///
/// # Safety
/// `expr` and `rho` are live objects of this isolate, `rho` an environment.
unsafe fn plain_read(cx: &Cx, expr: Sexp, rho: Sexp, ticks: &mut i32, depth: &mut i32) -> Option<Read> {
    *ticks += 1;
    *depth += 1;
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract: a live call's cells and constants, read
    // within this `&Cx` interval.
    unsafe {
        match expr.typ() {
            // (`..1` is read from the dots, not from a variable of that name)
            SYMSXP if expr.gp() & robigo_rtcore::DDVAL != 0 => None,
            SYMSXP => {
                let v = bound_value(cx, expr, rho)?;
                (v != cx.missing_arg().sexp() && v != cx.unbound().sexp()).then_some(Read::Obj(v))
            }
            LANGSXP => {
                let (head, a1) = (expr.car(), expr.cdr());
                if head.typ() != SYMSXP || a1 == nil || a1.tag() != nil {
                    return None;
                }
                let a2 = a1.cdr();
                if a2 == nil || a2.tag() != nil || a2.cdr() != nil || a1.car().typ() == PROMSXP {
                    return None;
                }
                let x = match plain_read(cx, a1.car(), rho, ticks, depth)? {
                    Read::Obj(x) => x,
                    Read::Elt(l, i) if l.typ() == VECSXP && !l.is_altrep() => *(l.std_data() as *const Sexp).add(i),
                    Read::Elt(..) => return None,
                };
                *ticks += 1;
                let i = crate::bcassign::fast_idx_expr(cx, a2.car(), rho)? as usize - 1;
                let xv = Ref::from_sexp(x, cx);
                (!xv.is_object()
                    && robigo_rtbuiltins::attrib::is_vector(xv)
                    && xv.len().is_some_and(|n| i < n)
                    && is_base_subset2(cx, head, rho))
                .then_some(Read::Elt(x, i))
            }
            _ => None,
        }
    }
}

/// `forcePromise` of the promise `p` of an argument [`plain_read`] can read,
/// with its value computed directly: `Reduce`'s `init` and `x[[i]]`,
/// `mapply`'s `dots[[1L]][[i]]`. As for [`force_x_i`], only when GNU R's
/// force of it is unobservable; false, with nothing done, when it is not.
// R: eval.c:R_forceAndCall, forcePromise, eval; subset.c:do_subset2
fn force_plain(cx: &mut Cx, s: robigo_rtcore::Scope<'_>, p: Root<'_>, rho: Root<'_>) -> RResult<bool> {
    let pv = p.bind(cx);
    let code = match pv.view() {
        robigo_rtcore::View::Promise(pr) if cx.promise_unforced_ast(pv) && pr.env() == rho.bind(cx) => pr.code().sexp(),
        _ => return Ok(false),
    };
    if cx.safepoint_pending() || cx.any_fun_trace() || prims::state(cx).ref_eval.get() {
        return Ok(false);
    }
    // (the promise's own eval)
    let (mut ticks, mut levels) = (1, 1);
    // SAFETY: the live promise's code, and a rooted environment.
    let Some(read) = (unsafe { plain_read(cx, code, rho.bind(cx).sexp(), &mut ticks, &mut levels) }) else {
        return Ok(false);
    };
    let depth = cx.eval_depth();
    if depth + levels + 1 > cx.expressions() || !cx.c_stack_headroom(X_I_STACK) || cx.evalcount().get() + ticks > 1000 {
        return Ok(false);
    }
    let (Read::Obj(x) | Read::Elt(x, _)) = read;
    // SAFETY: a live object read above; nothing ran since.
    let x = s.root(cx, unsafe { Ref::from_sexp(x, cx) });
    let v = match read {
        Read::Obj(_) => x,
        Read::Elt(_, i) => {
            let v = s.out(cx);
            let vr = v.root();
            // (the depth GNU R allocates the element at)
            cx.set_eval_depth(depth + 2);
            let left = element(cx, x, i, v);
            cx.set_eval_depth(depth);
            if left?.is_some() {
                return Ok(false);
            }
            vr
        }
    };
    cx.evalcount().set(cx.evalcount().get() + ticks);
    cx.set_promise_forced(p, v);
    Ok(true)
}

// R: eval.c:do_forceAndCall
pub fn do_force_and_call(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    // (applyMethod's promise list: run again on the call over it)
    if args.is_some() {
        return crate::specials::rerun_apart(cx, call, _op, args, rho, out, do_force_and_call);
    }
    cx.scope(|cx, s| {
        let (nexpr, rest) = {
            let args = call.bind(cx).as_cons().map_or(cx.nil(), |c| c.cdr());
            // CADR(call), CDDR(call): R_NilValue past the end
            let c = args.as_cons();
            (c.map_or(cx.nil(), |c| c.car()), c.map_or(cx.nil(), |c| c.cdr()))
        };
        let (nexpr, rest) = (s.root(cx, nexpr), s.root(cx, rest));
        let nv = s.capture(cx, |cx, o| crate::eval::eval(cx, nexpr, rho, o))?;
        let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, nv)?;
        // LCONS(CAR(e), CDR(e)): CDDR(call) as a call
        let e = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let r = rest.bind(cx);
                let (car, cdr) = r.as_cons().map_or((cx.nil(), cx.nil()), |c| (c.car(), c.cdr()));
                cx.lcons(car, cdr)
            })
        })?;
        force_and_call(cx, e, n, rho, out)
    })
}

/// `eval(call, rho)` for a call made at run time (complex assignment's
/// getter and setter calls, `do.call`'s): `eval`'s LANGSXP case, the
/// function found from `rho` and applied, without the call compiler or
/// its cache (the call is new each time; its arguments are evaluated as
/// compiled code, and a language special such as `quote` or `<-` still
/// compiles its own form). Byte code is inactive while it runs, as in
/// `eval`.
// R: eval.c:eval (LANGSXP)
pub fn eval_call(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    if prims::state(cx).ref_eval.get() {
        return crate::ref_eval::eval(cx, call, rho, out);
    }
    cx.set_visible(true);
    crate::eval::tick(cx)?;
    let depthsave = cx.eval_depth();
    cx.eval_depth_at(depthsave + 1)?;
    // R_BCIntActive = 0, saved and restored
    let bc_saved = cx.bc_deactivate();
    // the call's `eval` one level deeper with no protection more
    // (robigo_rtcore's ppacct)
    let r = cx.with_pp_excess(-1, |cx| {
        cx.scope(|cx, s| {
            let f = s.out(cx);
            let fr = f.root();
            // SAFETY: the head of the rooted call.
            let head = s.root(cx, unsafe { Ref::from_sexp(call.bind(cx).sexp().car(), cx) });
            if head.bind(cx).sexptype() == SYMSXP {
                // SAFETY: an immortal symbol and a rooted environment.
                match unsafe { cx.fun_lookup_raw(head.bind(cx).sexp(), rho.bind(cx).sexp()) } {
                    // SAFETY: a function bound in a live frame.
                    Some(fun) => f.set(cx, unsafe { Ref::from_sexp(fun, cx) }),
                    None => {
                        let g = cx.global_context();
                        let ecall = if g.callflag() == ctxt::CCODE { s.root(cx, g.call()) } else { call };
                        cx.find_fun3(head, rho, Some(ecall), f)?;
                    }
                }
            } else {
                crate::eval::eval(cx, head, rho, f)?;
            }
            apply_resolved(cx, call, fr, rho, out)
        })
    });
    cx.bc_restore(bc_saved);
    cx.set_eval_depth(depthsave);
    r
}

/// Apply an already-resolved function `fr` to `call` in `rho` (shared by
/// [`eval_call`] and `debug::try_eval_debug_special` so an active binding
/// returning a non-matching function is invoked only once).
pub(crate) fn apply_resolved(cx: &mut Cx, call: Root<'_>, fr: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    // R: eval.c:1223 (RTRACE on runtime-constructed calls, e.g. do.call;
    // BUILTINSXP traces inside `builtin_evallist`).
    let fr_ref = fr.bind(cx);
    if fr_ref.rtrace() && matches!(fr_ref.sexptype(), SPECIALSXP | CLOSXP) {
        crate::debug::trace_call(cx, call, rho, false)?;
    }
    // the function's entry: eval's PROTECT(op), then evalList's result
    // (a builtin), PROTECT(e) (a special) or the promised arguments (a
    // closure)
    cx.with_pp_excess(2, |cx| {
        // SAFETY: a rooted object.
        let t = unsafe { fr.bind(cx).sexp().typ() };
        if t == SPECIALSXP || t == BUILTINSXP {
            // eval's check_stack_balance, `save` after PROTECT(op)
            // SAFETY: a rooted primitive of this isolate.
            let name = unsafe { prims::def(cx, fr.bind(cx).sexp()) }.name;
            let save = cx.pp_save(-1);
            if t == SPECIALSXP {
                apply_special(cx, call, fr, rho, out)?;
            } else {
                builtin_evallist(cx, call, fr, rho, out, false, None)?;
            }
            cx.check_stack_balance(name.as_bytes(), save);
            return Ok(());
        }
        match t {
            CLOSXP => crate::args::apply(
                cx,
                call,
                fr,
                crate::args::Source::Site(crate::ir::NO_SITE, 0),
                None,
                rho,
                None,
                None,
                true,
                out,
            ),
            _ => Err(cx.error("attempt to apply non-function")),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{Encoding, OwnedIsolate};

    #[test]
    fn element_and_lapply_strsxp_survive_moving_gc_retry() {
        let mut iso =
            OwnedIsolate::with_options(robigo_rtcore::Options { vsize: Some(1_048_576), ..Default::default() });
        let cx = iso.cx();
        crate::install_with(cx, None);
        crate::set_compiler(cx, crate::jit::Compiler::V2);
        // SAFETY: no C code holds raw SEXPs across this unit test.
        unsafe { cx.set_gc_move(true) };

        let expected: [&[u8]; 4] = [b"alpha", b"beta", b"gamma", b"delta"];

        // 1. Direct `element()` on a fresh nursery STRSXP under moving GC:
        //    pin `max_vsize` to the current vector heap size, fill all but
        //    <= 1,024 cells with unrooted garbage, allocate `x` in the nursery,
        //    and loop `element()` until `alloc_vector::<Char>(1)` returns
        //    `Err(NeedGc)`, triggers a moving GC that relocates `x`, and
        //    retries `cx.build` before `u.set(0, s.get(i))`.
        cx.scope(|cx, s| {
            let v_limit = cx.heap_report().v_size;
            assert!(cx.set_max_vsize(Some(v_limit * 8)));

            let scratch_r = s.out(cx).root();
            let prefill_epoch = cx.gc_move_epoch();
            for _ in 0..2_000usize {
                let rep = cx.heap_report();
                if rep.v_size.saturating_sub(rep.vecrecs_in_use) <= 1_024 || cx.gc_move_epoch() > prefill_epoch {
                    break;
                }
                let o = scratch_r.reset(cx);
                cx.build(o, |cx| Ok(cx.alloc_vector::<f64>(1_000)?.finish().into())).unwrap();
            }
            // Release the last throwaway vector so the NeedGc collection frees it.
            let _ = scratch_r.reset(cx);

            let x = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(expected.len())?;
                        for (i, bytes) in expected.iter().enumerate() {
                            let c = cx.mk_char(bytes, Encoding::Native)?;
                            v.set(i, c);
                        }
                        Ok(v.finish().into())
                    })
                })
                .unwrap();

            let out_r = s.out(cx).root();
            let epoch_before = cx.gc_move_epoch();
            let x_addr_before = x.bind(cx).sexp();
            let mut moved = false;
            let mut x_relocated = false;
            let mut after_move = 0usize;
            for k in 0..4_000usize {
                let i = k % expected.len();
                let out = out_r.reset(cx);
                let left = element(cx, x, i, out).unwrap();
                assert!(left.is_none(), "expected direct element fast path for STRSXP[{i}]");
                let got = out_r.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap();
                assert_eq!(got.len(), 1);
                assert_eq!(got.get(0).bytes(), expected[i]);
                if !moved && cx.gc_move_epoch() > epoch_before {
                    moved = true;
                    x_relocated = x.bind(cx).sexp() != x_addr_before;
                } else if moved {
                    after_move += 1;
                    if after_move >= 16 {
                        break;
                    }
                }
            }
            assert!(cx.set_max_vsize(None));
            assert!(moved, "expected moving GC to run during element() NeedGc retry");
            assert!(x_relocated, "expected nursery STRSXP x to relocate during moving GC");
        });

        // 2. End-to-end `lapply(x, function(e) e)` over a STRSXP
        //    under moving GC + gctorture(1, 0).
        cx.scope(|cx, s| {
            let src = "lapply <- function(X, FUN, ...) .Internal(lapply(X, FUN)); \
                       x <- c('alpha', 'beta', 'gamma', 'delta'); \
                       lapply(x, function(e) e)";
            let ex = s.capture(cx, |cx, o| crate::lower::parse(cx, src, o)).unwrap();
            let n = ex.bind(cx).as_vector::<Ref<'_>>().unwrap().len();
            let g = s.root(cx, cx.global_env());
            let base = s.root(cx, cx.base_env());
            cx.gc_torture(1, 0);
            let mut last = None;
            for i in 0..n {
                let e = s.root(cx, ex.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                let out = s.out(cx);
                let out_r = out.root();
                let ok = cx.toplevel(g, base, |cx| crate::eval::eval(cx, e, g, out)).unwrap();
                assert!(ok, "lapply over STRSXP failed under moving GC torture");
                last = Some(out_r);
            }
            cx.gc_torture(0, 0);
            let res = last.unwrap();
            let list = res.bind(cx).as_vector::<Ref<'_>>().unwrap();
            assert_eq!(list.len(), expected.len());
            for (i, want) in expected.iter().enumerate() {
                let elt = list.get(i).as_vector::<robigo_rtcore::Char<'_>>().unwrap();
                assert_eq!(elt.len(), 1);
                assert_eq!(elt.get(0).bytes(), *want);
            }
        });
    }
}
