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
use robigo_heap::extra;
use robigo_heap::types::*;
use robigo_rtcore::{BindingValue, Char, Cx, Encoding, Global, Lgl, Lookup, Out, RResult, RSym, Ref, Root, View, ctxt};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;

/// Cached handles for the 5 base-namespace closures handled by this module,
/// keyed by `Cx::search_epoch()`. Zero work at startup; avoids repeated symbol
/// lookups and `environment_is_locked` checks on unrelated base closures
/// (e.g. `unlist`, `unique`).
pub(crate) struct Cache {
    epoch: Cell<u64>,
    base_locked: Cell<bool>,
    /// `[rank, structure, %in%, stop, get]` (each may be a `CLOSXP` or its
    /// lazy-load `PROMSXP` whose forced `prvalue` is the `CLOSXP`).
    slots: RefCell<[Option<Global>; 5]>,
}

const NAMES: [&[u8]; 5] = [b"rank", b"structure", b"%in%", b"stop", b"get"];

impl Cache {
    pub(crate) fn new() -> Self {
        Self {
            epoch: Cell::new(u64::MAX),
            base_locked: Cell::new(false),
            slots: RefCell::new([None, None, None, None, None]),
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

/// Look up `name` in `env`'s own frame without running R code or filtering
/// closures/environments (unlike `cenv::binding_value`).
fn frame_binding_val<'g>(cx: &'g Cx, env: Ref<'g>, name: &[u8]) -> Option<Ref<'g>> {
    let sym = cx.find_symbol(name)?;
    let e = crate::dispatch::env_ref(env)?;
    match cx.frame_binding(e, sym) {
        Lookup::Bound(b) => match b.get(cx) {
            BindingValue::Value(v) => peek_value(cx, v),
            _ => None,
        },
        _ => None,
    }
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
        0 => try_base_rank(cx, call, src, arglist, rho, out),
        1 if matches!(src, Source::Site(..)) => try_base_structure(cx, call, rho, out),
        2 if matches!(src, Source::Site(..)) => try_base_in(cx, call, rho, out),
        3 if matches!(src, Source::Site(..)) => try_base_stop(cx, call, out),
        4 if matches!(src, Source::Site(..)) => try_base_get(cx, call, rho, out),
        _ => Ok(Some(out)),
    }
}

#[cold]
#[inline(never)]
fn refresh_cache(cx: &mut Cx) -> RResult<()> {
    let locked = cx.scope(|cx, s| {
        let b = s.root(cx, cx.base_namespace());
        cx.environment_is_locked(b)
    })?;
    let next = if locked {
        let mut arr = [None, None, None, None, None];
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
        [None, None, None, None, None]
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

/// Read a simple argument expression (literal scalar or local binding in `rho`)
/// without running R code.
fn read_simple_arg<'g>(cx: &'g Cx, raw: Ref<'g>, rho: Ref<'g>) -> Option<Ref<'g>> {
    match raw.sexptype() {
        STRSXP | LGLSXP | INTSXP | REALSXP => Some(raw),
        SYMSXP => {
            let sym = raw.as_sym()?;
            if sym == cx.sym(RSym::Dots) {
                return None;
            }
            frame_binding_val(cx, rho, sym.name(cx).bytes())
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
        if x.is_object() || has_attrib(x) {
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
        if v.is_object() || has_attrib(v) {
            return Ok(Some(out));
        }
        if cls.is_object() || has_attrib(cls) {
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

/// Fast path for `base::get(x)` (1-arg form: `pos = -1L, mode = "any", inherits = TRUE`)
/// when `x` is a non-empty, non-NA length-1 character vector and the binding is
/// found without running R code (no active binding, no unforced promise).
// R: base/R/get.R:get
fn try_base_get<'s>(cx: &mut Cx, call: Root<'_>, rho: Root<'_>, out: Out<'s>) -> RResult<Option<Out<'s>>> {
    let found = {
        let Some(a1) = call.bind(cx).as_cons().and_then(|c| c.cdr().as_cons()) else {
            return Ok(Some(out));
        };
        if a1.cdr().as_cons().is_some() {
            return Ok(Some(out));
        }
        if let Some(t1) = a1.tag().as_sym()
            && t1.name(cx).bytes() != b"x"
        {
            return Ok(Some(out));
        }
        let Some(xv) = read_simple_arg(cx, a1.car(), rho.bind(cx)) else {
            return Ok(Some(out));
        };
        if xv.is_object() {
            return Ok(Some(out));
        }
        let Some(sv) = xv.as_vector::<Char<'_>>() else {
            return Ok(Some(out));
        };
        if sv.len() != 1 {
            return Ok(Some(out));
        }
        let ch = sv.get(0);
        if ch.as_ref().sexp() == cx.na_string().as_ref().sexp() || !ch.is_ascii() || ch.enc() == Encoding::Bytes {
            return Ok(Some(out));
        }
        let name = ch.bytes();
        if name.is_empty() {
            return Ok(Some(out));
        }
        let Some(sym) = cx.find_symbol(name) else {
            return Ok(Some(out));
        };
        let Some(env) = crate::dispatch::env_ref(rho.bind(cx)) else {
            return Ok(Some(out));
        };
        let val = match cx.var_binding(sym, env) {
            Lookup::Bound(b) => match b.get(cx) {
                BindingValue::Value(v) => peek_value(cx, v),
                _ => None,
            },
            Lookup::Special | Lookup::Unbound => None,
        };
        let Some(v) = val else {
            return Ok(Some(out));
        };
        v.sexp()
    };
    // SAFETY: `found` is a live object bound in `rho`'s search chain (no GC occurred).
    out.set(cx, unsafe { Ref::from_sexp(found, cx) });
    cx.set_visible(true);
    Ok(None)
}
