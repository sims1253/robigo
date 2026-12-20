//! apply.c: `.Internal(lapply(X, FUN))`, `.Internal(vapply(X, FUN,
//! FUN.VALUE, USE.NAMES))` and `.Internal(islistfactor(X, recursive))`.
//!
//! `lapply` and `vapply` are specials: their arguments are the symbols `X`
//! and `FUN` of the closure that wraps them, and each element is computed
//! by evaluating the call `FUN(X[[i]], ...)` in that closure's
//! environment, with `i` bound there to the index (written in place, as
//! GNU R does, until the callee captures it). GNU R evaluates that call
//! with `R_forceAndCall(call, 1, rho)`, which forces `X[[i]]` before the
//! callee's body runs: here the `force_and_call` hook, robigo-rt's port.

use crate::attrib::{self, Attr, Attrs};
use crate::coerce;
use crate::util::{not_yet, type_to_char};
use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Lgl, Out, RResult, Rcomplex, Ref, Root, Scope, View};

/// `checkArgIsSymbol(x)`.
fn check_symbol(cx: &mut Cx, x: Root<'_>) -> RResult<()> {
    if x.bind(cx).sexptype() != SYMSXP {
        return Err(cx.error("argument must be a symbol"));
    }
    Ok(())
}

/// The call `FUN(X[[i]], ...)` and the index vector `i` bound in `rho`
/// (and its binding cell), as `do_lapply` and `do_vapply` set them up.
struct Loop<'s> {
    fcall: Root<'s>,
    isym: Root<'s>,
    ind: Root<'s>,
    loc: Root<'s>,
    rho: Root<'s>,
    /// `X`'s evaluated vector when the call is base's kept one
    /// ([`BaseCalls`]): its `X[[i]]` may then be forced directly
    /// ([`Cx::force_and_call_indexed`]).
    xx: Option<Root<'s>>,
    /// The builtin's protections when it calls `R_forceAndCall`, for the
    /// protect stack's account (robigo_rtcore's ppacct).
    pp: i32,
}

/// Batch-execution hooks installed lazily by `robigo-rt` on the first
/// `force_and_call_indexed` call to run pure scalar native closures over
/// `start..n` without per-element promise/env/guard/hash overhead.
pub struct ApplyBatch {
    /// Run `vapply` elements `start..n` (`common_len == 1`) directly into
    /// `ans`, returning the index `next_i` (`start..=n`) where normal
    /// execution should resume.
    #[allow(clippy::type_complexity)]
    pub vapply: fn(
        cx: &mut Cx,
        fcall: Root<'_>,
        rho: Root<'_>,
        xx: Root<'_>,
        ind: Root<'_>,
        ans: Root<'_>,
        common_type: u8,
        start: usize,
        n: usize,
    ) -> RResult<usize>,
    /// Run `lapply` elements `start..n` directly into list `ans`, returning
    /// `next_i` (`start..=n`).
    #[allow(clippy::type_complexity)]
    pub lapply: fn(
        cx: &mut Cx,
        fcall: Root<'_>,
        rho: Root<'_>,
        xx: Root<'_>,
        ind: Root<'_>,
        ans: Root<'_>,
        start: usize,
        n: usize,
    ) -> RResult<usize>,
}
robigo_rtcore::impl_rebuilt_ext!(ApplyBatch);

/// Which builtin's call a [`Loop`] evaluates: each keeps its own
/// [`BaseCalls`] entry.
#[derive(Clone, Copy)]
enum Which {
    Lapply,
    Vapply,
}

/// The call `FUN(X[[i]], ...)` of base's `lapply` and of its `vapply`, one
/// each per isolate, built at the first invocation and kept (rooted as
/// globals) for every later one. GNU R builds `R_fcall` afresh on each
/// invocation, and evaluates it by the AST interpreter, which compiles
/// nothing; robigo-rt's first evaluation of a call compiles it and caches
/// the code on it (`X[[i]]`'s, when its promise is forced), so a fresh
/// call cost every invocation one compile (docs/ledger/g3/
/// 2026-11-23-apply-fcall.md). The kept call is not mutable
/// (MARK_NOT_MUTABLE, its `X[[i]]` too): `sys.call()` copies its spine,
/// and R code's change to the `X[[i]]` it shares copies that first.
///
/// Kept, with the closure it was made for, only when that closure is base's
/// own `lapply` (or `vapply`), and reused only in a call of that same
/// closure: under the `Bc` profile (`ROBIGO_RT_PROFILE`) the code compiled
/// on the call takes cmp.R's decisions (a local `[[`, for one) from the
/// closure's frame and body, which are the same in every call of it and no
/// other. Before each reuse the call's whole shape is checked again (C code
/// can write into a call it gets from `sys.call()`, as GNU R allows), and a
/// call that no longer has it is replaced. Any other `.Internal(lapply())`
/// builds its call afresh, as before.
#[derive(Default, robigo_rtcore::Persist)]
#[persist(crate = "robigo_rtcore")]
struct BaseCalls {
    lapply: std::cell::RefCell<Option<(robigo_rtcore::Global, robigo_rtcore::Global)>>,
    vapply: std::cell::RefCell<Option<(robigo_rtcore::Global, robigo_rtcore::Global)>>,
}
robigo_rtcore::impl_persist_ext!(BaseCalls, "rtbuiltins::BaseCalls");

pub(crate) fn restore_after_load(
    cx: &mut Cx,
    restored: &mut robigo_rtcore::RestoredExts,
) -> Result<(), robigo_rtcore::PersistError> {
    if let Some(bc) = restored.take_tagged::<BaseCalls>()? {
        cx.set_ext(bc);
    }
    Ok(())
}

impl BaseCalls {
    fn slot(&self, which: Which) -> &std::cell::RefCell<Option<(robigo_rtcore::Global, robigo_rtcore::Global)>> {
        match which {
            Which::Lapply => &self.lapply,
            Which::Vapply => &self.vapply,
        }
    }
}

/// The closure of the innermost function context, if that context's frame
/// is `rho`: the closure whose body runs the builtin (`.Internal` is a
/// special and pushes no context). Another `rho` (the builtin evaluated in
/// a promise of a call's argument, or by `eval`) is no closure's here.
fn calling_closure<'g>(cx: &'g Cx, rho: Root<'_>) -> Option<Ref<'g>> {
    let mut c = Some(cx.global_context());
    while let Some(r) = c {
        if r.callflag() & robigo_rtcore::ctxt::FUNCTION != 0 {
            return r.cloenv_is(rho.bind(cx)).then(|| r.callfun());
        }
        c = r.next();
    }
    None
}

/// Whether `c` is still the call `fun(x[[i]], ...)` as [`Loop::new`] builds
/// it, every cell of it: its heads and arguments, the cells' types, no tag
/// and no attribute anywhere (what a C caller could have set through
/// `sys.call()`).
fn has_shape(cx: &Cx, c: Ref<'_>, fun: Ref<'_>, x: Ref<'_>, isym: Ref<'_>) -> bool {
    let nil = cx.nil();
    let Some(fc) = c.as_cons() else { return false };
    let Some(a1) = fc.cdr().as_cons() else { return false };
    let Some(a2) = a1.cdr().as_cons() else { return false };
    let Some(tmp) = a1.car().as_cons() else { return false };
    let Some(t1) = tmp.cdr().as_cons() else { return false };
    let Some(t2) = t1.cdr().as_cons() else { return false };
    let plain = |r: Ref<'_>, cell: robigo_rtcore::Cons<'_>, typ| {
        r.sexptype() == typ && cell.tag() == nil && r.attrib().is_none_or(|a| a == nil)
    };
    plain(c, fc, LANGSXP)
        && plain(fc.cdr(), a1, LISTSXP)
        && plain(a1.cdr(), a2, LISTSXP)
        && plain(a1.car(), tmp, LANGSXP)
        && plain(tmp.cdr(), t1, LISTSXP)
        && plain(t1.cdr(), t2, LISTSXP)
        && fc.car() == fun
        && a2.car() == cx.sym(RSym::Dots).into()
        && a2.cdr() == nil
        && tmp.car() == cx.sym(RSym::Bracket2).into()
        && t1.car() == x
        && t2.car() == isym
        && t2.cdr() == nil
}

/// [`BaseCalls`]' call for `which`, if one is kept for the calling closure
/// and still has its shape: rooted in `s`.
fn kept_call<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    which: Which,
    x: Root<'_>,
    fun: Root<'_>,
    isym: Root<'_>,
    rho: Root<'_>,
) -> Option<Root<'s>> {
    let st = cx.ext::<BaseCalls>()?;
    let slot = st.slot(which).borrow();
    let (call, clo) = slot.as_ref()?;
    let (c, clo) = (call.bind(cx), clo.bind(cx));
    let ok = calling_closure(cx, rho) == Some(clo) && has_shape(cx, c, fun.bind(cx), x.bind(cx), isym.bind(cx));
    ok.then(|| s.root(cx, c))
}

impl<'s> Loop<'s> {
    fn new(
        cx: &mut Cx,
        s: Scope<'s>,
        which: Which,
        x: Root<'_>,
        xx: Root<'s>,
        fun: Root<'_>,
        rho: Root<'_>,
        pp: i32,
    ) -> RResult<Loop<'s>> {
        let isym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"i")?.into())))?;
        let mut kept = true;
        let fcall = match kept_call(cx, s, which, x, fun, isym, rho) {
            Some(c) => c,
            None => {
                let tmp = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let b2 = cx.install(b"[[")?;
                        cx.lang3(b2.into(), x.bind(cx), isym.bind(cx))
                    })
                })?;
                let fcall = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let dots = cx.sym(RSym::Dots);
                        cx.lang3(fun.bind(cx), tmp.bind(cx), dots.into())
                    })
                })?;
                match base_closure(cx, s, which, rho)? {
                    Some(clo) => keep_call(cx, which, fcall, tmp, clo),
                    None => kept = false,
                }
                fcall
            }
        };
        let ind = s.capture(cx, |cx, o| cx.build_scalar(o, 0i32))?;
        let rho = s.root(cx, rho.bind(cx));
        cx.define_var(isym, ind, rho)?;
        let loc = s.out(cx);
        let locr = loc.root();
        cx.find_var_loc_in_frame(rho, isym, loc)?;
        Ok(Loop { fcall, isym, ind, loc: locr, rho, xx: kept.then_some(xx), pp })
    }
}

/// The calling closure, rooted in `s`, if it is base's own `lapply` (or
/// `vapply`): the value bound to that name in the base namespace's frame
/// (a lazy-load promise's value).
fn base_closure<'s>(cx: &mut Cx, s: Scope<'s>, which: Which, rho: Root<'_>) -> RResult<Option<Root<'s>>> {
    let Some(clo) = calling_closure(cx, rho).map(|c| s.root(cx, c)) else { return Ok(None) };
    let name: &[u8] = match which {
        Which::Lapply => b"lapply",
        Which::Vapply => b"vapply",
    };
    let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(name)?.into())))?;
    let ns = s.root(cx, cx.base_namespace());
    let bound = s.capture(cx, |cx, o| cx.find_var_in_frame3(ns, sym, true, o))?;
    // (a lazy-loaded binding is the promise; its value once forced, which
    // the closure that is running has been)
    let f = match bound.bind(cx).view() {
        View::Promise(p) if !p.is_unboxed() => p.value(),
        _ => bound.bind(cx),
    };
    Ok((f == clo.bind(cx)).then_some(clo))
}

/// `fcall` kept as `which`'s [`BaseCalls`] call for the closure `clo`
/// (replacing one kept before: another closure's, or one whose shape was
/// changed), made not mutable with `tmp`, the `X[[i]]` [`Loop::new`] built
/// into it.
fn keep_call(cx: &mut Cx, which: Which, fcall: Root<'_>, tmp: Root<'_>, clo: Root<'_>) {
    debug_assert!(
        fcall.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()).map(|c| c.car()) == Some(tmp.bind(cx)),
        "robigo: keep_call's X[[i]] is not the call's first argument"
    );
    if cx.ext::<BaseCalls>().is_none() {
        cx.set_ext(BaseCalls::default());
    }
    // MARK_NOT_MUTABLE(R_fcall), and its X[[i]]: no R writer changes the
    // call for the next invocation
    cx.mark_not_mutable(fcall);
    cx.mark_not_mutable(tmp);
    let (g, gc) = (cx.global(fcall.bind(cx)), cx.global(clo.bind(cx)));
    let old = cx.ext::<BaseCalls>().unwrap().slot(which).borrow_mut().replace((g, gc));
    if let Some((a, b)) = old {
        cx.release_global(a);
        cx.release_global(b);
    }
}

impl<'s> Loop<'s> {
    /// Element `i`'s value (`R_forceAndCall(R_fcall, 1, rho)`), written to
    /// `out`.
    fn call(&self, cx: &mut Cx, i: usize, out: Out<'_>) -> RResult<()> {
        // `i`'s binding must see the write: GNU R's bare `INTEGER(ind)[0]`,
        // in place even when R code shares `ind` (an active `i` whose setter
        // kept it): the write shows through every reference, as in GNU R
        cx.set_plain_shared(self.ind, 0, (i + 1) as i32)?;
        // (under the builtin's own protections: robigo_rtcore's ppacct)
        cx.with_pp_excess(self.pp, |cx| match self.xx {
            Some(xx) => cx.force_and_call_indexed(self.fcall, self.rho, xx, self.ind, out),
            None => cx.force_and_call(self.fcall, 1, self.rho, out),
        })
    }

    /// lapply's check after an element's value is stored (`SET_VECTOR_ELT`
    /// first, so a value that is `ind` itself shares it): `i`'s vector made
    /// fresh again if the callee captured or replaced it. vapply has no such
    /// check (apply.c: its index is written in place throughout).
    // R: apply.c:do_lapply
    fn fix_index(&self, cx: &mut Cx) -> RResult<()> {
        // R: ind != R_GetVarLocValue(loc) || MAYBE_SHARED(ind), in that
        // order (the binding is read first: an active one's function runs,
        // and may change what shares `ind`); a plain binding cell compared
        // in place, anything else read in full
        let held = cx.var_loc_holds(self.loc, self.ind.bind(cx));
        if held == Some(true) && !cx.shared(self.ind.bind(cx)) {
            return Ok(());
        }
        cx.scope(|cx, s| {
            let differs = match held {
                Some(b) => !b,
                None => {
                    let cur = s.capture(cx, |cx, o| cx.var_loc_value(self.loc, o))?;
                    cur.bind(cx) != self.ind.bind(cx)
                }
            };
            if differs || cx.shared(self.ind.bind(cx)) {
                // ind has been captured or removed by FUN: fix it up
                // REPROTECT(ind = duplicate(ind)): the current index, which
                // an active `i`'s setter receives from defineVar
                let fresh = s.capture(cx, |cx, o| cx.duplicate(self.ind, o))?;
                self.ind.replace_from(cx, fresh);
                cx.define_var(self.isym, self.ind, self.rho)?;
                let loc = s.capture(cx, |cx, o| cx.find_var_loc_in_frame(self.rho, self.isym, o).map(|_| ()))?;
                self.loc.replace_from(cx, loc);
            }
            Ok(())
        })
    }
}

/// First 0-based element index eligible for native batch `lapply` / `vapply`.
///
/// Aligns with the Tier-1 closure JIT warm-up (`CLOSURE_THRESHOLD = 16`):
/// elements `0..17` run through the normal path (handling `i == 0` row-names in
/// `do_vapply` and warming the closure's apply counter) so the first batch
/// attempt at `17` can compile instead of bouncing. Only consecutive
/// no-progress batches disable batching for the remainder of the call, so a
/// transient poll or safepoint boundary (`bc_evalcount == 1023` with active
/// `R_ProcessEvents`, `evalcount == 1000`, or `GC_DUE`) resumes batching once
/// the single VM element serves the poll.
const APPLY_BATCH_FROM: usize = 17;
/// Consecutive zero-progress batch calls before disabling batching for the
/// remainder of an `lapply`/`vapply` call (high enough to survive adjacent
/// `evalcount`/`bc_evalcount` poll boundaries, small enough to stop quickly
/// on ineligible closures).
const APPLY_BATCH_MAX_ZERO: u8 = 3;

/// `.Internal(lapply(X, FUN))`.
// R: apply.c:do_lapply
pub fn do_lapply(cx: &mut Cx, call: Root<'_>, args: Args<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("lapply", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    check_symbol(cx, x)?;
    cx.scope(|cx, s| {
        let xx = s.capture(cx, |cx, o| cx.eval(x, rho, o))?;
        let n = match xx.bind(cx).std_vector() {
            Some(v) => v.len(),
            None if xx.bind(cx).needs_rooted_altrep() => cx.altrep_length(xx)?,
            None => coerce::xlength(xx.bind(cx)),
        };
        let fun = args.root(1);
        check_symbol(cx, fun)?;
        // the answer, named by XX's names before FUN runs; each result goes
        // in as FUN returns it (SET_VECTOR_ELT's link), so a later call of
        // FUN that writes a result an earlier one returned copies it
        let ans = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut ans = cx.alloc_vector::<Ref<'_>>(n)?;
                if let Some(nm) = attrib::names(xx.bind(cx)) {
                    let mut a = Attrs::new();
                    a.install(Attr { tag: cx.sym(RSym::Names), value: nm });
                    a.apply(cx, &mut ans)?;
                }
                Ok(ans.finish().into())
            })
        })?;
        // PROTECT(XX), PROTECT(ans), PROTECT(tmp), PROTECT(R_fcall),
        // PROTECT_WITH_INDEX(ind), PROTECT_WITH_INDEX(loc.cell)
        let lp = Loop::new(cx, s, Which::Lapply, x, xx, fun, rho, 6)?;
        let mut i = 0;
        let mut allow_batch = true;
        let mut zero_batches = 0u8;
        while i < n {
            if i >= APPLY_BATCH_FROM
                && allow_batch
                && let Some(xx) = lp.xx
                && let Some(batch) = cx.ext::<ApplyBatch>().map(|b| b.lapply)
            {
                let next = cx.with_pp_excess(lp.pp, |cx| batch(cx, lp.fcall, lp.rho, xx, lp.ind, ans, i, n))?;
                if next >= n {
                    break;
                }
                if next > i {
                    zero_batches = 0;
                } else {
                    zero_batches += 1;
                    if zero_batches >= APPLY_BATCH_MAX_ZERO {
                        allow_batch = false;
                    }
                }
                i = next;
            }
            cx.scope(|cx, t| {
                let r = t.capture(cx, |cx, o| lp.call(cx, i, o))?;
                cx.owned_list(ans)?.set(i, r);
                lp.fix_index(cx)
            })?;
            i += 1;
        }
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// `.Internal(vapply(X, FUN, FUN.VALUE, USE.NAMES))`.
// R: apply.c:do_vapply
pub fn do_vapply(cx: &mut Cx, call: Root<'_>, args: Args<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("vapply", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let x = args.root(0);
        // (under PROTECT(X), then PROTECT(XX), PROTECT(value))
        let xx = s.capture(cx, |cx, o| cx.with_pp_excess(1, |cx| cx.eval(x, rho, o)))?;
        let fun = args.root(1);
        let value = s.capture(cx, |cx, o| cx.with_pp_excess(2, |cx| cx.eval(args.root(2), rho, o)))?;
        if !attrib::is_vector(value.bind(cx)) {
            return Err(cx.error("'FUN.VALUE' must be a vector"));
        }
        let use_names = {
            let u = s.capture(cx, |cx, o| cx.with_pp_excess(3, |cx| cx.eval(args.root(3), rho, o)))?;
            crate::util::as_logical(cx, u.bind(cx))
        };
        if use_names == i32::MIN {
            return Err(cx.error("invalid 'USE.NAMES' value"));
        }
        let use_names = use_names != 0;
        let n = if xx.bind(cx).needs_rooted_altrep() { cx.altrep_length(xx)? } else { coerce::xlength(xx.bind(cx)) };
        let common_len = if value.bind(cx).needs_rooted_altrep() {
            cx.altrep_length(value)?
        } else {
            value.bind(cx).len().unwrap_or(0)
        };
        let (common_type, dim_v) = {
            let v = value.bind(cx);
            let dim = attrib::dims(v).map(|d| d.to_vec()).filter(|d| !d.is_empty());
            (v.sexptype(), dim)
        };
        if !matches!(common_type, CPLXSXP | REALSXP | INTSXP | LGLSXP | RAWSXP | STRSXP | VECSXP) {
            let msg = format!("type '{}' is not supported", type_to_char(value.bind(cx)));
            return Err(cx.error(&msg));
        }
        let array_value = dim_v.is_some();
        // PROTECT(ans = allocVector(commonType, n*commonLen)), filled as
        // FUN returns
        let total = n * common_len;
        let ans = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                Ok(match common_type {
                    CPLXSXP => cx.alloc_vector::<Rcomplex>(total)?.finish().into(),
                    REALSXP => cx.alloc_vector::<f64>(total)?.finish().into(),
                    INTSXP => cx.alloc_vector::<i32>(total)?.finish().into(),
                    LGLSXP => cx.alloc_vector::<Lgl>(total)?.finish().into(),
                    RAWSXP => cx.alloc_vector::<u8>(total)?.finish().into(),
                    STRSXP => cx.alloc_vector::<Char<'_>>(total)?.finish().into(),
                    _ => cx.alloc_vector::<Ref<'_>>(total)?.finish().into(),
                })
            })
        })?;
        // the names and the row names (from FUN.VALUE, else the first
        // result)
        let (names, row_names) = if use_names {
            let xv = xx.bind(cx);
            let nm = match attrib::names(xv) {
                Some(nm) => nm,
                None if xv.sexptype() == STRSXP => xv,
                None => cx.nil(),
            };
            let rn = rownames_of(value.bind(cx), array_value).unwrap_or(cx.nil());
            (s.root(cx, nm), s.root(cx, rn))
        } else {
            (s.root(cx, cx.nil()), s.root(cx, cx.nil()))
        };
        let fun_sym = fun;
        // PROTECT(X), PROTECT(XX), PROTECT(value), PROTECT(ans), with
        // names PROTECT(names) and PROTECT_WITH_INDEX(rowNames), then
        // PROTECT(ind), PROTECT(tmp), PROTECT(R_fcall)
        let lp = Loop::new(cx, s, Which::Vapply, x, xx, fun_sym, rho, 7 + 2 * use_names as i32)?;
        // each value goes into `ans` as FUN returns it: its data copied, its
        // elements linked (SET_STRING_ELT, SET_VECTOR_ELT), so a later call
        // of FUN that writes a value an earlier one returned writes an
        // object `ans` does not hold
        let mut buf = Buf::default();
        let mut i = 0;
        let mut allow_batch = true;
        let mut zero_batches = 0u8;
        while i < n {
            if i >= APPLY_BATCH_FROM
                && allow_batch
                && common_len == 1
                && matches!(common_type, REALSXP | INTSXP | LGLSXP)
                && let Some(xx) = lp.xx
                && let Some(batch) = cx.ext::<ApplyBatch>().map(|b| b.vapply)
            {
                let next =
                    cx.with_pp_excess(lp.pp, |cx| batch(cx, lp.fcall, lp.rho, xx, lp.ind, ans, common_type, i, n))?;
                if next >= n {
                    break;
                }
                if next > i {
                    zero_batches = 0;
                } else {
                    zero_batches += 1;
                    if zero_batches >= APPLY_BATCH_MAX_ZERO {
                        allow_batch = false;
                    }
                }
                i = next;
            }
            cx.scope(|cx, t| {
                let val = t.capture(cx, |cx, o| lp.call(cx, i, o))?;
                let len = if val.bind(cx).needs_rooted_altrep() {
                    cx.altrep_length(val)?
                } else {
                    coerce::xlength(val.bind(cx))
                };
                if len != common_len {
                    let msg =
                        format!("values must be length {common_len},\n but FUN(X[[{}]]) result is length {len}", i + 1);
                    return Err(cx.error(&msg));
                }
                let vt = val.bind(cx).sexptype();
                let val = if vt != common_type {
                    let okay = match common_type {
                        CPLXSXP => matches!(vt, REALSXP | INTSXP | LGLSXP),
                        REALSXP => matches!(vt, INTSXP | LGLSXP),
                        INTSXP => vt == LGLSXP,
                        _ => false,
                    };
                    if !okay {
                        let msg = format!(
                            "values must be type '{}',\n but FUN(X[[{}]]) result is type '{}'",
                            type_to_char(value.bind(cx)),
                            i + 1,
                            type_to_char(val.bind(cx))
                        );
                        return Err(cx.error(&msg));
                    }
                    let w = t.out(cx);
                    let wr = w.root();
                    coerce::vector::coerce_vector(cx, val, common_type, w)?;
                    wr
                } else {
                    val
                };
                // take row names from the first result only
                if i == 0 && use_names && row_names.bind(cx).sexptype() == NILSXP {
                    let rn = rownames_of(val.bind(cx), array_value).map(|rn| t.root(cx, rn));
                    if let Some(rn) = rn {
                        row_names.replace_from(cx, rn);
                    }
                }
                let off = i * common_len;
                // Fast path for length-1 plain scalar results (no materialize, no intermediate Vec copy).
                if common_len == 1 && !val.bind(cx).is_altrep() {
                    match common_type {
                        REALSXP => {
                            let v = val.bind(cx).as_vector::<f64>().unwrap().get(0);
                            cx.owned_mut::<f64>(ans)?.as_mut_slice()[off] = v;
                            return Ok(());
                        }
                        INTSXP => {
                            let v = val.bind(cx).as_vector::<i32>().unwrap().get(0);
                            cx.owned_mut::<i32>(ans)?.as_mut_slice()[off] = v;
                            return Ok(());
                        }
                        LGLSXP => {
                            let v = val.bind(cx).as_vector::<Lgl>().unwrap().get(0);
                            cx.owned_mut::<Lgl>(ans)?.as_mut_slice()[off] = v;
                            return Ok(());
                        }
                        RAWSXP => {
                            let v = val.bind(cx).as_vector::<u8>().unwrap().get(0);
                            cx.owned_mut::<u8>(ans)?.as_mut_slice()[off] = v;
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                let val = if val.bind(cx).needs_rooted_altrep() {
                    if common_len == 0 {
                        return Ok(());
                    }
                    // R: apply.c:200-237: INTEGER(val)/REAL(val)/LOGICAL(val)/
                    // RAW(val)/COMPLEX(val) (writable DATAPTR) for atomics,
                    // STRING_ELT / VECTOR_ELT for STRSXP / VECSXP.
                    t.capture(cx, |cx, o| cx.altrep_to_std_vec_dataptr(val, true, o))?
                } else {
                    // INTEGER(val), REAL(val), LOGICAL(val): DATAPTR
                    cx.materialize(val)?;
                    val
                };
                match common_type {
                    CPLXSXP => buf.cplx.copy(cx, ans, off, val),
                    REALSXP => buf.real.copy(cx, ans, off, val),
                    INTSXP => buf.int.copy(cx, ans, off, val),
                    LGLSXP => buf.lgl.copy(cx, ans, off, val),
                    RAWSXP => buf.raw.copy(cx, ans, off, val),
                    _ => {
                        let mut u = cx.owned_list(ans)?;
                        for j in 0..common_len {
                            u.copy_from(off + j, val, j);
                        }
                        Ok(())
                    }
                }
            })?;
            i += 1;
        }
        if common_len != 1 {
            let dim: Vec<i32> = match &dim_v {
                Some(d) => d.iter().copied().chain([n as i32]).collect(),
                None => vec![common_len as i32, n as i32],
            };
            set_attr(cx, s, ans, RSym::Dim, |cx| Ok(cx.alloc_copy(&dim)?.finish().into()))?;
        }
        if use_names {
            let rnk_v = dim_v.as_ref().map_or(1, |d| d.len());
            let (nm, rn) = (names.bind(cx).sexptype() != NILSXP, row_names.bind(cx).sexptype() != NILSXP);
            if common_len == 1 {
                if nm {
                    set_attr(cx, s, ans, RSym::Names, |cx| Ok(names.bind(cx)))?;
                }
            } else if nm || rn {
                if array_value && rn {
                    let ok = matches!(row_names.bind(cx).view(), View::List(l) if l.len() == rnk_v);
                    if !ok {
                        let msg = format!("dimnames(<value>) is neither NULL nor list of length {rnk_v}");
                        return Err(cx.error(&msg));
                    }
                }
                set_attr(cx, s, ans, RSym::DimNames, |cx| {
                    let mut dn = cx.alloc_vector::<Ref<'_>>(rnk_v + 1)?;
                    let rnv = row_names.bind(cx);
                    match rnv.view() {
                        View::List(l) if array_value && rn => {
                            for j in 0..rnk_v {
                                dn.set(j, l.get(j));
                            }
                        }
                        _ => dn.set(0, rnv),
                    }
                    dn.set(rnk_v, names.bind(cx));
                    Ok(dn.finish().into())
                })?;
            }
        }
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// `setAttrib(ans, name, value)` on the answer `vapply` built, `value`
/// built by `f`.
fn set_attr<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    ans: Root<'_>,
    name: RSym,
    mut f: impl for<'g> FnMut(&'g Cx) -> Result<Ref<'g>, robigo_rtcore::NeedGc>,
) -> RResult<()> {
    let v = s.capture(cx, |cx, o| cx.build(o, &mut f))?;
    let tag = s.root(cx, cx.sym(name));
    cx.install_attrib(ans, tag, v)
}

/// The values of one plain type `vapply` copies into its answer, through a
/// buffer kept across the calls of FUN (the answer is written while no
/// value of the heap is borrowed).
struct Copier<T>(Vec<T>);

impl<T> Default for Copier<T> {
    fn default() -> Self {
        Copier(Vec::new())
    }
}

impl<T: robigo_rtcore::Plain> Copier<T>
where
    for<'g> T: robigo_rtcore::Elt<'g>,
{
    /// `memcpy(T(ans) + off, T(val), length(val))`.
    fn copy(&mut self, cx: &mut Cx, ans: Root<'_>, off: usize, val: Root<'_>) -> RResult<()> {
        self.0.clear();
        let v = val.bind(cx).as_vector::<T>().expect("robigo: vapply's value is a standard vector of its type");
        match v.as_slice() {
            Some(xs) => self.0.extend_from_slice(xs),
            None => self.0.extend((0..v.len()).map(|j| v.get(j))),
        }
        cx.owned_mut::<T>(ans)?.as_mut_slice()[off..off + self.0.len()].copy_from_slice(&self.0);
        Ok(())
    }
}

/// [`Copier`]s of the plain types.
#[derive(Default)]
struct Buf {
    cplx: Copier<Rcomplex>,
    real: Copier<f64>,
    int: Copier<i32>,
    lgl: Copier<Lgl>,
    raw: Copier<u8>,
}

/// The row names `vapply` takes from a value: its dimnames for an array
/// FUN.VALUE, else its names.
fn rownames_of(v: Ref<'_>, array_value: bool) -> Option<Ref<'_>> {
    if array_value { attrib::get_value(v, b"dimnames") } else { attrib::names(v) }
}

/// GNU R's `isFactor`.
fn is_factor(x: Ref<'_>) -> bool {
    x.sexptype() == INTSXP && attrib::inherits(x, b"factor")
}

/// `islistfactor(X)`: TRUE, FALSE or NA (a list with no leaves).
// R: apply.c:islistfactor
fn islistfactor(x: Ref<'_>) -> i32 {
    match x.view() {
        View::List(v) | View::Expr(v) => {
            let mut ans = i32::MIN;
            for i in 0..v.len() {
                match islistfactor(v.get(i)) {
                    0 => return 0,
                    1 => ans = 1,
                    _ => {}
                }
            }
            ans
        }
        _ => is_factor(x) as i32,
    }
}

/// `.Internal(islistfactor(X, recursive))`.
// R: apply.c:do_islistfactor
pub fn do_islistfactor(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("islistfactor", true).check_arity(cx, call, args)?;
    let recursive = crate::util::as_bool2(cx, call, args.root(1))?;
    let x = args.get(cx, 0);
    let n = coerce::xlength(x);
    let ans = if n == 0 || !matches!(x.sexptype(), VECSXP | EXPRSXP) {
        false
    } else if !recursive {
        let v = x.as_vector::<Ref<'_>>().unwrap();
        (0..v.len()).all(|i| is_factor(v.get(i)))
    } else {
        islistfactor(x) == 1
    };
    cx.build_scalar(out, Lgl(ans as i32))
}

/// `.Internal(mapply(FUN, dots, MoreArgs))`: `FUN` called on the `i`-th
/// elements of the lists in `dots`, recycled to the longest, and the
/// arguments in `MoreArgs`; each call is `R_forceAndCall` of
/// `FUN(dots[[1L]][[i]], dots[[2L]][[i]], ..., <MoreArgs>)` in the calling
/// frame, its index constants written in place between calls.
// R: mapply.c:do_mapply
pub fn do_mapply(cx: &mut Cx, call: Root<'_>, args: Args<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("mapply", true).check_arity(cx, call, args)?;
    cx.scope(|cx, s| {
        let f = args.root(0);
        let constant = args.root(2);
        let varying = if args.get(cx, 1).sexptype() != VECSXP {
            // (rarely, hence checking)
            s.capture(cx, |cx, o| coerce::vector::coerce_vector(cx, args.root(1), VECSXP, o))?
        } else {
            args.root(1)
        };
        let m = varying.bind(cx).len().unwrap_or(0);
        let mut lengths: Vec<i64> = Vec::with_capacity(m);
        let (mut zero, mut longest) = (0, 0i64);
        for i in 0..m {
            let tmp1 = s.root(cx, varying.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
            let mut len = match crate::builtin::length_mut(cx, tmp1)? {
                Some(n) => n as i64,
                None => return Err(not_yet(cx, Some(call), "mapply() over an environment robigo cannot list")),
            };
            if tmp1.bind(cx).is_object() {
                // possibly dispatch on length()
                static LENGTH: robigo_rtcore::Generic = robigo_rtcore::Generic::builtin("length");
                let r = cx.scope(|cx, s2| {
                    let a = s2.args(cx, &[tmp1.bind(cx)], None);
                    let o = s2.out(cx);
                    let res = o.root();
                    match cx.try_dispatch(&LENGTH, call, a, rho, o)? {
                        robigo_rtcore::Dispatched::Done => {
                            let v = res.bind(cx);
                            Ok(Some(if v.sexptype() == REALSXP {
                                // (R_xlen_t) REAL(ans)[0]
                                v.as_vector::<f64>().unwrap().as_slice().unwrap().first().map_or(0, |&d| d as i64)
                            } else {
                                coerce::vector::as_integer_warn(cx, res)? as i64
                            }))
                        }
                        robigo_rtcore::Dispatched::Default(_) => Ok(None),
                    }
                })?;
                if let Some(n) = r {
                    len = n;
                }
            }
            lengths.push(len);
            if len == 0 {
                zero += 1;
            }
            longest = longest.max(len);
            if zero > 0 && longest > 0 {
                // warning(_("zero-length input leads to zero-length result"));
                return cx.build(out, |cx| Ok(cx.alloc_vector::<Ref<'_>>(0)?.finish().into()));
            }
        }
        let vnames = s.capture(cx, |cx, o| {
            let v = attrib::names(varying.bind(cx)).unwrap_or(cx.nil());
            o.set(cx, v);
            Ok(())
        })?;
        let named = vnames.bind(cx) != cx.nil();
        // build a call like f(dots[[1]][[4]], dots[[2]][[4]], dots[[3]][[4]], d=7)
        let cv = constant.bind(cx);
        let fcall = match cv.sexptype() {
            NILSXP => s.root(cx, cx.nil()),
            VECSXP | EXPRSXP => {
                let o = s.out(cx);
                let r = o.root();
                coerce::vector::vector_to_pair_list_fill(cx, constant, o)?;
                r
            }
            // a pairlist passes the check but is not used: fcall stays
            // R_NilValue
            LISTSXP | LANGSXP | DOTSXP => s.root(cx, cx.nil()),
            _ => return Err(cx.error("argument 'MoreArgs' of 'mapply' is not a list or pairlist")),
        };
        let real_indx = longest > i32::MAX as i64;
        let dots = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"dots")?.into())))?;
        let b2 = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"[[")?.into())))?;
        let mut nindex: Vec<Root<'_>> = Vec::with_capacity(m);
        for j in (0..m).rev() {
            let mj = s.capture(cx, |cx, o| cx.build_scalar(o, (j + 1) as i32))?;
            let nj = if real_indx {
                s.capture(cx, |cx, o| cx.build_scalar(o, 0f64))?
            } else {
                s.capture(cx, |cx, o| cx.build_scalar(o, 0i32))?
            };
            nindex.push(nj);
            let tag = if named && !vnames.bind(cx).as_vector::<Char<'_>>().unwrap().get(j).bytes().is_empty() {
                Some(crate::text::install_tr_char(cx, s, vnames, j)?)
            } else {
                None
            };
            let cell = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let tmp1 = cx.lang3(b2.bind(cx), dots.bind(cx), mj.bind(cx))?;
                    let tmp2 = cx.lang3(b2.bind(cx), tmp1, nj.bind(cx))?;
                    match tag {
                        Some(t) => cx.lcons_tagged(tmp2, fcall.bind(cx), t.bind(cx).as_sym().unwrap()),
                        None => cx.lcons(tmp2, fcall.bind(cx)),
                    }
                })
            })?;
            fcall.replace_from(cx, cell);
        }
        nindex.reverse();
        let fcall = s.capture(cx, |cx, o| cx.build(o, |cx| cx.lcons(f.bind(cx), fcall.bind(cx))))?;
        let longest = longest as usize;
        let ans = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(longest)?.finish().into())))?;
        let mut counters = vec![0i64; m];
        for i in 0..longest {
            for j in 0..m {
                counters[j] += 1;
                if counters[j] > lengths[j] {
                    counters[j] = 1;
                }
                if real_indx {
                    cx.set_plain_shared(nindex[j], 0, counters[j] as f64)?;
                } else {
                    cx.set_plain_shared(nindex[j], 0, counters[j] as i32)?;
                }
            }
            cx.scope(|cx, t| {
                // (under PROTECT(varyingArgs)?, vnames, mindex, nindex,
                // fcall and ans: robigo_rtcore's ppacct)
                let r = t.capture(cx, |cx, o| cx.with_pp_excess(5, |cx| cx.force_and_call(fcall, m as i32, rho, o)))?;
                // lazy_duplicate of a referenced value: the value itself
                // under reference counting
                cx.owned_list(ans)?.set(i, r);
                Ok(())
            })?;
        }
        for j in 0..m {
            if counters[j] != lengths[j] {
                cx.warning("longer argument not a multiple of length of shorter")?;
            }
        }
        out.set(cx, ans.bind(cx));
        Ok(())
    })
}

/// Evaluate `FUN(X, ...)` on a leaf value for `do_rapply` (`apply.c:do_one`).
// R: apply.c:do_one (leaf branch)
#[allow(clippy::too_many_arguments)]
fn rapply_leaf(
    cx: &mut Cx,
    x: Root<'_>,
    fun: Root<'_>,
    classes: Root<'_>,
    deflt: Root<'_>,
    replace: bool,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let matched = {
        let cv = classes.bind(cx).as_vector::<Char<'_>>().unwrap();
        if !cv.is_empty() && cv.get(0).bytes() == b"ANY" {
            true
        } else {
            let loc = cx.locale();
            cx.scope(|cx, s| {
                let klass = s.capture(cx, |cx, o| cx.build(o, |cx| crate::attrib::data_class(cx, x.bind(cx))))?;
                let kv = klass.bind(cx).as_vector::<Char<'_>>().unwrap();
                let cv = classes.bind(cx).as_vector::<Char<'_>>().unwrap();
                let mut m = false;
                'outer: for i in 0..kv.len() {
                    let ki = crate::coerce::text(kv.get(i));
                    for j in 0..cv.len() {
                        if crate::text::seql(ki, crate::coerce::text(cv.get(j)), loc) {
                            m = true;
                            break 'outer;
                        }
                    }
                }
                Ok(m)
            })?
        }
    };

    if matched {
        cx.scope(|cx, s| {
            let xsym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"X")?.into())))?;
            cx.define_var(xsym, x, rho)?;
            let fcall = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let dots = cx.sym(RSym::Dots);
                    cx.lang3(fun.bind(cx), xsym.bind(cx), dots.into())
                })
            })?;
            cx.force_and_call(fcall, 1, rho, out)
        })
    } else if replace {
        out.set(cx, x.bind(cx));
        Ok(())
    } else {
        out.set(cx, deflt.bind(cx));
        Ok(())
    }
}

/// Allocate the output container for a list/expression/NULL node in `rapply`.
fn rapply_container(cx: &mut Cx, x: Root<'_>, replace: bool, out: Out<'_>) -> RResult<()> {
    if replace {
        cx.shallow_duplicate(x, out)
    } else {
        let n = crate::coerce::xlength(x.bind(cx));
        let ans = out.root();
        cx.build(out, |cx| Ok(cx.alloc_vector::<Ref<'_>>(n)?.finish().into()))?;
        cx.scope(|cx, s| {
            let nms = s.capture(cx, |cx, o| {
                cx.build(o, |cx| Ok(crate::attrib::get_attrib(cx, x.bind(cx), b"names")?.unwrap_or_else(|| cx.nil())))
            })?;
            if nms.bind(cx).sexptype() != NILSXP {
                crate::attrib::set::set_attrib(cx, ans, b"names", nms)?;
            }
            Ok(())
        })
    }
}

/// `.Internal(rapply(object, f, classes, deflt, how))`.
/// Uses an explicit work stack so deeply nested lists never overflow the
/// native Rust stack.
// R: apply.c:do_rapply
pub fn do_rapply(cx: &mut Cx, call: Root<'_>, args: Args<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("rapply", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if !matches!(x.bind(cx).sexptype(), VECSXP | EXPRSXP) {
        return Err(cx.error("'object' must be a list or expression"));
    }
    let fun = args.root(1);
    if !matches!(fun.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP) {
        return Err(cx.error("invalid 'f' argument"));
    }
    let classes = args.root(2);
    if classes.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'classes' argument"));
    }
    let deflt = args.root(3);
    let how = args.root(4);
    if how.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'how' argument"));
    }
    let replace = how.bind(cx).as_vector::<Char<'_>>().is_some_and(|v| !v.is_empty() && v.get(0).bytes() == b"replace");

    cx.scope(|cx, s| {
        let root_ans = s.capture(cx, |cx, o| rapply_container(cx, x, replace, o))?;
        let root_len = crate::coerce::xlength(x.bind(cx));
        // Keep active `(src, dst)` containers on two R pairlists rooted in two
        // constant value-stack slots so both deep (40k) and wide (500k+) inputs
        // use O(1) Rust stack AND O(1) value-stack slots.
        let src_stack = s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(x.bind(cx), cx.nil())))?;
        let dst_stack = s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(root_ans.bind(cx), cx.nil())))?;
        let mut frames: Vec<(usize, usize)> = vec![(0, root_len)];

        while let Some(&mut (ref mut idx, len)) = frames.last_mut() {
            if *idx >= len {
                frames.pop();
                cx.scope(|cx, t| {
                    let done_dst = t.root(cx, dst_stack.bind(cx).as_cons().unwrap().car());
                    let next_src = t.root(cx, src_stack.bind(cx).as_cons().unwrap().cdr());
                    let next_dst = t.root(cx, dst_stack.bind(cx).as_cons().unwrap().cdr());
                    src_stack.replace_from(cx, next_src);
                    dst_stack.replace_from(cx, next_dst);
                    if let Some(&(parent_idx, _)) = frames.last() {
                        let parent_dst = t.root(cx, dst_stack.bind(cx).as_cons().unwrap().car());
                        cx.owned_list(parent_dst)?.set(parent_idx - 1, done_dst);
                    }
                    Ok(())
                })?;
                continue;
            }
            let i = *idx;
            *idx += 1;
            let pushed_len = cx.scope(|cx, t| {
                let src = t.root(cx, src_stack.bind(cx).as_cons().unwrap().car());
                let dst = t.root(cx, dst_stack.bind(cx).as_cons().unwrap().car());
                let elt = {
                    let v = match src.bind(cx).view() {
                        View::List(l) => l.get(i),
                        View::Expr(e) => e.get(i),
                        _ => unreachable!(),
                    };
                    t.root(cx, v)
                };
                if matches!(elt.bind(cx).sexptype(), NILSXP | VECSXP | EXPRSXP) {
                    let child_dst = t.capture(cx, |cx, o| rapply_container(cx, elt, replace, o))?;
                    let child_len = crate::coerce::xlength(elt.bind(cx));
                    let new_src = t.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(elt.bind(cx), src_stack.bind(cx))))?;
                    let new_dst =
                        t.capture(cx, |cx, o| cx.build(o, |cx| cx.cons(child_dst.bind(cx), dst_stack.bind(cx))))?;
                    src_stack.replace_from(cx, new_src);
                    dst_stack.replace_from(cx, new_dst);
                    Ok(Some(child_len))
                } else {
                    let res = t.capture(cx, |cx, o| rapply_leaf(cx, elt, fun, classes, deflt, replace, rho, o))?;
                    cx.owned_list(dst)?.set(i, res);
                    Ok(None)
                }
            })?;
            if let Some(child_len) = pushed_len {
                frames.push((0, child_len));
            }
        }
        out.set(cx, root_ans.bind(cx));
        Ok(())
    })
}
