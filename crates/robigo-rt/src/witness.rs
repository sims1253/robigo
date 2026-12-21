//! `ROBIGO_JIT_WITNESS=<file>`: the routing's witness (the council's
//! ruling of 2026-12-01 on #1029, point 6). At each JIT compile the routing
//! ([`crate::purity`]) keeps for robigo-rt's compiler (V2) as pure, cmp.R
//! compiles the same closure or loop too, with the JIT off, before V2's outcome is installed, and four things are
//! asserted of cmp.R's run:
//!
//! - no closure but base's and the compiler's was applied: judged by the
//!   closure applied, not by where it was found or what binds it. Its
//!   environment reaches base's or the compiler's namespace before the
//!   global env, the empty env or another namespace, and its code is
//!   theirs by provenance: its body is a cell of their code as it was
//!   installed, marked `extra::cell::THEIRS` then ([`installed_base`] as
//!   base is locked, before any user code; [`installed_compiler`] when the
//!   JIT's init loads the compiler; [`installed_fetch`], each value fetched
//!   from base's or the compiler's lazy-load database: every function's
//!   formals, body and byte code's constants, whose function literals make
//!   the closures they create at run time, and those of the environments
//!   and lists they bind, cmp.R's handler tables). A closure a user made
//!   is not theirs wherever it is put: given base's environment
//!   (`environment(m) <- baseenv()`), registered in base's S3 methods
//!   table, or stored as an inline handler, it runs code of the user's: a
//!   violation;
//! - each method a dispatch finds ([`method_found`]: usemethod's, a group
//!   dispatch's, NextMethod's, `c`/`cbind`/`rbind`'s) is a closure of the
//!   compiler's, or what base's environment or base's S3 methods table
//!   bound under its name as base was locked ([`installed_base`]): the
//!   closure applied may be base's own and still not the one cmp.R's
//!   dispatch reaches in GNU R (`[[.implist <- base::print.default`);
//! - cmp.R's inline handler tables bind what they bound as the routing
//!   armed them ([`installed_table`]), and the compiler's namespace binds
//!   those tables: a handler replaced, by base's closure or another
//!   handler, is a violation;
//! - no condition was signalled (a walk of the handler stack,
//!   `crate::conditions`' `find_handler`);
//! - no promise but cmp.R's own and a lazy-load fetch was forced, seen at
//!   the force itself ([`robigo_rtcore::Hooks::witness_force`]: every
//!   force that evaluates goes through `Cx::eval_promise_code`): its code
//!   a lazy-load fetch's (`lazyLoadDBfetch(...)`), or a cell of base's or
//!   the compiler's code (or a symbol) in an environment of theirs;
//!   besides, code evaluated through the isolate's `eval` hooks in an
//!   environment outside base and the compiler is a violation;
//! - its outcome is V2's (compiled), and the translation of cmp.R's byte
//!   code matches the code V2
//!   kept (the closure's or the loop's, as installed:
//!   [`crate::compile::witness_compare`], the crosscheck's comparison, an
//!   unexpected difference a violation).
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
use std::collections::HashSet;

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
    /// What base's environment and its S3 methods table bound as base was
    /// locked, each function or lazy binding by its name
    /// ([`installed_base`]): the methods a dispatch may find there.
    base_methods: RefCell<std::collections::HashMap<Vec<u8>, Vec<Global>>>,
    /// The handler tables as the routing armed them: the name the
    /// compiler's namespace binds each to, the table, and its bindings then
    /// ([`installed_table`]).
    tables: RefCell<Vec<Table>>,
}

/// A handler table as armed ([`Witness::tables`]).
struct Table {
    name: &'static [u8],
    env: Global,
    bindings: Vec<(Vec<u8>, Global)>,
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
            base_methods: RefCell::new(Default::default()),
            tables: RefCell::new(Vec::new()),
        }
    }

    /// The witness, when `ROBIGO_JIT_WITNESS` names a file.
    pub fn from_env() -> Option<Witness> {
        robigo_inputs::var_os("ROBIGO_JIT_WITNESS").filter(|v| !v.is_empty()).map(|v| Witness::new(v.into()))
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
        let w = robigo_inputs::open_with(std::fs::OpenOptions::new().create(true).append(true), &self.report, false)
            .and_then(|mut f| {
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

/// The script this process runs (its first non-option argument), for the report.
fn script() -> String {
    crate::jit::script_arg().to_string_lossy().into_owned()
}

/// The process's end: how many compiles it watched, when any.
pub fn at_exit(cx: &Cx) {
    if let Some(w) = &prims::state(cx).witness
        && w.watched.get() > 0
    {
        w.write(&format!("watched\t{}\t{}", script(), w.watched.get()));
    }
}

/// Whether `env` is base's or the compiler's: its enclosures reach base's
/// environment, base's namespace or the compiler's namespace before the
/// global environment, the empty one or another namespace.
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

/// Whether `x` is a cell of base's or the compiler's code as installed
/// (marked `extra::cell::THEIRS`: [`installed_base`]).
fn theirs(x: Sexp) -> bool {
    // SAFETY: a live object; `extra` is header state.
    unsafe { matches!(x.typ(), LANGSXP | LISTSXP | BCODESXP) && x.extra() & robigo_heap::extra::cell::THEIRS != 0 }
}

/// Whether code `x` (a body, a promise's code) is theirs: the cell, or
/// for byte code its source (constant 0: a function cmp.R compiled at run
/// time, the JIT's, holds the source of theirs).
fn code_theirs(x: Sexp) -> bool {
    if theirs(x) {
        return true;
    }
    // SAFETY: a live object; byte code's constants are a live list.
    unsafe {
        if x.typ() == BCODESXP {
            let consts = x.cdr();
            return consts.typ() == VECSXP && consts.std_len() > 0 && theirs(*(consts.std_data() as *const Sexp));
        }
    }
    false
}

/// Base's code as it is when base is locked (`lock_base`, before any
/// user code runs): every function base's environment and namespace bind
/// now, and those of the environments and lists they bind, marked theirs
/// ([`mark_code`]). Its lazy bindings' values are marked as they are
/// fetched ([`installed_fetch`]). Only under the witness.
pub fn installed_base(cx: &Cx) {
    let Some(w) = &prims::state(cx).witness else { return };
    mark_code(cx, vec![cx.base_env().sexp(), cx.base_namespace().sexp()], Vec::new());
    // the methods base's tables give now: its environment's and its
    // namespace's functions (their frame) and its S3 methods table's
    let mut envs = vec![cx.base_env(), cx.base_namespace()];
    // SAFETY: base's namespace, a live environment; a read allocates nothing.
    if let Ok(Some(t)) = unsafe { crate::cenv::binding_value(cx, cx.base_namespace().sexp(), b".__S3MethodsTable__.") }
    {
        // SAFETY: a live value of base's namespace.
        envs.push(unsafe { Ref::from_sexp(t, cx) });
    }
    let mut methods = w.base_methods.borrow_mut();
    for e in envs {
        let Some(er) = crate::dispatch::env_ref(e) else { continue };
        let Some(bindings) = cx.frame_bindings(er, true) else { continue };
        for (y, b) in bindings {
            if let robigo_rtcore::BindingValue::Value(v) = b.get(cx)
                && matches!(v.sexptype(), CLOSXP | BUILTINSXP | SPECIALSXP | PROMSXP)
            {
                methods.entry(y.name_bytes().to_vec()).or_default().push(cx.global(v));
            }
        }
    }
}

/// A handler table `env` of the compiler's (bound to `name` in its
/// namespace) as the routing arms it ([`crate::purity::watch`]): what it
/// binds now, which each watched compile must find again
/// ([`Witness::tables`]). Only under the witness.
pub fn installed_table(cx: &Cx, name: &'static [u8], env: Ref<'_>) {
    let Some(w) = &prims::state(cx).witness else { return };
    let Some(er) = crate::dispatch::env_ref(env) else { return };
    let bindings = cx
        .frame_bindings(er, true)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(y, b)| match b.get(cx) {
            robigo_rtcore::BindingValue::Value(v) => Some((y.name_bytes().to_vec(), cx.global(v))),
            _ => None,
        })
        .collect();
    w.tables.borrow_mut().push(Table { name, env: cx.global(env), bindings });
}

/// A method `f` that a dispatch found under the name `method` (a symbol):
/// while cmp.R runs under watch, it must be a closure of the compiler's
/// ([`of_compiler`]) or what base's tables bound under that name as base
/// was locked ([`Witness::base_methods`]; a lazy binding's value once
/// forced). Any other is a violation: a function of the user's, or one of
/// base's reached under a name base did not give it.
#[cold]
pub fn method_found(cx: &Cx, method: Ref<'_>, f: Ref<'_>) {
    let Some(w) = &prims::state(cx).witness else { return };
    if !w.active.get() {
        return;
    }
    let compiler = compiler_ns(cx);
    if of_compiler(cx, f.sexp(), compiler) {
        return;
    }
    let Some(name) = method.as_sym().map(|m| m.name_bytes().to_vec()) else { return };
    let given = w.base_methods.borrow().get(&name).is_some_and(|gs| {
        gs.iter().any(|g| {
            let v = g.bind(cx);
            // SAFETY: a live promise's value.
            let v = if v.sexptype() == PROMSXP { unsafe { v.sexp().car() } } else { v.sexp() };
            v == f.sexp()
        })
    });
    if !given {
        let what = describe(cx, f.sexp(), f.sexptype() == CLOSXP);
        w.note(format!(
            "a dispatch found {} as a function that is neither the compiler's nor what base bound under that name as it was locked: {what}",
            String::from_utf8_lossy(&name)
        ));
    }
}

/// Whether `f` is a closure of the compiler's: its code theirs
/// ([`body_theirs`]) and its environment's enclosures reaching the
/// compiler's namespace before base's, the global environment, the empty
/// one or another namespace.
fn of_compiler(cx: &Cx, f: Sexp, compiler: Option<Sexp>) -> bool {
    let Some(compiler) = compiler else { return false };
    // SAFETY: a live object; a closure's body and environment are live.
    let (env, body) = unsafe {
        if f.typ() != CLOSXP {
            return false;
        }
        (f.tag(), f.cdr())
    };
    if !body_theirs(body) {
        return false;
    }
    let stop = [cx.base_env().sexp(), cx.base_namespace().sexp(), cx.global_env().sexp(), cx.empty_env().sexp()];
    let mut e = env;
    loop {
        if e == compiler {
            return true;
        }
        // SAFETY: a live environment of the chain.
        if stop.contains(&e) || unsafe { e.typ() } != ENVSXP {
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

/// The handler tables at a watched compile's start: each armed table
/// still bound to its name in the compiler's namespace `ns`, binding what
/// it bound when armed ([`installed_table`]); a difference is a
/// violation, noted.
fn tables_seen(cx: &Cx, w: &Witness, ns: Sexp) {
    for t in w.tables.borrow().iter() {
        let env = t.env.bind(cx);
        // SAFETY: the compiler's namespace, live; a read allocates nothing.
        match unsafe { crate::cenv::binding_value(cx, ns, t.name) } {
            Ok(Some(v)) if v == env.sexp() => {}
            _ => {
                w.note(format!("the compiler's namespace binds {} to another value", String::from_utf8_lossy(t.name)));
                continue;
            }
        }
        let Some(er) = crate::dispatch::env_ref(env) else { continue };
        let now = cx.frame_bindings(er, true).unwrap_or_default();
        let same = now.len() == t.bindings.len()
            && now.iter().all(|(y, b)| {
                let robigo_rtcore::BindingValue::Value(v) = b.get(cx) else { return false };
                t.bindings.iter().any(|(n, g)| n.as_slice() == y.name_bytes() && g.bind(cx).sexp() == v.sexp())
            });
        if !same {
            w.note(format!(
                "the handler table {} binds other values than when the routing armed it",
                String::from_utf8_lossy(t.name)
            ));
        }
    }
}

/// The compiler's code as the JIT's init loaded it, `ns` its namespace
/// ([`installed_base`]).
pub fn installed_compiler(cx: &Cx, ns: Ref<'_>) {
    if enabled(cx) {
        mark_code(cx, vec![ns.sexp()], Vec::new());
    }
}

/// A value fetched from base's or the compiler's lazy-load database
/// (`lazyLoadDBfetch`, [`crate::serialize`]): its code marked theirs
/// ([`installed_base`]).
pub fn installed_fetch(cx: &Cx, v: Ref<'_>) {
    if enabled(cx) {
        mark_code(cx, Vec::new(), vec![v.sexp()]);
    }
}

/// The walk of [`installed_base`]: the bindings of `envs` (and of the
/// environments they bind, but other namespaces and the global and empty
/// ones), with `values`, each function's formals and body (and, of a
/// promise, its code and value), and of a list its functions; then every
/// cell of that code, a byte code's constants included, marked
/// `extra::cell::THEIRS`. It allocates nothing.
fn mark_code(cx: &Cx, mut envs: Vec<Sexp>, values: Vec<Sexp>) {
    // address-key: one walk's, which allocates nothing (no collection)
    let mut seen = HashSet::new();
    let (global, empty) = (cx.global_env().sexp(), cx.empty_env().sexp());
    let mut code: Vec<Sexp> = Vec::new();
    let mut pending = values;
    loop {
        while let Some(mut v) = pending.pop() {
            // SAFETY: a binding's or a list's live value; a promise's
            // fields are live.
            unsafe {
                if v.typ() == PROMSXP {
                    // (a lazy binding: its fetch's code, and its value once
                    // forced)
                    code.push(v.cdr());
                    v = v.car();
                    if v == cx.unbound().sexp() {
                        continue;
                    }
                }
                match v.typ() {
                    CLOSXP => code.extend([v.car(), v.cdr()]),
                    // (cmp.R's handler tables; not a namespace of another)
                    ENVSXP if !crate::dispatch::is_namespace_env(cx, Ref::from_sexp(v, cx)) => envs.push(v),
                    VECSXP => {
                        for i in 0..v.std_len() as usize {
                            pending.push(*(v.std_data() as *const Sexp).add(i));
                        }
                    }
                    _ => {}
                }
            }
        }
        let Some(e) = envs.pop() else { break };
        if e == global || e == empty || !seen.insert(e.addr()) {
            continue;
        }
        // SAFETY: a live environment.
        let Some(er) = crate::dispatch::env_ref(unsafe { Ref::from_sexp(e, cx) }) else { continue };
        let Some(bindings) = cx.frame_bindings(er, true) else { continue };
        for (_, b) in bindings {
            if let robigo_rtcore::BindingValue::Value(v) = b.get(cx) {
                pending.push(v.sexp());
            }
        }
    }
    let nil = cx.nil().sexp();
    let mark = robigo_heap::extra::cell::THEIRS;
    while let Some(x) = code.pop() {
        if x == nil {
            continue;
        }
        // SAFETY: a cell of live code; its fields are live, and `extra` is
        // header state.
        unsafe {
            match x.typ() {
                LANGSXP | LISTSXP | BCODESXP if x.extra() & mark != 0 => {}
                LANGSXP | LISTSXP => {
                    x.set_extra(x.extra() | mark);
                    code.extend([x.car(), x.cdr()]);
                }
                BCODESXP => {
                    x.set_extra(x.extra() | mark);
                    code.push(x.cdr());
                }
                VECSXP | EXPRSXP if seen.insert(x.addr()) => {
                    for i in 0..x.std_len() as usize {
                        code.push(*(x.std_data() as *const Sexp).add(i));
                    }
                }
                _ => {}
            }
        }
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
    // SAFETY: as above; its body.
    if closure && !(ours(cx, env, compiler) && body_theirs(unsafe { callfun.cdr() })) {
        let what = describe(cx, callfun, true);
        if let Some(w) = &prims::state(cx).witness {
            w.note(format!("a closure outside base and the compiler was applied: {what}"));
        }
    }
}

/// Whether a closure's body is theirs: their code ([`code_theirs`]), or
/// no code (a constant or a symbol, judged by the environment alone).
fn body_theirs(body: Sexp) -> bool {
    // SAFETY: a live body.
    !matches!(unsafe { body.typ() }, LANGSXP | BCODESXP) || code_theirs(body)
}

/// [`robigo_rtcore::Hooks::witness_force`]: a promise's force, its code
/// `expr` about to be evaluated in `env`. GNU R forces these too, and their
/// evaluation runs nothing of the user's that the other checks miss:
///
/// - a value, a symbol or a promise (a constant evaluates to itself; a
///   lookup that runs code forces a promise or applies an active
///   binding's function, and a promise's own force, each seen on its own),
///   and `quote(x)` (`R_compileExpr`'s argument);
/// - a lazy-load fetch (`lazyLoadDBfetch(...)` in `lazyLoadDBexec`'s
///   frame, an environment of base's);
/// - in an environment of base's or the compiler's: their code
///   ([`code_theirs`]: cmp.R's and base's calls' arguments), or a call
///   whose function and arguments are names and constants (one C code
///   builds: `lapply`'s `X[[i]]`; what it calls is seen as it is applied).
///
/// Any other is a violation.
fn witness_force(cx: &mut Cx, expr: Sexp, env: Sexp) {
    if !is_code(expr) || quoted(cx, expr) {
        return;
    }
    let compiler = compiler_ns(cx);
    let st = prims::state(cx);
    // SAFETY: the promise's live code.
    let fetch = unsafe { expr.typ() == LANGSXP && expr.car() == st.syms.lazy_load_db_fetch };
    if ours(cx, env, compiler) && (fetch || flat_call(cx, expr) || code_theirs(expr)) {
        return;
    }
    let what = describe(cx, expr, false);
    if let Some(w) = &prims::state(cx).witness {
        w.note(format!("a promise was forced: {what}"));
    }
}

/// Whether `x` is code: a call or byte code (anything else evaluates to
/// itself, is a symbol's lookup or a promise's force).
fn is_code(x: Sexp) -> bool {
    // SAFETY: a live object.
    matches!(unsafe { x.typ() }, LANGSXP | BCODESXP)
}

/// Whether `x` is `quote(<one argument>)`.
fn quoted(cx: &Cx, x: Sexp) -> bool {
    let nil = cx.nil().sexp();
    // SAFETY: a live object; a call's cells are live.
    unsafe {
        x.typ() == LANGSXP
            && x.car().typ() == SYMSXP
            && crate::cenv::name(cx, x.car()) == b"quote"
            && x.cdr() != nil
            && x.cdr().cdr() == nil
    }
}

/// Whether `x` is a call whose function and arguments are names or
/// constants (no call within it).
fn flat_call(cx: &Cx, x: Sexp) -> bool {
    let nil = cx.nil().sexp();
    // SAFETY: a live object; a call's cells are live.
    unsafe {
        if x.typ() != LANGSXP {
            return false;
        }
        let mut a = x;
        while a != nil && matches!(a.typ(), LANGSXP | LISTSXP) {
            if is_code(a.car()) {
                return false;
            }
            a = a.cdr();
        }
    }
    true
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
            w.note(format!("code was evaluated in an environment outside base and the compiler: {what}"));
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
    // SAFETY: a live object; a closure's body is its cdr, and byte code's
    // constant 0 its source.
    let x = unsafe {
        let x = if closure { x.cdr() } else { x };
        let consts = if x.typ() == BCODESXP { x.cdr() } else { x };
        if x.typ() == BCODESXP && consts.typ() == VECSXP && consts.std_len() > 0 {
            *(consts.std_data() as *const Sexp)
        } else {
            x
        }
    };
    // SAFETY: as above.
    crate::deparse::deparse1line(cx, unsafe { Ref::from_sexp(x, cx) }, false, 0)
        .map(|d| {
            let s = String::from_utf8_lossy(&d).split_whitespace().collect::<Vec<_>>().join(" ");
            if s.chars().count() > 70 { format!("{}...", s.chars().take(70).collect::<String>()) } else { s }
        })
        // SAFETY: a live object.
        .unwrap_or_else(|_| format!("<unprintable {}>", unsafe { x.typ() }))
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
        if let Some(ns) = w.compiler.borrow().as_ref() {
            tables_seen(cx, w, ns.bind(cx).sexp());
        }
    }
    cx.install_hooks(
        hooks
            .into_builder()
            .with_witness(robigo_rtcore::WitnessHooks {
                eval: witness_eval,
                eval_bytecode: witness_eval_bytecode,
                witness_closure,
                witness_force,
            })
            .build(),
    );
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

/// The witness of a closure compile the routing kept for V2 (`kept`, its
/// code, rooted, not installed yet): cmp.R compiles `op` (rooted) as
/// `R_cmpfun1` would, under watch, its result dropped; its outcome and code
/// are compared with V2's.
// R: eval.c:R_cmpfun1
pub fn closure(cx: &mut Cx, op: Root<'_>, kept: Root<'_>) -> RResult<()> {
    let what = describe(cx, op.bind(cx).sexp(), true);
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let val = o.root();
        let ((), mut found) = watch(cx, |cx| crate::jit::cmpfun1(cx, op, o))?;
        // SAFETY: a rooted value; a closure's BODY is its cdr.
        let bc = unsafe {
            let v = val.bind(cx).sexp();
            (v.typ() == CLOSXP && v.cdr().typ() == BCODESXP).then(|| s.root(cx, Ref::from_sexp(v.cdr(), cx)))
        };
        match bc {
            Some(bc) => compared(cx, bc, kept, &what, &mut found)?,
            None => found.push("the outcome differs: V2 compiled, cmp.R left it".to_owned()),
        }
        report(cx, &what, &found);
        Ok(())
    })
}

/// cmp.R's byte code `bc` and V2's kept code compared
/// ([`crate::compile::witness_compare`]): a difference the crosscheck does
/// not expect is a violation, and so is byte code it cannot translate.
fn compared(cx: &mut Cx, bc: Root<'_>, kept: Root<'_>, what: &str, found: &mut Vec<String>) -> RResult<()> {
    use crate::compile::Verdict;
    let f = crate::compile::witness_compare(cx, bc, kept, what)?;
    if !matches!(f.verdict, Verdict::Same | Verdict::Expected) {
        found.push(format!("the translated IR differs from the code V2 kept: {}", f.line));
    }
    Ok(())
}

/// The witness of a top-level loop compile the routing kept for V2
/// (`kept`, its code, rooted): cmp.R compiles `call` for `rho` as
/// `R_compileExpr` would, under watch, its result dropped; its outcome and
/// code are compared with V2's.
// R: eval.c:R_compileExpr
pub fn top_loop(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, kept: Root<'_>) -> RResult<()> {
    let what = describe(cx, call.bind(cx).sexp(), false);
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let val = o.root();
        let ((), mut found) = watch(cx, |cx| crate::jit::compile_expr(cx, call, rho, o))?;
        if val.bind(cx).sexptype() != BCODESXP {
            found.push("the outcome differs: V2 compiled, cmp.R left it".to_owned());
        } else {
            compared(cx, val, kept, &what, &mut found)?;
        }
        report(cx, &what, &found);
        Ok(())
    })
}
