//! Applying a function to a call object (GNU R's `eval` of a LANGSXP once
//! the function is found, and `R_forceAndCall`'s): a special applied to its
//! call, and a call made at run time evaluated without compiling it
//! (complex assignment's getter and setter calls). A closure goes through
//! [`crate::call::apply_closure`] (C1's seam), a builtin through `evalList`
//! ([`crate::call::builtin_evallist`]).

#![allow(unsafe_code)]

use crate::call::{builtin_evallist, call_special};
use crate::compile;
use crate::ir::Reg;
use crate::prims::{self, Kind};
use crate::vm::{self, Act};
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{Cx, Out, RResult, Ref, Root, Slot, ctxt};
use std::ptr::NonNull;

/// The special `fun` (a function over its call) for the call `call`, its
/// guard passed: [`crate::ir::Op::SpecialFn`].
///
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

/// A special applied to its call in `rho` (`eval`'s SPECIALSXP case,
/// `R_forceAndCall`'s): a language special's call compiled (with the
/// special inlined) and run; a special that is a function over its call
/// run directly. `R_Visible` as `PRIMPRINT` says.
// R: eval.c:eval (SPECIALSXP)
pub fn apply_special(cx: &mut Cx, call: Root<'_>, fun: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    apply_special_args(cx, call, None, fun, rho, out)
}

/// [`apply_special`] with the arguments `args` (a pairlist) in place of the
/// call's: `applyMethod`'s special method, its arguments the method's
/// promises.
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
        // PRIMFUN(op)(call, op, args, rho): `args` the method's promises
        // (`applyMethod`), `call` the method's `newcall`, which its messages
        // name; None for the call's own arguments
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
            if prims::state(cx).ref_eval {
                return crate::ref_eval::run_special(cx, call, args, fun, sp, def, rho, out);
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
        // a special of the builtin registry (`rep`): its function gets the
        // call's argument expressions (eval.c's SPECIALSXP case)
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

/// The isolate's `force_and_call_indexed` hook: [`force_and_call`] of base's
/// lapply/vapply call `FUN(X[[i]], ...)` with `n` 1, `x` the vector `X`
/// evaluated to and `ind` the one `i` binds, whose first argument's promise
/// may get its value directly ([`force_x_i`]).
pub fn force_and_call_indexed(
    cx: &mut Cx,
    call: Root<'_>,
    rho: Root<'_>,
    x: Root<'_>,
    ind: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    if cx.ext::<robigo_rtbuiltins::apply::ApplyBatch>().is_none() {
        cx.set_ext(robigo_rtbuiltins::apply::ApplyBatch { vapply: batch_vapply, lapply: batch_lapply });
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
                    Some((x, ind)) => match try_apply_native_closure(cx, call, fr, rho, x, ind, out)? {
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
const X_I_DEPTH: i32 = 3;

/// C stack a general force of `X[[i]]` may use, at least: below this
/// headroom the general path runs (its `R_CheckStack` raises where GNU R's
/// does).
const X_I_STACK: usize = 256 * 1024;

/// Extract an unboxed `(JType, raw_bits)` from a plain scalar `Sexp` (or a
/// forced promise holding one).
///
/// # Safety
/// `v` is a live `Sexp` of this isolate.
unsafe fn extract_forced_scalar(cx: &Cx, mut v: Sexp) -> Option<(crate::native_jit::abi::JType, u64)> {
    use crate::native_jit::abi::JType;
    // SAFETY: `v` is a live object of this isolate.
    unsafe {
        if v.typ() == PROMSXP {
            if v.promise_tag() != 0 {
                return None;
            }
            let pv = v.car();
            if pv == cx.unbound().sexp() {
                return None;
            }
            v = pv;
        }
        if !crate::code::plain_scalar(v) {
            return None;
        }
        let d = v.inline_data();
        match v.typ() {
            REALSXP => Some((JType::Real, (*(d as *const f64)).to_bits())),
            INTSXP => Some((JType::Int, (*(d as *const i32)) as u32 as u64)),
            LGLSXP => Some((JType::Lgl, (*(d as *const i32)) as u32 as u64)),
            _ => None,
        }
    }
}

/// Match `fun`'s formals against `(X[[i]] of type ty0, ...)` in `rho`.
/// Returns `Some((nargs, x_slot, arg_types, arg_vals))` where `arg_vals[x_slot]`
/// is populated per element.
///
/// # Safety
/// `fun_sexp` is a live `CLOSXP` and `rho` is a rooted environment.
unsafe fn match_apply_formals(
    cx: &Cx,
    fun_sexp: Sexp,
    rho: Root<'_>,
    ty0: crate::native_jit::abi::JType,
) -> Option<(
    usize,
    usize,
    [crate::native_jit::abi::JType; crate::native_jit::closures::MAX_ARGS],
    [u64; crate::native_jit::closures::MAX_ARGS],
)> {
    use crate::native_jit::abi::JType;
    use crate::native_jit::closures::MAX_ARGS;

    let nil = cx.nil().sexp();
    let dots_sym = prims::state(cx).syms.dots;
    let mut formal_tags = [nil; MAX_ARGS];
    let mut nf = 0usize;
    // SAFETY: `fun_sexp` is a live CLOSXP; `car()` is its formals pairlist.
    unsafe {
        let mut f = fun_sexp.car();
        while f != nil {
            if nf >= MAX_ARGS {
                return None;
            }
            let tag = f.tag();
            if tag == dots_sym {
                return None;
            }
            formal_tags[nf] = tag;
            nf += 1;
            f = f.cdr();
        }
    }
    if nf == 0 {
        return None;
    }

    let mut arg_types = [JType::Real; MAX_ARGS];
    let mut arg_vals = [0u64; MAX_ARGS];

    // SAFETY: `dots_sym` is immortal, `rho` is rooted.
    match unsafe { cx.var_lookup_raw(dots_sym, rho.bind(cx).sexp()) } {
        robigo_rtcore::RawBinding::Unbound => {
            if nf != 1 {
                return None;
            }
            arg_types[0] = ty0;
            Some((1, 0, arg_types, arg_vals))
        }
        robigo_rtcore::RawBinding::Value(v) | robigo_rtcore::RawBinding::Forced(v)
            if v == nil || v == cx.missing_arg().sexp() =>
        {
            if nf != 1 {
                return None;
            }
            arg_types[0] = ty0;
            Some((1, 0, arg_types, arg_vals))
        }
        robigo_rtcore::RawBinding::Value(d) | robigo_rtcore::RawBinding::Forced(d)
            // SAFETY: `d` is a live binding value in rooted `rho`.
            if unsafe { d.typ() } == DOTSXP =>
        {
            let mut filled = [false; MAX_ARGS];
            let mut pos_types = [JType::Real; MAX_ARGS];
            let mut pos_vals = [0u64; MAX_ARGS];
            let mut npos = 1usize;
            pos_types[0] = ty0;
            let mut ndots = 0usize;
            // SAFETY: `d` is a live DOTSXP pairlist in rooted `rho`.
            unsafe {
                let mut cell = d;
                while cell != nil {
                    ndots += 1;
                    if 1 + ndots > nf {
                        return None;
                    }
                    let (ty, raw) = extract_forced_scalar(cx, cell.car())?;
                    let tag = cell.tag();
                    if tag != nil {
                        let slot = formal_tags[..nf].iter().position(|&t| t == tag)?;
                        if filled[slot] {
                            return None;
                        }
                        filled[slot] = true;
                        arg_types[slot] = ty;
                        arg_vals[slot] = raw;
                    } else {
                        pos_types[npos] = ty;
                        pos_vals[npos] = raw;
                        npos += 1;
                    }
                    cell = cell.cdr();
                }
            }
            if 1 + ndots != nf {
                return None;
            }
            let mut x_slot = None;
            let mut pi = 0usize;
            for k in 0..nf {
                if !filled[k] {
                    if pi == 0 {
                        x_slot = Some(k);
                    }
                    arg_types[k] = pos_types[pi];
                    arg_vals[k] = pos_vals[pi];
                    pi += 1;
                }
            }
            Some((nf, x_slot?, arg_types, arg_vals))
        }
        _ => None,
    }
}

/// Read element `k` of plain vector/list `xx` as raw `u64` bits matching `ty0`.
#[inline(always)]
fn read_apply_elem(cx: &Cx, xx: Ref<'_>, k: usize, ty0: crate::native_jit::abi::JType) -> Option<u64> {
    match xx.view() {
        robigo_rtcore::View::Int(vec) => Some(vec.get(k) as u32 as u64),
        robigo_rtcore::View::Real(vec) => Some(vec.get(k).to_bits()),
        robigo_rtcore::View::Lgl(vec) => Some(vec.get(k).0 as u32 as u64),
        robigo_rtcore::View::List(vec) => {
            // SAFETY: `vec.get(k)` is a live element of rooted `xx`.
            let (ty, raw) = unsafe { extract_forced_scalar(cx, vec.get(k).sexp()) }?;
            (ty == ty0).then_some(raw)
        }
        _ => None,
    }
}

/// Chunk size for batch native `vapply`/`lapply` (matches `1000 / 4 = 250` eval ticks).
const APPLY_BATCH_CHUNK: usize = 250;

/// Prepare a batch native apply run, returning `(fun_root, resolved, ty0, x_slot, arg_vals)`.
fn prepare_apply_batch<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    fcall: Root<'_>,
    rho: Root<'_>,
    xx: Root<'_>,
    ind: Root<'_>,
    start: usize,
) -> Option<(
    Root<'s>,
    crate::native_jit::closures::ResolvedApplyClosure,
    crate::native_jit::abi::JType,
    usize,
    [u64; crate::native_jit::closures::MAX_ARGS],
)> {
    use crate::native_jit::abi::JType;

    if cx.any_fun_trace()
        || cx.safepoint_pending()
        || cx.has_pending_interrupt()
        || cx.finalizers_pending()
        || cx.eval_depth() + X_I_DEPTH + 1 > cx.expressions()
        || !cx.c_stack_headroom(X_I_STACK)
        || !x_i_guards(cx, fcall, rho, xx, ind)
    {
        return None;
    }
    // Look up FUN symbol from `fcall.car()` in `rho`.
    // SAFETY: `fcall` is a rooted LANGSXP.
    let head = unsafe { fcall.bind(cx).sexp().car() };
    // SAFETY: `head` is live.
    if unsafe { head.typ() } != SYMSXP {
        return None;
    }
    // SAFETY: `head` is an immortal symbol, `rho` is rooted.
    let fun_sexp = unsafe { cx.fun_lookup_raw(head, rho.bind(cx).sexp()) }?;
    // SAFETY: `fun_sexp` is a live function.
    if unsafe { fun_sexp.typ() } != CLOSXP {
        return None;
    }
    // SAFETY: `fun_sexp` is live; root it across the batch.
    let fun_root = s.root(cx, unsafe { Ref::from_sexp(fun_sexp, cx) });

    let ty0 = {
        let xv = xx.bind(cx);
        let simple_x = !xv.is_package_altrep()
            && (!xv.is_altrep() || (xv.own_class().is_some() && xv.attrib().is_none_or(|a| a == cx.nil())));
        if !simple_x {
            return None;
        }
        match xv.view() {
            robigo_rtcore::View::Int(_) => JType::Int,
            robigo_rtcore::View::Real(_) => JType::Real,
            robigo_rtcore::View::Lgl(_) => JType::Lgl,
            robigo_rtcore::View::List(vec) if start < vec.len() => {
                // SAFETY: `vec.get(start)` is a live element of rooted `xx`.
                unsafe { extract_forced_scalar(cx, vec.get(start).sexp()) }?.0
            }
            _ => return None,
        }
    };

    // SAFETY: `fun_sexp` is live and `rho` is rooted.
    let (nf, x_slot, arg_types, arg_vals) = unsafe { match_apply_formals(cx, fun_sexp, rho, ty0) }?;
    // SAFETY: `fun_sexp` is live and `1 <= nf <= MAX_ARGS`.
    let resolved = unsafe { crate::native_jit::closures::resolve_apply_closure(cx, fun_sexp, nf, &arg_types) }?;
    Some((fun_root, resolved, ty0, x_slot, arg_vals))
}

/// Batch native execution for `vapply` (`common_len == 1`, atomic `ans`).
#[allow(clippy::too_many_arguments)]
fn batch_vapply(
    cx: &mut Cx,
    fcall: Root<'_>,
    rho: Root<'_>,
    xx: Root<'_>,
    ind: Root<'_>,
    ans: Root<'_>,
    common_type: u8,
    start: usize,
    n: usize,
) -> RResult<usize> {
    use crate::native_jit::abi::{JType, JitCtx, STATUS_OK, VIS_FALSE, VIS_KEEP, VIS_TRUE};
    use crate::native_jit::closures::MAX_NATIVE_DEPTH;

    cx.scope(|cx, s| {
        let Some((_fun_root, resolved, ty0, x_slot, mut arg_vals)) =
            prepare_apply_batch(cx, s, fcall, rho, xx, ind, start)
        else {
            return Ok(start);
        };
        let type_ok = match common_type {
            REALSXP => matches!(resolved.ret_ty, JType::Real | JType::Int | JType::Lgl),
            INTSXP => matches!(resolved.ret_ty, JType::Int | JType::Lgl),
            LGLSXP => resolved.ret_ty == JType::Lgl,
            _ => false,
        };
        if !type_ok {
            return Ok(start);
        }

        let ticks_per_elem = 4 + resolved.eval_ticks;
        let avail_ticks = 1000i32.saturating_sub(cx.evalcount().get());
        let chunk = (avail_ticks.max(0) as usize / ticks_per_elem as usize).min(APPLY_BATCH_CHUNK).min(n - start);
        if chunk == 0 {
            // Hand the boundary element back to the ordinary apply loop so it
            // advances `i`, resolves `FUN`/`...`, and polls in exact GNU R order.
            return Ok(start);
        }

        let mut buf = [0u64; APPLY_BATCH_CHUNK];
        let depth_avail = (cx.expressions() - cx.eval_depth()).min(MAX_NATIVE_DEPTH);
        let mut jctx = JitCtx {
            cx: std::ptr::null(),
            poll_ptr: cx.poll_word_ptr(),
            bc_evalcount: cx.bc_evalcount().get(),
            depth_budget: depth_avail,
            deopt_pc: u32::MAX,
            status: STATUS_OK,
            visible: VIS_KEEP,
            no_inplace: u8::from(cx.no_inplace()),
            op_lost: 0,
            slice_out: [0; 3],
        };

        let mut done = 0usize;
        let mut bailed = false;
        let mut last_bc_evalcount = jctx.bc_evalcount;
        let mut last_visible = jctx.visible;
        {
            let cx_ref: &Cx = cx;
            jctx.cx = std::ptr::from_ref(&cx_ref).cast();
            let xv = xx.bind(cx_ref);
            for slot in buf.iter_mut().take(chunk) {
                let Some(raw) = read_apply_elem(cx_ref, xv, start + done, ty0) else {
                    bailed = true;
                    break;
                };
                arg_vals[x_slot] = raw;
                jctx.status = STATUS_OK;
                // SAFETY: `resolved.code_ptr` is finalized Cranelift code matching `ClosureFn`.
                let res = unsafe { (resolved.code_ptr)(&mut jctx, arg_vals[0], arg_vals[1], arg_vals[2], arg_vals[3]) };
                if jctx.status != STATUS_OK {
                    bailed = true;
                    break;
                }
                last_bc_evalcount = jctx.bc_evalcount;
                last_visible = jctx.visible;
                *slot = res;
                done += 1;
            }
        }

        if done > 0 {
            cx.bc_evalcount().set(last_bc_evalcount);
            cx.evalcount().set(cx.evalcount().get() + (done as i32) * ticks_per_elem);
            match (common_type, resolved.ret_ty) {
                (REALSXP, JType::Real) => {
                    let mut owned = cx.owned_mut::<f64>(ans)?;
                    let dst = &mut owned.as_mut_slice()[start..start + done];
                    for (d, &bits) in dst.iter_mut().zip(&buf[..done]) {
                        *d = f64::from_bits(bits);
                    }
                }
                (REALSXP, JType::Int | JType::Lgl) => {
                    let mut owned = cx.owned_mut::<f64>(ans)?;
                    let dst = &mut owned.as_mut_slice()[start..start + done];
                    for (d, &bits) in dst.iter_mut().zip(&buf[..done]) {
                        let v = bits as u32 as i32;
                        *d = if v == i32::MIN { robigo_rtbuiltins::kernel::arith::NA_REAL } else { v as f64 };
                    }
                }
                (INTSXP, JType::Int | JType::Lgl) => {
                    let mut owned = cx.owned_mut::<i32>(ans)?;
                    let dst = &mut owned.as_mut_slice()[start..start + done];
                    for (d, &bits) in dst.iter_mut().zip(&buf[..done]) {
                        *d = bits as u32 as i32;
                    }
                }
                (LGLSXP, JType::Lgl) => {
                    let mut owned = cx.owned_mut::<robigo_rtcore::Lgl>(ans)?;
                    let dst = &mut owned.as_mut_slice()[start..start + done];
                    for (d, &bits) in dst.iter_mut().zip(&buf[..done]) {
                        *d = robigo_rtcore::Lgl(bits as u32 as i32);
                    }
                }
                _ => unreachable!(),
            }
            cx.set_plain_shared(ind, 0, (start + done) as i32)?;
            match last_visible {
                VIS_TRUE => cx.set_visible(true),
                VIS_FALSE => cx.set_visible(false),
                _ => {}
            }
            crate::native_jit::closures::record_apply_stats(cx, done as u64, u64::from(bailed));
        } else if bailed {
            crate::native_jit::closures::record_apply_stats(cx, 1, 1);
        }
        Ok(start + done)
    })
}

/// Batch native execution for `lapply` (writing fresh boxed scalars directly into `ans`).
#[allow(clippy::too_many_arguments)]
fn batch_lapply(
    cx: &mut Cx,
    fcall: Root<'_>,
    rho: Root<'_>,
    xx: Root<'_>,
    ind: Root<'_>,
    ans: Root<'_>,
    start: usize,
    n: usize,
) -> RResult<usize> {
    use crate::native_jit::abi::{JType, JitCtx, STATUS_OK, VIS_FALSE, VIS_KEEP, VIS_TRUE};
    use crate::native_jit::closures::MAX_NATIVE_DEPTH;

    cx.scope(|cx, s| {
        let Some((_fun_root, resolved, ty0, x_slot, mut arg_vals)) =
            prepare_apply_batch(cx, s, fcall, rho, xx, ind, start)
        else {
            return Ok(start);
        };
        if !resolved.fresh_result || !matches!(resolved.ret_ty, JType::Real | JType::Int | JType::Lgl) {
            return Ok(start);
        }

        let ticks_per_elem = 4 + resolved.eval_ticks;
        let avail_ticks = 1000i32.saturating_sub(cx.evalcount().get());
        let chunk = (avail_ticks.max(0) as usize / ticks_per_elem as usize).min(APPLY_BATCH_CHUNK).min(n - start);
        if chunk == 0 {
            return Ok(start);
        }

        let elem_root = s.out(cx).root();
        let mut buf = [0u64; APPLY_BATCH_CHUNK];
        let depth_avail = (cx.expressions() - cx.eval_depth()).min(MAX_NATIVE_DEPTH);
        let mut jctx = JitCtx {
            cx: std::ptr::null(),
            poll_ptr: cx.poll_word_ptr(),
            bc_evalcount: cx.bc_evalcount().get(),
            depth_budget: depth_avail,
            deopt_pc: u32::MAX,
            status: STATUS_OK,
            visible: VIS_KEEP,
            no_inplace: u8::from(cx.no_inplace()),
            op_lost: 0,
            slice_out: [0; 3],
        };

        let mut done = 0usize;
        let mut bailed = false;
        let mut last_bc_evalcount = jctx.bc_evalcount;
        let mut last_visible = jctx.visible;
        {
            let cx_ref: &Cx = cx;
            jctx.cx = std::ptr::from_ref(&cx_ref).cast();
            let xv = xx.bind(cx_ref);
            for slot in buf.iter_mut().take(chunk) {
                let Some(raw) = read_apply_elem(cx_ref, xv, start + done, ty0) else {
                    bailed = true;
                    break;
                };
                arg_vals[x_slot] = raw;
                jctx.status = STATUS_OK;
                // SAFETY: `resolved.code_ptr` is finalized Cranelift code matching `ClosureFn`.
                let res = unsafe { (resolved.code_ptr)(&mut jctx, arg_vals[0], arg_vals[1], arg_vals[2], arg_vals[3]) };
                if jctx.status != STATUS_OK {
                    bailed = true;
                    break;
                }
                last_bc_evalcount = jctx.bc_evalcount;
                last_visible = jctx.visible;
                *slot = res;
                done += 1;
            }
        }

        if done > 0 {
            cx.bc_evalcount().set(last_bc_evalcount);
            cx.evalcount().set(cx.evalcount().get() + (done as i32) * ticks_per_elem);
            for (k, &bits) in buf[..done].iter().enumerate() {
                let o = elem_root.reset(cx);
                match resolved.ret_ty {
                    JType::Real => cx.build_scalar(o, f64::from_bits(bits))?,
                    JType::Int => cx.build_scalar(o, bits as u32 as i32)?,
                    JType::Lgl => cx.build_scalar(o, robigo_rtcore::Lgl(bits as u32 as i32))?,
                    _ => unreachable!(),
                }
                cx.owned_list(ans)?.set(start + k, elem_root);
            }
            cx.set_plain_shared(ind, 0, (start + done) as i32)?;
            match last_visible {
                VIS_TRUE => cx.set_visible(true),
                VIS_FALSE => cx.set_visible(false),
                _ => {}
            }
            crate::native_jit::closures::record_apply_stats(cx, done as u64, u64::from(bailed));
        } else if bailed {
            crate::native_jit::closures::record_apply_stats(cx, 1, 1);
        }
        Ok(start + done)
    })
}

/// Fast path for `lapply` / `vapply` calling a pure scalar closure `fun` on
/// `X[[i]]` (plus optional pre-forced scalar `...` arguments) via the Tier 1
/// Cranelift native closure compiler, bypassing promise allocation, pairlist
/// construction, closure environment allocation, and `RCNTXT`.
fn try_apply_native_closure<'o>(
    cx: &mut Cx,
    call: Root<'_>,
    fun: Root<'_>,
    rho: Root<'_>,
    x: Root<'_>,
    ind: Root<'_>,
    out: Out<'o>,
) -> RResult<Option<Out<'o>>> {
    use crate::native_jit::abi::JType;

    if cx.any_fun_trace()
        || cx.safepoint_pending()
        || cx.has_pending_interrupt()
        || cx.finalizers_pending()
        || cx.eval_depth() + X_I_DEPTH + 1 > cx.expressions()
        || !cx.c_stack_headroom(X_I_STACK)
        || cx.evalcount().get() + 4 > 1000
        || !x_i_guards(cx, call, rho, x, ind)
    {
        return Ok(Some(out));
    }

    // Extract X[[i]] as an unboxed scalar without allocating.
    let (ty0, val0) = {
        let (xv, iv) = (x.bind(cx), ind.bind(cx));
        let Some(idx) = iv.as_std_ints().filter(|s| s.len() == 1).map(|s| s[0]) else {
            return Ok(Some(out));
        };
        if idx < 1 {
            return Ok(Some(out));
        }
        let simple_x = !xv.is_package_altrep()
            && (!xv.is_altrep() || (xv.own_class().is_some() && xv.attrib().is_none_or(|a| a == cx.nil())));
        if !simple_x {
            return Ok(Some(out));
        }
        let idx0 = (idx - 1) as usize;
        match xv.view() {
            robigo_rtcore::View::Int(vec) if idx0 < vec.len() => (JType::Int, vec.get(idx0) as u32 as u64),
            robigo_rtcore::View::Real(vec) if idx0 < vec.len() => (JType::Real, vec.get(idx0).to_bits()),
            robigo_rtcore::View::Lgl(vec) if idx0 < vec.len() => (JType::Lgl, vec.get(idx0).0 as u32 as u64),
            robigo_rtcore::View::List(vec) if idx0 < vec.len() => {
                // SAFETY: `vec.get(idx0)` is a live element of rooted `x`.
                let Some(pair) = (unsafe { extract_forced_scalar(cx, vec.get(idx0).sexp()) }) else {
                    return Ok(Some(out));
                };
                pair
            }
            _ => return Ok(Some(out)),
        }
    };

    let fun_sexp = fun.bind(cx).sexp();
    // SAFETY: `fun_sexp` is a rooted CLOSXP and `rho` is rooted.
    let Some((nf, x_slot, arg_types, mut arg_vals)) = (unsafe { match_apply_formals(cx, fun_sexp, rho, ty0) }) else {
        return Ok(Some(out));
    };
    arg_vals[x_slot] = val0;

    // SAFETY: `fun_sexp` is rooted, `1 <= nf <= MAX_ARGS`.
    let Some((ret_ty, raw_res, eval_ticks)) =
        (unsafe { crate::native_jit::closures::try_call_apply_scalars(cx, fun_sexp, nf, &arg_types, &arg_vals, true) })
    else {
        return Ok(Some(out));
    };

    // Match `force_x_i`'s 4 evaluation-count ticks plus any `Profile::Eval` body ticks.
    cx.evalcount().set(cx.evalcount().get() + 4 + eval_ticks);
    match ret_ty {
        JType::Real => cx.build_scalar(out, f64::from_bits(raw_res))?,
        JType::Int => cx.build_scalar(out, raw_res as u32 as i32)?,
        JType::Lgl => cx.build_scalar(out, robigo_rtcore::Lgl(raw_res as u32 as i32))?,
        _ => return Ok(Some(out)),
    }
    Ok(None)
}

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
        let mut v = Some(v);
        {
            let (xv, iv) = (x.bind(cx), ind.bind(cx));
            let idx = iv.as_std_ints().filter(|s| s.len() == 1).map(|s| s[0]);
            let simple_x = !xv.is_package_altrep()
                && (!xv.is_altrep() || (xv.own_class().is_some() && xv.attrib().is_none_or(|a| a == cx.nil())));
            if simple_x
                && let Some(idx) = idx
                && idx >= 1
            {
                let idx0 = (idx - 1) as usize;
                match xv.view() {
                    robigo_rtcore::View::Int(vec) if idx0 < vec.len() => {
                        let elem = vec.get(idx0);
                        cx.build_scalar(v.take().unwrap(), elem)?;
                    }
                    robigo_rtcore::View::Real(vec) if idx0 < vec.len() => {
                        let elem = vec.get(idx0);
                        cx.build_scalar(v.take().unwrap(), elem)?;
                    }
                    robigo_rtcore::View::Lgl(vec) if idx0 < vec.len() => {
                        let elem = vec.get(idx0);
                        cx.build_scalar(v.take().unwrap(), elem)?;
                    }
                    robigo_rtcore::View::Raw(vec) if idx0 < vec.len() => {
                        let elem = vec.get(idx0);
                        cx.build_scalar(v.take().unwrap(), elem)?;
                    }
                    robigo_rtcore::View::List(vec) if idx0 < vec.len() => {
                        let elem = vec.get(idx0);
                        v.take().unwrap().set(cx, elem);
                    }
                    robigo_rtcore::View::Str(vec) if idx0 < vec.len() => {
                        let elem = s.root(cx, vec.get(idx0));
                        cx.build(v.take().unwrap(), |cx| {
                            let mut u = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
                            u.set(0, elem.bind(cx).as_char().unwrap());
                            Ok(u.finish().into())
                        })?;
                    }
                    _ => {}
                }
            }
        }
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

/// [`force_x_i`]'s guards: `X` in `rho` is `x` without a class, `i` is
/// `ind`, and `[[` from `rho` is base's primitive.
fn x_i_guards(cx: &Cx, call: Root<'_>, rho: Root<'_>, x: Root<'_>, ind: Root<'_>) -> bool {
    let tmp = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()).map(|c| c.car());
    let Some(t) = tmp.and_then(|t| t.as_cons()) else { return false };
    let Some(t1) = t.cdr().as_cons() else { return false };
    let Some(t2) = t1.cdr().as_cons() else { return false };
    let (b2, xs, is) = (t.car().sexp(), t1.car().sexp(), t2.car().sexp());
    let (xv, rv) = (x.bind(cx), rho.bind(cx).sexp());
    if xv.is_object() {
        return false;
    }
    let value_of = |sym: Sexp| -> Option<Sexp> {
        // SAFETY: an immortal symbol and a rooted environment; read only.
        match unsafe { cx.var_lookup_raw(sym, rv) } {
            robigo_rtcore::RawBinding::Value(v) | robigo_rtcore::RawBinding::Forced(v) => {
                // a forced promise reads as its value
                // SAFETY: a live object read from a live frame.
                if unsafe { v.typ() } == PROMSXP {
                    // SAFETY: as above; read within this `&Cx` interval.
                    match unsafe { Ref::from_sexp(v, cx) }.view() {
                        robigo_rtcore::View::Promise(pr) if !pr.is_unboxed() && pr.value() != cx.unbound() => {
                            Some(pr.value().sexp())
                        }
                        _ => None,
                    }
                } else {
                    Some(v)
                }
            }
            _ => None,
        }
    };
    if value_of(xs) != Some(xv.sexp()) || value_of(is) != Some(ind.bind(cx).sexp()) {
        return false;
    }
    // SAFETY: as above.
    match unsafe { cx.fun_lookup_raw(b2, rv) } {
        // SAFETY: a function bound in a live frame.
        Some(f) => prims::prim_name(cx, unsafe { Ref::from_sexp(f, cx) }) == Some("[["),
        None => false,
    }
}

/// `forceAndCall(n, FUN, ...)`: the call `FUN(...)` made of the rest of
/// the call, its first `n` arguments forced before a closure's body runs.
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
    if prims::state(cx).ref_eval {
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
                        // "This picks the correct/better error expression for
                        // replacement calls running in the AST interpreter."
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
            // the arguments from the call in rho, as promiseArgs makes
            // them; a call made at run time has no call site (no match
            // plan)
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
