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
        (View::Promise(_), _) => return Err(NotYet("identical() of promises (substitute)")),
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

/// Slow path for [`do_identical`] when [`compute_identical`] hits a package
/// ALTREP vector (at top level, in a list/pairlist, or in attributes).
/// Preserves GNU R's early exits (`x == y`, type mismatch, length mismatch)
/// and uses read-only `DATAPTR` for atomic vectors (`identical.c`).
// R: identical.c:R_compute_identical
#[cold]
#[inline(never)]
fn compute_identical_altrep(cx: &mut Cx, x: Root<'_>, y: Root<'_>, flags: u32) -> RResult<bool> {
    compute_identical_altrep_inner(cx, x, y, flags & IDENT_KNOWN_FLAGS)
}

fn compute_identical_altrep_inner(cx: &mut Cx, x: Root<'_>, y: Root<'_>, flags: u32) -> RResult<bool> {
    match compute_identical_inner(cx, x.bind(cx), y.bind(cx), flags) {
        Ok(b) => return Ok(b),
        Err(NotYet(what)) if what == ALT_NOT_YET => {}
        Err(NotYet(what)) => return Err(crate::util::not_yet(cx, None, what)),
    }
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
        if ax.len() != ay.len() {
            return Ok(false);
        }
        if !attr_as_set {
            for ((tx, vx), (ty, vy)) in ax.iter().zip(&ay) {
                if !seql(cx, tx.bind(cx).as_sym().unwrap().name(cx), ty.bind(cx).as_sym().unwrap().name(cx)) {
                    return Ok(false);
                }
                let same = if tx.bind(cx).as_sym().unwrap().name_bytes() == b"row.names" {
                    match row_names_identical(cx, vx.bind(cx), vy.bind(cx), flags) {
                        Ok(b) => b,
                        Err(NotYet(what)) if what == ALT_NOT_YET => compute_identical_altrep(cx, *vx, *vy, flags)?,
                        Err(NotYet(what)) => return Err(crate::util::not_yet(cx, None, what)),
                    }
                } else {
                    compute_identical_altrep(cx, *vx, *vy, flags)?
                };
                if !same {
                    return Ok(false);
                }
            }
        } else {
            for (tx, vx) in &ax {
                let tname = tx.bind(cx).as_sym().unwrap().name_bytes();
                let Some((_, vy)) = ay.iter().find(|(ty, _)| ty.bind(cx).as_sym().unwrap().name_bytes() == tname)
                else {
                    return Ok(false);
                };
                let same = if tname == b"row.names" {
                    match row_names_identical(cx, vx.bind(cx), vy.bind(cx), flags) {
                        Ok(b) => b,
                        Err(NotYet(what)) if what == ALT_NOT_YET => compute_identical_altrep(cx, *vx, *vy, flags)?,
                        Err(NotYet(what)) => return Err(crate::util::not_yet(cx, None, what)),
                    }
                } else {
                    compute_identical_altrep(cx, *vx, *vy, flags)?
                };
                if !same {
                    return Ok(false);
                }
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
                    compute_identical_altrep(cx, ex, ey, flags)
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
                if !compute_identical_altrep(cx, pcar, qcar, flags)? {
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
                        compute_identical_altrep(cx, axr, ayr, 0)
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
            Ok(compute_identical_altrep_inner(cx, fa, fb, flags)?
                && compute_identical_altrep_inner(cx, ba, bb, body_flags)?
                && env_eq)
        }),
        BCODESXP => cx.scope(|cx, s| {
            let (View::Bytecode(a), View::Bytecode(b)) = (x.bind(cx).view(), y.bind(cx).view()) else {
                return Ok(false);
            };
            let (ca, cb) = (s.root(cx, a.code()), s.root(cx, b.code()));
            let (ea, eb) = (s.root(cx, a.expr()), s.root(cx, b.expr()));
            let (ka, kb) = (s.root(cx, a.consts()), s.root(cx, b.consts()));
            Ok(compute_identical_altrep(cx, ca, cb, flags)?
                && compute_identical_altrep(cx, ea, eb, flags)?
                && compute_identical_altrep(cx, ka, kb, flags)?)
        }),
        BUILTINSXP | SPECIALSXP => Ok(false),
        ENVSXP | SYMSXP | WEAKREFSXP => Ok(x.bind(cx) == y.bind(cx)),
        EXTPTRSXP => {
            let (View::ExtPtr(a), View::ExtPtr(b)) = (x.bind(cx).view(), y.bind(cx).view()) else {
                return Ok(false);
            };
            Ok(if flags & IDENT_EXTPTR_AS_REF != 0 { x.bind(cx) == y.bind(cx) } else { a.addr() == b.addr() })
        }
        PROMSXP => Err(crate::util::not_yet(cx, None, "identical() of promises (substitute)")),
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
    let r = compute_identical(cx, args.get(cx, 0), args.get(cx, 1), flags);
    let ans = match r {
        Ok(b) => b,
        Err(NotYet(what)) if what == ALT_NOT_YET => compute_identical_altrep(cx, args.root(0), args.root(1), flags)?,
        Err(NotYet(what)) => return Err(crate::util::not_yet(cx, None, what)),
    };
    cx.build_scalar(out, Lgl(ans as i32))
}
