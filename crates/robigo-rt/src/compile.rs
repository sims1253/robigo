//! The compiler from LANGSXP to the IR (docs/g3.md §9.1-9.2).
//!
//! # The `Eval` profile
//!
//! GNU R's AST interpreter looks a call's function up every time it
//! evaluates the call (`findFun3`), so a user's `if` or `+` replaces base's
//! from then on. The compiler inlines a base primitive (a language special
//! as VM code, an arithmetic builtin as its scalar kernel) behind a
//! [`Op::Guard`] that checks, without running code, that the symbol still
//! names that primitive from `rho`; when it does not, the guard jumps to
//! the generic call of the same expression, which does what `eval` does.
//! Everything else is a generic call.
//!
//! Each instruction that stands for one of GNU R's `eval` calls is an
//! evaluation point (`F_TICK`, `d`): the root of the compiled expression is
//! at depth 1, and an expression evaluated by the code of a node at depth
//! `d` (a special's operand, a builtin's argument) is at `d + 1`, as
//! `eval` nests.
//!
//! The compiler runs under `&Cx`: it allocates nothing but symbols and the
//! final code object, and every object it puts in the pool is reachable
//! from the source expression, immortal, or a primitive rooted by the
//! isolate. A refused allocation is retried after a collection by
//! compiling again ([`compile`]).

#![allow(unsafe_code)]

use crate::cenv::{self, Cenv, Need};
use crate::code::{Built, FIRST_CONST};
use crate::ir::*;
use crate::prims::{self, Inline, Kind, RtState, Special};
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{Cx, RResult, Ref, Root};
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;

/// The hasher of the translator's maps ([`PosMap`]), whose keys
/// are fixed-width integers it makes itself (object addresses, positions),
/// never chosen by R code: rustc-hash's multiply-rotate, not the standard
/// library's SipHash, which was about a third of translating a closure at
/// its first call (about 180k instructions each in the rdb boot's profile).
/// Not collision-resistant, so only for keys no program supplies: a byte
/// string reaching [`std::hash::Hasher::write`] here is a debug-assertion
/// failure (strings of compiled-in names go in a [`NameSet`]).
#[derive(Default, Clone, Copy)]
pub(crate) struct PosHasher(u64);

/// The multiply of [`PosHasher`] and [`NameHasher`].
#[inline]
fn mix(h: u64, n: u64) -> u64 {
    (h ^ n).wrapping_mul(0xf135_7aea_2e62_a9c5)
}

/// `bytes` into `h`, eight at a time, then the tail (zero-padded).
#[inline]
fn mix_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        h = mix(h, u64::from_le_bytes(c.try_into().expect("an 8-byte chunk")));
    }
    let tail = chunks.remainder();
    if !tail.is_empty() {
        let mut b = [0u8; 8];
        b[..tail.len()].copy_from_slice(tail);
        h = mix(h, u64::from_le_bytes(b));
    }
    h
}

impl std::hash::Hasher for PosHasher {
    #[inline]
    fn finish(&self) -> u64 {
        // (the low bits pick the bucket: the rotate brings the multiply's
        // well-mixed high bits down, as rustc-hash 2 does)
        self.0.rotate_left(26)
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        debug_assert!(false, "robigo: a byte-string key in a PosMap (integer keys only; a NameSet for names)");
        self.0 = mix_bytes(self.0, bytes);
    }
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.0 = mix(self.0, n);
    }
    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.write_u64(n as u64);
    }
    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
    #[inline]
    fn write_u16(&mut self, n: u16) {
        self.write_u64(n as u64);
    }
    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }
}

/// A map of the translator's ([`PosHasher`]): fixed-width integer or [`Ref`] keys only.
pub(crate) type PosMap<K, V> = HashMap<K, V, BuildHasherDefault<PosHasher>>;

/// A compiled-in name (names.c's table, a builtin's `PrimDef::name`): a
/// `&'static str` of the binary, never a string a program supplies, so a
/// fast hash that is not collision-resistant serves it ([`NameSet`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Name(pub &'static str);

impl std::hash::Hash for Name {
    // (the bytes in one write, the length folded in first, not `str`'s
    // write and its 0xff terminator: one multiply fewer per name; equal
    // names hash equal, which is all a set needs)
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        h.write_usize(self.0.len());
        h.write(self.0.as_bytes());
    }
}

/// The hasher of a [`NameSet`]: [`PosHasher`]'s multiply over the name's
/// bytes, eight per multiply.
#[derive(Default, Clone, Copy)]
pub(crate) struct NameHasher(u64);

impl std::hash::Hasher for NameHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.0 = mix_bytes(self.0, bytes);
    }
    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.0 = mix(self.0, n as u64);
    }
    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.0 = mix(self.0, n as u64);
    }
}

/// A set of compiled-in names ([`Name`]) with a flag, hashed fast
/// ([`NameHasher`]): `base::stubs_for`'s defined builtins.
pub(crate) type NameSet = HashSet<(Name, bool), BuildHasherDefault<NameHasher>>;

mod bctrans;
pub(crate) mod crosscheck;
mod shape;
#[doc(hidden)]
pub use crosscheck::Verdict;

/// Run one compile attempt under `&Cx` until it succeeds: a refused
/// allocation collects and compiles again (the same request refused twice
/// is an error), a lazy binding a decision needs is forced first
/// ([`Need::Force`], with `R_Visible` kept as `R_cmpfun1` keeps it), the
/// constant folds a try asked for are evaluated and it compiles again with
/// their values ([`crate::fold`]). None when cmp.R would leave the code
/// uncompiled ([`Need::Fail`]).
fn attempt(cx: &mut Cx, mut f: impl FnMut(&Cx) -> Result<Sexp, Need>) -> RResult<Option<Sexp>> {
    let mut round = crate::fold::Round::default();
    let r = attempt_rounds(cx, &mut round, &mut f);
    round.release(cx);
    r
}

fn attempt_rounds(
    cx: &mut Cx,
    round: &mut crate::fold::Round,
    f: &mut impl FnMut(&Cx) -> Result<Sexp, Need>,
) -> RResult<Option<Sexp>> {
    let mut retried = None;
    loop {
        round.begin(cx);
        let r = f(cx);
        let reqs = crate::fold::Round::end(cx);
        match r {
            // a fold may drop the code that failed (`if (FALSE)`)
            Ok(_) | Err(Need::Fail | Need::Handoff(_)) if !reqs.is_empty() => {
                round.resolve(cx, reqs, false)?;
                retried = None;
            }
            Ok(code) => return Ok(Some(code)),
            // (a translation handles its own malformed byte code: none
            // gets here; a compile from source never is malformed; a
            // compile that is not routed meets no trigger but a read that
            // would run code, a decline as any other)
            Err(Need::Fail | Need::Handoff(_) | Need::Malformed) => return Ok(None),
            Err(Need::Force(p)) => {
                let vis = cx.visible();
                cx.scope(|cx, s| {
                    // SAFETY: the promise is reachable from a binding (or a
                    // root) and nothing collected since it was found.
                    let p = s.root(cx, unsafe { robigo_rtcore::Ref::from_sexp(p, cx) });
                    let o = s.out(cx);
                    cx.force(p, o)
                })?;
                cx.set_visible(vis);
            }
            Err(Need::Gc(e)) if retried == Some(e) => return Err(cx.refused_again(e)),
            Err(Need::Gc(e)) => {
                cx.need_gc(e)?;
                retried = Some(e);
            }
        }
    }
}

/// What a routed JIT compile ([`crate::purity`], `ROBIGO_RT_COMPILER=auto`)
/// comes to.
pub(crate) enum Routed {
    /// robigo-rt's code, from a compile in which cmp.R would have done
    /// nothing anyone can see.
    Code(Sexp),
    /// cmp.R compiles: the first trigger the compile met, before anything
    /// of it could be seen.
    Handoff(crate::purity::Reason),
}

/// [`attempt`] for a routed compile: a try that meets a trigger
/// ([`Need::Handoff`]; a decline other than the browser's, [`Need::Fail`],
/// as [`crate::purity::Reason::Stop`]) ends the compile with it, the folds
/// the try asked for before it evaluated first (one may drop the code that
/// met it, `if (FALSE)`), each under its licence ([`crate::fold::Round::
/// resolve`]: a fold not proven pure hands off). A promise a decision needs
/// ([`Need::Force`]) or findFunDef forces ([`crate::fold::Folds::
/// defer_force`]) is forced when it is a lazy-load fetch
/// ([`crate::purity::lazy_load_fetch`]) whose read runs no R code
/// ([`crate::purity::fetch_runs_code`]); any other hands off.
fn attempt_routed(cx: &mut Cx, f: impl FnMut(&Cx) -> Result<Sexp, Need>) -> RResult<Routed> {
    attempt_routed_with(cx, true, f)
}

fn attempt_routed_with(
    cx: &mut Cx,
    allow_r_code: bool,
    mut f: impl FnMut(&Cx) -> Result<Sexp, Need>,
) -> RResult<Routed> {
    let mut round = crate::fold::Round::default();
    let r = attempt_routed_rounds(cx, &mut round, allow_r_code, &mut f);
    round.release(cx);
    r
}

fn attempt_routed_rounds(
    cx: &mut Cx,
    round: &mut crate::fold::Round,
    allow_r_code: bool,
    f: &mut impl FnMut(&Cx) -> Result<Sexp, Need>,
) -> RResult<Routed> {
    use crate::purity::Reason;
    let mut retried = None;
    loop {
        round.begin(cx);
        let r = f(cx);
        let reqs = crate::fold::Round::end(cx);
        let mut forces = crate::fold::Round::end_forces(cx);
        let ok = reqs.is_empty();
        match r {
            Err(Need::Gc(_)) if !allow_r_code => return Ok(Routed::Handoff(Reason::Force)),
            Err(Need::Gc(e)) if retried == Some(e) => return Err(cx.refused_again(e)),
            Err(Need::Gc(e)) => {
                cx.need_gc(e)?;
                retried = Some(e);
                continue;
            }
            Ok(code) if ok && forces.is_empty() => return Ok(Routed::Code(code)),
            Err(Need::Handoff(why)) if ok => return Ok(Routed::Handoff(why)),
            Err(Need::Fail | Need::Malformed) if ok => return Ok(Routed::Handoff(Reason::Stop)),
            Err(Need::Force(_)) if !allow_r_code => return Ok(Routed::Handoff(Reason::Force)),
            Err(Need::Force(p)) => {
                // SAFETY: the try's promise, live: nothing allocated since.
                if unsafe { crate::purity::lazy_load_fetch(cx, prims::state(cx), p) } {
                    forces.push(p);
                } else if ok {
                    return Ok(Routed::Handoff(Reason::Force));
                }
            }
            _ => {}
        }
        // Pre-context first-call compiles (#1110) must never enter the R
        // evaluator (constant folds) or force lazy-load promises (whose
        // envhook may run R code): defer those to `check_in_call`, where the
        // callee's context exists and `R_jit_enabled` is 0.
        if !allow_r_code {
            return Ok(Routed::Handoff(Reason::Force));
        }
        retried = None;
        // SAFETY: the try's promises, live: nothing allocated since. Rooting
        // them allocates nothing.
        let forces: Vec<robigo_rtcore::Global> =
            forces.iter().map(|&p| cx.global(unsafe { robigo_rtcore::Ref::from_sexp(p, cx) })).collect();
        let why = if ok { Ok(None) } else { round.resolve(cx, reqs, true) };
        let mut res = why.map(|w| w.map(Routed::Handoff));
        for p in forces {
            if matches!(res, Ok(None)) {
                let vis = cx.visible();
                res = cx.scope(|cx, s| {
                    let p = s.root(cx, p.bind(cx));
                    // (a fetch whose read runs R code is cmp.R's to force)
                    if crate::purity::fetch_runs_code(cx, p)? {
                        return Ok(Some(Routed::Handoff(Reason::Force)));
                    }
                    let o = s.out(cx);
                    cx.force(p, o).map(|()| None)
                });
                cx.set_visible(vis);
            }
            cx.release_global(p);
        }
        if let Some(r) = res? {
            return Ok(r);
        }
    }
}

/// Compile `expr` for `profile`: a code object, or GNU R's allocation
/// error. Under `Bc` the code is a promise's compiled code made in `rho`
/// (or code `bcEval` runs there): cmp.R's decisions for that environment
/// ([`Cenv::of_promise`]); where cmp.R would not compile it, the `Eval`
/// profile's code. `expr` and `rho` are read through their roots on every
/// attempt (a collection may have moved them).
pub fn compile(cx: &mut Cx, expr: Root<'_>, rho: Root<'_>, profile: Profile) -> RResult<Sexp> {
    if profile == Profile::Bc {
        if let Some(s) = &prims::state(cx).jit_stats {
            s.promise_codes.set(s.promise_codes.get() + 1);
        }
        crate::jit::count_unrouted(cx, "promise");
        let r = attempt(cx, |cx| {
            let (e, env) = (expr.bind(cx).sexp(), rho.bind(cx).sexp());
            // SAFETY: rooted objects of `cx`'s isolate; nothing collects in
            // this interval.
            unsafe {
                let cenv = Cenv::of_promise(cx, env)?;
                let st = prims::state(cx);
                let mut c = Comp::new(cx, st, Profile::Bc, Some(cenv));
                // R: cmp.R:make.promiseContext
                c.ret_jmp = true;
                let b = c.root(e)?;
                let code = c.build(b, e, None)?;
                // the code runs in `env`'s frames: their shape's slot
                // indices, for it and the arguments compiled with it
                if env.typ() == ENVSXP && env.has_flag(robigo_heap::flags::SLOTS) {
                    let shape = env.sexp_at(robigo_heap::slots::OFF_SHAPE);
                    if shape.typ() == VECSXP {
                        crate::code::set_index_shape(cx, code, shape);
                        for &a in &c.arg_codes {
                            crate::code::set_index_shape(cx, a, shape);
                        }
                    }
                }
                Ok(code)
            }
        })?;
        if let Some(code) = r {
            return Ok(code);
        }
    }
    attempt(cx, |cx| {
        let e = expr.bind(cx).sexp();
        // SAFETY: as above.
        unsafe {
            let st = prims::state(cx);
            let mut c = Comp::new(cx, st, Profile::Eval, None);
            let b = c.root(e)?;
            Ok(c.build(b, e, None)?)
        }
    })
    .map(|c| c.expect("robigo: the Eval profile always compiles"))
}

/// Build a frame shape for closure `f` (formals plus body locals assigned by
/// `<-`, `=`, or `for`) without compiling an `Eval` code object (#1110).
/// Used when a first call defers JIT compilation to `check_in_call`, so body
/// locals still get fixed frame slots and native loop compilation can enter on
/// the first call.
///
/// # Safety
/// `f` is a live closure of `cx`'s isolate, reachable from a root.
pub(crate) unsafe fn closure_frame_shape(cx: &Cx, f: Sexp) -> Result<Sexp, robigo_heap::NeedGc> {
    // SAFETY: the caller's contract; only reads live objects and allocates the
    // resulting shape.
    unsafe {
        let st = prims::state(cx);
        let nil = cx.nil().sexp();
        let (formals, body) = (f.car(), source_body(cx, f));
        let mut locals: Vec<Sexp> = Vec::new();
        // Cap collected locals well below the 65,536-slot frame limit so
        // pathological ASTs (e.g. massive quoted/generated blocks) can never
        // make a valid first call fail on slot overflow.
        const MAX_LOCALS: usize = 4096;
        fn push_unique(locals: &mut Vec<Sexp>, sym: Sexp) {
            if locals.len() < MAX_LOCALS && !locals.contains(&sym) {
                locals.push(sym);
            }
        }
        unsafe fn push_target(cx: &Cx, locals: &mut Vec<Sexp>, x: Sexp) -> Result<(), robigo_heap::NeedGc> {
            // SAFETY: caller ensures `x` is a live object of `cx`'s isolate.
            unsafe {
                if x.typ() == SYMSXP {
                    push_unique(locals, x);
                } else if x.typ() == STRSXP && x.std_len() == 1 {
                    let s = *(x.std_data() as *const Sexp);
                    match cenv::install_tr(cx, s) {
                        Ok(Ok((sym, _))) => push_unique(locals, sym),
                        Err(Need::Gc(e)) => return Err(e),
                        Ok(Err(_)) | Err(_) => {}
                    }
                }
            }
            Ok(())
        }
        unsafe fn walk(
            cx: &Cx,
            e: Sexp,
            nil: Sexp,
            st: &RtState,
            locals: &mut Vec<Sexp>,
            depth: usize,
        ) -> Result<(), robigo_heap::NeedGc> {
            // SAFETY: caller ensures `e` is a live object of this isolate.
            unsafe {
                if depth > 256 || locals.len() >= MAX_LOCALS || e == nil || e.typ() != LANGSXP {
                    return Ok(());
                }
                let head = e.car();
                if head == st.syms.function
                    || head == st.syms.quote
                    || head == st.syms.expression
                    || head == st.syms.tilde
                {
                    return Ok(());
                }
                let args = e.cdr();
                if head == st.syms.for_ {
                    if args != nil {
                        let var = args.car();
                        if var.typ() == SYMSXP {
                            push_unique(locals, var);
                        }
                        let mut cur = args.cdr();
                        while cur != nil {
                            walk(cx, cur.car(), nil, st, locals, depth + 1)?;
                            cur = cur.cdr();
                        }
                    }
                    return Ok(());
                }
                if head == st.syms.assign || head == st.syms.assign_eq {
                    if args != nil {
                        let lhs = args.car();
                        if lhs.typ() == SYMSXP || lhs.typ() == STRSXP {
                            push_target(cx, locals, lhs)?;
                        } else if lhs.typ() == LANGSXP {
                            let mut target = lhs;
                            let mut steps = 0;
                            while target.typ() == LANGSXP && steps < 64 {
                                let t_args = target.cdr();
                                if t_args == nil {
                                    break;
                                }
                                target = t_args.car();
                                steps += 1;
                            }
                            push_target(cx, locals, target)?;
                            push_unique(locals, st.syms.tmpval);
                        }
                    }
                } else if (head == st.syms.assign_fn || head == st.syms.delayed_assign) && args != nil {
                    push_target(cx, locals, args.car())?;
                }
                let mut cur = args;
                while cur != nil {
                    walk(cx, cur.car(), nil, st, locals, depth + 1)?;
                    cur = cur.cdr();
                }
            }
            Ok(())
        }
        walk(cx, body, nil, st, &mut locals, 0)?;
        crate::code::make_shape(cx, formals, &locals)
    }
}

/// Compile closure `op`'s body for its formals under the `Eval` profile:
/// the code object carries the frame shape (the formals, then the locals
/// the body assigns).
///
/// # Safety
/// `op` roots a live closure of `cx`'s isolate.
pub unsafe fn compile_closure(cx: &mut Cx, op: Root<'_>) -> RResult<Sexp> {
    attempt(cx, |cx| {
        // SAFETY: the caller's contract; nothing collects in this interval.
        unsafe {
            let f = op.bind(cx).sexp();
            let (formals, body) = (f.car(), source_body(cx, f));
            let st = prims::state(cx);
            let mut c = Comp::new(cx, st, Profile::Eval, None);
            let b = c.root(body)?;
            Ok(c.build(b, body, Some(formals))?)
        }
    })
    .map(|c| c.expect("robigo: the Eval profile always compiles"))
}

/// The expression closure `f`'s body runs under the `Eval` profile: its
/// body, or for a BCODESXP body its first constant, the source
/// (`bytecodeExpr`): what bcEval falls back to when it does not run the
/// code (`R_disable_bytecode`, a version it does not know). The `Bc`
/// profile translates the byte code ([`translate_code`]).
///
/// # Safety
/// `f` is a live closure.
// R: eval.c:bcEval (its fallback), bytecodeExpr
unsafe fn source_body(cx: &Cx, f: Sexp) -> Sexp {
    // SAFETY: the caller's contract.
    let b = unsafe { f.cdr() };
    // SAFETY: a live object of `cx`'s heap.
    robigo_rtbuiltins::bytecode::expr(cx, unsafe { Ref::from_sexp(b, cx) }).sexp()
}

/// `cmpfun(f)` for closure `op` (rooted) under the `Bc` profile: its body
/// compiled with cmp.R's decisions for its environment as it is now.
/// None when cmp.R returns the closure uncompiled (it may call
/// `browser()`, a compiler error) and when an error ends the compile
/// (tryCmpfun's handler, [`crate::conditions::try_cmpfun`]; not around
/// a translation of GNU R's byte code, which cmp.R does not make).
// R: cmp.R:cmpfun, tryCmpfun, make.functionContext, funEnv
pub(crate) fn compile_closure_bc(cx: &mut Cx, op: Root<'_>) -> RResult<Option<Sexp>> {
    // A byte-code body's translation is kept on the BCODESXP, and every
    // closure `function` makes from it shares it, as GNU R's MKCLOSURE
    // shares the body. It depends on the byte code, its constant pool and
    // the frame shape of the formals only: the translation runs with no
    // compiler environment (`Cenv::for_translation`), so it never reads the
    // closure's environment, a binding's value, an option or the JIT state.
    // A write into the body's expression (its first constant, R_ClosureExpr
    // of every closure made from it) does not change it, as it does not
    // change GNU R's byte code; a write into the formals makes it stale (the
    // code stamps: `is_closure_code`), and other formals miss. Looked up
    // before `attempt`, kept after it: a
    // fold's retry must not find the translation of an attempt it retries.
    // SAFETY: a rooted closure; its body's 4th word is R_NilValue or a code
    // object.
    unsafe {
        let f = op.bind(cx).sexp();
        if f.cdr().typ() == BCODESXP
            && let Some(c) = crate::code::cached(cx, f.cdr().aux(), Profile::Bc)
            && crate::code::is_closure_code(cx, c, Profile::Bc, f.car())
        {
            return Ok(Some(c));
        }
    }
    // SAFETY: a rooted closure.
    if unsafe { op.bind(cx).sexp().cdr().typ() == BCODESXP } {
        // GNU R's byte code, which GNU R runs as it is: no cmp.R, no
        // tryCmpfun (an error of the translation is robigo's, and shows)
        return compile_closure_body(cx, op);
    }
    crate::conditions::try_cmpfun(cx, |cx| compile_closure_body(cx, op))
}

/// [`compile_closure_bc`] past its kept translation: `op`'s body
/// translated or compiled, then cmp.R's warnings.
fn compile_closure_body(cx: &mut Cx, op: Root<'_>) -> RResult<Option<Sexp>> {
    // SAFETY: a rooted closure.
    if unsafe { op.bind(cx).sexp().cdr().typ() != BCODESXP } {
        crate::jit::count_unrouted(cx, "closure");
    }
    // (the crosscheck's finding, made before the translation: its compile
    // from source has its own folds)
    // SAFETY: a rooted closure.
    let check = if crosscheck::enabled() && unsafe { op.bind(cx).sexp().cdr().typ() == BCODESXP } {
        let st = prims::state(cx);
        let routed = crate::purity::routes(st);
        // (before the JIT's init: a fetch whose read runs code defers a
        // closure of a top-level environment, crosscheck_run)
        // SAFETY: a rooted closure; its environment is live, and topenv
        // allocates nothing.
        let defer = st.routing_baseline.get().is_none()
            && unsafe {
                let env = Ref::from_sexp(op.bind(cx).sexp().tag(), cx);
                crate::dispatch::topenv(cx, None, env).sexp() == env.sexp()
            };
        crosscheck_run(cx, op, routed, defer)?
    } else {
        None
    };
    // (findLocals' warnings raised, and the compile made again after them)
    let mut prelude = Prelude::default();
    let code = loop {
        let code = attempt(cx, |cx| {
            let f = op.bind(cx).sexp();
            // (a retried attempt gives cmp.R's warnings again)
            prims::state(cx).compile_warnings.clear();
            // SAFETY: a rooted closure (and cache entry); nothing collects in
            // this interval.
            unsafe {
                if f.cdr().typ() == BCODESXP {
                    // V3: GNU R's byte code, translated
                    return translate_code(cx, f.cdr(), Some(f.car()), None);
                }
                let (formals, body) = (f.car(), source_body(cx, f));
                let mut cenv = Cenv::of_env(cx, f.tag())?;
                let st = prims::state(cx);
                if !function_context(cx, st, &mut cenv, formals, body, Some(&mut prelude))? {
                    return Err(Need::Fail);
                }
                let mut c = Comp::new(cx, st, Profile::Bc, Some(cenv));
                let mut b = c.root(body)?;
                c.add_unit_locals(&mut b);
                let code = c.build(b, body, Some(formals))?;
                index_codes(cx, code, &c.arg_codes, None);
                Ok(code)
            }
        });
        if matches!(code, Ok(None)) && !prelude.raised && prims::state(cx).compile_warnings.prelude() > 0 {
            cenv::raise_prelude(cx)?;
            prelude.raised = true;
            continue;
        }
        break code;
    };
    if let Some(c) = check {
        c.report();
    }
    // cmp.R's warnings, given in the compile whether it compiled or not
    // (tryCmpfun's error comes after them)
    let code = match code {
        Ok(c) => Ok(raise_compile_warnings(cx, c)?),
        e => e,
    };
    if let Ok(Some(c)) = code {
        let f = op.bind(cx).sexp();
        // SAFETY: a rooted closure and its fresh code object.
        unsafe {
            if f.cdr().typ() == BCODESXP {
                crate::code::cache_on(f.cdr(), c);
                crate::jit::count_translation(cx);
            }
        }
    }
    code
}

/// `R_cmpfun`'s compile of closure `op` (rooted; its body is not byte code)
/// after a cache miss under `ROBIGO_RT_COMPILER=auto` (the council's ruling
/// of 2026-12-01, step 3): robigo-rt's compile with cmp.R's decisions for
/// its environment as it is now ([`compile_closure_bc`]'s), routed
/// ([`crate::purity`]): its code when cmp.R would have done nothing anyone
/// can see; else the first trigger, met before anything of it could be
/// seen, and cmp.R compiles. A compile that is routed raises no warning
/// (one hands off), so it needs no tryCmpfun: an error that leaves it is
/// one cmp.R would not catch either (an exit of a lazy-load fetch).
// R: eval.c:R_cmpfun1; cmp.R:tryCmpfun, cmpfun, make.functionContext
/// `R_cmpfun`'s compile of closure `op` (rooted; its body is not byte code)
/// after a cache miss under `ROBIGO_RT_COMPILER=auto` (the council's ruling
/// of 2026-12-01, step 3): robigo-rt's compile with cmp.R's decisions for
/// its environment as it is now ([`compile_closure_bc`]'s), routed
/// ([`crate::purity`]). When `frame` is `Some`, adopts `frame`'s shape (if
/// compatible) before indexing argument codes so a deferred first call in
/// `check_in_call` runs the installed code directly with no temporary copy or
/// duplicate native loop compilation (#1110).
// R: eval.c:R_cmpfun1; cmp.R:tryCmpfun, cmpfun, make.functionContext
pub(crate) fn compile_closure_routed_in_frame(cx: &mut Cx, op: Root<'_>, frame: Option<Root<'_>>) -> RResult<Routed> {
    compile_closure_routed_inner(cx, op, true, frame)
}

/// Like [`compile_closure_routed_in_frame`], but refuses to force any promise or run
/// any constant-fold evaluation in R (`allow_r_code = false`), for pre-context
/// first-call JIT compilation (#1110).
pub(crate) fn compile_closure_routed_no_r_code(cx: &mut Cx, op: Root<'_>) -> RResult<Routed> {
    compile_closure_routed_inner(cx, op, false, None)
}

fn compile_closure_routed_inner(
    cx: &mut Cx,
    op: Root<'_>,
    allow_r_code: bool,
    frame: Option<Root<'_>>,
) -> RResult<Routed> {
    attempt_routed_with(cx, allow_r_code, |cx| {
        let f = op.bind(cx).sexp();
        let st = prims::state(cx);
        st.compile_warnings.clear();
        // SAFETY: a rooted closure whose body is not byte code; nothing
        // collects in this interval.
        unsafe {
            crate::purity::entry(cx, st)?;
            let (formals, body) = (f.car(), source_body(cx, f));
            let mut cenv = Cenv::of_env(cx, f.tag())?.routed();
            let browser = !function_context(cx, st, &mut cenv, formals, body, None)?;
            // (findLocals' warnings come first, then the decision)
            if !st.compile_warnings.is_empty() {
                return Err(Need::Handoff(crate::purity::Reason::Warning));
            }
            // (cmpfun's `return(f)`: R_cmpfun1 then collects, finalizers
            // running, and marks it NOJIT; cmp.R's to do)
            if browser {
                return Err(Need::Handoff(crate::purity::Reason::Browser));
            }
            crate::purity::srcref_dispatch(cx, st, f)?;
            // (the formals list itself, with its defaults: funEnv's
            // `names(forms)` and `c(forms, body)` dispatch on it, cmp.R:388)
            crate::purity::scan(cx, &[formals, body])?;
            let mut c = Comp::new(cx, st, Profile::Bc, Some(cenv));
            c.no_r_code = !allow_r_code;
            let mut b = c.root(body)?;
            if !st.compile_warnings.is_empty() {
                return Err(Need::Handoff(crate::purity::Reason::Warning));
            }
            c.add_unit_locals(&mut b);
            let code = c.build(b, body, Some(formals))?;
            // (the call compiling it runs in a frame made for its `Eval`
            // code: one shape object for both, when that shape holds this
            // code's symbols, so that the code's reads and its arguments'
            // take the frame's slots directly, crate::jit::check_in_call)
            let prior = f.aux();
            if crate::code::is_closure_code(cx, prior, Profile::Eval, formals) {
                crate::code::adopt_shape(cx, code, crate::code::shape(prior));
            } else if let Some(rho) = frame
                && let Some(sh) = cx.frame_shape_raw(rho.bind(cx).sexp())
            {
                crate::code::adopt_shape(cx, code, sh);
            }
            index_codes(cx, code, &c.arg_codes, None);
            Ok(code)
        }
    })
}

/// [`compile_top_loop`]'s compile under `ROBIGO_RT_COMPILER=auto`, routed
/// as [`compile_closure_routed_in_frame`] is.
// R: eval.c:R_compileExpr; cmp.R:tryCompile, compile
fn compile_loop_routed(cx: &mut Cx, call: Root<'_>, rho: Root<'_>) -> RResult<Routed> {
    attempt_routed(cx, |cx| {
        let (e, env) = (call.bind(cx).sexp(), rho.bind(cx).sexp());
        let st = prims::state(cx);
        st.compile_warnings.clear();
        // SAFETY: rooted objects; nothing collects in this interval.
        unsafe {
            crate::purity::entry(cx, st)?;
            let mut cenv = Cenv::of_env(cx, env)?.routed();
            let locals = cenv.find_locals(cx, st, &[e])?;
            if !st.compile_warnings.is_empty() {
                return Err(Need::Handoff(crate::purity::Reason::Warning));
            }
            cenv.add_top_vars(locals);
            // (compile's `mayCallBrowser(e, cntxt)`: it returns `e`, the
            // loop runs uncompiled; cmp.R's to decide)
            if cenv::may_call_browser(cx, st, &cenv, e)? {
                return Err(Need::Handoff(crate::purity::Reason::Browser));
            }
            crate::purity::scan(cx, &[e])?;
            let mut c = Comp::new(cx, st, Profile::Bc, Some(cenv));
            c.top_loop = true;
            let b = c.root(e)?;
            if !st.compile_warnings.is_empty() {
                return Err(Need::Handoff(crate::purity::Reason::Warning));
            }
            Ok(c.build(b, e, None)?)
        }
    })
}

/// The routing witness's comparison ([`crate::witness`]): cmp.R's byte
/// code `bc` (rooted, a BCODESXP: a closure's body or a loop's code)
/// translated, and the code V2 kept for the same closure or loop (`kept`,
/// rooted: the code object installed, [`crate::code::decode`]), compared
/// as the crosscheck compares ([`crosscheck::compare`]).
pub(crate) fn witness_compare(cx: &mut Cx, bc: Root<'_>, kept: Root<'_>, what: &str) -> RResult<crosscheck::Finding> {
    use crosscheck::Finding;
    let mut retried = None;
    loop {
        // SAFETY: rooted objects: byte code, and a code object; nothing
        // collects in this interval.
        let r = unsafe {
            match translate_for_check(cx, bc.bind(cx).sexp()) {
                Ok(Ok(mut t)) => {
                    // (the kept code decoded: its slot indices are 0)
                    for i in &mut t.built.ins {
                        if matches!(i.op, Op::GetVar | Op::SetVar | Op::GetFun) {
                            i.f = 0;
                        }
                    }
                    let k = crate::code::decode(kept.bind(cx).sexp());
                    crosscheck::compare(cx, what, &t, &k)
                }
                Ok(Err((verdict, why))) => Ok(Finding::new(verdict, format!("{}: {what}: {why}", kind_word(verdict)))),
                Err(e) => Err(e),
            }
        };
        match r {
            Ok(f) => return Ok(f),
            Err(Need::Gc(e)) if retried == Some(e) => return Err(cx.refused_again(e)),
            Err(Need::Gc(e)) => {
                cx.need_gc(e)?;
                retried = Some(e);
            }
            Err(_) => unreachable!("a translation stops for an allocation only"),
        }
    }
}

/// The report's word for a translation's failure: `untranslated` or
/// `malformed byte code`.
fn kind_word(v: crosscheck::Verdict) -> &'static str {
    if v == crosscheck::Verdict::Malformed { "malformed byte code" } else { "untranslated" }
}

/// A translation for the check ([`translate_for_check`]): its code, and
/// the code of each argument cmp.R compiles inline with the argument's
/// expression ([`Comp::check_parts`]).
pub(crate) struct Checked {
    pub built: Built,
    pub parts: Vec<(Sexp, Sexp)>,
}

/// For the crosscheck and the witness: byte code `bc` (a BCODESXP: a
/// closure's body, a loop's code, a nested function's) translated into
/// robigo-rt's IR, its value returned; or why it cannot be (the verdict
/// `Untranslated` or `Malformed`, and the reason). It writes nothing of
/// the source's: the codes of the arguments it compiles inline are kept
/// apart ([`Checked::parts`]), so a checked run runs the codes a plain one
/// does.
///
/// # Safety
/// `bc` is a live BCODESXP; nothing collects (an allocation that needs a
/// collection is `Need::Gc`).
pub(crate) unsafe fn translate_for_check(
    cx: &Cx,
    bc: Sexp,
) -> Result<Result<Checked, (crosscheck::Verdict, String)>, Need> {
    use crosscheck::Verdict;
    let st = prims::state(cx);
    // (every code cached on the source's calls, to show the check left them)
    // SAFETY: the caller's contract.
    #[cfg(debug_assertions)]
    let before = unsafe { source_codes(cx, bc) };
    let mut c = Comp::new(cx, st, Profile::Bc, Some(Cenv::for_check()));
    c.check_parts = Some(Vec::new());
    let r = c.alloc();
    // SAFETY: the caller's contract.
    let res = unsafe { c.translate(bc, r) };
    // SAFETY: as above.
    #[cfg(debug_assertions)]
    debug_assert!(unsafe { source_codes(cx, bc) } == before, "robigo: a check wrote onto the source's calls");
    match res {
        Ok(()) => {
            let mut i = Ins::new(Op::Ret);
            i.b = r;
            c.emit(i);
            let parts = c.check_parts.take().unwrap_or_default();
            Ok(Ok(Checked { built: c.finish(), parts }))
        }
        Err(Need::Fail) => {
            let why = c.bc_untranslated.take().unwrap_or_else(|| "byte code the translation cannot follow".to_owned());
            Ok(Err((Verdict::Untranslated, why)))
        }
        Err(Need::Malformed) => {
            let why = c.bc_untranslated.take().unwrap_or_else(|| MALFORMED_STACK.to_owned());
            Ok(Err((Verdict::Malformed, why)))
        }
        Err(e) => Err(e),
    }
}

/// The code each call of `bc`'s source expression holds (its 4th word),
/// by call: what [`translate_for_check`] must leave as it is.
///
/// # Safety
/// `bc` is a live BCODESXP; nothing collects.
#[cfg(debug_assertions)]
unsafe fn source_codes(cx: &Cx, bc: Sexp) -> Vec<(Sexp, Sexp)> {
    let mut out = Vec::new();
    // SAFETY: the caller's contract: a live BCODESXP of `cx`'s heap.
    let mut todo = vec![robigo_rtbuiltins::bytecode::expr(cx, unsafe { Ref::from_sexp(bc, cx) }).sexp()];
    // SAFETY: the caller's contract: live cells of a live expression.
    unsafe {
        while let Some(x) = todo.pop() {
            match x.typ() {
                LANGSXP | LISTSXP => {
                    if x.typ() == LANGSXP {
                        out.push((x, x.aux()));
                    }
                    todo.push(x.car());
                    todo.push(x.cdr());
                }
                _ => {}
            }
        }
    }
    out
}

/// [`crosscheck_closure`] of closure `f` (rooted; its body byte code) in
/// its own compile loop, which evaluates the folds its compile from source
/// asks for and compares again with their values. A `routed` crosscheck
/// (`ROBIGO_RT_COMPILER=auto`, the witness) compiles from source as the
/// JIT's routing does ([`crate::purity`]) and evaluates only the folds the
/// classifier proves pure: a closure whose compile meets a trigger is
/// skipped, as is one whose compile would force a binding, so that the
/// crosscheck runs no code anyone can see. cmp.R compiled such a closure
/// under a state that robigo-rt does not follow (an option, a binding its
/// folds changed), which the state now need not show. Not routed, its
/// folds are evaluated as `v2`'s compile evaluates them (base's own, for
/// base.rdb's test). With `defer`, a closure whose compile meets such a
/// fetch is queued instead ([`RtState::crosscheck_deferred`]) and the
/// result is None: at the start, before the JIT's init forces base's
/// `.ArgsEnv` (whose record has persistent names, which base's lazy-load
/// hook reads: R code), every compile that checks a call of a primitive
/// meets it, and the same closures would go unchecked in every process.
/// Only a closure of a top-level environment (base's namespace, mostly) is
/// deferred: one of a function's frame is compiled later in a state its
/// frame no longer has (the namespace it was loading is complete), which
/// the from-source compile does not take for the state it was in.
///
/// [`RtState::crosscheck_deferred`]: crate::prims::RtState::crosscheck_deferred
fn crosscheck_run(cx: &mut Cx, f: Root<'_>, routed: bool, defer: bool) -> RResult<Option<crosscheck::Finding>> {
    use crosscheck::{Finding, Verdict};
    let mut round = crate::fold::Round::default();
    let mut retried = None;
    let r = loop {
        round.begin(cx);
        // SAFETY: a rooted closure whose body is byte code; nothing
        // collects in this interval.
        let r = unsafe { crosscheck_closure(cx, f.bind(cx).sexp(), routed) };
        let reqs = crate::fold::Round::end(cx);
        let forces = crate::fold::Round::end_forces(cx);
        match r {
            Err(Need::Gc(e)) if retried == Some(e) => break Err(cx.refused_again(e)),
            Err(Need::Gc(e)) => {
                if let Err(e) = cx.need_gc(e) {
                    break Err(e);
                }
                retried = Some(e);
                continue;
            }
            Err(_) => unreachable!("the crosscheck's comparison stops for an allocation only"),
            Ok(found) if reqs.is_empty() && forces.is_empty() => break Ok(found),
            Ok(_) => {
                // the folds first, then the lazy-load fetches, as the
                // routing's compile loop (attempt_routed)
                // SAFETY: the try's promises, live: nothing allocated
                // since. Rooting them allocates nothing.
                let forces: Vec<robigo_rtcore::Global> =
                    forces.iter().map(|&p| cx.global(unsafe { robigo_rtcore::Ref::from_sexp(p, cx) })).collect();
                let mut res = if reqs.is_empty() { Ok(None) } else { round.resolve(cx, reqs, routed) };
                // (a fetch whose read would run R code, the routing's
                // preflight: skipped, the crosscheck runs no code anyone
                // can see)
                let mut runs_code = false;
                for p in forces {
                    if matches!(res, Ok(None)) && !runs_code {
                        let vis = cx.visible();
                        res = cx.scope(|cx, s| {
                            let p = s.root(cx, p.bind(cx));
                            if crate::purity::fetch_runs_code(cx, p)? {
                                runs_code = true;
                                return Ok(None);
                            }
                            let o = s.out(cx);
                            cx.force(p, o).map(|()| None)
                        });
                        cx.set_visible(vis);
                    }
                    cx.release_global(p);
                }
                // SAFETY: a rooted closure whose body is byte code.
                let what = || unsafe { crosscheck_what(cx, f.bind(cx).sexp()) };
                match res {
                    Err(e) => break Err(e),
                    Ok(Some(why)) => {
                        let line = format!("skipped: {}: the from-source compile hands off ({})", what(), why.name());
                        break Ok(Finding::new(Verdict::Skipped, line));
                    }
                    Ok(None) if runs_code && defer => {
                        let g = cx.global(f.bind(cx));
                        prims::state(cx).crosscheck_deferred.borrow_mut().push((g, routed));
                        round.release(cx);
                        return Ok(None);
                    }
                    Ok(None) if runs_code => {
                        let line = format!("skipped: {}: a lazy-load fetch whose read runs R code", what());
                        break Ok(Finding::new(Verdict::Skipped, line));
                    }
                    Ok(None) => retried = None,
                }
            }
        }
    };
    round.release(cx);
    r.map(Some)
}

/// The crosschecks [`crosscheck_run`] deferred at the start, run now that
/// the JIT's init has forced base's `.ArgsEnv` ([`crate::jit::
/// init_jit_enabled`]: right after that force, and at its end for any
/// deferred while it loaded the compiler), each as it was deferred (routed
/// or not: the start's compiles are not) and reported; a closure whose
/// compile still meets a fetch whose read runs code is skipped then.
pub(crate) fn crosscheck_deferred(cx: &mut Cx) -> RResult<()> {
    let queued = std::mem::take(&mut *prims::state(cx).crosscheck_deferred.borrow_mut());
    let mut r = Ok(());
    for (g, routed) in queued {
        if r.is_ok() {
            r = cx.scope(|cx, s| {
                let f = s.root(cx, g.bind(cx));
                if let Some(c) = crosscheck_run(cx, f, routed, false)? {
                    c.report();
                }
                Ok(())
            });
        }
        cx.release_global(g);
    }
    r
}

/// `ROBIGO_BC_CROSSCHECK`: closure `f`'s byte code translated and its
/// source compiled as the from-source compiler compiles it for the
/// closure's environment, the two compared ([`crosscheck`]). The
/// from-source compile keeps its argument code on the source's expressions,
/// the translation its own on the promises' byte code (`MAKEPROM`'s
/// BCODESXPs, translated at their first force), so neither replaces the
/// other's. A compile that would force
/// a lazy binding, or that cmp.R declines, is skipped.
///
/// # Safety
/// `f` is a live closure whose body is a BCODESXP; nothing collects.
unsafe fn crosscheck_closure(cx: &Cx, f: Sexp, routed: bool) -> Result<crosscheck::Finding, Need> {
    // (its compile from source is no compile of GNU R's: cmp.R's warnings
    // there are not given)
    let warnings = &prims::state(cx).compile_warnings;
    let mark = warnings.len();
    // SAFETY: the caller's contract.
    let r = unsafe { crosscheck_closure_in(cx, f, routed) };
    warnings.truncate(mark);
    r
}

/// How the crosscheck's report names closure `f` (its body byte code): its
/// body's source, on one line, cut at 70 characters.
///
/// # Safety
/// `f` is a live closure whose body is a BCODESXP.
unsafe fn crosscheck_what(cx: &Cx, f: Sexp) -> String {
    // SAFETY: the caller's contract.
    let body = unsafe { robigo_rtbuiltins::bytecode::expr(cx, Ref::from_sexp(f.cdr(), cx)) };
    crate::deparse::deparse1line(cx, body, false, 0)
        .map(|d| {
            let s = String::from_utf8_lossy(&d).split_whitespace().collect::<Vec<_>>().join(" ");
            if s.chars().count() > 70 { format!("{}...", s.chars().take(70).collect::<String>()) } else { s }
        })
        .unwrap_or_else(|_| "<a closure>".to_owned())
}

/// [`crosscheck_closure`]'s comparison.
///
/// # Safety
/// As for [`crosscheck_closure`].
unsafe fn crosscheck_closure_in(cx: &Cx, f: Sexp, routed: bool) -> Result<crosscheck::Finding, Need> {
    use crosscheck::{Finding, Verdict};
    // SAFETY: the caller's contract.
    unsafe {
        let (formals, bc) = (f.car(), f.cdr());
        let body = robigo_rtbuiltins::bytecode::expr(cx, Ref::from_sexp(bc, cx)).sexp();
        let st = prims::state(cx);
        let mark = st.compile_warnings.len();
        let what = crosscheck_what(cx, f);
        let source = (|| -> Result<Option<Built>, Need> {
            // (the state cmp.R compiled under, as far as it shows now; not
            // the JIT's entry points: no JIT compile is made)
            if routed {
                crate::purity::source_state(cx, st)?;
            }
            let mut cenv = Cenv::of_env(cx, f.tag())?;
            if routed {
                cenv = cenv.routed();
            }
            if !function_context(cx, st, &mut cenv, formals, body, None)? {
                return Ok(None);
            }
            // (a routed compile hands off for cmp.R's warnings, as
            // compile_closure_routed)
            if routed && st.compile_warnings.len() > mark {
                return Err(Need::Handoff(crate::purity::Reason::Warning));
            }
            if routed {
                // (the formals list itself, as compile_closure_routed)
                crate::purity::scan(cx, &[formals, body])?;
            }
            let mut c = Comp::new(cx, st, Profile::Bc, Some(cenv));
            let mut b = c.root(body)?;
            if routed && st.compile_warnings.len() > mark {
                return Err(Need::Handoff(crate::purity::Reason::Warning));
            }
            c.add_unit_locals(&mut b);
            Ok(Some(b))
        })();
        let source = match source {
            Ok(Some(b)) => b,
            Err(Need::Handoff(why)) => {
                let line = format!("skipped: {what}: the from-source compile hands off ({})", why.name());
                return Ok(Finding::new(Verdict::Skipped, line));
            }
            Ok(None) | Err(Need::Fail) => {
                let line = format!("skipped: {what}: the from-source compiler leaves it uncompiled");
                return Ok(Finding::new(Verdict::Skipped, line));
            }
            // (a lazy-load fetch, which the routing forces itself: forced
            // before the next try, crosscheck_run)
            Err(Need::Force(p)) if routed && crate::purity::lazy_load_fetch(cx, st, p) => {
                st.folds.defer_force(p);
                return Ok(Finding::new(Verdict::Skipped, format!("skipped: {what}: a lazy-load fetch to force")));
            }
            Err(Need::Force(p)) => {
                // (the promise's code, for triage)
                let code = crate::deparse::deparse1line(cx, Ref::from_sexp(p.cdr(), cx), false, 0)
                    .map(|d| {
                        let s = String::from_utf8_lossy(&d).split_whitespace().collect::<Vec<_>>().join(" ");
                        s.chars().take(60).collect::<String>()
                    })
                    .unwrap_or_default();
                let line = format!("skipped: {what}: the from-source compile would force a binding ({code})");
                return Ok(Finding::new(Verdict::Skipped, line));
            }
            Err(e) => return Err(e),
        };
        match translate_for_check(cx, bc)? {
            Ok(t) => crosscheck::compare(cx, &what, &t, &source),
            Err((verdict, why)) => Ok(Finding::new(verdict, format!("{}: {what}: {why}", kind_word(verdict)))),
        }
    }
}

/// For the base.rdb translation test: closure `f`'s byte code translated,
/// and the byte code of each function it makes (`MAKECLOSURE`'s), without
/// running any; each translation through the [`crate::code::Verified`]
/// gate. What each one stopped at (an opcode or a primitive robigo-rt does
/// not have, code the translation cannot follow, a refusal of the gate);
/// none when all of them translate. (The crosscheck has its own entry,
/// [`crosscheck_installed`], in a session with base loaded.)
#[doc(hidden)]
pub fn translation_gaps(cx: &mut Cx, f: Root<'_>) -> RResult<Vec<String>> {
    let mut gaps = Vec::new();
    attempt(cx, |cx| {
        gaps.clear();
        // SAFETY: a rooted closure; the byte code it makes is reachable
        // from it; nothing collects in this interval.
        unsafe {
            let f = f.bind(cx).sexp();
            let st = prims::state(cx);
            let mut todo = vec![f.cdr()];
            while let Some(bc) = todo.pop() {
                if bc.typ() != BCODESXP {
                    continue;
                }
                let mut c = Comp::new(cx, st, Profile::Bc, Some(Cenv::for_translation()));
                let r = c.alloc();
                match c.translate(bc, r) {
                    Ok(()) => {
                        let mut i = Ins::new(Op::Ret);
                        i.b = r;
                        c.emit(i);
                        if let Err((e, b)) = crate::code::Verified::try_new_with(c.finish(), &st.cfg_scratch) {
                            c.give_back(b);
                            gaps.push(format!("the verifier refuses the translation: {e}"));
                        }
                    }
                    Err(Need::Fail) => gaps.push(
                        c.bc_untranslated
                            .take()
                            .unwrap_or_else(|| "byte code the translation cannot follow".to_owned()),
                    ),
                    Err(Need::Malformed) => gaps.push(format!(
                        "malformed byte code: {}",
                        c.bc_untranslated.take().unwrap_or_else(|| MALFORMED_STACK.to_owned())
                    )),
                    Err(e) => return Err(e),
                }
                // the byte code it holds: MAKEPROM's, and the functions it
                // makes (MAKECLOSURE's list(formals, body, ...)), whose
                // own byte code a promise's may hold in turn
                // (`mkCode` takes any constants: only a list holds any;
                // a translation refused as malformed may have another)
                let consts = bc.cdr();
                if consts.typ() != VECSXP {
                    continue;
                }
                let p = consts.std_data() as *const Sexp;
                for j in 0..consts.std_len() as usize {
                    let k = *p.add(j);
                    if k.typ() == BCODESXP {
                        todo.push(k);
                    } else if k.typ() == VECSXP && k.std_len() >= 2 {
                        todo.push(*(k.std_data() as *const Sexp).add(1));
                    }
                }
            }
            Ok(cx.nil().sexp())
        }
    })?;
    Ok(gaps)
}

/// For the base.rdb crosscheck test: under `ROBIGO_BC_CROSSCHECK`, closure
/// `f`'s byte code (base's installed code) compared with what the
/// from-source compiler makes of its source ([`crosscheck`]), reported,
/// and the verdict. The session has base loaded with every binding
/// forced, as GNU R's build had when it compiled base (makebasedb.R), so
/// the compile decides on base's definitions as cmp.R did. None for a
/// closure without byte code, or without the variable.
#[doc(hidden)]
pub fn crosscheck_installed(cx: &mut Cx, f: Root<'_>) -> RResult<Option<crosscheck::Verdict>> {
    if !crosscheck::enabled() {
        return Ok(None);
    }
    // SAFETY: a rooted closure.
    let check =
        if unsafe { f.bind(cx).sexp().cdr().typ() == BCODESXP } { crosscheck_run(cx, f, false, false)? } else { None };
    Ok(check.map(|c| {
        c.report();
        c.verdict
    }))
}

/// The code of the byte code `bc` evaluated as itself (`eval(bc, rho)`,
/// bcEval at the top level, or a promise's code, `MAKEPROM`'s BCODESXP):
/// its translation, kept on it. A promise's code is translated at its
/// first force (its closure's translation leaves it), with the slot
/// indices of the frame `rho` that force runs in; every later force runs
/// that translation, and a frame of another shape has its slots read by
/// name (`Cx::frame_slot_raw` checks the shape, then the slot's symbol).
pub(crate) fn bytecode_code(cx: &mut Cx, bc: Root<'_>, rho: Root<'_>) -> RResult<Sexp> {
    // SAFETY: a rooted BCODESXP: its 4th word is R_NilValue or a code
    // object this module stored.
    if let Some(c) = unsafe { crate::code::cached(cx, bc.bind(cx).sexp().aux(), Profile::Bc) } {
        return Ok(c);
    }
    let code = attempt(cx, |cx| {
        // SAFETY: a rooted BCODESXP and a rooted environment, both read
        // in this attempt: a collection between attempts (Need::Gc) may
        // move the frame's shape, so the shape is never kept across one;
        // nothing collects within the interval.
        unsafe {
            let shape = cx.frame_shape_raw(rho.bind(cx).sexp());
            translate_code(cx, bc.bind(cx).sexp(), None, shape)
        }
    })?
    .expect("robigo: a translation always makes code");
    // SAFETY: as above: a traced word, stored with the barrier.
    unsafe { crate::code::cache_on(bc.bind(cx).sexp(), code) };
    Ok(code)
}

/// The code of the byte code `bc` (a BCODESXP): its translation (V3,
/// [`bctrans`]); with `formals`, a closure body's, with the frame shape of
/// its formals and the variables it assigns. Where the translation stops
/// at what it does not know, the code raises "not implemented yet" when it
/// runs (AGENTS rule 6), never runs the source instead.
///
/// # Safety
/// `bc` is a live BCODESXP of `cx`'s isolate, `formals` a live pairlist,
/// `index` None or a live shape (a VECSXP of symbols) of the frames the
/// code runs in, read in the caller's current interval
/// ([`crate::code::set_index_shape`]'s contract).
unsafe fn translate_code(cx: &Cx, bc: Sexp, formals: Option<Sexp>, index: Option<Sexp>) -> Result<Sexp, Need> {
    // SAFETY: the caller's contract.
    unsafe {
        // the translation cache's, when it has this byte code's (and every
        // check passes): what the translation below makes, made from it
        if let Some((code, entry)) = cached_translation(cx, bc, formals, index)? {
            if !crate::tcache::verify_enabled() {
                return Ok(code);
            }
            // compared, not trusted: a fresh translation too, the same or
            // reported (and then the fresh one runs)
            crate::tcache::verify_begin(cx);
            let fresh = match translate_uncached(cx, bc, formals, index) {
                Ok(c) => c,
                Err(e) => {
                    // a retryable stop (Need::Gc, Need::Force): the attempt
                    // runs again and verifies then; this one compares nothing
                    crate::tcache::verify_abort(cx);
                    return Err(e);
                }
            };
            let Some(entry) = entry else {
                unreachable!("robigo: tcache::lookup returns Entry when verifying");
            };
            let same = crate::tcache::verify_end(cx, &entry);
            return Ok(if same { code } else { fresh });
        }
        translate_uncached(cx, bc, formals, index)
    }
}

/// Why malformed byte code was refused when the translation says no more:
/// its stack (`bctrans::mismatch`).
const MALFORMED_STACK: &str = "a stack its own instructions disagree about";

/// [`translate_code`] with no look at the translation cache.
///
/// # Safety
/// As [`translate_code`]'s.
unsafe fn translate_uncached(cx: &Cx, bc: Sexp, formals: Option<Sexp>, index: Option<Sexp>) -> Result<Sexp, Need> {
    // SAFETY: the caller's contract.
    let r = unsafe { translate_uncached_in(cx, bc, formals, index) };
    if r.is_err() {
        // (an abandoned attempt leaves no Sexp in the writer's capture)
        crate::tcache::writer_abort(cx);
    }
    r
}

/// [`translate_uncached`]'s body.
///
/// # Safety
/// As [`translate_code`]'s.
unsafe fn translate_uncached_in(cx: &Cx, bc: Sexp, formals: Option<Sexp>, index: Option<Sexp>) -> Result<Sexp, Need> {
    // SAFETY: the caller's contract.
    unsafe {
        let writing = crate::tcache::writer_begin(cx, bc);
        let st = prims::state(cx);
        let mut c = Comp::new(cx, st, Profile::Bc, Some(Cenv::for_translation()));
        let r = c.alloc();
        let res = c.translate(bc, r).and_then(|()| {
            let mut i = Ins::new(Op::Ret);
            i.b = r;
            c.emit(i);
            // (what the checks before it let through and the verifier
            // refuses is malformed byte code too, never a panic: #976)
            let b = c.finish();
            c.verify(b).map_err(|m| {
                c.bc_untranslated = Some(format!("its translation fails the verifier ({})", m.why));
                Need::Malformed
            })
        });
        let expr = robigo_rtbuiltins::bytecode::expr(cx, Ref::from_sexp(bc, cx)).sexp();
        // (each code built by the compile that made it: its buffers go back
        // to the scratch with that compile's)
        let code = match res {
            Ok(v) => {
                if writing {
                    crate::tcache::writer_end(cx, bc, index, v.built());
                }
                c.build_verified(v, expr, formals)?
            }
            Err(e @ (Need::Fail | Need::Malformed)) => {
                let malformed = e == Need::Malformed;
                let what = c.bc_untranslated.take().unwrap_or_else(|| {
                    if malformed { MALFORMED_STACK } else { "byte code the translation cannot follow" }.to_owned()
                });
                let mut f = Comp::new(cx, st, Profile::Bc, Some(Cenv::for_translation()));
                let r = f.alloc();
                let nil = f.nil();
                if malformed {
                    // (not "not implemented": no translation of it will come)
                    f.error_op_kind(
                        nil,
                        format!("robigo: malformed byte code: {what}").as_bytes(),
                        false,
                        crate::prims::ERROR_KIND_RAW,
                    )?;
                } else {
                    f.unimplemented(nil, &format!("translating {what}"))?;
                }
                let mut i = Ins::new(Op::Ret);
                i.b = r;
                f.emit(i);
                let b = f.finish();
                if writing {
                    crate::tcache::writer_end(cx, bc, index, &b);
                }
                f.build(b, expr, formals)?
            }
            Err(e) => return Err(e),
        };
        index_codes(cx, code, &c.arg_codes, index);
        Ok(code)
    }
}

/// [`translate_code`]'s result from the translation cache
/// ([`crate::tcache::lookup`]): the code and its argument codes built from
/// the cached translation as the translation builds its own, if every one
/// passes [`crate::code::Verified::new`]; None on any miss.
///
/// # Safety
/// As [`translate_code`]'s.
unsafe fn cached_translation(
    cx: &Cx,
    bc: Sexp,
    formals: Option<Sexp>,
    index: Option<Sexp>,
) -> Result<Option<(Sexp, Option<crate::tcache::format::Entry>)>, Need> {
    // SAFETY: the caller's contract.
    let Some(hit) = (unsafe { crate::tcache::lookup(cx, bc, index)? }) else { return Ok(None) };
    // (the entry passed every check of the file: a refusal is the writer's,
    // the round trip's or the verifier's disagreement, reported)
    let refused = |m: &crate::code::Malformed| {
        crate::tcache::refused(m);
        Ok(None)
    };
    let cfg_scratch = &prims::state(cx).cfg_scratch;
    // SAFETY: `hit`'s constant pools were resolved from live SEXPs of this isolate.
    let main = match unsafe { crate::code::Verified::from_cached_translation_with(hit.built, cfg_scratch) } {
        Ok(v) => v,
        Err(m) => return refused(&m),
    };
    let mut args = Vec::with_capacity(hit.args.len());
    for (call, b) in hit.args {
        // SAFETY: `b`'s constant pool holds live SEXPs of this isolate.
        match unsafe { crate::code::Verified::from_cached_translation_with(b, cfg_scratch) } {
            Ok(v) => args.push((call, v)),
            Err(m) => return refused(&m),
        }
    }
    // SAFETY: the caller's contract; the calls are the BCODESXP's constants
    // (`tcache::lookup` resolved them, live), nothing collects meanwhile.
    unsafe {
        let expr = robigo_rtbuiltins::bytecode::expr(cx, Ref::from_sexp(bc, cx)).sexp();
        let code = crate::code::build(cx, &main, expr, formals)?;
        let mut arg_codes = Vec::with_capacity(args.len());
        for (call, v) in &args {
            let built = crate::code::build(cx, v, *call, None)?;
            crate::code::cache_on(*call, built);
            arg_codes.push(built);
        }
        index_codes(cx, code, &arg_codes, index);
        crate::tcache::count(crate::tcache::Outcome::Hit);
        Ok(Some((code, hit.entry)))
    }
}

/// The translation cache's writer (`ROBIGO_TRANSLATION_CACHE_WRITE`,
/// scripts/rt-home-db.sh) and its verify pass: translate every closure of
/// the namespace of each of the tree's databases the session read (base's
/// first) whose body is its database's byte code, and the function literals
/// that byte code makes (a `MAKECLOSURE` constant: its formals and body), so
/// each translation is kept ([`crate::tcache`]). The script that ran
/// before loaded the namespaces; their bindings are forced here.
pub fn translate_for_cache(cx: &mut Cx) -> RResult<()> {
    cx.scope(|cx, s| {
        let mut envs = vec![s.root(cx, cx.base_namespace())];
        for pkg in crate::tcache::tree_packages() {
            if pkg == b"base" {
                continue;
            }
            let o = s.out(cx);
            let ns = o.root();
            if crate::ns::find_namespace(cx, &pkg, o).is_ok() {
                envs.push(ns);
            }
        }
        for env in envs {
            let names: Vec<Sexp> = match env.bind(cx).view() {
                robigo_rtcore::View::Env(e) => match cx.frame_bindings(e, true) {
                    Some(b) => b.into_iter().map(|(y, _)| y.as_ref().sexp()).collect(),
                    None => {
                        crate::tcache::skip(cx, "a namespace whose frame could not be listed");
                        continue;
                    }
                },
                _ => continue,
            };
            for y in names {
                cx.scope(|cx, t| {
                    // SAFETY: a symbol, immortal.
                    let y = t.root(cx, unsafe { Ref::from_sexp(y, cx) });
                    let o = t.out(cx);
                    let v = o.root();
                    if cx.eval(y, env, o).is_err() {
                        crate::tcache::skip(cx, "a binding whose value could not be got");
                        return Ok(());
                    }
                    translate_closure_for_cache(cx, v)
                })?;
            }
        }
        Ok(())
    })
}

/// The install-time writer's pass over one record of an installed package's
/// database, read back with its key ([`crate::tcache::install_record_key`]):
/// every closure in `v` whose body is byte code, and the function literals
/// that byte code makes, translated as [`translate_for_cache`] translates
/// the tree's, so each translation is kept for the package's cache. A record
/// is a binding's value or an environment's (`list(bindings = ..., enclos =
/// ...)`): closures are found in lists and pairlists, never through an
/// environment (each environment is a record of its own).
pub(crate) fn translate_value_for_cache(cx: &mut Cx, v: Root<'_>) -> RResult<()> {
    /// How deep lists are followed, and how many values are looked at.
    const DEPTH: usize = 16;
    const VALUES: usize = 1 << 16;
    crate::tcache::install_begin(cx);
    let r = cx.scope(|cx, s| {
        let mut todo = vec![(v, 0usize)];
        let mut seen = 0usize;
        while let Some((x, depth)) = todo.pop() {
            seen += 1;
            if seen > VALUES {
                break;
            }
            let t = x.bind(cx).sexptype();
            if t == CLOSXP {
                translate_closure_for_cache(cx, x)?;
                continue;
            }
            if depth >= DEPTH {
                continue;
            }
            // (each element rooted as it is queued: a translation may
            // collect and move the ones still waiting)
            // SAFETY: a rooted list's elements, or a rooted pairlist's
            // cars, each rooted at once; nothing collects meanwhile.
            unsafe {
                let xs = x.bind(cx).sexp();
                match t {
                    VECSXP | EXPRSXP => {
                        for i in 0..xs.std_len().max(0) as usize {
                            let k = *(xs.std_data() as *const Sexp).add(i);
                            if matches!(k.typ(), CLOSXP | VECSXP | EXPRSXP | LISTSXP) {
                                todo.push((s.root(cx, Ref::from_sexp(k, cx)), depth + 1));
                            }
                        }
                    }
                    LISTSXP => {
                        let mut c = xs;
                        while c.typ() == LISTSXP {
                            let k = c.car();
                            if matches!(k.typ(), CLOSXP | VECSXP | EXPRSXP | LISTSXP) {
                                todo.push((s.root(cx, Ref::from_sexp(k, cx)), depth + 1));
                            }
                            c = c.cdr();
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    });
    crate::tcache::install_end(cx);
    r
}

/// [`translate_for_cache`]'s translations of closure `f`, if its body is byte
/// code: the body, then each function literal its byte code makes, depth
/// first, each kept by the writer that runs ([`crate::tcache`]). With each
/// body (a closure's or a literal's), the promise codes its byte code makes
/// (a `MAKEPROM` constant, and theirs in turn), translated for the frame
/// they are forced in, the call's: the body code's shape, as a force
/// ([`bytecode_code`]) translates them for that frame and the cache keys
/// them by it. A promise forced in a frame of another shape (a method's) is
/// a miss there, translated as with no cache.
fn translate_closure_for_cache(cx: &mut Cx, f: Root<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let f = f.bind(cx).sexp();
        // SAFETY: a rooted object; a closure's body and formals.
        let (body, formals) = unsafe {
            if f.typ() != CLOSXP || f.cdr().typ() != BCODESXP {
                return Ok(());
            }
            (f.cdr(), f.car())
        };
        // (each queued one rooted as it is queued: a translation's attempt
        // may collect and move the ones still waiting)
        // SAFETY: reachable from the rooted closure, rooted at once.
        let first = unsafe { (s.root(cx, Ref::from_sexp(body, cx)), s.root(cx, Ref::from_sexp(formals, cx))) };
        let mut todo = vec![first];
        let mut proms = Vec::new();
        while let Some((bcr, fmr)) = todo.pop() {
            // SAFETY: a rooted BCODESXP: its 4th word is R_NilValue,
            // a stub or a code object.
            if unsafe { crate::code::cached(cx, bcr.bind(cx).sexp().aux(), Profile::Bc) }.is_none() {
                let code = attempt(cx, |cx| {
                    // SAFETY: rooted, read in this attempt.
                    unsafe { translate_code(cx, bcr.bind(cx).sexp(), Some(fmr.bind(cx).sexp()), None) }
                })?;
                if let Some(c) = code {
                    // SAFETY: the rooted BCODESXP and its fresh code.
                    unsafe { crate::code::cache_on(bcr.bind(cx).sexp(), c) };
                }
            }
            // the shape of the frames its calls make, rooted
            // SAFETY: the rooted BCODESXP's code object, a closure body's,
            // and its shape word, tested before it is read as a list.
            let shape = unsafe {
                crate::code::cached(cx, bcr.bind(cx).sexp().aux(), Profile::Bc)
                    .map(|c| crate::code::shape(c))
                    .filter(|sh| *sh != Sexp::NULL && sh.typ() == VECSXP)
                    .map(|sh| s.root(cx, Ref::from_sexp(sh, cx)))
            };
            // SAFETY: a rooted BCODESXP.
            unsafe { queue_constants(cx, s, bcr.bind(cx).sexp(), &mut todo, &mut proms) };
            while let Some(pr) = proms.pop() {
                if let Some(shr) = shape
                    // SAFETY: a rooted BCODESXP, as above.
                    && unsafe { crate::code::cached(cx, pr.bind(cx).sexp().aux(), Profile::Bc) }.is_none()
                {
                    let code = attempt(cx, |cx| {
                        // SAFETY: rooted, read in this attempt.
                        unsafe { translate_code(cx, pr.bind(cx).sexp(), None, Some(shr.bind(cx).sexp())) }
                    })?;
                    if let Some(c) = code {
                        // SAFETY: the rooted BCODESXP and its fresh code.
                        unsafe { crate::code::cache_on(pr.bind(cx).sexp(), c) };
                    }
                }
                // (its own promises are forced in the same frame)
                // SAFETY: a rooted BCODESXP.
                unsafe { queue_constants(cx, s, pr.bind(cx).sexp(), &mut todo, &mut proms) };
            }
        }
        Ok(())
    })
}

/// [`translate_closure_for_cache`]'s queues: the function literals among
/// `bc`'s constants (a `MAKECLOSURE` constant: its formals and body) onto
/// `todo`, its promise codes (a `MAKEPROM` constant, a BCODESXP) onto
/// `proms`, each rooted in `s` as it is found (nothing collects meanwhile).
///
/// # Safety
/// `bc` is a live BCODESXP.
unsafe fn queue_constants<'s>(
    cx: &Cx,
    s: robigo_rtcore::Scope<'s>,
    bc: Sexp,
    todo: &mut Vec<(Root<'s>, Root<'s>)>,
    proms: &mut Vec<Root<'s>>,
) {
    // SAFETY: the caller's contract: its constants, a VECSXP; each element
    // tested before its words are read.
    unsafe {
        let pool = bc.cdr();
        if pool.typ() != VECSXP {
            return;
        }
        for i in 0..pool.std_len() as usize {
            let k = *(pool.std_data() as *const Sexp).add(i);
            if k.typ() == BCODESXP {
                proms.push(s.root(cx, Ref::from_sexp(k, cx)));
            } else if k.typ() == VECSXP && k.std_len() >= 2 {
                let (kf, kb) = (*(k.std_data() as *const Sexp), *(k.std_data() as *const Sexp).add(1));
                if matches!(kf.typ(), LISTSXP | NILSXP) && kb.typ() == BCODESXP {
                    todo.push((s.root(cx, Ref::from_sexp(kb, cx)), s.root(cx, Ref::from_sexp(kf, cx))));
                }
            }
        }
    }
}

/// `make.functionContext(cntxt, forms, body)` on `cenv`: a frame of the
/// formals, then the locals of their defaults and the body; false when
/// the body may call `browser()` (cmp.R does not compile it). The frame is
/// left on `cenv` (popped by the caller when it is done). With `prelude`
/// (a closure's own compile), findLocals runs through it
/// ([`Prelude::found`]): when its warnings are still to be raised, the
/// attempt stops ([`Need::Fail`]) before `mayCallBrowser`, which may force
/// a promise. A body that is a list, an expression vector or a pairlist
/// is handed off (`unported`): funEnv's `c(forms, body)` splices its
/// elements, which findLocals then reads as the function's code.
///
/// # Safety
/// `formals` (a pairlist) and `body` are live.
// R: cmp.R:make.functionContext, funEnv
unsafe fn function_context(
    cx: &Cx,
    st: &RtState,
    cenv: &mut Cenv<'_>,
    formals: Sexp,
    body: Sexp,
    prelude: Option<&mut Prelude>,
) -> Result<bool, Need> {
    // SAFETY: the caller's contract.
    unsafe {
        if matches!(body.typ(), VECSXP | EXPRSXP | LISTSXP) {
            return Err(Need::Handoff(crate::purity::Reason::Unported));
        }
        let forms = cenv::elements(cx, formals, false);
        cenv.push_unit(forms.iter().map(|f| f.1).collect());
        let mut elist: Vec<Sexp> = forms.iter().map(|f| f.0).collect();
        elist.push(body);
        let locals = match prelude {
            Some(p) => match p.found(cx, st, cenv, &elist)? {
                Some(l) => l,
                // (raised before anything else of the compile)
                None => return Err(Need::Fail),
            },
            None => cenv.find_locals(cx, st, &elist)?,
        };
        cenv.add_unit_vars(&locals);
        Ok(!cenv::may_call_browser(cx, st, cenv, body)?)
    }
}

/// `R_compileExpr(call, rho)` for a top-level loop (`compile(e, env)`: the
/// loop's locals added to the global frame): its code, or None when cmp.R
/// fails (`tryCompile` returns the call; it runs uncompiled).
// R: eval.c:R_compileExpr; cmp.R:compile
pub fn compile_top_loop(cx: &mut Cx, call: Root<'_>, rho: Root<'_>) -> RResult<Option<Sexp>> {
    match prims::state(cx).compiler.get() {
        // GNU R's own path (ROBIGO_RT_COMPILER=always)
        crate::jit::Compiler::Always => crate::jit::compile_top_loop(cx, call, rho),
        crate::jit::Compiler::Auto => match crate::jit::routed(cx, |cx| {
            let r = compile_loop_routed(cx, call, rho)?;
            match r {
                Routed::Code(code) if crate::witness::enabled(cx) => cx.scope(|cx, s| {
                    // SAFETY: the compile's fresh code object, rooted at once.
                    let c = s.root(cx, unsafe { Ref::from_sexp(code, cx) });
                    crate::witness::top_loop(cx, call, rho, c)?;
                    Ok(Routed::Code(c.bind(cx).sexp()))
                }),
                r => Ok(r),
            }
        })? {
            Routed::Code(code) => {
                crate::jit::count_pure(cx, false);
                Ok(Some(code))
            }
            Routed::Handoff(why) => {
                crate::jit::count_handoff(cx, why);
                crate::jit::compile_top_loop(cx, call, rho)
            }
        },
        crate::jit::Compiler::V2 => crate::conditions::try_cmpfun(cx, |cx| compile_loop(cx, call, rho)),
    }
}

/// [`compile_top_loop`] inside its `tryCompile`.
fn compile_loop(cx: &mut Cx, call: Root<'_>, rho: Root<'_>) -> RResult<Option<Sexp>> {
    let mut prelude = Prelude::default();
    let code = loop {
        let code = attempt(cx, |cx| {
            let (e, env) = (call.bind(cx).sexp(), rho.bind(cx).sexp());
            // (a retried attempt gives cmp.R's warnings again)
            prims::state(cx).compile_warnings.clear();
            // SAFETY: rooted objects; nothing collects in this interval.
            unsafe {
                let mut cenv = Cenv::of_env(cx, env)?;
                let st = prims::state(cx);
                let locals = match prelude.found(cx, st, &cenv, &[e])? {
                    Some(l) => l,
                    // (raised before anything of the loop is compiled)
                    None => return Err(Need::Fail),
                };
                cenv.add_top_vars(locals);
                let mut c = Comp::new(cx, st, Profile::Bc, Some(cenv));
                c.top_loop = true;
                let b = c.root(e)?;
                Ok(c.build(b, e, None)?)
            }
        });
        if matches!(code, Ok(None)) && !prelude.raised && prims::state(cx).compile_warnings.prelude() > 0 {
            cenv::raise_prelude(cx)?;
            prelude.raised = true;
            continue;
        }
        break code;
    };
    match code {
        Ok(c) => raise_compile_warnings(cx, c),
        e => e,
    }
}

/// A compile's findLocals (`make.functionContext`'s, `compile`'s) across its
/// attempts. Its warnings are the compile's prelude, which GNU R gives
/// before anything else of the compile, so before it forces a promise or
/// decides anything: the first attempt stops at the end of findLocals when
/// there are any ([`Prelude::found`]), the caller raises them
/// ([`cenv::raise_prelude`]: a handler they run may change the
/// environment) and compiles again. That compile keeps findLocals' locals
/// as GNU R's one findLocals found them, before the handlers ran, and
/// gives no warning of its own.
///
/// INTERIM(C1), until V4 step 3 (cmp.R's own code compiling): what cmp.R
/// gives later (cmpAssign's `as.name`) is raised after the compile, so a
/// handler of one does not change the rest of the compile, where in GNU R
/// it can (`tests/rt/jit/translate-warning-asname.R`, not ratcheted).
#[derive(Default)]
struct Prelude {
    /// Whether the warnings were raised (the compile made again).
    raised: bool,
    /// The locals findLocals found (symbols, which are never collected).
    locals: Vec<Sexp>,
}

impl Prelude {
    /// findLocals of `elist` on `cenv`: its locals, or None when the attempt
    /// stops for its warnings to be raised.
    ///
    /// # Safety
    /// The elements of `elist` are live.
    unsafe fn found(
        &mut self,
        cx: &Cx,
        st: &RtState,
        cenv: &Cenv<'_>,
        elist: &[Sexp],
    ) -> Result<Option<Vec<Sexp>>, Need> {
        if self.raised {
            return Ok(Some(self.locals.clone()));
        }
        // SAFETY: the caller's contract.
        let locals = unsafe { cenv.find_locals(cx, st, elist)? };
        let w = &st.compile_warnings;
        w.mark_prelude();
        if w.prelude() > 0 {
            self.locals = locals;
            return Ok(None);
        }
        Ok(Some(locals))
    }
}

/// cmp.R's warnings of the compile just made ([`cenv::raise_compile_warnings`]),
/// with its code `code` rooted across them (a warning runs R code: a
/// handler, `options(warn = 2)`'s error): the code, read again after them.
///
/// An error among them (a warning `options(warn = 2)` makes one, a
/// handler's `stop()`) is an error inside cmp.R, which `tryCmpfun` takes
/// ([`crate::conditions::try_cmpfun`]): the compile fails, the closure
/// runs uncompiled (NOJIT) and raises its own error
/// (`tests/rt/jit/translate-warning-warn2.R`).
///
/// INTERIM(C1), until V4 step 3 (cmp.R's own code compiling): no R frame
/// is on the stack while they run, where GNU R's has the called
/// function's and cmp.R's (`tryCmpfun` ... `addVar`, `assign`): a
/// handler's `sys.calls()` and an error's traceback differ
/// (`tests/rt/jit/translate-warning-frames.R`, not ratcheted).
// R: cmp.R:tryCmpfun, tryCompile
fn raise_compile_warnings(cx: &mut Cx, code: Option<Sexp>) -> RResult<Option<Sexp>> {
    if prims::state(cx).compile_warnings.is_empty() {
        return Ok(code);
    }
    cx.scope(|cx, s| {
        // SAFETY: the compile's fresh code object, rooted at once.
        let r = code.map(|c| s.root(cx, unsafe { Ref::from_sexp(c, cx) }));
        cenv::raise_compile_warnings(cx)?;
        Ok(r.map(|r| r.bind(cx).sexp()))
    })
}

/// Compile the call `call` of the special at `PRIMOFFSET` `off`, reached
/// through a value rather than its name (no guard): its operands are
/// evaluated one level below the code object's base, as the special's own
/// `eval` calls nest. Always the `Eval` profile: GNU R calls the special,
/// which evaluates its arguments by `eval` (bcEval's `CALLSPECIAL` too).
/// `call` is read through its root on every attempt.
///
/// With `args` (a pairlist), they stand in place of the call's:
/// `applyMethod`'s `PRIMFUN(op)(call, op, args, rho)` of a special method,
/// `call` for its messages and its dispatch, `args` the method's promises
/// (each forced as `eval` forces it).
// R: objects.c:applyMethod (SPECIALSXP)
pub(crate) fn compile_special_with(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    args: Option<robigo_rtcore::Root<'_>>,
    off: usize,
) -> RResult<Sexp> {
    attempt(cx, |cx| {
        let call = call.bind(cx).sexp();
        let args = args.map(|a| a.bind(cx).sexp());
        // SAFETY: a rooted call of `cx`'s isolate; nothing collects in this
        // interval.
        unsafe {
            let st = prims::state(cx);
            let mut c = Comp::new(cx, st, Profile::Eval, None);
            let dst = c.alloc();
            match st.defs[off].kind {
                Kind::Special(s) => c.special(s, call, args.unwrap_or_else(|| call.cdr()), dst, 0, Tail::Yes)?,
                Kind::Builtin(..) | Kind::Fn(_) => unreachable!("robigo: only a language special is compiled"),
            }
            if let Some(what) = c.too_large.take() {
                // (a special's arguments past the IR's operands: an error
                // that says so, made afresh)
                let mut c = Comp::new(cx, st, Profile::Eval, None);
                let dst = c.alloc();
                let nil = c.nil();
                c.unimplemented(nil, what)?;
                let mut i = Ins::new(Op::Ret);
                i.b = dst;
                c.emit(i);
                let b = c.finish();
                return Ok(c.build(b, call, None)?);
            }
            let mut i = Ins::new(Op::Ret);
            i.b = dst;
            c.emit(i);
            let b = c.finish();
            Ok(c.build(b, call, None)?)
        }
    })
    .map(|c| c.expect("robigo: the Eval profile always compiles"))
}

/// The registers of a `for` loop's state ([`Op::ForPrep`]): the
/// sequence, the index, the length, the loop value, the variable's cell,
/// and a compact sequence's first element and increment (`vm::for_prep`).
pub const FOR_STATE: usize = 7;

/// Labels of a loop being compiled: `break` jumps to its end, `next` to
/// its start (both inside its region).
struct LoopLabels {
    start: usize,
    breaks: Vec<usize>,
    /// The first register the loop's body allocates: a `break` or `next`
    /// leaves every register from here on dead.
    regs: Reg,
    /// cmp.R's `cntxt$loop$gotoOK`: from source, a `break` or `next` here
    /// is a jump of this code (the GOTO). An argument or promise context
    /// clears it ([`Comp::arg_context`]), and then the `break` is
    /// cmpSpecial's call of `do_break`: its arity check, and the search
    /// for a loop context ([`Op::BreakJump`]).
    // R: cmp.R:make.loopContext, make.argContext, make.promiseContext
    goto_ok: bool,
    /// [`Comp::ret_jmp`] outside the loop, set back at its end.
    ret_jmp: bool,
}

/// Where a value is compiled (cmp.R's context): in the tail (`tailcall`,
/// the shapes that RETURN and set visibility), as `return()`'s operand
/// (`make.nonTailCallContext`: non-tail shapes, the value's visibility what
/// bcEval leaves at RETURN), or neither. `Live`: under `Eval`, a `{`'s
/// statement before its last while the `{` is in the tail, compiled as the
/// tail (a write that cuts the list there makes it the last), but when
/// the statement is an assignment its invisibility is left to its `Resume`
/// (`c` 1), which sets it only when that cut happens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Tail {
    No,
    Yes,
    Ret,
    Live,
}

impl Tail {
    /// cmp.R's tail shapes (INVISIBLE, a jump to the end, RETURN).
    fn is_tail(self) -> bool {
        matches!(self, Tail::Yes | Tail::Live)
    }

    /// A value op sets visibility (F_VIS): bcEval's loads and operators set
    /// R_Visible, observed in the tail and at `return()` ([`Comp::vis`]
    /// also in a `for` loop under `return()`).
    fn vis(self) -> bool {
        self != Tail::No
    }

    /// `return()`'s operand: an LDNULL (a missing `else`, a switch's miss, a
    /// loop's value) sets R_Visible, and an assignment leaves it as its
    /// value's (bcEval's SETVAR, ENDASSIGN).
    fn ret(self) -> bool {
        self == Tail::Ret
    }

    /// An assignment's value: `return()`'s context carries into it, the
    /// tail's does not (cmp.R compiles the value non-tail).
    fn value(self) -> Tail {
        if self == Tail::Ret { Tail::Ret } else { Tail::No }
    }
}

impl From<bool> for Tail {
    fn from(tail: bool) -> Tail {
        if tail { Tail::Yes } else { Tail::No }
    }
}

/// A `SetVis` that falls into a `Ret` no jump lands on, through `Move`s and
/// `Clear`s only (`moves`: under `Eval`, whose instructions keep offsets of
/// their own, none), gives the `Ret` its visibility (`g`; cmp.R's INVISIBLE,
/// then RETURN): the instructions after it move up one, the `Ret` with
/// them, and the old `Ret` is left unreached.
fn fold_vis_into_ret(ins: &mut [Ins], moves: bool) {
    // (by IR position: a `Loop`'s end can be the code's end, and the one
    // after it one past that; only positions before the end are asked
    // about below, so a mark past the table changes nothing)
    let mut targets = vec![false; ins.len() + 2];
    let mut mark = |t: usize| {
        if let Some(m) = targets.get_mut(t) {
            *m = true;
        }
    };
    for i in ins.iter() {
        match i.op {
            Op::Jmp
            | Op::BackJmp
            | Op::BrFalse
            | Op::Guard
            | Op::AndOr1
            | Op::ForStep
            | Op::BaseGuard
            | Op::TopLoop
            | Op::StartSubset
            | Op::Resume => mark(i.target()),
            // (a region's end, and the instruction after it)
            Op::Loop | Op::LoopResume => {
                mark(i.target());
                mark(i.target() + 1);
            }
            _ => {}
        }
    }
    let mut j = 0;
    while j < ins.len() {
        if ins[j].op == Op::SetVis {
            let mut m = j + 1;
            while moves && m < ins.len() && matches!(ins[m].op, Op::Move | Op::Clear | Op::ClearRange) {
                m += 1;
            }
            if m < ins.len() && ins[m].op == Op::Ret && ins[m].g == 0 && !(j + 1..=m).any(|k| targets[k]) {
                let g = if ins[j].g != 0 { 1 } else { 2 };
                ins.copy_within(j + 1..=m, j);
                ins[m - 1].g = g;
                j = m;
                continue;
            }
        }
        j += 1;
    }
}

/// The buffers one compile works in ([`Comp`]'s vectors and pool map).
/// Between compiles they wait in the isolate's [`Scratch`] empty, so a
/// compile does not allocate and grow them afresh.
#[derive(Default)]
pub(crate) struct Bufs {
    ins: Vec<Ins>,
    consts: Vec<Sexp>,
    /// Empty between compiles so its capacity is reused without keeping any
    /// object across a collection ([`Scratch::give_pool`]).
    pool: PosMap<Ref<'static>, u16>,
    loops: Vec<LoopLabels>,
    locals: Vec<Sexp>,
    ppk: Vec<i32>,
    arg_codes: Vec<Sexp>,
}

/// The isolate's spare [`Bufs`] ([`RtState::scratch`]): one set per
/// compile under way takes one (a compile nests one for an argument's or a
/// promise's code), and gives it back when it ends. A set waits cleared,
/// so it holds no `Sexp` (nothing in it is a root across a collection),
/// and keeps at most [`SCRATCH_CAP`] elements' capacity per buffer: an
/// unusually large compile's buffers are freed, not kept.
///
/// One word in [`RtState`]: the pool is allocated at the isolate's first
/// compile (a long-lived per-isolate struct that grows moves allocations
/// into other size classes).
#[derive(Default)]
pub(crate) struct Scratch(std::cell::OnceCell<Box<std::cell::RefCell<Vec<Bufs>>>>);

/// The spare sets [`Scratch`] keeps: the depth of nested compiles that
/// reuse buffers (a deeper one allocates its own, as before). Compiles
/// nest 4 deep in nearly every conformance case, 5 in a fifth of them and
/// rarely deeper; fewer sets lose the start's gain (2 sets: 2.14M of the
/// rdb-jit start's 2.23M, 1 set: 0.75M).
const SCRATCH_SETS: usize = 4;

/// The capacity, in elements, a spare buffer keeps (256 instructions are
/// 4 KiB). Measured against 512, 1,024 and 2,048: the same instructions on
/// the run-once rows, the jit per-compile rows and the rdb-jit start, for
/// 18,640 bytes kept at the end of that start against 121,680 at 2,048.
const SCRATCH_CAP: usize = 256;

impl Scratch {
    fn sets(&self) -> &std::cell::RefCell<Vec<Bufs>> {
        self.0.get_or_init(Default::default)
    }

    fn take(&self) -> Bufs {
        let b = self.sets().borrow_mut().pop().unwrap_or_default();
        debug_assert!(
            b.ins.is_empty()
                && b.consts.is_empty()
                && b.pool.is_empty()
                && b.loops.is_empty()
                && b.locals.is_empty()
                && b.ppk.is_empty()
                && b.arg_codes.is_empty(),
            "robigo: a compile's spare buffers were given back uncleared"
        );
        b
    }

    /// Reclaim a compile's pool map for [`Bufs`], cleared so its bucket
    /// allocation is reused without carrying any `'g`-branded [`Ref`] past
    /// the compile's `&Cx` interval.
    fn give_pool(mut pool: PosMap<Ref<'_>, u16>) -> PosMap<Ref<'static>, u16> {
        pool.clear();
        if pool.capacity() > SCRATCH_CAP {
            return PosMap::default();
        }
        assert!(pool.is_empty(), "robigo: a non-empty pool map cannot outlive its &Cx interval");
        // SAFETY: `Ref<'g>` and `Ref<'static>` differ only in an erased
        // lifetime parameter, so the two `HashMap` instantiations have
        // identical layout, and the map is empty (asserted above) so no
        // `Ref<'g>` value exists inside it.
        unsafe { std::mem::transmute::<PosMap<Ref<'_>, u16>, PosMap<Ref<'static>, u16>>(pool) }
    }

    fn give(&self, mut b: Bufs) {
        fn keep<T>(v: &mut Vec<T>) {
            v.clear();
            if v.capacity() > SCRATCH_CAP {
                *v = Vec::new();
            }
        }
        keep(&mut b.ins);
        keep(&mut b.consts);
        keep(&mut b.loops);
        keep(&mut b.locals);
        keep(&mut b.ppk);
        keep(&mut b.arg_codes);
        b.pool = Self::give_pool(b.pool);
        let mut sets = self.sets().borrow_mut();
        if sets.len() < SCRATCH_SETS {
            sets.push(b);
        }
    }
}

struct Comp<'g> {
    cx: &'g Cx,
    st: &'g RtState,
    profile: Profile,
    ins: Vec<Ins>,
    consts: Vec<Sexp>,
    pool: PosMap<Ref<'g>, u16>,
    next: Reg,
    max: Reg,
    max_depth: u16,
    loops: Vec<LoopLabels>,
    /// In the body of a `for` loop that is `return()`'s operand: ENDFOR
    /// leaves R_Visible as the loop's last load or operator set it, and
    /// `return()` observes it, so every value op sets it (F_VIS), as
    /// bcEval's do; a `break`'s may be the last (`if (i == 2) break`).
    /// The translation's the same, between a STARTFOR and its ENDFOR.
    // R: eval.c:bcEval (ENDFOR, LDCONST, GETVAR, ...)
    vis_all: bool,
    /// cmp.R's `cntxt$needRETURNJMP`: a `return` here is RETURNJMP, the
    /// search for a function context (`findcontext`, [`Op::Return`]), not
    /// RETURN, the end of the code ([`Op::Ret`]). make.promiseContext sets
    /// it (a promise's code, [`Comp::arg_code`]) and so does a loop with a
    /// context (its body, [`Comp::loop_begin`]). Where it is clear, RETURN
    /// ends a function's body, and a loop's code that GNU R compiles at top
    /// level (`R_compileAndExecute`: the loop ends, the script goes on).
    // R: cmp.R:setInlineHandler("return"), make.promiseContext; eval.c:bcEval (RETURN, RETURNJMP)
    ret_jmp: bool,
    /// Pre-context first-call compile (#1110): abort immediately on the first
    /// constant-fold or lazy-load force request so we never build/index
    /// discarded code or run R code before the callee's context exists.
    no_r_code: bool,
    /// This code is part of another that cmp.R compiles as one (an
    /// argument that cmp.R compiles inline: a subassignment's index, a
    /// `pkg::f` head), so a RETURN in it ends that other code, which this
    /// code's [`Op::Ret`] does not.
    part: bool,
    /// V2's: the code (or the code it is a part of) is a loop compiled at
    /// top level ([`compile_top_loop`]), whose parts' RETURNs V2 hands off.
    top_loop: bool,
    /// The RETURNs of argument codes ([`Self::part`]) with `g` 1 so far,
    /// its parts' counted: V2's each `return` it compiles, the
    /// translation's each RETURN in a part's byte code, reachable or not
    /// (as V2's, which compiles dead code too): a complex
    /// assignment whose parts add some is an [`Op::BcAssignTop`], and such
    /// a part's code is its step's own (`bcassign::S_PARTS`), whatever the
    /// code's formals.
    part_returns: u32,
    /// Symbols the code binds in its frame (`<-`, `=`, `for`).
    locals: Vec<Sexp>,
    /// Closure call sites so far ([`Op::Call`]'s `c`).
    sites: u16,
    /// The `Bc` profile's compile environment (cmp.R's `cntxt$env`), whose
    /// decisions say what the code inlines; None under `Eval`.
    bc: Option<Cenv<'g>>,
    /// `Eval`: GNU R's evaluator protections at the entry of the `eval` of
    /// the expression being compiled, above the code object's root's
    /// (robigo_rtcore's ppacct): what `eval`'s `PROTECT(op)`, `evalList`'s
    /// head and the specials' own `PROTECT`s add on the way down.
    pp: i32,
    /// `Eval`: each instruction's protect offset ([`crate::code::View::ppk`]).
    ppk: Vec<i32>,
    /// `Eval`: the register of the protect stack's top the guard of the
    /// call being compiled saved (0: none), for a check inside it
    /// (`do_internal`'s).
    site_save: Reg,
    /// The code objects of the arguments compiled with this code (and
    /// theirs): their promises run in this code's frame, so they take its
    /// shape's slot indices once it exists ([`index_codes`]). Raw: an
    /// attempt collects nothing.
    arg_codes: Vec<Sexp>,
    /// What a byte-code translation stopped at ([`bctrans`]): the code
    /// raises "not implemented yet" for it.
    bc_untranslated: Option<String>,
    /// The assignment just compiled as a `{`'s earlier statement
    /// ([`Tail::Live`]): its invisibility is its Resume's. Only one that is
    /// the statement itself (`live_stmt`); one inside it (an `if`'s
    /// branch) sets it as the tail does.
    cut_assign: Option<Sexp>,
    live_stmt: Option<Sexp>,
    /// Current statement's `srcref` while compiling a `{` block under `Eval`
    /// with `keep.source = TRUE`, so `if_step` / `while_step` keep `file#line`.
    cur_srcref: Option<Sexp>,
    /// What of the code is past the IR's 16-bit operands (its constants,
    /// its registers, a `switch`'s alternatives), once something is: the
    /// counters stop at a valid placeholder so the compile ends, and
    /// [`Comp::root`] makes the code an error that says so (AGENTS rule 6;
    /// GNU R compiles such code) instead of a panic. #976.
    too_large: Option<&'static str>,
    /// A translation for the crosscheck or the witness
    /// ([`translate_for_check`]): the code of each argument that cmp.R
    /// compiles inline (a subassignment's index, [`bctrans`]'s
    /// `slice_code`), kept here with its expression, not on the
    /// expression, where the code V2 compiled is and stays (a witnessed
    /// run runs what a plain one does), for the check to compare with it.
    /// None: a translation that runs, whose codes go on the expressions.
    check_parts: Option<Vec<(Sexp, Sexp)>>,
}

/// The nesting depth past which the `Eval` profile compiles no deeper and
/// evaluates the rest when it runs (`Op::EvalConst`): the compiler's
/// recursion stays within the stack, and the run's own depth count raises
/// GNU R's "evaluation nested too deeply" where GNU R does (its
/// `options(expressions)`, 5000 by default). Under `Bc`, cmp.R stops on
/// such depths ("node stack overflow"): the code is left uncompiled.
const DEFER_DEPTH: u16 = 1000;

/// The nesting depth the `Bc` profile compiles and folds to: GNU R 4.6.2's
/// cmp.R compiles a nest of 1,477 fold calls (`1 + (1 + ...)`, to one
/// constant) and stops from 1,478 with "node stack overflow", which leaves
/// the code uncompiled (#976). It is a bisected property of that build: its
/// node stack (`R_BCNODESTACKSIZE`) over what one level of cmp.R's
/// recursion pushes. Derive it again, do not trust it, when the oracle
/// changes: `scripts/oracle-run.sh 4.6.2 Rscript --vanilla
/// scripts/oracle-cmp-depth.R`.
const CMP_DEPTH: u16 = 1477;

/// What a constant fold of an expression found in the try under way.
enum Folded {
    /// It folds to this constant.
    Value(Sexp),
    /// It is a fold call whose value is asked for (the request's index):
    /// known after the round.
    Pending(usize),
    /// It does not fold.
    No,
}

impl Drop for Comp<'_> {
    /// The compile's buffers back to the isolate's [`Scratch`], cleared
    /// (also for an attempt abandoned midway: `Need::Gc`, `Need::Force`).
    fn drop(&mut self) {
        let b = Bufs {
            ins: std::mem::take(&mut self.ins),
            consts: std::mem::take(&mut self.consts),
            pool: Scratch::give_pool(std::mem::take(&mut self.pool)),
            loops: std::mem::take(&mut self.loops),
            locals: std::mem::take(&mut self.locals),
            ppk: std::mem::take(&mut self.ppk),
            arg_codes: std::mem::take(&mut self.arg_codes),
        };
        self.st.scratch.give(b);
    }
}

/// Give code `code` and the argument codes compiled with it (`arg_codes`)
/// their slot indices ([`crate::code::set_index_shape`]): with `shape`,
/// that frame shape's for all of them (a promise's code, translated for
/// the frame it is forced in); without, the argument codes take closure
/// code `code`'s own frame shape (which its build indexed it with).
///
/// # Safety
/// `code` is a live code object and `arg_codes` live code objects that
/// have not run, of `cx`'s isolate; `shape` is None or a live shape (a
/// VECSXP of symbols) read in the caller's current interval.
unsafe fn index_codes(cx: &Cx, code: Sexp, arg_codes: &[Sexp], shape: Option<Sexp>) {
    // SAFETY: the caller's contract.
    unsafe {
        let shape = match shape {
            Some(s) => {
                crate::code::set_index_shape(cx, code, s);
                s
            }
            None => crate::code::shape(code),
        };
        for &a in arg_codes {
            crate::code::set_index_shape(cx, a, shape);
        }
    }
}

/// What the `Bc` profile compiles for a call of a base function cmp.R
/// inlines (its inline handler).
#[derive(Clone, Copy)]
enum Handler {
    /// A primitive the VM runs inline (cmp.R's handlers for the language
    /// functions, and `cmpSpecial`'s and `cmpBuiltin`'s for these).
    Known(Known),
    /// `cmpSimpleInternal`: the `.Internal` call (`inner`, a new call
    /// built here) of the builtin internal `internal`.
    SimpleInternal { inner: Sexp, internal: Sexp },
    /// `local(expr)` as `(function() expr)()` (the call built here).
    Local(Sexp),
    /// `cmpBuiltin`: the builtin `prim` called with its evaluated
    /// arguments, `tags` theirs (else none: the code of a handler that drops
    /// them, cmpIs's `ISNULL`, cmpPrim1's `SEQLEN`, whose builtin gets the
    /// values untagged: [`shape::Tags::Dropped`]). `getbuiltin` is true when
    /// cmp.R emits `GETBUILTIN` (`shape::Shape::Call`) rather than a
    /// dedicated opcode (`IS*`, `SEQLEN`, `SEQALONG`, `COLON`, `DOTCALL`).
    Builtin { prim: Sexp, tags: bool, getbuiltin: bool },
}

/// What a call's function is, for the compiler.
#[derive(Clone, Copy)]
enum Known {
    Special(Special, usize),
    Inline(Inline, usize),
    /// A special that is a function over its call.
    Fn(usize),
}

impl<'g> Comp<'g> {
    fn new(cx: &'g Cx, st: &'g RtState, profile: Profile, bc: Option<Cenv<'g>>) -> Comp<'g> {
        debug_assert_eq!(bc.is_some(), profile == Profile::Bc);
        let b = st.scratch.take();
        Comp {
            cx,
            st,
            profile,
            ins: b.ins,
            consts: b.consts,
            pool: b.pool,
            next: R_FIRST,
            max: R_FIRST,
            max_depth: 0,
            loops: b.loops,
            vis_all: false,
            ret_jmp: false,
            no_r_code: false,
            part: false,
            top_loop: false,
            part_returns: 0,
            locals: b.locals,
            sites: 0,
            bc,
            pp: 0,
            ppk: b.ppk,
            site_save: 0,
            arg_codes: b.arg_codes,
            bc_untranslated: None,
            cut_assign: None,
            live_stmt: None,
            cur_srcref: None,
            too_large: None,
            check_parts: None,
        }
    }

    /// A `Bc` closure's frame holds cmp.R's locals of its body too (its
    /// compile frame), so that code compiled later for a promise it made
    /// sees them as cmp.R did ([`Cenv::of_promise`]).
    fn add_unit_locals(&self, b: &mut Built) {
        // Keep unit locals within the same cap as `closure_frame_shape` so
        // pathological bodies (e.g. 65,537 assignments inside `bquote(...)`)
        // cannot overflow the 65,536-slot frame limit; extra bindings fall
        // back to the frame's dynamic table.
        const MAX_LOCALS: usize = 4096;
        if let Some(c) = &self.bc {
            for &v in c.unit() {
                if b.locals.len() >= MAX_LOCALS {
                    break;
                }
                if !b.locals.contains(&v) {
                    b.locals.push(v);
                }
            }
        }
    }

    fn nil(&self) -> Sexp {
        self.cx.nil().sexp()
    }

    /// The code object of `b` (this compile's [`Comp::root`]):
    /// [`crate::code::build`] of it verified, its buffers then kept for the
    /// isolate's next compile ([`Scratch`]).
    ///
    /// # Safety
    /// As [`crate::code::build`]'s: `source` and `formals` are live.
    unsafe fn build(&mut self, b: Built, source: Sexp, formals: Option<Sexp>) -> Result<Sexp, robigo_heap::NeedGc> {
        // Only compiler-produced code reaches `Comp::build` (untrusted
        // bytecode uses `Comp::verify`), so a verifier refusal here is an
        // internal compiler bug (buffers are dropped on unwind).
        // SAFETY: `b`'s constant pool holds live SEXPs rooted in this compile.
        let v = unsafe { crate::code::Verified::try_new_with(b, &self.st.cfg_scratch) }
            .unwrap_or_else(|(e, _)| panic!("{e}"));
        // SAFETY: the caller's contract.
        unsafe { self.build_verified(v, source, formals) }
    }

    /// [`Comp::build`] of code already through the verifier
    /// ([`Comp::verify`]).
    ///
    /// # Safety
    /// As [`Comp::build`]'s.
    unsafe fn build_verified(
        &mut self,
        v: crate::code::Verified,
        source: Sexp,
        formals: Option<Sexp>,
    ) -> Result<Sexp, robigo_heap::NeedGc> {
        // SAFETY: the caller's contract.
        let r = unsafe { crate::code::build(self.cx, &v, source, formals) };
        self.give_back(v.into_built());
        r
    }

    /// `b` through the verifier, a refusal an error: byte code from outside
    /// (#976). Refused code's buffers go back to this compile as a built
    /// code's do.
    fn verify(&mut self, b: Built) -> Result<crate::code::Verified, crate::code::Malformed> {
        // SAFETY: `b`'s constant pool holds live SEXPs rooted in this compile.
        unsafe { crate::code::Verified::try_new_with(b, &self.st.cfg_scratch) }.map_err(|(m, b)| {
            self.give_back(b);
            m
        })
    }

    /// `b`'s buffers, which [`Comp::finish`] took out of this compile, back
    /// to it cleared, to be given to the scratch when it ends.
    fn give_back(&mut self, b: Built) {
        fn back<T>(slot: &mut Vec<T>, mut v: Vec<T>) {
            if v.capacity() > slot.capacity() {
                v.clear();
                *slot = v;
            }
        }
        back(&mut self.ins, b.ins);
        back(&mut self.consts, b.consts);
        back(&mut self.locals, b.locals);
        back(&mut self.ppk, b.ppk);
    }

    /// Compile the whole expression: its value is the code object's result.
    unsafe fn root(&mut self, expr: Sexp) -> Result<Built, Need> {
        // SAFETY: the caller's contract.
        unsafe { self.root_in(expr, Tail::Yes) }
    }

    /// [`Comp::root`] in the context `tail`: an inline argument's code is
    /// cmp.R's argument context ([`Tail::No`]), whose value is its
    /// operation's operand.
    unsafe fn root_in(&mut self, expr: Sexp, tail: Tail) -> Result<Built, Need> {
        let r = self.alloc();
        // SAFETY: the caller's contract.
        unsafe { self.expr(expr, r, 1, tail)? };
        if let Some(what) = self.too_large.take() {
            if self.bc.is_some() {
                // (cmp.R's code cannot hold it either: GNU R's is uncompiled)
                return Err(Need::Fail);
            }
            // the code is an error that says so, made afresh
            self.ins.clear();
            self.consts.clear();
            self.pool = PosMap::default();
            self.locals.clear();
            self.ppk.clear();
            self.loops.clear();
            self.arg_codes.clear();
            self.sites = 0;
            self.pp = 0;
            self.next = R_FIRST;
            self.max = R_FIRST;
            self.max_depth = 0;
            let r = self.alloc();
            let nil = self.nil();
            self.unimplemented(nil, what)?;
            let mut i = Ins::new(Op::Ret);
            i.b = r;
            self.emit(i);
            return Ok(self.finish());
        }
        let mut i = Ins::new(Op::Ret);
        i.b = r;
        self.emit(i);
        Ok(self.finish())
    }

    /// The compiled code. Under the `Bc` profile no instruction is an
    /// evaluation point: bcEval counts and nests once per code object.
    fn finish(&mut self) -> Built {
        fold_vis_into_ret(&mut self.ins, self.profile == Profile::Bc);
        if self.profile == Profile::Bc {
            for i in &mut self.ins {
                i.fl &= !(F_TICK | F_DEPTH);
                i.d = 0;
            }
            self.max_depth = 0;
        }
        Built {
            ins: std::mem::take(&mut self.ins),
            consts: std::mem::take(&mut self.consts),
            nregs: self.max,
            max_depth: self.max_depth,
            profile: self.profile,
            locals: std::mem::take(&mut self.locals),
            nsites: std::mem::take(&mut self.sites),
            ppk: if self.profile == Profile::Eval { std::mem::take(&mut self.ppk) } else { Vec::new() },
        }
    }

    // ---- registers, constants, instructions --------------------------------

    fn alloc(&mut self) -> Reg {
        let r = self.next;
        let Some(next) = self.next.checked_add(1) else {
            // (past the registers an operand can name: the root makes the
            // code an error; until then a register that exists)
            self.too_large.get_or_insert("an expression of more than 65535 registers");
            return R_FIRST;
        };
        self.next = next;
        self.max = self.max.max(self.next);
        r
    }

    /// `n` consecutive registers.
    fn alloc_n(&mut self, n: usize) -> Reg {
        let r = self.next;
        for _ in 0..n {
            self.alloc();
        }
        r
    }

    fn free_to(&mut self, r: Reg) {
        debug_assert!(r <= self.next);
        self.next = r;
    }

    /// The pool index of `x` (one entry per object).
    fn k(&mut self, x: Sexp) -> u16 {
        // SAFETY: `Comp` runs under `&'g Cx` (no collection), and every `x`
        // put into the pool is a live object of `self.cx`'s isolate.
        let key = unsafe { Ref::from_sexp(x, self.cx) };
        if let Some(&i) = self.pool.get(&key) {
            return i;
        }
        let Ok(i) = u16::try_from(FIRST_CONST + self.consts.len()) else {
            // (past the pool an operand can index: the root makes the code
            // an error; until then a constant that exists)
            self.too_large.get_or_insert("a code object of more than 65535 constants");
            return FIRST_CONST as u16;
        };
        self.consts.push(x);
        self.pool.insert(key, i);
        i
    }

    /// The pool index of the constant `x` cmp.R `putconst`s (a value, a
    /// call): under `Bc`, the first constant before it that is `x` or
    /// `identical()` to it, whichever path put that one in (do_putconst
    /// compares with every constant, `x == y || R_compute_identical(x, y,
    /// 16)`: 0 and -0 are one); else a new one.
    // R: cmp.R:make.codeBuf putconst; eval.c:do_putconst
    fn kv(&mut self, x: Sexp) -> u16 {
        if self.profile != Profile::Bc {
            return self.k(x);
        }
        let cx = self.cx;
        // SAFETY: live constants: the source's, or folds rooted by the
        // compile's round.
        let xr = unsafe { robigo_rtcore::Ref::from_sexp(x, cx) };
        for (j, &y) in self.consts.iter().enumerate() {
            let i = u16::try_from(FIRST_CONST + j).expect("robigo: too many constants in one code object");
            if y == x {
                return i;
            }
            // SAFETY: as above.
            let yr = unsafe { robigo_rtcore::Ref::from_sexp(y, cx) };
            if yr.sexptype() == xr.sexptype()
                && matches!(
                    robigo_rtbuiltins::identical::compute_identical(
                        cx,
                        xr,
                        yr,
                        robigo_rtbuiltins::identical::IDENT_USE_CLOENV
                    ),
                    Ok(true)
                )
            {
                return i;
            }
        }
        self.k(x)
    }

    fn emit(&mut self, i: Ins) -> usize {
        // ROBIGO_POISON_PLANT=1: a planted early clear, the value register
        // emptied one instruction before the Ret that reads it
        #[cfg(feature = "poison-dead")]
        if i.op == Op::Ret
            && i.b >= R_FIRST
            && robigo_rtcore::poison_dead()
            && robigo_inputs::var_os("ROBIGO_POISON_PLANT").is_some_and(|v| v == "1")
        {
            let mut c = Ins::new(Op::Clear);
            c.a = i.b;
            self.emit(c);
        }
        if self.profile == Profile::Eval {
            // where the instruction calls out, GNU R's evaluator protections
            // minus R_EvalDepth there, less the root's: its node's offset at
            // its `eval`, less its depth, plus what the AST adds before it
            // runs code (robigo_rtcore's ppacct)
            let kind = match i.op {
                // `eval`'s PROTECT(op), then evalList's result (a builtin)
                // or PROTECT(e) (a special): the primitive's entry, or a
                // closure's arguments promised (`newrho` is the body's)
                Op::Call
                | Op::CallCodes
                | Op::CallBuiltin
                | Op::SpecialFn
                | Op::ComplexAssign
                | Op::Arith
                | Op::Arith1
                | Op::Relop
                | Op::Logic
                | Op::Not => 2,
                // `.Internal`'s PROTECT(op) and PROTECT(e), then do_internal's
                // PROTECT(args) of a builtin internal's evaluated arguments
                // (a special internal's is call_special_internal's)
                Op::Internal if i.c != SPECIAL_INTERNAL => 3,
                Op::Internal => 2,
                // do_for's PROTECT(op), PROTECT(e), then R_compileAndExecute's
                // PROTECT(call), PROTECT(rho), PROTECT(code)
                Op::TopLoop => 5,
                // `eval` of a constant one level up (the VM sets the depth
                // below the node's)
                Op::EvalConst => 1,
                // a resumed statement's `eval` (the VM sets the depth below
                // its own), under `do_begin`'s four
                Op::Resume => 5,
                // a resumed iteration's (`while`'s and `repeat`'s two;
                // `for` adds do_for's other five)
                Op::LoopResume => 3,
                _ => 0,
            };
            self.ppk.push(self.pp - i.d as i32 + kind);
        }
        self.ins.push(i);
        self.ins.len() - 1
    }

    fn pc(&self) -> usize {
        self.ins.len()
    }

    fn patch(&mut self, at: usize, target: usize) {
        self.ins[at].set_target(target);
    }

    /// An evaluation point of depth `d` on `i`.
    fn at_depth(&mut self, mut i: Ins, d: u16, constant: bool) -> Ins {
        if self.profile == Profile::Bc {
            // bcEval neither counts nor nests `eval` per operation: its code
            // object's entry does (`vm::exec`)
            return i;
        }
        i.fl |= F_TICK;
        if !constant {
            i.fl |= F_DEPTH;
        }
        i.d = d;
        self.max_depth = self.max_depth.max(d);
        i
    }

    /// `check_stack_balance` of the primitive `prim` against the top its
    /// guard saved in register `r`, GNU R's top there `p` protections
    /// above the root's.
    fn pp_check(&mut self, r: Reg, p: i32, prim: Sexp) {
        let mut i = Ins::new(Op::PpCheck);
        i.b = r;
        i.e = self.k(prim);
        let at = self.emit(i);
        // (its offset is the site's, not a call out's)
        self.ppk[at] = p;
    }

    /// A value op in `tail` sets visibility (F_VIS): [`Tail::vis`], and in
    /// a `for` loop under `return()` ([`Comp::vis_all`]).
    fn vis(&self, tail: Tail) -> bool {
        tail.vis() || self.vis_all
    }

    fn set_vis(&mut self, on: bool) {
        let mut i = Ins::new(Op::SetVis);
        i.g = on as u16;
        self.emit(i);
    }

    fn clear(&mut self, r: Reg) {
        let mut i = Ins::new(Op::Clear);
        i.a = r;
        self.emit(i);
    }

    /// The expression bcEval is at for the `.Internal` call just emitted
    /// (its wrapper's call, constant `k`): an [`Op::Internal`]'s `g`, or
    /// the `c` of the [`Op::ErrorCall`] of a count its checkArity refuses.
    pub(crate) fn set_internal_site(&mut self, k: u16) {
        let at = self.ins.len() - 1;
        match self.ins[at].op {
            Op::ErrorCall => self.ins[at].c = k,
            op => {
                debug_assert_eq!(op, Op::Internal);
                self.ins[at].g = k;
            }
        }
    }

    /// An error GNU R raises when the special `call` runs (`errorcall` if
    /// `with_call`, `error` otherwise): known at compile time, translated and
    /// raised in order at run time.
    fn error_op(&mut self, call: Sexp, msg: &str, with_call: bool) -> Result<(), Need> {
        self.error_op_kind(call, msg.as_bytes(), with_call, crate::prims::ERROR_KIND_PLAIN)
    }

    /// Emit `Op::ErrorCall` with an explicit `crate::prims::ERROR_KIND_*`
    /// payload so translation happens at runtime in the active language.
    fn error_op_kind(&mut self, call: Sexp, payload: &[u8], with_call: bool, kind: u16) -> Result<(), Need> {
        let m = self.cx.mk_char(payload, robigo_rtcore::Encoding::Utf8)?;
        let k = self.k(m.as_ref().sexp());
        let mut i = Ins::new(Op::ErrorCall);
        i.e = self.k(call);
        i.f = k;
        i.g = (kind << 1) | u16::from(with_call);
        self.emit(i);
        Ok(())
    }

    /// Emit a deferred `checkArity` error for a special or `.Internal`.
    fn arity_error_op(&mut self, call: Sexp, n: usize, name: &str, arity: usize, internal: bool) -> Result<(), Need> {
        let payload = crate::prims::encode_arity_payload(n, name, arity);
        let kind =
            if internal { crate::prims::ERROR_KIND_ARITY_INTERNAL } else { crate::prims::ERROR_KIND_ARITY_SPECIAL };
        self.error_op_kind(call, payload.as_bytes(), !internal, kind)
    }

    // ---- expressions --------------------------------------------------------

    /// Compile `e`, evaluated at depth `d`, its value into `dst`; `tail`:
    /// its value is the code object's (visibility).
    ///
    /// # Safety
    /// `e` is a live object reachable from the source.
    unsafe fn expr(&mut self, e: Sexp, dst: Reg, d: u16, tail: Tail) -> Result<(), Need> {
        // SAFETY: the caller's contract.
        let t = unsafe { e.typ() };
        if t == LANGSXP && d >= if self.bc.is_some() { CMP_DEPTH } else { DEFER_DEPTH } {
            if self.bc.is_some() {
                // R: cmp.R's recursion fails on such depths (a compiler
                // error): GNU R leaves the code uncompiled
                return Err(Need::Fail);
            }
            // the rest evaluated when it runs, at this depth (`eval`
            // counts on from `d`, and raises GNU R's error past the limit)
            let mut i = Ins::new(Op::EvalConst);
            i.a = dst;
            i.e = self.k(e);
            i.d = d;
            self.max_depth = self.max_depth.max(d);
            self.emit(i);
            return Ok(());
        }
        if t == SYMSXP && e == self.cx.missing_arg().sexp() && self.from_source() {
            // R: cmp.R:cmp of an empty argument: a handler's local bound to
            // it ("argument "test" is missing, with no default"), or the
            // argument itself (cmpSym's findVar of "": "invalid first
            // argument"). A compiler error, wherever cmp.R compiles one
            // ([`shape`]). (A translation's special compiles what eval
            // does with it.)
            return Err(Need::Fail);
        }
        if self.bc.is_some()
            && matches!(t, SYMSXP | LANGSXP)
            // SAFETY: as above.
            && let Some(v) = unsafe { self.constant_fold(e)? }
        {
            // R: cmp.R:cmp, `cmpConst(ce$value)` of `constantFold(e)`
            // SAFETY: a constant of the source or a fold.
            unsafe { self.const_value(v, dst, d, tail) };
            return Ok(());
        }
        match t {
            SYMSXP if e == self.st.syms.dots => {
                // `...` as a value: eval's error, and cmpSym's DOTSERR,
                // whatever `...` is bound to (an assign() of it too)
                // R: eval.c:eval (the SYMSXP case); cmp.R:cmpSym
                let nil = self.nil();
                self.error_op(nil, "'...' used in an incorrect context", false)?;
                // (never reached: the result register stays as it is)
                self.ld_nil(dst, false);
            }
            SYMSXP => {
                // SAFETY: a symbol.
                unsafe { self.check_sym(e)? };
                // SAFETY: the caller's contract.
                unsafe { self.get_var(e, dst, d, tail) };
            }
            LANGSXP => {
                // SAFETY: as above.
                unsafe { self.call(e, dst, d, tail)? };
            }
            PROMSXP | BCODESXP if self.bc.is_some() => {
                // R: cmp.R:cmp, "cannot compile promise literals in code"
                // (and byte code literals): a compiler error
                return Err(Need::Fail);
            }
            PROMSXP | DOTSXP | BCODESXP => {
                // what `eval` does with these (force, error, run): `eval`
                // itself counts and raises the depth
                let mut i = Ins::new(Op::EvalConst);
                i.a = dst;
                i.e = self.k(e);
                i.d = d;
                self.max_depth = self.max_depth.max(d);
                self.emit(i);
            }
            _ => {
                // SAFETY: the caller's contract.
                unsafe { self.const_value(e, dst, d, tail) };
            }
        }
        Ok(())
    }

    /// [`Comp::expr`] of an expression whose `eval` starts `p` protections
    /// above the root's (the node it belongs to adds them).
    ///
    /// # Safety
    /// As for [`Comp::expr`].
    unsafe fn expr_at(&mut self, e: Sexp, dst: Reg, d: u16, p: i32, tail: Tail) -> Result<(), Need> {
        let save = std::mem::replace(&mut self.pp, p);
        // SAFETY: the caller's contract.
        let r = unsafe { self.expr(e, dst, d, tail) };
        self.pp = save;
        r
    }

    /// A self-evaluating object `v` (`cmpConst`, `eval` of a constant):
    /// `eval`'s ENSURE_NAMEDMAX(e) does nothing under reference counting
    /// (Defn.h:337-340); bcEval's LDCONST marks a constant that is not a
    /// simple scalar not mutable (eval.c:7853), marked now (the mark is
    /// permanent).
    ///
    /// # Safety
    /// `v` is a live constant of the source or a fold.
    unsafe fn const_value(&mut self, v: Sexp, dst: Reg, d: u16, tail: Tail) {
        let k = self.kv(v);
        let v = self.consts[usize::from(k) - FIRST_CONST];
        // SAFETY: the caller's contract.
        if self.profile == Profile::Bc && unsafe { plain_scalar_const(v) }.is_none() {
            // SAFETY: a live object; REFCNT is a header field.
            unsafe { mark_not_mutable(v) };
        }
        let mut i = Ins::new(Op::LdConst);
        i.a = dst;
        i.e = k;
        let mut i = self.at_depth(i, d, true);
        if self.vis(tail) {
            i.fl |= F_VIS;
        }
        self.emit(i);
    }

    /// cmp.R's `constantFold(e, cntxt)` under `Bc`: the constant `e` folds
    /// to, or None. A call of a base fold function (`foldFuns`) on
    /// arguments that fold is evaluated between tries ([`crate::fold`]):
    /// until its value is known it does not fold (a request for the next
    /// try). A promise or byte code literal is a compiler error.
    ///
    /// # Safety
    /// `e` is live.
    // R: cmp.R:constantFold, constantFoldCall, constantFoldSym, getFoldFun
    unsafe fn constant_fold(&self, e: Sexp) -> Result<Option<Sexp>, Need> {
        // SAFETY: the caller's contract.
        Ok(match unsafe { self.constant_fold_at(e, 0)? } {
            Folded::Value(v) => Some(v),
            Folded::Pending(_) | Folded::No => None,
        })
    }

    /// [`Comp::constant_fold`] of `e`, `depth` calls into the fold. A fold
    /// call whose arguments fold or are themselves asked for is asked for
    /// with them ([`Folded::Pending`]), so one round folds a whole nest
    /// bottom-up, as cmp.R's recursive `constantFold` does in one pass. Past
    /// [`CMP_DEPTH`] it stops, as cmp.R stops there (a compiler error: the
    /// code is left uncompiled), and the walk stays within the stack.
    ///
    /// # Safety
    /// `e` is live.
    unsafe fn constant_fold_at(&self, e: Sexp, depth: u16) -> Result<Folded, Need> {
        use Folded::*;
        if depth >= CMP_DEPTH {
            return Err(Need::Fail);
        }
        let (cx, st) = (self.cx, self.st);
        let Some(cenv) = &self.bc else { return Ok(No) };
        // SAFETY: the caller's contract; symbols of `cx`'s isolate.
        unsafe {
            match e.typ() {
                SYMSXP => {
                    if !cenv::is_const_name(cx, e) || !cenv.is_base_var(cx, st, e)? {
                        return Ok(No);
                    }
                    // (constantFoldSym's checkConst, cmp.R:441: a value it
                    // would dispatch on, a hand-off in a routed compile)
                    let Some(v) = cenv::base_value(cx, e, cenv.routes())? else { return Ok(No) };
                    Ok(if cenv::check_const(cx, v) { Value(v) } else { No })
                }
                LANGSXP => {
                    let fun = e.car();
                    if fun.typ() != SYMSXP || !cenv::is_fold_fun(cx, fun) || !cenv.is_base_var(cx, st, fun)? {
                        return Ok(No);
                    }
                    let Some(ffun) = cenv::base_value(cx, fun, cenv.routes())? else { return Ok(No) };
                    if !matches!(ffun.typ(), CLOSXP | BUILTINSXP | SPECIALSXP) {
                        return Ok(No);
                    }
                    let missing = cx.missing_arg().sexp();
                    let mut args = Vec::new();
                    for (a, tag) in cenv::elements(cx, e, true) {
                        if a == missing {
                            return Ok(No);
                        }
                        let arg = match self.constant_fold_at(a, depth + 1)? {
                            Value(v) => crate::fold::FoldArg::Value(v),
                            Pending(j) => crate::fold::FoldArg::Req(j),
                            No => return Ok(No),
                        };
                        args.push((arg, tag));
                    }
                    // (every argument passed checkConst, or will before
                    // this call is evaluated: their modes are constModes)
                    match st.folds.lookup(e) {
                        Some(v) => Ok(v.map_or(No, Value)),
                        None if st.folds.may_request(st.forced.is_some()) => {
                            if self.no_r_code {
                                return Err(Need::Handoff(crate::purity::Reason::Force));
                            }
                            Ok(Pending(st.folds.request(crate::fold::FoldReq { call: e, fun: ffun, args })))
                        }
                        None => Ok(No),
                    }
                }
                PROMSXP | BCODESXP => Err(Need::Fail),
                _ => {
                    // (constantFold's checkConst, cmp.R:498)
                    if cenv.routes() {
                        crate::purity::literal(cx, e)?;
                    }
                    Ok(if cenv::check_const(cx, e) { Value(e) } else { No })
                }
            }
        }
    }

    /// The primitive a call's function symbol names in base, if the VM
    /// inlines it.
    ///
    /// # Safety
    /// `f` is live.
    unsafe fn known(&self, f: Sexp) -> Option<Known> {
        // SAFETY: the caller's contract.
        if unsafe { f.typ() } != SYMSXP {
            return None;
        }
        // SAFETY: a live symbol (checked above).
        let off = unsafe { self.st.by_sym.get(f) }?;
        match self.st.defs[off].kind {
            Kind::Special(s) => Some(Known::Special(s, off)),
            // (bcEval's scalar math is the `Bc` profile's alone: `eval` calls
            // the builtin)
            Kind::Builtin(_, Inline::None | Inline::Math1(_)) => None,
            Kind::Builtin(_, inl) => Some(Known::Inline(inl, off)),
            Kind::Fn(_) => Some(Known::Fn(off)),
        }
    }

    /// A call. `e` is a LANGSXP.
    ///
    /// # Safety
    /// As for [`Comp::expr`].
    unsafe fn call(&mut self, e: Sexp, dst: Reg, d: u16, tail: Tail) -> Result<(), Need> {
        if self.bc.is_some() {
            // SAFETY: the caller's contract.
            return unsafe { self.bc_call(e, dst, d, tail) };
        }
        // SAFETY: the caller's contract: a live call.
        let (f, args) = unsafe { (e.car(), e.cdr()) };
        // SAFETY: as above.
        let Some(known) = (unsafe { self.known(f) }) else {
            // SAFETY: as above.
            return unsafe { self.generic_call(e, dst, d, true) };
        };
        // the guard is the call's evaluation point
        let off = match known {
            Known::Special(_, o) | Known::Inline(_, o) | Known::Fn(o) => o,
        };
        let prim = self.st.objs[off].bind(self.cx).sexp();
        // eval's check_stack_balance for the builtin or special: its top
        // saved by the guard, compared when its code is done (not for one
        // that evaluates nothing, or never returns)
        let checked = !matches!(
            known,
            Known::Special(
                Special::Function
                    | Special::Quote
                    | Special::Missing
                    | Special::Break
                    | Special::Next
                    | Special::Return,
                _
            )
        );
        let save = checked.then(|| self.alloc());
        let mut g = Ins::new(Op::Guard);
        g.e = self.k(f);
        g.c = self.k(prim);
        g.a = save.unwrap_or(0);
        let g = self.at_depth(g, d, false);
        let guard = self.emit(g);
        let mark = self.next;
        let p = self.pp;
        self.site_save = save.unwrap_or(0);
        // SAFETY: as above.
        unsafe {
            match known {
                Known::Special(s, _) => self.special(s, e, args, dst, d, tail)?,
                Known::Inline(inl, _) => self.inline_builtin(inl, prim, e, args, dst, d, tail, None)?,
                Known::Fn(_) => {
                    // eval's SPECIALSXP case: the special sets R_Visible
                    let mut i = Ins::new(Op::SpecialFn);
                    i.a = dst;
                    i.e = self.k(e);
                    i.c = self.k(prim);
                    i.fl |= F_DEPTH;
                    i.d = d;
                    self.emit(i);
                }
            }
        }
        self.free_to(mark);
        if let Some(r) = save {
            // `save` is taken after eval's PROTECT(op)
            self.pp_check(r, p + 1, prim);
            self.free_to(r);
        }
        let j = self.emit(Ins::new(Op::Jmp));
        let generic = self.pc();
        self.patch(guard, generic);
        // SAFETY: as above.
        unsafe { self.generic_call(e, dst, d, false)? };
        let end = self.pc();
        self.patch(j, end);
        Ok(())
    }

    /// A call under the `Bc` profile: cmp.R's `cmpCall`. A base function
    /// that `getInlineInfo` inlines is compiled by its handler, frozen or
    /// behind a `BASEGUARD` ([`Op::BaseGuard`]) whose failure evaluates the
    /// call as the AST does; anything else is the generic call.
    ///
    /// # Safety
    /// As for [`Comp::expr`].
    // R: cmp.R:cmpCall, tryInline
    unsafe fn bc_call(&mut self, e: Sexp, dst: Reg, d: u16, tail: Tail) -> Result<(), Need> {
        // SAFETY: the caller's contract: a live call.
        let (f, args) = unsafe { (e.car(), e.cdr()) };
        // SAFETY: as above; the compile environment's frames are live.
        let info = unsafe {
            if f.typ() == SYMSXP {
                self.bc.as_ref().unwrap().inline_info(self.cx, self.st, f, true, cenv::Table::Inline)?
            } else {
                None
            }
        };
        let Some(info) = info else {
            // SAFETY: as above.
            return unsafe { self.uninlined_call(e, dst, d) };
        };
        // SAFETY: as above.
        let Some(h) = (unsafe { self.handler(f, e)? }) else {
            // SAFETY: as above.
            return unsafe { self.uninlined_call(e, dst, d) };
        };
        let guard = info.guard.then(|| {
            let mut g = Ins::new(Op::BaseGuard);
            g.e = self.k(e);
            // (a register for the function the guard finds)
            g.a = self.alloc();
            self.free_to(g.a);
            self.emit(g)
        });
        let mark = self.next;
        // SAFETY: as above.
        unsafe {
            match h {
                Handler::Known(Known::Inline(inl, off)) => {
                    let prim = self.st.objs[off].bind(self.cx).sexp();
                    self.inline_builtin(inl, prim, e, args, dst, d, tail, guard)?
                }
                Handler::Known(Known::Fn(_)) if f == self.st.syms.switch && self.bc_switch(e, dst, d, tail)? => {}
                Handler::Known(Known::Fn(_))
                    if (f == self.st.syms.subset || f == self.st.syms.subset2) && self.bc_subset(f, e, dst, d)? => {}
                Handler::Known(Known::Fn(_)) if f == self.st.syms.dollar && self.bc_dollar(e, dst, d)? => {}
                Handler::Known(Known::Fn(off)) if self.st.defs[off].name == "log" && self.bc_log(e, dst, d)? => {}
                Handler::Known(Known::Fn(off) | Known::Special(Special::Quote, off)) => {
                    // (`cmpSpecial`: `ci <- cb$putconst(call)`, shared as
                    // for `Op::Call` below; `quote` also routes here to keep
                    // live RTRACE(quote) matching bctrans.rs:CALLSPECIAL)
                    let prim = self.st.objs[off].bind(self.cx).sexp();
                    let mut i = Ins::new(Op::SpecialFn);
                    i.a = dst;
                    i.e = self.kv(e);
                    i.c = self.k(prim);
                    i.fl |= F_DEPTH;
                    i.d = d;
                    self.emit(i);
                }
                Handler::Known(Known::Special(s, _)) => self.special(s, e, args, dst, d, tail)?,
                Handler::SimpleInternal { inner, internal } => {
                    self.builtin_args_call(Op::Internal, internal, inner, inner.cdr(), dst, d, false, true)?;
                    // the expression bcEval is at: the wrapper's call
                    // (cmpSimpleInternal sets no location of its own)
                    let ke = self.k(e);
                    self.set_internal_site(ke);
                }
                Handler::Local(ee) => self.call(ee, dst, d, tail)?,
                Handler::Builtin { prim, tags, getbuiltin } => {
                    // R: eval.c:7952 (GETBUILTIN traces live RTRACE before
                    // argument evaluation; matches bctrans.rs:GETBUILTIN.
                    // Dedicated opcodes such as ISNULL/SEQLEN/DOTCALL do not.)
                    if getbuiltin {
                        if let Some(g) = guard {
                            self.ins[g].c = 1;
                        } else {
                            self.emit_prim_trace(f, prim);
                        }
                    }
                    // where cmp.R's handler compiles the first argument
                    // (`.Call`'s, cmpPrim1's, cmpPrim2's: in the call's
                    // context, where cmpBuiltinArgs puts each in an
                    // argument context)
                    let a = self.arglist(args);
                    let name = cenv::name(self.cx, f);
                    let named = a.iter().any(|&(_, t)| t != self.nil());
                    let first_kept = shape::Handler::of(name).goto(name, a.len(), true, named).kept(0);
                    self.builtin_args_call(Op::CallBuiltin, prim, e, args, dst, d, first_kept, tags)?
                }
            }
        }
        if let Some(g) = guard {
            self.free_to(mark);
            let j = self.emit(Ins::new(Op::Jmp));
            let generic = self.pc();
            self.patch(g, generic);
            // the guard failed: `eval(expr, rho)`, the AST's call (its
            // arguments the AST's promises)
            let mut ev = Ins::new(Op::EvalConst);
            ev.a = dst;
            ev.e = self.k(e);
            self.emit(ev);
            let end = self.pc();
            self.patch(j, end);
        }
        Ok(())
    }

    /// A call `bc_call` does not inline (`tryInline` false), compiled as a
    /// call. In a routed compile ([`crate::purity`]) first cmpCall's check
    /// of it (cmp.R:1143-1153): for a function named by a symbol that is no
    /// local variable (`findLocVar`), `findFunDef`'s `get()` of its binding
    /// (an active binding runs: a hand-off; a lazy binding is forced: the
    /// promise is set aside for the routing to force between tries, or to
    /// hand off for, [`crate::fold::Folds::defer_force`]); for a
    /// definition, `checkCall` ([`Comp::check_call`]). robigo-rt's own
    /// compile makes no such check (it reads nothing to compile a call).
    ///
    /// # Safety
    /// As for [`Comp::expr`].
    // R: cmp.R:cmpCall, findFunDef, checkCall
    unsafe fn uninlined_call(&mut self, e: Sexp, dst: Reg, d: u16) -> Result<(), Need> {
        let (cx, st) = (self.cx, self.st);
        // SAFETY: the caller's contract: a live call; the compile
        // environment's frames are live.
        unsafe {
            let f = e.car();
            let cenv = self.bc.as_ref().unwrap();
            if cenv.routes() && f.typ() == SYMSXP {
                match cenv.fun_def(cx, f) {
                    Ok(Some(def)) => self.check_call(def, e)?,
                    // (notifyLocalFun, notifyUndefFun: suppressed)
                    Ok(None) => {}
                    Err(Need::Force(p)) if crate::purity::lazy_load_fetch(cx, st, p) => {
                        if self.no_r_code {
                            return Err(Need::Handoff(crate::purity::Reason::Force));
                        }
                        st.folds.defer_force(p);
                    }
                    Err(Need::Force(_)) => return Err(Need::Handoff(crate::purity::Reason::Force)),
                    Err(n) => return Err(n),
                }
            }
            self.generic_call(e, dst, d, true)
        }
    }

    /// `checkCall(def, call)` in a routed compile (cmp.R:1244-1262), for
    /// what it can show: `match.call(def, call)` warns of each partial match
    /// under `options(warnPartialMatchArgs = TRUE)`, and its error (a call
    /// that does not match the formals) is a condition, which `tryCatch`
    /// takes after `conditionMessage()` dispatched on it: either hands the
    /// compile off. A primitive's formals are those `args(def)` gives
    /// ([`Comp::primitive_args`]); a call with `...`, or a primitive
    /// `args()` gives no closure for, is not checked (`NA`).
    ///
    /// # Safety
    /// `def` and `call` are live.
    // R: cmp.R:checkCall
    unsafe fn check_call(&self, def: Sexp, call: Sexp) -> Result<(), Need> {
        let (cx, st) = (self.cx, self.st);
        // SAFETY: the caller's contract.
        unsafe {
            let formals = match def.typ() {
                CLOSXP => def.car(),
                BUILTINSXP | SPECIALSXP => match self.primitive_args(def)? {
                    Some(f) => f,
                    None => return Ok(()),
                },
                _ => return Ok(()),
            };
            let args = cenv::elements(cx, call, true);
            if args.iter().any(|&(a, _)| a == st.syms.dots) {
                return Ok(());
            }
            let nil = cx.nil().sexp();
            if cx.warn_partial_match_args() && args.iter().any(|&(_, t)| t != nil) {
                return Err(Need::Handoff(crate::purity::Reason::CheckCall));
            }
            if crate::args::match_static(cx, formals, call).is_none() {
                return Err(Need::Handoff(crate::purity::Reason::CheckCall));
            }
            Ok(())
        }
    }

    /// The formals of `args(def)` for primitive `def` (`do_args`): those of
    /// the function base's `.ArgsEnv` binds to its name, else of the one
    /// `.GenericArgsEnv` binds; None when neither binds a closure (`args()`
    /// gives NULL or no closure: checkCall's `NA`). The two environments are
    /// read as `R_findVarInFrame` reads them (a lazy binding's promise is
    /// forced, as `do_args` evaluates it: a lazy-load fetch deferred to the
    /// compile's loop, which retries; another promise hands off).
    ///
    /// # Safety
    /// `def` is a live primitive.
    // R: builtin.c:do_args
    unsafe fn primitive_args(&self, def: Sexp) -> Result<Option<Sexp>, Need> {
        let (cx, st) = (self.cx, self.st);
        // SAFETY: the caller's contract; base's environment and what it
        // binds are live.
        unsafe {
            let Some(name) = crate::prims::prim_name(cx, Ref::from_sexp(def, cx)) else { return Ok(None) };
            // Ok(Err(())): a lazy-load fetch to force first, deferred
            let read = |env: Sexp, name: &[u8]| match cenv::binding_value(cx, env, name) {
                Err(Need::Force(p)) if crate::purity::lazy_load_fetch(cx, st, p) => {
                    if self.no_r_code {
                        return Err(Need::Handoff(crate::purity::Reason::Force));
                    }
                    st.folds.defer_force(p);
                    Ok(Err(()))
                }
                Err(Need::Force(_)) => Err(Need::Handoff(crate::purity::Reason::Force)),
                Err(e) => Err(e),
                Ok(v) => Ok(Ok(v)),
            };
            for table in [b".ArgsEnv".as_slice(), b".GenericArgsEnv"] {
                let env = match read(cx.base_env().sexp(), table)? {
                    Ok(Some(e)) if e.typ() == ENVSXP => e,
                    Err(()) => return Ok(None),
                    // (base without the table is not GNU R's)
                    Ok(_) => return Err(Need::Handoff(crate::purity::Reason::Run)),
                };
                match read(env, name.as_bytes())? {
                    Ok(Some(f)) if f.typ() == CLOSXP => return Ok(Some(f.car())),
                    // (`.ArgsEnv`'s duplicate of something else is no closure)
                    Ok(Some(_)) | Err(()) => return Ok(None),
                    Ok(None) => {}
                }
            }
            Ok(None)
        }
    }

    /// cmp.R's inline handler for the base function `f` of call `e`
    /// (`getInlineHandler(name, "base")`), when it compiles the call: None
    /// when there is none or it declines (the call is compiled as a call).
    ///
    /// # Safety
    /// As for [`Comp::expr`]; `f` is a symbol.
    unsafe fn handler(&mut self, f: Sexp, e: Sexp) -> Result<Option<Handler>, Need> {
        let st = self.st;
        // what the call's shape decides first: cmp.R's handler stops (an
        // error: Need::Fail), or declines it
        // SAFETY: the caller's contract.
        let h = unsafe { shape::Handler::of(cenv::name(self.cx, f)) };
        // SAFETY: as above.
        let shape = unsafe { shape::verdict(self.cx, st, self.bc.as_ref().unwrap(), h, e)? };
        if shape == shape::Shape::Decline {
            return Ok(None);
        }
        // (the arguments' tags in the code: none where the handler's own
        // code has none)
        let tags = !(shape == shape::Shape::Go && h.tags() == shape::Tags::Dropped);
        let missing = self.cx.missing_arg().sexp();
        let dots = st.syms.dots;
        // `::` and `:::` (closures of GNU R's base, robigo-rt's specials):
        // cmpMultiColon calls the function with the two names as strings
        // (cmpCallSymFun: GETFUN, the constant arguments, CALL of the call),
        // or declines and the call is the generic one; either way the IR's
        // generic call of the call (whose arguments it reads from the call)
        // R: cmp.R:cmpMultiColon, cmpCallSymFun
        if f == st.syms.double_colon || f == st.syms.triple_colon {
            return Ok(None);
        }
        // `.Internal` of a builtin internal: cmpDotInternalCall's cmpBuiltin,
        // which declines for `...` or an empty argument of the inner call
        // (then the call is the generic one)
        // R: cmp.R:cmpDotInternalCall, cmpBuiltin
        if f == st.syms.dot_internal {
            // SAFETY: the caller's contract: a live call.
            let inner = unsafe { cenv::elements(self.cx, e, true) };
            // (`e[[2]]`, any more arguments ignored)
            if let Some(&(ic, _)) = inner.first()
                && self.builtin_internal_call(ic)
                // SAFETY: a live part of the call.
                && unsafe { cenv::elements(self.cx, ic, true) }.iter().any(|&(a, _)| a == dots || a == missing)
            {
                return Ok(None);
            }
        }
        // the primitives the VM inlines: cmp.R's handlers of the language
        // functions, `cmpSpecial`'s and `cmpBuiltin`'s for the others
        // SAFETY: `f` is a live object of the source.
        let off = unsafe { st.by_sym.get(f) }.filter(|&o| !st.defs[o].internal());
        if let Some(off) = off {
            match st.defs[off].kind {
                Kind::Special(s) => return Ok(Some(Handler::Known(Known::Special(s, off)))),
                Kind::Fn(_) => return Ok(Some(Handler::Known(Known::Fn(off)))),
                Kind::Builtin(_, Inline::None) => {}
                Kind::Builtin(_, inl) => return Ok(Some(Handler::Known(Known::Inline(inl, off)))),
            }
        }
        // SAFETY: the caller's contract.
        let args = unsafe { cenv::elements(self.cx, e, true) };
        if f == st.syms.local {
            // R: cmp.R:setInlineHandler("local"): `(function() e[[2]])()`
            if args.len() != 1 {
                return Ok(None);
            }
            let nil = self.nil();
            // SAFETY: live objects of the source and fresh nodes; nothing
            // collects in this interval.
            let ee = unsafe {
                // (with cmp.R's fourth element, a NULL srcref)
                let l = self.cx.alloc_node_raw(LISTSXP, nil, nil, nil)?;
                let l = self.cx.alloc_node_raw(LISTSXP, args[0].0, l, nil)?;
                let l = self.cx.alloc_node_raw(LISTSXP, nil, l, nil)?;
                let fun = self.cx.alloc_node_raw(LANGSXP, st.syms.function, l, nil)?;
                self.cx.alloc_node_raw(LANGSXP, fun, nil, nil)?
            };
            return Ok(Some(Handler::Local(ee)));
        }
        // SAFETY: a symbol.
        if unsafe { cenv::safe_internal(self.cx, f) }.is_some() {
            // SAFETY: as above.
            return unsafe { self.simple_internal(f, e, &args) };
        }
        // cmp.R's default handlers, set for every name of base by the type
        // of its binding in GNU R's base when the compiler was built:
        // `cmpSpecial` for a special (a row of the registry's table that
        // names.c makes one: `rep`), `cmpBuiltin` for a builtin (declining
        // for `...` or an empty argument). A name bound to a primitive of
        // another name is that primitive's ([`cenv::PRIMITIVE_ALIASES`]:
        // `as.numeric`, base's `as.double`).
        // R: cmp.R:local() (setInlineHandler(s, cmpSpecial), setInlineHandler(b, cmpBuiltin)), cmpBuiltin
        // SAFETY: a symbol.
        let alias = unsafe { cenv::alias_of(self.cx, f) }.and_then(|t| st.defs.iter().position(|d| d.name == t));
        // (an alias is its primitive's, before a row of its own name:
        // robigo-rt's table has an `is.name`, GNU R's base binds
        // `is.symbol` to the name)
        if let Some(o) = alias.or(off) {
            let prim = st.objs[o].bind(self.cx).sexp();
            // SAFETY: a live primitive of this isolate.
            let t = unsafe { prim.typ() };
            if t == SPECIALSXP && matches!(st.defs[o].kind, Kind::Builtin(..)) {
                return Ok(Some(Handler::Known(Known::Fn(o))));
            }
            // (a name of its own: base's binding is the builtin itself)
            let own = || {
                // SAFETY: base's frame and a symbol.
                let b = unsafe { self.base_binding(f) };
                b == Some(prim)
            };
            if t == BUILTINSXP && st.defs[o].eval % 10 == 1 && (alias.is_some() || own()) {
                if args.iter().any(|&(a, _)| a == dots || a == missing) {
                    return Ok(None);
                }
                return Ok(Some(Handler::Builtin { prim, tags, getbuiltin: shape == shape::Shape::Call }));
            }
        }
        Ok(None)
    }

    /// Whether `ee` (`.Internal`'s argument) is a call of a builtin internal
    /// by names.c, whatever robigo-rt's object (`cbind`'s is a special
    /// there, eval 10): cmp.R's `.Internal(is.builtin.internal(sym))`.
    // R: cmp.R:cmpDotInternalCall, names.c:do_is_builtin_internal
    fn builtin_internal_call(&self, ee: Sexp) -> bool {
        // SAFETY: a live part of the source; a symbol's internal is
        // R_NilValue or a primitive of this isolate.
        unsafe {
            ee.typ() == LANGSXP
                && ee.car().typ() == SYMSXP
                && matches!(self.cx.internal_raw(ee.car()).typ(), BUILTINSXP | SPECIALSXP)
                && self.st.defs[crate::prims::offset(self.cx.internal_raw(ee.car()))].eval % 10 == 1
        }
    }

    /// cmp.R's inline handler for `switch`: `EXPR` (the first argument,
    /// whatever its tag) compiled, then [`Op::Switch`] and its jump tables,
    /// the code of the alternatives after them: an empty one of a numeric
    /// switch is `stop("empty alternative in numeric switch")`, the
    /// default NULL (invisible in tail position). False when cmp.R calls
    /// the special instead (`cmpSpecial`: no `EXPR`, `...` among the
    /// arguments, more than one unnamed alternative).
    ///
    /// # Safety
    /// As for [`Comp::expr`]; `e` is a call of `switch`.
    // R: cmp.R:setInlineHandler("switch"), findActionIndex
    unsafe fn bc_switch(&mut self, e: Sexp, dst: Reg, d: u16, tail: Tail) -> Result<bool, Need> {
        let (cx, st) = (self.cx, self.st);
        let (nil, missing) = (self.nil(), cx.missing_arg().sexp());
        // SAFETY: the caller's contract.
        let args = unsafe { cenv::elements(cx, e, true) };
        if args.is_empty() || args.iter().any(|&(a, _)| a == st.syms.dots) {
            return Ok(false);
        }
        let cases = &args[1..];
        let miss: Vec<bool> = cases.iter().map(|&(a, _)| a == missing).collect();
        // names(cases), "" for an untagged one; `switch(x, 1)`'s is ""
        let tag_name = |t: Sexp| {
            if t == nil {
                return cx.blank_string().as_ref().sexp();
            }
            // SAFETY: a tag is a symbol: its PRINTNAME, the isolate's CHARSXP.
            unsafe { cx.printname_raw(t) }
        };
        let mut nm: Option<Vec<Sexp>> =
            cases.iter().any(|&(_, t)| t != nil).then(|| cases.iter().map(|&(_, t)| tag_name(t)).collect());
        if nm.is_none() && cases.len() == 1 {
            nm = Some(vec![cx.blank_string().as_ref().sexp()]);
        }
        let blank = |c: Sexp| {
            // SAFETY: CHARSXPs.
            unsafe { robigo_rtcore::Ref::from_sexp(c, cx) }.as_char().is_some_and(|c| c.bytes().is_empty())
        };
        let have_dflt = match &nm {
            Some(nm) => {
                let ndflt = nm.iter().filter(|&&c| blank(c)).count();
                if ndflt > 1 {
                    // "punt back to interpreted version for now to get
                    // runtime error message for multiple defaults"
                    return Ok(false);
                }
                ndflt > 0
            }
            None => false,
        };
        // the labels: each alternative's (the empty ones share one), then
        // the default's
        const MISS: usize = usize::MAX;
        let n = cases.len();
        let dflt = n;
        let labels: Vec<usize> = (0..=n).map(|i| if i < n && miss[i] { MISS } else { i }).collect();
        // the character table: each name's label (`findActionIndex`: the
        // first alternative from its first occurrence on that is not
        // empty), the default "" last
        let mut table: Vec<(Sexp, usize)> = Vec::new();
        if let Some(nm) = &nm {
            let same = |a: Sexp, b: Sexp| {
                // SAFETY: CHARSXPs.
                let (a, b) = unsafe { (robigo_rtcore::Ref::from_sexp(a, cx), robigo_rtcore::Ref::from_sexp(b, cx)) };
                a.as_char().map(|c| c.bytes()) == b.as_char().map(|c| c.bytes())
            };
            let action = |name: Sexp| {
                let start = nm.iter().position(|&c| same(c, name)).unwrap();
                (start..n).find(|&i| !miss[i]).unwrap_or(n)
            };
            for &c in nm {
                if !blank(c) && !table.iter().any(|&(u, _)| same(u, c)) {
                    table.push((c, labels[action(c)]));
                }
            }
            let blank_s = cx.blank_string().as_ref().sexp();
            table.push((blank_s, if have_dflt { labels[action(blank_s)] } else { dflt }));
        }
        // EXPR
        let r = self.alloc();
        // SAFETY: the caller's contract.
        unsafe { self.expr(args[0].0, r, d + 1, Tail::No)? };
        let names = if table.is_empty() {
            nil
        } else {
            let v = cx.alloc_vector_raw(STRSXP, table.len())?;
            for (i, &(c, _)) in table.iter().enumerate() {
                // SAFETY: a fresh vector; CHARSXPs of the source or the
                // blank string.
                unsafe { v.set_elt(i, c) };
            }
            v
        };
        let mut sw = Ins::new(Op::Switch);
        sw.b = r;
        sw.e = self.k(e);
        sw.c = self.k(names);
        sw.f = u16::try_from(labels.len()).unwrap_or_else(|_| {
            self.too_large.get_or_insert("a 'switch' of more than 65535 alternatives");
            0
        });
        self.emit(sw);
        self.free_to(r);
        let tabs = self.pc();
        for _ in 0..table.len() + labels.len() {
            self.emit(Ins::new(Op::Jmp));
        }
        // the code of each label, and the jumps to the end
        let mut at = vec![0usize; n + 1];
        let mut miss_at = 0;
        let mut ends = Vec::new();
        if miss.iter().any(|&m| m) {
            miss_at = self.pc();
            let stop = cx.install(b"stop")?.as_ref().sexp();
            let m = cx.mk_char(b"empty alternative in numeric switch", robigo_rtcore::Encoding::Native)?;
            let msg = cx.alloc_vector_raw(STRSXP, 1)?;
            // SAFETY: fresh objects; nothing collects in this interval.
            let call = unsafe {
                msg.set_elt(0, m.as_ref().sexp());
                let a = cx.alloc_node_raw(LISTSXP, msg, nil, nil)?;
                cx.alloc_node_raw(LANGSXP, stop, a, nil)?
            };
            // (rooted by the pool: the call's code keeps it)
            self.k(call);
            // SAFETY: a fresh call.
            unsafe { self.expr(call, dst, d + 1, tail)? };
            // (it does not return: the default follows, as in cmp.R; in
            // tail position cmp.R's call RETURNs, a jump to the end)
            if tail.is_tail() {
                ends.push(self.emit(Ins::new(Op::Jmp)));
            }
        }
        at[dflt] = self.pc();
        self.ld_nil(dst, tail.ret() || self.vis_all);
        if tail.is_tail() {
            self.set_vis(false);
        }
        ends.push(self.emit(Ins::new(Op::Jmp)));
        for (i, &(a, _)) in cases.iter().enumerate() {
            if !miss[i] {
                at[i] = self.pc();
                // SAFETY: the caller's contract.
                unsafe { self.expr(a, dst, d + 1, tail)? };
                ends.push(self.emit(Ins::new(Op::Jmp)));
            }
        }
        let end = self.pc();
        for j in ends {
            self.patch(j, end);
        }
        let target = |l: usize| if l == MISS { miss_at } else { at[l] };
        for (j, &(_, l)) in table.iter().enumerate() {
            self.patch(tabs + j, target(l));
        }
        for (j, &l) in labels.iter().enumerate() {
            self.patch(tabs + table.len() + j, target(l));
        }
        Ok(true)
    }

    /// cmp.R's inline handlers for `[` and `[[` (`cmpSubsetDispatch`, or
    /// for `...`, an empty argument, a tag or no index `cmpDispatch`): the
    /// object compiled, then [`Op::StartSubset`] (dispatch), the indices
    /// compiled (`cmpIndices`, `cmpBuiltinArgs(missingOK = TRUE)`: an empty
    /// one R_MissingArg, a symbol read by `GETVAR_MISSOK`), then
    /// [`Op::DfltSubset`]. False when cmp.R calls the special instead
    /// (`cmpSpecial`: `...`, no object).
    ///
    /// # Safety
    /// As for [`Comp::expr`]; `e` is a call of `f`, `[` or `[[`.
    // R: cmp.R:setInlineHandler("["), setInlineHandler("[["), cmpSubsetDispatch, cmpDispatch, cmpIndices
    unsafe fn bc_subset(&mut self, f: Sexp, e: Sexp, dst: Reg, d: u16) -> Result<bool, Need> {
        let (cx, st) = (self.cx, self.st);
        let (nil, missing) = (self.nil(), cx.missing_arg().sexp());
        // SAFETY: the caller's contract.
        let args = unsafe { cenv::elements(cx, e, true) };
        let named = args.iter().any(|&(_, t)| t != nil);
        if args.iter().any(|&(a, _)| a == st.syms.dots) || args.is_empty() || args[0].0 == missing {
            return Ok(false);
        }
        let n = args.len();
        let base = self.alloc_n(if named { 2 * n } else { n });
        // (cmp(oe, cb, ncntxt), make.argContext as the indices)
        // SAFETY: the caller's contract.
        self.arg_context(|c| unsafe { c.expr(args[0].0, base, d + 1, Tail::No) })?;
        let mut start = Ins::new(Op::StartSubset);
        start.a = dst;
        start.b = base;
        start.e = self.k(e);
        start.c = 1 + (f == st.syms.subset2) as u16;
        let start = self.emit(start);
        for (j, &(a, _)) in args.iter().enumerate().skip(1) {
            // SAFETY: as above.
            self.arg_context(|c| unsafe { c.missok_arg(a, base + j as Reg, d + 1) })?;
        }
        if named {
            // (STARTSUBSET's SETCALLARG_TAG of the object, then
            // cmpBuiltinArgs' tags)
            for (j, &(_, t)) in args.iter().enumerate() {
                let mut l = Ins::new(Op::LdConst);
                l.a = base + (n + j) as Reg;
                l.e = self.k(t);
                self.emit(l);
            }
        }
        let mut df = Ins::new(Op::DfltSubset);
        df.a = dst;
        df.b = base;
        df.c = n as u16;
        df.e = self.k(e);
        df.g = 1 + (f == st.syms.subset2) as u16;
        if named {
            df.fl |= F_NAMES;
        }
        self.emit(df);
        let end = self.pc();
        self.patch(start, end);
        self.free_to(base);
        Ok(true)
    }

    /// An argument compiled with `missingOK` (`cmpIndices`'
    /// `cmp(indices[[i]], cb, cntxt, TRUE)`, `cmpBuiltinArgs(missingOK =
    /// TRUE)`): an empty argument is R_MissingArg (`DOMISSING`), a symbol
    /// that does not fold is read by `GETVAR_MISSOK`.
    ///
    /// # Safety
    /// As for [`Comp::expr`].
    // R: cmp.R:cmpSym, cmpBuiltinArgs
    unsafe fn missok_arg(&mut self, a: Sexp, r: Reg, d: u16) -> Result<(), Need> {
        let missing = self.cx.missing_arg().sexp();
        if a == missing {
            let mut l = Ins::new(Op::LdConst);
            l.a = r;
            l.e = self.k(missing);
            self.emit(l);
            return Ok(());
        }
        // SAFETY: the caller's contract.
        unsafe {
            if a.typ() == SYMSXP && self.constant_fold(a)?.is_none() {
                self.check_sym(a)?;
                let mut i = Ins::new(Op::GetVarMissOk);
                i.a = r;
                i.e = self.k(a);
                // (bcEval's GETVAR_MISSOK sets R_Visible as GETVAR does:
                // in a `for` under `return()`, decision 98's every value op)
                // R: eval.c:bcEval (GETVAR_MISSOK, DO_GETVAR)
                if self.vis_all {
                    i.fl |= F_VIS;
                }
                let i = self.at_depth(i, d, false);
                self.emit(i);
                return Ok(());
            }
            self.expr(a, r, d, Tail::No)
        }
    }

    /// cmp.R's inline handler for `log`: the argument (and the base)
    /// compiled, then [`Op::Math1`]'s `LOG` (`LOGBASE`), `log`'s evaluated
    /// form its slow path. False when cmp.R calls the special instead
    /// (`...` or an empty argument, a name, not one or two arguments).
    ///
    /// # Safety
    /// As for [`Comp::expr`]; `e` is a call of `log`.
    // R: cmp.R:setInlineHandler("log")
    unsafe fn bc_log(&mut self, e: Sexp, dst: Reg, d: u16) -> Result<bool, Need> {
        let (cx, st) = (self.cx, self.st);
        let (nil, missing) = (self.nil(), cx.missing_arg().sexp());
        // SAFETY: the caller's contract.
        let args = unsafe { cenv::elements(cx, e, true) };
        if args.is_empty() || args.len() > 2 || args.iter().any(|&(a, t)| a == st.syms.dots || a == missing || t != nil)
        {
            return Ok(false);
        }
        let n = args.len();
        let r = self.alloc_n(n);
        for (j, &(a, _)) in args.iter().enumerate() {
            // (the base in make.argContext, the argument not)
            if j > 0 {
                // SAFETY: the caller's contract.
                self.arg_context(|c| unsafe { c.expr(a, r + j as Reg, d + 1, Tail::No) })?;
            } else {
                // SAFETY: the caller's contract.
                unsafe { self.expr(a, r + j as Reg, d + 1, Tail::No)? };
            }
        }
        let kind = if n == 1 { crate::ir::MATH_LOG } else { crate::ir::MATH_LOGBASE };
        self.math1_op(e, None, dst, r, n as u16, kind, d);
        self.free_to(r);
        Ok(true)
    }

    /// [`Op::Math1`] of kind `kind` on the `n` operands from `x` for the
    /// call `e`, the builtin `prim` its slow path (None: `log`'s), the
    /// value into `dst`.
    #[allow(clippy::too_many_arguments)]
    fn math1_op(&mut self, e: Sexp, prim: Option<Sexp>, dst: Reg, x: Reg, n: u16, kind: u16, d: u16) {
        let mut i = Ins::new(Op::Math1);
        i.a = dst;
        i.b = x;
        i.c = n;
        i.e = self.k(e);
        i.f = prim.map_or(0, |p| self.k(p));
        i.g = kind;
        i.fl |= F_DEPTH;
        i.d = d;
        self.emit(i);
    }

    /// cmp.R's inline handler for `$`: the object compiled, then
    /// [`Op::Dollar`] with the member as a symbol (a string member one of
    /// its name). False when cmp.R calls the special instead (`...`, not
    /// two arguments, a member that is no name).
    ///
    /// # Safety
    /// As for [`Comp::expr`]; `e` is a call of `$`.
    // R: cmp.R:setInlineHandler("$")
    unsafe fn bc_dollar(&mut self, e: Sexp, dst: Reg, d: u16) -> Result<bool, Need> {
        let cx = self.cx;
        // SAFETY: the caller's contract.
        let args = unsafe { cenv::elements(cx, e, true) };
        if args.iter().any(|&(a, _)| a == self.st.syms.dots) || args.len() != 2 {
            return Ok(false);
        }
        let m = args[1].0;
        // SAFETY: a live object of the source.
        let mr = unsafe { robigo_rtcore::Ref::from_sexp(m, cx) };
        let sym = match mr.as_vector::<robigo_rtcore::Char<'_>>() {
            Some(v) if mr.sexptype() == STRSXP && v.len() == 1 => {
                let c = v.get(0);
                if c.as_ref().sexp() == cx.na_string().as_ref().sexp() {
                    // `e[[3]] != ""` is NA: `if (NA)`, a compiler error
                    return Err(Need::Fail);
                }
                if c.bytes().is_empty() {
                    m
                } else {
                    // `as.name(e[[3]])`: installTrChar, its warning kept for
                    // the end of the compile, its error cmp.R's (no compile)
                    // R: cmp.R:setInlineHandler("$"); sysutils.c:installTrChar
                    // SAFETY: a live CHARSXP of the source.
                    match unsafe { cenv::install_tr(cx, c.as_ref().sexp())? } {
                        Ok((sym, w)) => {
                            if let Some(w) = w {
                                self.st.compile_warnings.push(cenv::CompileWarning::Member, w);
                            }
                            sym
                        }
                        Err((_, w)) => {
                            if let Some(w) = w {
                                self.st.compile_warnings.push(cenv::CompileWarning::Member, w);
                            }
                            return Err(Need::Fail);
                        }
                    }
                }
            }
            _ => m,
        };
        // SAFETY: a live object.
        if unsafe { sym.typ() } != SYMSXP {
            return Ok(false);
        }
        let r = self.alloc();
        // (make.argContext)
        // SAFETY: the caller's contract.
        self.arg_context(|c| unsafe { c.expr(args[0].0, r, d + 1, Tail::No) })?;
        let mut i = Ins::new(Op::Dollar);
        i.a = dst;
        i.b = r;
        i.e = self.k(e);
        i.c = self.k(sym);
        self.emit(i);
        self.free_to(r);
        Ok(true)
    }

    /// Base's binding of `sym`, raw.
    ///
    /// # Safety
    /// `sym` is a symbol.
    unsafe fn base_binding(&self, sym: Sexp) -> Option<Sexp> {
        let cx = self.cx;
        // SAFETY: the caller's contract; base is immortal.
        let s = unsafe { robigo_rtcore::Ref::from_sexp(sym, cx) }.as_sym()?;
        let e = crate::dispatch::env_ref(cx.base_env())?;
        match cx.frame_binding(e, s) {
            robigo_rtcore::Lookup::Bound(b) => match b.get(cx) {
                robigo_rtcore::BindingValue::Value(v) => Some(v.sexp()),
                _ => None,
            },
            _ => None,
        }
    }

    /// `cmpSimpleInternal(e, cb, cntxt)` for the call `e` of the wrapper
    /// `f` (its arguments `args`): the call replaced by the `.Internal`
    /// call the wrapper's body makes, its formals substituted by the
    /// call's arguments (matched as `match.call` matches them) or their
    /// defaults (`inlineSimpleInternalCall`), when the definition is a
    /// simple internal and the call matches it (`checkCall`).
    ///
    /// # Safety
    /// As for [`Comp::handler`].
    // R: cmp.R:cmpSimpleInternal, inlineSimpleInternalCall, checkCall, cmpDotInternalCall, cmpBuiltin
    unsafe fn simple_internal(&mut self, f: Sexp, e: Sexp, args: &[(Sexp, Sexp)]) -> Result<Option<Handler>, Need> {
        let st = self.st;
        let cx = self.cx;
        let nil = self.nil();
        let missing = cx.missing_arg().sexp();
        if args.iter().any(|&(a, _)| a == st.syms.dots) {
            return Ok(None);
        }
        // SAFETY: the caller's contract.
        let def = unsafe { self.bc.as_ref().unwrap().fun_def(cx, f)? };
        // checkCall's NA for a binding that is no function: `if (NA)`, a
        // compiler error
        let Some(def) = def else { return Err(Need::Fail) };
        // SAFETY: a live function.
        unsafe {
            // (its checkCall's match.call: what it can show, in a routed
            // compile)
            if self.bc.as_ref().unwrap().routes() && def.typ() == CLOSXP {
                self.check_call(def, e)?;
            }
            if def.typ() != CLOSXP {
                // (a primitive's `args()` matches or not; it is no simple
                // internal either way)
                return Ok(None);
            }
            // checkCall: match.call(def, e)
            let Some(matched) = crate::args::match_static(cx, def.car(), e) else { return Ok(None) };
            // inlineSimpleInternalCall: no empty argument
            if args.iter().any(|&(a, _)| a == missing) {
                return Ok(None);
            }
            let routes = self.bc.as_ref().unwrap().routes();
            let Some(icall) = cenv::simple_internal(cx, st, def, routes)? else { return Ok(None) };
            let forms = cenv::elements(cx, def.car(), false);
            let iargs = cenv::elements(cx, icall, true);
            let mut sub = Vec::with_capacity(iargs.len());
            for &(a, tag) in &iargs {
                let v = if a.typ() == SYMSXP {
                    // cenv[[name]]: the matched actual, else the default
                    match forms.iter().position(|&(_, t)| t == a) {
                        Some(i) => matched[i].unwrap_or(forms[i].0),
                        None => a,
                    }
                } else {
                    a
                };
                // cmpBuiltin declines an empty argument
                if v == missing || v == st.syms.dots {
                    return Ok(None);
                }
                sub.push((v, tag));
            }
            let mut l = nil;
            for &(v, tag) in sub.iter().rev() {
                l = cx.alloc_node_raw(LISTSXP, v, l, tag)?;
            }
            let ifun = icall.car();
            let inner = cx.alloc_node_raw(LANGSXP, ifun, l, nil)?;
            Ok(Some(Handler::SimpleInternal { inner, internal: cx.internal_raw(ifun) }))
        }
    }

    /// The plan of the complex assignment `lhs <- value` (or `<<-`) that
    /// cmp.R's `cmpComplexAssign` compiles
    /// ([`crate::bcassign`]): the target symbol, the getter calls of the
    /// target's nested places from the inside out, the setter calls from
    /// the outside in, each by its inline handler (`$`, `[`, `[[` and their
    /// setters, frozen when base's) or as a call. The argument expressions
    /// the calls evaluate are compiled now, with this code
    /// ([`Comp::promise_codes`]'s rule).
    ///
    /// # Safety
    /// `lhs` (a call `check_assign` accepts) and `value` are live parts of
    /// the source.
    // R: cmp.R:cmpComplexAssign, flattenPlace, cmpGetterCall, cmpSetterCall, getAssignFun
    unsafe fn bc_assign_plan(&mut self, lhs: Sexp, value: Sexp) -> Result<Sexp, Need> {
        use crate::bcassign as ba;
        let cx = self.cx;
        let st = self.st;
        let nil = self.nil();
        let tmp = st.syms.tmpval;
        // SAFETY: the caller's contract; every object made here is reached
        // from the plan, which the code's pool keeps, and nothing collects.
        unsafe {
            // getAssignedVar: the target
            let call = cx.alloc_node_raw(LANGSXP, st.syms.assign, nil, nil)?;
            let call = {
                let l = cx.alloc_node_raw(LISTSXP, lhs, nil, nil)?;
                call.set_cdr(l);
                call
            };
            let sym = cenv::assigned_var(cx, call)?;
            // flattenPlace: each place with `*tmp*` for its object
            let mut places = Vec::new();
            let mut orig = Vec::new();
            let mut p = lhs;
            while p.typ() == LANGSXP {
                let second = p.cdr();
                if second == nil {
                    return Err(Need::Fail);
                }
                orig.push(p);
                let cell = cx.alloc_node_raw(LISTSXP, tmp, second.cdr(), second.tag())?;
                places.push(cx.alloc_node_raw(LANGSXP, p.car(), cell, nil)?);
                p = second.car();
            }
            if p.typ() != SYMSXP {
                return Err(Need::Fail);
            }
            let n = places.len();
            let getters = cx.alloc_vector_raw(VECSXP, n - 1)?;
            for (j, i) in (1..n).rev().enumerate() {
                let step = self.bc_getter_step(places[i], orig[i])?;
                getters.set_elt(j, step);
            }
            let setters = cx.alloc_vector_raw(VECSXP, n)?;
            for i in 0..n {
                let vexpr = if i == 0 { value } else { st.syms.vtmp };
                let step = self.bc_setter_step(places[i], orig[i], vexpr)?;
                setters.set_elt(i, step);
            }
            let plan = cx.alloc_vector_raw(VECSXP, ba::PLAN_LEN)?;
            plan.set_elt(ba::P_SYM, sym);
            plan.set_elt(ba::P_GETTERS, getters);
            plan.set_elt(ba::P_SETTERS, setters);
            Ok(plan)
        }
    }

    /// A getter step of [`Comp::bc_assign_plan`] (`cmpGetterCall`).
    ///
    /// # Safety
    /// As for [`Comp::bc_assign_plan`]; `place` is the place with `*tmp*`.
    // R: cmp.R:cmpGetterCall, tryGetterInline, the getter handlers of `$`, `[`, `[[`
    unsafe fn bc_getter_step(&mut self, place: Sexp, origplace: Sexp) -> Result<Sexp, Need> {
        use crate::bcassign as ba;
        // SAFETY: the caller's contract.
        unsafe {
            let fun = place.car();
            let mut kind = ba::K_GENERIC;
            let mut what = fun;
            if fun.typ() == SYMSXP
                && self.bc.as_ref().unwrap().inline_info(self.cx, self.st, fun, false, cenv::Table::Getter)?.is_some()
                && let Some((k, w)) = self.subset_handler(fun, place, false)?
            {
                kind = k;
                what = w;
            }
            // (a `pkg::f` head: cmp.R's `cmp(fun, cb, ncntxt)`, its code
            // compiled now and kept on it, which the step's CHECKFUN runs)
            // R: cmp.R:cmpGetterCall
            if fun.typ() == LANGSXP && self.arg_code(fun, false, false)?.is_some() {
                // (a `pkg::f` head has no RETURN)
                return Err(Need::Fail);
            }
            // (a call's arguments are promises, cmpCallArgs'; an inline
            // getter's are its code's, cmpBuiltinArgs')
            let parts = self.precompile_args(place.cdr().cdr(), kind == ba::K_GENERIC)?;
            ba::make_step(self.cx, kind, place, what, None, origplace, false, None, parts)
        }
    }

    /// A setter step of [`Comp::bc_assign_plan`] (`cmpSetterCall`), the
    /// value `vexpr` (the right-hand side's expression, or `*vtmp*`).
    ///
    /// # Safety
    /// As for [`Comp::bc_getter_step`].
    // R: cmp.R:cmpSetterCall, getAssignFun, trySetterInline, the setter handlers of `$<-`, `[<-`, `[[<-`
    unsafe fn bc_setter_step(&mut self, place: Sexp, origplace: Sexp, vexpr: Sexp) -> Result<Sexp, Need> {
        use crate::bcassign as ba;
        let cx = self.cx;
        let st = self.st;
        let nil = self.nil();
        // SAFETY: the caller's contract.
        unsafe {
            // getAssignFun: `f<-`, or `pkg::f<-` (anything else: "invalid
            // function in complex assignment", a compiler error)
            let fun = place.car();
            let afun = match fun.typ() {
                SYMSXP => crate::assign::assign_fun_symbol_raw(cx, fun)?,
                LANGSXP => {
                    let el = cenv::elements(cx, fun, false);
                    let colon = el.len() == 3
                        && (el[0].0 == st.syms.double_colon || el[0].0 == st.syms.triple_colon)
                        && el[1].0.typ() == SYMSXP
                        && el[2].0.typ() == SYMSXP;
                    if !colon {
                        return Err(Need::Fail);
                    }
                    let f = crate::assign::assign_fun_symbol_raw(cx, el[2].0)?;
                    let c3 = cx.alloc_node_raw(LISTSXP, f, nil, nil)?;
                    let c2 = cx.alloc_node_raw(LISTSXP, el[1].0, c3, nil)?;
                    let afun = cx.alloc_node_raw(LANGSXP, el[0].0, c2, nil)?;
                    // cmp.R's `cmp(afun, cb, ncntxt)`: its code compiled
                    // now and kept on it, which the step's CHECKFUN runs
                    // (else a lazy compile no routing decided)
                    // R: cmp.R:cmpSetterCall, cmpGetterCall
                    if self.arg_code(afun, false, false)?.is_some() {
                        // (a `pkg::f<-` head has no RETURN)
                        return Err(Need::Fail);
                    }
                    afun
                }
                _ => return Err(Need::Fail),
            };
            // acall: afun(`*tmp*`, args, value = vexpr); cexpr: the same on
            // the original object, the expression bcEval is at
            let mut args = cenv::elements(cx, place.cdr().cdr(), false);
            // (cexpr's: origplace[-1]'s)
            let orig_args = cenv::elements(cx, origplace.cdr().cdr(), false);
            // the setter handler of `@<-` (base's): a slot name that is a
            // symbol becomes a string in the setter's call, not in cexpr
            // R: cmp.R:setSetterInlineHandler("@<-")
            if afun == cx.install(b"@<-")?.as_ref().sexp()
                && self.bc.as_ref().unwrap().inline_info(cx, st, afun, false, cenv::Table::Setter)?.is_some()
                && args.len() == 1
                && place.cdr().car() != st.syms.dots
                && place.cdr().car() != cx.missing_arg().sexp()
                && args[0].0.typ() == SYMSXP
                && args[0].0 != st.syms.dots
                && args[0].0 != cx.missing_arg().sexp()
            {
                // PRINTNAME(sym): the isolate's CHARSXP (a symbol's CAR is
                // the arena's private copy, which no R value may hold)
                let name = cx.printname_raw(args[0].0);
                let v = cx.alloc_vector_raw(STRSXP, 1)?;
                v.set_elt(0, name);
                args[0].0 = v;
            }
            let with_value = |first: Sexp, second_tag: Sexp, args: &[(Sexp, Sexp)]| -> Result<Sexp, Need> {
                let mut l = cx.alloc_node_raw(LISTSXP, vexpr, nil, st.syms.value)?;
                for &(a, t) in args.iter().rev() {
                    l = cx.alloc_node_raw(LISTSXP, a, l, t)?;
                }
                let l = cx.alloc_node_raw(LISTSXP, first, l, second_tag)?;
                Ok(cx.alloc_node_raw(LANGSXP, afun, l, nil)?)
            };
            let second_tag = place.cdr().tag();
            let acall = with_value(st.syms.tmpval, second_tag, &args)?;
            // R: cmp.R:cmpSetterCall (cexpr from origplace[-1])
            let cexpr = with_value(origplace.cdr().car(), origplace.cdr().tag(), &orig_args)?;
            // R_getBCInterpreterExpression's inflation of a setter call:
            // `f(x, args) <- vexpr`, what error() reports
            let (report, fin) =
                if afun.typ() == SYMSXP { (ba::inflate_assignment_call(cx, cexpr)?, true) } else { (cexpr, false) };
            let mut kind = ba::K_GENERIC;
            let mut what = afun;
            if afun.typ() == SYMSXP
                && self.bc.as_ref().unwrap().inline_info(cx, st, afun, false, cenv::Table::Setter)?.is_some()
                && let Some((k, w)) = self.subset_handler(afun, place, true)?
            {
                kind = k;
                what = w;
            }
            let parts = self.precompile_args(place.cdr().cdr(), kind == ba::K_GENERIC)?;
            ba::make_step(cx, kind, acall, what, Some(vexpr), report, fin, None, parts)
        }
    }

    /// The inline handler cmp.R has for the getter (`[`, `[[`, `$`) or
    /// setter (`[<-`, `[[<-`, `$<-`) `f` of `place`, when it compiles the
    /// call: the step kind and what it needs (the member name of `$`).
    /// None: a call (`anyDots`, an unnamed `$` member).
    ///
    /// # Safety
    /// `f` is a symbol and `place` a live place.
    // R: cmp.R: setGetterInlineHandler/setSetterInlineHandler of `$`, `[`, `[[`; cmpGetterDispatch, cmpSetterDispatch, cmpSubsetGetterDispatch, cmpSubassignDispatch
    unsafe fn subset_handler(&mut self, f: Sexp, place: Sexp, setter: bool) -> Result<Option<(u8, Sexp)>, Need> {
        use crate::bcassign as ba;
        let st = self.st;
        let cx = self.cx;
        let missing = cx.missing_arg().sexp();
        // SAFETY: the caller's contract.
        unsafe {
            let (dollar, sub, sub2) = if setter {
                (st.syms.dollar_gets, st.syms.subassign, st.syms.subassign2)
            } else {
                (st.syms.dollar, st.syms.subset, st.syms.subset2)
            };
            let el = cenv::elements(cx, place, true);
            let any_dots = el.iter().any(|&(a, _)| a == st.syms.dots);
            let dots_or_missing = any_dots || el.iter().any(|&(a, _)| a == missing);
            let named = el.iter().any(|&(_, t)| t != self.nil());
            if f == dollar {
                if any_dots || el.len() != 2 {
                    return Ok(None);
                }
                // `sym <- call[[3]]`, then `if (is.character(sym)) sym <-
                // as.name(sym)`: an empty member is read (an error), a string
                // is installTrChar's of its first element (none: "invalid
                // data of mode 'character' (too short)", "" or a name that
                // does not install: install's error; untranslated: the
                // warning, cmp.R's to give), and `is.name(sym)` takes what
                // is a name
                // R: cmp.R:setGetterInlineHandler("$"), setSetterInlineHandler("$<-"); coerce.c:coerceToSymbol
                let m = el[1].0;
                let m = match m.typ() {
                    _ if m == missing => return Err(Need::Fail),
                    STRSXP if m.std_len() == 0 => return Err(Need::Fail),
                    STRSXP => match cenv::install_tr(cx, *(m.std_data() as *const Sexp))? {
                        Ok((sym, None)) => sym,
                        Ok((_, Some(_))) => return Err(Need::Handoff(crate::purity::Reason::Warning)),
                        Err(_) => return Err(Need::Fail),
                    },
                    SYMSXP => m,
                    _ => return Ok(None),
                };
                return Ok(Some((ba::K_DOLLAR, m)));
            }
            if f == sub || f == sub2 {
                let simple = !(dots_or_missing || named || el.len() < 2);
                if simple {
                    return Ok(Some((if f == sub { ba::K_SUB } else { ba::K_SUB2 }, f)));
                }
                if any_dots {
                    return Ok(None);
                }
                return Ok(Some((if f == sub { ba::K_SUB_PUNT } else { ba::K_SUB2_PUNT }, f)));
            }
            Ok(None)
        }
    }

    /// The code of each argument expression of the list `args` that is a
    /// call, compiled now with this code's compile environment (cmpCallArgs'
    /// and cmpBuiltinArgs' `cmp` of each: `promise`, a promise's code kept
    /// on the expression, or this code's inline index part); a promise or
    /// byte-code literal is a compiler error. Inline index parts (`!promise`)
    /// are returned by argument for the step's `S_PARTS`, separate from the
    /// expression's promise cache.
    ///
    /// # Safety
    /// `args` is a live pairlist of the source.
    unsafe fn precompile_args(&mut self, args: Sexp, promise: bool) -> Result<Option<Sexp>, Need> {
        let nil = self.nil();
        let mut parts = Vec::new();
        // SAFETY: the caller's contract.
        unsafe {
            for (a, _) in cenv::elements(self.cx, args, false) {
                parts.push(nil);
                match a.typ() {
                    PROMSXP | BCODESXP => return Err(Need::Fail),
                    LANGSXP => {
                        if let Some(own) = self.arg_code(a, promise, !promise)? {
                            *parts.last_mut().unwrap() = own;
                        }
                    }
                    // (a symbol: cmpSym's, as a promise's code or an
                    // index's)
                    SYMSXP if a != self.cx.missing_arg().sexp() => self.check_sym(a)?,
                    _ => {}
                }
            }
        }
        self.codes_vector(&parts)
    }

    /// Compile the call `a` (an argument) with this code's compile
    /// environment: a promise's code (`promise`, make.promiseContext), or a
    /// part of this code that cmp.R compiles inline (in this code's context:
    /// [`Comp::part`]). When `own` is set (inline index arguments) or the
    /// part has a RETURN that ends this code ([`Comp::part_returns`]), the
    /// code is returned for the step to hold (`S_PARTS`) instead of cached
    /// on `a`, so a promise compile of a shared expression cannot overwrite
    /// an inline index's visibility or RETURN behavior.
    ///
    /// # Safety
    /// `a` is a live call of the source.
    unsafe fn arg_code(&mut self, a: Sexp, promise: bool, own: bool) -> Result<Option<Sexp>, Need> {
        // a check's compile of source (a CALLSPECIAL's special: V2 hands
        // off every one whose call has arguments it compiles) would cache
        // its code on the call, which holds V2's: it says what it cannot
        // check instead
        if self.bc.as_ref().is_some_and(|c| c.is_check()) {
            self.bc_untranslated = Some("a special's argument code, which a check does not compile".to_owned());
            return Err(Need::Fail);
        }
        let cenv = self.bc.take().expect("robigo: argument code outside the Bc profile");
        let mut sub = Comp::new(self.cx, self.st, Profile::Bc, Some(cenv));
        sub.no_r_code = self.no_r_code;
        // R: cmp.R:make.promiseContext ("cntxt$needRETURNJMP <- TRUE")
        sub.ret_jmp = promise || self.ret_jmp;
        sub.part = !promise || self.part;
        sub.top_loop = self.top_loop;
        // (a promise's code is a code of its own, make.promiseContext's
        // tail; an inline argument is make.argContext's, no tail, but its
        // value's R_Visible is what its builtin getter or setter leaves,
        // bcEval's GETTER_CALL and SETTER_CALL setting none: as a
        // `return()` operand's, which its loads and LDNULLs set)
        // R: cmp.R:make.promiseContext, make.argContext; eval.c:bcEval (GETTER_CALL, SETTER_CALL)
        let tail = if promise { Tail::Yes } else { Tail::Ret };
        // SAFETY: the caller's contract.
        let r = unsafe { sub.root_in(a, tail) };
        self.bc = sub.bc.take();
        let b = r?;
        self.part_returns += sub.part_returns;
        // SAFETY: as above.
        unsafe {
            let code = sub.build(b, a, None)?;
            let own = own || sub.part_returns > 0;
            if !own {
                crate::code::cache_on(a, code);
            }
            // (its promises, and those of the arguments inside it, run in
            // this code's frame)
            self.arg_codes.push(code);
            self.arg_codes.append(&mut sub.arg_codes);
            Ok(own.then_some(code))
        }
    }

    /// cmpSym's `is.ddsym(sym)` for the symbol `e` (`...` aside): a
    /// `grep` on the name, which warns twice for one that is not valid in
    /// a multibyte locale. A compile from source hands off for cmp.R's
    /// warnings.
    ///
    /// # Safety
    /// `e` is a symbol.
    // R: cmp.R:cmpSym, is.ddsym; grep.c:do_grep
    unsafe fn check_sym(&self, e: Sexp) -> Result<(), Need> {
        if self.from_source() && e != self.st.syms.dots && self.cx.locale().utf8 {
            // SAFETY: the caller's contract.
            let name = unsafe { robigo_rtcore::Ref::from_sexp(e, self.cx) }.as_sym().map(|s| s.name_bytes());
            if name.is_some_and(|n| std::str::from_utf8(n).is_err()) {
                return Err(Need::Handoff(crate::purity::Reason::Warning));
            }
        }
        Ok(())
    }

    /// cmp.R's `cmpCallArgs` for the generic call `e` under `Bc`: the code
    /// of each argument that becomes a promise (a call) is compiled now,
    /// with this code's compile environment (`genCode(a, pcntxt)` before
    /// `MAKEPROM`), and kept on the argument beside any AST code
    /// ([`crate::code::cache_on`]), so forcing the promise runs code with
    /// the decisions of this compile. A call of `bquote` keeps its
    /// arguments' expressions (`maybeNSESymbols`); a promise or byte-code
    /// literal is a compiler error.
    ///
    /// # Safety
    /// As for [`Comp::expr`].
    // R: cmp.R:cmpCallArgs, cmpCallSymFun
    unsafe fn promise_codes(&mut self, e: Sexp) -> Result<(), Need> {
        let st = self.st;
        // SAFETY: the caller's contract.
        unsafe {
            let nse = e.car() == st.syms.bquote;
            for (a, _) in cenv::elements(self.cx, e, true) {
                match a.typ() {
                    PROMSXP | BCODESXP => return Err(Need::Fail),
                    // (a promise's code: RETURNJMP, never its own)
                    LANGSXP if !nse => drop(self.arg_code(a, true, false)?),
                    // (a symbol's promise code is cmpSym's, which V2 does
                    // not build: its check alone)
                    SYMSXP if !nse && a != self.cx.missing_arg().sexp() => self.check_sym(a)?,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// The code of a function the `Bc` code makes (cmp.R's `function`
    /// handler: its body compiled with the code's compile environment and
    /// a frame of its own, `make.functionContext`), or None when cmp.R
    /// leaves it to `do_function` (it may call `browser()`): then the
    /// closure is made uncompiled.
    ///
    /// # Safety
    /// `formals` (a pairlist) and `body` are live parts of the source.
    // R: cmp.R:setInlineHandler("function")
    unsafe fn nested_function(&mut self, formals: Sexp, body: Sexp) -> Result<Option<Sexp>, Need> {
        let mut cenv = self.bc.take().expect("robigo: a nested function outside the Bc profile");
        // SAFETY: the caller's contract.
        if !unsafe { function_context(self.cx, self.st, &mut cenv, formals, body, None)? } {
            cenv.pop_unit();
            let routes = cenv.routes();
            self.bc = Some(cenv);
            if routes {
                return Err(Need::Handoff(crate::purity::Reason::Browser));
            }
            return Ok(None);
        }
        let mut sub = Comp::new(self.cx, self.st, Profile::Bc, Some(cenv));
        sub.no_r_code = self.no_r_code;
        // SAFETY: as above.
        let mut b = unsafe { sub.root(body)? };
        sub.add_unit_locals(&mut b);
        let mut cenv = sub.bc.take().unwrap();
        cenv.pop_unit();
        self.bc = Some(cenv);
        // SAFETY: as above; the constants are the source's, immortal or
        // made in this interval.
        unsafe {
            let code = sub.build(b, body, Some(formals))?;
            index_codes(self.cx, code, &sub.arg_codes, None);
            Ok(Some(code))
        }
    }

    /// The generic call (`eval`'s LANGSXP case): the function found at run
    /// time, then promises, evaluated arguments or a compiled special.
    /// `tick`: this is the call's evaluation point (false behind a guard,
    /// which ticked).
    ///
    /// # Safety
    /// As for [`Comp::expr`].
    unsafe fn generic_call(&mut self, e: Sexp, dst: Reg, d: u16, tick: bool) -> Result<(), Need> {
        if self.bc.is_some() {
            // SAFETY: the caller's contract.
            unsafe { self.promise_codes(e)? };
        }
        // SAFETY: the caller's contract.
        let f = unsafe { e.car() };
        let rf = self.alloc();
        // SAFETY: as above.
        if unsafe { f.typ() } == SYMSXP {
            let mut i = Ins::new(Op::GetFun);
            i.a = rf;
            i.e = self.k(f);
            i.c = self.k(e);
            let i = if tick {
                self.at_depth(i, d, false)
            } else {
                i.fl |= F_DEPTH;
                i.d = d;
                i
            };
            self.emit(i);
        } else {
            if tick {
                let i = self.at_depth(Ins::new(Op::Nop), d, false);
                self.emit(i);
            }
            // R: eval.c:eval, `op = eval(CAR(e), rho)`
            // SAFETY: as above.
            unsafe { self.expr(f, rf, d + 1, Tail::No)? };
        }
        let mut i = Ins::new(Op::Call);
        i.a = dst;
        i.b = rf;
        // cmp.R's `cb$putconst(call)`: under `Bc` the first constant
        // `identical()` to the call (do_putconst). A special that compares
        // its call with the closure's body by identity sees which cell it
        // got: `Exec`/`Tailcall`'s checkTailPosition (tailcall.rs), however
        // the function is named at the call.
        i.e = self.kv(e);
        // a match-plan cache entry per site (none past the 16-bit range)
        i.c = if self.sites < NO_SITE {
            self.sites += 1;
            self.sites - 1
        } else {
            NO_SITE
        };
        i.fl |= F_DEPTH | F_CLR_B;
        i.d = d;
        self.emit(i);
        self.free_to(rf);
        Ok(())
    }

    // ---- the specials ---------------------------------------------------------

    /// The arguments of a call as a vector (values and tags).
    ///
    /// # Safety
    /// `args` is a live pairlist.
    unsafe fn arglist(&self, mut args: Sexp) -> Vec<(Sexp, Sexp)> {
        let nil = self.nil();
        let mut v = Vec::new();
        // SAFETY: the caller's contract.
        unsafe {
            while args != nil && matches!(args.typ(), LISTSXP | LANGSXP | DOTSXP) {
                v.push((args.car(), args.tag()));
                args = args.cdr();
            }
        }
        v
    }

    /// Compile special `s` (its guard emitted) for the call `e`.
    ///
    /// # Safety
    /// As for [`Comp::expr`].
    #[allow(clippy::too_many_arguments)]
    unsafe fn special(&mut self, s: Special, e: Sexp, args: Sexp, dst: Reg, d: u16, tail: Tail) -> Result<(), Need> {
        let nil = self.nil();
        // (the call's own: compiling its operands replaces the field's)
        let mut site_save = std::mem::replace(&mut self.site_save, 0);
        // SAFETY: the caller's contract.
        let a = unsafe { self.arglist(args) };
        let n = a.len();
        // SAFETY: the operands are live parts of the source.
        unsafe {
            match s {
                Special::Brace => {
                    // R: eval.c:do_begin. Under `Eval`, a statement boundary
                    // at the start and after each statement, its value still
                    // in its register: where a write into the source made
                    // the code stale, the rest is `do_begin`'s on the live
                    // list (Op::Resume)
                    let live = self.profile == Profile::Eval;
                    let mut resumes = Vec::new();
                    let block_sr = if live && e.attrib_raw() != self.nil() { Some(e) } else { None };
                    let block_k = block_sr.map(|be| self.k(be));
                    let block_srcrefs = (e.attrib_raw() != self.nil())
                        .then(|| {
                            robigo_rtbuiltins::attrib::get_value(robigo_rtcore::Ref::from_sexp(e, self.cx), b"srcref")
                                .map(|r| r.sexp())
                        })
                        .flatten();
                    let prev_srcref = self.cur_srcref;
                    // (at the start too: the guard's evaluation tick before
                    // it may run R code, a finalizer)
                    let sr_save = if block_srcrefs.is_some() {
                        let r = self.alloc();
                        let mut ins = Ins::new(Op::SetSrcref);
                        ins.a = r;
                        ins.g = 0;
                        self.emit(ins);
                        Some(r)
                    } else {
                        None
                    };
                    if live {
                        resumes.push(self.resume(e, NO_REG, dst, d + 1, block_sr, block_k)?);
                    }
                    if n == 0 {
                        self.ld_nil(dst, self.vis(tail));
                    }
                    // each statement under PROTECT(op), PROTECT(e),
                    // PROTECT(srcrefs), PROTECT(R_Srcref)
                    let p = self.pp + 4;
                    let mut cell = args;
                    for (i, &(st, _)) in a.iter().enumerate() {
                        if let Some(sr_vec) = block_srcrefs {
                            let sref = robigo_rtcore::Ref::from_sexp(sr_vec, self.cx)
                                .as_vector::<robigo_rtcore::Ref<'_>>()
                                .and_then(|v| (i + 1 < v.len()).then(|| v.get(i + 1).sexp()));
                            self.cur_srcref = sref;
                            let mut ins = Ins::new(Op::SetSrcref);
                            ins.g = 1;
                            ins.e = sref.map_or(0, |sr| {
                                self.k(sr).checked_add(1).unwrap_or_else(|| {
                                    self.too_large.get_or_insert("a code object of more than 65535 constants");
                                    0
                                })
                            });
                            self.emit(ins);
                        }
                        if i + 1 == n {
                            self.expr_at(st, dst, d + 1, p, tail)?;
                            if live {
                                resumes.push(self.resume(cell, dst, dst, d + 1, block_sr, block_k)?);
                            }
                        } else {
                            let r = self.alloc();
                            // under `Eval`, a write that cuts the list after
                            // this statement makes it the last, so its
                            // visibility is kept as the last one's is (an
                            // assignment's by its Resume)
                            let ctx = match tail {
                                Tail::Yes if live => Tail::Live,
                                _ if live => tail,
                                _ => Tail::No,
                            };
                            self.cut_assign = None;
                            self.live_stmt = Some(st);
                            self.expr_at(st, r, d + 1, p, ctx)?;
                            if live {
                                let at = self.resume(cell, r, dst, d + 1, block_sr, block_k)?;
                                if self.cut_assign == Some(st) {
                                    self.ins[at].c |= 1;
                                }
                                resumes.push(at);
                            }
                            self.clear(r);
                            self.free_to(r);
                        }
                        cell = cell.cdr();
                    }
                    self.cur_srcref = prev_srcref;
                    let end = self.pc();
                    for at in resumes {
                        self.patch(at, end);
                    }
                    if let Some(r) = sr_save {
                        let mut ins = Ins::new(Op::SetSrcref);
                        ins.b = r;
                        ins.g = 2;
                        self.emit(ins);
                        self.clear(r);
                        self.free_to(r);
                    }
                }
                Special::If => {
                    // R: eval.c:do_if
                    // (cmp.R's `if` handler takes an else branch only from
                    // a call of three arguments, `length(e) == 4`: of more,
                    // the first two alone; [`shape`] stopped fewer)
                    let n = if n > 3 && self.from_source() { 2 } else { n };
                    if !(n == 2 || n == 3) {
                        return self.unimplemented(e, "an 'if' call that does not have 2 or 3 arguments");
                    }
                    // R: cmp.R:setInlineHandler("if"): a test that folds to
                    // TRUE or FALSE compiles the branch it takes alone. A
                    // test whose fold is not known yet compiles neither
                    // branch in this try (it is redone with the fold's
                    // value, [`crate::fold`]): a fold in the branch the test
                    // drops is never evaluated.
                    let asked = self.st.folds.requests();
                    let t = self.constant_fold(a[0].0)?;
                    if t.is_none() && self.st.folds.requests() > asked {
                        return Ok(());
                    }
                    if let Some(t) = t
                        && let t = robigo_rtcore::Ref::from_sexp(t, self.cx)
                        && t.sexptype() == LGLSXP
                        && t.len() == Some(1)
                        && let v = robigo_rtbuiltins::util::as_logical(self.cx, t)
                        && v != i32::MIN
                    {
                        if v != 0 {
                            self.expr(a[1].0, dst, d + 1, tail)?;
                        } else if n == 3 {
                            self.expr(a[2].0, dst, d + 1, tail)?;
                        } else {
                            self.ld_nil(dst, tail.ret() || self.vis_all);
                            if tail.is_tail() {
                                self.set_vis(false);
                            }
                        }
                        return Ok(());
                    }
                    // the test and the branch under PROTECT(op), PROTECT(e)
                    let p = self.pp + 2;
                    let r = self.alloc();
                    self.expr_at(a[0].0, r, d + 1, p, Tail::No)?;
                    let mut br = Ins::new(Op::BrFalse);
                    br.b = r;
                    br.fl |= F_CLR_B;
                    br.e = self.k(e);
                    let br = self.emit(br);
                    self.free_to(r);
                    let step = self.cond_may_debug(a[0].0);
                    if step {
                        self.if_step(a[1].0, d + 1);
                    }
                    self.expr_at(a[1].0, dst, d + 1, p, tail)?;
                    let j = self.emit(Ins::new(Op::Jmp));
                    let els = self.pc();
                    self.patch(br, els);
                    if n == 3 {
                        if step {
                            self.if_step(a[2].0, d + 1);
                        }
                        self.expr_at(a[2].0, dst, d + 1, p, tail)?;
                    } else {
                        self.ld_nil(dst, tail.ret() || self.vis_all);
                        if tail.is_tail() {
                            // "case of no 'else' so return invisible NULL"
                            self.set_vis(false);
                        }
                    }
                    let end = self.pc();
                    self.patch(j, end);
                }
                Special::For => {
                    // R: eval.c:do_for
                    // (cmp.R's `for` handler takes e[[2]] to e[[4]] and
                    // ignores more; [`shape`] stopped fewer)
                    let n = self.source_arity(n, 3);
                    if n != 3 {
                        return self.arity_error_op(e, n, "for", 3, false);
                    }
                    let sym = a[0].0;
                    if sym.typ() != SYMSXP {
                        return self.error_op(e, "non-symbol loop variable", true);
                    }
                    let top = self.top_loop(e, dst, d);
                    if !self.locals.contains(&sym) {
                        self.locals.push(sym);
                    }
                    let state = self.alloc_n(FOR_STATE);
                    // R: eval.c:2773: save RDEBUG(rho) BEFORE evaluating the
                    // sequence expression, and restore it at ForDone.
                    let dbg_reg = if self.profile == Profile::Eval {
                        let r = self.alloc();
                        self.save_debug_flag(r, d + 1);
                        r
                    } else {
                        0
                    };
                    // (as `return()`'s operand, the sequence and the body
                    // compile in its context: ENDFOR leaves R_Visible as the
                    // last load or call of the loop set it, which `return()`
                    // observes; bcEval's LDCONST, GETVAR, ... set it)
                    // R: eval.c:bcEval (ENDFOR, LDCONST, GETVAR)
                    let inner = if tail.ret() { Tail::Ret } else { Tail::No };
                    // the sequence under PROTECT(op), PROTECT(e), then
                    // do_for's PROTECT(args), PROTECT(rho)
                    self.expr_at(a[1].0, state, d + 1, self.pp + 4, inner)?;
                    let mut prep = Ins::new(Op::ForPrep);
                    prep.a = state;
                    prep.e = self.k(sym);
                    prep.c = self.k(e);
                    self.emit(prep);
                    let ctx = self.loop_context(&[a[2].0])?;
                    let lp = self.loop_begin(e, ctx);
                    let mut step = Ins::new(Op::ForStep);
                    step.a = state;
                    step.e = self.k(sym);
                    step.c = self.k(e);
                    let step = self.emit(step);
                    self.loops.last_mut().unwrap().breaks.push(step);
                    let resume = self.loop_resume(a[2].0, None, d);
                    if let Some(at) = resume {
                        // a resumed body under do_for's seven, not the two
                        // of `while` and `repeat`
                        self.ppk[at] += 5;
                    }
                    // and PROTECT(val), PROTECT(cell), PROTECT(v)
                    let outer = self.vis_all;
                    self.vis_all |= tail.ret();
                    let body = self.loop_body(a[2].0, d, self.pp + 7, inner);
                    self.vis_all = outer;
                    body?;
                    self.patch_loop_resume(resume);
                    self.loop_end(lp);
                    let mut done = Ins::new(Op::ForDone);
                    done.a = state;
                    self.emit(done);
                    if dbg_reg != 0 {
                        self.restore_debug_flag(dbg_reg, d);
                        self.clear(dbg_reg);
                    }
                    for r in state..state + FOR_STATE as Reg {
                        self.clear(r);
                    }
                    self.free_to(state);
                    self.top_loop_end(top);
                    self.loop_value(dst, tail, true);
                }
                Special::While => {
                    // R: eval.c:do_while
                    // (cmp.R's handler: e[[2]] and e[[3]], more ignored)
                    let n = self.source_arity(n, 2);
                    if n != 2 {
                        return self.arity_error_op(e, n, "while", 2, false);
                    }
                    let ctx = self.loop_context(&[a[0].0, a[1].0])?;
                    let top = self.top_loop(e, dst, d);
                    let lp = self.loop_begin(e, ctx);
                    let r = self.alloc();
                    let resume = self.loop_resume(a[1].0, Some((e, r)), d);
                    self.expr_at(a[0].0, r, d + 1, self.pp + 2, Tail::No)?;
                    let mut br = Ins::new(Op::BrFalse);
                    br.b = r;
                    br.fl |= F_CLR_B;
                    br.e = self.k(e);
                    let br = self.emit(br);
                    self.free_to(r);
                    self.loops.last_mut().unwrap().breaks.push(br);
                    if self.cond_may_debug(a[0].0) {
                        self.if_step(a[1].0, d + 1);
                    }
                    self.loop_body_expr(a[1].0, d, self.pp + 2, Tail::No)?;
                    self.loop_backjmp();
                    self.patch_loop_resume(resume);
                    self.loop_end(lp);
                    self.top_loop_end(top);
                    self.loop_value(dst, tail, false);
                }
                Special::Repeat => {
                    // R: eval.c:do_repeat
                    // (cmp.R's handler: e[[2]], more ignored)
                    let n = self.source_arity(n, 1);
                    if n != 1 {
                        return self.arity_error_op(e, n, "repeat", 1, false);
                    }
                    let ctx = self.loop_context(&[a[0].0])?;
                    let top = self.top_loop(e, dst, d);
                    let lp = self.loop_begin(e, ctx);
                    let resume = self.loop_resume(a[0].0, None, d);
                    if let Some(at) = resume {
                        // Mark `repeat` so resume_iteration skips the body
                        // debug prompt (GNU R's do_repeat does not prompt).
                        self.ins[at].b = 1;
                    }
                    self.loop_body(a[0].0, d, self.pp + 2, Tail::No)?;
                    self.patch_loop_resume(resume);
                    self.loop_end(lp);
                    self.top_loop_end(top);
                    self.loop_value(dst, tail, false);
                }
                Special::Break | Special::Next => {
                    // R: eval.c:do_break
                    let name = if s == Special::Break { "break" } else { "next" };
                    // (in a loop it may jump from, `gotoOK`, cmp.R's
                    // handler puts the GOTO and reads nothing of the call:
                    // its arguments are ignored, `(break(<empty>))(1)` too;
                    // else cmpSpecial's call: do_break's arity check, then
                    // its search for the loop's context)
                    // R: cmp.R:setInlineHandler("break"), ("next")
                    let src = self.from_source();
                    let goto = self.loops.last().filter(|l| !src || l.goto_ok).map(|l| (l.regs, l.start));
                    if n != 0 && !(src && goto.is_some()) {
                        return self.arity_error_op(e, n, name, 0, false);
                    }
                    match goto {
                        Some((regs, start)) => {
                            // the temporaries of the expressions the jump
                            // abandons are dead (D9)
                            if self.bc.is_none() {
                                // do_break's longjmp to the loop's context
                                // restores the protect stack's top
                                self.emit(Ins::new(Op::PpRestore));
                            }
                            if self.next > regs {
                                let mut c = Ins::new(Op::ClearRange);
                                c.a = regs;
                                c.b = self.next;
                                self.emit(c);
                            }
                            if s == Special::Break {
                                let at = self.emit(Ins::new(Op::Jmp));
                                self.loops.last_mut().unwrap().breaks.push(at);
                            } else {
                                // `next` is a back-edge: its safepoint and,
                                // in the `Bc` profile, bcEval's GOTO poll
                                let mut j = Ins::new(Op::BackJmp);
                                j.set_target(start);
                                self.emit(j);
                            }
                        }
                        None => {
                            let mut j = Ins::new(Op::BreakJump);
                            j.g = if s == Special::Break { 2 } else { 1 };
                            self.emit(j);
                        }
                    }
                    // (never reached: the result register stays as it is)
                    self.ld_nil(dst, false);
                }
                Special::Return => {
                    // R: eval.c:do_return
                    if n > 1 {
                        return self.error_op(e, "multi-argument returns are not permitted", true);
                    }
                    // the returned value's visibility is the function's:
                    // under `Eval`, `eval` of the `return` call sets
                    // R_Visible, then `eval` of its operand does; under `Bc`,
                    // cmp.R compiles the operand in a non-tail context
                    // (make.nonTailCallContext), so it is visible as bcEval
                    // leaves it at RETURN
                    let r = self.alloc();
                    let ctx = if self.profile == Profile::Bc { Tail::Ret } else { Tail::Yes };
                    if n == 1 && a[0].0 == self.cx.missing_arg().sexp() {
                        // R: cmp.R:setInlineHandler("return"): of
                        // `dots.or.missing(e)`, cmpSpecial: the special
                        // evaluates its empty operand at run time, as eval
                        // does (not cmp(), which stops on it: [`Comp::expr`])
                        let p = self.pp + 2;
                        let save = std::mem::replace(&mut self.pp, p);
                        // (R_MissingArg is a symbol)
                        self.get_var(a[0].0, r, d + 1, ctx);
                        self.pp = save;
                    } else if n == 1 {
                        self.expr_at(a[0].0, r, d + 1, self.pp + 2, ctx)?;
                    } else {
                        self.ld_nil(r, true);
                    }
                    // RETURNJMP or RETURN (cmp.R): a function's return, or
                    // the end of this code (eval.c:do_return's findcontext,
                    // under `Eval`). cmp.R's punt (`dots.or.missing(e)`:
                    // CALLSPECIAL) is do_return's in any context, its
                    // findcontext, in V2 and in a translation alike, which
                    // knows no context of its own there (its operand's eval
                    // stops first: the op never runs)
                    // R: cmp.R:setInlineHandler("return"); eval.c:do_return
                    let punt = n == 1 && (a[0].0 == self.cx.missing_arg().sexp() || a[0].0 == self.st.syms.dots);
                    let (op, part) = if self.profile == Profile::Eval || self.ret_jmp || punt {
                        (Op::Return, false)
                    } else if !self.part {
                        (Op::Ret, false)
                    } else if self.top_loop {
                        // RETURN in an inline argument's code ends the
                        // top-level loop's code, which this code is a part
                        // of: the translation's (`Op::BcAssignTop`)
                        return Err(Need::Handoff(crate::purity::Reason::Unported));
                    } else {
                        // a part of a function's body: RETURN ends the
                        // body's code, at the record of its complex
                        // assignment (`g` 1: a part's, as the translation's,
                        // [`Op::BcAssignTop`])
                        self.part_returns += 1;
                        (Op::Return, true)
                    };
                    let mut i = Ins::new(op);
                    i.b = r;
                    i.g = part as u16;
                    if op == Op::Return && self.profile == Profile::Bc && !part && !punt {
                        i.e = self.k(e);
                    }
                    self.emit(i);
                    self.free_to(r);
                    self.ld_nil(dst, false);
                }
                Special::Function => {
                    // R: eval.c:do_function
                    if n < 2 {
                        return self.error_op_kind(e, b"function", false, crate::prims::ERROR_KIND_ASSIGN_ARITY);
                    }
                    let formals = a[0].0;
                    if !check_formals(formals, nil) {
                        return self.error_op(e, "invalid formal argument list for \"function\"", false);
                    }
                    let mut i = Ins::new(Op::MkClosure);
                    i.a = dst;
                    i.e = self.k(formals);
                    i.f = self.k(a[1].0);
                    // its srcref (the call's 4th element, keep.source = TRUE):
                    // the closure's "srcref" attribute, as do_function and
                    // MAKECLOSURE set it
                    // R: eval.c:do_function, MAKECLOSURE; cmp.R's "function" handler
                    if n > 2 && a[2].0 != nil {
                        i.b = self.k(a[2].0);
                    }
                    if self.bc.is_some() {
                        // MAKECLOSURE: a closure of compiled code
                        if let Some(code) = self.nested_function(formals, a[1].0)? {
                            i.c = self.k(code);
                        }
                    }
                    if self.vis(tail) {
                        i.fl |= F_VIS;
                    }
                    self.emit(i);
                }
                Special::Assign | Special::AssignEq | Special::Assign2 => {
                    // R: eval.c:do_set
                    let name = match s {
                        Special::Assign => "<-",
                        Special::AssignEq => "=",
                        _ => "<<-",
                    };
                    // an assignment cmp.R's checkAssign refuses is
                    // cmpAssign's cmpSpecial: CALLSPECIAL, do_set's eval of
                    // the value (a `return` there is do_return's search for
                    // a function, `if` is do_if, ...). V2 has no port of that
                    // (it compiles the value with its handlers), so the
                    // compile is cmp.R's; its translation compiles the
                    // special as robigo-rt runs one
                    // R: cmp.R:cmpAssign, checkAssign
                    if self.from_source() && (n != 2 || crate::bcassign::check_assign(self.cx, a[0].0) != Ok(true)) {
                        return Err(Need::Handoff(crate::purity::Reason::Unported));
                    }
                    if n != 2 {
                        return self.error_op_kind(e, name.as_bytes(), false, crate::prims::ERROR_KIND_ASSIGN_ARITY);
                    }
                    let lhs = a[0].0;
                    let sym = match lhs.typ() {
                        SYMSXP => lhs,
                        STRSXP if lhs.std_len() >= 1 => {
                            // installTrChar(STRING_ELT(lhs, 0))
                            // (under `Bc` a target of one string is cmpAssign's,
                            // which names it at the compile; checkAssign leaves
                            // any other to cmpSpecial, the special at run time)
                            let compiled = self.bc.is_some() && lhs.std_len() == 1;
                            match cenv::install_tr(self.cx, *(lhs.std_data() as *const Sexp))? {
                                Ok((sym, warning)) => {
                                    if let Some(w) = warning {
                                        if compiled {
                                            // cmpAssign's as.name(getAssignedVar(e,
                                            // cntxt)): at the compile, the code
                                            // silent
                                            let at = cenv::CompileWarning::AsName;
                                            self.st.compile_warnings.push(at, w);
                                        } else {
                                            // do_set's, before the value
                                            self.translate_warning(e, lhs, d)?;
                                        }
                                    }
                                    sym
                                }
                                Err((msg, warning)) => {
                                    // (install's error after the warning)
                                    if compiled {
                                        // cmpAssign's as.name fails: an error
                                        // inside cmp.R, so no compile (run
                                        // uncompiled, it raises both again)
                                        if let Some(w) = warning {
                                            self.st.compile_warnings.push(cenv::CompileWarning::AsName, w);
                                        }
                                        return Err(Need::Fail);
                                    }
                                    if warning.is_some() {
                                        self.translate_warning(e, lhs, d)?;
                                    }
                                    return self.error_op(e, &msg, false);
                                }
                            }
                        }
                        LANGSXP if self.bc.is_some() && crate::bcassign::check_assign(self.cx, lhs) == Ok(true) => {
                            // cmp.R's cmpComplexAssign: the right-hand side,
                            // then the getter and setter calls of its plan
                            let returns = self.part_returns;
                            let plan = self.bc_assign_plan(lhs, a[1].0)?;
                            // (its parts' RETURNs end this code, at the
                            // record of its own op: the translation's rule;
                            // a loop's context makes them RETURNJMP)
                            let top = !self.part && self.part_returns > returns;
                            // (in `return()`'s operand the value's
                            // visibility stands where no step sets it:
                            // `x$a <- 2`)
                            self.expr(a[1].0, dst, d + 1, tail.value())?;
                            let mut i = Ins::new(if top { Op::BcAssignTop } else { Op::BcAssign });
                            i.a = dst;
                            i.b = dst;
                            i.e = self.k(plan);
                            i.g = (s == Special::Assign2) as u16;
                            self.emit(i);
                            // cmp.R's INVISIBLE after a tail assignment
                            // (bcEval's ENDASSIGN leaves R_Visible)
                            if tail.is_tail() {
                                self.set_vis(false);
                            }
                            return Ok(());
                        }
                        LANGSXP => {
                            // applydefine: the right-hand side first, then
                            // the assignment through `*tmp*` (a target
                            // cmp.R's checkAssign refuses runs the special,
                            // do_set, in compiled code too)
                            self.expr_at(a[1].0, dst, d + 1, self.pp + 2, Tail::No)?;
                            let mut i = Ins::new(Op::ComplexAssign);
                            i.a = dst;
                            i.b = dst;
                            i.e = self.k(e);
                            i.g = match s {
                                Special::Assign => 1,
                                Special::Assign2 => 2,
                                _ => 3,
                            };
                            i.fl |= F_DEPTH;
                            i.d = d;
                            self.emit(i);
                            // the frame binds, for `<-` and `=`, the target
                            // (EnsureLocal) and `*tmp*`: in that order, so
                            // that the `Bc` code's shape, which has no
                            // `*tmp*`, can be this one's (code::adopt_shape)
                            // with its slots where they are here
                            let mut t = lhs;
                            while t.typ() == LANGSXP && t.cdr() != nil {
                                t = t.cdr().car();
                            }
                            if t.typ() == SYMSXP && s != Special::Assign2 && !self.locals.contains(&t) {
                                self.locals.push(t);
                            }
                            let tmp = self.st.syms.tmpval;
                            if !self.locals.contains(&tmp) {
                                self.locals.push(tmp);
                            }
                            return Ok(());
                        }
                        _ => return self.error_op(e, "invalid (do_set) left-hand side to assignment", true),
                    };
                    // do_set's `eval(CADR(args), rho)` under PROTECT(op),
                    // PROTECT(e)
                    self.expr_at(a[1].0, dst, d + 1, self.pp + 2, tail.value())?;
                    let mut i = Ins::new(if s == Special::Assign2 { Op::SetVar2 } else { Op::SetVar });
                    i.a = dst;
                    i.e = self.k(sym);
                    if s != Special::Assign2 && !self.locals.contains(&sym) {
                        self.locals.push(sym);
                    }
                    self.emit(i);
                    // do_set's R_Visible = FALSE, and cmp.R's INVISIBLE after
                    // a tail assignment: observed only in the tail (bcEval's
                    // SETVAR leaves R_Visible, so does `return()`'s operand);
                    // a `{`'s earlier statement, on its Resume
                    match tail {
                        Tail::Live if self.live_stmt == Some(e) => self.cut_assign = Some(e),
                        Tail::Yes | Tail::Live => self.set_vis(false),
                        _ => {}
                    }
                }
                Special::Quote => {
                    // R: eval.c:do_quote
                    if n != 1 {
                        return self.arity_error_op(e, n, "quote", 1, false);
                    }
                    if let Some(payload) = check1arg(a[0].1, nil, "expr") {
                        return self.error_op_kind(e, &payload, true, crate::prims::ERROR_KIND_CHECK1ARG);
                    }
                    let mut i = Ins::new(Op::Quote);
                    i.a = dst;
                    i.e = self.k(a[0].0);
                    if self.vis(tail) {
                        i.fl |= F_VIS;
                    }
                    self.emit(i);
                }
                Special::Missing => {
                    // R: envir.c:do_missing
                    if n != 1 {
                        return self.arity_error_op(e, n, "missing", 1, false);
                    }
                    if let Some(payload) = check1arg(a[0].1, nil, "x") {
                        return self.error_op_kind(e, &payload, true, crate::prims::ERROR_KIND_CHECK1ARG);
                    }
                    let x = a[0].0;
                    let sym = match x.typ() {
                        SYMSXP => x,
                        // installTrChar(STRING_ELT(x, 0))
                        STRSXP if x.std_len() == 1 => {
                            match cenv::install_tr(self.cx, *(x.std_data() as *const Sexp))? {
                                Ok((sym, warning)) => {
                                    if warning.is_some() {
                                        // do_missing's, at each evaluation in
                                        // both profiles (cmp.R leaves `missing`
                                        // to it)
                                        self.translate_warning(e, x, d)?;
                                    }
                                    sym
                                }
                                Err((msg, warning)) => {
                                    // (install's error after the warning)
                                    if warning.is_some() {
                                        self.translate_warning(e, x, d)?;
                                    }
                                    return self.error_op(e, &msg, false);
                                }
                            }
                        }
                        _ => return self.error_op(e, "invalid use of 'missing'", true),
                    };
                    let mut i = Ins::new(Op::Missing);
                    i.a = dst;
                    i.e = self.k(sym);
                    i.f = self.k(e);
                    if self.vis(tail) {
                        i.fl |= F_VIS;
                    }
                    self.emit(i);
                }
                Special::AndAnd | Special::OrOr => {
                    // R: logic.c:do_logic2
                    let op = if s == Special::AndAnd { 1 } else { 2 };
                    // (cmp.R's handler: e[[2]] and e[[3]], more ignored)
                    let n = self.source_arity(n, 2);
                    if n != 2 {
                        let op_name = if op == 1 { b"&&".as_slice() } else { b"||".as_slice() };
                        return self.error_op_kind(e, op_name, false, crate::prims::ERROR_KIND_LOGIC2_ARITY);
                    }
                    // both operands under PROTECT(op), PROTECT(e)
                    // (cmp.R: both in make.argContext)
                    let pp = self.pp + 2;
                    self.arg_context(|c| c.expr_at(a[0].0, dst, d + 1, pp, Tail::No))?;
                    // in the tail, the value visible on both paths (bcEval's
                    // AND1ST and AND2ND set R_Visible), the second operand
                    // reached or not (`a && return(x)`)
                    let vis = if self.vis(tail) { F_VIS } else { 0 };
                    let mut i1 = Ins::new(Op::AndOr1);
                    i1.a = dst;
                    i1.b = dst;
                    i1.c = op;
                    i1.e = self.k(e);
                    i1.fl |= vis;
                    let i1 = self.emit(i1);
                    let r = self.alloc();
                    self.arg_context(|c| c.expr_at(a[1].0, r, d + 1, pp, Tail::No))?;
                    let mut i2 = Ins::new(Op::AndOr2);
                    i2.a = dst;
                    i2.b = r;
                    i2.c = op;
                    i2.e = self.k(e);
                    i2.fl |= F_CLR_B | vis;
                    self.emit(i2);
                    self.free_to(r);
                    let end = self.pc();
                    self.patch(i1, end);
                }
                Special::Internal => {
                    // R: names.c:do_internal
                    // (under `Bc`, a builtin internal's call is cmp.R's
                    // cmpBuiltin of `e[[2]]`, any more arguments ignored)
                    // R: cmp.R:cmpDotInternalCall
                    if n != 1 && !(self.bc.is_some() && self.builtin_internal_call(a[0].0)) {
                        return self.arity_error_op(e, n, ".Internal", 1, false);
                    }
                    let inner = a[0].0;
                    if !matches!(inner.typ(), NILSXP | LISTSXP | LANGSXP | DOTSXP) {
                        return self.error_op(e, "invalid .Internal() argument", true);
                    }
                    let fun = if inner == nil { nil } else { inner.car() };
                    if fun.typ() != SYMSXP {
                        return self.error_op(e, "invalid .Internal() argument", true);
                    }
                    let internal = self.cx.internal_raw(fun);
                    if internal == nil {
                        return self.error_op_kind(e, fun.sym_name_bytes(), true, crate::prims::ERROR_KIND_NO_INTERNAL);
                    }
                    let fn_special = internal.typ() == SPECIALSXP
                        && matches!(self.st.defs[crate::prims::offset(internal)].kind, Kind::Fn(_));
                    if fn_special {
                        // a special .Internal over its call (`NextMethod`):
                        // do_internal calls it on the inner call, its
                        // arguments unevaluated, R_Visible on before
                        let mut i = Ins::new(Op::SpecialFn);
                        i.a = dst;
                        i.e = self.k(inner);
                        i.c = self.k(internal);
                        i.fl |= F_DEPTH;
                        i.d = d;
                        // do_internal around it (its check, PROTECT(args))
                        i.g = 1;
                        self.emit(i);
                    } else if internal.typ() == SPECIALSXP {
                        // a special .Internal of the registry (lapply,
                        // vapply): the inner call's argument expressions,
                        // unevaluated
                        let mut i = Ins::new(Op::Internal);
                        i.a = dst;
                        i.e = self.k(inner);
                        i.f = self.k(internal);
                        i.fl |= F_DEPTH;
                        i.d = d;
                        i.c = SPECIAL_INTERNAL;
                        self.emit(i);
                    } else if internal.typ() != BUILTINSXP {
                        return self.unimplemented(e, "an .Internal that is not a builtin or special");
                    } else {
                        if site_save == 0 && self.bc.is_none() {
                            // do_internal's `save`, with no guard to take it
                            // (`.Internal` reached through a value)
                            let r = self.alloc();
                            let mut i = Ins::new(Op::PpSave);
                            i.a = r;
                            self.emit(i);
                            site_save = r;
                        }
                        // the internal's arguments are evaluated as a
                        // builtin's (evalList), for the inner call
                        self.builtin_args_call(Op::Internal, internal, inner, inner.cdr(), dst, d, false, true)?;
                        let at = self.ins.len() - 1;
                        if self.ins[at].op == Op::Internal && self.ins[at].c == u16::MAX {
                            // evaluated at run time (`...` or an empty
                            // argument): through call_special_internal, over
                            // the `.Internal` call itself, which evalList's
                            // errors name (do_internal's `evalList(args, env,
                            // call, 0)`); the builtin `f` tells it from a
                            // special. (Its protect weight was taken when it
                            // was emitted, as a builtin internal's.)
                            self.ins[at].c = SPECIAL_INTERNAL;
                            self.ins[at].e = self.k(e);
                        }
                    }
                    if !fn_special {
                        // the expression bcEval is at: the `.Internal` call
                        // (a closure wrapper's: error() reports the
                        // function's call)
                        let ke = self.k(e);
                        self.set_internal_site(ke);
                    }
                    if site_save != 0 && internal.typ() == BUILTINSXP {
                        // do_internal's own check_stack_balance, its save
                        // taken under eval's PROTECT(op), PROTECT(e) (a
                        // special internal's is the VM's, in both profiles)
                        self.pp_check(site_save, self.pp + 2, internal);
                    }
                }
            }
        }
        Ok(())
    }

    fn ld_nil(&mut self, dst: Reg, vis: bool) {
        let nil = self.nil();
        let mut i = Ins::new(Op::LdConst);
        i.a = dst;
        i.e = self.k(nil);
        if vis {
            i.fl |= F_VIS;
        }
        self.emit(i);
    }

    /// A shape of a special this package does not compile yet: an error
    /// that says so when it runs (AGENTS rule 6).
    fn unimplemented(&mut self, e: Sexp, what: &str) -> Result<(), Need> {
        let msg = format!("robigo: {what} is not implemented yet");
        self.error_op_kind(e, msg.as_bytes(), false, crate::prims::ERROR_KIND_RAW)
    }

    /// translateToNative's warning for a name given as a string (`"x" <-
    /// v`, `missing("x")`) that does not translate, raised when the code
    /// runs, as GNU R's special raises it at each evaluation: the internal
    /// `as.vector(name, "symbol")` of `names`' first element alone, whose
    /// installTrChar gives that warning (`warning()`: the context's call),
    /// its value dropped. A builtin call of the existing kind ([`Op::Internal`]),
    /// so no instruction of its own; the symbol the code uses is the one
    /// made now, with the same escapes. The expression bcEval is at is the
    /// special's call `site`, so under `Bc` the warning names the
    /// function's call, as GNU R's names it inside the special.
    ///
    /// # Safety
    /// `site` and `names` are live parts of the source, `names` a character
    /// vector.
    // R: envir.c:do_set, do_missing; sysutils.c:installTrChar
    unsafe fn translate_warning(&mut self, site: Sexp, names: Sexp, d: u16) -> Result<(), Need> {
        let nil = self.nil();
        let cx = self.cx;
        let asvec = cx.install(b"as.vector")?.as_ref().sexp();
        // SAFETY: fresh nodes holding live objects; nothing collects in
        // this interval, and the call is kept in the code's pool.
        unsafe {
            let internal = cx.internal_raw(asvec);
            if internal == nil {
                return Err(Need::Fail);
            }
            let mode = cx.mk_string(b"symbol", robigo_rtcore::Encoding::Utf8)?.sexp();
            // the first name alone, with no attributes: do_set and
            // do_missing read STRING_ELT(x, 0) and never dispatch, where
            // as.vector would on a classed `x`
            let name = cx.alloc_vector_raw(STRSXP, 1)?;
            name.set_elt(0, *(names.std_data() as *const Sexp));
            let l = cx.alloc_node_raw(LISTSXP, mode, nil, nil)?;
            let args = cx.alloc_node_raw(LISTSXP, name, l, nil)?;
            let inner = cx.alloc_node_raw(LANGSXP, asvec, args, nil)?;
            let mark = self.next;
            let r = self.alloc();
            self.builtin_args_call(Op::Internal, internal, inner, args, r, d, false, true)?;
            let k = self.k(site);
            self.set_internal_site(k);
            self.free_to(mark);
        }
        Ok(())
    }

    /// The value of the symbol `e` into `dst`, as `eval` finds it.
    ///
    /// # Safety
    /// `e` is a live symbol.
    unsafe fn get_var(&mut self, e: Sexp, dst: Reg, d: u16, tail: Tail) {
        // SAFETY: the caller's contract.
        let dd = unsafe { e.gp() } & robigo_rtcore::DDVAL != 0;
        let mut i = Ins::new(if dd { Op::GetDdVar } else { Op::GetVar });
        i.a = dst;
        i.e = self.k(e);
        let mut i = self.at_depth(i, d, false);
        if self.vis(tail) {
            i.fl |= F_VIS;
        }
        self.emit(i);
    }

    /// A byte-code compile from source, cmp.R's job, as opposed to a
    /// translation of cmp.R's code (whose specials compile what eval
    /// does) or an `Eval` compile.
    fn from_source(&self) -> bool {
        self.bc.as_ref().is_some_and(|c| !c.is_translation())
    }

    /// The arguments a special's cmp.R handler reads, from a call of `n`:
    /// cmp.R's handlers index `e[[2]]` to `e[[k + 1]]` and ignore the rest
    /// (fewer were stopped by [`shape::verdict`]); elsewhere `n` itself,
    /// for the arity error eval gives.
    fn source_arity(&self, n: usize, k: usize) -> usize {
        if n > k && self.from_source() { k } else { n }
    }

    /// Under `Eval`, a loop evaluated in the global environment is
    /// compiled as it starts and run as byte code (`do_for`'s
    /// `R_compileAndExecute`): [`Op::TopLoop`], which jumps past the loop's
    /// own code when it ran it. None under `Bc` (the loop is compiled).
    fn top_loop(&mut self, e: Sexp, dst: Reg, d: u16) -> Option<usize> {
        if self.bc.is_some() {
            return None;
        }
        let mut i = Ins::new(Op::TopLoop);
        i.a = dst;
        i.e = self.k(e);
        i.d = d;
        Some(self.emit(i))
    }

    /// The end of a loop's own code: where [`Op::TopLoop`] lands.
    fn top_loop_end(&mut self, top: Option<usize>) {
        if let Some(t) = top {
            let here = self.pc();
            self.patch(t, here);
        }
    }

    /// Emit a pre-argument primitive trace check (`Op::SpecialFn` with
    /// `a == NO_REG`, `c = k(prim)`, `e = k(call)`).
    fn emit_prim_trace(&mut self, call: Sexp, prim: Sexp) {
        let mut i = Ins::new(Op::SpecialFn);
        i.a = NO_REG;
        i.c = self.k(prim);
        i.e = self.k(call);
        self.emit(i);
    }

    /// Under `Eval`, save `RDEBUG(rho)` into `dst` before `for`'s sequence
    /// expression runs (`Op::Resume` with `e == NO_CONST`, `c == 0`).
    fn save_debug_flag(&mut self, dst: Reg, d: u16) {
        let mut i = Ins::new(Op::Resume);
        i.a = dst;
        i.e = NO_CONST;
        i.d = d;
        let at = self.emit(i);
        let next = self.pc();
        self.patch(at, next);
    }

    /// Under `Eval`, restore `RDEBUG(rho)` from `src` after `for` finishes
    /// (`Op::Resume` with `e == NO_CONST`, `c == 1`).
    fn restore_debug_flag(&mut self, src: Reg, d: u16) {
        let mut i = Ins::new(Op::Resume);
        i.a = src;
        i.c = 1;
        i.e = NO_CONST;
        i.d = d;
        let at = self.emit(i);
        let next = self.pc();
        self.patch(at, next);
    }

    /// True when an `if` or `while` condition expression could plausibly enter
    /// `browser()` / enable `RDEBUG(rho)` on its own fast path. Pure literals
    /// and simple comparisons/arithmetic over them cannot.
    fn cond_may_debug(&self, e: Sexp) -> bool {
        // SAFETY: `e` is a live AST expression of this isolate.
        unsafe {
            match e.typ() {
                LGLSXP | INTSXP | REALSXP | STRSXP | NILSXP => false,
                LANGSXP => {
                    let head = e.car();
                    if head.typ() != SYMSXP {
                        return true;
                    }
                    let Some(prim) = self.cx.fun_lookup_raw(head, self.cx.base_env().sexp()) else {
                        return true;
                    };
                    let ok = matches!(
                        crate::prims::prim_name(self.cx, robigo_rtcore::Ref::from_sexp(prim, self.cx)),
                        Some(
                            "==" | "!="
                                | "<"
                                | "<="
                                | ">"
                                | ">="
                                | "+"
                                | "-"
                                | "*"
                                | "/"
                                | "&"
                                | "|"
                                | "!"
                                | "&&"
                                | "||"
                        )
                    );
                    if !ok {
                        return true;
                    }
                    let mut a = e.cdr();
                    while a != self.nil() && a.typ() == LISTSXP {
                        if self.cond_may_debug(a.car()) {
                            return true;
                        }
                        a = a.cdr();
                    }
                    false
                }
                _ => true,
            }
        }
    }

    /// Under `Eval`, a debug-stepping check before a non-braced `if` or `while`
    /// body (`eval.c:do_if`, `do_while`): reuses [`Op::Resume`] with `c == 2`,
    /// `e = k(stmt)` (or `k((stmt . srcref))` with `b == 1`), target = next instruction.
    fn if_step(&mut self, stmt: Sexp, d: u16) {
        // SAFETY: `stmt` is a live AST expression of this isolate.
        let braced = unsafe { stmt.typ() == LANGSXP && stmt.car() == self.st.syms.brace };
        if self.profile == Profile::Eval && !braced {
            let mut i = Ins::new(Op::Resume);
            i.a = 0;
            i.c = 2;
            if let Some(sr) = self.cur_srcref
                // SAFETY: `stmt` and `sr` are live objects of this isolate.
                && let Ok(pair) = unsafe { self.cx.alloc_node_raw(LISTSXP, stmt, sr, self.nil()) }
            {
                i.b = 1;
                i.e = self.k(pair);
            } else {
                i.b = 0;
                i.e = self.k(stmt);
            }
            i.d = d;
            let at = self.emit(i);
            let next = self.pc();
            self.patch(at, next);
        }
    }

    /// Under `Eval`, a statement boundary of a `{` ([`Op::Resume`]): the
    /// rest from the cell after `prev`, the value so far in `val`, the
    /// `{`'s value into `dst`, and optionally the `{` call constant packed in
    /// `c` (`(block_k << 2) | 2` when `block_k < 0x3fff`, else `c = 4` with
    /// `e = k((prev . block_e))`) for cold-path `srcref` lookup. Its target
    /// is patched to the `{`'s end.
    fn resume(
        &mut self,
        prev: Sexp,
        val: Reg,
        dst: Reg,
        d: u16,
        block_sr: Option<Sexp>,
        block_k: Option<u16>,
    ) -> Result<usize, Need> {
        let mut i = Ins::new(Op::Resume);
        i.a = dst;
        i.b = val;
        if let (Some(be), Some(bk)) = (block_sr, block_k) {
            if bk < 0x3fff {
                i.e = self.k(prev);
                i.c = (bk << 2) | 2;
            } else {
                // SAFETY: `prev` and `be` are live cells of this isolate.
                let pair = unsafe { self.cx.alloc_node_raw(LISTSXP, prev, be, self.nil()) }?;
                i.e = self.k(pair);
                i.c = 4;
            }
        } else {
            i.e = self.k(prev);
        }
        i.d = d;
        Ok(self.emit(i))
    }

    /// Under `Eval`, a loop iteration boundary ([`Op::LoopResume`]) for the
    /// body `body` (and, for `while`, its call and the register its
    /// condition goes to). None under `Bc`: byte code keeps running.
    fn loop_resume(&mut self, body: Sexp, cond: Option<(Sexp, Reg)>, d: u16) -> Option<usize> {
        if self.profile != Profile::Eval {
            return None;
        }
        let mut i = Ins::new(Op::LoopResume);
        i.e = self.k(body);
        i.d = d + 1;
        match cond {
            Some((call, r)) => {
                // `do_while`'s `args`, read when the loop starts: its CAR is
                // the condition each iteration evaluates
                // SAFETY: a live call of the source.
                i.b = self.k(unsafe { call.cdr() });
                i.c = self.k(call);
                i.a = r;
            }
            None => {
                // a register for the body's value: a temporary of the
                // loop's own
                let r = self.alloc();
                i.c = NO_CONST;
                i.a = r;
                self.free_to(r);
            }
        }
        Some(self.emit(i))
    }

    /// [`Comp::loop_resume`]'s target: the loop's back-edge, the
    /// instruction [`Comp::loop_body`] emitted last.
    fn patch_loop_resume(&mut self, at: Option<usize>) {
        if let Some(at) = at {
            let back = self.pc() - 1;
            self.patch(at, back);
        }
    }

    /// Whether a loop over `parts` (its body; a `while`'s condition and
    /// body) has a context: always under `Eval` (`do_for`, `do_while` and
    /// `do_repeat` make one), and under `Bc` unless cmp.R's
    /// checkSkipLoopCntxt finds that no `break` or `next` can leave it from
    /// elsewhere than its code, each part checked in turn.
    ///
    /// # Safety
    /// `parts` are live parts of the source.
    // R: cmp.R's `repeat`, `while` and `for` handlers
    unsafe fn loop_context(&self, parts: &[Sexp]) -> Result<bool, Need> {
        let Some(cenv) = self.bc.as_ref() else { return Ok(true) };
        for &p in parts {
            // SAFETY: the caller's contract; the compile environment's
            // frames are live.
            if !unsafe { cenv::skip_loop_context(self.cx, self.st, cenv, p, true)? } {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The start of a loop: its region, and its context (`ctx`,
    /// [`Comp::loop_context`]): the `Loop` instruction, None without one.
    fn loop_begin(&mut self, e: Sexp, ctx: bool) -> Option<usize> {
        if !ctx {
            // a `break` and the loop's end jump past the loop, a `next` to
            // its start: plain jumps of this code
            self.loops.push(LoopLabels {
                start: self.pc(),
                breaks: Vec::new(),
                regs: self.next,
                goto_ok: true,
                ret_jmp: self.ret_jmp,
            });
            return None;
        }
        let mut i = Ins::new(Op::Loop);
        i.e = self.k(e);
        // registers from here on are the body's temporaries, dead when a
        // `break` or `next` jump lands at the loop's context
        i.a = self.next;
        let lp = self.emit(i);
        self.loops.push(LoopLabels {
            start: lp + 1,
            breaks: Vec::new(),
            regs: self.next,
            goto_ok: true,
            ret_jmp: self.ret_jmp,
        });
        // "cntxt$needRETURNJMP <- TRUE ## **** do this a better way"
        // R: cmp.R's `repeat`, `while` and `for` handlers
        self.ret_jmp = true;
        Some(lp)
    }

    /// `f` compiles in cmp.R's argument context (`make.argContext`): the
    /// innermost loop's `gotoOK` is clear while it runs, so a `break` or
    /// `next` in it is a call ([`LoopLabels::goto_ok`]). The places, each
    /// cmp.R's: `&&` and `||`'s operands, cmpPrim2's second operand,
    /// `log`'s base, cmpBuiltinArgs (a builtin's, a simple or builtin
    /// internal's arguments), `$`'s object, the subset getters' object and
    /// indices. A promise's code (make.promiseContext) and an assignment's
    /// getter and setter calls are compiled by a compile of their own,
    /// with no loop. What keeps it: make.nonTailCallContext and
    /// make.noValueContext (cmpPrim1's and cmpMath1's operand, the first
    /// of cmpPrim2 and `log`, `if`'s, `while`'s, `for`'s, `switch`'s,
    /// `return`'s, an assignment's value, a called expression).
    // R: cmp.R:make.argContext (its eleven callers)
    fn arg_context<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let saved = self.loops.last_mut().map(|l| std::mem::replace(&mut l.goto_ok, false));
        let r = f(self);
        if let (Some(g), Some(l)) = (saved, self.loops.last_mut()) {
            l.goto_ok = g;
        }
        r
    }

    /// A loop's body (its value discarded, its `eval` `p` protections
    /// above the root's; in `tail` Ret, `return()`'s operand, the
    /// visibility it leaves observed) without its back-edge.
    unsafe fn loop_body_expr(&mut self, body: Sexp, d: u16, p: i32, tail: Tail) -> Result<(), Need> {
        let r = self.alloc();
        // SAFETY: the caller's contract.
        unsafe { self.expr_at(body, r, d + 1, p, tail)? };
        self.clear(r);
        self.free_to(r);
        Ok(())
    }

    fn loop_backjmp(&mut self) {
        let start = self.loops.last().unwrap().start;
        let mut j = Ins::new(Op::BackJmp);
        j.set_target(start);
        self.emit(j);
    }

    /// A loop's body and its back-edge.
    unsafe fn loop_body(&mut self, body: Sexp, d: u16, p: i32, tail: Tail) -> Result<(), Need> {
        // SAFETY: the caller's contract.
        unsafe { self.loop_body_expr(body, d, p, tail)? };
        self.loop_backjmp();
        Ok(())
    }

    fn loop_end(&mut self, lp: Option<usize>) {
        let l = self.loops.pop().unwrap();
        self.ret_jmp = l.ret_jmp;
        let end = match lp {
            Some(_) => self.emit(Ins::new(Op::LoopEnd)),
            None => self.pc(),
        };
        for b in l.breaks {
            self.patch(b, end);
        }
        if let Some(lp) = lp {
            self.patch(lp, end);
        }
    }

    /// A loop's value: invisible NULL (`for`, `while`, `repeat` are
    /// `PRIMPRINT` 1). Not in a tail, `for`'s is its `ENDFOR`'s, which
    /// leaves R_Visible as the loop left it; `while`'s and `repeat`'s
    /// cmp.R's `LDNULL`, which sets it (`return()`'s operand).
    // R: cmp.R:setInlineHandler("for"), setInlineHandler("while"); eval.c:bcEval (ENDFOR, LDNULL)
    fn loop_value(&mut self, dst: Reg, tail: Tail, endfor: bool) {
        self.ld_nil(dst, !endfor && (tail.ret() || self.vis_all));
        if tail.is_tail() {
            self.set_vis(false);
        }
    }

    // ---- builtins -------------------------------------------------------------

    /// An inlined builtin (its guard emitted).
    ///
    /// # Safety
    /// As for [`Comp::expr`].
    #[allow(clippy::too_many_arguments)]
    unsafe fn inline_builtin(
        &mut self,
        inl: Inline,
        prim: Sexp,
        e: Sexp,
        args: Sexp,
        dst: Reg,
        d: u16,
        tail: Tail,
        guard: Option<usize>,
    ) -> Result<(), Need> {
        // SAFETY: the caller's contract.
        let a = unsafe { self.arglist(args) };
        let dots = self.st.syms.dots;
        let plain = a.iter().all(|&(v, _)| v != dots && v != robigo_rtcore_missing(self.cx));
        let (op, n_ok) = match inl {
            Inline::Arith(op) => (
                op,
                a.len() == 2
                    || (a.len() == 1
                        && matches!(
                            op,
                            robigo_rtbuiltins::kernel::arith::PLUSOP | robigo_rtbuiltins::kernel::arith::MINUSOP
                        )),
            ),
            Inline::Relop(op) => (op, a.len() == 2),
            Inline::Logic(op) => (op, a.len() == 2),
            Inline::Not => (0, a.len() == 1),
            Inline::Paren => (0, a.len() == 1),
            // (bcEval's: the AST's `do_math1` wraps the C functions)
            Inline::Math1(_) => (0, a.len() == 1 && self.bc.is_some()),
            Inline::None => unreachable!(),
        };
        // (under `Bc`, a handler that passes the arguments' tags on, cmp.R's
        // cmpBuiltin of `%%` and `%/%`, calls the builtin with them: the
        // VM's arithmetic has no tags)
        // R: cmp.R:cmpBuiltin
        // SAFETY: `prim` is a live primitive of this isolate.
        let name = self.st.defs[unsafe { crate::prims::offset(prim) }].name.as_bytes();
        let handler = shape::Handler::of(name);
        let tagged =
            self.from_source() && handler.tags() == shape::Tags::Kept && a.iter().any(|&(_, t)| t != self.nil());
        let fallback = !(plain && n_ok) || tagged;
        if self.profile == Profile::Bc && (fallback || handler == shape::Handler::Builtin) {
            // R: eval.c:7952 (trace primitive builtins in Bc before evaluating args;
            // matches bctrans.rs:GETBUILTIN; `%%` and `%/%` use cmpBuiltin in cmp.R)
            if let Some(g) = guard {
                self.ins[g].c = 1;
            } else {
                // SAFETY: `e` is a live LANGSXP.
                let shown = unsafe { e.car() };
                self.emit_prim_trace(shown, prim);
            }
        }
        if fallback {
            // evalList and the builtin itself (its arity errors); cmp.R's
            // handler punts to cmpBuiltin (or is cmpBuiltin: `%%`)
            // SAFETY: `prim`, `e`, and `args` are live objects of this isolate.
            unsafe { self.builtin_args_call(Op::CallBuiltin, prim, e, args, dst, d, false, true)? };
            return Ok(());
        }
        // where cmp.R's handler compiles each operand (cmpPrim1's, the
        // first of cmpPrim2's: in the call's context; cmpPrim2's second
        // and cmpBuiltin's in an argument context)
        let named = a.iter().any(|&(_, t)| t != self.nil());
        let goto = shape::Handler::of(name).goto(name, a.len(), plain, named);
        if let Inline::Math1(kind) = inl {
            // cmp.R's cmpMath1 / cmpPrim1: the operand, then the op
            let r = self.alloc();
            if goto.kept(0) {
                // SAFETY: as above.
                unsafe { self.expr(a[0].0, r, d + 1, Tail::No)? };
            } else {
                // SAFETY: as above.
                self.arg_context(|c| unsafe { c.expr(a[0].0, r, d + 1, Tail::No) })?;
            }
            self.math1_op(e, Some(prim), dst, r, 1, kind, d);
            self.free_to(r);
            return Ok(());
        }
        if inl == Inline::Paren {
            // evalList's first argument, under eval's PROTECT(op). As
            // `return()`'s operand cmp.R's handler compiles it in that
            // non-tail context, with no VISIBLE: it is as visible as its
            // operand leaves it (`return((p <- invisible(v)))` is invisible)
            // R: cmp.R:setInlineHandler("(")
            let inner = if tail.ret() { Tail::Ret } else { Tail::No };
            // SAFETY: as above.
            unsafe { self.expr_at(a[0].0, dst, d + 1, self.pp + 1, inner)? };
            if tail.vis() && !tail.ret() {
                self.set_vis(true);
            }
            return Ok(());
        }
        let r = self.alloc_n(a.len());
        let p = self.pp;
        for (i, &(v, _)) in a.iter().enumerate() {
            // evalList: under eval's PROTECT(op), and its head's after the
            // first value
            self.pp = p + 1 + (i > 0) as i32;
            let r = if goto.kept(i) {
                // SAFETY: as above.
                unsafe { self.operand(v, r + i as Reg, d + 1) }
            } else {
                // SAFETY: as above.
                self.arg_context(|c| unsafe { c.operand(v, r + i as Reg, d + 1) })
            };
            self.pp = p;
            r?;
        }
        let mut i = Ins::new(match inl {
            Inline::Arith(_) if a.len() == 1 => Op::Arith1,
            Inline::Arith(_) => Op::Arith,
            Inline::Relop(_) => Op::Relop,
            Inline::Logic(_) => Op::Logic,
            _ => Op::Not,
        });
        i.a = dst;
        i.b = r;
        i.c = r + 1;
        i.g = op as u16;
        i.e = self.k(e);
        i.f = self.k(prim);
        i.fl |= F_DEPTH | F_CLR_B | if a.len() == 2 { F_CLR_C } else { 0 };
        i.d = d;
        if self.vis(tail) {
            i.fl |= F_VIS;
        }
        self.emit(i);
        self.free_to(r);
        Ok(())
    }

    /// An operand of an inlined kernel: a plain numeric scalar constant is
    /// loaded unboxed (its identity is not observable there).
    unsafe fn operand(&mut self, v: Sexp, r: Reg, d: u16) -> Result<(), Need> {
        // a fold first (`cmp`'s), then the constant's own
        // SAFETY: the caller's contract.
        let c = if self.bc.is_some() { unsafe { self.constant_fold(v)? } } else { None };
        // SAFETY: as above.
        let lit = unsafe { plain_scalar_const(v) }.map(|_| v);
        let c = c.or(lit).filter(|&c| {
            // SAFETY: a live constant of the source or a fold.
            unsafe { plain_scalar_const(c) }.is_some()
        });
        if let Some(c) = c {
            // the pool's entry, which may be an earlier identical constant
            // (`kv`): loaded unboxed only if it is a plain scalar as well
            // (an EXTDATA one is loaded as an object; `inline::scalar`
            // reads `LdScalar`'s operand inline)
            let k = self.kv(c);
            // (in a `for` loop under `return()`, LDCONST's R_Visible as
            // well: an object load, `LdScalar` sets none)
            // SAFETY: a live constant of the pool.
            if self.vis_all || unsafe { plain_scalar_const(self.consts[usize::from(k) - FIRST_CONST]) }.is_none() {
                // SAFETY: as above.
                unsafe { self.const_value(c, r, d, Tail::No) };
                return Ok(());
            }
            // (an unboxed constant is no object: nothing is marked, as
            // neither `eval` nor LDCONST marks one)
            let mut i = Ins::new(Op::LdScalar);
            i.a = r;
            i.e = k;
            let i = self.at_depth(i, d, true);
            self.emit(i);
            return Ok(());
        }
        // SAFETY: as above.
        unsafe { self.expr(v, r, d, Tail::No) }
    }

    /// A builtin (or a builtin `.Internal`, `op`) called with its arguments
    /// evaluated into registers, in order, as `evalList` does; with `...`
    /// among them the evaluation happens at run time (`CallBuiltin` with
    /// no window: [`Op::Call`]'s builtin path). The arguments are in
    /// cmp.R's argument context (cmpBuiltinArgs), but for the first when
    /// `first_kept` (`.Call`'s handler compiles its function's in the
    /// call's own context).
    #[allow(clippy::too_many_arguments)]
    unsafe fn builtin_args_call(
        &mut self,
        op: Op,
        fun: Sexp,
        call: Sexp,
        args: Sexp,
        dst: Reg,
        d: u16,
        first_kept: bool,
        tags: bool,
    ) -> Result<(), Need> {
        let nil = self.nil();
        // SAFETY: the caller's contract.
        let a = unsafe { self.arglist(args) };
        let dots = self.st.syms.dots;
        let missing = robigo_rtcore_missing(self.cx);
        let n = a.len();
        let mut i = Ins::new(op);
        i.a = dst;
        i.e = self.k(call);
        i.f = self.k(fun);
        i.fl |= F_DEPTH;
        i.d = d;
        // an .Internal of a count its checkArity refuses: the arguments
        // evaluated, then the error (the VM's register call does not check)
        let refused = (op == Op::Internal)
            .then(|| {
                // SAFETY: `fun` is a live primitive of this isolate (the
                // caller's contract).
                let def = &self.st.defs[unsafe { crate::prims::offset(fun) }];
                (!crate::call::internal_arity_ok(def, n)).then_some((def.name, def.arity as usize))
            })
            .flatten();
        if a.iter().any(|&(v, _)| v == dots || v == missing) {
            // evaluated at run time (`...` expanded, an empty argument's
            // error in order); under `Bc` as the generic call's (cmp.R's
            // `cmpBuiltin` declines): each call by code compiled now
            // (`cmpCallArgs`)
            if self.bc.is_some() {
                // SAFETY: the caller's contract.
                unsafe { self.precompile_args(args, true)? };
            }
            i.c = u16::MAX;
            self.emit(i);
            return Ok(());
        }
        let named = tags && a.iter().any(|&(_, t)| t != nil);
        let r = self.alloc_n(if named { 2 * n } else { n });
        // evalList under eval's PROTECT(op) (and, for `.Internal`'s inner
        // call, do_internal's under the special's PROTECT(e)), its head's
        // after the first value
        let base = self.pp + if op == Op::Internal { 2 } else { 1 };
        for (j, &(v, _)) in a.iter().enumerate() {
            let p = base + (j > 0) as i32;
            if j == 0 && first_kept {
                // SAFETY: as above.
                unsafe { self.expr_at(v, r, d + 1, p, Tail::No)? };
            } else {
                // (cmpBuiltinArgs: make.argContext)
                // SAFETY: as above.
                self.arg_context(|c| unsafe { c.expr_at(v, r + j as Reg, d + 1, p, Tail::No) })?;
            }
        }
        if let Some((name, arity)) = refused {
            // against the context, as for every .Internal
            // R: util.c:Rf_checkArityCall
            self.arity_error_op(call, n, name, arity, true)?;
            self.free_to(r);
            return Ok(());
        }
        if named {
            for (j, &(_, t)) in a.iter().enumerate() {
                let mut l = Ins::new(Op::LdConst);
                l.a = r + (n + j) as Reg;
                l.e = self.k(t);
                self.emit(l);
            }
            i.fl |= F_NAMES;
        }
        i.b = r;
        i.c = n as u16;
        self.emit(i);
        self.free_to(r);
        Ok(())
    }
}

/// `R_MissingArg` of `cx`'s isolate.
fn robigo_rtcore_missing(cx: &Cx) -> Sexp {
    cx.missing_arg().sexp()
}

/// GNU R's `MARK_NOT_MUTABLE`: the count saturated.
///
/// # Safety
/// `x` is live.
unsafe fn mark_not_mutable(x: Sexp) {
    // SAFETY: the caller's contract; REFCNT is a header field.
    unsafe {
        x.mark_not_mutable();
    }
}

/// A plain length-1 double, integer or logical with no attributes.
///
/// # Safety
/// `x` is live.
unsafe fn plain_scalar_const(x: Sexp) -> Option<()> {
    // (its payload inline: C-owned EXTDATA vectors are loaded as constants,
    // so `inline::scalar` reads `LdScalar`'s operand without the test)
    // SAFETY: the caller's contract.
    unsafe { crate::code::plain_scalar(x) }.then_some(())
}

/// `check1arg(args, call, formal)`: a tagged argument must partially match
/// `formal`. Returns `"{supplied}\x1f{formal}"` for `ERROR_KIND_CHECK1ARG`.
// R: match.c:check1arg
unsafe fn check1arg(tag: Sexp, nil: Sexp, formal: &str) -> Option<Vec<u8>> {
    if tag == nil {
        return None;
    }
    // SAFETY: the caller's contract: a tag is a symbol.
    let supplied = unsafe { tag.sym_name_bytes() };
    if formal.as_bytes().starts_with(supplied) {
        return None;
    }
    let mut payload = Vec::with_capacity(supplied.len() + 1 + formal.len());
    payload.extend_from_slice(supplied);
    payload.push(0x1f);
    payload.extend_from_slice(formal.as_bytes());
    Some(payload)
}

/// `CheckFormals`: every tag a symbol.
// R: eval.c:CheckFormals
pub(crate) unsafe fn check_formals(mut ls: Sexp, nil: Sexp) -> bool {
    // SAFETY: the caller's contract: a live object.
    unsafe {
        if !matches!(ls.typ(), NILSXP | LISTSXP) {
            return false;
        }
        while ls != nil {
            if ls.tag().typ() != SYMSXP {
                return false;
            }
            ls = ls.cdr();
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::fold_vis_into_ret;
    use crate::ir::{Ins, Op};

    /// The pool is one word of the isolate's state (allocated on first use).
    #[test]
    fn the_spare_buffers_are_one_word_of_state() {
        assert_eq!(size_of::<super::Scratch>(), size_of::<usize>());
    }

    /// A compile's buffers go back to the isolate's spares cleared (no
    /// entry survives into the next compile, or across a collection), a
    /// buffer past `SCRATCH_CAP` is freed rather than kept, and at most
    /// `SCRATCH_SETS` sets wait.
    #[test]
    fn spare_buffers_come_back_cleared_and_capped() {
        use super::{Bufs, SCRATCH_CAP, SCRATCH_SETS, Scratch};
        let s = Scratch::default();
        let mut b = s.take();
        b.ins.resize(10, Ins::new(Op::Ret));
        b.ppk.resize(SCRATCH_CAP + 1, 0);
        let mut iso = robigo_rtcore::OwnedIsolate::new();
        let cx = iso.cx();
        let mut pool: super::PosMap<robigo_rtcore::Ref<'_>, u16> = b.pool;
        pool.insert(cx.nil(), 2);
        let pool_cap = pool.capacity();
        b.pool = Scratch::give_pool(pool);
        let kept = b.ins.capacity();
        s.give(b);
        // (take's debug assertion: the set is empty)
        let b = s.take();
        assert!(b.ins.is_empty() && b.ins.capacity() >= kept, "a small buffer is kept, empty");
        assert!(b.pool.is_empty() && b.pool.capacity() >= pool_cap);
        assert_eq!(b.ppk.capacity(), 0, "a buffer past the cap is not kept");
        for _ in 0..SCRATCH_SETS + 2 {
            s.give(Bufs::default());
        }
        assert_eq!(s.sets().borrow().len(), SCRATCH_SETS);
    }

    /// A jump whose target is the code's end, and a loop's region ending
    /// there (whose "instruction after" is one past it), mark positions
    /// past the last instruction: they are kept off the table or in its
    /// two spare entries, never out of bounds, and the fold of a `SetVis`
    /// into the `Ret` after it goes on as with the hashed set (whose
    /// lookups never asked about those positions).
    #[test]
    fn targets_at_and_past_the_end_leave_the_fold_as_before() {
        let jmp = |op: Op, t: usize| {
            let mut i = Ins::new(op);
            i.set_target(t);
            i
        };
        let mut vis = Ins::new(Op::SetVis);
        vis.g = 1;
        let mut ins = vec![vis, Ins::new(Op::Ret), jmp(Op::Jmp, 3), jmp(Op::Loop, 3), jmp(Op::Jmp, 9)];
        let n = ins.len();
        // targets 3 (an instruction), 4 (one past it), 5 (the end), 9 (past)
        ins[3].set_target(n);
        fold_vis_into_ret(&mut ins, false);
        assert_eq!(ins[0].op, Op::Ret, "the SetVis folded into the Ret");
        assert_eq!(ins[0].g, 1);
        // a target on the Ret itself keeps the SetVis
        let mut ins = vec![vis, Ins::new(Op::Ret), jmp(Op::Jmp, 1)];
        fold_vis_into_ret(&mut ins, false);
        assert_eq!(ins[0].op, Op::SetVis);
    }
}
