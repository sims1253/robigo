//! identical.c: `.Internal(identical(x, y, ...))` and
//! `R_compute_identical`, which `unique.c` uses to compare list elements.
//!
//! The comparison only reads (GNU R's allocations, a duplicate of a
//! closure to drop its `srcref` and the expansion of compact row names,
//! are avoided: robigo-rt keeps no srcrefs, and compact row names are
//! compared as the sequences they stand for).
use crate::attrib::{Attr, attrs};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Lgl, Out, RResult, Ref, Root, View};

pub const IDENT_NUM_AS_BITS: u32 = 1;
pub const IDENT_NA_AS_BITS: u32 = 2;
pub const IDENT_ATTR_BY_ORDER: u32 = 4;
pub const IDENT_USE_BYTECODE: u32 = 8;
pub const IDENT_USE_CLOENV: u32 = 16;
pub const IDENT_USE_SRCREF: u32 = 32;
pub const IDENT_EXTPTR_AS_REF: u32 = 64;
/// The flag bits GNU R's `R_compute_identical` honors; other bits arriving
/// through the C API (e.g. a negative `flags`) are ignored, as in GNU R.
const IDENT_KNOWN_FLAGS: u32 = 0x7f;
/// Internal bit for `R_body_no_src`: strip `srcref`, `srcfile`, `wholeSrcref`
/// on the immediate closure body object only (not passed to recursive calls).
const IDENT_STRIP_BODY_SRC: u32 = 1 << 31;

/// Attributes kept when comparing a value of type `t`: `identical.c` drops
/// `"srcref"` on `CLOSXP` when srcrefs are ignored, and `R_body_no_src`
/// additionally drops `"srcref"`, `"srcfile"`, `"wholeSrcref"` on closure bodies.
#[inline]
fn keep_src_attrs(t: u8, ignore_srcref: bool, strip_body_src: bool, name: &[u8]) -> bool {
    if ignore_srcref && t == CLOSXP && name == b"srcref" {
        return false;
    }
    !(strip_body_src && matches!(name, b"srcref" | b"srcfile" | b"wholeSrcref"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotYet(pub &'static str);

/// `Seql(a, b)`: the same CHARSXP, or (not both cached with the same known
/// encoding) the same text after translation to UTF-8; `bytes` strings
/// compare as bytes only with each other. `NA_STRING` equals only itself:
/// GNU R's is cached, so the pointer test tells it from a string `"NA"`.
// R: memory.c:Seql
pub fn seql(cx: &Cx, a: Char<'_>, b: Char<'_>) -> bool {
    if a == b {
        return true;
    }
    let na = cx.na_string();
    a != na && b != na && crate::text::seql(crate::coerce::text(a), crate::coerce::text(b), cx.locale())
}

// R: identical.c:neWithNaN
fn ne_with_nan(x: f64, y: f64, num_eq: bool, single_na: bool) -> bool {
    if single_na {
        if robigo_text::is_na(x) {
            return !robigo_text::is_na(y);
        }
        if robigo_text::is_na(y) {
            return true;
        }
        if x.is_nan() {
            return !y.is_nan();
        }
    }
    if num_eq {
        if single_na || (!x.is_nan() && !y.is_nan()) {
            return x != y;
        }
        return x.to_bits() != y.to_bits();
    }
    x.to_bits() != y.to_bits()
}

enum RowNames<'g> {
    Seq(usize),
    Value(Ref<'g>),
}

fn row_names(v: Ref<'_>) -> RowNames<'_> {
    if v.sexptype() == INTSXP
        && !v.is_altrep()
        && let Some(xs) = v.as_ints()
        && xs.len() == 2
        && xs[0] == i32::MIN
    {
        return RowNames::Seq(xs[1].unsigned_abs() as usize);
    }
    RowNames::Value(v)
}

fn row_names_identical(cx: &Cx, x: Ref<'_>, y: Ref<'_>, flags: u32) -> Result<bool, NotYet> {
    let is_seq = |v: Ref<'_>, n: usize| {
        if v.sexptype() != INTSXP || crate::attrib::has_attrib(v) {
            return false;
        }
        if v.is_compact_seq() {
            let (len, n1, inc) = v.compact_info();
            return len == n && (n == 0 || (n1 == 1.0 && (n == 1 || inc == 1.0)));
        }
        v.as_vector::<i32>().is_some_and(|v| {
            v.len() == n
                && match v.dataptr_or_null() {
                    Some(xs) => xs.iter().enumerate().all(|(i, &x)| x == i as i32 + 1),
                    None => (0..n).all(|i| v.get(i) == i as i32 + 1),
                }
        })
    };
    match (row_names(x), row_names(y)) {
        (RowNames::Seq(a), RowNames::Seq(b)) => Ok(a == b),
        (RowNames::Seq(a), RowNames::Value(v)) | (RowNames::Value(v), RowNames::Seq(a)) => Ok(is_seq(v, a)),
        (RowNames::Value(a), RowNames::Value(b)) => compute_identical(cx, a, b, flags),
    }
}

// R: identical.c:R_compute_identical
pub fn compute_identical(cx: &Cx, x: Ref<'_>, y: Ref<'_>, flags: u32) -> Result<bool, NotYet> {
    compute_identical_inner(cx, x, y, flags & IDENT_KNOWN_FLAGS)
}

fn compute_identical_inner(cx: &Cx, x: Ref<'_>, y: Ref<'_>, flags: u32) -> Result<bool, NotYet> {
    if x == y {
        return Ok(true);
    }
    let t = x.sexptype();
    if t != y.sexptype() || x.is_object() != y.is_object() || x.is_s4() != y.is_s4() {
        return Ok(false);
    }
    if t == CHARSXP {
        return Ok(seql(cx, x.as_char().unwrap(), y.as_char().unwrap()));
    }
    let strip_body_src = flags & IDENT_STRIP_BODY_SRC != 0;
    let flags = flags & IDENT_KNOWN_FLAGS;
    let attr_as_set = flags & IDENT_ATTR_BY_ORDER == 0;
    let ignore_srcref = flags & IDENT_USE_SRCREF == 0;
    let keep = |a: &Attr<'_>| keep_src_attrs(t, ignore_srcref, strip_body_src, a.tag.name_bytes());
    let ax: Vec<Attr<'_>> = attrs(x).filter(keep).collect();
    let ay: Vec<Attr<'_>> = attrs(y).filter(keep).collect();
    if !ax.is_empty() || !ay.is_empty() {
        if ax.is_empty() || ay.is_empty() {
            return Ok(false);
        }
        if !attr_as_set {
            if ax.len() != ay.len() {
                // the walk in order stops at the shorter list
                let n = ax.len().min(ay.len());
                for k in 0..n {
                    if !attr_pair(cx, x, y, &ax[k], &ay[k], flags)? {
                        return Ok(false);
                    }
                }
                return Ok(false);
            }
            for (a, b) in ax.iter().zip(&ay) {
                if !attr_pair(cx, x, y, a, b, flags)? {
                    return Ok(false);
                }
            }
        } else {
            if ax.len() != ay.len() {
                return Ok(false);
            }
            for a in &ax {
                let tx = a.tag.name_bytes();
                let Some(b) = ay.iter().find(|b| b.tag.name_bytes() == tx) else { return Ok(false) };
                let same = if tx == b"row.names" {
                    row_names_identical(cx, a.value, b.value, flags)?
                } else {
                    compute_identical(cx, a.value, b.value, flags)?
                };
                if !same {
                    return Ok(false);
                }
            }
        }
    }
    let num_eq = flags & IDENT_NUM_AS_BITS == 0;
    let single_na = flags & IDENT_NA_AS_BITS == 0;
    Ok(match (x.view(), y.view()) {
        (View::Null, _) => true,
        // Compare compact sequences in O(1) via compact_info(), and fall back to
        // slice equality or zero-allocation element streaming (early exit on mismatch).
        (View::Lgl(a), View::Lgl(b)) => {
            if a.len() != b.len() {
                false
            } else if let (Some(sa), Some(sb)) = (a.dataptr_or_null(), b.dataptr_or_null()) {
                sa == sb
            } else {
                (0..a.len()).all(|i| a.get(i) == b.get(i))
            }
        }
        (View::Int(a), View::Int(b)) => {
            if x.is_compact_seq() && y.is_compact_seq() {
                let (na, a1, ia) = x.compact_info();
                let (nb, b1, ib) = y.compact_info();
                na == nb && (na == 0 || (a1 == b1 && (na == 1 || ia == ib)))
            } else if a.len() != b.len() {
                false
            } else if let (Some(sa), Some(sb)) = (a.dataptr_or_null(), b.dataptr_or_null()) {
                sa == sb
            } else {
                (0..a.len()).all(|i| a.get(i) == b.get(i))
            }
        }
        (View::Raw(a), View::Raw(b)) => a.as_slice() == b.as_slice() && a.as_slice().is_some(),
        (View::Real(a), View::Real(b)) => {
            if x.is_compact_seq() && y.is_compact_seq() {
                let (na, a1, ia) = x.compact_info();
                let (nb, b1, ib) = y.compact_info();
                if na != nb {
                    false
                } else if na == 0 || (!ne_with_nan(a1, b1, num_eq, single_na) && (na == 1 || ia == ib)) {
                    true
                } else {
                    !(0..na).any(|i| ne_with_nan(a.get(i), b.get(i), num_eq, single_na))
                }
            } else if a.len() != b.len() {
                false
            } else if let (Some(sa), Some(sb)) = (a.dataptr_or_null(), b.dataptr_or_null()) {
                !sa.iter().zip(sb.iter()).any(|(&p, &q)| ne_with_nan(p, q, num_eq, single_na))
            } else {
                !(0..a.len()).any(|i| ne_with_nan(a.get(i), b.get(i), num_eq, single_na))
            }
        }
        (View::Cplx(a), View::Cplx(b)) => {
            let (a, b) = (a.as_slice().unwrap(), b.as_slice().unwrap());
            a.len() == b.len()
                && !a
                    .iter()
                    .zip(b)
                    .any(|(p, q)| ne_with_nan(p.r, q.r, num_eq, single_na) || ne_with_nan(p.i, q.i, num_eq, single_na))
        }
        (View::Str(a), View::Str(b)) => {
            let (a, b) = (a.as_slice().unwrap(), b.as_slice().unwrap());
            let na = cx.na_string();
            a.len() == b.len()
                && a.iter().zip(b).all(|(&p, &q)| {
                    let (n1, n2) = (p == na, q == na);
                    !(n1 ^ n2) && (n1 && n2 || seql(cx, p, q))
                })
        }
        (View::List(a), View::List(b)) | (View::Expr(a), View::Expr(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for i in 0..a.len() {
                if !compute_identical(cx, a.get(i), b.get(i), flags)? {
                    return Ok(false);
                }
            }
            true
        }
        (View::Lang(_) | View::Pairlist(_) | View::Dots(_), _) => {
            let (mut p, mut q) = (x.as_cons(), y.as_cons());
            while let Some(c) = p {
                let Some(d) = q else { return Ok(false) };
                if !compute_identical(cx, c.car(), d.car(), flags)? {
                    return Ok(false);
                }
                // PRINTNAME(TAG(.)): R_NilValue's is NULL... both NULL
                // compare equal, a symbol's name by Seql
                let (tc, td) = (c.tag().as_sym().map(|s| s.name(cx)), d.tag().as_sym().map(|s| s.name(cx)));
                match (tc, td) {
                    (None, None) => {}
                    (Some(a), Some(b)) => {
                        if !seql(cx, a, b) {
                            return Ok(false);
                        }
                    }
                    _ => return Ok(false),
                }
                p = c.cdr().as_cons();
                q = d.cdr().as_cons();
            }
            q.is_none()
        }
        (View::Closure(a), View::Closure(b)) => {
            if !compute_identical(cx, a.formals(), b.formals(), flags)? {
                return Ok(false);
            }
            // the source expressions, unless byte code is compared (robigo
            // keeps no srcrefs: R_body_no_src is BODY_EXPR). A closure
            // JIT-compiled by robigo-rt keeps its AST body with
            // `extra::closure::BYTECODE` set (where GNU R has a BCODESXP):
            // if only one is compiled, they differ; if both are compiled and
            // either uses the JIT mark, compare their source expressions.
            let (ba, bb, body_flags) = if flags & IDENT_USE_BYTECODE == 0 {
                let bf = if ignore_srcref { flags | IDENT_STRIP_BODY_SRC } else { flags };
                (crate::bytecode::expr(cx, a.body()), crate::bytecode::expr(cx, b.body()), bf)
            } else {
                let a_bc = a.body().sexptype() == BCODESXP || a.is_bytecode();
                let b_bc = b.body().sexptype() == BCODESXP || b.is_bytecode();
                if a_bc != b_bc {
                    return Ok(false);
                }
                if a_bc && (a.body().sexptype() != BCODESXP || b.body().sexptype() != BCODESXP) {
                    (crate::bytecode::expr(cx, a.body()), crate::bytecode::expr(cx, b.body()), flags)
                } else {
                    (a.body(), b.body(), flags)
                }
            };
            if !compute_identical_inner(cx, ba, bb, body_flags)? {
                return Ok(false);
            }
            flags & IDENT_USE_CLOENV == 0 || a.env() == b.env()
        }
        // PRIMOFFSET(x) == PRIMOFFSET(y): an isolate has one object per
        // primitive, so different objects are different primitives
        (View::Builtin(_), _) | (View::Special(_), _) => false,
        (View::Env(_), _) | (View::Sym(_), _) | (View::WeakRef(_), _) => x == y,
        (View::ExtPtr(a), View::ExtPtr(b)) => {
            if flags & IDENT_EXTPTR_AS_REF != 0 {
                x == y
            } else {
                a.addr() == b.addr()
            }
        }
        (View::Promise(_), _) => return Err(NotYet(PROM_NOT_YET)),
        (View::Bytecode(a), View::Bytecode(b)) => {
            compute_identical(cx, a.code(), b.code(), flags)?
                && compute_identical(cx, a.expr(), b.expr(), flags)?
                && compute_identical(cx, a.consts(), b.consts(), flags)?
        }
        (View::Obj(_), _) => true,
        // package ALTREP vectors: compared through their elements
        (View::Alt(_), _) | (_, View::Alt(_)) => return Err(NotYet(ALT_NOT_YET)),
        _ => true,
    })
}

fn attr_pair(cx: &Cx, x: Ref<'_>, y: Ref<'_>, a: &Attr<'_>, b: &Attr<'_>, flags: u32) -> Result<bool, NotYet> {
    let _ = (x, y);
    let same = if a.tag.name_bytes() == b"row.names" {
        row_names_identical(cx, a.value, b.value, flags)?
    } else {
        compute_identical(cx, a.value, b.value, flags)?
    };
    Ok(same && seql(cx, a.tag.name(cx), b.tag.name(cx)))
}

fn as_flag(cx: &mut Cx, args: Args<'_>, i: usize, name: &str) -> RResult<bool> {
    let v = crate::util::as_logical(cx, args.get(cx, i));
    if v == i32::MIN {
        return Err(cx.error(&format!("invalid '{name}' value")));
    }
    Ok(v != 0)
}

const ALT_NOT_YET: &str = "identical() of a package ALTREP vector";
const PROM_NOT_YET: &str = "identical() of promises (substitute)";

/// Full `R_compute_identical(x, y, flags)` with `&mut Cx`, handling package
/// ALTREP vectors and `PROMSXP` substitution (`identical.c:350-360`).
/// Fast-paths through the non-allocating [`compute_identical`] first so
/// non-ALTREP, non-promise comparisons pay no rooting or allocation overhead.
// R: identical.c:R_compute_identical
#[inline]
pub fn compute_identical_eval(cx: &mut Cx, x: Root<'_>, y: Root<'_>, flags: u32) -> RResult<bool> {
    compute_identical_eval_inner(cx, x, y, flags & IDENT_KNOWN_FLAGS)
}

#[inline]
fn compute_identical_eval_inner(cx: &mut Cx, x: Root<'_>, y: Root<'_>, flags: u32) -> RResult<bool> {
    match compute_identical_inner(cx, x.bind(cx), y.bind(cx), flags) {
        Ok(b) => Ok(b),
        Err(NotYet(what)) if what == ALT_NOT_YET || what == PROM_NOT_YET => {
            compute_identical_eval_slow(cx, x, y, flags)
        }
        Err(NotYet(what)) => Err(crate::util::not_yet(cx, None, what)),
    }
}

#[cold]
#[inline(never)]
fn compute_identical_eval_slow(cx: &mut Cx, x: Root<'_>, y: Root<'_>, flags: u32) -> RResult<bool> {
    cx.check_c_stack()?;
    let (xv, yv) = (x.bind(cx), y.bind(cx));
    if xv == yv {
        return Ok(true);
    }
    let t = xv.sexptype();
    if t != yv.sexptype() || xv.is_object() != yv.is_object() || xv.is_s4() != yv.is_s4() {
        return Ok(false);
    }
    // Check attributes first (matching `compute_identical`).
    let strip_body_src = flags & IDENT_STRIP_BODY_SRC != 0;
    let flags = flags & IDENT_KNOWN_FLAGS;
    let ignore_srcref = flags & IDENT_USE_SRCREF == 0;
    let attr_as_set = flags & IDENT_ATTR_BY_ORDER == 0;
    let same_attrs = cx.scope(|cx, s| {
        let collect_attrs = |v: Ref<'_>| -> Vec<(Root<'_>, Root<'_>)> {
            crate::attrib::attrs(v)
                .filter(|a| keep_src_attrs(t, ignore_srcref, strip_body_src, a.tag.name_bytes()))
                .map(|a| (s.root(cx, a.tag.as_ref()), s.root(cx, a.value)))
                .collect()
        };
        let ax = collect_attrs(x.bind(cx));
        let ay = collect_attrs(y.bind(cx));
        if !attr_as_set {
            let n = ax.len().min(ay.len());
            for ((tx, vx), (ty, vy)) in ax[..n].iter().zip(&ay[..n]) {
                let same = if tx.bind(cx).as_sym().unwrap().name_bytes() == b"row.names" {
                    match row_names_identical(cx, vx.bind(cx), vy.bind(cx), flags) {
                        Ok(b) => b,
                        Err(NotYet(what)) if what == ALT_NOT_YET || what == PROM_NOT_YET => {
                            compute_identical_eval(cx, *vx, *vy, flags)?
                        }
                        Err(NotYet(what)) => return Err(crate::util::not_yet(cx, None, what)),
                    }
                } else {
                    compute_identical_eval(cx, *vx, *vy, flags)?
                };
                if !same {
                    return Ok(false);
                }
                if !seql(cx, tx.bind(cx).as_sym().unwrap().name(cx), ty.bind(cx).as_sym().unwrap().name(cx)) {
                    return Ok(false);
                }
            }
            return Ok(ax.len() == ay.len());
        }
        if ax.len() != ay.len() {
            return Ok(false);
        }
        for (tx, vx) in &ax {
            let tname = tx.bind(cx).as_sym().unwrap().name_bytes();
            let Some((_, vy)) = ay.iter().find(|(ty, _)| ty.bind(cx).as_sym().unwrap().name_bytes() == tname) else {
                return Ok(false);
            };
            let same = if tname == b"row.names" {
                match row_names_identical(cx, vx.bind(cx), vy.bind(cx), flags) {
                    Ok(b) => b,
                    Err(NotYet(what)) if what == ALT_NOT_YET || what == PROM_NOT_YET => {
                        compute_identical_eval(cx, *vx, *vy, flags)?
                    }
                    Err(NotYet(what)) => return Err(crate::util::not_yet(cx, None, what)),
                }
            } else {
                compute_identical_eval(cx, *vx, *vy, flags)?
            };
            if !same {
                return Ok(false);
            }
        }
        Ok(true)
    })?;
    if !same_attrs {
        return Ok(false);
    }
    match t {
        VECSXP | EXPRSXP => {
            let nx =
                if x.bind(cx).needs_rooted_altrep() { cx.altrep_length(x)? } else { x.bind(cx).len().unwrap_or(0) };
            let ny =
                if y.bind(cx).needs_rooted_altrep() { cx.altrep_length(y)? } else { y.bind(cx).len().unwrap_or(0) };
            if nx != ny {
                return Ok(false);
            }
            for i in 0..nx {
                let eq = cx.scope(|cx, s| {
                    let ex = if x.bind(cx).needs_rooted_altrep() {
                        s.capture(cx, |cx, o| cx.altlist_elt(x, i, o))?
                    } else {
                        s.root(cx, x.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i))
                    };
                    let ey = if y.bind(cx).needs_rooted_altrep() {
                        s.capture(cx, |cx, o| cx.altlist_elt(y, i, o))?
                    } else {
                        s.root(cx, y.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i))
                    };
                    compute_identical_eval(cx, ex, ey, flags)
                })?;
                if !eq {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        LISTSXP | LANGSXP | DOTSXP => cx.scope(|cx, s| {
            let p = s.root(cx, x.bind(cx));
            let q = s.root(cx, y.bind(cx));
            loop {
                let pc = p.bind(cx).as_cons().is_some();
                let qc = q.bind(cx).as_cons().is_some();
                if !pc || !qc {
                    return Ok(pc == qc);
                }
                let (pcar, pcdr, ptag, qcar, qcdr, qtag) = {
                    let c = p.bind(cx).as_cons().unwrap();
                    let d = q.bind(cx).as_cons().unwrap();
                    (
                        s.root(cx, c.car()),
                        s.root(cx, c.cdr()),
                        s.root(cx, c.tag()),
                        s.root(cx, d.car()),
                        s.root(cx, d.cdr()),
                        s.root(cx, d.tag()),
                    )
                };
                if !compute_identical_eval(cx, pcar, qcar, flags)? {
                    return Ok(false);
                }
                let tags_eq = match (ptag.bind(cx).as_sym(), qtag.bind(cx).as_sym()) {
                    (None, None) => true,
                    (Some(a), Some(b)) => seql(cx, a.name(cx), b.name(cx)),
                    _ => false,
                };
                if !tags_eq {
                    return Ok(false);
                }
                p.replace_from(cx, pcdr);
                q.replace_from(cx, qcdr);
            }
        }),
        LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP | STRSXP => {
            let nx =
                if x.bind(cx).needs_rooted_altrep() { cx.altrep_length(x)? } else { x.bind(cx).len().unwrap_or(0) };
            let ny =
                if y.bind(cx).needs_rooted_altrep() { cx.altrep_length(y)? } else { y.bind(cx).len().unwrap_or(0) };
            if nx != ny {
                return Ok(false);
            }
            // Fast path for STRSXP when either side is an unexpanded DeferredString:
            // avoid full materialization by comparing identical deferred states in O(1)
            // or streaming element-by-element with early exit.
            if t == STRSXP
                && (cx.deferred_string_arg_and_info(x.bind(cx)).is_some()
                    || cx.deferred_string_arg_and_info(y.bind(cx)).is_some())
            {
                let same_info =
                    match (cx.deferred_string_arg_and_info(x.bind(cx)), cx.deferred_string_arg_and_info(y.bind(cx))) {
                        (Some((_, ix)), Some((_, iy))) => compute_identical(cx, ix, iy, 0).unwrap_or(false),
                        _ => false,
                    };
                if same_info {
                    let same_arg = cx.scope(|cx, s| {
                        let (ax, _) = cx.deferred_string_arg_and_info(x.bind(cx)).unwrap();
                        let (ay, _) = cx.deferred_string_arg_and_info(y.bind(cx)).unwrap();
                        let axr = s.root(cx, ax);
                        let ayr = s.root(cx, ay);
                        compute_identical_eval(cx, axr, ayr, 0)
                    })?;
                    if same_arg {
                        return Ok(true);
                    }
                }
                let x_rooted = x.bind(cx).needs_rooted_altrep();
                let y_rooted = y.bind(cx).needs_rooted_altrep();
                for i in 0..nx {
                    let eq = cx.scope(|cx, s| {
                        let ex = if x_rooted {
                            s.capture(cx, |cx, o| cx.altstring_elt_root(x, i, o))?
                        } else {
                            s.root(cx, x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i).as_ref())
                        };
                        let ey = if y_rooted {
                            s.capture(cx, |cx, o| cx.altstring_elt_root(y, i, o))?
                        } else {
                            s.root(cx, y.bind(cx).as_vector::<Char<'_>>().unwrap().get(i).as_ref())
                        };
                        let na = cx.na_string();
                        let (p, q) = (ex.bind(cx).as_char().unwrap(), ey.bind(cx).as_char().unwrap());
                        let (n1, n2) = (p == na, q == na);
                        Ok(!(n1 ^ n2) && (n1 && n2 || seql(cx, p, q)))
                    })?;
                    if !eq {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            // Compare elements via read-only DATAPTR (atomics) or ALTSTRING_ELT (STRSXP),
            // without attributes (already compared above).
            cx.scope(|cx, s| {
                let mx = if x.bind(cx).needs_rooted_altrep() {
                    s.capture(cx, |cx, o| cx.altrep_to_std_vec_dataptr(x, false, o))?
                } else {
                    x
                };
                let my = if y.bind(cx).needs_rooted_altrep() {
                    s.capture(cx, |cx, o| cx.altrep_to_std_vec_dataptr(y, false, o))?
                } else {
                    y
                };
                // Strip attributes on a temporary view? No: `mx`/`my` from `altrep_to_std_vec_dataptr`
                // have no attributes, while a non-ALTREP `x`/`y` might. Compare elements directly.
                let (a, b) = (mx.bind(cx), my.bind(cx));
                let num_eq = flags & IDENT_NUM_AS_BITS == 0;
                let single_na = flags & IDENT_NA_AS_BITS == 0;
                Ok(match (a.view(), b.view()) {
                    (View::Lgl(a), View::Lgl(b)) => a.elements() == b.elements(),
                    (View::Int(a), View::Int(b)) => a.elements() == b.elements(),
                    (View::Raw(a), View::Raw(b)) => a.as_slice() == b.as_slice() && a.as_slice().is_some(),
                    (View::Real(a), View::Real(b)) => {
                        let (a, b) = (a.elements(), b.elements());
                        !a.iter().zip(b.iter()).any(|(&p, &q)| ne_with_nan(p, q, num_eq, single_na))
                    }
                    (View::Cplx(a), View::Cplx(b)) => {
                        let (a, b) = (a.as_slice().unwrap(), b.as_slice().unwrap());
                        !a.iter().zip(b).any(|(p, q)| {
                            ne_with_nan(p.r, q.r, num_eq, single_na) || ne_with_nan(p.i, q.i, num_eq, single_na)
                        })
                    }
                    (View::Str(a), View::Str(b)) => {
                        let (a, b) = (a.as_slice().unwrap(), b.as_slice().unwrap());
                        let na = cx.na_string();
                        a.iter().zip(b).all(|(&p, &q)| {
                            let (n1, n2) = (p == na, q == na);
                            !(n1 ^ n2) && (n1 && n2 || seql(cx, p, q))
                        })
                    }
                    _ => false,
                })
            })
        }
        CLOSXP => cx.scope(|cx, s| {
            let (View::Closure(a), View::Closure(b)) = (x.bind(cx).view(), y.bind(cx).view()) else {
                return Ok(false);
            };
            let (fa, fb) = (s.root(cx, a.formals()), s.root(cx, b.formals()));
            let (ba, bb, body_flags) = if flags & IDENT_USE_BYTECODE == 0 {
                let bf = if ignore_srcref { flags | IDENT_STRIP_BODY_SRC } else { flags };
                (s.root(cx, crate::bytecode::expr(cx, a.body())), s.root(cx, crate::bytecode::expr(cx, b.body())), bf)
            } else {
                let a_bc = a.body().sexptype() == BCODESXP || a.is_bytecode();
                let b_bc = b.body().sexptype() == BCODESXP || b.is_bytecode();
                if a_bc != b_bc {
                    return Ok(false);
                }
                if a_bc && (a.body().sexptype() != BCODESXP || b.body().sexptype() != BCODESXP) {
                    (
                        s.root(cx, crate::bytecode::expr(cx, a.body())),
                        s.root(cx, crate::bytecode::expr(cx, b.body())),
                        flags,
                    )
                } else {
                    (s.root(cx, a.body()), s.root(cx, b.body()), flags)
                }
            };
            let env_eq = flags & IDENT_USE_CLOENV == 0 || a.env() == b.env();
            Ok(compute_identical_eval_inner(cx, fa, fb, flags)?
                && compute_identical_eval_inner(cx, ba, bb, body_flags)?
                && env_eq)
        }),
        BCODESXP => cx.scope(|cx, s| {
            let (View::Bytecode(a), View::Bytecode(b)) = (x.bind(cx).view(), y.bind(cx).view()) else {
                return Ok(false);
            };
            let (ca, cb) = (s.root(cx, a.code()), s.root(cx, b.code()));
            let (ea, eb) = (s.root(cx, a.expr()), s.root(cx, b.expr()));
            let (ka, kb) = (s.root(cx, a.consts()), s.root(cx, b.consts()));
            Ok(compute_identical_eval(cx, ca, cb, flags)?
                && compute_identical_eval(cx, ea, eb, flags)?
                && compute_identical_eval(cx, ka, kb, flags)?)
        }),
        BUILTINSXP | SPECIALSXP => Ok(false),
        ENVSXP | SYMSXP | WEAKREFSXP => Ok(x.bind(cx) == y.bind(cx)),
        EXTPTRSXP => {
            let (View::ExtPtr(a), View::ExtPtr(b)) = (x.bind(cx).view(), y.bind(cx).view()) else {
                return Ok(false);
            };
            Ok(if flags & IDENT_EXTPTR_AS_REF != 0 { x.bind(cx) == y.bind(cx) } else { a.addr() == b.addr() })
        }
        PROMSXP => cx.scope(|cx, s| {
            // R: identical.c:350-360
            // Substitute `y` first, then `x`, matching GNU R's evaluation order.
            let (y_expr, y_env) = {
                let View::Promise(py) = y.bind(cx).view() else {
                    return Ok(false);
                };
                let expr = s.root(cx, crate::bytecode::expr(cx, py.code()));
                let env = py.env();
                let env_root = (env.sexptype() != NILSXP).then(|| s.root(cx, env));
                (expr, env_root)
            };
            let sy = s.capture(cx, |cx, o| crate::substitute::substitute_env(cx, y_expr, y_env, o))?;
            let (x_expr, x_env) = {
                let View::Promise(px) = x.bind(cx).view() else {
                    return Ok(false);
                };
                let expr = s.root(cx, crate::bytecode::expr(cx, px.code()));
                let env = px.env();
                let env_root = (env.sexptype() != NILSXP).then(|| s.root(cx, env));
                (expr, env_root)
            };
            let sx = s.capture(cx, |cx, o| crate::substitute::substitute_env(cx, x_expr, x_env, o))?;
            compute_identical_eval(cx, sx, sy, flags)
        }),
        _ => Ok(true),
    }
}

// R: identical.c:do_identical
pub fn do_identical(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let nargs = args.len();
    if nargs < 5 {
        let def = crate::row!("identical", true);
        let msg = format!("{nargs} arguments passed to .Internal(identical) which requires {}", def.arity);
        return Err(cx.error(&msg));
    }
    let mut flags = 0;
    if !as_flag(cx, args, 2, "num.eq")? {
        flags |= IDENT_NUM_AS_BITS;
    }
    if !as_flag(cx, args, 3, "single.NA")? {
        flags |= IDENT_NA_AS_BITS;
    }
    if !as_flag(cx, args, 4, "attrib.as.set")? {
        flags |= IDENT_ATTR_BY_ORDER;
    }
    if nargs >= 6 && !as_flag(cx, args, 5, "ignore.bytecode")? {
        flags |= IDENT_USE_BYTECODE;
    }
    let use_cloenv = if nargs >= 7 { !as_flag(cx, args, 6, "ignore.environment")? } else { true };
    if use_cloenv {
        flags |= IDENT_USE_CLOENV;
    }
    if nargs >= 8 && !as_flag(cx, args, 7, "ignore.srcref")? {
        flags |= IDENT_USE_SRCREF;
    }
    if nargs >= 9 && as_flag(cx, args, 8, "extptr.as.ref")? {
        flags |= IDENT_EXTPTR_AS_REF;
    }
    let ans = compute_identical_eval(cx, args.root(0), args.root(1), flags)?;
    cx.build_scalar(out, Lgl(ans as i32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{Encoding, OwnedIsolate, Scope};

    fn new_env<'s>(cx: &mut Cx, s: Scope<'s>) -> Root<'s> {
        let base = s.root(cx, cx.base_env());
        s.capture(cx, |cx, o| cx.build(o, |cx| cx.new_env(base.bind(cx), false, 0))).unwrap()
    }

    fn sym<'s>(cx: &mut Cx, s: Scope<'s>, name: &[u8]) -> Root<'s> {
        s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(name)?.into()))).unwrap()
    }

    fn int_scalar<'s>(cx: &mut Cx, s: Scope<'s>, v: i32) -> Root<'s> {
        s.capture(cx, |cx, o| cx.build_scalar(o, v)).unwrap()
    }

    fn call2<'s>(cx: &mut Cx, s: Scope<'s>, f: Root<'_>, a: Root<'_>, b: Root<'_>) -> Root<'s> {
        s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let tail = cx.cons(b.bind(cx), cx.nil())?;
                let args = cx.cons(a.bind(cx), tail)?;
                cx.lcons(f.bind(cx), args)
            })
        })
        .unwrap()
    }

    fn mk_prom<'s>(cx: &mut Cx, s: Scope<'s>, expr: Root<'_>, env: Root<'_>) -> Root<'s> {
        s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_promise(expr.bind(cx), env.bind(cx)))).unwrap()
    }

    fn is_unforced(cx: &Cx, p: Root<'_>) -> bool {
        match p.bind(cx).view() {
            View::Promise(pr) => !pr.is_unboxed() && pr.value() == cx.unbound(),
            _ => false,
        }
    }

    #[test]
    fn identical_unforced_promises_same_and_differing_envs() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let plus = sym(cx, s, b"+");
            let a = sym(cx, s, b"a");
            let b = sym(cx, s, b"b");
            let one = int_scalar(cx, s, 1);
            let ten = int_scalar(cx, s, 10);
            let twenty = int_scalar(cx, s, 20);

            let e1 = new_env(cx, s);
            let e2 = new_env(cx, s);
            let e3 = new_env(cx, s);
            cx.define_var(a, ten, e1).unwrap();
            cx.define_var(b, ten, e2).unwrap();
            cx.define_var(a, twenty, e3).unwrap();

            let expr_a = call2(cx, s, plus, a, one);
            let expr_b = call2(cx, s, plus, b, one);

            let e4 = new_env(cx, s);
            let e5 = new_env(cx, s);
            let p1 = mk_prom(cx, s, expr_a, e1);
            let p2 = mk_prom(cx, s, expr_b, e2);
            let p3 = mk_prom(cx, s, expr_a, e3);
            let p4 = mk_prom(cx, s, expr_a, e4); // `a` unbound

            // Same pointer short-circuits.
            assert!(compute_identical_eval(cx, p1, p1, IDENT_USE_CLOENV).unwrap());
            // Different exprs & envs that substitute to identical `10L + 1L`.
            assert!(compute_identical_eval(cx, p1, p2, IDENT_USE_CLOENV).unwrap());
            // Same expr, different env bindings (`10L + 1L` vs `20L + 1L`).
            assert!(!compute_identical_eval(cx, p1, p3, IDENT_USE_CLOENV).unwrap());
            // Bound vs unbound (`10L + 1L` vs `a + 1L`).
            assert!(!compute_identical_eval(cx, p1, p4, IDENT_USE_CLOENV).unwrap());
            // Unbound vs unbound (`a + 1L` vs `a + 1L`).
            let p5 = mk_prom(cx, s, expr_a, e5);
            assert!(compute_identical_eval(cx, p4, p5, IDENT_USE_CLOENV).unwrap());
            // Promises were never forced.
            for p in [p1, p2, p3, p4, p5] {
                assert!(is_unforced(cx, p));
            }
        });
    }

    #[test]
    fn identical_forced_and_nested_promises_and_non_promises() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let nil = s.root(cx, cx.nil());
            let a = sym(cx, s, b"a");
            let b = sym(cx, s, b"b");
            let ten = int_scalar(cx, s, 10);

            // Forced promises have PRENV == R_NilValue.
            let pf1 = mk_prom(cx, s, a, nil);
            let pf2 = mk_prom(cx, s, a, nil);
            let pf3 = mk_prom(cx, s, b, nil);
            assert!(compute_identical_eval(cx, pf1, pf2, IDENT_USE_CLOENV).unwrap());
            assert!(!compute_identical_eval(cx, pf1, pf3, IDENT_USE_CLOENV).unwrap());

            // Forced (`a` with PRENV=NULL -> symbol `a`) vs unforced (`a` with `a=10L` -> `10L`).
            let e = new_env(cx, s);
            let e_empty = new_env(cx, s);
            cx.define_var(a, ten, e).unwrap();
            let pu_bound = mk_prom(cx, s, a, e);
            let pu_unbound = mk_prom(cx, s, a, e_empty);
            assert!(!compute_identical_eval(cx, pf1, pu_bound, IDENT_USE_CLOENV).unwrap());
            assert!(compute_identical_eval(cx, pf1, pu_unbound, IDENT_USE_CLOENV).unwrap());

            // Nested promise: PRCODE is itself a PROMSXP.
            let inner = mk_prom(cx, s, a, nil);
            let outer = mk_prom(cx, s, inner, e);
            assert!(compute_identical_eval(cx, outer, pu_bound, IDENT_USE_CLOENV).unwrap());

            // Env binding is a PROMSXP: substitute unwraps PREXPR(binding) without forcing.
            let e_prom = new_env(cx, s);
            let e_inner = new_env(cx, s);
            let inner_prom = mk_prom(cx, s, b, e_inner);
            cx.define_var(a, inner_prom, e_prom).unwrap();
            let p_via_prom = mk_prom(cx, s, a, e_prom);
            let p_direct_b = mk_prom(cx, s, b, nil);
            assert!(compute_identical_eval(cx, p_via_prom, p_direct_b, IDENT_USE_CLOENV).unwrap());
            assert!(is_unforced(cx, inner_prom));

            // Promise vs non-promise: returns false without substituting or forcing.
            assert!(!compute_identical_eval(cx, pu_bound, ten, IDENT_USE_CLOENV).unwrap());
            assert!(!compute_identical_eval(cx, ten, pu_bound, IDENT_USE_CLOENV).unwrap());
            assert!(is_unforced(cx, pu_bound));
        });
    }

    #[test]
    fn identical_promises_in_global_env_and_containers_and_attributes() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let nil = s.root(cx, cx.nil());
            let global = s.root(cx, cx.global_env());
            let x_sym = sym(cx, s, b"g_normal");
            let p_sym = sym(cx, s, b"g_prom");
            let z_sym = sym(cx, s, b"z_target");
            let ten = int_scalar(cx, s, 10);

            cx.define_var(x_sym, ten, global).unwrap();
            let g_prom = mk_prom(cx, s, z_sym, nil);
            cx.define_var(p_sym, g_prom, global).unwrap();

            // In R_GlobalEnv, normal bindings are NOT substituted (coerce.c:2827)...
            let pg_normal = mk_prom(cx, s, x_sym, global);
            let p_sym_nil = mk_prom(cx, s, x_sym, nil);
            let p_ten_nil = mk_prom(cx, s, ten, nil);
            assert!(compute_identical_eval(cx, pg_normal, p_sym_nil, IDENT_USE_CLOENV).unwrap());
            assert!(!compute_identical_eval(cx, pg_normal, p_ten_nil, IDENT_USE_CLOENV).unwrap());

            // ...while PROMSXP bindings in R_GlobalEnv ARE unwrapped (coerce.c:2819).
            let pg_prom = mk_prom(cx, s, p_sym, global);
            let p_z_nil = mk_prom(cx, s, z_sym, nil);
            assert!(compute_identical_eval(cx, pg_prom, p_z_nil, IDENT_USE_CLOENV).unwrap());

            // Promises inside a list (VECSXP) and inside a pairlist (LISTSXP).
            let e1 = new_env(cx, s);
            let e2 = new_env(cx, s);
            let e3 = new_env(cx, s);
            let k = sym(cx, s, b"k");
            cx.define_var(k, ten, e1).unwrap();
            cx.define_var(k, ten, e2).unwrap();
            let pa = mk_prom(cx, s, k, e1);
            let pb = mk_prom(cx, s, k, e2);
            let pc = mk_prom(cx, s, k, e3);

            let l1 = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut v = cx.alloc_vector::<Ref<'_>>(1)?;
                        v.set(0, pa.bind(cx));
                        Ok(v.finish().into())
                    })
                })
                .unwrap();
            let l2 = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut v = cx.alloc_vector::<Ref<'_>>(1)?;
                        v.set(0, pb.bind(cx));
                        Ok(v.finish().into())
                    })
                })
                .unwrap();
            let l3 = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut v = cx.alloc_vector::<Ref<'_>>(1)?;
                        v.set(0, pc.bind(cx));
                        Ok(v.finish().into())
                    })
                })
                .unwrap();
            assert!(compute_identical_eval(cx, l1, l2, IDENT_USE_CLOENV).unwrap());
            assert!(!compute_identical_eval(cx, l1, l3, IDENT_USE_CLOENV).unwrap());

            // Attributes on promises are checked first.
            let tag_a = sym(cx, s, b"tag");
            let s1 = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"x", Encoding::Native))).unwrap();
            let s2 = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"y", Encoding::Native))).unwrap();
            cx.install_attrib(pa, tag_a, s1).unwrap();
            cx.install_attrib(pb, tag_a, s2).unwrap();
            assert!(!compute_identical_eval(cx, pa, pb, IDENT_USE_CLOENV).unwrap());

            // BCODESXP inside PRCODE: PREXPR extracts consts[0].
            let code_v = s.capture(cx, |cx, o| cx.build_scalar(o, 12i32)).unwrap();
            let consts_v = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut v = cx.alloc_vector::<Ref<'_>>(1)?;
                        v.set(0, k.bind(cx));
                        Ok(v.finish().into())
                    })
                })
                .unwrap();
            let bc = s.capture(cx, |cx, o| cx.build(o, |cx| cx.bytecode(code_v.bind(cx), consts_v.bind(cx)))).unwrap();
            let p_bc = mk_prom(cx, s, bc, e1);
            let p_ast = mk_prom(cx, s, k, e2);
            assert!(compute_identical_eval(cx, p_bc, p_ast, IDENT_USE_CLOENV).unwrap());
        });
    }
}
