//! Naive AST reference evaluator over `LANGSXP` (`ROBIGO_REF_EVAL=1`;
//! `docs/g3.md` §9.1, §16).
//!
//! Direct port of GNU R 4.6.2's `eval.c:eval`, `applyClosure`, and the 17
//! language specials (`if`, `while`, `for`, `repeat`, `break`, `next`,
//! `return`, `function`, `<-`, `=`, `<<-`, `{`, `.Internal`, `quote`,
//! `missing`, `&&`, `||`) without compiling expressions to VM IR or bytecode.
//! Every other special (`[`, `[[`, `$`, `switch`, `on.exit`, `substitute`,
//! `UseMethod`, `NextMethod`, `Recall`, ...) and every builtin runs through
//! `robigo-rt`'s real handlers, which call back into `eval` here.
//!
//! Activated per isolate at [`crate::install`] time when `ROBIGO_REF_EVAL=1`.

#![allow(unsafe_code)]

use crate::ops;
use crate::prims::{self, Kind, PrimDef, Special};
use robigo_heap::{Safepoint, Sexp, types::*};
use robigo_rtcore::{
    ContextId, Cx, ExitKind, FunctionContext, Left, Lgl, Out, Promargs, RResult, Ref, Root, Scope, View, ctxt,
};

// ---- entry points ---------------------------------------------------------------

/// Naive AST `eval(e, rho)` over `LANGSXP` (GNU R 4.6.2 `eval.c:eval`).
// R: eval.c:eval
#[cold]
pub fn eval(cx: &mut Cx, e: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.set_visible(true);
    // R: "this is needed even for self-evaluating objects or something like
    // 'while (TRUE) NULL' will not be interruptable"
    crate::eval::tick(cx)?;
    let t = e.bind(cx).sexptype();
    match t {
        NILSXP | LISTSXP | LGLSXP | INTSXP | REALSXP | STRSXP | CPLXSXP | RAWSXP | OBJSXP | SPECIALSXP | BUILTINSXP
        | ENVSXP | CLOSXP | VECSXP | EXTPTRSXP | WEAKREFSXP | EXPRSXP => {
            let x = e.bind(cx);
            out.set(cx, x);
            return Ok(());
        }
        _ => {}
    }
    check_env(cx, rho.bind(cx).sexp(), "eval")?;
    let depthsave = cx.eval_depth();
    cx.eval_depth_at(depthsave + 1)?;
    let bc_saved = cx.bc_deactivate();
    let r = cx.with_pp_excess(-1, |cx| {
        cx.safepoint(Safepoint::Entry)?;
        match t {
            SYMSXP => {
                // SAFETY: `e` is a rooted symbol (immortal).
                unsafe { crate::eval::symbol_value(cx, e.bind(cx).sexp(), rho, out) }
            }
            PROMSXP => crate::eval::force(cx, e, out),
            // In reference AST mode, unwrap any BCODESXP (e.g. pre-compiled
            // base-library closures) to its source expression and evaluate it
            // through the AST interpreter.
            BCODESXP => cx.scope(|cx, s| {
                let src = s.root(cx, robigo_rtbuiltins::bytecode::expr(cx, e.bind(cx)));
                eval(cx, src, rho, out)
            }),
            LANGSXP => eval_lang(cx, e, rho, out),
            DOTSXP => Err(cx.error("'...' used in an incorrect context")),
            _ => {
                let msg = format!("unimplemented type '{}' in 'eval'\n", crate::eval::type_name(t));
                Err(cx.error(&msg))
            }
        }
    });
    cx.bc_restore(bc_saved);
    cx.set_eval_depth(depthsave);
    r
}

/// The isolate's `eval_call` hook under `ROBIGO_REF_EVAL=1`.
// R: eval.c:eval (LANGSXP)
pub fn eval_call(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    eval(cx, call, rho, out)
}

/// The isolate's `force_and_call_indexed` hook under `ROBIGO_REF_EVAL=1`:
/// always forces through `apply::force_and_call` without the `X[[i]]` shortcut.
pub fn force_and_call_indexed(
    cx: &mut Cx,
    call: Root<'_>,
    rho: Root<'_>,
    _x: Root<'_>,
    _ind: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    crate::apply::force_and_call(cx, call, 1, rho, out)
}

// ---- LANGSXP dispatch -----------------------------------------------------------

/// Evaluate a `LANGSXP` call directly over the AST (`eval.c:1209-1286`).
// R: eval.c:eval (LANGSXP)
fn eval_lang(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let f = s.out(cx);
        let fr = f.root();
        // SAFETY: `call` is a rooted `LANGSXP`; its car is its head.
        let head = s.root(cx, unsafe { Ref::from_sexp(call.bind(cx).sexp().car(), cx) });
        if head.bind(cx).sexptype() == SYMSXP {
            let g = cx.global_context();
            let ecall = if g.callflag() == ctxt::CCODE { s.root(cx, g.call()) } else { call };
            cx.find_fun3(head, rho, Some(ecall), f)?;
        } else {
            eval(cx, head, rho, f)?;
        }
        cx.with_pp_excess(2, |cx| {
            // SAFETY: `fr` is rooted.
            let t = unsafe { fr.bind(cx).sexp().typ() };
            if t == SPECIALSXP || t == BUILTINSXP {
                // SAFETY: `fr` is a rooted primitive of this isolate.
                let name = unsafe { prims::def(cx, fr.bind(cx).sexp()) }.name;
                let save = cx.pp_save(-1);
                if t == SPECIALSXP {
                    crate::apply::apply_special(cx, call, fr, rho, out)?;
                } else {
                    crate::call::builtin_evallist(cx, call, fr, rho, out, false, None)?;
                }
                cx.check_stack_balance(name.as_bytes(), save);
                return Ok(());
            }
            if t == CLOSXP {
                let pargs = s.out(cx).root();
                let o = pargs.reset(cx);
                crate::dispatch::promise_call_args(cx, call, rho, o)?;
                return apply_closure(cx, call, fr, pargs, rho, None, true, out);
            }
            Err(cx.error("attempt to apply non-function"))
        })
    })
}

// ---- closures -------------------------------------------------------------------

/// Naive AST `applyClosure(call, op, arglist, rho, supplied, unpromise)`
/// (`eval.c:2292-2403`).
// R: eval.c:applyClosure, applyClosure_core, R_execClosure
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn apply_closure(
    cx: &mut Cx,
    call: Root<'_>,
    op: Root<'_>,
    arglist: Root<'_>,
    rho: Root<'_>,
    supplied: Option<&crate::dispatch::S3Vars<'_>>,
    unpromise: bool,
    out: Out<'_>,
) -> RResult<()> {
    apply_closure_in::<false>(cx, call, op, arglist, rho, supplied, unpromise, out)
}

/// [`apply_closure`] for `Exec`/`Tailcall` continuation steps
/// ([`crate::tailcall`]).
pub fn apply_closure_exec(
    cx: &mut Cx,
    call: Root<'_>,
    op: Root<'_>,
    arglist: Root<'_>,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    apply_closure_in::<true>(cx, call, op, arglist, rho, None, true, out)
}

/// [`apply_closure`] for an S3 method whose arguments are the generic
/// record's `promargs`.
// R: objects.c:dispatchMethod, applyMethod
#[cold]
pub fn apply_closure_generic(
    cx: &mut Cx,
    call: Root<'_>,
    op: Root<'_>,
    generic: ContextId,
    rho: Root<'_>,
    supplied: &crate::dispatch::S3Vars<'_>,
    out: Out<'_>,
) -> RResult<()> {
    cx.materialize_promargs(generic)?;
    cx.scope(|cx, s| {
        let pargs =
            s.root(cx, cx.context(generic).expect("robigo: generic context missing").promargs().unwrap_or(cx.nil()));
        apply_closure(cx, call, op, pargs, rho, Some(supplied), false, out)
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_closure_in<const EXEC: bool>(
    cx: &mut Cx,
    call: Root<'_>,
    op: Root<'_>,
    arglist: Root<'_>,
    rho: Root<'_>,
    supplied: Option<&crate::dispatch::S3Vars<'_>>,
    unpromise: bool,
    out: Out<'_>,
) -> RResult<()> {
    check_env_call(cx, rho.bind(cx).sexp(), call, "applyClosure")?;
    cx.note_effect();
    cx.safepoint(Safepoint::Entry)?;
    let res = out.root();
    cx.scope(|cx, s| {
        let newrho = crate::args::make_ref_closure_env(cx, s, call, op, arglist, supplied)?;
        let g = cx.global_context();
        let sysparent = if g.callflag() == ctxt::GENERIC { s.root(cx, g.sysparent()) } else { rho };
        let spec = FunctionContext {
            callflag: ctxt::RETURN,
            call,
            cloenv: newrho,
            sysparent,
            callfun: op,
            promargs: Promargs::Filled(arglist),
        };
        let mut on_exit = |cx: &mut Cx, expr: Root<'_>, env: Root<'_>| -> RResult<()> {
            cx.scope(|cx, s| {
                let o = s.out(cx);
                eval(cx, expr, env, o)
            })
        };
        let r = cx.function_context(&spec, out, &mut on_exit, |cx, _id, out| {
            cx.scope(|cx, s2| {
                // SAFETY: `op` is a rooted CLOSXP; its cdr is BODY(op).
                let body = s2.root(cx, unsafe { Ref::from_sexp(op.bind(cx).sexp().cdr(), cx) });
                if body.bind(cx).sexptype() == BCODESXP {
                    let src = s2.root(cx, robigo_rtbuiltins::bytecode::expr(cx, body.bind(cx)));
                    eval(cx, src, newrho, out)
                } else {
                    eval(cx, body, newrho, out)
                }
            })
        });
        if let Err(e) = r {
            if cx.exit_info(&e).kind == ExitKind::Exec {
                return crate::tailcall::landed::<EXEC>(cx, e, newrho, unpromise.then_some(arglist), res, None);
            }
            cx.end_call(newrho, false);
            return Err(e);
        }
        // R: eval.c:applyClosure_core (ADJUST_ENVIR_REFCNTS)
        let nil = cx.nil().sexp();
        // SAFETY: `call` is rooted.
        let is_getter_call = unsafe {
            let c = call.bind(cx).sexp();
            let tmp = prims::state(cx).syms.tmpval;
            c.cdr() != nil && c.cdr().car() == tmp && !crate::args::is_replace_symbol(c.car())
        };
        cx.cleanup_envir(newrho, Some(res));
        if is_getter_call && cx.referenced(res.bind(cx)) {
            let v = s.root(cx, res.bind(cx));
            let o = res.reset(cx);
            if let Err(e) = cx.shallow_duplicate(v, o) {
                cx.end_call(newrho, false);
                return Err(e);
            }
        }
        cx.end_call(newrho, true);
        if unpromise {
            cx.unpromise_args(arglist);
        }
        Ok(())
    })
}

// ---- language specials ----------------------------------------------------------

/// Evaluate one of the 17 language specials (`prims::Special`) directly over
/// `LANGSXP` without compiling to VM IR.
#[cold]
#[allow(clippy::too_many_arguments)]
pub fn run_special(
    cx: &mut Cx,
    call: Root<'_>,
    args_opt: Option<Root<'_>>,
    op: Root<'_>,
    sp: Special,
    def: PrimDef,
    rho: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let flag = def.print();
    cx.note_effect();
    cx.set_visible(flag != 1);
    cx.scope(|cx, s| {
        let args = match args_opt {
            Some(a) => a,
            None => {
                // SAFETY: `call` is rooted; its cdr is its argument pairlist.
                s.root(cx, unsafe { Ref::from_sexp(call.bind(cx).sexp().cdr(), cx) })
            }
        };
        match sp {
            Special::If => do_if(cx, call, args, rho, out)?,
            Special::Brace => do_begin(cx, call, args, rho, out)?,
            Special::While => do_while(cx, call, args, rho, out)?,
            Special::Repeat => do_repeat(cx, call, args, rho, out)?,
            Special::For => do_for(cx, call, args, rho, out)?,
            Special::Break => do_break(cx, call, args, rho, ctxt::BREAK, "break")?,
            Special::Next => do_break(cx, call, args, rho, ctxt::NEXT, "next")?,
            Special::Return => do_return(cx, call, args, rho)?,
            Special::Function => do_function(cx, args, rho, out)?,
            Special::Assign => do_set(cx, call, args, rho, 1, out)?,
            Special::Assign2 => do_set(cx, call, args, rho, 2, out)?,
            Special::AssignEq => do_set(cx, call, args, rho, 3, out)?,
            Special::Quote => do_quote(cx, call, args, out)?,
            Special::AndAnd => do_logic2(cx, call, args, rho, 1, out)?,
            Special::OrOr => do_logic2(cx, call, args, rho, 2, out)?,
            Special::Missing => do_missing(cx, call, args, rho, out)?,
            Special::Internal => do_internal(cx, call, op, args, rho, out)?,
        }
        Ok(())
    })?;
    if flag < 2 {
        cx.set_visible(flag != 1);
    }
    Ok(())
}

/// `do_if` (eval.c:2695).
// R: eval.c:do_if
fn do_if(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let (cond_expr, then_expr, else_expr) = {
            let c1 = args.bind(cx).as_cons();
            let cond = c1.map_or(cx.nil(), |c| c.car());
            let c2 = c1.and_then(|c| c.cdr().as_cons());
            let then_e = c2.map_or(cx.nil(), |c| c.car());
            let c3 = c2.and_then(|c| c.cdr().as_cons());
            let else_e = c3.map(|c| c.car());
            (s.root(cx, cond), s.root(cx, then_e), else_e.map(|e| s.root(cx, e)))
        };
        let cond_val = s.capture(cx, |cx, o| eval(cx, cond_expr, rho, o))?;
        if as_logical_no_na(cx, cond_val, call)? {
            eval(cx, then_expr, rho, out)
        } else if let Some(else_e) = else_expr {
            eval(cx, else_e, rho, out)
        } else {
            cx.set_visible(false);
            out.set(cx, cx.nil());
            Ok(())
        }
    })
}

/// `do_begin` (`{`, eval.c:2978).
// R: eval.c:do_begin
fn do_begin(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.bind(cx).sexptype() == NILSXP {
        out.set(cx, cx.nil());
        return Ok(());
    }
    let res = out.root();
    cx.scope(|cx, s| {
        let srcrefs_opt = robigo_rtbuiltins::attrib::get_value(call.bind(cx), b"srcref")
            .filter(|r| r.sexptype() == VECSXP)
            .map(|r| s.root(cx, r));
        let saved_srcref = srcrefs_opt.map(|_| s.root(cx, cx.srcref()));
        let cur = s.root(cx, args.bind(cx));
        let expr = s.root(cx, cx.nil());
        let mut idx: usize = 1;
        let r = (|| -> RResult<()> {
            while let Some(c) = cur.bind(cx).as_cons() {
                let (e, next) = (c.car().sexp(), c.cdr().sexp());
                // SAFETY: `e` and `next` are live parts of the rooted `cur`;
                // `reset`/`set` do not collect.
                unsafe {
                    expr.reset(cx).set(cx, Ref::from_sexp(e, cx));
                    cur.reset(cx).set(cx, Ref::from_sexp(next, cx));
                }
                if let Some(srcrefs) = srcrefs_opt {
                    let sref = srcrefs
                        .bind(cx)
                        .as_vector::<Ref<'_>>()
                        .and_then(|v| (idx < v.len()).then(|| v.get(idx)))
                        .unwrap_or_else(|| cx.nil());
                    cx.set_srcref(sref);
                    if sref.sexptype() != NILSXP && cx.ext::<crate::dap::DebugSession>().is_some() {
                        crate::dap::on_vm_statement(cx, 0, idx)?;
                    }
                }
                idx += 1;
                let o = res.reset(cx);
                eval(cx, expr, rho, o)?;
            }
            Ok(())
        })();
        if let Some(prev) = saved_srcref {
            cx.set_srcref(prev.bind(cx));
        }
        r
    })
}

/// `do_while` (eval.c:2888).
// R: eval.c:do_while
fn do_while(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = args.bind(cx).len().unwrap_or(0);
    prims::check_arity(cx, call, n, "while", 2, false)?;
    cx.scope(|cx, s| {
        let (cond_expr, body_expr) = {
            let c1 = args.bind(cx).as_cons().unwrap();
            let c2 = c1.cdr().as_cons().unwrap();
            (s.root(cx, c1.car()), s.root(cx, c2.car()))
        };
        let nil = s.root(cx, cx.nil());
        let base = s.root(cx, cx.base_env());
        loop {
            let step = cx.with_context(ctxt::LOOP, nil, rho, base, None, |cx, _id| {
                loop {
                    cx.safepoint(Safepoint::Loop)?;
                    let ok = cx.scope(|cx, s2| {
                        let v = s2.capture(cx, |cx, o| eval(cx, cond_expr, rho, o))?;
                        as_logical_no_na(cx, v, call)
                    })?;
                    if !ok {
                        return Ok(());
                    }
                    cx.scope(|cx, s2| {
                        let o = s2.out(cx);
                        eval(cx, body_expr, rho, o)
                    })?;
                }
            });
            match step {
                Ok(()) => break,
                Err(Left::Landed(info)) if info.mask == ctxt::NEXT => continue,
                Err(Left::Landed(_)) => break,
                Err(Left::Exit(e)) => return Err(e),
            }
        }
        out.set(cx, cx.nil());
        Ok(())
    })
}

/// `do_repeat` (eval.c:2935).
// R: eval.c:do_repeat
fn do_repeat(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = args.bind(cx).len().unwrap_or(0);
    prims::check_arity(cx, call, n, "repeat", 1, false)?;
    cx.scope(|cx, s| {
        let body_expr = s.root(cx, args.bind(cx).as_cons().unwrap().car());
        let nil = s.root(cx, cx.nil());
        let base = s.root(cx, cx.base_env());
        loop {
            let step = cx.with_context(ctxt::LOOP, nil, rho, base, None, |cx, _id| {
                loop {
                    cx.safepoint(Safepoint::Loop)?;
                    cx.scope(|cx, s2| {
                        let o = s2.out(cx);
                        eval(cx, body_expr, rho, o)
                    })?;
                }
            });
            match step {
                Ok(()) => break,
                Err(Left::Landed(info)) if info.mask == ctxt::NEXT => continue,
                Err(Left::Landed(_)) => break,
                Err(Left::Exit(e)) => return Err(e),
            }
        }
        out.set(cx, cx.nil());
        Ok(())
    })
}

/// Drop guard that releases the sequence link count (`DECREMENT_LINKS(val)`)
/// on every exit from `do_for`.
struct ForSeqGuard<'a>(Root<'a>);

impl Drop for ForSeqGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a rooted value-stack slot holding `val`, live
        // while the guard's scope is active; `decref` does not collect.
        unsafe {
            let slot = &*self.0.as_ptr();
            if let Some(x) = slot.as_object() {
                x.decref();
            }
        }
    }
}

/// `do_for` (eval.c:2751).
// R: eval.c:do_for
fn do_for(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    let nargs = args.bind(cx).len().unwrap_or(0);
    prims::check_arity(cx, call, nargs, "for", 3, false)?;
    cx.scope(|cx, s| {
        let (sym, val_expr, body_expr) = {
            let c1 = args.bind(cx).as_cons().unwrap();
            let c2 = c1.cdr().as_cons().unwrap();
            let c3 = c2.cdr().as_cons().unwrap();
            (s.root(cx, c1.car()), s.root(cx, c2.car()), s.root(cx, c3.car()))
        };
        if sym.bind(cx).sexptype() != SYMSXP {
            return Err(cx.error_call(Some(call), "non-symbol loop variable"));
        }
        let val = s.capture(cx, |cx, o| eval(cx, val_expr, rho, o))?;
        if crate::vm::inherits(cx, val.bind(cx), b"factor") {
            let coerced = s.capture(cx, |cx, o| {
                let mut err: Option<String> = None;
                cx.build(o, |cx| match robigo_rtbuiltins::coerce::vector::as_character_factor(cx, val.bind(cx))? {
                    Ok(v) => Ok(v),
                    Err(msg) => {
                        err = Some(msg);
                        Ok(cx.nil())
                    }
                })?;
                if let Some(msg) = err {
                    return Err(cx.error(&msg));
                }
                Ok(())
            })?;
            val.replace_from(cx, coerced);
        }
        let val_type = val.bind(cx).sexptype();
        // R: eval.c:2793-2800 — defineVar(sym, NULL, rho) BEFORE rejecting
        // unsupported sequence types (including empty environments like new.env()).
        let nil = s.root(cx, cx.nil());
        cx.define_var(sym, nil, rho)?;
        let n = match val_type {
            NILSXP => 0usize,
            LISTSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP | EXPRSXP => {
                robigo_rtbuiltins::builtin::length_mut(cx, val)?.unwrap_or(0)
            }
            _ => return Err(cx.error_call(Some(call), "invalid for() loop sequence")),
        };
        // R: INCREMENT_LINKS(val)
        // SAFETY: `val` is rooted in `s`, which outlives `_seq_guard`.
        unsafe {
            crate::links::increment_links(val.bind(cx).sexp());
        }
        let _seq_guard = ForSeqGuard(val);
        let list_cur = s.root(cx, val.bind(cx));
        let base = s.root(cx, cx.base_env());
        let mut i = 0usize;
        while i < n {
            let step = cx.with_context(ctxt::LOOP, nil, rho, base, None, |cx, _id| {
                while i < n {
                    cx.safepoint(Safepoint::Loop)?;
                    cx.scope(|cx, s2| {
                        let elem = for_element(cx, s2, val, list_cur, val_type, i, call)?;
                        cx.define_var(sym, elem, rho)?;
                        let o = s2.out(cx);
                        eval(cx, body_expr, rho, o)
                    })?;
                    i += 1;
                }
                Ok(())
            });
            match step {
                Ok(()) => break,
                Err(Left::Landed(info)) if info.mask == ctxt::NEXT => {
                    i += 1;
                    continue;
                }
                Err(Left::Landed(_)) => break,
                Err(Left::Exit(e)) => return Err(e),
            }
        }
        out.set(cx, cx.nil());
        Ok(())
    })
}

/// Extract element `i` of `for` sequence `val` (advancing `list_cur` for
/// `LISTSXP`).
fn for_element<'s>(
    cx: &mut Cx,
    s: Scope<'s>,
    val: Root<'_>,
    list_cur: Root<'_>,
    val_type: u8,
    i: usize,
    call: Root<'_>,
) -> RResult<Root<'s>> {
    if val.bind(cx).needs_rooted_altrep() {
        return Err(cx.error("robigo: package ALTREP element access in ref_eval is not implemented yet"));
    }
    match val_type {
        VECSXP | EXPRSXP => {
            let x = match val.bind(cx).view() {
                View::List(v) => v.get(i),
                View::Expr(v) => v.get(i),
                _ => unreachable!("robigo: checked VECSXP/EXPRSXP"),
            };
            // R: eval.c:do_for: ENSURE_NAMEDMAX is a no-op under REFCNT (#1118).
            Ok(s.root(cx, x))
        }
        LISTSXP => {
            let c = list_cur.bind(cx).as_cons().expect("robigo: LISTSXP ended early");
            let elem = s.root(cx, c.car());
            let next = s.root(cx, c.cdr());
            list_cur.replace_from(cx, next);
            Ok(elem)
        }
        LGLSXP => s.capture(cx, |cx, o| {
            let v = match val.bind(cx).view() {
                View::Lgl(v) => v.get(i),
                _ => unreachable!("robigo: checked LGLSXP"),
            };
            cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))
        }),
        INTSXP => s.capture(cx, |cx, o| {
            let v = match val.bind(cx).view() {
                View::Int(v) => v.get(i),
                _ => unreachable!("robigo: checked INTSXP"),
            };
            cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))
        }),
        REALSXP => s.capture(cx, |cx, o| {
            let v = match val.bind(cx).view() {
                View::Real(v) => v.get(i),
                _ => unreachable!("robigo: checked REALSXP"),
            };
            cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))
        }),
        CPLXSXP => s.capture(cx, |cx, o| {
            let v = match val.bind(cx).view() {
                View::Cplx(v) => v.get(i),
                _ => unreachable!("robigo: checked CPLXSXP"),
            };
            cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))
        }),
        STRSXP => s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let ch = match val.bind(cx).view() {
                    View::Str(v) => v.get(i),
                    _ => unreachable!("robigo: checked STRSXP"),
                };
                let mut vec = cx.alloc_vector::<robigo_rtcore::Char<'_>>(1)?;
                vec.set(0, ch);
                Ok(vec.finish().into())
            })
        }),
        RAWSXP => s.capture(cx, |cx, o| {
            let v = match val.bind(cx).view() {
                View::Raw(v) => v.get(i),
                _ => unreachable!("robigo: checked RAWSXP"),
            };
            cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))
        }),
        _ => Err(cx.error_call(Some(call), "invalid for() loop sequence")),
    }
}

/// `do_break` (`break` and `next`, eval.c:2965).
// R: eval.c:do_break
fn do_break(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>, mask: i32, name: &str) -> RResult<()> {
    let n = args.bind(cx).len().unwrap_or(0);
    prims::check_arity(cx, call, n, name, 0, false)?;
    Err(cx.find_context(mask, rho, None))
}

/// `do_return` (eval.c:3003).
// R: eval.c:do_return
fn do_return(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let v = match args.bind(cx).as_cons() {
            None => s.root(cx, cx.nil()),
            Some(c) if c.cdr().sexptype() == NILSXP => {
                let expr = s.root(cx, c.car());
                s.capture(cx, |cx, o| eval(cx, expr, rho, o))?
            }
            Some(_) => return Err(cx.error_call(Some(call), "multi-argument returns are not permitted")),
        };
        Err(cx.find_context(ctxt::BROWSER | ctxt::FUNCTION, rho, Some(v)))
    })
}

/// `do_function` (eval.c:3133).
// R: eval.c:do_function
fn do_function(cx: &mut Cx, args: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = args.bind(cx).len().unwrap_or(0);
    if n < 2 {
        return Err(cx.error("incorrect number of arguments to \"function\""));
    }
    cx.scope(|cx, s| {
        let (formals, body, srcref) = {
            let c1 = args.bind(cx).as_cons().unwrap();
            let c2 = c1.cdr().as_cons().unwrap();
            let sr = c2.cdr().as_cons().map_or(cx.nil(), |c| c.car());
            (s.root(cx, c1.car()), s.root(cx, c2.car()), s.root(cx, sr))
        };
        // R: eval.c:CheckFormals(CAR(args), "function")
        // SAFETY: `formals` is rooted.
        if !unsafe { crate::compile::check_formals(formals.bind(cx).sexp(), cx.nil().sexp()) } {
            return Err(cx.error("invalid formal argument list for \"function\""));
        }
        if matches!(body.bind(cx).sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP | DOTSXP | ANYSXP) {
            return Err(cx.error("invalid body argument for 'function'"));
        }
        let clo = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                // SAFETY: rooted formals, body, and environment; nothing
                // collects inside `cx.build`.
                let x = unsafe {
                    cx.alloc_node_raw(CLOSXP, formals.bind(cx).sexp(), body.bind(cx).sexp(), rho.bind(cx).sexp())?
                };
                // SAFETY: fresh closure of this heap.
                Ok(unsafe { Ref::from_sexp(x, cx) })
            })
        })?;
        if srcref.bind(cx).sexptype() != NILSXP {
            cx.retry_alloc(|cx| {
                let sym = prims::state(cx).syms.srcref;
                // SAFETY: `clo` and `srcref` are rooted, `sym` is immortal,
                // and `clo` is fresh with no attributes.
                unsafe {
                    let cell = cx.alloc_node_raw(LISTSXP, srcref.bind(cx).sexp(), cx.nil().sexp(), sym)?;
                    clo.bind(cx).sexp().set_attrib(cell);
                }
                Ok(())
            })?;
        }
        out.set(cx, clo.bind(cx));
        Ok(())
    })
}

/// `do_set` (`<-` = 1, `<<-` = 2, `=` = 3; eval.c:3565).
// R: eval.c:do_set
fn do_set(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>, code: u16, out: Out<'_>) -> RResult<()> {
    let n = args.bind(cx).len().unwrap_or(0);
    if n != 2 {
        let asym = match code {
            1 => "<-",
            2 => "<<-",
            _ => "=",
        };
        return Err(cx.error(&format!("incorrect number of arguments to \"{asym}\"")));
    }
    cx.scope(|cx, s| {
        let (lhs, rhs_expr) = {
            let c1 = args.bind(cx).as_cons().unwrap();
            let c2 = c1.cdr().as_cons().unwrap();
            (s.root(cx, c1.car()), s.root(cx, c2.car()))
        };
        let lhs_sym = match lhs.bind(cx).sexptype() {
            STRSXP => {
                if lhs.bind(cx).len().unwrap_or(0) == 0 {
                    return Err(cx.error("'Rf_installTrChar' must be called on a CHARSXP, but got 'NULL'"));
                }
                robigo_rtbuiltins::text::install_tr_char(cx, s, lhs, 0)?
            }
            SYMSXP => lhs,
            LANGSXP => {
                let saverhs = s.capture(cx, |cx, o| eval(cx, rhs_expr, rho, o))?;
                let old = crate::links::commit(cx);
                let r = crate::assign::applydefine_body(cx, s, call, rho, saverhs, code);
                crate::links::release(cx, old);
                r?;
                cx.set_visible(false);
                out.set(cx, saverhs.bind(cx));
                return Ok(());
            }
            _ => return Err(cx.error_call(Some(call), "invalid (do_set) left-hand side to assignment")),
        };
        let rhs = s.capture(cx, |cx, o| eval(cx, rhs_expr, rho, o))?;
        if code == 2 {
            let en = crate::assign::enclos(cx, s, rho);
            cx.set_var(lhs_sym, rhs, en)?;
        } else {
            cx.define_var(lhs_sym, rhs, rho)?;
        }
        cx.set_visible(false);
        out.set(cx, rhs.bind(cx));
        Ok(())
    })
}

/// `do_quote` (coerce.c:2930).
// R: coerce.c:do_quote
fn do_quote(cx: &mut Cx, call: Root<'_>, args: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = args.bind(cx).len().unwrap_or(0);
    prims::check_arity(cx, call, n, "quote", 1, false)?;
    check1arg_cell(cx, args, call, "expr")?;
    cx.scope(|cx, s| {
        let val = s.root(cx, args.bind(cx).as_cons().unwrap().car());
        cx.mark_not_mutable(val);
        out.set(cx, val.bind(cx));
        Ok(())
    })
}

/// `do_logic2` (`&&` = 1, `||` = 2; logic.c:269).
// R: logic.c:do_logic2
fn do_logic2(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>, op: u16, out: Out<'_>) -> RResult<()> {
    let n = args.bind(cx).len().unwrap_or(0);
    let opname = if op == 1 { "&&" } else { "||" };
    if n != 2 {
        return Err(cx.error(&format!("'{opname}' operator requires 2 arguments")));
    }
    cx.scope(|cx, s| {
        let (e1, e2) = {
            let c1 = args.bind(cx).as_cons().unwrap();
            let c2 = c1.cdr().as_cons().unwrap();
            (s.root(cx, c1.car()), s.root(cx, c2.car()))
        };
        let s1 = s.capture(cx, |cx, o| eval(cx, e1, rho, o))?;
        let x1 = logic2_operand(cx, s1, call, opname, true)?;
        let ans = if op == 1 {
            // &&
            if x1 == 0 {
                0
            } else {
                let s2 = s.capture(cx, |cx, o| eval(cx, e2, rho, o))?;
                let x2 = logic2_operand(cx, s2, call, opname, false)?;
                if x2 == 0 {
                    0
                } else if x1 == ops::NA_LOGICAL || x2 == ops::NA_LOGICAL {
                    ops::NA_LOGICAL
                } else {
                    1
                }
            }
        } else {
            // ||
            if x1 == 1 {
                1
            } else {
                let s2 = s.capture(cx, |cx, o| eval(cx, e2, rho, o))?;
                let x2 = logic2_operand(cx, s2, call, opname, false)?;
                if x2 == 1 {
                    1
                } else if x1 == ops::NA_LOGICAL || x2 == ops::NA_LOGICAL {
                    ops::NA_LOGICAL
                } else {
                    0
                }
            }
        };
        cx.build(out, |cx| Ok(cx.alloc_copy(&[Lgl(ans)])?.finish().into()))
    })
}

/// `do_missing` (envir.c:2782).
// R: envir.c:do_missing
fn do_missing(cx: &mut Cx, call: Root<'_>, args: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = args.bind(cx).len().unwrap_or(0);
    prims::check_arity(cx, call, n, "missing", 1, false)?;
    check1arg_cell(cx, args, call, "x")?;
    cx.scope(|cx, s| {
        let arg = s.root(cx, args.bind(cx).as_cons().unwrap().car());
        let sym = if arg.bind(cx).sexptype() == STRSXP && arg.bind(cx).len() == Some(1) {
            robigo_rtbuiltins::text::install_tr_char(cx, s, arg, 0)?
        } else {
            arg
        };
        if sym.bind(cx).sexptype() != SYMSXP {
            return Err(cx.error_call(Some(call), "invalid use of 'missing'"));
        }
        // SAFETY: `sym` is a rooted symbol and `rho` is a rooted environment.
        let m = unsafe { crate::missing::r_missing_in(cx, rho.bind(cx).sexp(), sym.bind(cx).sexp()) }?;
        cx.build(out, |cx| Ok(cx.alloc_copy(&[Lgl(m as i32)])?.finish().into()))
    })
}

/// `do_internal` (names.c:1370).
// R: names.c:do_internal
fn do_internal(cx: &mut Cx, call: Root<'_>, _op: Root<'_>, args: Root<'_>, rho: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = args.bind(cx).len().unwrap_or(0);
    prims::check_arity(cx, call, n, ".Internal", 1, false)?;
    cx.scope(|cx, s| {
        let inner = s.root(cx, args.bind(cx).as_cons().unwrap().car());
        let it = inner.bind(cx).sexptype();
        if it != LANGSXP && it != LISTSXP {
            return Err(cx.error_call(Some(call), "invalid .Internal() argument"));
        }
        let fun = s.root(cx, inner.bind(cx).as_cons().unwrap().car());
        let Some(fsym) = fun.bind(cx).as_sym() else {
            return Err(cx.error_call(Some(call), "invalid .Internal() argument"));
        };
        let internal_op = s.root(cx, cx.internal(fsym));
        if internal_op.bind(cx).sexptype() == NILSXP {
            let name = String::from_utf8_lossy(fun.bind(cx).as_sym().unwrap().name_bytes()).into_owned();
            let msg = cx.tr_r_fmt("there is no .Internal function '%s'", &[name.as_bytes()]);
            return Err(cx.error_call_bytes(Some(call), &msg));
        }
        let op_type = internal_op.bind(cx).sexptype();
        // SAFETY: `internal_op` is a rooted primitive of this isolate.
        let def = *unsafe { prims::def(cx, internal_op.bind(cx).sexp()) };
        let save = cx.pp_save(0);
        if op_type == BUILTINSXP {
            crate::call::internal_evallist(cx, call, internal_op, rho, out)?;
        } else {
            // SPECIALSXP `.Internal` (e.g. `lapply`, `vapply`, `cbind`, `rbind`,
            // `Recall`, `NextMethod`, `withVisible`).
            cx.with_pp_excess(1, |cx| {
                let flag = def.print();
                cx.set_visible(true);
                match def.kind {
                    Kind::Fn(f) => {
                        cx.note_effect();
                        cx.set_visible(flag != 1);
                        f(cx, inner, internal_op, None, rho, out)?;
                        if flag < 2 {
                            cx.set_visible(flag != 1);
                        }
                        Ok(())
                    }
                    Kind::Builtin(f, _) => cx.scope(|cx, s2| {
                        let (vals, names) = {
                            let c = inner.bind(cx);
                            let (mut vals, mut names) = (Vec::new(), Vec::new());
                            let mut a = c.as_cons().and_then(|c| c.cdr().as_cons());
                            while let Some(cell) = a {
                                vals.push(cell.car());
                                names.push(cell.tag().as_sym());
                                a = cell.cdr().as_cons();
                            }
                            (vals, names)
                        };
                        let named = names.iter().any(Option::is_some);
                        let iargs = s2.args(cx, &vals, named.then_some(&names[..]));
                        crate::call::check_internal_arity(cx, &def, iargs.len())?;
                        cx.note_effect();
                        if flag < 2 {
                            cx.set_visible(flag != 1);
                        }
                        f(cx, inner, iargs, rho, out)?;
                        if flag < 2 {
                            cx.set_visible(flag != 1);
                        }
                        Ok(())
                    }),
                    Kind::Special(sp) => run_special(cx, inner, None, internal_op, sp, def, rho, out),
                }
            })?;
        }
        cx.check_stack_balance(def.name.as_bytes(), save);
        Ok(())
    })
}

// ---- small helpers --------------------------------------------------------------

fn check_env(cx: &mut Cx, rho: Sexp, who: &str) -> RResult<()> {
    // SAFETY: `rho` is rooted by caller.
    let t = unsafe { rho.typ() };
    if t == ENVSXP {
        return Ok(());
    }
    let msg = format!("'rho' must be an environment not {}: detected in C-level {who}", crate::eval::type_name(t));
    Err(cx.error(&msg))
}

fn check_env_call(cx: &mut Cx, rho: Sexp, call: Root<'_>, who: &str) -> RResult<()> {
    // SAFETY: `rho` is rooted by caller.
    let t = unsafe { rho.typ() };
    if t == ENVSXP {
        return Ok(());
    }
    let msg = format!("'rho' must be an environment not {}: detected in C-level {who}", crate::eval::type_name(t));
    Err(cx.error_call(Some(call), &msg))
}

/// `asLogicalNoNA(x, call)` (eval.c:2701).
fn as_logical_no_na(cx: &mut Cx, x: Root<'_>, call: Root<'_>) -> RResult<bool> {
    let len = robigo_rtbuiltins::builtin::length_mut(cx, x)?.unwrap_or(1);
    if len > 1 {
        return Err(cx.error_call(Some(call), "the condition has length > 1"));
    }
    if len == 0 {
        return Err(cx.error_call(Some(call), "argument is of length zero"));
    }
    let r = x.bind(cx);
    if r.needs_rooted_altrep() {
        return Err(cx.error("robigo: package ALTREP element access in ref_eval is not implemented yet"));
    }
    let is_lgl = r.sexptype() == LGLSXP;
    let cond = crate::vm::as_logical(cx, r);
    if cond == ops::NA_LOGICAL {
        let msg =
            if is_lgl { "missing value where TRUE/FALSE needed" } else { "argument is not interpretable as logical" };
        return Err(cx.error_call(Some(call), msg));
    }
    Ok(cond != 0)
}

/// Type check + `asLogical2(s, 1, call)` for `&&`/`||` (logic.c:283-296).
fn logic2_operand(cx: &mut Cx, x: Root<'_>, call: Root<'_>, opname: &str, first: bool) -> RResult<i32> {
    let number = {
        let r = x.bind(cx);
        match r.sexptype() {
            INTSXP => !crate::vm::inherits(cx, r, b"factor"),
            LGLSXP | REALSXP | CPLXSXP => true,
            _ => false,
        }
    };
    if !number {
        let which = if first { 'x' } else { 'y' };
        let msg = format!("invalid '{which}' type in 'x {opname} y'");
        return Err(cx.error_call(Some(call), &msg));
    }
    let len = robigo_rtbuiltins::builtin::length_mut(cx, x)?.unwrap_or(0);
    if len < 1 {
        return Ok(ops::NA_LOGICAL);
    }
    if len > 1 {
        let msg = format!("'length = {len}' in coercion to 'logical(1)'");
        return Err(cx.error_call(Some(call), &msg));
    }
    let r = x.bind(cx);
    if r.needs_rooted_altrep() {
        return Err(cx.error("robigo: package ALTREP element access in ref_eval is not implemented yet"));
    }
    Ok(crate::vm::as_logical(cx, r))
}

/// `check1arg(args, call, formal)` on a pairlist cell (util.c:Rf_check1arg).
fn check1arg_cell(cx: &mut Cx, args: Root<'_>, call: Root<'_>, formal: &str) -> RResult<()> {
    let tag = args.bind(cx).as_cons().and_then(|c| c.tag().as_sym());
    let Some(t) = tag else { return Ok(()) };
    let b = t.name_bytes();
    if !formal.as_bytes().starts_with(b) {
        let supplied = String::from_utf8_lossy(b).into_owned();
        let msg = format!("supplied argument name '{supplied}' does not match '{formal}'");
        return Err(cx.error_call(Some(call), &msg));
    }
    if b != formal.as_bytes() && cx.warn_partial_match_args() {
        let supplied = b.to_vec();
        cx.partial_match_warning(Some(call), &supplied, formal.as_bytes())?;
    }
    Ok(())
}
