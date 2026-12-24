#![allow(unsafe_code)]

use crate::jit;
use crate::prims;
use robigo_heap::types::*;
use robigo_heap::{NeedGc, Sexp};
use robigo_rtcore::{Cx, Global, RResult, Ref, Root};

pub const JIT_CACHE_SIZE: usize = 1024;

// An entry's elements.
const E_BODY: usize = 0;
const E_CODE: usize = 1;
const E_TOP: usize = 2;
const E_LOCALS: usize = 3;
const E_SRCREF: usize = 4;
const E_LEN: usize = 5;

#[derive(Default)]
pub struct Cache {
    entries: Option<Global>,
    hashes: Vec<u64>,
}

impl Cache {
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

/// # Safety
/// `env` is a live environment.
unsafe fn frame_names(cx: &Cx, env: Sexp) -> Option<Vec<Sexp>> {
    // SAFETY: the caller's contract.
    let e = crate::dispatch::env_ref(unsafe { Ref::from_sexp(env, cx) })?;
    Some(cx.frame_bindings(e, true)?.into_iter().map(|(s, _)| s.as_ref().sexp()).collect())
}

/// # Safety
/// `env` is a live environment.
unsafe fn unhashed(cx: &Cx, env: Sexp) -> bool {
    // SAFETY: the caller's contract.
    match crate::dispatch::env_ref(unsafe { Ref::from_sexp(env, cx) }) {
        Some(e) => cx.hash_profile(e).is_none(),
        None => false,
    }
}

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
            match frame_names(cx, env) {
                Some(v) => names.extend(v),
                None => return (top, None),
            }
            env = robigo_heap::env::enclos(env);
        }
        (top, Some(names))
    }
}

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

const FAST_POLICY_SALT: u64 = 0xd6e8_feb8_6659_7b93;

fn policy_salt(cx: &Cx) -> u64 {
    match cx.numeric_policy() {
        robigo_rtcore::NumericPolicy::Exact => 0,
        robigo_rtcore::NumericPolicy::Fast => FAST_POLICY_SALT,
    }
}

// ---- R_cmpfun --------------------------------------------------------------------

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

// R: eval.c:R_cmpfun
pub fn cmpfun(cx: &mut Cx, op: Root<'_>, strategy: i32) -> RResult<()> {
    cmpfun_in_frame(cx, op, strategy, None)
}

pub fn cmpfun_in_frame(cx: &mut Cx, op: Root<'_>, strategy: i32, frame: Option<Root<'_>>) -> RResult<()> {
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

enum Hit {
    None,
    Code(Sexp),
    Reshape(Sexp),
    EnvMismatch,
    Bytecode(Sexp),
}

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
