//! GNU R's JIT cache and `R_cmpfun` (eval.c:1612-1909): compiling a
//! closure the JIT decided to compile reuses the code of an identical body
//! compiled for a compatible environment, so closures that share a body
//! (one `function` evaluated again, a file sourced twice) share its code
//! and the decisions cmp.R made for it.
//!
//! The cache is GNU R's: `JIT_CACHE_SIZE` entries, direct mapped by a hash
//! of the body (`hashfun`). An entry holds the body, the compiled code, and
//! a snapshot of its compile environment (`make_cached_cmpenv`: the top
//! environment and the names of the formals and of every binding between
//! the closure's environment and the top). Code is reused for a closure
//! whose top environment is the entry's and whose formals and frame
//! bindings are all among the entry's names (`jit_env_match`), when the
//! bodies are identical (`jit_expr_match`) and, for a body without a
//! srcref, so are the closures' srcrefs. A closure whose environment does
//! not match an entry of its hash is marked `NOJIT`.
//!
//! The hash is GNU R's walk (`hashexpr1`: types, lengths, scalar values by
//! value) except that what GNU R hashes by address (symbols, longer
//! vectors) is hashed by symbol id or not at all: an address is not stable
//! under a moving collection, and GNU R's addresses are its own, so which
//! bodies share a slot (and evict each other) can differ from GNU R's.
//!
//! An entry's code is either robigo-rt's Rust compiler's (V2's code object)
//! or, when the JIT's compiles are cmp.R's (`ROBIGO_RT_COMPILER=always`,
//! [`crate::jit::Compiler`]), GNU R's: the BCODESXP `tryCmpfun` made, which
//! a hit installs as the closure's BODY (`SET_BODY(fun,
//! jit_cache_code(entry))`), its translation shared through the BCODESXP.
//! Either kind is found whatever the switch says.
//!
//! The numeric policy ([`Cx::numeric_policy`]) is part of the key: cmp.R
//! folds `sum`, `prod` and `c` of constants into the code
//! (`constantFoldCall`), and those values depend on it (`sum(c(1e16, 1,
//! -1e16))` is 1 under exact, 0 under fast). Exact's hash is GNU R's;
//! fast's is salted ([`policy_salt`]), and [`lookup`] compares the whole
//! hash, so identical bodies compiled under the two never share an entry.
//!
//! The cache's objects hang off one VECSXP the isolate roots (GNU R's
//! `R_PreserveObject(JIT_cache)`).

#![allow(unsafe_code)]

use crate::jit;
use crate::prims;
use robigo_heap::types::*;
use robigo_heap::{NeedGc, Sexp};
use robigo_rtcore::{Cx, Global, RResult, Ref, Root};

/// `JIT_CACHE_SIZE`.
pub const JIT_CACHE_SIZE: usize = 1024;

// An entry's elements.
const E_BODY: usize = 0;
const E_CODE: usize = 1;
const E_TOP: usize = 2;
/// A VECSXP of the snapshot's names, or R_NilValue when the snapshot is
/// the top environment itself (`make_cached_cmpenv`'s `cmpenv == top`).
const E_LOCALS: usize = 3;
const E_SRCREF: usize = 4;
const E_LEN: usize = 5;

/// The cache: the entries' vector and their hashes.
#[derive(Default)]
pub struct Cache {
    entries: Option<Global>,
    hashes: Vec<u64>,
}

impl Cache {
    /// The isolate's cache moved out of a state being replaced.
    pub fn take(&mut self) -> Cache {
        std::mem::take(self)
    }
}

// ---- hashing -----------------------------------------------------------------

// R: eval.c:hash (djb2 over the value's bytes)
fn djb2(bytes: &[u8], mut h: u64) -> u64 {
    for &b in bytes {
        h = (h << 5).wrapping_add(h).wrapping_add(b as u64);
    }
    h
}

/// `hashexpr1(e, h)`.
///
/// # Safety
/// `e` is live.
// R: eval.c:hashexpr1
unsafe fn hash_expr(cx: &Cx, e: Sexp, h: u64) -> u64 {
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract.
    unsafe {
        let t = e.typ();
        let len: i32 = match t {
            NILSXP => 0,
            LANGSXP | LISTSXP | DOTSXP => {
                let mut n = 0;
                let mut a = e;
                while a != nil && matches!(a.typ(), LANGSXP | LISTSXP | DOTSXP) {
                    n += 1;
                    a = a.cdr();
                }
                n
            }
            _ if robigo_heap::is_vector_type(t) && !e.is_altrep() => e.std_len() as i32,
            _ => 1,
        };
        let mut h = djb2(&(t as i32).to_le_bytes(), h);
        h = djb2(&len.to_le_bytes(), h);
        match t {
            LANGSXP | LISTSXP => {
                let mut a = e;
                while a != nil && matches!(a.typ(), LANGSXP | LISTSXP | DOTSXP) {
                    h = hash_expr(cx, a.car(), h);
                    a = a.cdr();
                }
                h
            }
            LGLSXP | INTSXP if len == 1 && !e.is_altrep() => djb2(&(*(e.std_data() as *const i32)).to_le_bytes(), h),
            REALSXP if len == 1 && !e.is_altrep() => djb2(&(*(e.std_data() as *const f64)).to_le_bytes(), h),
            STRSXP if len == 1 && !e.is_altrep() => djb2((*(e.std_data() as *const Sexp)).char_bytes(), h),
            // (GNU R: the address; a symbol's id is stable here)
            SYMSXP => djb2(&(e.sym_id() as u64).to_le_bytes(), h),
            _ => h,
        }
    }
}

/// `hashfun(f)`: the body, then the closure's srcref when the body has none.
///
/// # Safety
/// `f` is a live closure.
// R: eval.c:hashfun, hashsrcref
unsafe fn hashfun(cx: &Cx, f: Sexp) -> u64 {
    // SAFETY: the caller's contract.
    unsafe {
        let body = f.cdr();
        let mut h = hash_expr(cx, body, 5381);
        if srcref(cx, body).is_none()
            && let Some(sr) = srcref(cx, f)
            && sr.typ() == INTSXP
            && sr.std_len() >= 6
        {
            for i in 0..6 {
                h = djb2(&(*(sr.std_data() as *const i32).add(i)).to_le_bytes(), h);
            }
        }
        h
    }
}

/// The `srcref` attribute of `x`, if any.
///
/// # Safety
/// `x` is live.
unsafe fn srcref(cx: &Cx, x: Sexp) -> Option<Sexp> {
    let nil = cx.nil().sexp();
    let sym = prims::state(cx).syms.srcref;
    // SAFETY: the caller's contract: the attribute pairlist is live.
    unsafe {
        let mut a = x.attrib_raw();
        while a != nil && a.typ() == LISTSXP {
            if a.tag() == sym {
                return Some(a.car());
            }
            a = a.cdr();
        }
    }
    None
}

// ---- the compile environment's snapshot ----------------------------------------

/// The names of the bindings of frame `env` below the top environment, or
/// None for a frame GNU R reads through code (a user database).
///
/// # Safety
/// `env` is a live environment.
unsafe fn frame_names(cx: &Cx, env: Sexp) -> Option<Vec<Sexp>> {
    // SAFETY: the caller's contract.
    let e = crate::dispatch::env_ref(unsafe { Ref::from_sexp(env, cx) })?;
    Some(cx.frame_bindings(e, true)?.into_iter().map(|(s, _)| s.as_ref().sexp()).collect())
}

/// Whether `env` is a standard unhashed frame (`IS_STANDARD_UNHASHED_FRAME`).
///
/// # Safety
/// `env` is a live environment.
unsafe fn unhashed(cx: &Cx, env: Sexp) -> bool {
    // SAFETY: the caller's contract.
    match crate::dispatch::env_ref(unsafe { Ref::from_sexp(env, cx) }) {
        Some(e) => cx.hash_profile(e).is_none(),
        None => false,
    }
}

/// `make_cached_cmpenv(fun)`: the top environment and the names (None
/// when the snapshot is the top environment itself).
///
/// # Safety
/// `f` is a live closure.
// R: eval.c:make_cached_cmpenv
unsafe fn cached_cmpenv(cx: &Cx, f: Sexp) -> (Sexp, Option<Vec<Sexp>>) {
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract.
    unsafe {
        let cmpenv = f.tag();
        let top = crate::dispatch::topenv(cx, None, Ref::from_sexp(cmpenv, cx)).sexp();
        let formals = f.car();
        if cmpenv == top && formals == nil {
            return (top, None);
        }
        let mut names: Vec<Sexp> = crate::cenv::elements(cx, formals, false).iter().map(|a| a.1).collect();
        let mut env = cmpenv;
        while env != top && env.typ() == ENVSXP {
            // (hashed frames are listed too; a frame of unsupported type
            // makes the top environment the conservative answer)
            match frame_names(cx, env) {
                Some(v) => names.extend(v),
                None => return (top, None),
            }
            env = robigo_heap::env::enclos(env);
        }
        (top, Some(names))
    }
}

/// `jit_env_match(cmpenv, fun)`: can code compiled for the entry's
/// snapshot run as `f`'s?
///
/// # Safety
/// `f` is a live closure, `entry` a live cache entry.
// R: eval.c:jit_env_match, cmpenv_exists_local
unsafe fn env_match(cx: &Cx, entry: Sexp, f: Sexp) -> bool {
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract.
    unsafe {
        let el = |i: usize| *(entry.std_data() as *const Sexp).add(i);
        let locals = el(E_LOCALS);
        let has = |s: Sexp| {
            locals != nil && (0..locals.std_len() as usize).any(|i| *(locals.std_data() as *const Sexp).add(i) == s)
        };
        let mut env = f.tag();
        let top = crate::dispatch::topenv(cx, None, Ref::from_sexp(env, cx)).sexp();
        if top != el(E_TOP) {
            return false;
        }
        if crate::cenv::elements(cx, f.car(), false).iter().any(|a| !has(a.1)) {
            return false;
        }
        while env != top && env.typ() == ENVSXP {
            if !unhashed(cx, env) {
                return false;
            }
            match frame_names(cx, env) {
                Some(v) if v.iter().all(|&s| has(s)) => {}
                _ => return false,
            }
            env = robigo_heap::env::enclos(env);
        }
        true
    }
}

/// The salt mixed into an entry's hash under the fast policy (any constant
/// that is not 0 would do; it is deliberately distinct from the golden-ratio
/// mixing constant the native JIT's hot-table keys use, so a future
/// `^ policy_salt(cx)` there cannot cancel with it). Exact salts with 0, so
/// its hashes and slots stay GNU R's bit for bit.
const FAST_POLICY_SALT: u64 = 0xd6e8_feb8_6659_7b93;

/// The numeric policy's part of an entry's hash: none for exact, the
/// salt for fast. Two identical bodies hash alike, so one hashed under
/// each policy never matches the other's entry.
fn policy_salt(cx: &Cx) -> u64 {
    match cx.numeric_policy() {
        robigo_rtcore::NumericPolicy::Exact => 0,
        robigo_rtcore::NumericPolicy::Fast => FAST_POLICY_SALT,
    }
}

// ---- R_cmpfun --------------------------------------------------------------------

/// Pure-Rust half of [`cmpfun`] under [`jit::Compiler::Auto`]: checks the JIT
/// cache and, on a miss, attempts a routed V2 compile without running any R
/// code. Returns `Ok(true)` if the compile (or cache hit / `NOJIT` decision)
/// completed cleanly and cleared `MAYBEJIT`; returns `Ok(false)` without
/// mutating `op`'s JIT state when the closure requires `cmp.R` hand-off (or
/// when the bytecode witness is enabled, which runs `cmp.R`), so the caller
/// can defer to [`jit::check_in_call`] inside the call's context.
pub fn try_cmpfun_pure(cx: &mut Cx, op: Root<'_>, strategy: i32) -> RResult<bool> {
    assert_eq!(op.bind(cx).sexptype(), CLOSXP, "robigo: compiling an object that is not a closure");
    if crate::witness::enabled(cx) {
        return Ok(false);
    }
    let cached = strategy != jit::STRATEGY_NO_CACHE;
    // SAFETY: a rooted closure.
    let hash = cached.then(|| unsafe { hashfun(cx, op.bind(cx).sexp()) } ^ policy_salt(cx));
    let clear_maybejit = |cx: &Cx| {
        // SAFETY: a rooted closure.
        unsafe {
            let f = op.bind(cx).sexp();
            f.set_gp(f.gp() & !jit::MAYBEJIT_MASK);
        }
    };
    if let Some(h) = hash {
        match lookup(cx, op, h) {
            Hit::Code(code) => {
                // SAFETY: a rooted closure and a cache entry's code object.
                unsafe { jit::set_compiled(op.bind(cx).sexp(), code) };
                clear_maybejit(cx);
                return Ok(true);
            }
            Hit::Reshape(code) => {
                // Pre-context (#1110): never trigger GC (which could run R
                // finalizers before the callee's context exists).
                // SAFETY: `code` is from the rooted JIT cache and `op` is a
                // rooted closure; nothing collects in this interval.
                let Ok(code) = (unsafe { crate::code::reshape(cx, code, op.bind(cx).sexp().car()) }) else {
                    return Ok(false);
                };
                // SAFETY: as above.
                unsafe { jit::set_compiled(op.bind(cx).sexp(), code) };
                clear_maybejit(cx);
                return Ok(true);
            }
            Hit::Bytecode(_) => {
                // Translating GNU R bytecode may retry after GC or run a
                // crosscheck fold: defer to `check_in_call` inside the call's
                // context (#1110).
                return Ok(false);
            }
            Hit::EnvMismatch => {
                set_nojit(cx, op);
                clear_maybejit(cx);
                return Ok(true);
            }
            Hit::None => {}
        }
    }
    match crate::compile::compile_closure_routed_no_r_code(cx, op)? {
        crate::compile::Routed::Code(code) => {
            // SAFETY: a rooted closure; a fresh code object, kept by the
            // closure.
            unsafe { jit::set_compiled(op.bind(cx).sexp(), code) };
            if let Some(h) = hash
                && try_enter_no_gc(cx, op, h).is_err()
            {
                // Roll back so `check_in_call` handles GC/finalizers inside
                // the call's context.
                // SAFETY: a rooted closure.
                unsafe { jit::decompile(cx, op.bind(cx).sexp()) };
                return Ok(false);
            }
            jit::count_pure(cx, true);
            clear_maybejit(cx);
            Ok(true)
        }
        crate::compile::Routed::Handoff(_) => Ok(false),
    }
}

/// `R_cmpfun(fun)`: closure `op` (rooted) is compiled, in place: its body
/// becomes byte code (the cached code of a matching entry, or compiled
/// now by the `Bc` profile, then cached); a closure the compiler leaves
/// uncompiled, or whose environment does not match its hash's entry, is
/// marked `NOJIT`.
// R: eval.c:R_cmpfun
pub fn cmpfun(cx: &mut Cx, op: Root<'_>, strategy: i32) -> RResult<()> {
    cmpfun_in_frame(cx, op, strategy, None)
}

/// Like [`cmpfun`], passing the caller's live frame `frame` (when called from
/// `jit::check_in_call`) so routed compilation can adopt its shape directly
/// (#1110).
pub fn cmpfun_in_frame(cx: &mut Cx, op: Root<'_>, strategy: i32, frame: Option<Root<'_>>) -> RResult<()> {
    // the JIT state is a closure's: never another object's (NULL's would be
    // every isolate's, H5)
    assert_eq!(op.bind(cx).sexptype(), CLOSXP, "robigo: compiling an object that is not a closure");
    let cached = strategy != jit::STRATEGY_NO_CACHE;
    // SAFETY: a rooted closure.
    let hash = cached.then(|| unsafe { hashfun(cx, op.bind(cx).sexp()) } ^ policy_salt(cx));
    if let Some(h) = hash {
        match lookup(cx, op, h) {
            Hit::Code(code) => {
                // SAFETY: a rooted closure and a cache entry's code object.
                unsafe { jit::set_compiled(op.bind(cx).sexp(), code) };
                return Ok(());
            }
            Hit::Reshape(code) => {
                // the cached code, for this closure's formals
                let code = cx.scope(|cx, s| {
                    // SAFETY: the code object of an entry of the rooted
                    // cache.
                    let c = s.root(cx, unsafe { Ref::from_sexp(code, cx) });
                    cx.retry_alloc(|cx| {
                        // SAFETY: the rooted code object and closure;
                        // nothing collects in this interval.
                        unsafe { crate::code::reshape(cx, c.bind(cx).sexp(), op.bind(cx).sexp().car()) }
                    })
                })?;
                // SAFETY: as above.
                unsafe { jit::set_compiled(op.bind(cx).sexp(), code) };
                return Ok(());
            }
            Hit::Bytecode(code) => {
                // SAFETY: a rooted closure and a cache entry's BCODESXP.
                unsafe { set_body(cx, op.bind(cx).sexp(), code) };
                return Ok(());
            }
            Hit::EnvMismatch => {
                set_nojit(cx, op);
                return Ok(());
            }
            Hit::None => {}
        }
    }
    match prims::state(cx).compiler.get() {
        jit::Compiler::Always => return cmpfun1_installed(cx, op, hash),
        jit::Compiler::Auto => {
            use crate::compile::Routed;
            let routed = crate::compile::compile_closure_routed_in_frame(cx, op, frame)?;
            // (the witness: cmp.R compiles it too, before V2's outcome is
            // installed)
            let routed = match routed {
                Routed::Code(code) if crate::witness::enabled(cx) => cx.scope(|cx, s| {
                    // SAFETY: the compile's fresh code object, rooted at once.
                    let c = s.root(cx, unsafe { Ref::from_sexp(code, cx) });
                    crate::witness::closure(cx, op, c)?;
                    Ok(Routed::Code(c.bind(cx).sexp()))
                })?,
                r => r,
            };
            return match routed {
                Routed::Code(code) => {
                    jit::count_pure(cx, true);
                    // SAFETY: a rooted closure; a fresh code object, kept by
                    // the closure.
                    unsafe { jit::set_compiled(op.bind(cx).sexp(), code) };
                    if let Some(h) = hash {
                        enter(cx, op, h)?;
                    }
                    Ok(())
                }
                Routed::Handoff(why) => {
                    jit::count_handoff(cx, why);
                    cmpfun1_installed(cx, op, hash)
                }
            };
        }
        jit::Compiler::V2 => {}
    }
    let Some(code) = crate::compile::compile_closure_bc(cx, op)? else {
        set_nojit(cx, op);
        return Ok(());
    };
    // SAFETY: a rooted closure; a fresh code object, kept by the closure.
    unsafe { jit::set_compiled(op.bind(cx).sexp(), code) };
    if let Some(h) = hash {
        enter(cx, op, h)?;
    }
    Ok(())
}

/// `R_cmpfun`'s compile after a cache miss when it is cmp.R's
/// (`R_cmpfun1`: `compiler:::tryCmpfun`): a result whose BODY is not byte
/// code (cmp.R failed or declined) marks `op` `NOJIT`; else the result is
/// cached (`set_jit_cache_entry(hash, val)`) and its BODY becomes `op`'s.
// R: eval.c:R_cmpfun
fn cmpfun1_installed(cx: &mut Cx, op: Root<'_>, hash: Option<u64>) -> RResult<()> {
    if let Some(s) = &prims::state(cx).jit_stats {
        s.closures.set(s.closures.get() + 1);
    }
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let val = o.root();
        jit::cmpfun1(cx, op, o)?;
        // SAFETY: a rooted value; a closure's BODY is its cdr.
        let bc = unsafe {
            let v = val.bind(cx).sexp();
            v.typ() == CLOSXP && v.cdr().typ() == BCODESXP
        };
        if !bc {
            set_nojit(cx, op);
            return Ok(());
        }
        if let Some(h) = hash {
            enter(cx, val, h)?;
        }
        // SAFETY: rooted closures; the BODY of `val`, a BCODESXP.
        unsafe { set_body(cx, op.bind(cx).sexp(), val.bind(cx).sexp().cdr()) };
        Ok(())
    })
}

/// `SET_BODY(f, code)` for the byte code `code`: what robigo-rt keeps of
/// `f`'s old body goes with it, its code object (the 4th word, made for
/// that body) and robigo's mark that the body is compiled code it holds
/// ([`jit::compiled`], set by a compile of the old body: one a call made
/// while this compile ran, a compiler hook calling the closure), so that
/// the next call reads the new BODY as GNU R's does: its translation, or
/// for a version bcEval does not run the source of its fallback
/// (`bytecodeExpr`, chosen by the version check the mark would skip).
///
/// # Safety
/// `f` is a live closure, `code` a live BCODESXP.
unsafe fn set_body(cx: &Cx, f: Sexp, code: Sexp) {
    // SAFETY: the caller's contract: BODY is the cdr, the store keeps
    // counts and the barrier; the 4th word is traced.
    unsafe {
        f.set_cdr(code);
        f.set_extra(f.extra() & !robigo_heap::extra::closure::BYTECODE);
        f.set_aux(cx.nil().sexp());
    }
}

fn set_nojit(cx: &Cx, op: Root<'_>) {
    let f = op.bind(cx).sexp();
    // SAFETY: a rooted closure.
    unsafe { f.set_gp(f.gp() | jit::NOJIT_MASK) };
}

/// What the cache has for a closure.
enum Hit {
    None,
    /// The entry's code object, compiled for the same formals.
    Code(Sexp),
    /// The entry's code object, compiled for other formals (objects): its
    /// copy for this closure's ([`crate::code::reshape`]).
    Reshape(Sexp),
    /// An entry of this hash whose environment does not match.
    EnvMismatch,
    /// The entry's byte code (cmp.R's BCODESXP), the closure's BODY to be.
    Bytecode(Sexp),
}

/// The cache's answer for closure `op` with hash `h`
/// (`get_jit_cache_entry`, then the matches).
fn lookup(cx: &mut Cx, op: Root<'_>, h: u64) -> Hit {
    let st = prims::state(cx);
    let cache = st.jit_cache.borrow();
    let slot = (h % JIT_CACHE_SIZE as u64) as usize;
    let Some(entries) = &cache.entries else { return Hit::None };
    if cache.hashes[slot] != h {
        return Hit::None;
    }
    let entries = entries.bind(cx).sexp();
    let f = op.bind(cx).sexp();
    // SAFETY: the rooted cache vector and its live entries; a rooted
    // closure.
    unsafe {
        let entry = *(entries.std_data() as *const Sexp).add(slot);
        if entry.typ() != VECSXP {
            return Hit::None;
        }
        if !env_match(cx, entry, f) {
            return Hit::EnvMismatch;
        }
        let el = |i: usize| *(entry.std_data() as *const Sexp).add(i);
        let body = el(E_BODY);
        let same = robigo_rtbuiltins::identical::compute_identical(
            cx,
            Ref::from_sexp(body, cx),
            Ref::from_sexp(f.cdr(), cx),
            robigo_rtbuiltins::identical::IDENT_USE_CLOENV,
        )
        .unwrap_or(false);
        if !same {
            return Hit::None;
        }
        // "if function body has a srcref, all srcrefs compiled in that
        // function only depend on the body srcref"
        if srcref(cx, f.cdr()).is_none() {
            let nil = cx.nil().sexp();
            let a = el(E_SRCREF);
            let b = srcref(cx, f).unwrap_or(nil);
            let same =
                robigo_rtbuiltins::identical::compute_identical(cx, Ref::from_sexp(a, cx), Ref::from_sexp(b, cx), 0)
                    .unwrap_or(false);
            if !same {
                // (re-compiled and re-cached)
                return Hit::None;
            }
        }
        let code = el(E_CODE);
        if code.typ() == BCODESXP {
            Hit::Bytecode(code)
        } else if crate::code::is_closure_code(cx, code, crate::ir::Profile::Bc, f.car()) {
            Hit::Code(code)
        } else {
            Hit::Reshape(code)
        }
    }
}

/// Like [`enter`], but never triggers GC (which could run R finalizers before
/// the callee's context exists, #1110).
fn try_enter_no_gc(cx: &mut Cx, op: Root<'_>, h: u64) -> Result<(), NeedGc> {
    if prims::state(cx).jit_cache.borrow().entries.is_none() {
        let v = cx.alloc_vector_raw(VECSXP, JIT_CACHE_SIZE)?;
        // SAFETY: fresh.
        let g = cx.global(unsafe { Ref::from_sexp(v, cx) });
        let st = prims::state(cx);
        let mut c = st.jit_cache.borrow_mut();
        c.entries = Some(g);
        c.hashes = vec![0; JIT_CACHE_SIZE];
    }
    // SAFETY: the rooted closure and its compiled code; the snapshot's names
    // are symbols; nothing collects in this interval.
    let entry = unsafe { make_entry(cx, op.bind(cx).sexp()) }?;
    let st = prims::state(cx);
    let mut c = st.jit_cache.borrow_mut();
    let slot = (h % JIT_CACHE_SIZE as u64) as usize;
    let v = c.entries.as_ref().unwrap().bind(cx).sexp();
    // SAFETY: the rooted cache vector and a fresh entry: the store counts
    // and takes the barrier.
    unsafe { v.set_elt(slot, entry) };
    c.hashes[slot] = h;
    Ok(())
}

/// `set_jit_cache_entry(hash, fun)` for the compiled closure `op` (V2's
/// code in its 4th word, or a BCODESXP BODY).
// R: eval.c:set_jit_cache_entry
fn enter(cx: &mut Cx, op: Root<'_>, h: u64) -> RResult<()> {
    if prims::state(cx).jit_cache.borrow().entries.is_none() {
        let v = cx.retry_alloc(|cx| cx.alloc_vector_raw(VECSXP, JIT_CACHE_SIZE))?;
        // SAFETY: fresh.
        let g = cx.global(unsafe { Ref::from_sexp(v, cx) });
        let st = prims::state(cx);
        let mut c = st.jit_cache.borrow_mut();
        c.entries = Some(g);
        c.hashes = vec![0; JIT_CACHE_SIZE];
    }
    let entry = cx.retry_alloc(|cx| {
        // SAFETY: the rooted closure and its compiled code; the snapshot's
        // names are symbols; nothing collects in this interval.
        unsafe { make_entry(cx, op.bind(cx).sexp()) }
    })?;
    let st = prims::state(cx);
    let mut c = st.jit_cache.borrow_mut();
    let slot = (h % JIT_CACHE_SIZE as u64) as usize;
    let v = c.entries.as_ref().unwrap().bind(cx).sexp();
    // SAFETY: the rooted cache vector and a fresh entry: the store counts
    // and takes the barrier.
    unsafe { v.set_elt(slot, entry) };
    c.hashes[slot] = h;
    Ok(())
}

/// A cache entry for the compiled closure `f`.
///
/// # Safety
/// `f` is a live compiled closure, reachable from a root.
unsafe fn make_entry(cx: &Cx, f: Sexp) -> Result<Sexp, NeedGc> {
    let nil = cx.nil().sexp();
    // SAFETY: the caller's contract.
    unsafe {
        let (top, names) = cached_cmpenv(cx, f);
        let locals = match names {
            Some(n) => {
                let v = cx.alloc_vector_raw(VECSXP, n.len())?;
                for (i, s) in n.into_iter().enumerate() {
                    v.set_elt(i, s);
                }
                v
            }
            None => nil,
        };
        let e = cx.alloc_vector_raw(VECSXP, E_LEN)?;
        if f.cdr().typ() == BCODESXP {
            // GNU R's entry: the byte code, whose expression
            // (`jit_cache_expr`: bytecodeExpr, its first constant) a lookup
            // compares, kept here as the body
            let src = robigo_rtbuiltins::bytecode::expr(cx, Ref::from_sexp(f.cdr(), cx)).sexp();
            e.set_elt(E_BODY, src);
            e.set_elt(E_CODE, f.cdr());
        } else {
            e.set_elt(E_BODY, f.cdr());
            e.set_elt(E_CODE, f.aux());
        }
        e.set_elt(E_TOP, top);
        e.set_elt(E_LOCALS, locals);
        e.set_elt(E_SRCREF, srcref(cx, f).unwrap_or(nil));
        Ok(e)
    }
}
