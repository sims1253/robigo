//! Guarded fast paths for hot base-R closures whose R bodies are dominated by
//! argument-checking and dispatch boilerplate (`base::rank`, `base::structure`,
//! `base::%in%`, `base::stop`).
//!
//! Each fast path runs only when the callee is base's own untraced closure in
//! a locked base namespace, no debugging/tracing/materialization is active,
//! and the arguments are plain non-object values that cannot trigger side
//! effects. Anything else returns `Ok(Some(out))` and runs the ordinary R
//! closure unchanged.

#![allow(unsafe_code)]

use crate::args::Source;
use crate::dispatch::S3Vars;
use crate::prims;
use crate::vm::Act;
use robigo_heap::extra;
use robigo_heap::types::*;
use robigo_rtcore::{
    BindingValue, Char, Cx, Encoding, Global, Lgl, Lookup, Out, RResult, RSym, RawBinding, Ref, Root, Scalar, View,
    ctxt,
};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;

/// Cached handles for the 12 base-namespace closures handled by this module,
/// keyed by `Cx::search_epoch()`. Zero work at startup; avoids repeated symbol
/// lookups and `environment_is_locked` checks on unrelated base closures
/// (e.g. `unlist`, `unique`).
pub(crate) struct Cache {
    epoch: Cell<u64>,
    base_locked: Cell<bool>,
    /// `[exists, get0, assign, rank, structure, %in%, stop, get, match.arg, stopifnot, seq, seq.default]`
    /// (each may be a `CLOSXP` or its lazy-load `PROMSXP` whose forced `prvalue`
    /// is the `CLOSXP`).
    slots: RefCell<[Option<Global>; 12]>,
    /// Cached immortal `seq.default` symbol, `base::.__S3MethodsTable__.`
    /// symbol, and `c` symbol so hot intrinsics avoid repeated `find_symbol` hashing.
    seq_default_sym: Cell<Option<robigo_heap::Sexp>>,
    s3_methods_tbl_sym: Cell<Option<robigo_heap::Sexp>>,
    c_sym: Cell<Option<robigo_heap::Sexp>>,
    /// Warmup latch for `try_base_match_arg`: let the first cold call run R's
    /// `match.arg` (matching GNU R's call-2 compilation threshold) before
    /// enabling the fast path on subsequent calls.
    match_arg_seen: Cell<bool>,
}

const NAMES: [&[u8]; 12] = [
    b"exists",
    b"get0",
    b"assign",
    b"rank",
    b"structure",
    b"%in%",
    b"stop",
    b"get",
    b"match.arg",
    b"stopifnot",
    b"seq",
    b"seq.default",
];

impl Cache {
    pub(crate) fn new() -> Self {
        Self {
            epoch: Cell::new(u64::MAX),
            base_locked: Cell::new(false),
            slots: RefCell::new([const { None }; 12]),
            seq_default_sym: Cell::new(None),
            s3_methods_tbl_sym: Cell::new(None),
            c_sym: Cell::new(None),
            match_arg_seen: Cell::new(false),
        }
    }

    #[inline]
    fn match_slot(&self, cx: &Cx, op_sexp: robigo_heap::Sexp) -> Option<usize> {
        let slots = self.slots.borrow();
        for (i, slot) in slots.iter().enumerate() {
            if let Some(g) = slot {
                let s = g.bind(cx).sexp();
                if s == op_sexp {
                    return Some(i);
                }
                // SAFETY: `s` is a live rooted base binding (may be a lazy-load PROMSXP
                // whose `car()` is its forced `prvalue`).
                if unsafe { s.typ() == PROMSXP && s.car() == op_sexp } {
                    return Some(i);
                }
            }
        }
        None
    }
}

/// Look up `name` in `base_namespace` (`SYMVALUE(sym)`) without running R code.
#[inline]
fn base_binding_val<'g>(cx: &'g Cx, name: &[u8]) -> Option<Ref<'g>> {
    let sym = cx.find_symbol(name)?;
    peek_value(cx, cx.symvalue(sym))
}

/// Look up `sym` in `env`'s own frame without running R code or filtering
/// closures/environments (unlike `cenv::binding_value`).
#[inline]
fn frame_binding_sym<'g>(cx: &'g Cx, env: Ref<'g>, sym: robigo_rtcore::Sym<'g>) -> Option<Ref<'g>> {
    let View::Env(e) = env.view() else {
        return None;
    };
    match cx.frame_binding(e, sym) {
        Lookup::Bound(b) => match b.get(cx) {
            BindingValue::Value(v) => peek_value(cx, v),
            _ => None,
        },
        _ => None,
    }
}

/// Look up `name` in `env`'s own frame without running R code or filtering
/// closures/environments (unlike `cenv::binding_value`).
fn frame_binding_val<'g>(cx: &'g Cx, env: Ref<'g>, name: &[u8]) -> Option<Ref<'g>> {
    let sym = cx.find_symbol(name)?;
    frame_binding_sym(cx, env, sym)
}

/// Try to answer a call to a base-namespace closure directly.
///
/// Returns `Ok(None)` when handled (having written the result into `out`), or
/// `Ok(Some(out))` to fall through to the ordinary R closure call.
///
/// Called from `args::apply_out_of_line` when `NO_INTRINSIC` is not yet set on
/// `op`. Non-base closures are stamped with `NO_INTRINSIC` on first call so
/// subsequent calls pay a single bit test with no `CLOENV` load.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_base_intrinsic<'s>(
    cx: &mut Cx,
    call: Root<'_>,
    op: Root<'_>,
    src: Source,
    arglist: Option<Root<'_>>,
    rho: Root<'_>,
    caller: Option<&Act>,
    supplied: Option<&S3Vars<'_>>,
    out: Out<'s>,
) -> RResult<Option<Out<'s>>> {
    let op_sexp = op.bind(cx).sexp();
    // SAFETY: `op_sexp` is a live rooted CLOSXP; `tag()` is its `CLOENV`.
    if unsafe { op_sexp.tag() } != cx.base_namespace().sexp() {
        // SAFETY: `op_sexp` is a live rooted CLOSXP; a non-base closure cannot
        // be one of base's built-in closures, so stamp `NO_INTRINSIC` once.
        unsafe { op_sexp.set_extra(op_sexp.extra() | extra::closure::NO_INTRINSIC) };
        return Ok(Some(out));
    }
    if supplied.is_some() || cx.any_debug_or_fun_trace() {
        return Ok(Some(out));
    }
    let st = prims::state(cx);
    if st.ref_eval.get() || st.materialize.get() {
        return Ok(Some(out));
    }
    // SAFETY: `op_sexp` is a live rooted CLOSXP.
    if unsafe { op_sexp.extra() } & extra::closure::DEBUG_BITS != 0 {
        return Ok(Some(out));
    }
    if st.intrinsics.epoch.get() != cx.search_epoch() {
        // Re-borrow `st` via `prims::state` after `&mut Cx` refresh.
        refresh_cache(cx)?;
    }
    let st = prims::state(cx);
    if !st.intrinsics.base_locked.get() {
        return Ok(Some(out));
    }
    let Some(which) = st.intrinsics.match_slot(cx, op_sexp) else {
        // Not one of our base intrinsics: stamp `NO_INTRINSIC` so subsequent
        // calls (e.g. `unlist`, `unique`) skip `try_base_intrinsic` in 1 test.
        // SAFETY: `op_sexp` is a live rooted CLOSXP.
        unsafe { op_sexp.set_extra(op_sexp.extra() | extra::closure::NO_INTRINSIC) };
        return Ok(Some(out));
    };
    match which {
        0 => try_base_exists(cx, call, src, arglist, rho, caller, out),
        1 => try_base_get0(cx, call, src, arglist, rho, caller, out),
        2 if matches!(src, Source::Site(..)) => try_base_assign(cx, call, src, rho, caller, out),
        3 => try_base_rank(cx, call, src, arglist, rho, out),
        4 if matches!(src, Source::Site(..)) => try_base_structure(cx, call, rho, out),
        5 if matches!(src, Source::Site(..)) => try_base_in(cx, call, rho, out),
        6 if matches!(src, Source::Site(..)) => try_base_stop(cx, call, out),
        7 => try_base_get(cx, call, src, arglist, rho, caller, out),
        8 if matches!(src, Source::Site(..)) => try_base_match_arg(cx, call, rho, out),
        9 if matches!(src, Source::Site(..)) => try_base_stopifnot(cx, call, rho, out),
        10 if matches!(src, Source::Site(..)) => try_base_seq(cx, call, rho, true, out),
        11 if matches!(src, Source::Site(..)) => try_base_seq(cx, call, rho, false, out),
        _ => Ok(Some(out)),
    }
}

/// Live check that no local frame on `rho`'s chain, no search-path frame above
/// `base_env`, and no registered method in `base::.__S3MethodsTable__.` shadows
/// default `seq()` dispatch for plain numeric/integer/logical scalars.
pub(crate) fn seq_s3_clean_in(cx: &Cx, rho: Ref<'_>) -> bool {
    const OPTIONAL_OVERRIDES: [&[u8]; 4] = [b"seq.numeric", b"seq.integer", b"seq.double", b"seq.logical"];
    let base_ns = cx.base_namespace().sexp();
    let base_env = cx.base_env().sexp();
    let global_env = cx.global_env().sexp();
    let empty = cx.empty_env().sexp();
    let cache = &prims::state(cx).intrinsics;

    // Resolve `seq.default` once (cached in `intrinsic::Cache`, immortal SYMSXP).
    let sd_sexp = match cache.seq_default_sym.get() {
        Some(s) => s,
        None => match cx.find_symbol(b"seq.default") {
            Some(sym) => {
                let s = sym.as_ref().sexp();
                cache.seq_default_sym.set(Some(s));
                s
            }
            None => return false,
        },
    };
    // SAFETY: `sd_sexp` is an immortal `SYMSXP` of `cx`'s isolate.
    let Some(sd_sym) = (unsafe { Ref::from_sexp(sd_sexp, cx) }).as_sym() else {
        return false;
    };
    let base_sd_raw = cx.symvalue(sd_sym);
    let bs = base_sd_raw.sexp();
    if bs == cx.unbound().sexp() {
        return false;
    }

    // Hoist optional override `find_symbol` lookups OUTSIDE every env walk:
    // if a symbol is not interned, no environment can possibly bind it.
    let mut extra_syms = [robigo_heap::Sexp::NULL; 4];
    let mut n_extra = 0usize;
    for name in OPTIONAL_OVERRIDES {
        if let Some(sym) = cx.find_symbol(name) {
            extra_syms[n_extra] = sym.as_ref().sexp();
            n_extra += 1;
        }
    }

    // 1. Check `seq.default` on `rho`'s lexical chain and `globalenv()` via the
    //    runtime's fast raw lookup (`var_lookup_raw` walks to `base_env` without
    //    per-frame symbol hashing or `View::Env` wrapping).
    let sd_clean_in = |env_sexp: robigo_heap::Sexp| -> bool {
        // SAFETY: `sd_sexp` is an immortal symbol and `env_sexp` is a live environment of `cx`.
        match unsafe { cx.var_lookup_raw(sd_sexp, env_sexp) } {
            robigo_rtcore::RawBinding::Value(v) => v == bs,
            _ => false,
        }
    };
    if !sd_clean_in(rho.sexp()) {
        return false;
    }
    if rho.sexp() != global_env && !sd_clean_in(global_env) {
        return false;
    }

    // 2. If any optional `seq.{numeric,integer,double,logical}` symbol is
    //    interned, verify none of them is bound on `rho`'s chain or `globalenv()`.
    if n_extra > 0 {
        let mut saw_global = false;
        let check_extra_chain = |mut env_r: Ref<'_>, saw_g: &mut bool| -> bool {
            while env_r.sexp() != base_env && env_r.sexp() != base_ns && env_r.sexp() != empty {
                if env_r.sexp() == global_env {
                    *saw_g = true;
                }
                if let View::Env(e) = env_r.view() {
                    for &ss in &extra_syms[..n_extra] {
                        // SAFETY: `ss` is an immortal `SYMSXP` of `cx`'s isolate.
                        if let Some(sym) = (unsafe { Ref::from_sexp(ss, cx) }).as_sym()
                            && !matches!(cx.frame_binding(e, sym), Lookup::Unbound)
                        {
                            return false;
                        }
                    }
                    env_r = e.enclos();
                } else {
                    return false;
                }
            }
            true
        };
        if !check_extra_chain(rho, &mut saw_global) {
            return false;
        }
        if !saw_global && !check_extra_chain(cx.global_env(), &mut saw_global) {
            return false;
        }
    }

    // 3. Check base's `.__S3MethodsTable__.` live (covers `registerS3method`,
    //    which updates the table without bumping `search_epoch()`).
    let tbl_sym_sexp = match cache.s3_methods_tbl_sym.get() {
        Some(s) => Some(s),
        None => cx.find_symbol(b".__S3MethodsTable__.").map(|sym| {
            let s = sym.as_ref().sexp();
            cache.s3_methods_tbl_sym.set(Some(s));
            s
        }),
    };
    if let Some(ts) = tbl_sym_sexp
        // SAFETY: `ts` is an immortal `SYMSXP` of `cx`'s isolate.
        && let Some(tbl_sym) = (unsafe { Ref::from_sexp(ts, cx) }).as_sym()
        && let Some(tbl) = frame_binding_sym(cx, cx.base_namespace(), tbl_sym)
        && let View::Env(e) = tbl.view()
    {
        match cx.frame_binding(e, sd_sym) {
            Lookup::Unbound => {}
            Lookup::Bound(b) => {
                let ok = match b.get(cx) {
                    BindingValue::Value(v) => {
                        let vs = v.sexp();
                        vs == bs
                            // SAFETY: `vs` is a live `CLOSXP` or `PROMSXP` in base's locked S3 table.
                            || unsafe {
                                (vs.typ() == CLOSXP && vs.tag() == base_ns)
                                    || (vs.typ() == PROMSXP
                                        && (vs.car() == bs
                                            || vs.car() == cx.unbound().sexp()
                                            || (vs.car().typ() == CLOSXP && vs.car().tag() == base_ns)))
                            }
                    }
                    _ => false,
                };
                if !ok {
                    return false;
                }
            }
            Lookup::Special => return false,
        }
        for &ss in &extra_syms[..n_extra] {
            // SAFETY: `ss` is an immortal `SYMSXP` of `cx`'s isolate.
            if let Some(sym) = (unsafe { Ref::from_sexp(ss, cx) }).as_sym()
                && !matches!(cx.frame_binding(e, sym), Lookup::Unbound)
            {
                return false;
            }
        }
    }
    true
}

#[cold]
#[inline(never)]
fn refresh_cache(cx: &mut Cx) -> RResult<()> {
    let locked = cx.scope(|cx, s| {
        let b = s.root(cx, cx.base_namespace());
        cx.environment_is_locked(b)
    })?;
    let next = if locked {
        let mut arr = [const { None }; 12];
        for (slot, name) in arr.iter_mut().zip(NAMES) {
            if let Some(sym) = cx.find_symbol(name) {
                let v = cx.symvalue(sym);
                if v.sexp() != cx.unbound().sexp() {
                    *slot = Some(cx.global(v));
                }
            }
        }
        arr
    } else {
        [const { None }; 12]
    };
    let epoch = cx.search_epoch();
    let cache = &prims::state(cx).intrinsics;
    cache.base_locked.set(locked);
    *cache.slots.borrow_mut() = next;
    cache.epoch.set(epoch);
    Ok(())
}

/// Resolve a promise (or forwarded `...` promise) to a value without evaluating
/// arbitrary R code. Returns `None` if forcing would require running R code.
fn peek_value<'g>(cx: &'g Cx, mut v: Ref<'g>) -> Option<Ref<'g>> {
    let missing = cx.missing_arg().sexp();
    let unbound = cx.unbound().sexp();
    for _ in 0..4 {
        if v.sexp() == missing || v.sexp() == unbound {
            return None;
        }
        match v.view() {
            View::Promise(p) => {
                let pv = p.value();
                if pv.sexp() != unbound {
                    return Some(pv);
                }
                // Unforced promise: safe to read if its expression is a literal
                // atomic scalar or another already-forced promise (as in `...`).
                let code = robigo_rtbuiltins::bytecode::expr(cx, p.code());
                match code.sexptype() {
                    STRSXP | LGLSXP | INTSXP | REALSXP => return Some(code),
                    PROMSXP => v = code,
                    _ => return None,
                }
            }
            _ => return Some(v),
        }
    }
    None
}

/// Read a simple argument expression (literal scalar, `NULL`, or already-forced
/// lexical binding — including forced formal-argument slots and unboxed logical
/// scalars — reachable from `rho`) without running R code.
fn read_simple_arg<'g>(cx: &'g Cx, raw: Ref<'g>, rho: Ref<'g>) -> Option<Ref<'g>> {
    match raw.sexptype() {
        NILSXP | STRSXP | LGLSXP | INTSXP | REALSXP => Some(raw),
        SYMSXP => {
            let sym = raw.as_sym()?;
            if sym == cx.sym(RSym::Dots) {
                return None;
            }
            let s = sym.as_ref().sexp();
            // SAFETY: `s` is an immortal symbol.
            if unsafe { s.gp() } & robigo_rtcore::DDVAL != 0 {
                return None;
            }
            // SAFETY: `s` is immortal and `rho` is a live environment.
            match unsafe { cx.var_lookup_raw(s, rho.sexp()) } {
                // SAFETY: `v` is live in `rho`'s chain.
                RawBinding::Value(v) | RawBinding::Forced(v) => peek_value(cx, unsafe { Ref::from_sexp(v, cx) }),
                RawBinding::Scalar(Scalar::Lgl(l)) => Some(cx.logical_value(l.0)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Extract `(x, na_last, ties_method)` from `arglist` (for `Source::List`) or
/// `call` (for `Source::Site`) without evaluating arbitrary expressions.
fn match_rank_args<'g>(
    cx: &'g Cx,
    call: Ref<'g>,
    src: Source,
    arglist: Option<Ref<'g>>,
    rho: Ref<'g>,
) -> Option<(Ref<'g>, Option<Ref<'g>>, Option<Ref<'g>>)> {
    let mut x: Option<Ref<'g>> = None;
    let mut na_last: Option<Ref<'g>> = None;
    let mut ties: Option<Ref<'g>> = None;
    let mut pos_vals: [Option<Ref<'g>>; 3] = [None; 3];
    let mut npos = 0usize;

    let list_head = match src {
        Source::List => arglist?.as_cons(),
        Source::Site(..) => call.as_cons()?.cdr().as_cons(),
        Source::Generic(_) => return None,
    };

    let mut cur = list_head;
    while let Some(cell) = cur {
        let raw = cell.car();
        let val = match src {
            Source::List => peek_value(cx, raw)?,
            Source::Site(..) => read_simple_arg(cx, raw, rho)?,
            Source::Generic(_) => return None,
        };
        let tag = cell.tag().as_sym();
        match tag {
            Some(t) => {
                let name = t.name(cx).bytes();
                if name == b"x" {
                    if x.is_some() {
                        return None;
                    }
                    x = Some(val);
                } else if name == b"na.last" {
                    if na_last.is_some() {
                        return None;
                    }
                    na_last = Some(val);
                } else if name == b"ties.method" {
                    if ties.is_some() {
                        return None;
                    }
                    ties = Some(val);
                } else {
                    return None;
                }
            }
            None => {
                if npos >= 3 {
                    return None;
                }
                pos_vals[npos] = Some(val);
                npos += 1;
            }
        }
        cur = cell.cdr().as_cons();
    }

    // Assign remaining positional arguments in formal order: x, na.last, ties.method.
    for v in pos_vals.into_iter().take(npos).flatten() {
        if x.is_none() {
            x = Some(v);
        } else if na_last.is_none() {
            na_last = Some(v);
        } else if ties.is_none() {
            ties = Some(v);
        } else {
            return None;
        }
    }

    Some((x?, na_last, ties))
}

#[derive(Clone, Copy)]
enum TiesMethod {
    Random,
    First,
}

fn parse_ties_method(cx: &Cx, v: Option<Ref<'_>>) -> Option<TiesMethod> {
    let v = v?;
    if v.is_object() {
        return None;
    }
    let sv = v.as_vector::<Char<'_>>()?;
    if sv.len() != 1 {
        return None;
    }
    let c = sv.get(0);
    if c.as_ref().sexp() == cx.na_string().as_ref().sexp() {
        return None;
    }
    let b = c.bytes();
    if b.is_empty() {
        return None;
    }
    if b"random".starts_with(b) {
        Some(TiesMethod::Random)
    } else if b"first".starts_with(b) {
        Some(TiesMethod::First)
    } else {
        None
    }
}

/// Whether `x` has any attributes (note: `Ref::attrib()` returns `Some(R_NilValue)`
/// for attribute-free non-CHARSXP objects).
#[inline]
fn has_attrib(x: Ref<'_>) -> bool {
    x.attrib().is_some_and(|a| a.sexptype() != NILSXP)
}

/// Fast path for `base::rank(x, na.last = TRUE, ties.method = "random" | "first")`
/// on plain attribute-free numeric/integer vectors with no NAs.
// R: base/R/rank.R:rank
fn try_base_rank<'s>(
    cx: &mut Cx,
    call: Root<'_>,
    src: Source,
    arglist: Option<Root<'_>>,
    rho: Root<'_>,
    out: Out<'s>,
) -> RResult<Option<Out<'s>>> {
    enum Values {
        SmallReal([f64; 16], usize),
        LargeReal(Vec<f64>),
        SmallInt([i32; 16], usize),
        LargeInt(Vec<i32>),
    }

    let (ties, vals) = {
        let arg_ref = arglist.map(|a| a.bind(cx));
        let Some((x, na_last, ties_v)) = match_rank_args(cx, call.bind(cx), src, arg_ref, rho.bind(cx)) else {
            return Ok(Some(out));
        };
        if let Some(nl) = na_last {
            if nl.is_object() || nl.len() != Some(1) {
                return Ok(Some(out));
            }
        }
        let Some(ties) = parse_ties_method(cx, ties_v) else {
            return Ok(Some(out));
        };
        if matches!(ties, TiesMethod::Random) && frame_binding_val(cx, cx.namespace_registry(), b"stats").is_none() {
            return Ok(Some(out));
        }
        if x.is_object() || has_attrib(x) || x.is_altrep() {
            return Ok(Some(out));
        }
        match x.sexptype() {
            REALSXP => {
                let Some(s) = x.as_vector::<f64>().and_then(|v| v.as_slice()) else {
                    return Ok(Some(out));
                };
                let n = s.len();
                if n == 0 || n > i32::MAX as usize {
                    return Ok(Some(out));
                }
                for &v in s {
                    if v.is_nan() {
                        return Ok(Some(out));
                    }
                }
                let vals = if n <= 16 {
                    let mut arr = [0.0f64; 16];
                    arr[..n].copy_from_slice(s);
                    Values::SmallReal(arr, n)
                } else {
                    Values::LargeReal(s.to_vec())
                };
                (ties, vals)
            }
            INTSXP => {
                let Some(s) = x.as_vector::<i32>().and_then(|v| v.as_slice()) else {
                    return Ok(Some(out));
                };
                let n = s.len();
                if n == 0 || n > i32::MAX as usize {
                    return Ok(Some(out));
                }
                for &v in s {
                    if v == robigo_heap::NA_INTEGER {
                        return Ok(Some(out));
                    }
                }
                let vals = if n <= 16 {
                    let mut arr = [0i32; 16];
                    arr[..n].copy_from_slice(s);
                    Values::SmallInt(arr, n)
                } else {
                    Values::LargeInt(s.to_vec())
                };
                (ties, vals)
            }
            _ => return Ok(Some(out)),
        }
    };

    // Fast path for 2-element vectors (e.g. kcca k = 2): zero heap allocations.
    match (&vals, ties) {
        (Values::SmallReal(arr, 2), TiesMethod::Random) => {
            robigo_rtbuiltins::rng::get_rng_state(cx)?;
            let (u0, u1) = robigo_rtbuiltins::rng::with_rng(cx, |rng| (rng.unif_rand(), rng.unif_rand()));
            robigo_rtbuiltins::rng::put_rng_state(cx)?;
            let first_le = match arr[0].partial_cmp(&arr[1]) {
                Some(Ordering::Less) => true,
                Some(Ordering::Greater) => false,
                _ => u0 <= u1,
            };
            let res = if first_le { [1i32, 2] } else { [2, 1] };
            cx.build(out, |cx| Ok(cx.alloc_copy(&res)?.finish().into()))?;
            cx.set_visible(true);
            return Ok(None);
        }
        (Values::SmallInt(arr, 2), TiesMethod::Random) => {
            robigo_rtbuiltins::rng::get_rng_state(cx)?;
            let (u0, u1) = robigo_rtbuiltins::rng::with_rng(cx, |rng| (rng.unif_rand(), rng.unif_rand()));
            robigo_rtbuiltins::rng::put_rng_state(cx)?;
            let first_le = match arr[0].cmp(&arr[1]) {
                Ordering::Less => true,
                Ordering::Greater => false,
                Ordering::Equal => u0 <= u1,
            };
            let res = if first_le { [1i32, 2] } else { [2, 1] };
            cx.build(out, |cx| Ok(cx.alloc_copy(&res)?.finish().into()))?;
            cx.set_visible(true);
            return Ok(None);
        }
        _ => {}
    }

    let n = match &vals {
        Values::SmallReal(_, n) | Values::SmallInt(_, n) => *n,
        Values::LargeReal(v) => v.len(),
        Values::LargeInt(v) => v.len(),
    };

    let u: Option<Vec<f64>> = match ties {
        TiesMethod::Random => {
            robigo_rtbuiltins::rng::get_rng_state(cx)?;
            let mut u = Vec::with_capacity(n);
            robigo_rtbuiltins::rng::with_rng(cx, |rng| {
                for _ in 0..n {
                    u.push(rng.unif_rand());
                }
            });
            robigo_rtbuiltins::rng::put_rng_state(cx)?;
            Some(u)
        }
        TiesMethod::First => None,
    };

    let mut idx: Vec<usize> = (0..n).collect();
    match &vals {
        Values::SmallReal(arr, _) => {
            let s = &arr[..n];
            if let Some(u) = &u {
                idx.sort_by(|&a, &b| {
                    s[a].partial_cmp(&s[b])
                        .unwrap_or(Ordering::Equal)
                        .then_with(|| u[a].partial_cmp(&u[b]).unwrap_or(Ordering::Equal))
                        .then_with(|| a.cmp(&b))
                });
            } else {
                idx.sort_by(|&a, &b| s[a].partial_cmp(&s[b]).unwrap_or(Ordering::Equal).then_with(|| a.cmp(&b)));
            }
        }
        Values::LargeReal(s) => {
            if let Some(u) = &u {
                idx.sort_by(|&a, &b| {
                    s[a].partial_cmp(&s[b])
                        .unwrap_or(Ordering::Equal)
                        .then_with(|| u[a].partial_cmp(&u[b]).unwrap_or(Ordering::Equal))
                        .then_with(|| a.cmp(&b))
                });
            } else {
                idx.sort_by(|&a, &b| s[a].partial_cmp(&s[b]).unwrap_or(Ordering::Equal).then_with(|| a.cmp(&b)));
            }
        }
        Values::SmallInt(arr, _) => {
            let s = &arr[..n];
            if let Some(u) = &u {
                idx.sort_by(|&a, &b| {
                    s[a].cmp(&s[b])
                        .then_with(|| u[a].partial_cmp(&u[b]).unwrap_or(Ordering::Equal))
                        .then_with(|| a.cmp(&b))
                });
            } else {
                idx.sort_by(|&a, &b| s[a].cmp(&s[b]).then_with(|| a.cmp(&b)));
            }
        }
        Values::LargeInt(s) => {
            if let Some(u) = &u {
                idx.sort_by(|&a, &b| {
                    s[a].cmp(&s[b])
                        .then_with(|| u[a].partial_cmp(&u[b]).unwrap_or(Ordering::Equal))
                        .then_with(|| a.cmp(&b))
                });
            } else {
                idx.sort_by(|&a, &b| s[a].cmp(&s[b]).then_with(|| a.cmp(&b)));
            }
        }
    }

    let mut res = vec![0i32; n];
    for (rank, &orig) in idx.iter().enumerate() {
        res[orig] = (rank + 1) as i32;
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&res)?.finish().into()))?;
    cx.set_visible(true);
    crate::eval::bc_tick(cx)?;
    Ok(None)
}

/// Fast path for `base::structure(v, class = cls)` where `v` is an attribute-free
/// scalar real/integer and `cls` is a non-empty non-object character vector
/// without `"factor"`.
// R: base/R/structure.R:structure
fn try_base_structure<'s>(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, out: Out<'s>) -> RResult<Option<Out<'s>>> {
    enum ScalarData {
        Real(f64),
        Int(i32),
    }

    let (data_val, cls_root_needed) = {
        let Some(a1) = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()) else {
            return Ok(Some(out));
        };
        let Some(a2) = a1.cdr().as_cons() else {
            return Ok(Some(out));
        };
        if a2.cdr().as_cons().is_some() {
            return Ok(Some(out));
        }
        // Require 1st arg unnamed (or `.Data`), 2nd arg named `class`.
        if let Some(t1) = a1.tag().as_sym()
            && t1.name(cx).bytes() != b".Data"
        {
            return Ok(Some(out));
        }
        let Some(t2) = a2.tag().as_sym() else {
            return Ok(Some(out));
        };
        if t2.name(cx).bytes() != b"class" {
            return Ok(Some(out));
        }
        let Some(v) = read_simple_arg(cx, a1.car(), rho.bind(cx)) else {
            return Ok(Some(out));
        };
        let Some(cls) = read_simple_arg(cx, a2.car(), rho.bind(cx)) else {
            return Ok(Some(out));
        };
        if v.is_object() || has_attrib(v) || v.is_altrep() {
            return Ok(Some(out));
        }
        if cls.is_object() || has_attrib(cls) || cls.is_altrep() {
            return Ok(Some(out));
        }
        let Some(sv) = cls.as_vector::<Char<'_>>() else {
            return Ok(Some(out));
        };
        if sv.is_empty() {
            return Ok(Some(out));
        }
        for i in 0..sv.len() {
            let c = sv.get(i);
            if c.as_ref().sexp() == cx.na_string().as_ref().sexp() || c.bytes() == b"factor" {
                return Ok(Some(out));
            }
        }
        let scalar = match v.sexptype() {
            REALSXP => {
                let Some(s) = v.as_vector::<f64>().and_then(|x| x.as_slice()) else {
                    return Ok(Some(out));
                };
                if s.len() != 1 {
                    return Ok(Some(out));
                }
                ScalarData::Real(s[0])
            }
            INTSXP => {
                let Some(s) = v.as_vector::<i32>().and_then(|x| x.as_slice()) else {
                    return Ok(Some(out));
                };
                if s.len() != 1 {
                    return Ok(Some(out));
                }
                ScalarData::Int(s[0])
            }
            _ => return Ok(Some(out)),
        };
        (scalar, cls.sexp())
    };

    cx.scope(|cx, s| {
        // SAFETY: `cls_root_needed` is a live STRSXP from `call`/`rho` (no GC occurred).
        let cls_r = s.root(cx, unsafe { Ref::from_sexp(cls_root_needed, cx) });
        cx.build(out, |cx| {
            let attrs = cx.cons_tagged(cls_r.bind(cx), cx.nil(), cx.sym(RSym::Class))?;
            match data_val {
                ScalarData::Real(x) => {
                    let mut v = cx.alloc_copy(&[x])?;
                    v.set_attrib(attrs);
                    v.set_object(true);
                    Ok(v.finish().into())
                }
                ScalarData::Int(x) => {
                    let mut v = cx.alloc_copy(&[x])?;
                    v.set_attrib(attrs);
                    v.set_object(true);
                    Ok(v.finish().into())
                }
            }
        })
    })?;
    cx.set_visible(true);
    crate::eval::bc_tick(cx)?;
    Ok(None)
}

/// Fast path for `x %in% table` where `x` is a length-1 non-object STRSXP and
/// `table` is a non-object STRSXP or `c("a", "b", ...)` of literal strings.
// R: base/R/match.R:%in%
fn try_base_in<'s>(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, out: Out<'s>) -> RResult<Option<Out<'s>>> {
    let found = {
        let Some(a1) = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()) else {
            return Ok(Some(out));
        };
        let Some(a2) = a1.cdr().as_cons() else {
            return Ok(Some(out));
        };
        if a2.cdr().as_cons().is_some() || a1.tag().as_sym().is_some() || a2.tag().as_sym().is_some() {
            return Ok(Some(out));
        }
        let Some(xv) = read_simple_arg(cx, a1.car(), rho.bind(cx)) else {
            return Ok(Some(out));
        };
        if xv.is_object() {
            return Ok(Some(out));
        }
        let Some(xsv) = xv.as_vector::<Char<'_>>() else {
            return Ok(Some(out));
        };
        if xsv.len() != 1 {
            return Ok(Some(out));
        }
        let target = xsv.get(0);
        let na_sexp = cx.na_string().as_ref().sexp();
        let target_is_na = target.as_ref().sexp() == na_sexp;
        if !target_is_na && (!target.is_ascii() || target.enc() == Encoding::Bytes) {
            return Ok(Some(out));
        }
        let target_bytes = target.bytes();

        let texpr = a2.car();
        if let Some(tv) = read_simple_arg(cx, texpr, rho.bind(cx)) {
            if tv.is_object() {
                return Ok(Some(out));
            }
            let Some(tsv) = tv.as_vector::<Char<'_>>() else {
                return Ok(Some(out));
            };
            let mut hit = false;
            for i in 0..tsv.len() {
                let c = tsv.get(i);
                let is_na = c.as_ref().sexp() == na_sexp;
                if !is_na && (!c.is_ascii() || c.enc() == Encoding::Bytes) {
                    return Ok(Some(out));
                }
                if (target_is_na && is_na) || (!target_is_na && !is_na && c.bytes() == target_bytes) {
                    hit = true;
                    break;
                }
            }
            hit
        } else if texpr.sexptype() == LANGSXP {
            // Match `c("+", "-", "*", "/")` when `c` resolves to base's `c` primitive.
            let Some(head_cell) = texpr.as_cons() else {
                return Ok(Some(out));
            };
            let Some(head_sym) = head_cell.car().as_sym() else {
                return Ok(Some(out));
            };
            if head_sym.name(cx).bytes() != b"c" {
                return Ok(Some(out));
            }
            // Verify `c` resolves to base's `c` (not shadowed in `rho`).
            // SAFETY: `head_sym` is a live symbol; `rho` is a live rooted environment.
            let resolved = unsafe { cx.fun_lookup_raw(head_sym.as_ref().sexp(), rho.bind(cx).sexp()) };
            let base_c = base_binding_val(cx, b"c").map(|r| r.sexp());
            if resolved.is_none() || resolved != base_c {
                return Ok(Some(out));
            }
            let mut hit = false;
            let mut cur = head_cell.cdr().as_cons();
            while let Some(c) = cur {
                if c.tag().as_sym().is_some() {
                    return Ok(Some(out));
                }
                let el = c.car();
                if el.sexptype() != STRSXP || el.is_object() {
                    return Ok(Some(out));
                }
                let sv = el.as_vector::<Char<'_>>().unwrap();
                for i in 0..sv.len() {
                    let ch = sv.get(i);
                    let is_na = ch.as_ref().sexp() == na_sexp;
                    if !is_na && (!ch.is_ascii() || ch.enc() == Encoding::Bytes) {
                        return Ok(Some(out));
                    }
                    if (target_is_na && is_na) || (!target_is_na && !is_na && ch.bytes() == target_bytes) {
                        hit = true;
                    }
                }
                cur = c.cdr().as_cons();
            }
            hit
        } else {
            return Ok(Some(out));
        }
    };

    cx.build(out, |cx| Ok(cx.alloc_copy(&[Lgl(if found { 1 } else { 0 })])?.finish().into()))?;
    cx.set_visible(true);
    crate::eval::bc_tick(cx)?;
    Ok(None)
}

/// Fast path for `base::stop("literal")` when an exiting `"error"` handler is
/// already on `R_HandlerStack` before any calling handler (so skipping `stop`'s
/// own closure frame is unobservable).
// R: base/R/stop.R:stop
fn try_base_stop<'s>(cx: &mut Cx, call: Root<'_>, out: Out<'s>) -> RResult<Option<Out<'s>>> {
    // When NLS is active, `base::stop` resolves the caller's package domain
    // via `.makeMessage()` / `gettext()`; bypass the literal shortcut so
    // package translations are honored.
    if cx.nls_active() {
        return Ok(Some(out));
    }
    let msg: Vec<u8> = {
        let Some(a1) = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()) else {
            return Ok(Some(out));
        };
        if a1.cdr().as_cons().is_some() || a1.tag().as_sym().is_some() {
            return Ok(Some(out));
        }
        let arg = a1.car();
        if arg.sexptype() != STRSXP || arg.is_object() {
            return Ok(Some(out));
        }
        let sv = arg.as_vector::<Char<'_>>().unwrap();
        if sv.len() != 1 {
            return Ok(Some(out));
        }
        let ch = sv.get(0);
        if ch.as_ref().sexp() == cx.na_string().as_ref().sexp() || !ch.is_ascii() || ch.enc() == Encoding::Bytes {
            return Ok(Some(out));
        }
        // Require an exiting handler for `"error"` or `"simpleError"` or `"condition"`
        // before any calling handler on `R_HandlerStack`, AND verify its target context
        // is reachable before a TOPLEVEL barrier (otherwise `find_context` errors with
        // "no function to return from" and reports `stop(...)`'s own frame as the call).
        let mut h = cx.handler_stack().as_cons();
        let mut target = None;
        while let Some(cell) = h {
            let entry = cell.car();
            // SAFETY: handler stack entries are live 5-element VECSXP; gp() != 0 means calling handler.
            if unsafe { entry.sexp().gp() } != 0 {
                return Ok(Some(out));
            }
            if let Some(ev) = entry.as_vector::<Ref<'_>>()
                && ev.len() >= 4
                && let Some(cls) = ev.get(0).as_char()
            {
                let b = cls.bytes();
                if b == b"error" || b == b"simpleError" || b == b"condition" {
                    let mask = if ev.get(2).sexp() == cx.unbound().sexp() { ctxt::CCODE } else { ctxt::FUNCTION };
                    target = Some((mask, ev.get(3).sexp()));
                    break;
                }
            }
            h = cell.cdr().as_cons();
        }
        let Some((mask, target_env)) = target else {
            return Ok(Some(out));
        };
        let mut c = Some(cx.global_context());
        let mut reachable = false;
        while let Some(r) = c {
            if r.callflag() == ctxt::TOPLEVEL {
                break;
            }
            if r.callflag() & mask != 0 && r.cloenv().sexp() == target_env {
                reachable = true;
                break;
            }
            c = r.next();
        }
        if !reachable {
            return Ok(Some(out));
        }
        ch.bytes().to_vec()
    };

    // Match `conditions::find_call(cx)` from inside `stop`'s frame: since we did
    // not push `stop`'s frame, start at `cx.global_context()` itself.
    cx.scope(|cx, s| {
        let mut c = Some(cx.global_context());
        let mut found = cx.nil();
        while let Some(r) = c {
            if r.callflag() == ctxt::TOPLEVEL {
                break;
            }
            if r.callflag() & ctxt::FUNCTION != 0 {
                found = r.call();
                break;
            }
            c = r.next();
        }
        let c_call = s.root(cx, found);
        let c_opt = (c_call.bind(cx).sexptype() != NILSXP).then_some(c_call);
        Err(cx.error_call_bytes(c_opt, &msg))
    })
}

/// Validate a plain non-object length-1 non-NA ASCII non-empty character vector
/// and return its byte slice.
#[inline]
fn plain_ascii_name<'g>(cx: &'g Cx, v: Ref<'g>) -> Option<&'g [u8]> {
    if v.is_object() {
        return None;
    }
    let sv = v.as_vector::<Char<'_>>()?;
    if sv.len() != 1 {
        return None;
    }
    let ch = sv.get(0);
    if ch.as_ref().sexp() == cx.na_string().as_ref().sexp() || !ch.is_ascii() || ch.enc() == Encoding::Bytes {
        return None;
    }
    let b = ch.bytes();
    (!b.is_empty()).then_some(b)
}

/// Extract a non-NA scalar logical (`TRUE`/`FALSE`) without coercion warnings.
#[inline]
fn plain_bool(v: Ref<'_>) -> Option<bool> {
    if v.is_object() {
        return None;
    }
    let lv = v.as_vector::<Lgl>()?;
    if lv.len() != 1 {
        return None;
    }
    match lv.get(0).0 {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// Check that `mode` argument is plain `"any"`.
#[inline]
fn is_mode_any(cx: &Cx, v: Ref<'_>) -> bool {
    plain_ascii_name(cx, v) == Some(b"any")
}

/// Fast path for `base::get(x, pos = -1L, envir = ..., mode = "any", inherits = TRUE)`
/// when `x` is a non-empty ASCII length-1 string, `envir` (or 2nd positional `pos`
/// when already an `ENVSXP`) is a plain non-object environment, `mode == "any"`,
/// and the binding is found without running R code (`#1223`).
// R: base/R/get.R:get
fn try_base_get<'s>(
    cx: &mut Cx,
    call: Root<'_>,
    src: Source,
    arglist: Option<Root<'_>>,
    rho: Root<'_>,
    caller: Option<&Act>,
    out: Out<'s>,
) -> RResult<Option<Out<'s>>> {
    if cx.has_frame_event_hook() {
        return Ok(Some(out));
    }
    let (found, extra_ticks) = {
        let codes = call_codes(src, caller);
        let list_head = match src {
            Source::List => arglist.and_then(|a| a.bind(cx).as_cons()),
            Source::Site(..) => call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()),
            Source::Generic(_) => return Ok(Some(out)),
        };
        let mut x_val: Option<Ref<'_>> = None;
        let mut env_val: Option<Ref<'_>> = None;
        let mut env_from_pos = false;
        let mut eval_ticks = 0usize;
        let mut bc_ticks = 0usize;
        let mut inherits_val: Option<bool> = None;
        let mut mode_seen = false;
        let mut pos_idx = 0usize;
        let mut arg_idx = 0usize;
        let mut cur = list_head;
        while let Some(cell) = cur {
            let raw = cell.car();
            let (et, bt) = arg_force_ticks(cx, codes, src, arg_idx, raw);
            eval_ticks += et;
            bc_ticks += bt;
            let Some(val) = (match src {
                Source::List => peek_value(cx, raw),
                Source::Site(..) => read_simple_arg(cx, raw, rho.bind(cx)),
                Source::Generic(_) => None,
            }) else {
                return Ok(Some(out));
            };
            match cell.tag().as_sym() {
                Some(t) => match t.name(cx).bytes() {
                    b"x" if x_val.is_none() => x_val = Some(val),
                    b"envir" if env_val.is_none() => env_val = Some(val),
                    b"pos" if env_val.is_none() => {
                        env_val = Some(val);
                        env_from_pos = true;
                    }
                    b"mode" if !mode_seen => {
                        if !is_mode_any(cx, val) {
                            return Ok(Some(out));
                        }
                        mode_seen = true;
                    }
                    b"inherits" if inherits_val.is_none() => {
                        let Some(b) = plain_bool(val) else {
                            return Ok(Some(out));
                        };
                        inherits_val = Some(b);
                    }
                    _ => return Ok(Some(out)),
                },
                None => {
                    match pos_idx {
                        0 if x_val.is_none() => x_val = Some(val),
                        1 if env_val.is_none() => {
                            env_val = Some(val);
                            env_from_pos = true;
                        }
                        _ => return Ok(Some(out)),
                    }
                    pos_idx += 1;
                }
            }
            arg_idx += 1;
            cur = cell.cdr().as_cons();
        }
        let Some(xv) = x_val else {
            return Ok(Some(out));
        };
        let Some(name) = plain_ascii_name(cx, xv) else {
            return Ok(Some(out));
        };
        let multi_arg = env_val.is_some() || inherits_val.is_some() || mode_seen;
        let env_ref = match env_val {
            Some(ev) => {
                if ev.sexptype() != ENVSXP || ev.is_object() {
                    return Ok(Some(out));
                }
                ev
            }
            None => rho.bind(cx),
        };
        let View::Env(env) = env_ref.view() else {
            return Ok(Some(out));
        };
        let Some(sym) = cx.find_symbol(name) else {
            return Ok(Some(out));
        };
        let inherits = inherits_val.unwrap_or(true);
        let lookup = if inherits { cx.var_binding(sym, env) } else { cx.frame_binding(env, sym) };
        let val = match lookup {
            Lookup::Bound(b) => match b.get(cx) {
                BindingValue::Value(v)
                    if v.sexptype() != PROMSXP
                        && v.sexp() != cx.missing_arg().sexp()
                        && v.sexp() != cx.unbound().sexp() =>
                {
                    Some(v)
                }
                _ => None,
            },
            Lookup::Special | Lookup::Unbound => None,
        };
        let Some(v) = val else {
            return Ok(Some(out));
        };
        let extra = if multi_arg {
            (
                eval_ticks + usize::from(env_from_pos) + usize::from(!mode_seen) + usize::from(inherits_val.is_none()),
                bc_ticks,
            )
        } else {
            (0, 0)
        };
        (v.sexp(), extra)
    };
    // SAFETY: `found` is a live object bound in the target environment (no GC occurred).
    out.set(cx, unsafe { Ref::from_sexp(found, cx) });
    cx.set_visible(true);
    intrinsic_ticks(cx, extra_ticks.0, extra_ticks.1)?;
    Ok(None)
}

/// Stack-inline buffer for `match.arg` constant choices (zero heap allocation
/// for up to 16 choices, falling back to a `Vec` only for larger choice lists).
enum ChoiceBuf {
    Inline { buf: [robigo_heap::Sexp; 16], len: usize },
    Heap(Vec<robigo_heap::Sexp>),
}

impl ChoiceBuf {
    #[inline]
    fn new() -> Self {
        Self::Inline { buf: [robigo_heap::Sexp::NULL; 16], len: 0 }
    }

    #[inline]
    fn push(&mut self, s: robigo_heap::Sexp) {
        match self {
            Self::Inline { buf, len } if *len < 16 => {
                buf[*len] = s;
                *len += 1;
            }
            Self::Inline { buf, len } => {
                let mut v = Vec::with_capacity(32);
                v.extend_from_slice(&buf[..*len]);
                v.push(s);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.push(s),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    #[inline]
    fn as_slice(&self) -> &[robigo_heap::Sexp] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }
}

/// Cached immortal `SYMSXP` for `"c"` (avoids hashing `"c"` on every `match.arg`).
#[inline]
fn cached_c_sym(cx: &Cx) -> Option<robigo_heap::Sexp> {
    let cell = &prims::state(cx).intrinsics.c_sym;
    if let Some(s) = cell.get() {
        return Some(s);
    }
    let s = cx.find_symbol(b"c")?.as_ref().sexp();
    cell.set(Some(s));
    Some(s)
}

/// Extract a list of ASCII `CHARSXP` handles from a plain string literal or a
/// guarded `base::c("s1", "s2", ...)` default expression (no R code executed).
fn extract_const_choices(cx: &Cx, expr: Ref<'_>, rho: Ref<'_>) -> Option<ChoiceBuf> {
    let na_str = cx.na_string().as_ref().sexp();
    if expr.sexptype() == STRSXP && !expr.is_object() && !has_attrib(expr) {
        let sv = expr.as_vector::<Char<'_>>()?;
        if sv.is_empty() {
            return None;
        }
        let mut out = ChoiceBuf::new();
        for i in 0..sv.len() {
            let ch = sv.get(i);
            let s = ch.as_ref().sexp();
            if s != na_str && (!ch.is_ascii() || ch.enc() == Encoding::Bytes) {
                return None;
            }
            out.push(s);
        }
        return Some(out);
    }
    let call = expr.as_cons()?;
    if expr.sexptype() != LANGSXP {
        return None;
    }
    let head_sym = call.car().as_sym()?;
    let c_sexp = cached_c_sym(cx)?;
    if head_sym.as_ref().sexp() != c_sexp {
        return None;
    }
    // Verify `c` resolves to base `c` in `rho` (and is not shadowed locally).
    let base_c = peek_value(cx, cx.symvalue(head_sym))?;
    // SAFETY: `head_sym` is an immortal `SYMSXP` and `rho` is a live `ENVSXP`.
    let resolved_c = unsafe { cx.fun_lookup_raw(c_sexp, rho.sexp()) }?;
    if resolved_c != base_c.sexp() {
        return None;
    }
    let mut out = ChoiceBuf::new();
    let mut cur = call.cdr().as_cons();
    while let Some(cell) = cur {
        if cell.tag().sexptype() != NILSXP {
            return None;
        }
        let item = cell.car();
        if item.sexptype() != STRSXP || item.is_object() || has_attrib(item) {
            return None;
        }
        let sv = item.as_vector::<Char<'_>>()?;
        if sv.len() != 1 {
            return None;
        }
        let ch = sv.get(0);
        let s = ch.as_ref().sexp();
        if s != na_str && (!ch.is_ascii() || ch.enc() == Encoding::Bytes) {
            return None;
        }
        out.push(s);
        cur = cell.cdr().as_cons();
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Exact ASCII `pmatch(needle, choices, nomatch = 0L, duplicates.ok = TRUE)`
/// for a single non-NA length-1 string `needle`. Returns `Some(idx)` for a
/// unique match, or `None` for no match / ambiguous prefix (so R's `match.arg`
/// produces the verbatim error message).
fn ascii_pmatch_one(cx: &Cx, needle: &[u8], choices: &[robigo_heap::Sexp]) -> Option<usize> {
    let na_str = cx.na_string().as_ref().sexp();
    let mut partial: Option<usize> = None;
    let mut partial_count = 0usize;
    for (i, &cs) in choices.iter().enumerate() {
        if cs == na_str {
            continue;
        }
        // SAFETY: `cs` is a live `CHARSXP` from `choices`.
        let ch = unsafe { Ref::from_sexp(cs, cx) }.as_char()?;
        let bytes = ch.bytes();
        if bytes == needle {
            return Some(i);
        }
        if bytes.starts_with(needle) {
            partial = Some(i);
            partial_count += 1;
        }
    }
    if partial_count == 1 { partial } else { None }
}

/// Guarded fast path for `base::match.arg(arg)` and `base::match.arg(arg, choices)`
/// (`#1299`, R: `base/R/match.R:41`).
///
/// Runs only when `base` is locked, untraced/undebugged, and `choices` is a
/// plain ASCII character vector (or caller formal default `c("a", "b", ...)`).
/// Ambiguous/missing/error/complex cases fall back to R's `match.arg` with zero
/// replayed side effects.
fn try_base_match_arg<'s>(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, out: Out<'s>) -> RResult<Option<Out<'s>>> {
    let seen = &prims::state(cx).intrinsics.match_arg_seen;
    if !seen.get() {
        seen.set(true);
        return Ok(Some(out));
    }
    let chosen_char: robigo_heap::Sexp = {
        let Some(a1) = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()) else {
            return Ok(Some(out));
        };
        if let Some(t1) = a1.tag().as_sym()
            && t1.name(cx).bytes() != b"arg"
        {
            return Ok(Some(out));
        }
        let a2 = a1.cdr().as_cons();
        if a2.is_some_and(|c| c.cdr().as_cons().is_some()) {
            // 3+ args (`several.ok` etc.): fall back to R `match.arg`.
            return Ok(Some(out));
        }

        let na_str = cx.na_string().as_ref().sexp();
        let rho_r = rho.bind(cx);

        if let Some(a2_cell) = a2 {
            // 2-arg form: `match.arg(arg, choices)`
            if let Some(t2) = a2_cell.tag().as_sym()
                && t2.name(cx).bytes() != b"choices"
            {
                return Ok(Some(out));
            }
            let Some(arg_val) = read_simple_arg(cx, a1.car(), rho_r) else {
                return Ok(Some(out));
            };
            let Some(choices) = extract_const_choices(cx, a2_cell.car(), rho_r).or_else(|| {
                let cv = read_simple_arg(cx, a2_cell.car(), rho_r)?;
                extract_const_choices(cx, cv, rho_r)
            }) else {
                return Ok(Some(out));
            };
            let Some(ch) = match_arg_select(cx, arg_val, choices.as_slice(), na_str) else {
                return Ok(Some(out));
            };
            ch
        } else {
            // 1-arg form: `match.arg(sym)` (omitted `choices`, inspected from caller's formals).
            let Some(arg_sym) = a1.car().as_sym() else {
                return Ok(Some(out));
            };
            if arg_sym == cx.sym(RSym::Dots) {
                return Ok(Some(out));
            }
            // Locate caller's `ctxt::FUNCTION` whose `cloenv == rho`.
            let mut c = Some(cx.global_context());
            let mut caller_fun = None;
            while let Some(r) = c {
                if r.callflag() == ctxt::TOPLEVEL {
                    break;
                }
                if r.callflag() & ctxt::FUNCTION != 0 {
                    if r.cloenv().sexp() == rho_r.sexp() {
                        caller_fun = Some(r.callfun());
                    }
                    break;
                }
                c = r.next();
            }
            let Some(cfun) = caller_fun else {
                return Ok(Some(out));
            };
            if cfun.sexptype() != CLOSXP {
                return Ok(Some(out));
            }
            // Find `arg_sym` in `cfun`'s formals pairlist.
            let mut default_expr = None;
            // SAFETY: `cfun.sexp().car()` is the live formals pairlist of `cfun`.
            let mut f = unsafe { Ref::from_sexp(cfun.sexp().car(), cx) }.as_cons();
            while let Some(cell) = f {
                if cell.tag().sexp() == arg_sym.as_ref().sexp() {
                    default_expr = Some(cell.car());
                    break;
                }
                f = cell.cdr().as_cons();
            }
            let Some(def_e) = default_expr else {
                return Ok(Some(out));
            };
            let Some(choices) = extract_const_choices(cx, def_e, rho_r) else {
                return Ok(Some(out));
            };
            let View::Env(rho_env) = rho_r.view() else {
                return Ok(Some(out));
            };
            let Lookup::Bound(binding) = cx.frame_binding(rho_env, arg_sym) else {
                return Ok(Some(out));
            };
            if binding.is_active(cx) {
                return Ok(Some(out));
            }
            // Fast path A: formal was omitted (`MISSING == 2`), bound to its pure
            // constant default `choices` -> `identical(arg, choices)` is TRUE -> `choices[0]`!
            if binding.missing(cx) == 2 {
                // Ensure `c` cannot be shadowed inside `rho`'s own frame later.
                let c_local = cached_c_sym(cx)
                    // SAFETY: `cs` is the cached immortal `SYMSXP` for `"c"`.
                    .and_then(|cs| unsafe { Ref::from_sexp(cs, cx) }.as_sym())
                    .is_some_and(|cs| !matches!(cx.frame_binding(rho_env, cs), Lookup::Unbound));
                if c_local {
                    return Ok(Some(out));
                }
                choices.as_slice()[0]
            } else {
                // Formal was supplied explicitly: read its value purely without running R code.
                let arg_sexp = match binding.get(cx) {
                    BindingValue::Value(v) => match peek_value(cx, v) {
                        Some(pv) => pv.sexp(),
                        None => return Ok(Some(out)),
                    },
                    BindingValue::Deferred => {
                        // SAFETY: `arg_sym` is immortal, `rho_r` is live.
                        match unsafe { intrinsic_early_symbol(cx, arg_sym.as_ref().sexp(), rho_r.sexp()) } {
                            Some(sl) => match sl.as_object() {
                                Some(o) => o,
                                None => return Ok(Some(out)),
                            },
                            None => return Ok(Some(out)),
                        }
                    }
                    BindingValue::Active(_) => return Ok(Some(out)),
                };
                // SAFETY: `arg_sexp` is a live object of this isolate.
                let arg_val = unsafe { Ref::from_sexp(arg_sexp, cx) };
                let Some(ch) = match_arg_select(cx, arg_val, choices.as_slice(), na_str) else {
                    return Ok(Some(out));
                };
                ch
            }
        }
    };

    // Allocate the 1-element `STRSXP` holding `chosen_char` (zero string copying!).
    cx.scope(|cx, s| {
        // SAFETY: `chosen_char` is a live `CHARSXP` in `cx`'s isolate (rooted before alloc).
        let ch_root = s.root(cx, unsafe { Ref::from_sexp(chosen_char, cx) });
        cx.build(out, |cx| {
            let ch = ch_root.bind(cx).as_char().expect("CHARSXP");
            let mut v = cx.alloc_vector::<Char<'_>>(1)?;
            v.set(0, ch);
            Ok(v.finish().into())
        })
    })?;
    cx.set_visible(true);
    crate::eval::bc_tick(cx)?;
    Ok(None)
}

fn match_arg_select(
    cx: &Cx,
    arg_val: Ref<'_>,
    choices: &[robigo_heap::Sexp],
    na_str: robigo_heap::Sexp,
) -> Option<robigo_heap::Sexp> {
    if arg_val.sexptype() == NILSXP {
        return Some(choices[0]);
    }
    if arg_val.is_object() || arg_val.sexptype() != STRSXP {
        return None;
    }
    let sv = arg_val.as_vector::<Char<'_>>()?;
    if !has_attrib(arg_val)
        && sv.len() == choices.len()
        && (0..sv.len()).all(|i| sv.get(i).as_ref().sexp() == choices[i])
    {
        return Some(choices[0]);
    }
    if sv.len() != 1 {
        return None;
    }
    let ch = sv.get(0);
    if ch.as_ref().sexp() == na_str || !ch.is_ascii() || ch.enc() == Encoding::Bytes {
        return None;
    }
    let idx = ascii_pmatch_one(cx, ch.bytes(), choices)?;
    Some(choices[idx])
}

/// Local cold symbol-slot lookup mirroring `crate::early::symbol` without
/// adding call sites to `early::symbol` / `early::read` (preserving LLVM's
/// `LastCallToStaticBonus` inlining into `early::value`).
///
/// # Safety
/// `sym` must be an immortal `SYMSXP` and `rho` a live environment of `cx`.
#[cold]
unsafe fn intrinsic_early_symbol(
    cx: &Cx,
    sym: robigo_heap::Sexp,
    rho: robigo_heap::Sexp,
) -> Option<robigo_rtcore::Slot> {
    // SAFETY: caller guarantees `sym` and `rho` are live.
    unsafe {
        if sym.gp() & robigo_rtcore::DDVAL != 0 {
            return None;
        }
        let v = match cx.var_lookup_raw(sym, rho) {
            robigo_rtcore::RawBinding::Value(v) => v,
            robigo_rtcore::RawBinding::Forced(v) => return Some(robigo_rtcore::Slot::object(v)),
            robigo_rtcore::RawBinding::Scalar(x) => {
                return Some(match x {
                    robigo_rtcore::Scalar::Real(r) => robigo_rtcore::Slot::real(r),
                    robigo_rtcore::Scalar::Int(i) => robigo_rtcore::Slot::int(i),
                    robigo_rtcore::Scalar::Lgl(l) => robigo_rtcore::Slot::logical(l.0),
                });
            }
            _ => return None,
        };
        let v = if v.typ() == PROMSXP {
            let pv = v.car();
            if pv == cx.unbound().sexp() || v.promise_tag() != 0 {
                return None;
            }
            pv
        } else {
            if v == cx.missing_arg().sexp() || v == cx.unbound().sexp() || v.typ() == DOTSXP {
                return None;
            }
            v
        };
        Some(robigo_rtcore::Slot::object(v))
    }
}

/// Pure, allocation-free lookup of a symbol in `rho` (including slot frames
/// and enclosing environments) returning its live `Ref` iff it is a plain
/// non-object already-evaluated value (never forcing arbitrary R code).
fn lookup_plain_value<'g>(cx: &'g Cx, sym_sexp: robigo_heap::Sexp, rho: Ref<'g>) -> Option<Ref<'g>> {
    // SAFETY: `sym_sexp` is immortal, `rho` is live.
    if let Some(sl) = unsafe { intrinsic_early_symbol(cx, sym_sexp, rho.sexp()) } {
        if let Some(o) = sl.as_object() {
            // SAFETY: live object of this isolate.
            let r = unsafe { Ref::from_sexp(o, cx) };
            return (!r.is_object()).then_some(r);
        }
        return None;
    }
    // SAFETY: `sym_sexp` is immortal, `rho` is live.
    match unsafe { cx.var_lookup_raw(sym_sexp, rho.sexp()) } {
        robigo_rtcore::RawBinding::Value(v) => {
            // SAFETY: live object of this isolate.
            let r = unsafe { Ref::from_sexp(v, cx) };
            let pv = peek_value(cx, r)?;
            (!pv.is_object()).then_some(pv)
        }
        _ => None,
    }
}

/// Check that `sym` resolves in `rho` to its locked base-namespace binding
/// (works with or without the `jit` feature enabled).
#[inline]
fn intrinsic_base_guard_ok(cx: &Cx, sym: robigo_heap::Sexp, rho: robigo_heap::Sexp) -> bool {
    // SAFETY: `sym` is an immortal `SYMSXP` and `rho` is a live `ENVSXP`.
    let Some(resolved) = (unsafe { cx.fun_lookup_raw(sym, rho) }) else {
        return false;
    };
    // SAFETY: `sym` is an immortal `SYMSXP`.
    let Some(sref) = (unsafe { Ref::from_sexp(sym, cx) }).as_sym() else {
        return false;
    };
    let bv = cx.symvalue(sref);
    bv.sexp() == resolved
}

/// Pure numeric scalar extraction (real/int/logical, non-object, non-NA) for
/// `stopifnot` fast-path predicates.
fn pure_scalar_num(cx: &Cx, expr: Ref<'_>, rho: Ref<'_>) -> Option<f64> {
    // SAFETY: `expr` and `rho` are live.
    if expr.sexptype() == REALSXP && !expr.is_object() {
        let v = expr.as_vector::<f64>()?;
        if v.len() == 1 {
            let d = v.get(0);
            return (!d.is_nan()).then_some(d);
        }
    } else if expr.sexptype() == INTSXP && !expr.is_object() {
        let v = expr.as_vector::<i32>()?;
        if v.len() == 1 {
            let i = v.get(0);
            return (i != i32::MIN).then_some(i as f64);
        }
    } else if expr.sexptype() == SYMSXP {
        // SAFETY: `expr` is immortal symbol, `rho` is live.
        if let Some(sl) = unsafe { intrinsic_early_symbol(cx, expr.sexp(), rho.sexp()) } {
            if let Some(d) = sl.as_real() {
                return (!d.is_nan()).then_some(d);
            }
            if let Some(i) = sl.as_int() {
                return (i != i32::MIN).then_some(i as f64);
            }
        }
        let v = lookup_plain_value(cx, expr.sexp(), rho)?;
        return pure_scalar_num(cx, v, rho);
    } else if expr.sexptype() == LANGSXP {
        let c = expr.as_cons()?;
        let head = c.car().as_sym()?;
        if head.name(cx).bytes() == b"length" {
            let a1 = c.cdr().as_cons()?;
            if a1.tag().sexptype() != NILSXP || a1.cdr().as_cons().is_some() {
                return None;
            }
            if !intrinsic_base_guard_ok(cx, head.as_ref().sexp(), rho.sexp()) {
                return None;
            }
            let target = a1.car();
            if target.sexptype() == SYMSXP {
                // SAFETY: `target` is immortal symbol, `rho` is live.
                if let Some(sl) = unsafe { intrinsic_early_symbol(cx, target.sexp(), rho.sexp()) }
                    && sl.as_object().is_none()
                    && sl.tag() != robigo_rtcore::Tag::Empty
                {
                    return Some(1.0);
                }
                let v = lookup_plain_value(cx, target.sexp(), rho)?;
                return Some(robigo_rtbuiltins::coerce::xlength(v) as f64);
            }
        }
    }
    None
}

/// Evaluate a guaranteed-pure `stopifnot(...)` predicate without allocations or
/// side effects. Returns `Some(true)` iff the predicate definitely evaluates to
/// all-`TRUE` plain logical; returns `None` on ANY false/NA/object/shadowed/
/// unrecognized expression so R's `base::stopifnot` runs cleanly from scratch.
fn eval_stopifnot_pure_true(cx: &Cx, expr: Ref<'_>, rho: Ref<'_>) -> Option<bool> {
    if expr.sexptype() == LGLSXP && !expr.is_object() {
        let lv = expr.as_vector::<Lgl>()?;
        return (0..lv.len()).all(|i| lv.get(i).0 == 1).then_some(true);
    }
    if expr.sexptype() == SYMSXP {
        let v = lookup_plain_value(cx, expr.sexp(), rho)?;
        if v.sexptype() == LGLSXP {
            let lv = v.as_vector::<Lgl>()?;
            return (0..lv.len()).all(|i| lv.get(i).0 == 1).then_some(true);
        }
        return None;
    }
    let call = expr.as_cons()?;
    if expr.sexptype() != LANGSXP {
        return None;
    }
    let head = call.car().as_sym()?;
    let hname = head.name(cx).bytes();
    if !intrinsic_base_guard_ok(cx, head.as_ref().sexp(), rho.sexp()) {
        return None;
    }
    let a1 = call.cdr().as_cons()?;
    if a1.tag().sexptype() != NILSXP {
        return None;
    }
    let a2 = a1.cdr().as_cons();

    // 1-arg base predicates: `is.numeric(x)`, `is.double(x)`, `is.integer(x)`,
    // `is.logical(x)`, `is.character(x)`, `is.null(x)`, `is.finite(x)`, `!pred`.
    if a2.is_none() {
        let arg = a1.car();
        if hname == b"!" {
            if let Some(sub) = arg.as_cons()
                && arg.sexptype() == LANGSXP
                && let Some(sh) = sub.car().as_sym()
                && intrinsic_base_guard_ok(cx, sh.as_ref().sexp(), rho.sexp())
                && let Some(sa1) = sub.cdr().as_cons()
                && sa1.tag().sexptype() == NILSXP
                && sa1.cdr().as_cons().is_none()
            {
                let sn = sh.name(cx).bytes();
                if sn == b"is.null" && sa1.car().sexptype() == SYMSXP {
                    let v = lookup_plain_value(cx, sa1.car().sexp(), rho)?;
                    return (v.sexptype() != NILSXP).then_some(true);
                }
                if (sn == b"is.na" || sn == b"anyNA") && sa1.car().sexptype() == SYMSXP {
                    let d = pure_scalar_num(cx, sa1.car(), rho)?;
                    return (!d.is_nan()).then_some(true);
                }
            }
            return None;
        }
        if arg.sexptype() != SYMSXP {
            return None;
        }
        // Check unboxed scalar slot fast path first (e.g. `x <- 1.5` in slot frame!).
        // SAFETY: `arg` is immortal symbol, `rho` is live.
        if let Some(sl) = unsafe { intrinsic_early_symbol(cx, arg.sexp(), rho.sexp()) }
            && sl.as_object().is_none()
        {
            return match (hname, sl.tag()) {
                (b"is.numeric", robigo_rtcore::Tag::Real | robigo_rtcore::Tag::Int) => Some(true),
                (b"is.double", robigo_rtcore::Tag::Real) => Some(true),
                (b"is.integer", robigo_rtcore::Tag::Int) => Some(true),
                (b"is.logical", robigo_rtcore::Tag::Logical) => Some(true),
                (b"is.finite", robigo_rtcore::Tag::Real) => sl.as_real().is_some_and(f64::is_finite).then_some(true),
                (b"is.finite", robigo_rtcore::Tag::Int) => sl.as_int().is_some_and(|i| i != i32::MIN).then_some(true),
                _ => None,
            };
        }
        let v = lookup_plain_value(cx, arg.sexp(), rho)?;
        let st = v.sexptype();
        return match hname {
            b"is.numeric" => matches!(st, REALSXP | INTSXP).then_some(true),
            b"is.double" => (st == REALSXP).then_some(true),
            b"is.integer" => (st == INTSXP).then_some(true),
            b"is.logical" => (st == LGLSXP).then_some(true),
            b"is.character" => (st == STRSXP).then_some(true),
            b"is.null" => (st == NILSXP).then_some(true),
            b"is.finite" => {
                let d = pure_scalar_num(cx, v, rho)?;
                d.is_finite().then_some(true)
            }
            _ => None,
        };
    }

    // 2-arg base scalar comparisons: `==`, `!=`, `<`, `<=`, `>`, `>=`
    // (covers `length(x) == 1`, `x > 0`, `n >= 1L`, etc.).
    let a2_cell = a2?;
    if a2_cell.tag().sexptype() != NILSXP || a2_cell.cdr().as_cons().is_some() {
        return None;
    }
    if matches!(hname, b"==" | b"!=" | b"<" | b"<=" | b">" | b">=") {
        let l = pure_scalar_num(cx, a1.car(), rho)?;
        let r = pure_scalar_num(cx, a2_cell.car(), rho)?;
        let ok = match hname {
            b"==" => l == r,
            b"!=" => l != r,
            b"<" => l < r,
            b"<=" => l <= r,
            b">" => l > r,
            b">=" => l >= r,
            _ => false,
        };
        return ok.then_some(true);
    }
    None
}

/// Guarded fast path for `base::stopifnot(...)` (`#1299`, R: `base/R/stop.R:33`).
///
/// Evaluates pure, non-object predicates directly without allocating promises,
/// frames, or helper closures; any false/NA/error/side-effecting/unrecognized
/// argument falls straight through to R's `base::stopifnot` with zero side
/// effects ever replayed.
fn try_base_stopifnot<'s>(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, out: Out<'s>) -> RResult<Option<Out<'s>>> {
    let all_true = {
        let Some(first) = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()) else {
            // `stopifnot()` with 0 args -> invisible(NULL).
            cx.set_visible(false);
            out.set(cx, cx.nil());
            crate::eval::bc_tick(cx)?;
            return Ok(None);
        };
        let rho_r = rho.bind(cx);
        let dots = cx.sym(RSym::Dots).as_ref().sexp();
        let mut cur = Some(first);
        let mut count = 0usize;
        let mut ok = true;
        while let Some(cell) = cur {
            count += 1;
            if count > 8 {
                ok = false;
                break;
            }
            if let Some(tag) = cell.tag().as_sym() {
                let tb = tag.name(cx).bytes();
                if b"exprs".starts_with(tb) || b"exprObject".starts_with(tb) || b"local".starts_with(tb) {
                    ok = false;
                    break;
                }
            }
            let expr = cell.car();
            if expr.sexp() == dots || eval_stopifnot_pure_true(cx, expr, rho_r) != Some(true) {
                ok = false;
                break;
            }
            cur = cell.cdr().as_cons();
        }
        ok
    };
    if all_true {
        cx.set_visible(false);
        out.set(cx, cx.nil());
        crate::eval::bc_tick(cx)?;
        return Ok(None);
    }
    Ok(Some(out))
}

#[derive(Clone, Copy)]
enum SeqScalar {
    Real(f64),
    Int(i32),
    Lgl(i32),
}

impl SeqScalar {
    fn is_logint(self) -> bool {
        matches!(self, SeqScalar::Int(_) | SeqScalar::Lgl(_))
    }

    fn as_f64(self) -> f64 {
        match self {
            SeqScalar::Real(d) => d,
            SeqScalar::Int(i) | SeqScalar::Lgl(i) => i as f64,
        }
    }

    fn as_i32(self) -> i32 {
        match self {
            SeqScalar::Int(i) | SeqScalar::Lgl(i) => i,
            SeqScalar::Real(d) => d as i32,
        }
    }
}

fn read_seq_scalar(cx: &Cx, raw: Ref<'_>, rho: Ref<'_>) -> Option<SeqScalar> {
    if raw.sexptype() == SYMSXP {
        // SAFETY: `raw` is immortal symbol, `rho` is live.
        if let Some(sl) = unsafe { intrinsic_early_symbol(cx, raw.sexp(), rho.sexp()) }
            && sl.as_object().is_none()
        {
            if let Some(d) = sl.as_real() {
                return d.is_finite().then_some(SeqScalar::Real(d));
            }
            if let Some(i) = sl.as_int() {
                return (i != i32::MIN).then_some(match sl.tag() {
                    robigo_rtcore::Tag::Logical => SeqScalar::Lgl(i),
                    _ => SeqScalar::Int(i),
                });
            }
        }
    }
    let v = read_simple_arg(cx, raw, rho)?;
    if v.is_object() {
        return None;
    }
    match v.sexptype() {
        REALSXP => {
            let s = v.as_vector::<f64>()?;
            if s.len() != 1 {
                return None;
            }
            let d = s.get(0);
            d.is_finite().then_some(SeqScalar::Real(d))
        }
        INTSXP => {
            let s = v.as_vector::<i32>()?;
            if s.len() != 1 {
                return None;
            }
            let i = s.get(0);
            (i != i32::MIN).then_some(SeqScalar::Int(i))
        }
        LGLSXP => {
            let s = v.as_vector::<Lgl>()?;
            if s.len() != 1 {
                return None;
            }
            let i = s.get(0).0;
            (i != i32::MIN).then_some(SeqScalar::Lgl(i))
        }
        _ => None,
    }
}

enum SeqPlan {
    ReturnReal(f64),
    ReturnInt(i32),
    ReturnLgl(i32),
    EmptyInt,
    IntStep { start: i32, step: i32, len: usize },
    RealStep { start: f64, step: f64, to: f64, len: usize },
    RealLenOut { from: f64, to: f64, len: usize },
}

/// Guarded fast path for `base::seq(...)` and `base::seq.default(...)`
/// (`#1299`, R: `base/R/seq.R:19-170`).
///
/// Handles plain non-object numeric/integer/logical scalar calls (`seq(from, to, by)`,
/// `seq(from, to)`, `seq(n)`, `seq(length.out = n)`, `seq(from, to, length.out = n)`),
/// preserving exact GNU R 4.6.2 fuzz (`1e-10`), `100 * .Machine$double.eps`,
/// overshoot clamping (`pmin`/`pmax`), and integer vs double promotion.
/// Falls back cleanly to R on any S3 override, classed object, character arg,
/// non-finite value, warning, or error.
fn try_base_seq<'s>(
    cx: &mut Cx,
    call: Root<'_>,
    rho: Root<'_>,
    is_generic: bool,
    out: Out<'s>,
) -> RResult<Option<Out<'s>>> {
    let plan: SeqPlan = {
        let Some(first) = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()) else {
            return Ok(Some(out));
        };
        let rho_r = rho.bind(cx);
        let dots = cx.sym(RSym::Dots).as_ref().sexp();
        let mut from_arg: Option<SeqScalar> = None;
        let mut to_arg: Option<SeqScalar> = None;
        let mut by_arg: Option<SeqScalar> = None;
        let mut len_out_arg: Option<SeqScalar> = None;
        let mut pos_args: [Option<SeqScalar>; 4] = [None; 4];
        let mut npos = 0usize;
        let mut nargs = 0usize;

        let mut cur = Some(first);
        while let Some(cell) = cur {
            nargs += 1;
            let raw = cell.car();
            if raw.sexp() == dots || raw.sexp() == cx.missing_arg().sexp() {
                return Ok(Some(out));
            }
            let Some(sc) = read_seq_scalar(cx, raw, rho_r) else {
                return Ok(Some(out));
            };
            if let Some(tag) = cell.tag().as_sym() {
                match tag.name(cx).bytes() {
                    b"from" if from_arg.is_none() => from_arg = Some(sc),
                    b"to" if to_arg.is_none() => to_arg = Some(sc),
                    b"by" if by_arg.is_none() => by_arg = Some(sc),
                    b"length.out" | b"length" if len_out_arg.is_none() => len_out_arg = Some(sc),
                    _ => return Ok(Some(out)),
                }
            } else {
                if npos >= 4 {
                    return Ok(Some(out));
                }
                pos_args[npos] = Some(sc);
                npos += 1;
            }
            cur = cell.cdr().as_cons();
        }
        for v in pos_args.into_iter().take(npos).flatten() {
            if from_arg.is_none() {
                from_arg = Some(v);
            } else if to_arg.is_none() {
                to_arg = Some(v);
            } else if by_arg.is_none() {
                by_arg = Some(v);
            } else if len_out_arg.is_none() {
                len_out_arg = Some(v);
            } else {
                return Ok(Some(out));
            }
        }

        // Case 1: single arg `seq(from)` (`nargs == 1L && !missing(from)`): `1L:from`.
        if nargs == 1
            && let Some(fr) = from_arg
        {
            if matches!(fr, SeqScalar::Lgl(_)) {
                // `mode(TRUE) == "logical" != "numeric"` -> `1L:1L`
                SeqPlan::IntStep { start: 1, step: 1, len: 1 }
            } else {
                let d = fr.as_f64();
                if (1.0..=65_536.0).contains(&d) && d == d.trunc() {
                    let n = d as i32;
                    SeqPlan::IntStep { start: 1, step: 1, len: n as usize }
                } else {
                    return Ok(Some(out));
                }
            }
        } else if let Some(lo) = len_out_arg {
            // `length.out` path (R: seq.R:45-160).
            if by_arg.is_some() {
                return Ok(Some(out));
            }
            let lf = if lo.is_logint() { lo.as_f64() } else { lo.as_f64().ceil() };
            if !lf.is_finite() || lf < 0.0 || lf > i32::MAX as f64 {
                return Ok(Some(out));
            }
            let len = lf as usize;
            if nargs == 1 {
                if len == 0 {
                    SeqPlan::EmptyInt
                } else if len > 65_536 {
                    return Ok(Some(out));
                } else {
                    SeqPlan::IntStep { start: 1, step: 1, len }
                }
            } else if let (Some(fr), Some(to)) = (from_arg, to_arg) {
                // R: seq.R:117: `if (length.out > 2L) ... else as.vector(c(from, to))[seq_len(length.out)]`
                // For `length.out <= 2` with integer/logical `from` & `to`, R returns integer/logical
                // even when `length.out` is double (e.g. `seq(1L, 3L, length.out = 2)` -> integer).
                if len <= 2 {
                    return Ok(Some(out));
                }
                let f = fr.as_f64();
                let t = to.as_f64();
                let del = t - f;
                if !del.is_finite() || f == t || (fr.is_logint() && to.is_logint() && lo.is_logint()) {
                    return Ok(Some(out));
                }
                SeqPlan::RealLenOut { from: f, to: t, len }
            } else {
                return Ok(Some(out));
            }
        } else if let Some(by) = by_arg {
            // `from`, `to`, `by` path (`seq(1, 10, by = 2)`! R: seq.R:59-97).
            let fr = from_arg.unwrap_or(SeqScalar::Real(1.0));
            let to = to_arg.unwrap_or(SeqScalar::Real(1.0));
            let mut is_int = fr.is_logint() && to.is_logint();
            let f = fr.as_f64();
            let t = to.as_f64();
            let del = t - f;
            if del == 0.0 && t == 0.0 {
                match to {
                    SeqScalar::Real(d) => SeqPlan::ReturnReal(d),
                    SeqScalar::Int(i) => SeqPlan::ReturnInt(i),
                    SeqScalar::Lgl(l) => SeqPlan::ReturnLgl(l),
                }
            } else {
                if !by.is_logint() {
                    is_int = false;
                }
                if !del.is_finite() {
                    return Ok(Some(out));
                }
                let b = by.as_f64();
                let n = del / b;
                if !n.is_finite() || n < 0.0 || n > i32::MAX as f64 {
                    return Ok(Some(out));
                }
                if del.abs() / t.abs().max(f.abs()) < 100.0 * f64::EPSILON {
                    match fr {
                        SeqScalar::Real(d) => SeqPlan::ReturnReal(d),
                        SeqScalar::Int(i) => SeqPlan::ReturnInt(i),
                        SeqScalar::Lgl(l) => SeqPlan::ReturnLgl(l),
                    }
                } else if is_int {
                    let ni = n as usize;
                    let start = fr.as_i32();
                    let step = by.as_i32();
                    if (ni as i64)
                        .checked_mul(step as i64)
                        .and_then(|d| (start as i64).checked_add(d))
                        .is_none_or(|e| e < (i32::MIN as i64 + 1) || e > i32::MAX as i64)
                    {
                        return Ok(Some(out));
                    }
                    SeqPlan::IntStep { start, step, len: ni + 1 }
                } else {
                    let ni = (n + 1e-10) as usize;
                    SeqPlan::RealStep { start: f, step: b, to: t, len: ni + 1 }
                }
            }
        } else {
            // `seq(from, to)` without `by` or `length.out`: `from:to`.
            let fr = from_arg.unwrap_or(SeqScalar::Real(1.0));
            let to = to_arg.unwrap_or(SeqScalar::Real(1.0));
            let f = fr.as_f64();
            let t = to.as_f64();
            if f.fract() == 0.0
                && t.fract() == 0.0
                && f >= (i32::MIN + 1) as f64
                && f <= i32::MAX as f64
                && t >= (i32::MIN + 1) as f64
                && t <= i32::MAX as f64
            {
                let fi = f as i32;
                let ti = t as i32;
                let step = if ti >= fi { 1 } else { -1 };
                let len = (ti as i64 - fi as i64).unsigned_abs() as usize + 1;
                if len > 65_536 {
                    return Ok(Some(out));
                }
                SeqPlan::IntStep { start: fi, step, len }
            } else {
                return Ok(Some(out));
            }
        }
    };

    if is_generic && !seq_s3_clean_in(cx, rho.bind(cx)) {
        return Ok(Some(out));
    }

    match plan {
        SeqPlan::ReturnReal(d) => cx.build(out, |cx| Ok(cx.alloc_copy(&[d])?.finish().into()))?,
        SeqPlan::ReturnInt(i) => cx.build(out, |cx| Ok(cx.alloc_copy(&[i])?.finish().into()))?,
        SeqPlan::ReturnLgl(l) => cx.build(out, |cx| Ok(cx.alloc_copy(&[Lgl(l)])?.finish().into()))?,
        SeqPlan::EmptyInt => cx.build(out, |cx| Ok(cx.alloc_vector::<i32>(0)?.finish().into()))?,
        SeqPlan::IntStep { start, step, len } => cx.build(out, |cx| {
            let mut v = cx.alloc_vector::<i32>(len)?;
            let s = v.as_mut_slice();
            let mut cur = start;
            for slot in s.iter_mut() {
                *slot = cur;
                cur = cur.wrapping_add(step);
            }
            Ok(v.finish().into())
        })?,
        SeqPlan::RealStep { start, step, to, len } => cx.build(out, |cx| {
            let mut v = cx.alloc_vector::<f64>(len)?;
            let s = v.as_mut_slice();
            if step > 0.0 {
                for (k, slot) in s.iter_mut().enumerate() {
                    let x = start + (k as f64) * step;
                    *slot = if x < to { x } else { to };
                }
            } else {
                for (k, slot) in s.iter_mut().enumerate() {
                    let x = start + (k as f64) * step;
                    *slot = if x > to { x } else { to };
                }
            }
            Ok(v.finish().into())
        })?,
        SeqPlan::RealLenOut { from, to, len } => cx.build(out, |cx| {
            let mut v = cx.alloc_vector::<f64>(len)?;
            let s = v.as_mut_slice();
            let step = (to - from) / ((len - 1) as f64);
            s[0] = from;
            for (k, slot) in s.iter_mut().enumerate().take(len - 1).skip(1) {
                *slot = from + (k as f64) * step;
            }
            s[len - 1] = to;
            Ok(v.finish().into())
        })?,
    }
    cx.set_visible(true);
    crate::eval::bc_tick(cx)?;
    Ok(None)
}

/// Read the caller's `CallCodes` vector (`Op::CallCodes`) when present, so
/// base intrinsics account for the exact `early_force_bc` ticks a translated
/// R bytecode caller's `BCODESXP` promises would have executed.
#[inline]
fn call_codes(src: Source, caller: Option<&Act>) -> robigo_heap::Sexp {
    match (src, caller) {
        (Source::Site(_, k), Some(a)) if k != 0 => {
            // SAFETY: `a` is the active caller frame whose `R_CODE` register
            // holds a rooted code object and `k` is a pool index from `CallCodes`.
            unsafe { crate::code::View::of(a.obj(crate::ir::R_CODE)).k(k) }
        }
        _ => robigo_heap::Sexp::NULL,
    }
}

/// Exact `(eval_ticks, bc_ticks)` that forcing argument `raw` at `arg_idx`
/// would perform via `early::early_force` in the un-intrinsified base closure:
/// - `BCODESXP` promise (`CallCodes` entry or unforced `PROMSXP` holding
///   `BCODESXP`): `(1, 1)` (`early_force_bc`),
/// - `SYMSXP` arg at `Source::Site`: `(1, 0)` (`early_force_ast(..., false)`),
/// - literal or already-forced promise: `(0, 0)`.
#[inline]
fn arg_force_ticks(cx: &Cx, codes: robigo_heap::Sexp, src: Source, arg_idx: usize, raw: Ref<'_>) -> (usize, usize) {
    match src {
        Source::Site(..) => {
            if raw.sexptype() == SYMSXP {
                // SAFETY: `codes` is either `Sexp::NULL` or a live VECSXP from `call_codes`.
                if !unsafe { crate::args::arg_code(codes, arg_idx) }.is_null() { (1, 1) } else { (1, 0) }
            } else {
                (0, 0)
            }
        }
        Source::List => {
            let unbound = cx.unbound().sexp();
            let mut cur = raw;
            let mut eval_t = 0usize;
            let mut bc_t = 0usize;
            for _ in 0..8 {
                let View::Promise(p) = cur.view() else {
                    break;
                };
                if p.value().sexp() != unbound {
                    break;
                }
                let code = p.code();
                if code.sexptype() == BCODESXP {
                    eval_t += 1;
                    bc_t += 1;
                    let inner = robigo_rtbuiltins::bytecode::expr(cx, code);
                    if inner.sexptype() == PROMSXP {
                        cur = inner;
                        continue;
                    }
                    break;
                }
                eval_t += 1;
                if code.sexptype() == PROMSXP {
                    cur = code;
                    continue;
                }
                break;
            }
            (eval_t, bc_t)
        }
        Source::Generic(_) => (0, 0),
    }
}

/// Account for the exact `bc_evalcount` / `evalcount` ticks that the
/// un-intrinsified base closure and its `early::early_force` argument thunks
/// would have executed.
#[inline]
fn intrinsic_ticks(cx: &mut Cx, eval_ticks: usize, bc_ticks: usize) -> RResult<()> {
    crate::eval::bc_tick(cx)?;
    for _ in 0..eval_ticks {
        crate::eval::tick(cx)?;
    }
    for _ in 0..bc_ticks {
        crate::eval::bc_tick(cx)?;
    }
    Ok(())
}

/// Fast path for `base::exists(x, where = -1, envir = ..., mode = "any", inherits = TRUE)`
/// when `frame` is omitted, `mode == "any"`, `x` is a plain ASCII length-1 string,
/// and `envir` (or `where` when an `ENVSXP`) is a plain non-object environment (`#1223`).
// R: base/R/get.R:exists
fn try_base_exists<'s>(
    cx: &mut Cx,
    call: Root<'_>,
    src: Source,
    arglist: Option<Root<'_>>,
    rho: Root<'_>,
    caller: Option<&Act>,
    out: Out<'s>,
) -> RResult<Option<Out<'s>>> {
    if cx.has_frame_event_hook() {
        return Ok(Some(out));
    }
    let (exists_res, extra_ticks) = {
        let codes = call_codes(src, caller);
        let list_head = match src {
            Source::List => arglist.and_then(|a| a.bind(cx).as_cons()),
            Source::Site(..) => call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()),
            Source::Generic(_) => return Ok(Some(out)),
        };
        let mut x_val: Option<Ref<'_>> = None;
        let mut env_val: Option<Ref<'_>> = None;
        let mut env_from_pos = false;
        let mut eval_ticks = 0usize;
        let mut bc_ticks = 0usize;
        let mut inherits_val: Option<bool> = None;
        let mut mode_seen = false;
        let mut pos_idx = 0usize;
        let mut arg_idx = 0usize;
        let mut cur = list_head;
        while let Some(cell) = cur {
            let raw = cell.car();
            let (et, bt) = arg_force_ticks(cx, codes, src, arg_idx, raw);
            eval_ticks += et;
            bc_ticks += bt;
            let Some(val) = (match src {
                Source::List => peek_value(cx, raw),
                Source::Site(..) => read_simple_arg(cx, raw, rho.bind(cx)),
                Source::Generic(_) => None,
            }) else {
                return Ok(Some(out));
            };
            match cell.tag().as_sym() {
                Some(t) => match t.name(cx).bytes() {
                    b"x" if x_val.is_none() => x_val = Some(val),
                    b"envir" if env_val.is_none() => env_val = Some(val),
                    b"where" if env_val.is_none() => {
                        env_val = Some(val);
                        env_from_pos = true;
                    }
                    b"mode" if !mode_seen => {
                        if !is_mode_any(cx, val) {
                            return Ok(Some(out));
                        }
                        mode_seen = true;
                    }
                    b"inherits" if inherits_val.is_none() => {
                        let Some(b) = plain_bool(val) else {
                            return Ok(Some(out));
                        };
                        inherits_val = Some(b);
                    }
                    _ => return Ok(Some(out)),
                },
                None => {
                    match pos_idx {
                        0 if x_val.is_none() => x_val = Some(val),
                        1 if env_val.is_none() => {
                            env_val = Some(val);
                            env_from_pos = true;
                        }
                        _ => return Ok(Some(out)),
                    }
                    pos_idx += 1;
                }
            }
            arg_idx += 1;
            cur = cell.cdr().as_cons();
        }
        let Some(xv) = x_val else {
            return Ok(Some(out));
        };
        let Some(name) = plain_ascii_name(cx, xv) else {
            return Ok(Some(out));
        };
        let Some(ev) = env_val else {
            return Ok(Some(out));
        };
        if ev.sexptype() != ENVSXP || ev.is_object() {
            return Ok(Some(out));
        }
        let View::Env(env) = ev.view() else {
            return Ok(Some(out));
        };
        let extra = (
            eval_ticks + usize::from(env_from_pos) + usize::from(!mode_seen) + usize::from(inherits_val.is_none()),
            bc_ticks,
        );
        let Some(sym) = cx.find_symbol(name) else {
            // Uninterned symbol cannot exist in any plain environment chain.
            // (If `inherits`, verify no user-database `is_object()` env sits on the chain.)
            if inherits_val.unwrap_or(true) {
                let mut cur_e = env;
                let empty = cx.empty_env().sexp();
                while cur_e.as_ref().sexp() != empty {
                    if cur_e.as_ref().is_object() {
                        return Ok(Some(out));
                    }
                    let View::Env(next) = cur_e.enclos().view() else {
                        break;
                    };
                    cur_e = next;
                }
            }
            return {
                cx.build_scalar(out, Lgl(0))?;
                cx.set_visible(true);
                intrinsic_ticks(cx, extra.0, extra.1)?;
                Ok(None)
            };
        };
        let inherits = inherits_val.unwrap_or(true);
        let lookup = if inherits { cx.var_binding(sym, env) } else { cx.frame_binding(env, sym) };
        let res = match lookup {
            Lookup::Unbound => false,
            Lookup::Bound(b) => match b.get(cx) {
                BindingValue::Value(v) if v.sexp() != cx.missing_arg().sexp() && v.sexp() != cx.unbound().sexp() => {
                    true
                }
                BindingValue::Active(_) => true,
                _ => return Ok(Some(out)),
            },
            Lookup::Special => return Ok(Some(out)),
        };
        (res, extra)
    };
    cx.build_scalar(out, Lgl(i32::from(exists_res)))?;
    cx.set_visible(true);
    intrinsic_ticks(cx, extra_ticks.0, extra_ticks.1)?;
    Ok(None)
}

/// Fast path for `base::get0(x, envir = ..., mode = "any", inherits = TRUE)`
/// (`#1223`).
// R: base/R/get.R:get0
fn try_base_get0<'s>(
    cx: &mut Cx,
    call: Root<'_>,
    src: Source,
    arglist: Option<Root<'_>>,
    rho: Root<'_>,
    caller: Option<&Act>,
    out: Out<'s>,
) -> RResult<Option<Out<'s>>> {
    if cx.has_frame_event_hook() {
        return Ok(Some(out));
    }
    let (found, extra_ticks) = {
        let codes = call_codes(src, caller);
        let list_head = match src {
            Source::List => arglist.and_then(|a| a.bind(cx).as_cons()),
            Source::Site(..) => call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()),
            Source::Generic(_) => return Ok(Some(out)),
        };
        let mut x_val: Option<Ref<'_>> = None;
        let mut env_val: Option<Ref<'_>> = None;
        let mut eval_ticks = 0usize;
        let mut bc_ticks = 0usize;
        let mut inherits_val: Option<bool> = None;
        let mut mode_seen = false;
        let mut pos_idx = 0usize;
        let mut arg_idx = 0usize;
        let mut cur = list_head;
        while let Some(cell) = cur {
            let raw = cell.car();
            let (et, bt) = arg_force_ticks(cx, codes, src, arg_idx, raw);
            eval_ticks += et;
            bc_ticks += bt;
            let Some(val) = (match src {
                Source::List => peek_value(cx, raw),
                Source::Site(..) => read_simple_arg(cx, raw, rho.bind(cx)),
                Source::Generic(_) => None,
            }) else {
                return Ok(Some(out));
            };
            match cell.tag().as_sym() {
                Some(t) => match t.name(cx).bytes() {
                    b"x" if x_val.is_none() => x_val = Some(val),
                    b"envir" if env_val.is_none() => env_val = Some(val),
                    b"mode" if !mode_seen => {
                        if !is_mode_any(cx, val) {
                            return Ok(Some(out));
                        }
                        mode_seen = true;
                    }
                    b"inherits" if inherits_val.is_none() => {
                        let Some(b) = plain_bool(val) else {
                            return Ok(Some(out));
                        };
                        inherits_val = Some(b);
                    }
                    _ => return Ok(Some(out)),
                },
                None => {
                    match pos_idx {
                        0 if x_val.is_none() => x_val = Some(val),
                        1 if env_val.is_none() => env_val = Some(val),
                        _ => return Ok(Some(out)),
                    }
                    pos_idx += 1;
                }
            }
            arg_idx += 1;
            cur = cell.cdr().as_cons();
        }
        let Some(xv) = x_val else {
            return Ok(Some(out));
        };
        let Some(name) = plain_ascii_name(cx, xv) else {
            return Ok(Some(out));
        };
        let Some(ev) = env_val else {
            return Ok(Some(out));
        };
        if ev.sexptype() != ENVSXP || ev.is_object() {
            return Ok(Some(out));
        }
        let View::Env(env) = ev.view() else {
            return Ok(Some(out));
        };
        let inherits = inherits_val.unwrap_or(true);
        let fallback_sexp = cx.nil().sexp();
        let res = match cx.find_symbol(name) {
            None => {
                if inherits {
                    let mut cur_e = env;
                    let empty = cx.empty_env().sexp();
                    while cur_e.as_ref().sexp() != empty {
                        if cur_e.as_ref().is_object() {
                            return Ok(Some(out));
                        }
                        let View::Env(next) = cur_e.enclos().view() else {
                            break;
                        };
                        cur_e = next;
                    }
                }
                fallback_sexp
            }
            Some(sym) => {
                let lookup = if inherits { cx.var_binding(sym, env) } else { cx.frame_binding(env, sym) };
                match lookup {
                    Lookup::Unbound => fallback_sexp,
                    Lookup::Bound(b) => match b.get(cx) {
                        BindingValue::Value(v)
                            if v.sexptype() != PROMSXP
                                && v.sexp() != cx.missing_arg().sexp()
                                && v.sexp() != cx.unbound().sexp() =>
                        {
                            v.sexp()
                        }
                        _ => return Ok(Some(out)),
                    },
                    Lookup::Special => return Ok(Some(out)),
                }
            }
        };
        (res, (eval_ticks + usize::from(!mode_seen) + usize::from(inherits_val.is_none()), bc_ticks))
    };
    // SAFETY: `found` is a live object (no GC occurred).
    out.set(cx, unsafe { Ref::from_sexp(found, cx) });
    cx.set_visible(true);
    intrinsic_ticks(cx, extra_ticks.0, extra_ticks.1)?;
    Ok(None)
}

/// Fast path for `base::assign(x, value, envir = e, inherits = FALSE)` when
/// `e` is a plain non-object unlocked environment and the binding is writable
/// (`#1223`).
// R: base/R/assign.R:assign
fn try_base_assign<'s>(
    cx: &mut Cx,
    call: Root<'_>,
    src: Source,
    rho: Root<'_>,
    caller: Option<&Act>,
    out: Out<'s>,
) -> RResult<Option<Out<'s>>> {
    if cx.has_frame_event_hook() {
        return Ok(Some(out));
    }
    let (name_bytes, val_sexp, env_sexp, extra_ticks) = {
        let codes = call_codes(src, caller);
        let Some(list_head) = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()) else {
            return Ok(Some(out));
        };
        let mut x_val: Option<Ref<'_>> = None;
        let mut value_val: Option<Ref<'_>> = None;
        let mut env_val: Option<Ref<'_>> = None;
        let mut env_from_pos = false;
        let mut eval_ticks = 0usize;
        let mut bc_ticks = 0usize;
        let mut inherits_seen = false;
        let mut immediate_seen = false;
        let mut pos_idx = 0usize;
        let mut arg_idx = 0usize;
        let mut cur = Some(list_head);
        while let Some(cell) = cur {
            let raw = cell.car();
            let Some(val) = read_simple_arg(cx, raw, rho.bind(cx)) else {
                return Ok(Some(out));
            };
            let mut is_immediate = false;
            match cell.tag().as_sym() {
                Some(t) => match t.name(cx).bytes() {
                    b"x" if x_val.is_none() => x_val = Some(val),
                    b"value" if value_val.is_none() => value_val = Some(val),
                    b"envir" if env_val.is_none() => env_val = Some(val),
                    b"pos" if env_val.is_none() => {
                        env_val = Some(val);
                        env_from_pos = true;
                    }
                    b"inherits" if !inherits_seen => {
                        if plain_bool(val) != Some(false) {
                            return Ok(Some(out));
                        }
                        inherits_seen = true;
                    }
                    b"immediate" if !immediate_seen => {
                        if plain_bool(val).is_none() {
                            return Ok(Some(out));
                        }
                        immediate_seen = true;
                        is_immediate = true;
                    }
                    _ => return Ok(Some(out)),
                },
                None => {
                    match pos_idx {
                        0 if x_val.is_none() => x_val = Some(val),
                        1 if value_val.is_none() => value_val = Some(val),
                        2 if env_val.is_none() => {
                            env_val = Some(val);
                            env_from_pos = true;
                        }
                        _ => return Ok(Some(out)),
                    }
                    pos_idx += 1;
                }
            }
            if !is_immediate {
                let (et, bt) = arg_force_ticks(cx, codes, src, arg_idx, raw);
                eval_ticks += et;
                bc_ticks += bt;
            }
            arg_idx += 1;
            cur = cell.cdr().as_cons();
        }
        let (Some(xv), Some(vv)) = (x_val, value_val) else {
            return Ok(Some(out));
        };
        let Some(name) = plain_ascii_name(cx, xv) else {
            return Ok(Some(out));
        };
        let Some(env_ref) = env_val else {
            return Ok(Some(out));
        };
        if env_ref.sexptype() != ENVSXP || env_ref.is_object() {
            return Ok(Some(out));
        }
        let es = env_ref.sexp();
        if es == cx.empty_env().sexp() || es == cx.base_env().sexp() || es == cx.base_namespace().sexp() {
            return Ok(Some(out));
        }
        let View::Env(env) = env_ref.view() else {
            return Ok(Some(out));
        };
        // SAFETY: `es` is a live plain ENVSXP.
        let env_locked = unsafe { es.gp() & robigo_heap::gp::env::FRAME_LOCK != 0 };
        if let Some(sym) = cx.find_symbol(name) {
            match cx.frame_binding(env, sym) {
                Lookup::Bound(b) => {
                    if b.is_locked(cx) || b.is_active(cx) {
                        return Ok(Some(out));
                    }
                    if let Some(cell) = b.cell(cx)
                        // SAFETY: `cell` is a live binding cell in `env`.
                        && unsafe { cell.sexp().gp() } & robigo_heap::gp::cell::ASSIGNMENT_PENDING != 0
                    {
                        return Ok(Some(out));
                    }
                }
                Lookup::Unbound => {
                    if env_locked {
                        return Ok(Some(out));
                    }
                }
                Lookup::Special => return Ok(Some(out)),
            }
        } else if env_locked {
            return Ok(Some(out));
        }
        (name.to_vec(), vv.sexp(), es, (eval_ticks + usize::from(env_from_pos) + usize::from(!inherits_seen), bc_ticks))
    };
    cx.scope(|cx, s| {
        // SAFETY: `val_sexp` and `env_sexp` are live before any allocation.
        let val_r = s.root(cx, unsafe { Ref::from_sexp(val_sexp, cx) });
        // SAFETY: `env_sexp` is live before any allocation.
        let env_r = s.root(cx, unsafe { Ref::from_sexp(env_sexp, cx) });
        let sym_r = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(&name_bytes)?.into())))?;
        cx.define_var(sym_r, val_r, env_r)?;
        out.set(cx, val_r.bind(cx));
        Ok(())
    })?;
    cx.set_visible(false);
    intrinsic_ticks(cx, extra_ticks.0, extra_ticks.1)?;
    Ok(None)
}
