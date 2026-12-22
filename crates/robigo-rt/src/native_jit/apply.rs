//! `lapply`/`vapply` of a pure scalar closure run by the native tier
//! ([`super::Tier::try_apply`], [`super::Tier::apply_batch`]): one call per
//! element without promises, pairlists, environments or contexts, taken only
//! where `crate::apply`'s `force_x_i` would take its direct force of
//! `X[[i]]` (the same guards).

use crate::apply::{X_I_DEPTH, X_I_STACK, x_i_guards};
use crate::prims;
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{Cx, Out, RResult, Ref, Root};

/// Extract an unboxed `(JType, raw_bits)` from a plain scalar `Sexp` (or a
/// forced promise holding one).
///
/// # Safety
/// `v` is a live `Sexp` of this isolate.
unsafe fn extract_forced_scalar(cx: &Cx, mut v: Sexp) -> Option<(super::abi::JType, u64)> {
    use super::abi::JType;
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
    ty0: super::abi::JType,
) -> Option<(usize, usize, [super::abi::JType; super::closures::MAX_ARGS], [u64; super::closures::MAX_ARGS])> {
    use super::abi::JType;
    use super::closures::MAX_ARGS;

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
fn read_apply_elem(cx: &Cx, xx: Ref<'_>, k: usize, ty0: super::abi::JType) -> Option<u64> {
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
) -> Option<(Root<'s>, super::closures::ResolvedApplyClosure, super::abi::JType, usize, [u64; super::closures::MAX_ARGS])>
{
    use super::abi::JType;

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
        let simple_x = !xv.needs_rooted_altrep()
            && (!xv.is_altrep() || (xv.is_compact_seq() && xv.attrib().is_none_or(|a| a == cx.nil())));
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
    let resolved = unsafe { super::closures::resolve_apply_closure(cx, fun_sexp, nf, &arg_types) }?;
    Some((fun_root, resolved, ty0, x_slot, arg_vals))
}

/// Shared batch native execution loop for `lapply` and `vapply`.
///
/// `check` validates the compiled closure's return/freshness properties before
/// invoking native code; `write_results` stores the `done` raw scalar results
/// into `ans` starting at `start`.
#[allow(clippy::too_many_arguments)]
fn run_apply_batch<C, W>(
    cx: &mut Cx,
    fcall: Root<'_>,
    rho: Root<'_>,
    xx: Root<'_>,
    ind: Root<'_>,
    start: usize,
    n: usize,
    check: C,
    write_results: W,
) -> RResult<usize>
where
    C: FnOnce(&super::closures::ResolvedApplyClosure) -> bool,
    W: FnOnce(&mut Cx, robigo_rtcore::Scope<'_>, super::abi::JType, &[u64]) -> RResult<()>,
{
    use super::abi::{JitCtx, STATUS_OK, VIS_FALSE, VIS_KEEP, VIS_TRUE};
    use super::closures::MAX_NATIVE_DEPTH;

    cx.scope(|cx, s| {
        let Some((_fun_root, resolved, ty0, x_slot, mut arg_vals)) =
            prepare_apply_batch(cx, s, fcall, rho, xx, ind, start)
        else {
            return Ok(start);
        };
        if !check(&resolved) {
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
            let head = &prims::state(cx_ref).active_native;
            let active_frame = crate::framestate::ActiveNativeFrame {
                prev: head.get(),
                meta_idx: resolved.meta_idx,
                kind: crate::framestate::NativeCodeKind::Closure,
                code_stamp: resolved.code_stamp,
                entry_pc: resolved.code_ptr as usize,
                initial_depth: depth_avail,
                depth_budget_ptr: std::ptr::addr_of!(jctx.depth_budget),
                deopt_pc_ptr: std::ptr::addr_of!(jctx.deopt_pc),
            };
            // SAFETY: `active_frame` stays pinned on this stack frame for the whole batch.
            let _guard = unsafe { crate::framestate::ActiveNativeGuard::push(head, &active_frame) };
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
            write_results(cx, s, resolved.ret_ty, &buf[..done])?;
            cx.set_plain_shared(ind, 0, (start + done) as i32)?;
            match last_visible {
                VIS_TRUE => cx.set_visible(true),
                VIS_FALSE => cx.set_visible(false),
                _ => {}
            }
            super::closures::record_apply_stats(cx, done as u64, u64::from(bailed));
        } else if bailed {
            super::closures::record_apply_stats(cx, 1, 1);
        }
        Ok(start + done)
    })
}

/// Batch native execution for `vapply` (`common_len == 1`, atomic `ans`).
#[allow(clippy::too_many_arguments)]
pub(super) fn batch_vapply(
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
    use super::abi::JType;

    run_apply_batch(
        cx,
        fcall,
        rho,
        xx,
        ind,
        start,
        n,
        |resolved| match common_type {
            REALSXP => matches!(resolved.ret_ty, JType::Real | JType::Int | JType::Lgl),
            INTSXP => matches!(resolved.ret_ty, JType::Int | JType::Lgl),
            LGLSXP => resolved.ret_ty == JType::Lgl,
            _ => false,
        },
        |cx, _s, ret_ty, results| {
            let done = results.len();
            match (common_type, ret_ty) {
                (REALSXP, JType::Real) => {
                    let mut owned = cx.owned_mut::<f64>(ans)?;
                    let dst = &mut owned.as_mut_slice()[start..start + done];
                    for (d, &bits) in dst.iter_mut().zip(results) {
                        *d = f64::from_bits(bits);
                    }
                }
                (REALSXP, JType::Int | JType::Lgl) => {
                    let mut owned = cx.owned_mut::<f64>(ans)?;
                    let dst = &mut owned.as_mut_slice()[start..start + done];
                    for (d, &bits) in dst.iter_mut().zip(results) {
                        let v = bits as u32 as i32;
                        *d = if v == i32::MIN { robigo_rtbuiltins::kernel::arith::NA_REAL } else { v as f64 };
                    }
                }
                (INTSXP, JType::Int | JType::Lgl) => {
                    let mut owned = cx.owned_mut::<i32>(ans)?;
                    let dst = &mut owned.as_mut_slice()[start..start + done];
                    for (d, &bits) in dst.iter_mut().zip(results) {
                        *d = bits as u32 as i32;
                    }
                }
                (LGLSXP, JType::Lgl) => {
                    let mut owned = cx.owned_mut::<robigo_rtcore::Lgl>(ans)?;
                    let dst = &mut owned.as_mut_slice()[start..start + done];
                    for (d, &bits) in dst.iter_mut().zip(results) {
                        *d = robigo_rtcore::Lgl(bits as u32 as i32);
                    }
                }
                _ => unreachable!(),
            }
            Ok(())
        },
    )
}

/// Batch native execution for `lapply` (writing fresh boxed scalars directly into `ans`).
#[allow(clippy::too_many_arguments)]
pub(super) fn batch_lapply(
    cx: &mut Cx,
    fcall: Root<'_>,
    rho: Root<'_>,
    xx: Root<'_>,
    ind: Root<'_>,
    ans: Root<'_>,
    start: usize,
    n: usize,
) -> RResult<usize> {
    use super::abi::JType;

    run_apply_batch(
        cx,
        fcall,
        rho,
        xx,
        ind,
        start,
        n,
        |resolved| resolved.fresh_result && matches!(resolved.ret_ty, JType::Real | JType::Int | JType::Lgl),
        |cx, s, ret_ty, results| {
            let elem_root = s.out(cx).root();
            for (k, &bits) in results.iter().enumerate() {
                let o = elem_root.reset(cx);
                match ret_ty {
                    JType::Real => cx.build_scalar(o, f64::from_bits(bits))?,
                    JType::Int => cx.build_scalar(o, bits as u32 as i32)?,
                    JType::Lgl => cx.build_scalar(o, robigo_rtcore::Lgl(bits as u32 as i32))?,
                    _ => unreachable!(),
                }
                cx.owned_list(ans)?.set(start + k, elem_root);
            }
            Ok(())
        },
    )
}

/// Fast path for `lapply` / `vapply` calling a pure scalar closure `fun` on
/// `X[[i]]` (plus optional pre-forced scalar `...` arguments) via the Tier 1
/// Cranelift native closure compiler, bypassing promise allocation, pairlist
/// construction, closure environment allocation, and `RCNTXT`.
pub(super) fn try_apply_native_closure<'o>(
    cx: &mut Cx,
    call: Root<'_>,
    fun: Root<'_>,
    rho: Root<'_>,
    x: Root<'_>,
    ind: Root<'_>,
    out: Out<'o>,
) -> RResult<Option<Out<'o>>> {
    use super::abi::JType;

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
        let simple_x = !xv.needs_rooted_altrep()
            && (!xv.is_altrep() || (xv.is_compact_seq() && xv.attrib().is_none_or(|a| a == cx.nil())));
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
        (unsafe { super::closures::try_call_apply_scalars(cx, fun_sexp, nf, &arg_types, &arg_vals, true) })
    else {
        return Ok(Some(out));
    };

    // Match `force_x_i`'s 4 evaluation-count ticks plus any `Profile::Eval` body ticks.
    cx.evalcount().set(cx.evalcount().get() + 4 + eval_ticks);
    debug_assert!(matches!(ret_ty, JType::Real | JType::Int | JType::Lgl));
    match ret_ty {
        JType::Real => cx.build_scalar(out, f64::from_bits(raw_res))?,
        JType::Int => cx.build_scalar(out, raw_res as u32 as i32)?,
        JType::Lgl => cx.build_scalar(out, robigo_rtcore::Lgl(raw_res as u32 as i32))?,
        _ => unreachable!("try_call_apply_scalars only returns scalar JTypes"),
    }
    Ok(None)
}
