#![allow(unsafe_code)]

use crate::eval::eval;
use crate::links;
use crate::prims;
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtbuiltins::{subassign, subset};
use robigo_rtcore::{Args, Char, Cx, Out, RResult, Ref, Root, Scope, Slot, Sym, View};
use std::ptr::NonNull;

fn nargs(cx: &Cx, call: Root<'_>) -> usize {
    call.bind(cx).len().unwrap_or(1).saturating_sub(1)
}

fn check_arity(cx: &mut Cx, call: Root<'_>, ac: Root<'_>, name: &str, arity: usize) -> RResult<()> {
    let n = nargs(cx, ac);
    crate::prims::check_arity(cx, call, n, name, arity, false)
}

/// `eval(e, rho)` into a new root of scope `s`.
/// The call whose CDR is a special's arguments, `PRIMFUN(op)(call, op,
/// args, rho)`'s `args`: `call` itself (`args` None, `CDR(call)`), or for
/// `applyMethod`'s special method (objects.c:91) a call of the method's
/// name over its promise list, read for the arguments only. The special's
/// messages name `call`, the method's `newcall`.
// R: objects.c:applyMethod (SPECIALSXP)
#[inline(always)]
pub(crate) fn arg_call<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    call: Root<'_>,
    args: Option<Root<'_>>,
) -> RResult<Option<Root<'s>>> {
    match args {
        None => Ok(None),
        Some(a) => arg_call_over(cx, s, call, a).map(Some),
    }
}

/// A special `f` run again on [`arg_call`]'s call over `applyMethod`'s
/// promises (`args` Some), its own arguments then: `f(cx, ac, op, None,
/// rho, out)`. For the specials that read their arguments from their call
/// and name it in their messages (`withVisible`, `forceAndCall`, `cbind`,
/// `NextMethod`, ...): their body stays in `f`, inline as before, and this
/// cold path passes `None` for them, so the promises cannot be handed twice.
/// (`UseMethod` keeps its own inline prologue: see `dispatch::do_usemethod`.)
#[cold]
#[inline(never)]
pub(crate) fn rerun_apart(
    cx: &mut Cx,
    call: Root<'_>,
    op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
    f: crate::prims::SpecialFn,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        f(cx, ac, op, None, rho, out)
    })
}

#[cold]
#[inline(never)]
fn arg_call_over<'s>(cx: &mut Cx, s: Scope<'s>, call: Root<'_>, a: Root<'_>) -> RResult<Root<'s>> {
    s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let head = call.bind(cx).as_cons().map_or(cx.nil(), |c| c.car());
            cx.lcons(head, a.bind(cx))
        })
    })
}

fn eval_root<'s>(cx: &mut Cx, s: Scope<'s>, e: Root<'_>, rho: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    eval(cx, e, rho, o)?;
    Ok(r)
}

fn arg<'g>(cx: &'g Cx, call: Root<'_>, i: usize) -> Option<(Ref<'g>, Option<Sym<'g>>)> {
    let mut c = call.bind(cx).as_cons()?.cdr().as_cons();
    for _ in 0..i {
        c = c?.cdr().as_cons();
    }
    c.map(|c| (c.car(), c.tag().as_sym()))
}

fn tagged_rest<'s>(cx: &mut Cx, s: Scope<'s>, args: Root<'_>, first: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    cx.shallow_duplicate(args, o)?;
    cx.set_car(r, first);
    Ok(r)
}

fn list_elt<'g>(cx: &'g Cx, args: Root<'_>, i: usize) -> Ref<'g> {
    let mut c = args.bind(cx).as_cons();
    for _ in 0..i {
        c = c.and_then(|c| c.cdr().as_cons());
    }
    c.map_or(cx.nil(), |c| c.car())
}

pub(crate) struct Evaluated<'s> {
    vals: NonNull<Slot>,
    names: NonNull<Slot>,
    n: usize,
    cap: usize,
    _s: std::marker::PhantomData<Scope<'s>>,
}

impl<'s> Evaluated<'s> {
    pub(crate) fn new(cx: &Cx, s: Scope<'s>, cap: usize) -> Evaluated<'s> {
        Evaluated { vals: s.frame(cx, cap), names: s.frame(cx, cap), n: 0, cap, _s: std::marker::PhantomData }
    }

    pub(crate) fn next(&mut self, tag: Sexp) -> Out<'s> {
        assert!(self.n < self.cap, "robigo: more arguments than counted");
        // SAFETY: slots of the scope's frames, below `cap`; a tag is a
        // symbol or R_NilValue (immortal).
        unsafe {
            self.names.add(self.n).write(Slot::object(tag));
            let o = Out::from_raw(self.vals.add(self.n));
            self.n += 1;
            o
        }
    }

    fn linked_from(&self, start: usize) -> links::Linked {
        assert!(start <= self.cap);
        // SAFETY: the window's slots belong to the caller's scope, which
        // outlives the guard; each slot linked holds the value written.
        unsafe { links::Linked::slots(self.vals.add(start)) }
    }

    pub(crate) fn len(&self) -> usize {
        self.n
    }

    pub(crate) fn root(&self, i: usize) -> Root<'s> {
        assert!(i < self.n);
        // SAFETY: a filled slot of the window.
        unsafe { Root::from_raw(self.vals.add(i)) }
    }

    pub(crate) fn args(&self, cx: &Cx) -> Args<'s> {
        let any_alt = (0..self.n).any(|i| self.root(i).bind(cx).is_altrep());
        // SAFETY: `n` filled value slots and `n` tag slots of the scope.
        unsafe { Args::from_raw(self.vals, Some(self.names), self.n as u32, any_alt) }
    }
}

/// `evalListKeepMissing(CDR(call), rho)` of the whole argument list of
/// `call`: the values in a window of `s` (each linked until all are
/// evaluated, `...` expanded, missing arguments kept as R_MissingArg).
// R: eval.c:evalListKeepMissing
pub(crate) fn eval_call_args_keep_missing<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    call: Root<'_>,
    rho: Root<'_>,
) -> RResult<Evaluated<'s>> {
    let cap = count_args(cx, call, 0, rho)?;
    let mut ev = Evaluated::new(cx, s, cap);
    eval_list_keep_missing(cx, s, call, 0, rho, &mut ev, 0)?;
    Ok(ev)
}

fn count_args(cx: &mut Cx, call: Root<'_>, first: usize, rho: Root<'_>) -> RResult<usize> {
    let dots = prims::state(cx).syms.dots;
    let (n, has_dots) = {
        let mut c = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons());
        let (mut n, mut has) = (0, false);
        let mut i = 0;
        while let Some(cell) = c {
            if i >= first {
                if cell.car().sexp() == dots {
                    has = true;
                } else {
                    n += 1;
                }
            }
            i += 1;
            c = cell.cdr().as_cons();
        }
        (n, has)
    };
    if !has_dots {
        return Ok(n);
    }
    let per = cx.scope(|cx, s| {
        // SAFETY: an immortal symbol.
        let d = s.root(cx, unsafe { Ref::from_sexp(dots, cx) });
        let h = s.out(cx);
        let hr = h.root();
        cx.find_var(d, rho, h)?;
        let v = hr.bind(cx);
        Ok(if v.sexptype() == DOTSXP { v.len().unwrap_or(0) } else { 0 })
    })?;
    let mut total = n;
    let mut c = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons());
    let mut i = 0;
    while let Some(cell) = c {
        if i >= first && cell.car().sexp() == dots {
            total += per;
        }
        i += 1;
        c = cell.cdr().as_cons();
    }
    Ok(total)
}

/// `evalListKeepMissing(el, rho)`: each argument of the call's cells from
/// `first` on evaluated in order into the window, `...` expanded; an empty
/// argument, or a symbol that is a missing argument (`R_isMissing`), is
/// `R_MissingArg`. Each value holds a link until all are evaluated, as
/// GNU R's do.
// R: eval.c:evalListKeepMissing
fn eval_list_keep_missing<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    call: Root<'_>,
    first: usize,
    rho: Root<'_>,
    ev: &mut Evaluated<'s>,
    pp: i32,
) -> RResult<()> {
    let start = ev.n;
    // the values' links, dropped once all are evaluated, or on an early exit
    let mut lk = ev.linked_from(start);
    let missing = cx.missing_arg().sexp();
    let dots = prims::state(cx).syms.dots;
    // the cursor over the call's argument cells
    let cur = {
        let mut c = call.bind(cx).as_cons().unwrap().cdr();
        for _ in 0..first {
            c = c.as_cons().map_or(cx.nil(), |cell| cell.cdr());
        }
        s.root(cx, c)
    };
    while let Some(cell) = cur.bind(cx).as_cons() {
        let (es, tag) = (cell.car().sexp(), cell.tag().sexp());
        if es == dots {
            cx.scope(|cx, s2| {
                // SAFETY: an immortal symbol.
                let d = s2.root(cx, unsafe { Ref::from_sexp(dots, cx) });
                let h = s2.out(cx);
                let hr = h.root();
                cx.find_var(d, rho, h)?;
                let t = hr.bind(cx).sexptype();
                if !(t == DOTSXP || t == NILSXP) {
                    if hr.bind(cx).sexp() != missing {
                        return Err(cx.error("'...' used in an incorrect context"));
                    }
                    return Ok(());
                }
                while let Some(c) = hr.bind(cx).as_cons() {
                    let (car, tag) = (c.car(), c.tag().sexp());
                    // under PROTECT(h), and the head's after the first value
                    // (robigo_rtcore's ppacct; `pp` the caller's)
                    let k = pp + 1 + (ev.n > start) as i32;
                    let o = ev.next(tag);
                    if car.sexp() == missing {
                        o.set(cx, car);
                    } else {
                        let er = s2.root(cx, car);
                        cx.with_pp_excess(k, |cx| eval(cx, er, rho, o))?;
                    }
                    // SAFETY: the slot just written holds the value.
                    unsafe { lk.link_next() };
                    let next = s2.root(cx, hr.bind(cx).as_cons().unwrap().cdr());
                    hr.replace_from(cx, next);
                }
                Ok(())
            })?;
        } else {
            // SAFETY: a symbol of the rooted call, and the rooted environment.
            let is_missing = es == missing
                || (unsafe { es.typ() } == SYMSXP
                    && unsafe { crate::missing::r_is_missing(cx, es, rho.bind(cx).sexp()) }?);
            let k = pp + (ev.n > start) as i32;
            let o = ev.next(tag);
            if is_missing {
                o.set(cx, cx.missing_arg());
            } else {
                let e = s.root(cx, cur.bind(cx).as_cons().unwrap().car());
                cx.with_pp_excess(k, |cx| eval(cx, e, rho, o))?;
            }
            // SAFETY: the slot just written holds the value.
            unsafe { lk.link_next() };
        }
        let next = s.root(cx, cur.bind(cx).as_cons().unwrap().cdr());
        cur.replace_from(cx, next);
    }
    lk.release();
    Ok(())
}

/// `log(x, base)`: its arguments evaluated, missing ones kept, then
/// `do_log_builtin` (robigo_rtbuiltins::math), which matches and
/// dispatches. An argument that is one of robigo's compact sequences is
/// expanded first, as a builtin's are ([`crate::call::run_builtin`]):
/// GNU R's `math1`/`math2` read it through `REAL()`.
// R: arithmetic.c:do_log, memory.c:DATAPTR
pub fn do_log(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        let cap = count_args(cx, ac, 0, rho)?;
        let mut ev = Evaluated::new(cx, s, cap);
        eval_list_keep_missing(cx, s, ac, 0, rho, &mut ev, 0)?;
        let args = ev.args(cx);
        cx.materialize_args(args)?;
        robigo_rtbuiltins::math::do_log_builtin(cx, call, args, rho, out)
    })
}

// R: arithmetic.c:do_Math2
pub fn do_math2<const IS_SIGNIF: bool>(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        let cap = count_args(cx, ac, 0, rho)?;
        let mut ev = Evaluated::new(cx, s, cap);
        eval_list_keep_missing(cx, s, ac, 0, rho, &mut ev, 0)?;
        let args = ev.args(cx);
        cx.materialize_args(args)?;
        robigo_rtbuiltins::math::do_math2_special::<IS_SIGNIF>(cx, call, args, rho, out)
    })
}

/// The isolate's `eval_args` hook: `DispatchOrEval(call, op, generic,
/// args, rho, &ans, 0, 0)`'s evaluation of a special's arguments for its
/// default method (a builtin special such as `rep`). The object is the
/// first argument, or `...`'s first element (an empty `...` skipped), or
/// R_NilValue when there is none. The first argument is evaluated and holds
/// a link while `evalListKeepMissing` evaluates the rest (each linked until
/// all are), and the links drop before the special goes on; after `...`'s
/// first element, `evalListKeepMissing` of them all from `...` on; with no
/// object, the window holds R_NilValue alone. (The object case, the method
/// called with the arguments as promises, is the caller's: it dispatches on
/// the values.)
// R: eval.c:DispatchOrEval
pub(crate) fn eval_args_hook<'s>(cx: &mut Cx, s: Scope<'s>, call: Root<'_>, rho: Root<'_>) -> RResult<Args<'s>> {
    let dots = prims::state(cx).syms.dots;
    let missing = cx.missing_arg().sexp();
    let nil = cx.nil().sexp();
    let mut k = 0;
    loop {
        let cell = {
            let mut c = call.bind(cx).as_cons().unwrap().cdr();
            for _ in 0..k {
                c = c.as_cons().unwrap().cdr();
            }
            c.as_cons().map(|c| (c.car().sexp(), c.tag().sexp()))
        };
        match cell {
            None => {
                // CONS_NR(R_NilValue, evalListKeepMissing(CDR(R_NilValue)))
                let mut ev = Evaluated::new(cx, s, 1);
                let o = ev.next(nil);
                o.set(cx, cx.nil());
                return Ok(ev.args(cx));
            }
            Some((e, _)) if e == dots => {
                let found = cx.scope(|cx, s2| {
                    // SAFETY: an immortal symbol.
                    let d = s2.root(cx, unsafe { Ref::from_sexp(dots, cx) });
                    let h = s2.out(cx);
                    let hr = h.root();
                    cx.find_var(d, rho, h)?;
                    let hv = hr.bind(cx);
                    if let Some(c) = hv.as_cons().filter(|_| hv.sexptype() == DOTSXP) {
                        // x = eval(CAR(h), rho): the first element forced
                        let first = s2.root(cx, c.car());
                        let o = s2.out(cx);
                        eval(cx, first, rho, o)?;
                        return Ok(true);
                    }
                    if hv.sexp() != nil && hv.sexp() != missing {
                        return Err(cx.error("'...' used in an incorrect context"));
                    }
                    Ok(false)
                })?;
                if found {
                    let cap = count_args(cx, call, k, rho)?;
                    let mut ev = Evaluated::new(cx, s, cap);
                    eval_list_keep_missing(cx, s, call, k, rho, &mut ev, 0)?;
                    return Ok(ev.args(cx));
                }
                k += 1;
            }
            Some((_, tag)) => {
                let cap = 1 + count_args(cx, call, k + 1, rho)?;
                let mut ev = Evaluated::new(cx, s, cap);
                let e = {
                    let mut c = call.bind(cx).as_cons().unwrap().cdr();
                    for _ in 0..k {
                        c = c.as_cons().unwrap().cdr();
                    }
                    s.root(cx, c.as_cons().unwrap().car())
                };
                let mut lx = ev.linked_from(0);
                // SET_TAG(*ans, CreateTag(TAG(args)))
                let o = ev.next(tag);
                eval(cx, e, rho, o)?;
                // x holds a link while the rest is evaluated
                // SAFETY: the slot just written holds x.
                unsafe { lx.link_next() };
                // under PROTECT(x)
                eval_list_keep_missing(cx, s, call, k + 1, rho, &mut ev, 1)?;
                lx.release();
                return Ok(ev.args(cx));
            }
        }
    }
}

enum Disp<'s> {
    Done,
    Default(Evaluated<'s>),
}

/// `R_DispatchOrEvalSP(call, op, generic, args, rho, &ans)`: evaluate the
/// first argument; unless it is an object, the others as
/// `evalListKeepMissing` does (`x` holds a link meanwhile); an object goes
/// to S3 dispatch (S1). The arguments are `ev`'s (a call over them: the
/// special's own call, or compiled code's setter call of promises), the
/// call a method sees `call`.
// R: subset.c:R_DispatchOrEvalSP
fn dispatch_or_eval_sp<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    call: Root<'_>,
    ev_call: Root<'_>,
    generic: &'static str,
    rho: Root<'_>,
    out: &Out<'_>,
) -> RResult<Disp<'s>> {
    let dots = prims::state(cx).syms.dots;
    let first = ev_call.bind(cx).as_cons().unwrap().cdr().as_cons().map(|c| c.car().sexp());
    match first {
        Some(f) if f != dots => {
            let cap = 1 + count_args(cx, ev_call, 1, rho)?;
            let mut ev = Evaluated::new(cx, s, cap);
            let e = s.root(cx, ev_call.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().car());
            let nil = cx.nil().sexp();
            let mut lx = ev.linked_from(0);
            let o = ev.next(nil);
            let x = o.root();
            eval(cx, e, rho, o)?;
            // x holds a link while the rest is evaluated (or dispatched)
            // SAFETY: the slot just written holds x.
            unsafe { lx.link_next() };
            if !x.bind(cx).is_object() {
                // under PROTECT(x)
                eval_list_keep_missing(cx, s, ev_call, 1, rho, &mut ev, 1)?;
                lx.release();
                return Ok(Disp::Default(ev));
            }
            let prom = ev_promise(cx, s, e, x)?;
            let rest = s.root(cx, ev_call.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr());
            let rest_p_out = s.out(cx);
            let rest_p = rest_p_out.root();
            let mut rest_evaled = false;
            let r = crate::dispatch::dispatch_special(
                cx,
                generic,
                call,
                prom,
                rest,
                rho,
                out,
                Some((rest_p_out, &mut rest_evaled)),
            );
            lx.release();
            if r? {
                return Ok(Disp::Done);
            }
            // DispatchOrEval's evalArgs, under R_DispatchOrEvalSP's
            // PROTECT(args) and its own PROTECT(x), PROTECT(pargs),
            // PROTECT(rho1). If S4 dispatch evaluated `rest` before declining,
            // copy those already-evaluated values and tags directly.
            if rest_evaled {
                let cur = s.root(cx, rest_p.bind(cx));
                while cur.bind(cx).as_cons().is_some() {
                    let (val, tag, next) = {
                        let cell = cur.bind(cx).as_cons().unwrap();
                        (s.root(cx, cell.car()), cell.tag().sexp(), s.root(cx, cell.cdr()))
                    };
                    let o = ev.next(tag);
                    o.set(cx, val.bind(cx));
                    cur.replace_from(cx, next);
                }
            } else {
                eval_list_keep_missing(cx, s, ev_call, 1, rho, &mut ev, 4)?;
            }
            Ok(Disp::Default(ev))
        }
        Some(_) => {
            // `...` first: DispatchOrEval expands `...` via promiseArgs (preserving
            // tags), forces the first argument, dispatches if it is an object, and
            // otherwise evaluates the remaining arguments keeping missing ones.
            let raw_args = s.root(cx, ev_call.bind(cx).as_cons().unwrap().cdr());
            let pargs = s.capture(cx, |cx, o| crate::dispatch::promise_args(cx, raw_args, rho, o))?;
            let Some(head) = pargs.bind(cx).as_cons() else {
                return Ok(Disp::Default(Evaluated::new(cx, s, 0)));
            };
            let first = s.root(cx, head.car());
            let first_tag_sexp = head.tag().sexp();
            let first_tag = (head.tag().sexptype() != NILSXP).then(|| s.root(cx, head.tag()));
            let rest = s.root(cx, head.cdr());
            let x = if first.bind(cx).sexptype() == PROMSXP {
                s.capture(cx, |cx, o| crate::eval::force(cx, first, o))?
            } else {
                first
            };
            let mut n_rest = 0usize;
            let mut cur_r = rest.bind(cx);
            while let Some(c) = cur_r.as_cons() {
                n_rest += 1;
                cur_r = c.cdr();
            }
            let mut ev = Evaluated::new(cx, s, 1 + n_rest);
            // x is `R_DispatchOrEvalSP`'s object and the window's values are
            // evalList's: each holds a link while R code runs across dispatch
            // and later arguments' evaluation, as GNU R's do.
            let mut lk = ev.linked_from(0);
            ev.next(first_tag_sexp).set(cx, x.bind(cx));
            // SAFETY: the slot just written holds x.
            unsafe { lk.link_next() };
            if x.bind(cx).is_object() {
                let prom = if first.bind(cx).sexptype() == PROMSXP { first } else { ev_promise(cx, s, first, x)? };
                if crate::dispatch::dispatch_special_tagged(
                    cx, generic, call, prom, first_tag, rest, true, rho, out, None,
                )? {
                    lk.release();
                    return Ok(Disp::Done);
                }
            }
            // No method (or not an object): evaluate remaining promised args keeping missing.
            let missing = cx.missing_arg().sexp();
            let cur = s.root(cx, rest.bind(cx));
            while let Some(cell) = cur.bind(cx).as_cons() {
                let (car, tag, next) = (s.root(cx, cell.car()), cell.tag().sexp(), s.root(cx, cell.cdr()));
                let o = ev.next(tag);
                if car.bind(cx).sexp() == missing {
                    o.set(cx, cx.missing_arg());
                } else if car.bind(cx).sexptype() == PROMSXP {
                    crate::eval::force(cx, car, o)?;
                } else {
                    o.set(cx, car.bind(cx));
                }
                // SAFETY: the slot just written holds the value.
                unsafe { lk.link_next() };
                cur.replace_from(cx, next);
            }
            lk.release();
            Ok(Disp::Default(ev))
        }
        None => Ok(Disp::Default(Evaluated::new(cx, s, 0))),
    }
}

/// `R_mkEVPROMISE_NR(expr, value)`: an evaluated promise that counts no
/// references.
pub(crate) fn ev_promise<'s>(cx: &mut Cx, s: Scope<'s>, expr: Root<'_>, value: Root<'_>) -> RResult<Root<'s>> {
    let p = cx.retry_alloc(|cx| {
        let unbound = cx.unbound().sexp();
        let nil = cx.nil().sexp();
        // SAFETY: rooted objects; nothing collects in this interval.
        unsafe {
            let p = cx.alloc_node_raw(PROMSXP, unbound, expr.bind(cx).sexp(), nil)?;
            p.set_flag(robigo_heap::flags::NO_TRACKREFS, true);
            p.set_car(value.bind(cx).sexp());
            Ok(p)
        }
    })?;
    // SAFETY: fresh, of this isolate.
    Ok(s.root(cx, unsafe { Ref::from_sexp(p, cx) }))
}

/// The value of the call `x[[k]]` when `x` is a variable that holds an
/// unclassed list with that element, `k` a number and `[[` base's; read
/// without evaluating anything.
///
/// # Safety
/// `e` (a call) and `rho` are live objects of this isolate.
unsafe fn list_element_expr(cx: &Cx, e: Sexp, rho: Sexp) -> Option<Sexp> {
    if cx.any_fun_trace() {
        return None;
    }
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract; read in one `&Cx` interval.
    unsafe {
        let a1 = e.cdr();
        if e.car().typ() != SYMSXP || a1 == nil {
            return None;
        }
        let a2 = a1.cdr();
        if a2 == nil || a2.cdr() != nil || a1.tag() != nil || a2.tag() != nil {
            return None;
        }
        let (x, k) = (a1.car(), a2.car());
        if x.typ() != SYMSXP || x.gp() & robigo_rtcore::DDVAL != 0 || !matches!(k.typ(), INTSXP | REALSXP) {
            return None;
        }
        let l = crate::bcassign::forced_value(cx, cx.var_lookup_raw(x, rho))?;
        if l.typ() != VECSXP || l.is_object() || l.is_altrep() {
            return None;
        }
        let k = crate::bcassign::fast_idx_expr(cx, k, rho)? as usize - 1;
        let f = cx.fun_lookup_raw(e.car(), rho)?;
        if prims::prim_name(cx, Ref::from_sexp(f, cx)) != Some("[[") {
            return None;
        }
        match Ref::from_sexp(l, cx).view() {
            robigo_rtcore::View::List(v) if k < v.len() => Some(v.get(k).sexp()),
            _ => None,
        }
    }
}

/// `x[i]` or (`SUB2`) `x[[i]]` for a variable `x` that holds an unclassed
/// vector with that element (for `[` without attributes) and a variable or
/// number `i`: the element; also `x[[k]][[i]]` over a list `x` (the
/// arguments of `mapply`'s call). Else `out` back, with nothing done. Only when
/// GNU R's evaluation of the two arguments cannot be seen: no poll, no
/// pending safepoint work, no depth error ([`crate::apply`]'s `force_x_i`).
// R: subset.c:do_subset, do_subset2
fn subset_scalar<'o, const SUB2: bool>(
    cx: &mut Cx,
    call: Root<'_>,
    rho: Root<'_>,
    out: Out<'o>,
) -> RResult<Option<Out<'o>>> {
    let nil = cx.nil().sexp();
    // SAFETY: the rooted call's cells and the rooted environment, read in
    // this `&Cx` interval.
    let found = unsafe {
        let a1 = call.bind(cx).sexp().cdr();
        if a1 == nil {
            return Ok(Some(out));
        }
        let a2 = a1.cdr();
        if a2 == nil || a2.cdr() != nil || a1.tag() != nil || a2.tag() != nil {
            return Ok(Some(out));
        }
        let (x, i) = (a1.car(), a2.car());
        let ddval = |s: Sexp| s.typ() == SYMSXP && s.gp() & robigo_rtcore::DDVAL != 0;
        if !(x.typ() == SYMSXP || SUB2 && x.typ() == LANGSXP)
            || !matches!(i.typ(), SYMSXP | INTSXP | REALSXP)
            || ddval(x)
            || ddval(i)
        {
            return Ok(Some(out));
        }
        // eval's count (constants too): `x` and `i`, and the inner call's
        // own two arguments
        let nested = x.typ() == LANGSXP;
        let ticks = if nested { 4 } else { 2 };
        if cx.evalcount().get() + ticks > 1000
            || cx.safepoint_pending()
            || cx.eval_depth() + 3 > cx.expressions()
            || !cx.c_stack_headroom(crate::apply::X_I_STACK)
        {
            return Ok(Some(out));
        }
        let rho = rho.bind(cx).sexp();
        let v = if nested {
            list_element_expr(cx, x, rho)
        } else {
            crate::bcassign::forced_value(cx, cx.var_lookup_raw(x, rho))
        };
        let Some(v) = v else { return Ok(Some(out)) };
        let bare = || Ref::from_sexp(v, cx).attrib().is_none_or(|a| a == cx.nil());
        if v.is_object() || !robigo_heap::is_vector_type(v.typ()) || !(SUB2 || (v.typ() != VECSXP && bare())) {
            return Ok(Some(out));
        }
        let Some(i) = crate::bcassign::fast_idx_expr(cx, i, rho) else { return Ok(Some(out)) };
        (v, i as usize - 1, ticks)
    };
    let (v, i, ticks) = found;
    cx.scope(|cx, s| {
        // SAFETY: live, found in this interval.
        let x = s.root(cx, unsafe { Ref::from_sexp(v, cx) });
        let left = crate::apply::element(cx, x, i, out)?;
        if left.is_none() {
            cx.evalcount().set(cx.evalcount().get() + ticks);
        }
        Ok(left)
    })
}

// R: subset.c:do_subset
pub fn do_subset(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let out = match args {
        None => match subset_scalar::<false>(cx, call, rho, out)? {
            None => return Ok(()),
            Some(out) => out,
        },
        Some(_) => out,
    };
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        match dispatch_or_eval_sp(cx, s, call, ac, "[", rho, &out)? {
            Disp::Done => Ok(()),
            Disp::Default(ev) => {
                let args = ev.args(cx);
                cx.materialize_subset_args(args)?;
                subset::do_subset_dflt(cx, call, args, rho, out)
            }
        }
    })
}

// R: subset.c:do_subset2
pub fn do_subset2(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let out = match args {
        None => match subset_scalar::<true>(cx, call, rho, out)? {
            None => return Ok(()),
            Some(out) => out,
        },
        Some(_) => out,
    };
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        match dispatch_or_eval_sp(cx, s, call, ac, "[[", rho, &out)? {
            Disp::Done => Ok(()),
            Disp::Default(ev) => {
                let args = ev.args(cx);
                cx.materialize_subset_args(args)?;
                subset::do_subset2_dflt(cx, call, args, rho, out)
            }
        }
    })
}

// R: subset.c:fixSubset3Args
fn subset3_name<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    call: Root<'_>,
    ac: Root<'_>,
    rho: Root<'_>,
) -> RResult<(Root<'s>, Option<Root<'s>>)> {
    // (the argument read from `ac`, the error against `call`)
    let mut nl = s.root(cx, arg(cx, ac, 1).map_or(cx.nil(), |(e, _)| e));
    if nl.bind(cx).sexptype() == PROMSXP {
        nl = eval_root(cx, s, nl, rho)?;
    }
    let v = nl.bind(cx);
    match v.sexptype() {
        SYMSXP => {
            let name = v.as_sym().unwrap().name(cx);
            Ok((s.root(cx, name.as_ref()), Some(nl)))
        }
        STRSXP => {
            let sv = v.as_vector::<Char<'_>>().unwrap();
            if sv.len() != 1 {
                return Err(cx.error("invalid subscript length"));
            }
            let c = sv.get(0);
            Ok((s.root(cx, c.as_ref()), None))
        }
        _ => {
            let msg = format!("invalid subscript type '{}'", robigo_rtbuiltins::util::type_to_char(v));
            Err(cx.error_call(Some(call), &msg))
        }
    }
}

fn scalar_string<'s>(cx: &mut Cx, s: Scope<'s>, c: Root<'_>) -> RResult<Root<'s>> {
    let o = s.out(cx);
    let r = o.root();
    cx.build(o, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(1)?;
        v.set(0, c.bind(cx).as_char().unwrap());
        Ok(v.finish().into())
    })?;
    Ok(r)
}

fn link_root(r: Root<'_>) -> links::Linked {
    let p = NonNull::new(r.as_ptr() as *mut Slot).unwrap();
    // SAFETY: a slot of the caller's scope, which outlives the guard, and
    // it holds the evaluated object.
    unsafe {
        let mut l = links::Linked::slots(p);
        l.link_next();
        l
    }
}

/// `do_subset3`: `x$name`. The name is matched, not evaluated; the first
/// argument is evaluated (and dispatched on), then the name as a string
/// constant, as `R_DispatchOrEvalSP` evaluates the fixed arguments.
// R: subset.c:do_subset3
pub fn do_subset3(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        check_arity(cx, call, ac, "$", 2)?;
        let (input, _) = subset3_name(cx, s, call, ac, rho)?;
        let e = s.root(cx, arg(cx, ac, 0).unwrap().0);
        if e.bind(cx).sexp() == prims::state(cx).syms.dots {
            // R: subset.c:do_subset3 -> R_DispatchOrEvalSP -> evalListKeepMissing
            // expands `...` from `rho` as the leading argument(s).
            let d = s.root(cx, e.bind(cx));
            let h = s.out(cx);
            let hr = h.root();
            cx.find_var(d, rho, h)?;
            let hv = hr.bind(cx);
            let is_dots = hv.sexptype() == DOTSXP && hv.as_cons().is_some();
            if is_dots {
                let (first, first_tag) = {
                    let c = hv.as_cons().unwrap();
                    let t = c.tag();
                    let first_tag = (t.sexptype() != NILSXP).then(|| s.root(cx, t));
                    (s.root(cx, c.car()), first_tag)
                };
                let x = eval_root(cx, s, first, rho)?;
                let lx = link_root(x);
                // Collect remaining `...` cells (rooted) for dispatch or fall-through forcing.
                let mut rest_items = Vec::new();
                {
                    let mut cur = hr.bind(cx).as_cons().unwrap().cdr();
                    while let Some(cell) = cur.as_cons() {
                        rest_items.push((s.root(cx, cell.car()), s.root(cx, cell.tag())));
                        cur = cell.cdr();
                    }
                }
                let rest_p_out = s.out(cx);
                let mut rest_evaled = false;
                if x.bind(cx).is_object() {
                    let prom = ev_promise(cx, s, first, x)?;
                    let str = scalar_string(cx, s, input)?;
                    let field_tag = {
                        let c = ac.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr().as_cons().unwrap();
                        s.root(cx, c.tag())
                    };
                    // Build rest of `...` followed by `str(input)` (preserving its tag).
                    let o = s.out(cx);
                    let mut rest = o.root();
                    cx.build(o, |cx| {
                        if let Some(sym) = field_tag.bind(cx).as_sym() {
                            cx.cons_tagged(str.bind(cx), cx.nil(), sym)
                        } else {
                            cx.cons(str.bind(cx), cx.nil())
                        }
                    })?;
                    for (val, tag) in rest_items.iter().rev() {
                        let o2 = s.out(cx);
                        let next = o2.root();
                        cx.build(o2, |cx| {
                            if let Some(sym) = tag.bind(cx).as_sym() {
                                cx.cons_tagged(val.bind(cx), rest.bind(cx), sym)
                            } else {
                                cx.cons(val.bind(cx), rest.bind(cx))
                            }
                        })?;
                        rest = next;
                    }
                    let r = crate::dispatch::dispatch_special_tagged(
                        cx,
                        "$",
                        call,
                        prom,
                        first_tag,
                        rest,
                        false,
                        rho,
                        &out,
                        Some((rest_p_out, &mut rest_evaled)),
                    );
                    lx.release();
                    if r? {
                        return Ok(());
                    }
                } else {
                    lx.release();
                }
                // R: eval.c:DispatchOrEval -> evalListKeepMissing forces remaining
                // `...` promises in order (skipping missing args) before default `$`
                // (unless S4 decline already forced them via `rest_out`).
                if !rest_evaled {
                    let missing = cx.missing_arg().sexp();
                    for (val, _) in &rest_items {
                        if val.bind(cx).sexp() != missing {
                            let _ = eval_root(cx, s, *val, rho)?;
                        }
                    }
                }
                return subset::subset3_dflt(cx, x, input, call, out);
            }
            if hv.sexp() == cx.nil().sexp() || hv.sexp() == cx.missing_arg().sexp() {
                // Empty `...`: the evaluated arg list starts with `str(input)`.
                let str = scalar_string(cx, s, input)?;
                return subset::subset3_dflt(cx, str, input, call, out);
            }
            return Err(cx.error("'...' used in an incorrect context"));
        }
        let x = eval_root(cx, s, e, rho)?;
        // x holds a link while the rest is evaluated (or dispatched)
        let lx = link_root(x);
        if x.bind(cx).is_object() {
            let prom = ev_promise(cx, s, e, x)?;
            let str = scalar_string(cx, s, input)?;
            let o = s.out(cx);
            let rest = o.root();
            let plain = {
                let c = ac.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr().as_cons().unwrap();
                c.tag().sexptype() == NILSXP && c.cdr().sexptype() == NILSXP
            };
            if plain {
                // (an untagged last cell: its shallow copy is this cell)
                cx.build(o, |cx| cx.cons(str.bind(cx), cx.nil()))?;
            } else {
                let after = s.root(cx, ac.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr());
                cx.shallow_duplicate(after, o)?;
                cx.set_car(rest, str);
            }
            let r = crate::dispatch::dispatch_special(cx, "$", call, prom, rest, rho, &out, None);
            lx.release();
            if r? {
                return Ok(());
            }
        } else {
            // the name, a string constant, is evaluated as an argument
            let str = scalar_string(cx, s, input)?;
            let _ = eval_root(cx, s, str, rho)?;
            lx.release();
        }
        subset::subset3_dflt(cx, x, input, call, out)
    })
}

// R: subassign.c:do_subassign
pub fn do_subassign(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        subassign_apart(cx, call, ac, rho, out)
    })
}

// R: subassign.c:do_subassign; eval.c:bcEval SETTER_CALL (SPECIALSXP)
pub fn subassign_apart(cx: &mut Cx, call: Root<'_>, ev_call: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| match dispatch_or_eval_sp(cx, s, call, ev_call, "[<-", rho, &out)? {
        Disp::Done => Ok(()),
        Disp::Default(ev) => {
            let args = ev.args(cx);
            cx.materialize_subset_args(args)?;
            subassign::do_subassign_dflt(cx, call, args, rho, out)
        }
    })
}

// R: subassign.c:do_subassign2
pub fn do_subassign2(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        subassign2_apart(cx, call, ac, rho, out)
    })
}

// R: subassign.c:do_subassign2; eval.c:bcEval SETTER_CALL (SPECIALSXP)
pub fn subassign2_apart(cx: &mut Cx, call: Root<'_>, ev_call: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| match dispatch_or_eval_sp(cx, s, call, ev_call, "[[<-", rho, &out)? {
        Disp::Done => Ok(()),
        Disp::Default(ev) => {
            let args = ev.args(cx);
            cx.materialize_subset_args(args)?;
            subassign::do_subassign2_dflt(cx, call, args, rho, out)
        }
    })
}

// R: subassign.c:do_subassign3
pub fn do_subassign3(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        check_arity(cx, call, ac, "$<-", 3)?;
        let (input, sym) = subset3_name(cx, s, call, ac, rho)?;
        let e = s.root(cx, arg(cx, ac, 0).unwrap().0);
        if e.bind(cx).sexp() == prims::state(cx).syms.dots {
            return Err(cx.error("robigo: '$<-' with '...' as its object is not implemented yet"));
        }
        let x = eval_root(cx, s, e, rho)?;
        // x holds a link while the rest is evaluated (or dispatched)
        let lx = link_root(x);
        let rest_p_out = s.out(cx);
        let rest_p = rest_p_out.root();
        let mut rest_evaled = false;
        if x.bind(cx).is_object() {
            let prom = ev_promise(cx, s, e, x)?;
            let str = scalar_string(cx, s, input)?;
            let after = s.root(cx, ac.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr());
            let rest = tagged_rest(cx, s, after, str)?;
            match crate::dispatch::dispatch_special(
                cx,
                "$<-",
                call,
                prom,
                rest,
                rho,
                &out,
                Some((rest_p_out, &mut rest_evaled)),
            ) {
                // no method: the default below, with the arguments
                // evaluated (x still holds its link)
                Ok(false) => {}
                r => {
                    lx.release();
                    r?;
                    // SAFETY: raised above.
                    unsafe { links::decrement_links(x.bind(cx).sexp()) };
                    return Ok(());
                }
            }
        }
        // the name (a constant) and the value are evaluated as arguments
        let val = if rest_evaled {
            s.root(cx, list_elt(cx, rest_p, 1))
        } else {
            let str = scalar_string(cx, s, input)?;
            let _ = eval_root(cx, s, str, rho)?;
            let ve = s.root(cx, arg(cx, ac, 2).unwrap().0);
            let vs = ve.bind(cx).sexp();
            // SAFETY: a part of the rooted call and the rooted environment.
            let is_missing = vs == cx.missing_arg().sexp()
                || (unsafe { vs.typ() } == SYMSXP
                    && unsafe { crate::missing::r_is_missing(cx, vs, rho.bind(cx).sexp()) }?);
            if is_missing { s.root(cx, cx.missing_arg()) } else { eval_root(cx, s, ve, rho)? }
        };
        lx.release();
        let nlist = match sym {
            Some(sy) => sy,
            None => {
                let bytes = {
                    let c = input.bind(cx).as_char().unwrap();
                    robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                        .map(|b| b.into_owned())
                        .unwrap_or_else(|_| c.bytes().to_vec())
                };
                subset::install_sym(cx, s, &bytes)?
            }
        };
        subassign::subassign3_dflt(cx, call, x, nlist, val, out)
    })
}

// ---- ~, @, @<- --------------------------------------------------------------------

/// `do_tilde`: `y ~ x` is its own call, duplicated, of class "formula" with
/// the environment it was evaluated in as `.Environment` (a call that is
/// already an object is only duplicated).
// R: names.c:do_tilde
pub fn do_tilde(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    _args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let r = o.root();
        cx.duplicate(call, o)?;
        if !call.bind(cx).is_object() {
            let klass = s.out(cx);
            let k = klass.root();
            cx.build(klass, |cx| cx.mk_string(b"formula", robigo_rtcore::Encoding::Native))?;
            robigo_rtbuiltins::attrib::set_attrib(cx, r, b"class", k)?;
            robigo_rtbuiltins::attrib::set_attrib(cx, r, b".Environment", rho)?;
        }
        out.set(cx, r.bind(cx));
        Ok(())
    })
}

/// `isMethodsDispatchOn()`: never, in robigo-rt yet (no methods package;
/// [`do_s4on`]).
/// `do_AT`: `object@name`. An S3 object (not S4) dispatches on `@` first,
/// the name made a string as `$`'s is; then, without the methods package,
/// formal classes are an error; with methods, delegates to `R_do_slot`.
// R: attrib.c:do_AT
pub fn do_at(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        check_arity(cx, call, ac, "@", 2)?;
        let e = s.root(cx, arg(cx, ac, 0).unwrap().0);
        let x = eval_root(cx, s, e, rho)?;
        let xv = x.bind(cx);
        if xv.is_object() && !xv.is_s4() {
            let (input, _) = subset3_name(cx, s, call, ac, rho)?;
            let lx = link_root(x);
            let prom = ev_promise(cx, s, e, x)?;
            let str = scalar_string(cx, s, input)?;
            let after = s.root(cx, ac.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr());
            let rest = tagged_rest(cx, s, after, str)?;
            let r = crate::dispatch::dispatch_special(cx, "@", call, prom, rest, rho, &out, None);
            lx.release();
            if r? {
                return Ok(());
            }
            // fall through to handle @.Data or signal an error
        }
        if !crate::s4::is_methods_dispatch_on(cx) {
            return Err(cx.error("formal classes cannot be used without the 'methods' package"));
        }
        let nlist = s.root(cx, arg(cx, ac, 1).unwrap().0);
        let sym = {
            let nv = nlist.bind(cx);
            match nv.sexptype() {
                SYMSXP => nlist,
                STRSXP => {
                    let Some(sv) = nv.as_vector::<Char<'_>>().filter(|v| v.len() == 1) else {
                        return Err(cx.error("invalid type or length for slot name"));
                    };
                    let b = robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(0)), cx.locale())
                        .map(|b| b.into_owned())
                        .map_err(|e| e.to_string());
                    let b = b.map_err(|e| cx.error(&e))?;
                    s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&b)?.into())))?
                }
                _ => return Err(cx.error("invalid type or length for slot name")),
            }
        };
        let is_dot_data = sym.bind(cx).as_sym().is_some_and(|sy| sy.name_bytes() == b".Data");
        if !is_dot_data && !x.bind(cx).is_s4() {
            let cname = {
                let xv = x.bind(cx);
                let cls = robigo_rtbuiltins::attrib::get_value(xv, b"class");
                if let Some(c) = cls
                    && let Some(sv) = c.as_vector::<Char<'_>>()
                    && !sv.is_empty()
                {
                    robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(0)), cx.locale())
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                        .unwrap_or_default()
                } else {
                    let dc =
                        s.capture(cx, |cx, o| cx.build(o, |cx| robigo_rtbuiltins::attrib::data_class(cx, x.bind(cx))))?;
                    dc.bind(cx)
                        .as_vector::<Char<'_>>()
                        .filter(|v| !v.is_empty())
                        .map(|v| String::from_utf8_lossy(v.get(0).bytes()).into_owned())
                        .unwrap_or_default()
                }
            };
            return Err(cx.error_call(
                Some(call),
                &format!("no applicable method for `@` applied to an object of class \"{cname}\""),
            ));
        }
        crate::s4::do_slot(cx, x, sym, out)
    })
}

/// `do_attrgets` for `@<-` (`PRIMVAL(op)` 1): `` `@<-`(object, name,
/// value) ``, the name a symbol or one string. An object dispatches on
/// `@<-`; otherwise the slot assignment is checked by the methods package's
/// `checkAtAssignment`, which needs `initMethodDispatch()` evaluated in its
/// namespace first (the global environment until methods is loaded).
// R: attrib.c:do_attrgets, check_slot_assign
pub fn do_slot_gets(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    slot_gets(cx, call, args, rho, out)
}

/// [`do_slot_gets`] given its call and its arguments apart, as bcEval's
/// `SETTER_CALL` calls a special (`PRIMFUN(fun)(call, fun, args, rho)`,
/// `args` the call's arguments with evaluated promises of `*tmp*` and of
/// the value): `None` for the call's own (`CDR(call)`). do_attrgets puts the
/// name's string into `args`; when those are the call's own, the call
/// dispatched with holds it too.
// R: attrib.c:do_attrgets, eval.c:bcEval SETTER_CALL
pub(crate) fn slot_gets(
    cx: &mut Cx,
    call: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let own = args.is_none();
        let args = match args {
            Some(a) => a,
            None => s.root(cx, call.bind(cx).as_cons().unwrap().cdr()),
        };
        let n = args.bind(cx).len().unwrap_or(0);
        crate::prims::check_arity(cx, call, n, "@<-", 3, false)?;
        // the slot name as a string
        let input = {
            let nl = list_elt(cx, args, 1);
            let c = match nl.sexptype() {
                SYMSXP => nl.as_sym().unwrap().name(cx),
                STRSXP => {
                    let sv = nl.as_vector::<Char<'_>>().unwrap();
                    if sv.len() != 1 {
                        return Err(cx.error("invalid slot name length"));
                    }
                    sv.get(0)
                }
                _ => {
                    let msg = format!("invalid type '{}' for slot name", robigo_rtbuiltins::util::type_to_char(nl));
                    return Err(cx.error(&msg));
                }
            };
            let c = s.root(cx, c.as_ref());
            scalar_string(cx, s, c)?
        };
        let e = s.root(cx, list_elt(cx, args, 0));
        if e.bind(cx).sexp() == prims::state(cx).syms.dots {
            return Err(cx.error("robigo: '@<-' with '...' as its object is not implemented yet"));
        }
        let x = eval_root(cx, s, e, rho)?;
        let lx = link_root(x);
        let rest_p_out = s.out(cx);
        let rest_p = rest_p_out.root();
        let mut rest_evaled = false;
        if x.bind(cx).is_object() {
            let prom = ev_promise(cx, s, e, x)?;
            let after = s.root(cx, args.bind(cx).as_cons().unwrap().cdr());
            let rest = tagged_rest(cx, s, after, input)?;
            // SETCADR(args, input): the call's own arguments are the call's
            let dcall = if own {
                let o = s.out(cx);
                let c = o.root();
                cx.shallow_duplicate(call, o)?;
                let second = s.root(cx, c.bind(cx).as_cons().unwrap().cdr().as_cons().unwrap().cdr());
                cx.set_car(second, input);
                c
            } else {
                call
            };
            match crate::dispatch::dispatch_special(
                cx,
                "@<-",
                dcall,
                prom,
                rest,
                rho,
                &out,
                Some((rest_p_out, &mut rest_evaled)),
            ) {
                Ok(false) => {}
                r => {
                    lx.release();
                    r?;
                    // SAFETY: raised above.
                    unsafe { links::decrement_links(x.bind(cx).sexp()) };
                    return Ok(());
                }
            }
        }
        let value = if rest_evaled {
            s.root(cx, list_elt(cx, rest_p, 1))
        } else {
            let _ = eval_root(cx, s, input, rho)?;
            let ve = s.root(cx, list_elt(cx, args, 2));
            let vs = ve.bind(cx).sexp();
            // SAFETY: a part of the rooted call and the rooted environment.
            let is_missing = vs == cx.missing_arg().sexp()
                || (unsafe { vs.typ() } == SYMSXP
                    && unsafe { crate::missing::r_is_missing(cx, vs, rho.bind(cx).sexp()) }?);
            if is_missing { s.root(cx, cx.missing_arg()) } else { eval_root(cx, s, ve, rho)? }
        };
        lx.release();
        let target =
            if x.bind(cx).maybe_shared() || (!call.bind(cx).is_assignment_call() && x.bind(cx).maybe_referenced()) {
                s.capture(cx, |cx, o| cx.shallow_duplicate(x, o))?
            } else {
                x
            };
        crate::s4::check_slot_assign(cx, target, input, value, rho)?;
        crate::s4::do_slot_assign(cx, target, input, value, out)
    })
}

// ---- switch -------------------------------------------------------------------

// R: builtin.c:expandDots
fn expand_dots<'s>(cx: &mut Cx, s: Scope<'s>, call: Root<'_>, rho: Root<'_>) -> RResult<Vec<(Root<'s>, Sexp)>> {
    let dots = prims::state(cx).syms.dots;
    let missing = cx.missing_arg().sexp();
    let nil = cx.nil().sexp();
    // Walk the call's alternative list once in O(N) instead of O(N^2) arg(call, i).
    let raw: Vec<(Root<'s>, Sexp)> = {
        let mut v = Vec::new();
        let mut c = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()).and_then(|c| c.cdr().as_cons());
        while let Some(cell) = c {
            let tag = cell.tag().as_sym().map_or(nil, |t| t.as_ref().sexp());
            v.push((cell.car(), tag));
            c = cell.cdr().as_cons();
        }
        v.into_iter().map(|(e, tag)| (s.root(cx, e), tag)).collect()
    };
    let mut w = Vec::with_capacity(raw.len());
    for (e, tag) in raw {
        if e.bind(cx).sexp() != dots {
            w.push((e, tag));
            continue;
        }
        let o = s.out(cx);
        let h = o.root();
        // SAFETY: an immortal symbol.
        let d = s.root(cx, unsafe { Ref::from_sexp(dots, cx) });
        cx.find_var(d, rho, o)?;
        let t = h.bind(cx).sexptype();
        if t == DOTSXP || t == NILSXP {
            let mut c = h.bind(cx).as_cons();
            let mut items = Vec::new();
            while let Some(cell) = c {
                items.push((cell.car(), cell.tag().sexp()));
                c = cell.cdr().as_cons();
            }
            for (car, tag) in items {
                w.push((s.root(cx, car), tag));
            }
        } else if h.bind(cx).sexp() != missing {
            return Err(cx.error("'...' used in an incorrect context"));
        }
    }
    Ok(w)
}

// R: builtin.c:setDflt
fn set_dflt(cx: &mut Cx, w: &[(Root<'_>, Sexp)], i: usize, dflt: &mut Option<usize>) -> RResult<()> {
    if let Some(prev) = *dflt {
        let d1 = crate::deparse::deparse1line(cx, w[prev].0.bind(cx), true, crate::deparse::SIMPLEDEPARSE)
            .map_err(|m| cx.error(&m))?;
        let d2 = crate::deparse::deparse1line(cx, w[i].0.bind(cx), true, crate::deparse::SIMPLEDEPARSE)
            .map_err(|m| cx.error(&m))?;
        let s1 = String::from_utf8_lossy(&d1);
        let s2 = String::from_utf8_lossy(&d2);
        return Err(cx.error(&format!("duplicate 'switch' defaults: '{s1}' and '{s2}'")));
    }
    *dflt = Some(i);
    Ok(())
}

// R: coerce.c:asInteger
pub(crate) fn as_integer(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    const NA: i32 = i32::MIN;
    let v = x.bind(cx);
    let (r, warn) = match v.view() {
        robigo_rtcore::View::Lgl(l) => (l.get(0).0, None),
        robigo_rtcore::View::Int(l) => (l.get(0), None),
        robigo_rtcore::View::Real(l) => {
            let d = l.get(0);
            if d.is_nan() {
                (NA, None)
            } else if d >= i32::MAX as f64 + 1.0 || d <= i32::MIN as f64 {
                (NA, Some("NAs introduced by coercion to integer range"))
            } else {
                (d as i32, None)
            }
        }
        robigo_rtcore::View::Cplx(_) | robigo_rtcore::View::Str(_) => {
            return Err(cx.error("robigo: 'switch' on a complex or character code (asInteger) is not implemented yet"));
        }
        robigo_rtcore::View::Raw(_) => return Err(cx.error("unimplemented type 'raw' in 'asInteger'\n")),
        _ => (NA, None),
    };
    if let Some(m) = warn {
        cx.warning(m)?;
    }
    Ok(r)
}

/// `do_switch`: `switch(EXPR, ...)`. The chosen alternative is evaluated
/// (its value visible as it leaves it); no match is NULL, invisible.
// R: builtin.c:do_switch
pub fn do_switch(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        switch_in(cx, call, ac, rho, out)
    })
}

fn switch_in(cx: &mut Cx, call: Root<'_>, ac: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = nargs(cx, ac);
    if n < 1 {
        return Err(cx.error_call(Some(call), "'EXPR' is missing"));
    }
    if let Some((_, Some(t))) = arg(cx, ac, 0) {
        let supplied = t.name_bytes();
        if supplied.len() > 4 || !b"EXPR".starts_with(supplied) {
            let msg = format!("supplied argument name '{}' does not match 'EXPR'", String::from_utf8_lossy(supplied));
            return Err(cx.error_call(Some(call), &msg));
        }
    }
    cx.scope(|cx, s| {
        let e = s.root(cx, arg(cx, ac, 0).unwrap().0);
        let x = eval_root(cx, s, e, rho)?;
        if x.bind(cx).own_class() == Some(robigo_rtcore::altrep::own::OwnClass::DeferredString) {
            cx.materialize(x)?;
        }
        let xv = x.bind(cx);
        if !robigo_rtbuiltins::attrib::is_vector(xv) || xv.len() != Some(1) {
            return Err(cx.error_call(Some(call), "EXPR must be a length 1 vector"));
        }
        if robigo_rtbuiltins::attrib::inherits(xv, b"factor") {
            cx.warning_call(
                Some(call),
                "EXPR is a \"factor\", treated as integer.\n Consider using 'switch(as.character( * ), ...)' instead.",
            )?;
        }
        if n > 1 {
            let w = expand_dots(cx, s, ac, rho)?;
            let missing = cx.missing_arg().sexp();
            let nil = cx.nil().sexp();
            let is_str = x.bind(cx).sexptype() == STRSXP;
            if is_str {
                // pmatch(STRING_ELT(x, 0), TAG(y), exact): the CHARSXP's
                // bytes (no translation) against the tag's name
                let key = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec();
                let mut dflt = None;
                let mut i = 0;
                while i < w.len() {
                    let tag = w[i].1;
                    if tag != nil {
                        // SAFETY: a tag is an immortal symbol.
                        let name = unsafe { Ref::from_sexp(tag, cx) }.as_sym().unwrap().name_bytes();
                        if name == key.as_slice() {
                            // the next non-missing alternative
                            let mut y = i;
                            while w[y].0.bind(cx).sexp() == missing {
                                y += 1;
                                if y == w.len() {
                                    break;
                                }
                                if w[y].1 == nil {
                                    set_dflt(cx, &w, y, &mut dflt)?;
                                }
                            }
                            if y == w.len() {
                                cx.set_visible(false);
                                out.set(cx, cx.nil());
                                return Ok(());
                            }
                            for z in y + 1..w.len() {
                                if w[z].1 == nil {
                                    set_dflt(cx, &w, z, &mut dflt)?;
                                }
                            }
                            // (under PROTECT(x), PROTECT(w): robigo_rtcore's ppacct)
                            return cx.with_pp_excess(2, |cx| eval(cx, w[y].0, rho, out));
                        }
                    } else {
                        set_dflt(cx, &w, i, &mut dflt)?;
                    }
                    i += 1;
                }
                if let Some(d) = dflt {
                    return cx.with_pp_excess(2, |cx| eval(cx, w[d].0, rho, out));
                }
            } else {
                let argval = as_integer(cx, x)?;
                if argval != i32::MIN && argval >= 1 && argval as usize <= w.len() {
                    let alt = w[argval as usize - 1].0;
                    if alt.bind(cx).sexp() == missing {
                        return Err(cx.error("empty alternative in numeric switch"));
                    }
                    return cx.with_pp_excess(2, |cx| eval(cx, alt, rho, out));
                }
            }
        } else {
            cx.warning_call(Some(call), "'switch' with no alternatives")?;
        }
        cx.set_visible(false);
        out.set(cx, cx.nil());
        Ok(())
    })
}

// ---- on.exit, substitute: matched arguments ---------------------------------

fn match_formals<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    call: Root<'_>,
    ac: Root<'_>,
    formals: &[&[u8]],
) -> RResult<Vec<Root<'s>>> {
    let syms: Vec<Root<'s>> = formals.iter().map(|f| subset::install_sym(cx, s, f)).collect::<RResult<_>>()?;
    // (symbols are immortal)
    let fs: Vec<Sexp> = syms.iter().map(|r| r.bind(cx).sexp()).collect();
    crate::args::match_builtin_args_apart(cx, s, call, ac, &fs)
}

// R: builtin.c:do_onexit
pub fn do_onexit(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        onexit_in(cx, call, ac, rho, out)
    })
}

fn onexit_in(cx: &mut Cx, call: Root<'_>, ac: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let a = match_formals(cx, s, call, ac, &[b"expr", b"add", b"after"])?;
        let missing = cx.missing_arg();
        let code = if a[0].bind(cx) == missing { s.root(cx, cx.nil()) } else { a[0] };
        let flag = |cx: &mut Cx, r: Root<'_>| -> RResult<Option<i32>> {
            if r.bind(cx) == cx.missing_arg() {
                return Ok(None);
            }
            let v = eval_root(cx, s, r, rho)?;
            Ok(Some(robigo_rtbuiltins::util::as_logical(cx, v.bind(cx))))
        };
        let add = flag(cx, a[1])?;
        if add == Some(i32::MIN) {
            return Err(cx.error_call(Some(call), "invalid 'add' argument"));
        }
        let after = flag(cx, a[2])?;
        cx.on_exit(call, rho, code, add, after)?;
        out.set(cx, cx.nil());
        Ok(())
    })
}

/// Threshold above which `substitute` switches symbol deduplication and lookup
/// from linear slices to sorted-slice binary search, avoiding heap/hash overhead
/// on common small expressions while eliminating O(U^2) / O(N*U) traps.
const SMALL_SUBSTITUTE_SYMS: usize = 16;

type Found<'g> = Option<Vec<(Sexp, Option<Ref<'g>>)>>;

#[inline]
fn found_get<'g>(f: &[(Sexp, Option<Ref<'g>>)], s: Sexp) -> Option<Option<Ref<'g>>> {
    if f.len() <= SMALL_SUBSTITUTE_SYMS {
        f.iter().find(|&&(k, _)| k == s).map(|&(_, r)| r)
    } else {
        // Symbols are immortal (never moved by GC), so `addr()` is stable.
        f.binary_search_by_key(&s.addr(), |&(k, _)| k.addr()).ok().map(|i| f[i].1)
    }
}

// R: coerce.c:substitute
fn substitute<'g>(cx: &'g Cx, lang: Ref<'g>, found: &Found<'g>) -> Result<Ref<'g>, robigo_rtcore::NeedGc> {
    match lang.sexptype() {
        PROMSXP => substitute(cx, prexpr(cx, lang), found),
        SYMSXP => {
            if let Some(f) = found
                && let Some(Some(t)) = found_get(f, lang.sexp())
            {
                if t.sexptype() == PROMSXP {
                    let mut t = t;
                    while t.sexptype() == PROMSXP {
                        t = prexpr(cx, t);
                    }
                    return Ok(t);
                }
                // (a DOTSXP was refused while looking up; GlobalEnv is no
                // environment here)
                return Ok(t);
            }
            Ok(lang)
        }
        LANGSXP => substitute_list(cx, lang, found),
        _ => Ok(lang),
    }
}

// R: coerce.c:substitute
pub(crate) fn substitute_nil<'g>(cx: &'g Cx, lang: Ref<'g>) -> Result<Ref<'g>, robigo_rtcore::NeedGc> {
    substitute(cx, lang, &None)
}

// R: eval.c:R_PromiseExpr
fn prexpr<'g>(cx: &'g Cx, p: Ref<'g>) -> Ref<'g> {
    match p.view() {
        robigo_rtcore::View::Promise(pr) => robigo_rtbuiltins::bytecode::expr(cx, pr.code()),
        _ => unreachable!(),
    }
}

// R: coerce.c:substituteList
fn substitute_list<'g>(cx: &'g Cx, el: Ref<'g>, found: &Found<'g>) -> Result<Ref<'g>, robigo_rtcore::NeedGc> {
    let dots = prims::state(cx).syms.dots;
    let mut items: Vec<(Ref<'g>, Ref<'g>, bool)> = Vec::new(); // (value, tag, lang cell)
    let mut c = el.as_cons();
    while let Some(cell) = c {
        if cell.car().sexp() == dots {
            let h = found.as_ref().and_then(|f| found_get(f, dots));
            match h {
                // R: coerce.c:substituteList: unbound `...` becomes LCONS(R_DotsSymbol, R_NilValue)
                None | Some(None) => items.push((cell.car(), cx.nil(), true)),
                Some(Some(h)) if h.sexptype() == NILSXP || h == cx.missing_arg() => {}
                Some(Some(h)) => {
                    // R: coerce.c:2866: h = substituteList(h, R_NilValue)
                    let mut d = h.as_cons();
                    while let Some(dc) = d {
                        if dc.car().sexp() == dots {
                            items.push((dc.car(), cx.nil(), true));
                        } else {
                            items.push((substitute(cx, dc.car(), &None)?, dc.tag(), false));
                        }
                        d = dc.cdr().as_cons();
                    }
                }
            }
        } else {
            items.push((substitute(cx, cell.car(), found)?, cell.tag(), cell.as_ref().sexptype() == LANGSXP));
        }
        c = cell.cdr().as_cons();
    }
    let mut tail = cx.nil();
    for &(v, tag, lang) in items.iter().rev() {
        tail = match (lang, tag.as_sym()) {
            (true, Some(t)) => cx.lcons_tagged(v, tail, t)?,
            (true, None) => cx.lcons(v, tail)?,
            (false, Some(t)) => cx.cons_tagged(v, tail, t)?,
            (false, None) => cx.cons(v, tail)?,
        };
    }
    Ok(tail)
}

fn symbols_of<'g>(cx: &'g Cx, e: Ref<'g>, acc: &mut Vec<Sexp>) {
    match e.sexptype() {
        SYMSXP => {
            let s = e.sexp();
            if acc.len() >= SMALL_SUBSTITUTE_SYMS || !acc.contains(&s) {
                acc.push(s);
            }
        }
        PROMSXP => symbols_of(cx, prexpr(cx, e), acc),
        LANGSXP | LISTSXP => {
            let mut c = e.as_cons();
            while let Some(cell) = c {
                symbols_of(cx, cell.car(), acc);
                c = cell.cdr().as_cons();
            }
        }
        _ => {}
    }
}

/// Minimum number of bindings for `list_env` to allocate a hashed environment
/// (matching GNU R's default `new.env` hash table size of 29).
const LIST_ENV_HASH_MIN: usize = 29;

// R: coerce.c:do_substitute, VectorToPairList
#[cold]
#[inline(never)]
fn list_env<'s>(cx: &mut Cx, s: Scope<'s>, env: Root<'_>) -> RResult<Root<'s>> {
    let base = s.root(cx, cx.base_env());
    let (is_list, n) = {
        let v = env.bind(cx);
        match v.view() {
            View::List(l) => (true, l.len()),
            _ => {
                let mut count = 0usize;
                let mut c = v.as_cons();
                while let Some(cell) = c {
                    count += 1;
                    c = cell.cdr().as_cons();
                }
                (false, count)
            }
        }
    };
    let use_hash = n >= LIST_ENV_HASH_MIN;
    let hash_size = if use_hash { n.min(i32::MAX as usize) as i32 } else { 0 };
    let e = s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(base.bind(cx), use_hash, hash_size)))?;
    let loc = cx.locale();
    if is_list {
        for i in 0..n {
            cx.scope(|cx, t| {
                let name_bytes: Option<Vec<u8>> = {
                    let v = env.bind(cx);
                    let names = robigo_rtbuiltins::attrib::names(v).and_then(|n| n.as_vector::<Char<'_>>());
                    match names.filter(|ns| i < ns.len()).map(|ns| ns.get(i)).filter(|c| !c.bytes().is_empty()) {
                        Some(c) if c.is_ascii() => Some(c.bytes().to_vec()),
                        Some(c) => match robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), loc) {
                            Ok(b) => Some(b.into_owned()),
                            Err(err) => return Err(cx.error(&err.to_string())),
                        },
                        None => None,
                    }
                };
                let Some(name) = name_bytes.filter(|n| !n.is_empty()) else { return Ok(()) };
                // installTrChar: a new symbol's PRINTNAME is the name's
                // CHARSXP when no translation was needed (Cx::install_tr).
                let y = cx.retry_alloc(|cx| {
                    let v = env.bind(cx);
                    let ch = robigo_rtbuiltins::attrib::names(v)
                        .and_then(|n| n.as_vector::<Char<'_>>())
                        .filter(|ns| i < ns.len())
                        .map(|ns| ns.get(i));
                    match ch {
                        Some(ch) => cx.install_tr(ch, &name).map(|sym| sym.as_ref().sexp()),
                        None => cx.install(&name).map(|sym| sym.as_ref().sexp()),
                    }
                })?;
                // First occurrence of a duplicate name wins (matches GNU R's
                // NewEnvironment(NULL, VectorToPairList(env), R_BaseEnv)).
                let already_bound = {
                    let View::Env(er) = e.bind(cx).view() else { unreachable!() };
                    // SAFETY: `y` is an immortal symbol of this isolate.
                    let sr = unsafe { Ref::from_sexp(y, cx) }.as_sym().unwrap();
                    !matches!(cx.frame_binding(er, sr), robigo_rtcore::Lookup::Unbound)
                };
                if already_bound {
                    return Ok(());
                }
                let val = {
                    let View::List(l) = env.bind(cx).view() else { unreachable!() };
                    t.root(cx, l.get(i))
                };
                // SAFETY: a symbol: immortal in its heap.
                let sym = t.root(cx, unsafe { Ref::from_sexp(y, cx) });
                cx.define_var(sym, val, e)
            })?;
        }
    } else {
        // Walk the pairlist once with an advancing cursor in O(N); first
        // occurrence of a duplicate tag wins.
        let mut cur = Some(env);
        while let Some(cell) = cur {
            let (tag_sexp, val_opt, next_opt) = {
                let Some(c) = cell.bind(cx).as_cons() else { break };
                let tag = c.tag().as_sym().filter(|sym| !sym.name_bytes().is_empty()).map(|sym| sym.as_ref().sexp());
                let next = c.cdr().as_cons().map(|nc| s.root(cx, nc.as_ref()));
                let val = tag.map(|_| c.car());
                (tag, val, next)
            };
            if let (Some(y), Some(val_ref)) = (tag_sexp, val_opt) {
                let already_bound = {
                    let View::Env(er) = e.bind(cx).view() else { unreachable!() };
                    // SAFETY: `y` is an immortal symbol of this isolate.
                    let sr = unsafe { Ref::from_sexp(y, cx) }.as_sym().unwrap();
                    !matches!(cx.frame_binding(er, sr), robigo_rtcore::Lookup::Unbound)
                };
                if !already_bound {
                    let val_sexp = val_ref.sexp();
                    cx.scope(|cx, t| {
                        // SAFETY: `val_sexp` was just read from the rooted pairlist cell; nothing ran since.
                        let val = t.root(cx, unsafe { Ref::from_sexp(val_sexp, cx) });
                        // SAFETY: a symbol: immortal in its heap.
                        let sym = t.root(cx, unsafe { Ref::from_sexp(y, cx) });
                        cx.define_var(sym, val, e)
                    })?;
                }
            }
            cur = next_opt;
        }
    }
    Ok(e)
}

// R: coerce.c:do_substitute
pub fn do_substitute(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        substitute_in(cx, call, ac, rho, out)
    })
}

fn unwrap_prexpr<'g>(cx: &'g Cx, s: Sexp) -> Ref<'g> {
    // SAFETY: `s` is a live object of this isolate.
    let mut r = unsafe { Ref::from_sexp(s, cx) };
    while r.sexptype() == PROMSXP {
        r = prexpr(cx, r);
    }
    r
}

/// Recursive `substituteList(el, rho)` (`coerce.c:substituteList`), looking up
/// each symbol occurrence on demand so repeated active bindings are invoked each time.
// R: coerce.c:substituteList
fn substitute_list_env(cx: &mut Cx, el: Root<'_>, env: Option<Root<'_>>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        if el.bind(cx).sexptype() == NILSXP {
            out.set(cx, cx.nil());
            return Ok(());
        }
        let dots = prims::state(cx).syms.dots;
        // Walk the list cells, building substituted elements in `items: Vec<(Option<Root>, Root)>`.
        let mut items: Vec<(Option<Root<'_>>, Root<'_>, bool)> = Vec::new();
        let mut cur = Some(el);
        while let Some(cell_r) = cur {
            let lang_cell = cell_r.bind(cx).sexptype() == LANGSXP;
            let (car_r, tag_r, next_r) = {
                let Some(c) = cell_r.bind(cx).as_cons() else {
                    break;
                };
                let car = s.root(cx, c.car());
                let tag = (c.tag().sexptype() != NILSXP).then(|| s.root(cx, c.tag()));
                let next = (c.cdr().sexptype() != NILSXP).then(|| s.root(cx, c.cdr()));
                (car, tag, next)
            };
            let car_ty = car_r.bind(cx).sexptype();
            if car_ty == SYMSXP && car_r.bind(cx).sexp() == dots {
                // `...` splice
                if let Some(env_r) = env {
                    let v = s.capture(cx, |cx, o| cx.find_var_in_frame3(env_r, car_r, true, o))?;
                    let vt = v.bind(cx).sexptype();
                    if v.bind(cx) == cx.unbound() {
                        // R: coerce.c:2861: unbound `...` becomes `LCONS(R_DotsSymbol, R_NilValue)`.
                        items.push((None, car_r, true));
                    } else if vt == DOTSXP {
                        // R: coerce.c:2866: h = substituteList(h, R_NilValue)
                        let spliced = s.capture(cx, |cx, o| substitute_list_env(cx, v, None, o))?;
                        let mut dcur = Some(spliced);
                        while let Some(dc_r) = dcur {
                            let (dcar, dtag, dlang, dnext) = {
                                let Some(dc) = dc_r.bind(cx).as_cons() else {
                                    break;
                                };
                                (
                                    s.root(cx, dc.car()),
                                    (dc.tag().sexptype() != NILSXP).then(|| s.root(cx, dc.tag())),
                                    dc.as_ref().sexptype() == LANGSXP,
                                    (dc.cdr().sexptype() != NILSXP).then(|| s.root(cx, dc.cdr())),
                                )
                            };
                            items.push((dtag, dcar, dlang));
                            dcur = dnext;
                        }
                    } else if vt == NILSXP || v.bind(cx) == cx.missing_arg() {
                        // empty ... splices nothing
                    } else {
                        return Err(cx.error("'...' used in an incorrect context"));
                    }
                } else {
                    // R: coerce.c:2856-2861: rho == R_NilValue -> LCONS(R_DotsSymbol, R_NilValue).
                    items.push((None, car_r, true));
                }
            } else {
                let sub = s.capture(cx, |cx, o| substitute_sexp_inner(cx, car_r, env, o))?;
                items.push((tag_r, sub, lang_cell));
            }
            cur = next_r;
        }
        cx.build(out, |cx| {
            let mut acc = cx.nil();
            for (tag, val, lang) in items.iter().rev() {
                let cell = if *lang { cx.lcons(val.bind(cx), acc)? } else { cx.cons(val.bind(cx), acc)? };
                if let Some(t) = tag {
                    // SAFETY: fresh cons cell and live tag of this isolate.
                    unsafe { cell.sexp().set_tag(t.bind(cx).sexp()) };
                }
                acc = cell;
            }
            Ok(acc)
        })
    })
}

fn substitute_sexp_inner(cx: &mut Cx, lang: Root<'_>, env: Option<Root<'_>>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let cur = if lang.bind(cx).sexptype() == PROMSXP {
            let unwrapped = unwrap_prexpr(cx, lang.bind(cx).sexp());
            s.root(cx, unwrapped)
        } else {
            lang
        };
        let ty = cur.bind(cx).sexptype();
        match ty {
            SYMSXP => {
                if let Some(env_r) = env {
                    let dots = prims::state(cx).syms.dots;
                    let o = s.out(cx);
                    let r = o.root();
                    cx.find_var_in_frame3(env_r, cur, true, o)?;
                    let v = r.bind(cx);
                    if v != cx.unbound() {
                        if v.sexptype() == PROMSXP {
                            let unwrapped = unwrap_prexpr(cx, v.sexp());
                            out.set(cx, unwrapped);
                            return Ok(());
                        } else if v.sexptype() == DOTSXP && cur.bind(cx).sexp() != dots {
                            return Err(cx.error("'...' used in an incorrect context"));
                        }
                        out.set(cx, v);
                        return Ok(());
                    }
                }
                out.set(cx, cur.bind(cx));
                Ok(())
            }
            LANGSXP => substitute_list_env(cx, cur, env, out),
            _ => {
                out.set(cx, cur.bind(cx));
                Ok(())
            }
        }
    })
}

// R: coerce.c:substitute
pub fn substitute_sexp(cx: &mut Cx, lang: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let ev = rho.bind(cx);
        let env = if ev == cx.global_env() {
            None
        } else {
            match ev.sexptype() {
                NILSXP => None,
                ENVSXP => Some(rho),
                VECSXP | LISTSXP => Some(list_env(cx, s, rho)?),
                _ => return Err(cx.error("invalid environment specified")),
            }
        };
        substitute_sexp_inner(cx, lang, env, out)
    })
}

/// Validate a looked-up substitution binding for `sym`: `R_UnboundValue` leaves
/// `sym` unsubstituted (matching GNU R's `substituteList`), while misplaced
/// `...` bindings raise GNU R's context error.
fn check_found<'s>(cx: &mut Cx, dots: Sexp, sym: Sexp, r: Root<'s>) -> RResult<Option<Root<'s>>> {
    let v = r.bind(cx);
    if v == cx.unbound() {
        return Ok(None);
    }
    if v.sexptype() == DOTSXP && sym != dots {
        return Err(cx.error("'...' used in an incorrect context"));
    }
    if sym == dots && !matches!(v.sexptype(), DOTSXP | NILSXP) && v != cx.missing_arg() {
        return Err(cx.error("'...' used in an incorrect context"));
    }
    Ok(Some(r))
}

/// Direct O(N log U) scan of a pairlist for `substitute(expr, pairlist)` without
/// allocating an environment; first match for a duplicate tag wins.
/// Requires `syms` to be sorted by `Sexp::addr` when `syms.len() > SMALL_SUBSTITUTE_SYMS`.
#[cold]
#[inline(never)]
fn substitute_find_pairlist<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    pl: Root<'_>,
    syms: &[Sexp],
    dots: Sexp,
    found: &mut Vec<(Sexp, Option<Root<'s>>)>,
) -> RResult<()> {
    let matched: Vec<Option<Root<'s>>> = {
        let mut vals: Vec<Option<Ref<'_>>> = vec![None; syms.len()];
        if !syms.is_empty() {
            let mut remaining = syms.len();
            let mut c = pl.bind(cx).as_cons();
            while let Some(cell) = c {
                let tag = cell.tag();
                if tag.sexptype() == SYMSXP {
                    let ts = tag.sexp();
                    let idx = if syms.len() <= SMALL_SUBSTITUTE_SYMS {
                        syms.iter().position(|&k| k == ts)
                    } else {
                        syms.binary_search_by_key(&ts.addr(), |k| k.addr()).ok()
                    };
                    if let Some(idx) = idx
                        && vals[idx].is_none()
                    {
                        vals[idx] = Some(cell.car());
                        remaining -= 1;
                        if remaining == 0 {
                            break;
                        }
                    }
                }
                c = cell.cdr().as_cons();
            }
        }
        vals.into_iter().map(|opt| opt.map(|r| s.root(cx, r))).collect()
    };
    for (&sym, r_opt) in syms.iter().zip(matched) {
        let entry = match r_opt {
            Some(r) => check_found(cx, dots, sym, r)?,
            None => None,
        };
        found.push((sym, entry));
    }
    Ok(())
}

/// Direct O(N log U) scan of a `VECSXP` + `names` for `substitute(expr, list)`
/// without allocating an environment; validates non-ASCII names left-to-right
/// like `VectorToPairList` and keeps the first match for duplicate names.
#[cold]
#[inline(never)]
fn substitute_find_list<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    list_r: Root<'_>,
    syms: &[Sexp],
    dots: Sexp,
    found: &mut Vec<(Sexp, Option<Root<'s>>)>,
) -> RResult<()> {
    let loc = cx.locale();
    let mut bad_enc: Option<String> = None;
    let matched: Vec<Option<Root<'s>>> = {
        let v = list_r.bind(cx);
        let mut vals: Vec<Option<Ref<'_>>> = vec![None; syms.len()];
        if let View::List(l) = v.view()
            && let Some(nms) = robigo_rtbuiltins::attrib::names(v).and_then(|n| n.as_vector::<Char<'_>>())
        {
            let mut names: Vec<(&[u8], usize)> = Vec::with_capacity(syms.len());
            for (idx, &sym) in syms.iter().enumerate() {
                // SAFETY: immortal symbol of this isolate.
                let sr = unsafe { Ref::from_sexp(sym, cx) }.as_sym().unwrap();
                names.push((sr.name_bytes(), idx));
            }
            if names.len() > SMALL_SUBSTITUTE_SYMS {
                names.sort_unstable_by_key(|&(k, _)| k);
            }
            let find_idx = |b: &[u8]| -> Option<usize> {
                if names.len() <= SMALL_SUBSTITUTE_SYMS {
                    names.iter().find(|&&(k, _)| k == b).map(|&(_, i)| i)
                } else {
                    names.binary_search_by_key(&b, |&(k, _)| k).ok().map(|p| names[p].1)
                }
            };
            let len = l.len().min(nms.len());
            for i in 0..len {
                let c = nms.get(i);
                let b = c.bytes();
                if b.is_empty() {
                    continue;
                }
                if c.is_ascii() {
                    if let Some(idx) = find_idx(b)
                        && vals[idx].is_none()
                    {
                        vals[idx] = Some(l.get(i));
                    }
                } else {
                    match robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), loc) {
                        Ok(nb) => {
                            if let Some(idx) = find_idx(nb.as_ref())
                                && vals[idx].is_none()
                            {
                                vals[idx] = Some(l.get(i));
                            }
                        }
                        Err(err) => {
                            bad_enc = Some(err.to_string());
                            break;
                        }
                    }
                }
            }
        }
        vals.into_iter().map(|opt| opt.map(|r| s.root(cx, r))).collect()
    };
    if let Some(msg) = bad_enc {
        return Err(cx.error(&msg));
    }
    for (&sym, r_opt) in syms.iter().zip(matched) {
        let entry = match r_opt {
            Some(r) => check_found(cx, dots, sym, r)?,
            None => None,
        };
        found.push((sym, entry));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn sort_syms_dedup(v: &mut Vec<Sexp>) {
    // Symbols are immortal (never moved by GC), so `addr()` is stable.
    v.sort_unstable_by_key(|s| s.addr());
    v.dedup();
}

fn substitute_in(cx: &mut Cx, call: Root<'_>, ac: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let a = match_formals(cx, s, call, ac, &[b"expr", b"env"])?;
        let raw_env = if a[1].bind(cx) == cx.missing_arg() { rho } else { eval_root(cx, s, a[1], rho)? };
        enum SubEnv<'s> {
            None,
            Env(Root<'s>),
            List(Root<'s>),
            Pairlist(Root<'s>),
        }
        let profiling = cx.has_frame_event_hook();
        let sub_env = {
            let ev = raw_env.bind(cx);
            if ev == cx.global_env() {
                SubEnv::None
            } else {
                match ev.sexptype() {
                    ENVSXP => SubEnv::Env(raw_env),
                    NILSXP => SubEnv::None,
                    VECSXP if !profiling => SubEnv::List(raw_env),
                    LISTSXP if !profiling => SubEnv::Pairlist(raw_env),
                    VECSXP | LISTSXP => SubEnv::Env(list_env(cx, s, raw_env)?),
                    _ => return Err(cx.error_call(Some(call), "invalid environment specified")),
                }
            }
        };
        // t = CONS(duplicate(CAR(argList)), R_NilValue)
        let o = s.out(cx);
        let expr = o.root();
        cx.duplicate(a[0], o)?;
        // Collect unique symbols referenced in `expr` (linear up to
        // `SMALL_SUBSTITUTE_SYMS`, sorted + deduped above that).
        let syms = {
            let mut v = Vec::new();
            symbols_of(cx, expr.bind(cx), &mut v);
            if v.len() > SMALL_SUBSTITUTE_SYMS {
                sort_syms_dedup(&mut v);
            }
            v
        };
        let dots = prims::state(cx).syms.dots;
        let has_env = !matches!(sub_env, SubEnv::None);
        let mut found: Vec<(Sexp, Option<Root<'_>>)> =
            if has_env { Vec::with_capacity(syms.len()) } else { Vec::new() };
        match sub_env {
            SubEnv::None => {}
            SubEnv::Env(env) => {
                for sym in syms {
                    // SAFETY: an immortal symbol.
                    let sr = s.root(cx, unsafe { Ref::from_sexp(sym, cx) });
                    if profiling {
                        cx.emit_frame_event(robigo_rtcore::FrameEvent::ExprInspect {
                            env: env.bind(cx),
                            sym: Some(sr.bind(cx)),
                            op: robigo_rtcore::ExprInspectOp::Substitute,
                        });
                    }
                    let o = s.out(cx);
                    let r = o.root();
                    cx.find_var_in_frame3(env, sr, true, o)?;
                    found.push((sym, check_found(cx, dots, sym, r)?));
                }
            }
            SubEnv::Pairlist(pl) => substitute_find_pairlist(cx, s, pl, &syms, dots, &mut found)?,
            SubEnv::List(list_r) => substitute_find_list(cx, s, list_r, &syms, dots, &mut found)?,
        }
        cx.build(out, |cx| {
            let f: Found<'_> = has_env.then(|| found.iter().map(|&(sym, r)| (sym, r.map(|r| r.bind(cx)))).collect());
            let lst = cx.cons(expr.bind(cx), cx.nil())?;
            let r = substitute_list(cx, lst, &f)?;
            Ok(r.as_cons().map_or(cx.nil(), |c| c.car()))
        })
    })
}

/// `expression(...)`: the arguments, unevaluated, as an expression vector
/// (each duplicated if referenced: they are the call's), named if any
/// argument is.
// R: builtin.c:do_expression
pub fn do_expression(
    cx: &mut Cx,
    call: Root<'_>,
    _op: Root<'_>,
    args: Option<Root<'_>>,
    _rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.scope(|cx, s| {
        let ac = match arg_call(cx, s, call, args)? {
            Some(a) => a,
            None => call,
        };
        let items: Vec<(Root<'_>, Option<Root<'_>>)> = {
            let mut v = Vec::new();
            let mut a = ac.bind(cx).as_cons().map(|c| c.cdr()).and_then(|c| c.as_cons());
            while let Some(c) = a {
                v.push((c.car(), (c.tag() != cx.nil()).then(|| c.tag())));
                a = c.cdr().as_cons();
            }
            v.into_iter().map(|(x, t)| (s.root(cx, x), t.map(|t| s.root(cx, t)))).collect()
        };
        let named = items.iter().any(|(_, t)| t.is_some());
        let mut vals = Vec::with_capacity(items.len());
        for (x, _) in &items {
            if cx.referenced(x.bind(cx)) {
                let o = s.out(cx);
                let r = o.root();
                cx.duplicate(*x, o)?;
                vals.push(r);
            } else {
                vals.push(*x);
            }
        }
        cx.build(out, |cx| {
            let mut ans = cx.alloc_expression(vals.len())?;
            for (i, v) in vals.iter().enumerate() {
                ans.set(i, v.bind(cx));
            }
            if named {
                let mut nms = cx.alloc_vector::<Char<'_>>(items.len())?;
                for (i, (_, t)) in items.iter().enumerate() {
                    nms.set(i, t.map_or(cx.blank_string(), |t| t.bind(cx).as_sym().unwrap().name(cx)));
                }
                let mut a = robigo_rtbuiltins::attrib::Attrs::new();
                a.install(robigo_rtbuiltins::attrib::Attr {
                    tag: cx.sym(robigo_rtcore::RSym::Names),
                    value: nms.finish().into(),
                });
                a.apply(cx, &mut ans)?;
            }
            Ok(ans.finish().into())
        })
    })
}
