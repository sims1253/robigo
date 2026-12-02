//! `ROBIGO_JIT_WITNESS=<file>`: the routing's witness (the council's
//! ruling of 2026-12-01 on #1029, point 6). At each JIT compile the routing
//! ([`crate::purity`]) keeps for robigo-rt's compiler (V2) as pure, or as
//! declined without a trace, cmp.R compiles the same closure or loop too,
//! with the JIT off, before V2's outcome is installed, and four things are
//! asserted of cmp.R's run:
//!
//! - no closure outside base and the compiler was applied (a function
//!   record's closure whose environment is not base's, its namespace's or
//!   the compiler's namespace, or a frame of theirs:
//!   [`robigo_rtcore::Cx::set_witness`]);
//! - no condition was signalled (a walk of the handler stack,
//!   `crate::conditions`' `find_handler`);
//! - no promise other than a lazy-load fetch was forced (code evaluated
//!   through the isolate's `eval` hooks, which a promise's force takes, in
//!   an environment outside base and the compiler: a lazy-load fetch's
//!   environment is base's `lazyLoadDBexec` frame);
//! - its outcome (compiled, or left as it is) is V2's, and for a closure
//!   the translation of its byte code matches V2's code
//!   ([`crate::compile::witness_crosscheck`]: the crosscheck's comparison,
//!   an unexpected difference a violation).
//!
//! cmp.R's result is dropped: the run goes on with V2's outcome, as it would
//! without the witness. Each violation is a line of the file (`violation`,
//! the script, the closure or loop, what was seen), and at the end each
//! process that watched a compile writes how many (`watched`), so that a
//! run that watched nothing shows (rt-ci's witness step).

#![allow(unsafe_code)]

use crate::prims;
use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{Cx, Global, Out, RResult, Ref, Root};
use std::cell::{Cell, RefCell};

/// The witness's state (`ROBIGO_JIT_WITNESS` set).
pub struct Witness {
    /// The report file.
    report: std::path::PathBuf,
    /// Whether cmp.R runs under watch now.
    active: Cell<bool>,
    /// What the watch under way has seen.
    found: RefCell<Vec<String>>,
    /// The compiles watched.
    watched: Cell<u64>,
    /// The hooks before the watch under way.
    saved: Cell<Option<robigo_rtcore::Hooks>>,
    /// The compiler's namespace during the watch under way.
    compiler: RefCell<Option<Global>>,
}

impl Clone for Witness {
    /// (a new isolate state's copy: nothing under watch)
    fn clone(&self) -> Witness {
        Witness::new(self.report.clone())
    }
}

impl Witness {
    fn new(report: std::path::PathBuf) -> Witness {
        Witness {
            report,
            active: Cell::new(false),
            found: RefCell::new(Vec::new()),
            watched: Cell::new(0),
            saved: Cell::new(None),
            compiler: RefCell::new(None),
        }
    }

    /// The witness, when `ROBIGO_JIT_WITNESS` names a file.
    pub fn from_env() -> Option<Witness> {
        std::env::var_os("ROBIGO_JIT_WITNESS").filter(|v| !v.is_empty()).map(|v| Witness::new(v.into()))
    }

    fn note(&self, what: String) {
        let mut f = self.found.borrow_mut();
        // (the first few say enough)
        if f.len() < 8 {
            f.push(what);
        }
    }

    fn write(&self, line: &str) {
        use std::io::Write;
        let mut record = String::with_capacity(line.len() + 1);
        record.push_str(line);
        record.push('\n');
        let w = std::fs::OpenOptions::new().create(true).append(true).open(&self.report).and_then(|mut f| {
            f.lock()?;
            let r = f.write_all(record.as_bytes());
            let _ = f.unlock();
            r
        });
        if let Err(e) = w {
            panic!("robigo: ROBIGO_JIT_WITNESS {}: {e}", self.report.display());
        }
    }
}

/// Whether the witness is on.
#[inline]
pub fn enabled(cx: &Cx) -> bool {
    prims::state(cx).witness.is_some()
}

/// A condition is signalled (a walk of the handler stack): noted when
/// cmp.R runs under watch.
pub fn signalled(cx: &Cx) {
    if let Some(w) = &prims::state(cx).witness
        && w.active.get()
    {
        w.note("a condition was signalled".to_owned());
    }
}

/// The script this process runs (its first argument), for the report.
fn script() -> String {
    std::env::args_os().nth(1).map(|a| a.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The process's end: how many compiles it watched, when any.
pub fn at_exit(cx: &Cx) {
    if let Some(w) = &prims::state(cx).witness
        && w.watched.get() > 0
    {
        w.write(&format!("watched\t{}\t{}", script(), w.watched.get()));
    }
}

/// Whether code of `env` is base's or the compiler's: its enclosures reach
/// base's environment, base's namespace or the compiler's namespace before
/// the global environment, the empty one or another namespace.
fn ours(cx: &Cx, env: Sexp, compiler: Option<Sexp>) -> bool {
    let (base, base_ns) = (cx.base_env().sexp(), cx.base_namespace().sexp());
    let (global, empty) = (cx.global_env().sexp(), cx.empty_env().sexp());
    let mut e = env;
    loop {
        if e == base || e == base_ns || Some(e) == compiler {
            return true;
        }
        // SAFETY: a live environment of the chain.
        if e == global || e == empty || unsafe { e.typ() } != ENVSXP {
            return false;
        }
        // SAFETY: as above.
        if crate::dispatch::is_namespace_env(cx, unsafe { Ref::from_sexp(e, cx) }) {
            return false;
        }
        // SAFETY: as above.
        e = unsafe { robigo_heap::env::enclos(e) };
    }
}

fn compiler_ns(cx: &Cx) -> Option<Sexp> {
    let w = prims::state(cx).witness.as_ref()?;
    w.compiler.borrow().as_ref().map(|g| g.bind(cx).sexp())
}

/// [`robigo_rtcore::Hooks::witness_closure`]: a closure's record pushed.
fn witness_closure(cx: &mut Cx, callfun: Sexp) {
    let compiler = compiler_ns(cx);
    // SAFETY: the record's closure, live.
    let (closure, env) = unsafe { (callfun.typ() == CLOSXP, callfun.tag()) };
    if closure && !ours(cx, env, compiler) {
        let what = describe(cx, callfun, true);
        if let Some(w) = &prims::state(cx).witness {
            w.note(format!("a closure outside base and the compiler was applied: {what}"));
        }
    }
}

fn witness_eval(cx: &mut Cx, expr: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    eval_seen(cx, expr, env);
    let saved = prims::state(cx).witness.as_ref().and_then(|w| w.saved.get()).expect("robigo: the witness's hooks");
    (saved.eval)(cx, expr, env, out)
}

fn witness_eval_bytecode(cx: &mut Cx, expr: Root<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    eval_seen(cx, expr, env);
    let saved = prims::state(cx).witness.as_ref().and_then(|w| w.saved.get()).expect("robigo: the witness's hooks");
    (saved.eval_bytecode)(cx, expr, env, out)
}

/// Code a promise's force (or another `eval` through the hooks) evaluates
/// in `env`: noted when `env` is not base's or the compiler's.
fn eval_seen(cx: &Cx, expr: Root<'_>, env: Root<'_>) {
    let compiler = compiler_ns(cx);
    // (a constant evaluates to itself: no code runs)
    // SAFETY: a rooted object.
    let code = matches!(unsafe { expr.bind(cx).sexp().typ() }, SYMSXP | LANGSXP | PROMSXP | BCODESXP | DOTSXP);
    if code && !ours(cx, env.bind(cx).sexp(), compiler) && !inline_call(cx, expr.bind(cx).sexp()) {
        let what = describe(cx, expr.bind(cx).sexp(), false);
        if let Some(w) = &prims::state(cx).witness {
            w.note(format!("code was evaluated outside base and the compiler (a promise forced?): {what}"));
        }
    }
}

/// Whether `e` is a call of a function value (not a name) on constants:
/// C code's call of a function it holds, `eval`'d in some environment
/// (unserialize's persistent-name hook, `lazyLoadDBfetch`'s `envhook`,
/// evaluated in the global environment, serialize.c's `CallHook`). It
/// reads nothing of that environment; the function it applies is checked
/// as its record is pushed.
fn inline_call(cx: &Cx, e: Sexp) -> bool {
    let nil = cx.nil().sexp();
    // SAFETY: a live object; a call's cells are live.
    unsafe {
        if e.typ() != LANGSXP || !matches!(e.car().typ(), CLOSXP | BUILTINSXP | SPECIALSXP) {
            return false;
        }
        let mut a = e.cdr();
        while a != nil {
            if matches!(a.car().typ(), SYMSXP | LANGSXP | PROMSXP | BCODESXP) {
                return false;
            }
            a = a.cdr();
        }
    }
    true
}

/// One line of deparsed `x` (a closure's body when `closure`), at most 70
/// characters.
fn describe(cx: &Cx, x: Sexp, closure: bool) -> String {
    // SAFETY: a live object; a closure's body is its cdr.
    let x = unsafe { if closure { x.cdr() } else { x } };
    // SAFETY: as above.
    crate::deparse::deparse1line(cx, unsafe { Ref::from_sexp(x, cx) }, false, 0)
        .map(|d| {
            let s = String::from_utf8_lossy(&d).split_whitespace().collect::<Vec<_>>().join(" ");
            if s.chars().count() > 70 { format!("{}...", s.chars().take(70).collect::<String>()) } else { s }
        })
        .unwrap_or_else(|_| "<unprintable>".to_owned())
}

/// `f` (cmp.R's run) under watch: the hooks wrapped, the records shown,
/// conditions noted; what was seen, with `f`'s result.
fn watch<T>(cx: &mut Cx, f: impl FnOnce(&mut Cx) -> RResult<T>) -> RResult<(T, Vec<String>)> {
    let hooks = cx.hooks();
    // the compiler's namespace, rooted for the watch
    // SAFETY: the registry, a live environment; a read allocates nothing.
    let ns = unsafe { crate::cenv::binding_value(cx, cx.namespace_registry().sexp(), b"compiler") };
    let ns = match ns {
        // SAFETY: a value of the registry, live.
        Ok(Some(ns)) if unsafe { ns.typ() } == ENVSXP => {
            // SAFETY: as above.
            Some(cx.global(unsafe { Ref::from_sexp(ns, cx) }))
        }
        _ => None,
    };
    {
        let w = prims::state(cx).witness.as_ref().expect("robigo: a watch without the witness");
        w.saved.set(Some(hooks));
        *w.compiler.borrow_mut() = ns;
        w.found.borrow_mut().clear();
        w.watched.set(w.watched.get() + 1);
        w.active.set(true);
    }
    cx.install_hooks(robigo_rtcore::Hooks {
        eval: witness_eval,
        eval_bytecode: witness_eval_bytecode,
        witness_closure,
        ..hooks
    });
    cx.set_witness(true);
    let r = f(cx);
    cx.set_witness(false);
    cx.install_hooks(hooks);
    let w = prims::state(cx).witness.as_ref().unwrap();
    w.active.set(false);
    w.saved.set(None);
    let ns = w.compiler.borrow_mut().take();
    let found = std::mem::take(&mut *w.found.borrow_mut());
    if let Some(g) = ns {
        cx.release_global(g);
    }
    Ok((r?, found))
}

fn report(cx: &Cx, what: &str, found: &[String]) {
    let Some(w) = &prims::state(cx).witness else { return };
    let script = script();
    for f in found {
        w.write(&format!("violation\t{script}\t{what}\t{f}"));
    }
}

/// The witness of a closure compile the routing kept for V2: `compiled`
/// (V2's code, not installed yet) or declined. cmp.R compiles `op` (rooted)
/// as `R_cmpfun1` would, under watch, its result dropped.
// R: eval.c:R_cmpfun1
pub fn closure(cx: &mut Cx, op: Root<'_>, compiled: bool) -> RResult<()> {
    let what = describe(cx, op.bind(cx).sexp(), true);
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let val = o.root();
        let ((), mut found) = watch(cx, |cx| crate::jit::cmpfun1(cx, op, o))?;
        // SAFETY: a rooted value; a closure's BODY is its cdr.
        let bc = unsafe {
            let v = val.bind(cx).sexp();
            v.typ() == CLOSXP && v.cdr().typ() == BCODESXP
        };
        if bc != compiled {
            let (v2, cmp) = if compiled { ("compiled", "left it") } else { ("declined", "compiled") };
            found.push(format!("the outcome differs: V2 {v2}, cmp.R {cmp}"));
        } else if bc {
            use crate::compile::Verdict;
            let f = crate::compile::witness_crosscheck(cx, val)?;
            if !matches!(f.verdict, Verdict::Same | Verdict::Expected) {
                found.push(format!("the translated IR differs: {}", f.line));
            }
        }
        report(cx, &what, &found);
        Ok(())
    })
}

/// The witness of a top-level loop compile the routing kept for V2: cmp.R
/// compiles `call` for `rho` as `R_compileExpr` would, under watch, its
/// result dropped; its outcome is compared, not its code (the crosscheck
/// compares closures).
// R: eval.c:R_compileExpr
pub fn top_loop(cx: &mut Cx, call: Root<'_>, rho: Root<'_>) -> RResult<()> {
    let what = describe(cx, call.bind(cx).sexp(), false);
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let val = o.root();
        let ((), mut found) = watch(cx, |cx| crate::jit::compile_expr(cx, call, rho, o))?;
        if val.bind(cx).sexptype() != BCODESXP {
            found.push("the outcome differs: V2 compiled, cmp.R left it".to_owned());
        }
        report(cx, &what, &found);
        Ok(())
    })
}
