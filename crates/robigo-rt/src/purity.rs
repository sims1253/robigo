//! The JIT's routing (`ROBIGO_RT_COMPILER=auto`, the default; the council's
//! ruling of 2026-12-01 on #1029, its points 2-4 and 7): robigo-rt's Rust
//! compiler (V2) finishes a JIT compile only when it can prove that GNU R's
//! compiler (cmp.R) would do nothing observable during it; any other
//! compile goes to cmp.R ([`crate::jit::cmpfun1`], `tryCompile`) before its
//! first possible effect, with the closure or loop as it was.
//!
//! This module is the proof's closed whitelist, in one place:
//!
//! - [`PureFold`], the only licence under which a routed compile evaluates
//!   a constant fold ([`crate::fold::Round::resolve`]), made only by
//!   [`fold_licence`]: the base binding `getFoldFun` reads is the canonical
//!   primitive of the name, and every argument (a constant of the source,
//!   or the value of an earlier fold of the round, classified as it comes)
//!   is an attribute-free vector of a constant mode, not an object, not S4
//!   and not of a package's ALTREP class. A canonical primitive on such
//!   arguments runs no R code; a condition its evaluation signals is
//!   taken by the fold's own exiting handler, as constantFoldCall's
//!   `tryCatch` takes it, and hands the compile off after the fact
//!   ([`Reason::FoldCondition`]: cmp.R would signal it).
//! - [`literal`]: `checkConst`'s `mode(e)` and `length(e)` on a literal
//!   (cmp.R:427-432) dispatch on an object and call a package ALTREP
//!   class's methods.
//! - [`lazy_load_fetch`]: a promise of base's lazy loading
//!   (`lazyLoadDBfetch(key, datafile, compressed, envhook)`, `makeLazy`'s),
//!   recognised from its code and environment, is the one force a routed
//!   compile makes itself (point 4); any other promise hands off.
//! - [`entry`]: what every compile reads first. The compiler's entry
//!   points are base's and the compiler's own: no function-like binding
//!   of base or value of it a compile reads written, no binding of the
//!   compiler's namespace unlocked, and nothing written into the handler
//!   tables cmp.R reads, since the routing began watching them
//!   ([`watch`], [`robigo_rtcore::Cx::watched_changes`]; `R_cmpfun1`
//!   evaluates `compiler:::tryCmpfun(f)` in base, eval.c:1830-1832, and
//!   cmp.R calls base's and its own functions); no method cmp.R's S3
//!   dispatches may find was defined since ([`WATCHED_METHODS`],
//!   [`robigo_rtcore::Cx::method_defs`]); and `compilerOptions`, read raw,
//!   is the default (cmp.R:24-36, `make.toplevelContext`'s
//!   `getCompilerOption` reads, cmp.R:997-1008).
//! - [`scan`]: the code's literals (`checkConst` on each) and its nesting
//!   (cmp.R's recursion takes evaluation depth).
//!
//! The rest of the trigger table is at the sites V2 shares with cmp.R
//! (each with its line in cmp.R): `findFunDef` and `checkCall` for a call
//! cmpCall does not inline ([`crate::compile`]'s `uninlined_call`), the
//! binding reads that would run an active binding ([`crate::cenv`]), cmp.R's
//! warnings and stops, and its declines. A routed compile stops at the
//! first with [`crate::cenv::Need::Handoff`].
//!
//! Not watched yet, as robigo-rt has no debugger: `.Internal(debug())`
//! (and `debugonce`, `trace`'s) sets a closure's debug flag, and GNU R's
//! `eval` then browses in it when it is applied. A debug flag set on a
//! closure of base or of the compiler would run the browser, the user's
//! input, inside cmp.R's compile. Whoever implements the flag must count
//! setting it on such a closure as a watched change
//! ([`robigo_rtcore::Cx::watched_changes`]), as a write of a function into
//! base is.
//!
//! Not read yet as GNU R reads it: `R_IsNamespaceEnv` takes a frame's
//! `.__NAMESPACE__.` and its `spec` with `findVarInFrame3(..., TRUE)`,
//! which runs an active binding; robigo-rt's
//! [`crate::dispatch::is_namespace_env`] passes over one (no namespace).
//! cmp.R's `frameTypes` and `topenv` ask it of every frame of a compile's
//! environment. Whoever makes it read through an active binding must make
//! [`crate::cenv::Cenv::of_env`] hand off ([`Reason::Active`]) for a frame
//! that binds either actively, as [`crate::cenv`]'s reader rule does for
//! the other bindings cmp.R reads.

#![allow(unsafe_code)]

use crate::cenv::Need;
use crate::prims::RtState;
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{BindingValue, Cx, Lookup, Ref};

/// Why a JIT compile went to cmp.R: the first trigger it met
/// (`ROBIGO_JIT_STATS` counts them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Reason {
    /// A constant fold not proven pure: `getFoldFun`'s binding is not the
    /// canonical primitive, or an argument is not a plain constant
    /// (cmp.R:446-483).
    Fold,
    /// A pure fold signalled a condition, which constantFoldCall's
    /// `tryCatch` takes (cmp.R:476-478): cmp.R signals it too.
    FoldCondition,
    /// `checkConst` on a literal that is an object or a package ALTREP
    /// vector: `mode()` and `length()` dispatch or call its class
    /// (cmp.R:427-432).
    Literal,
    /// A promise would be forced (`findFunDef`'s and `getFoldFun`'s `get()`,
    /// cmp.R:368, 401-408, 449) that is not a lazy-load fetch, or a fetch
    /// whose read runs R code ([`fetch_runs_code`]), which cmp.R's frames
    /// would be on the stack of.
    Force,
    /// A read of an active binding (`get()` runs its function).
    Active,
    /// `checkCall`'s `match.call` (cmp.R:1244-1262) would warn of a partial
    /// match (`options(warnPartialMatchArgs = TRUE)`) or signal its error.
    CheckCall,
    /// `compilerOptions` is not the default, or not bound plainly
    /// (cmp.R:24-36, 997-1008).
    Options,
    /// The compiler's entry points may not be its own: a function of base
    /// or a value of it a compile reads was written, or a binding of the
    /// compiler's namespace unlocked, since R started, or the compiler is
    /// not loaded (`R_cmpfun1` would load it).
    EntryPoint,
    /// cmp.R would give a warning (findLocals', cmpAssign's `as.name`).
    Warning,
    /// cmp.R stops (`cntxt$stop` and its other errors): its condition goes
    /// through `tryCmpfun`'s handler, which reads `e$message`
    /// (cmp.R:3000-3004).
    Stop,
    /// robigo-rt cannot decide without running code (a frame it reads
    /// through code, a namespace not loaded).
    Run,
    /// The evaluation depth left is below what cmp.R's recursion over the
    /// body may take ([`scan`]).
    Depth,
    /// Code that may call `browser()` (`mayCallBrowser`): the closure's
    /// body (cmpfun returns `f`, after which R_cmpfun1 collects, its
    /// finalizers running, and marks it `NOJIT`: cmp.R:2979-2981,
    /// eval.c:1832-1846), a top-level loop (compile returns `e`,
    /// cmp.R:2965-2967), or a function literal among them (cmp.R's
    /// `function` handler declines it, and cmpCall compiles the call as a
    /// call, cmp.R:1143-1155, `findFunDef`'s checks of the literal's body
    /// among its arguments' code, which robigo-rt's compile does not make:
    /// it leaves the literal to `do_function`).
    Browser,
    /// cmp.R's `attr(x, "srcref")` reads (`getExprSrcref`, the `{`
    /// handler's: cmp.R:805-808, 1433, 2983) on the closure or a cell of
    /// its code: `extractSrcref`'s `length()` (and `[[` of a list) on a
    /// classed srcref can find an S3 method of its class (cmp.R:797-803),
    /// or an attribute partially matches `srcref` (`attr()` would read it,
    /// not none).
    Srcref,
    /// An S3 dispatch cmp.R makes may find a method: `$` and `$<-` on its
    /// own context and environment lists (classes `compiler_context` and
    /// `compiler_environment`, cmp.R:307-312, 997-1014: 123 uses), or any
    /// generic on a call or pairlist of the code that is an object
    /// (`body(f)[1]`, `as.list(e)`, `e[[i]]`, `length(e)`: cmp.R:1072-1155,
    /// 2982).
    Dispatch,
    /// cmp.R compiles code robigo-rt's compiler has no port of: a
    /// `function` call whose formals are not a pairlist of names (cmp.R
    /// makes them a MAKECLOSURE's, whose closure robigo-rt cannot make:
    /// the translation raises there), a `.Internal` of a list whose first
    /// element is a symbol (`cmpBuiltin` of the list as its call; and
    /// `is.simpleInternal`'s of one in a definition), a handler of stats'
    /// (`safeStatsInternals`, for a frame made by hand that names itself
    /// stats: robigo-rt has none), an assignment `checkAssign` refuses
    /// (`cmpAssign`'s `cmpSpecial`: CALLSPECIAL `<-`, whose value do_set
    /// evaluates, so a `return` or `break` there is the interpreter's:
    /// cmp.R:1613-1629, 1676-1701).
    Unported,
}

impl Reason {
    /// Every reason, in [`Reason::index`] order.
    pub const ALL: [Reason; 16] = [
        Reason::Fold,
        Reason::FoldCondition,
        Reason::Literal,
        Reason::Force,
        Reason::Active,
        Reason::CheckCall,
        Reason::Options,
        Reason::EntryPoint,
        Reason::Warning,
        Reason::Stop,
        Reason::Run,
        Reason::Depth,
        Reason::Browser,
        Reason::Srcref,
        Reason::Dispatch,
        Reason::Unported,
    ];

    /// Its index in [`Reason::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }

    /// The name the reports and `tests/rt/jit-handoffs.txt` use.
    pub fn name(self) -> &'static str {
        match self {
            Reason::Fold => "fold",
            Reason::FoldCondition => "fold-condition",
            Reason::Literal => "literal",
            Reason::Force => "force",
            Reason::Active => "active",
            Reason::CheckCall => "check-call",
            Reason::Options => "options",
            Reason::EntryPoint => "entry-point",
            Reason::Warning => "warning",
            Reason::Stop => "stop",
            Reason::Run => "run",
            Reason::Depth => "depth",
            Reason::Browser => "browser",
            Reason::Srcref => "srcref",
            Reason::Dispatch => "dispatch",
            Reason::Unported => "unported",
        }
    }
}

/// The licence to evaluate one fold of a routed compile: its function is
/// the canonical primitive and its arguments plain constants
/// ([`fold_licence`], the only maker).
pub struct PureFold {
    _sealed: (),
}

/// The licence to evaluate a fold whose purity is not proven: only a
/// compile that is not routed has one (`v2`'s and `always`' own V2
/// compiles, robigo-rt's today: the observable-fold path that step 4 of
/// the ruling deletes).
pub struct Unproven {
    _sealed: (),
}

/// What [`crate::fold::Round::resolve`] evaluates a fold under.
pub enum Licence {
    Pure(PureFold),
    Unproven(Unproven),
}

/// Whether the compile is routed: the switch is `auto` ([`crate::jit::Compiler`]).
#[inline]
pub fn routes(st: &RtState) -> bool {
    st.compiler.get() == crate::jit::Compiler::Auto
}

/// The classifier of a fold `fun(args)` named `sym`, which the compile
/// asked for ([`crate::fold::FoldReq`]), with `args` its argument values as
/// they come to it (constants of the source, earlier folds' values): a
/// [`PureFold`], or why not. Outside a routed compile every fold is
/// [`Licence::Unproven`].
///
/// # Safety
/// `sym`, `fun` and `args` are live objects of `cx`'s isolate.
// R: cmp.R:getFoldFun, constantFoldCall (cmp.R:446-483)
pub unsafe fn fold_licence(
    cx: &Cx,
    st: &RtState,
    routed: bool,
    sym: Sexp,
    fun: Sexp,
    args: &[Sexp],
) -> Result<Licence, Reason> {
    if !routed {
        return Ok(Licence::Unproven(Unproven { _sealed: () }));
    }
    // SAFETY: the caller's contract.
    unsafe {
        // `get(var, .BaseNamespaceEnv)` now: the primitive names.c binds to
        // the name, the one the try asked for
        let Some(off) = st.by_sym.get(sym) else { return Err(Reason::Fold) };
        let canonical = st.objs[off].bind(cx).sexp();
        if fun != canonical || !matches!(fun.typ(), BUILTINSXP | SPECIALSXP) {
            return Err(Reason::Fold);
        }
        match crate::cenv::base_value(cx, sym, true) {
            Ok(Some(v)) if v == canonical => {}
            _ => return Err(Reason::Fold),
        }
        if !args.iter().all(|&a| plain_constant(cx, a)) {
            return Err(Reason::Fold);
        }
    }
    Ok(Licence::Pure(PureFold { _sealed: () }))
}

/// An attribute-free vector of one of cmp.R's `constModes`, not an object,
/// not S4 and not of a package ALTREP class.
///
/// # Safety
/// `v` is a live object.
unsafe fn plain_constant(cx: &Cx, v: Sexp) -> bool {
    // SAFETY: the caller's contract.
    let r = unsafe { Ref::from_sexp(v, cx) };
    matches!(r.sexptype(), NILSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP)
        // SAFETY: as above.
        && unsafe { v.attrib_raw() } == cx.nil().sexp()
        && !r.is_object()
        && !r.is_s4()
        && !r.needs_rooted_altrep()
}

/// Whether cmp.R's use of `v` could run a user's code: an object, whose
/// S3 or S4 methods its generic calls dispatch to (`length`, `$`, `[[`,
/// `==`, `names`, ...), or a vector of a package's ALTREP class, whose
/// length and elements are its class's methods. The one rule for every
/// value a routed compile takes from outside the code's own cells: a
/// literal of the code ([`literal`], [`scan`]) and a value read from an
/// environment or an attribute (`crate::cenv`'s readers).
pub fn dispatches(v: Ref<'_>) -> bool {
    v.is_object() || v.needs_rooted_altrep()
}

/// `checkConst(e)` on the literal `e` runs no code: `mode(e)` and
/// `length(e)` (cmp.R:427-432) dispatch on an object (`length.cls`), and
/// a package ALTREP vector's length is its class's method ([`dispatches`]).
/// Checked before its length or elements are looked at.
///
/// # Safety
/// `e` is a live object.
// R: cmp.R:checkConst
pub unsafe fn literal(cx: &Cx, e: Sexp) -> Result<(), Need> {
    // SAFETY: the caller's contract.
    if dispatches(unsafe { Ref::from_sexp(e, cx) }) {
        return Err(Need::Handoff(Reason::Literal));
    }
    Ok(())
}

/// Whether forcing promise `p` is a fetch of base's lazy loading, which
/// a routed compile forces itself (the ruling's point 4): not forced and
/// not under evaluation, its code `makeLazy`'s `lazyLoadDBfetch(key,
/// datafile, compressed, envhook)` with the key a literal, the function's
/// name bound, from the promise's environment, to the canonical primitive,
/// and the other three bound plainly in that environment's frame
/// (`lazyLoadDBexec`'s locals, baseloader.R's).
///
/// # Safety
/// `p` is a live promise of `cx`'s isolate.
// R: builtin.c:do_makelazy, lazyload.R:lazyLoadDBexec, baseloader.R
pub unsafe fn lazy_load_fetch(cx: &Cx, st: &RtState, p: Sexp) -> bool {
    // SAFETY: the caller's contract; the promise's fields are live.
    unsafe {
        if p.typ() != PROMSXP || p.promise_tag() != 0 || p.car() != cx.unbound().sexp() || p.gp() != 0 {
            return false;
        }
        let (code, env) = (p.cdr(), p.tag());
        if code.typ() != LANGSXP || env.typ() != ENVSXP {
            return false;
        }
        let fetch = st.syms.lazy_load_db_fetch;
        let names = [b"datafile".as_slice(), b"compressed", b"envhook"];
        let el = crate::cenv::elements(cx, code, false);
        if el.len() != 5 || el[0].0 != fetch || el[1].0.typ() != INTSXP {
            return false;
        }
        for (i, n) in names.iter().enumerate() {
            let (a, tag) = el[i + 2];
            if tag != cx.nil().sexp() || a.typ() != SYMSXP || crate::cenv::name(cx, a) != *n {
                return false;
            }
            let Some(s) = Ref::from_sexp(a, cx).as_sym() else { return false };
            let Some(e) = crate::dispatch::env_ref(Ref::from_sexp(env, cx)) else { return false };
            match cx.frame_binding(e, s) {
                Lookup::Bound(b) => match b.get(cx) {
                    BindingValue::Value(v) if v.sexptype() != PROMSXP => {}
                    BindingValue::Deferred => {}
                    _ => return false,
                },
                _ => return false,
            }
        }
        let Some(off) = st.by_sym.get(fetch) else { return false };
        let canonical = st.objs[off].bind(cx).sexp();
        let Some(s) = Ref::from_sexp(fetch, cx).as_sym() else { return false };
        let mut e = env;
        while e != cx.empty_env().sexp() && e.typ() == ENVSXP {
            let Some(er) = crate::dispatch::env_ref(Ref::from_sexp(e, cx)) else { return false };
            match cx.frame_binding(er, s) {
                Lookup::Unbound => e = robigo_heap::env::enclos(e),
                Lookup::Bound(b) => {
                    return matches!(b.get(cx), BindingValue::Value(v) if v.sexp() == canonical);
                }
                Lookup::Special => return false,
            }
        }
        false
    }
}

/// Whether forcing lazy-load fetch `p` ([`lazy_load_fetch`]) would run R
/// code besides its read: its record's read would call a hook,
/// `findPackageEnv` or `..getNamespace` for a namespace not registered
/// (which loads it, its hooks and `.onLoad` among it), or force a promise
/// (`crate::serialize::fetch_runs_code`). GNU R runs that code under cmp.R's
/// frames (`sys.calls()` shows them), so the routing hands the compile off
/// ([`Reason::Force`]) without forcing it, and cmp.R forces it. `datafile`
/// and `compressed` are read from the promise's environment as its
/// evaluation would read them (bound plainly, [`lazy_load_fetch`]): a
/// promise there not forced yet counts as code.
// R: serialize.c:do_lazyLoadDBfetch, ReadItem
pub fn fetch_runs_code(cx: &mut Cx, p: robigo_rtcore::Root<'_>) -> robigo_rtcore::RResult<bool> {
    cx.scope(|cx, s| {
        // SAFETY: a live promise whose code is `lazy_load_fetch`'s five
        // elements; nothing collects before they are rooted.
        let (key, args, env) = unsafe {
            let x = p.bind(cx).sexp();
            let el = crate::cenv::elements(cx, x.cdr(), false);
            let r = |v: Sexp| Ref::from_sexp(v, cx);
            ((r(el[1].0)), [r(el[2].0), r(el[3].0)], r(x.tag()))
        };
        let (key, env) = (s.root(cx, key), s.root(cx, env));
        let args = args.map(|a| s.root(cx, a));
        let mut vals = Vec::with_capacity(2);
        for sym in args {
            let o = s.out(cx);
            let v = o.root();
            cx.find_var_in_frame3(env, sym, true, o)?;
            let x = v.bind(cx);
            if x.sexptype() == PROMSXP {
                // SAFETY: a live promise; its value cell is live.
                let value = unsafe { x.sexp().car() };
                if value == cx.unbound().sexp() {
                    return Ok(true);
                }
                // SAFETY: a live object.
                vals.push(s.root(cx, unsafe { Ref::from_sexp(value, cx) }));
                continue;
            }
            vals.push(v);
        }
        crate::serialize::fetch_runs_code(cx, key, vals[0], vals[1])
    })
}

/// What every routed compile reads first, as cmp.R's `cmpfun` and
/// `compile` do before anything else: the compiler's entry points are its
/// own (no function of base or value of it a compile reads written, and
/// no binding of the compiler's namespace unlocked, since the routing
/// began watching them, [`watch`], the compiler's namespace
/// loaded, and the one registered now the one watched, [`watched`]), no
/// write into the handler tables cmp.R reads ([`WATCHED_TABLES`]), no
/// method cmp.R's S3 dispatches may find defined since then
/// ([`WATCHED_METHODS`]), `attr()` gives no partial match's warning, an
/// assignment that extends a vector none (`check.bounds`), and
/// `compilerOptions`, as
/// `make.toplevelContext`'s four `getCompilerOption` reads see it, is the
/// default: the binding of `compilerOptions` an environment, its four
/// bindings plain (a lazy binding's promise reported as [`Need::Force`],
/// forced by the caller when it is a lazy-load fetch) and `optimize = 2`,
/// `suppressAll = TRUE`, `suppressNoSuperAssignVar = FALSE`,
/// `suppressUndefined = c(".Generic", ".Method", ".Random.seed", ".self")`,
/// none with attributes.
///
/// # Safety
/// Nothing collects while it runs (it reads raw bindings).
// R: eval.c:R_cmpfun1; cmp.R:24-36 (compilerOptions, getCompilerOption),
// cmp.R:997-1008 (make.toplevelContext), cmp.R:2961-2998 (compile, cmpfun)
pub unsafe fn entry(cx: &Cx, st: &RtState) -> Result<(), Need> {
    let Some(base) = st.routing_baseline.get() else {
        return Err(Need::Handoff(Reason::EntryPoint));
    };
    if cx.watched_changes() != base.changes {
        return Err(Need::Handoff(Reason::EntryPoint));
    }
    if cx.method_defs() != base.defs {
        return Err(Need::Handoff(Reason::Dispatch));
    }
    // (cmp.R's `attr()` reads would warn of a partial match: the `srcref`
    // of code, a frame's `name`; FALSE by default)
    if cx.warn_partial_match_attr() {
        return Err(Need::Handoff(Reason::Warning));
    }
    // (cmp.R's assignments that extend a vector, `labels[[name]] <-
    // codeCount` and others, warn under `check.bounds`, which
    // subassign.c's EnlargeVector reads at each one; FALSE by default)
    // SAFETY: the caller's contract.
    if unsafe { crate::cenv::check_bounds(cx)? } {
        return Err(Need::Handoff(Reason::Warning));
    }
    // SAFETY: the caller's contract.
    match unsafe { compiler_namespace(cx)? } {
        // SAFETY: as above.
        Some(ns) if unsafe { watched(ns) } => unsafe { default_options(cx, ns) },
        _ => Err(Need::Handoff(Reason::EntryPoint)),
    }
}

/// Whether the compiler's namespace registered now, `ns`, is the one whose
/// unlocks the routing counts ([`crate::jit::init_jit_enabled`] marked it,
/// [`robigo_rtcore::Cx::watch_unlocks`]). One loaded later (the compiler
/// unloaded and loaded again, or loaded first after start-up) is not:
/// what changed its bindings between its load and now is not known, so
/// the watch is not armed on it, and every compile goes to cmp.R.
///
/// # Safety
/// `ns` is a live environment.
unsafe fn watched(ns: Sexp) -> bool {
    // SAFETY: the caller's contract; `extra` is header state.
    unsafe { ns.extra() & robigo_heap::extra::env::WATCH_UNLOCK != 0 }
}

/// The counts [`entry`] compares with: [`robigo_rtcore::Cx::watched_changes`]
/// and [`robigo_rtcore::Cx::method_defs`] when the routing began watching
/// ([`watch`]).
#[derive(Clone, Copy, Debug, robigo_rtcore::Persist)]
pub struct Baseline {
    pub changes: u64,
    pub defs: u64,
}

/// The method names cmp.R's S3 dispatches may look up in a compile the
/// routing keeps, as (generic, class): `tests/rt/cmp-dispatch.txt`'s
/// `watch` rows (a unit test holds the two equal), which says how the
/// table was made (every dispatch logged while cmp.R ran,
/// `ROBIGO_DISPATCH_LOG`, over tests/rt, the corpora and a compile of every
/// closure of base and the compiler, then cmp.R read for the generic calls
/// the runs did not reach). The classes are those of the values cmp.R
/// makes itself: the implicit classes of the code it walks (`as.list` on a
/// call's arguments, `e[-1]`, whose implicit class is lang2str's of its
/// first element: `call`, `if`, `while`, `for`, `(`, `{`, `=`, `<-`; or
/// `NULL`), of its name vectors (`unique`, `union`), of an index sequence
/// (`rev`), the lists it classes (`compiler_context`,
/// `compiler_environment`), and a srcref of GNU R's own class (`length`,
/// `[[` in `extractSrcref`); usemethod tries `default` after them. A
/// srcref, call or literal of another class hands off where the code is
/// scanned ([`scan`], [`srcref_attr`]). [`watch`] marks each name
/// (`generic.class`, GNU R's `installS3Signature`), and a definition of
/// one anywhere hands every compile off ([`Reason::Dispatch`]).
// R: objects.c:usemethod, R_LookupMethod, installS3Signature; attrib.c:lang2str
pub const WATCHED_METHODS: &[(&str, &str)] = &[
    ("$", "compiler_context"),
    ("$", "compiler_environment"),
    ("$", "default"),
    ("$<-", "compiler_context"),
    ("$<-", "compiler_environment"),
    ("$<-", "default"),
    ("as.list", "("),
    ("as.list", "<-"),
    ("as.list", "="),
    ("as.list", "NULL"),
    ("as.list", "call"),
    ("as.list", "default"),
    ("as.list", "for"),
    ("as.list", "if"),
    ("as.list", "pairlist"),
    ("as.list", "while"),
    ("as.list", "{"),
    ("length", "default"),
    ("length", "srcref"),
    ("rev", "default"),
    ("rev", "integer"),
    ("rev", "numeric"),
    ("unique", "NULL"),
    ("unique", "character"),
    ("unique", "default"),
    ("[[", "default"),
    ("[[", "srcref"),
];

/// The environments of the compiler's namespace that cmp.R reads and a
/// user can write without unlocking a binding (each unlocked and hashed):
/// the inline handlers' tables (`tryInline`'s `getInlineInfo`,
/// cmp.R:1306-1329, `getSetterInlineHandler` and
/// `getGetterInlineHandler`, cmp.R:1542-1555, 1579-1592). [`watch`]
/// counts every write into them. The namespace's other environments are
/// not cmp.R's to read in a compile (`.__NAMESPACE__.`, its own
/// `.__S3MethodsTable__.`: cmp.R's dispatches look in base's), but for
/// `compilerOptions`, whose four values [`entry`] compares each compile
/// ([`default_options`]).
pub const WATCHED_TABLES: [&[u8]; 3] = [b"inlineHandlers", b"setterInlineHandlers", b"getterInlineHandlers"];

/// `#[persist(with = "crate::purity::watched_fetches_persist")]` for
/// `RtState::watched_fetches`: encodes each `(offset, &'static [u8])` entry as
/// `(offset, table_index)` into `WATCHED_TABLES`.
pub(crate) mod watched_fetches_persist {
    use super::WATCHED_TABLES;
    use robigo_rtcore::{Persist, PersistDecoder, PersistDiff, PersistEncoder, PersistError};
    use std::cell::RefCell;

    pub(crate) fn encode(field: &RefCell<Vec<(u64, &'static [u8])>>, enc: &mut PersistEncoder) {
        let v = field.borrow();
        enc.write_usize(v.len());
        for &(off, name) in v.iter() {
            let idx = WATCHED_TABLES
                .iter()
                .position(|&t| t == name)
                .expect("robigo: watched_fetches name not in WATCHED_TABLES");
            let idx = u8::try_from(idx).expect("robigo: WATCHED_TABLES length exceeds u8::MAX");
            off.persist_encode(enc);
            idx.persist_encode(enc);
        }
    }

    pub(crate) fn decode(dec: &mut PersistDecoder<'_>) -> Result<RefCell<Vec<(u64, &'static [u8])>>, PersistError> {
        let len = dec.read_usize()?;
        // `watch()` records at most one unfetched lazy-load binding per
        // `WATCHED_TABLES` entry, so the list never exceeds
        // `WATCHED_TABLES.len()`; reject longer lengths as corrupt.
        if len > WATCHED_TABLES.len() {
            return Err(PersistError::LengthOverflow);
        }
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let off = u64::persist_decode(dec)?;
            let raw_idx = u8::persist_decode(dec)?;
            let name = *WATCHED_TABLES
                .get(raw_idx as usize)
                .ok_or(PersistError::InvalidTag { what: "WATCHED_TABLES", got: u32::from(raw_idx) })?;
            out.push((off, name));
        }
        Ok(RefCell::new(out))
    }

    pub(crate) fn diff(
        a: &RefCell<Vec<(u64, &'static [u8])>>,
        b: &RefCell<Vec<(u64, &'static [u8])>>,
        cmp: &mut PersistDiff,
    ) {
        let (va, vb) = (a.borrow(), b.borrow());
        if va.len() != vb.len() {
            cmp.record_diff(format!("watched_fetches len {} vs {}", va.len(), vb.len()));
            return;
        }
        for (i, (x, y)) in va.iter().zip(vb.iter()).enumerate() {
            cmp.push_index(i);
            if x != y {
                cmp.record_diff(format!("{x:?} vs {y:?}"));
            }
            cmp.pop();
        }
    }
}

/// The values of base that cmp.R or V2 reads in a compile and that are no
/// function (a write in base of a function-like value is counted under
/// any name: `Cx::watched_changes`): `constNames` (`constantFoldSym`'s
/// `get(var, .BaseNamespaceEnv)`, cmp.R:425; [`crate::cenv::base_value`]),
/// the environments cmp.R names (`.BaseNamespaceEnv`, `.GlobalEnv`: in
/// `findHomeNS`, `nsName`, `isBaseVar`, `frameTypes`, ...), `args()`'s
/// tables of the primitives' formals (`.ArgsEnv`, `.GenericArgsEnv`:
/// builtin.c:do_args; [`crate::compile`]'s `primitive_args`), and base's
/// S3 methods table, where cmp.R's dispatches look. A write of one in base
/// (after an `unlockBinding`) is counted, as a write of a function is.
/// Any other write in base is counted exactly when the binding's value
/// before or after it is function-like: a function, an active binding, or
/// a promise not forced yet (a lazy-load binding of base nothing has read,
/// which may hold a function); a forced promise is judged by its value.
/// So `Sys.timezone()`'s write of `.sys.timezone` (a string) is not
/// counted, and neither is a write of `letters` once it has been read; a
/// write of `letters` while its lazy-load promise is unforced is.
// R: cmp.R:constNames; builtin.c:do_args; objects.c:R_LookupMethod
pub const WATCHED_BASE_VALUES: [&[u8]; 8] =
    [b"pi", b"T", b"F", b".BaseNamespaceEnv", b".GlobalEnv", b".ArgsEnv", b".GenericArgsEnv", b".__S3MethodsTable__."];

/// The routing's watch of base, armed as base is locked (`lock_base`,
/// right after the system profile: GNU R's `setup_Rmainloop` runs the
/// site and user profiles, `.RData`, `.First` and `.First.sys` after it
/// and enables the JIT last, main.c:1081-1212, so user code may run
/// before the JIT's init): each of [`WATCHED_METHODS`]' names has every
/// definition counted from now on, each of [`WATCHED_BASE_VALUES`] its
/// writes in base (with every write of a function-like value there), and
/// the counts now ([`Baseline`]) are the ones the routing compares with
/// once armed ([`watch`]). Base's own unlocks (`.Device`, `.Devices`) are
/// before it; anything after it that can change a compile, a profile's
/// write of a function into base or a method of a watched name among them,
/// hands every compile off.
pub fn watch_base(cx: &mut Cx) -> robigo_rtcore::RResult<()> {
    cx.scope(|cx, s| {
        for &(generic, class) in WATCHED_METHODS {
            let name = [generic.as_bytes(), b".", class.as_bytes()].concat();
            let sym = cx.install_rooted(s, &name)?;
            cx.watch_defs(sym);
        }
        for name in WATCHED_BASE_VALUES {
            let sym = cx.install_rooted(s, name)?;
            cx.watch_base_writes(sym);
        }
        Ok(())
    })?;
    let base = Baseline { changes: cx.watched_changes(), defs: cx.method_defs() };
    crate::prims::state(cx).early_baseline.set(Some(base));
    crate::witness::installed_base(cx);
    Ok(())
}

/// The routing's watch of the compiler, armed by the JIT's init
/// ([`crate::jit::init_jit_enabled`]) when it loaded the compiler's
/// namespace itself (`fresh`): one loaded before it was loaded by a
/// profile, `.First` or a package, which may have written the handler
/// tables before the watch could count it. Armed, the namespace has its
/// unlocks and enclosure changes counted with base's writes, and each of
/// [`WATCHED_TABLES`] every write; the baseline is the counts taken as
/// base was locked ([`watch_base`]). A namespace without the tables, or
/// one not hashed, or one loaded before, is not armed: every compile then
/// goes to cmp.R ([`watched`]).
///
/// A table still behind its lazy-load binding is not fetched here (the
/// three hold every inline handler's code: some 4 MB that V2 never
/// reads): its record is noted ([`crate::prims::RtState::watched_fetches`])
/// and the value armed as it is fetched ([`watch_fetched`]). The
/// namespace's bindings are locked (an unlock is counted), so the binding's
/// promise is the only way to the table, and no code holds it before the
/// fetch returns.
///
/// Counts never go down: a method defined and then removed hands off for
/// the rest of the session, as a table written back does. Counting live
/// definitions exactly would take a count per name kept through every
/// binding's removal and every frame's collection (a method in a frame
/// that dies), for a case no ordinary program has.
pub fn watch(cx: &mut Cx, fresh: bool) -> robigo_rtcore::RResult<()> {
    if !fresh {
        return Ok(());
    }
    let armed = cx.scope(|cx, s| {
        // SAFETY: the registry, a live environment; a read allocates nothing.
        let ns = unsafe { crate::cenv::binding_value(cx, cx.namespace_registry().sexp(), b"compiler") };
        let Ok(Some(ns)) = ns else { return Ok(false) };
        // SAFETY: a live value of the registry.
        if unsafe { ns.typ() } != ENVSXP {
            return Ok(false);
        }
        // SAFETY: a namespace of the registry, an environment.
        let ns = s.root(cx, unsafe { Ref::from_sexp(ns, cx) });
        let mut tables = Vec::with_capacity(WATCHED_TABLES.len());
        let mut records = Vec::with_capacity(WATCHED_TABLES.len());
        for name in WATCHED_TABLES {
            // SAFETY: the namespace, rooted; a read allocates nothing.
            match unsafe { crate::cenv::binding_value(cx, ns.bind(cx).sexp(), name) } {
                // SAFETY: a live value of the namespace.
                Ok(Some(t)) if unsafe { t.typ() } == ENVSXP => {
                    // SAFETY: as above.
                    tables.push((name, s.root(cx, unsafe { Ref::from_sexp(t, cx) })));
                }
                // (the table's lazy-load binding, not fetched yet: its
                // record, the fetch call's key's offset)
                // SAFETY: a promise of a live binding; its code a call
                // whose second element is the key (lazy_load_fetch).
                Err(Need::Force(p)) if unsafe { lazy_load_fetch(cx, crate::prims::state(cx), p) } => {
                    // SAFETY: as above.
                    let key = unsafe { p.cdr().cdr().car() };
                    // SAFETY: an INTSXP (lazy_load_fetch), its length read first.
                    let off = unsafe { (key.std_len() == 2).then(|| *(key.std_data() as *const i32)) };
                    match off.and_then(|o| u64::try_from(o).ok()) {
                        Some(o) => records.push((o, name)),
                        None => return Ok(false),
                    }
                }
                _ => return Ok(false),
            }
        }
        for &(name, t) in &tables {
            if !cx.watch_writes(t) {
                return Ok(false);
            }
            crate::witness::installed_table(cx, name, t.bind(cx));
        }
        crate::prims::state(cx).watched_fetches.replace(records);
        cx.watch_unlocks(ns);
        crate::witness::installed_compiler(cx, ns.bind(cx));
        Ok(true)
    })?;
    if !armed {
        return Ok(());
    }
    let st = crate::prims::state(cx);
    // (no lock_base before: an embedding's own start; the counts now)
    let base = st.early_baseline.get().unwrap_or(Baseline { changes: cx.watched_changes(), defs: cx.method_defs() });
    st.routing_baseline.set(Some(base));
    Ok(())
}

/// A value `v` that `lazyLoadDBfetch` read from record `off` of the
/// compiler's database ([`crate::serialize`]): when it is one of the handler tables
/// [`watch`] left to be fetched, its writes are counted from now on, as
/// [`watch`] counts a table fetched before it. A table that cannot be
/// watched (not hashed) hands every compile off. Its record leaves the
/// list (a copy of the binding's promise fetched again makes a table that
/// cmp.R does not read). A fetch of any other record compares its offset
/// with the ones left, and looks for its package only on a match: in a
/// session where cmp.R never runs the three stay listed, and every fetch
/// pays that compare.
pub fn watch_fetched(cx: &mut Cx, off: u64, v: robigo_rtcore::Root<'_>) {
    let name = {
        let mut records = crate::prims::state(cx).watched_fetches.borrow_mut();
        let Some(i) = records.iter().position(|&(o, _)| o == off) else { return };
        records.swap_remove(i).1
    };
    crate::witness::installed_table(cx, name, v.bind(cx));
    if !cx.watch_writes(v) {
        // (a count no change reaches: a change from now on, for good)
        let st = crate::prims::state(cx);
        if let Some(b) = st.routing_baseline.get() {
            st.routing_baseline.set(Some(Baseline { changes: u64::MAX, ..b }));
        }
    }
}

/// [`entry`] for a compile from source that no JIT compile asked for (the
/// crosscheck's, [`crate::compile`]), which compares with code cmp.R made
/// earlier, maybe at GNU R's build: no function of base or value of it a
/// compile reads written, no binding of the compiler's namespace
/// unlocked, nothing written into the handler
/// tables and no watched method defined, since the routing began watching
/// them (one may have held another value when cmp.R compiled; before then,
/// the changes are base's start-up's own), and the options
/// are the default, or the compiler is not loaded, or is loading and has
/// not bound them yet (they are then the default cmp.R starts with).
///
/// # Safety
/// As for [`entry`].
pub unsafe fn source_state(cx: &Cx, st: &RtState) -> Result<(), Need> {
    let base = st.routing_baseline.get();
    if base.is_some_and(|b| cx.watched_changes() != b.changes) {
        return Err(Need::Handoff(Reason::EntryPoint));
    }
    if base.is_some_and(|b| cx.method_defs() != b.defs) {
        return Err(Need::Handoff(Reason::Dispatch));
    }
    if cx.warn_partial_match_attr() {
        return Err(Need::Handoff(Reason::Warning));
    }
    // (cmp.R's assignments that extend a vector, `labels[[name]] <-
    // codeCount` and others, warn under `check.bounds`, which
    // subassign.c's EnlargeVector reads at each one; FALSE by default)
    // SAFETY: the caller's contract.
    if unsafe { crate::cenv::check_bounds(cx)? } {
        return Err(Need::Handoff(Reason::Warning));
    }
    // SAFETY: the caller's contract.
    unsafe {
        match compiler_namespace(cx)? {
            Some(ns) if !matches!(crate::cenv::binding_value(cx, ns, b"compilerOptions"), Ok(None)) => {
                if base.is_some() && !watched(ns) {
                    return Err(Need::Handoff(Reason::EntryPoint));
                }
                default_options(cx, ns)
            }
            _ => Ok(()),
        }
    }
}

/// The compiler's namespace, None when it is not loaded.
///
/// # Safety
/// As for [`entry`].
unsafe fn compiler_namespace(cx: &Cx) -> Result<Option<Sexp>, Need> {
    // SAFETY: the registry is a live environment; its binding is read raw,
    // and a value it holds is live.
    unsafe {
        match crate::cenv::binding_value(cx, cx.namespace_registry().sexp(), b"compiler") {
            Ok(Some(ns)) if ns.typ() == ENVSXP => Ok(Some(ns)),
            Err(Need::Force(p)) => Err(Need::Force(p)),
            // (a namespace cmp.R's use would dispatch on)
            Err(Need::Handoff(Reason::Dispatch)) => Err(Need::Handoff(Reason::Dispatch)),
            _ => Ok(None),
        }
    }
}

/// [`entry`]'s `compilerOptions` check in the compiler's namespace `ns`.
///
/// # Safety
/// As for [`entry`]; `ns` is a live environment.
unsafe fn default_options(cx: &Cx, ns: Sexp) -> Result<(), Need> {
    let opt = |r: Result<Option<Sexp>, Need>| match r {
        Ok(Some(v)) => Ok(v),
        Err(Need::Force(p)) => Err(Need::Force(p)),
        Err(Need::Gc(e)) => Err(Need::Gc(e)),
        Err(Need::Handoff(Reason::Dispatch)) => Err(Need::Handoff(Reason::Dispatch)),
        _ => Err(Need::Handoff(Reason::Options)),
    };
    // SAFETY: the namespace and compilerOptions are live environments;
    // their bindings are read raw.
    unsafe {
        let o = opt(crate::cenv::binding_value(cx, ns, b"compilerOptions"))?;
        if o.typ() != ENVSXP {
            return Err(Need::Handoff(Reason::Options));
        }
        let nil = cx.nil().sexp();
        let plain = |v: Sexp, t: u8, n: usize| v.typ() == t && v.attrib_raw() == nil && v.std_len() as usize == n;
        let optimize = opt(crate::cenv::binding_value(cx, o, b"optimize"))?;
        if !(plain(optimize, REALSXP, 1) && *(optimize.std_data() as *const f64) == 2.0) {
            return Err(Need::Handoff(Reason::Options));
        }
        let lgl = |v: Sexp, want: i32| plain(v, LGLSXP, 1) && *(v.std_data() as *const i32) == want;
        if !lgl(opt(crate::cenv::binding_value(cx, o, b"suppressAll"))?, 1)
            || !lgl(opt(crate::cenv::binding_value(cx, o, b"suppressNoSuperAssignVar"))?, 0)
        {
            return Err(Need::Handoff(Reason::Options));
        }
        let undef = opt(crate::cenv::binding_value(cx, o, b"suppressUndefined"))?;
        const UNDEF: [&[u8]; 4] = [b".Generic", b".Method", b".Random.seed", b".self"];
        if !plain(undef, STRSXP, UNDEF.len()) {
            return Err(Need::Handoff(Reason::Options));
        }
        for (i, want) in UNDEF.iter().enumerate() {
            let c = *(undef.std_data() as *const Sexp).add(i);
            if c == cx.na_string().as_ref().sexp() || c.char_bytes() != *want {
                return Err(Need::Handoff(Reason::Options));
            }
        }
    }
    Ok(())
}

/// `cmpfun`'s read of closure `f`'s srcref (`getExprSrcref(f)`, for a body
/// that is not a `{` call, after `mayCallBrowser`: cmp.R:2979-2983), when
/// it may run R code or read another attribute ([`srcref_attr`]). A `{`
/// body's srcrefs are the `{` call's own, read with its code ([`scan`]).
///
/// # Safety
/// `f` is a live closure; nothing collects while it runs.
// R: cmp.R:cmpfun, getExprSrcref
pub unsafe fn srcref_dispatch(cx: &Cx, st: &RtState, f: Sexp) -> Result<(), Need> {
    // SAFETY: the caller's contract: the closure and its body are live.
    unsafe {
        let body = f.cdr();
        if body.typ() == LANGSXP && body.car() == st.syms.brace {
            return Ok(());
        }
        srcref_attr(cx, f)
    }
}

/// cmp.R's `attr(x, "srcref")` on `x` (the closure, a cell of its code: a
/// `{` call's block srcrefs, `getExprSrcref` on each expression cmp.R
/// compiles while it tracks srcrefs, cmp.R:805-808, 862, 1433) and
/// `extractSrcref` on what it reads (cmp.R:797-803), when either may do
/// more than V2's read: an attribute whose name starts with `srcref` but
/// is not it (`attr()` matches it partially and reads it, or none when
/// two do) hands off, and so does a `srcref` that is an object of a class
/// other than GNU R's own, `"srcref"`, alone: extractSrcref's `length`
/// (a list's or an integer vector's: `is.list(sref) && length(sref) >=
/// idx`, `is.integer(sref) && length(sref) >= 6`) and `[[` (a list's:
/// `sref[[idx]]`) dispatch on it, and a method of the class may be bound
/// anywhere. For class `srcref` (and the default usemethod tries after
/// it) the names are watched ([`WATCHED_METHODS`]: `length.srcref`,
/// `[[.srcref`, ...), so the read is V2's unless one is defined
/// ([`entry`]). An `NA` class entry is no exception (GNU R names its
/// method `length.NA`, objects.c:498): it hands off.
///
/// # Safety
/// `x` is live; nothing collects while it runs.
// R: attrib.c:do_attr; cmp.R:extractSrcref; objects.c:R_LookupMethod
unsafe fn srcref_attr(cx: &Cx, x: Sexp) -> Result<(), Need> {
    let handoff = Err(Need::Handoff(Reason::Srcref));
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract: its attributes are live.
    unsafe {
        let mut sref = None;
        let mut a = x.attrib_raw();
        while a != nil && a.typ() == LISTSXP {
            if a.tag().typ() != SYMSXP {
                a = a.cdr();
                continue;
            }
            let name = a.tag().sym_name_bytes();
            if name == b"srcref" {
                sref = Some(a.car());
            } else if name.starts_with(b"srcref") {
                return handoff;
            }
            a = a.cdr();
        }
        let Some(sref) = sref else { return Ok(()) };
        let r = Ref::from_sexp(sref, cx);
        if !r.is_object() {
            return Ok(());
        }
        if r.is_s4() {
            return handoff;
        }
        // (extractSrcref dispatches on a list's or an integer vector's
        // only: `is.list`, `is.integer` first)
        if !matches!(sref.typ(), VECSXP | LISTSXP | EXPRSXP | INTSXP) {
            return Ok(());
        }
        // R_data_class2 of an S3 object: its class attribute
        let Some(class) = attr_raw(cx, sref, b"class") else { return handoff };
        let own = class.typ() == STRSXP
            && class.std_len() == 1
            && *(class.std_data() as *const Sexp) != cx.na_string().as_ref().sexp()
            && (*(class.std_data() as *const Sexp)).char_bytes() == b"srcref";
        if !own {
            return handoff;
        }
    }
    Ok(())
}

/// `x`'s attribute `which` as it is, if it has it.
///
/// # Safety
/// `x` is live.
unsafe fn attr_raw(cx: &Cx, x: Sexp, which: &[u8]) -> Option<Sexp> {
    let tag = cx.find_symbol(which)?.as_ref().sexp();
    // SAFETY: the caller's contract: its attribute list is live.
    unsafe {
        let mut a = x.attrib_raw();
        while a.typ() == LISTSXP {
            if a.tag() == tag {
                return Some(a.car());
            }
            a = a.cdr();
        }
    }
    None
}

/// The code a routed compile of `exprs` (a closure's formals list, its
/// defaults with it, and its body; or a loop) walks, checked once before it
/// starts:
///
/// - its literals ([`literal`]): cmp.R's `constantFold` runs `checkConst`
///   on each literal `cmp` compiles (cmp.R:487-499), and on a literal that
///   is an object or of a package's ALTREP class its `mode()` and
///   `length()` run R code. Every literal of the code is checked, so a
///   literal cmp.R would not compile (a `quote()`'s) hands off too: a
///   compile made by cmp.R needlessly, never one kept wrongly.
/// - its calls and pairlists: one that is an object dispatches (cmp.R's
///   `body(f)[1]`, `as.list(e)`, `e[[i]]`, `length(e)`) and hands off
///   ([`Reason::Dispatch`]); an attribute list's `srcref`, read with
///   `attr()` on a `{` call and on each expression while cmp.R tracks
///   srcrefs, is checked by [`srcref_attr`] (and so is a literal's).
/// - its nesting (calls within calls): cmp.R's recursion over the code
///   takes evaluation depth, so when `options(expressions)` minus the depth
///   now is below the bound for its nesting, cmp.R may stop with
///   "evaluation nested too deeply" (an error tryCmpfun takes: GNU R leaves
///   the closure uncompiled, after a collection that runs finalizers), and
///   the compile goes to cmp.R ([`Reason::Depth`]). The bound for a
///   nesting of n calls is 15 n + 30 levels. GNU R 4.6.2 measured, as the
///   least `expressions` minus the depth at the JIT's entry that still
///   compiles a body nested n deep (`~/.cache/robigo-research/c1r3/
///   depth-measure.R`, n = 10 and 80): `local(...)` (compiled as
///   `(function() e)()`) needs 14.3 n and 12.3 n, a function literal in a
///   default 10.3 n and 8.6 n (two calls a level, `(function() e)()`:
///   counted 2 n here), `tryCatch(e, error = function(e) NULL)` 9.8 n and
///   7.7 n, a call of a closure (`id(id(...))`) 8.7 n and 7.2 n, the
///   inlined forms (`+`, `if`, `{`, `[[`, `<-`, the loops, `switch`, `$`)
///   4.2 n to 7.2 n. The bound is above the worst by 0.7 n + 30 or more
///   (37 levels at n = 10 for `local`, 247 at n = 80). 45 nested generic
///   calls, which GNU R needs about 341 levels for, are bounded at 705:
///   with `expressions = 250` the compile hands off.
///
/// # Safety
/// The elements of `exprs` are live.
// R: cmp.R:constantFold, checkConst; eval.c:R_CheckStack, INCREMENT_EVAL_DEPTH
pub unsafe fn scan(cx: &Cx, exprs: &[Sexp]) -> Result<(), Need> {
    let left = i64::from(cx.expressions()) - i64::from(cx.eval_depth());
    // the deepest nesting within the bound (15 n + 30 <= left)
    let most = (left - 30) / 15;
    if most < 1 {
        return Err(Need::Handoff(Reason::Depth));
    }
    let nil = cx.nil().sexp();
    let mut stack: Vec<(Sexp, i64)> = exprs.iter().map(|&e| (e, 0)).collect();
    while let Some((e, n)) = stack.pop() {
        // SAFETY: the caller's contract: the code's cells are live.
        unsafe {
            let t = e.typ();
            if !matches!(t, LANGSXP | LISTSXP) {
                if t != SYMSXP && e != nil {
                    literal(cx, e)?;
                    if e.attrib_raw() != nil {
                        srcref_attr(cx, e)?;
                    }
                }
                continue;
            }
            if e.attrib_raw() != nil {
                if dispatches(Ref::from_sexp(e, cx)) {
                    return Err(Need::Handoff(Reason::Dispatch));
                }
                srcref_attr(cx, e)?;
            }
            let n = n + (t == LANGSXP) as i64;
            if n > most {
                return Err(Need::Handoff(Reason::Depth));
            }
            let mut a = e;
            while a != nil && matches!(a.typ(), LISTSXP | LANGSXP | DOTSXP) {
                // (an argument list's cell too: cmp.R walks the argument
                // lists as objects, `as.list()` and `[[`)
                if a != e && a.attrib_raw() != nil && dispatches(Ref::from_sexp(a, cx)) {
                    return Err(Need::Handoff(Reason::Dispatch));
                }
                stack.push((a.car(), n));
                a = a.cdr();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// The method names the routing watches are the `watch` rows of the
    /// table scripts/rt-cmp-dispatch.py keeps closed: a row added there
    /// without its name here (or the reverse) fails.
    #[test]
    fn watched_methods_are_the_tables_watch_rows() {
        let table = include_str!("../../../tests/rt/cmp-dispatch.txt");
        let mut rows: Vec<(&str, &str)> = table
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter(|f| f.get(3) == Some(&"watch"))
            .map(|f| (f[0], f[1]))
            .collect();
        rows.sort();
        let mut watched = super::WATCHED_METHODS.to_vec();
        watched.sort();
        assert_eq!(watched, rows);
    }
}
