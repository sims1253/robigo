pub mod matrix;
pub use matrix::{BindArg, bind_default};

use crate::attrib;
use crate::coerce::{dispatch_or_eval, vector::string_elt};
use crate::util::{not_yet, type_to_char};
use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{
    Args, Built, Char, Cons, Cx, Diag, Dispatched, Encoding, Fill as StringFill, FillList, FreshVec, Generic, Lgl,
    ListKind, NeedGc, Out, RResult, Rcomplex, Ref, Root, Scope, Sym, Vector, View,
};

const NA_INTEGER: i32 = i32::MIN;
const NA_REAL: f64 = robigo_text::NA_REAL;

#[derive(Default)]
struct Bind {
    flags: u32,
    len: usize,
    nnames: bool,
}

#[derive(Clone, Copy)]
struct Item<'g> {
    value: Ref<'g>,
    name: Option<Char<'g>>,
}

enum Items<'g> {
    Vector { v: Vector<'g, Ref<'g>>, names: Option<Vector<'g, Char<'g>>>, i: usize },
    Pairlist(&'g Cx, Option<Cons<'g>>),
}

impl<'g> Iterator for Items<'g> {
    type Item = Item<'g>;

    fn next(&mut self) -> Option<Item<'g>> {
        match self {
            Items::Vector { v, names, i } => {
                let k = *i;
                if k >= v.len() {
                    return None;
                }
                *i += 1;
                let name = names.map(|n| n.get(k)).filter(|c| !c.bytes().is_empty());
                Some(Item { value: v.get(k), name })
            }
            Items::Pairlist(cx, c) => {
                let cell = (*c)?;
                *c = cell.cdr().as_cons();
                let name = cell.tag().as_sym().map(|s| s.name(cx)).filter(|c| !c.bytes().is_empty());
                Some(Item { value: cell.car(), name })
            }
        }
    }
}

fn items<'g>(cx: &'g Cx, x: Ref<'g>) -> Option<Items<'g>> {
    match x.view() {
        View::List(v) | View::Expr(v) => {
            Some(Items::Vector { v, names: attrib::names(x).and_then(|n| n.as_vector::<Char<'g>>()), i: 0 })
        }
        View::Pairlist(_) | View::Null => Some(Items::Pairlist(cx, x.as_cons())),
        _ => None,
    }
}

// R: bind.c:HasNames
fn has_names<'g>(cx: &'g Cx, x: Ref<'g>) -> bool {
    if attrib::is_vector(x) {
        attrib::names(x).is_some()
    } else if matches!(x.sexptype(), LISTSXP) {
        items(cx, x).unwrap().any(|i| i.name.is_some())
    } else {
        false
    }
}

// R: bind.c:AnswerType
fn answer_type<'g>(cx: &'g Cx, x: Ref<'g>, recurse: bool, usenames: bool, d: &mut Bind) {
    let n = x.len().unwrap_or(0);
    match x.sexptype() {
        NILSXP => {}
        RAWSXP => (d.flags, d.len) = (d.flags | 1, d.len + n),
        LGLSXP => (d.flags, d.len) = (d.flags | 2, d.len + n),
        INTSXP => (d.flags, d.len) = (d.flags | 16, d.len + n),
        REALSXP => (d.flags, d.len) = (d.flags | 32, d.len + n),
        CPLXSXP => (d.flags, d.len) = (d.flags | 64, d.len + n),
        STRSXP => (d.flags, d.len) = (d.flags | 128, d.len + n),
        VECSXP | EXPRSXP if recurse => {
            if usenames && !d.nnames && attrib::names(x).is_some() {
                d.nnames = true;
            }
            for it in items(cx, x).unwrap() {
                if usenames && !d.nnames {
                    d.nnames = has_names(cx, it.value);
                }
                answer_type(cx, it.value, recurse, usenames, d);
            }
        }
        VECSXP => (d.flags, d.len) = (d.flags | 256, d.len + n),
        EXPRSXP => (d.flags, d.len) = (d.flags | 512, d.len + n),
        LISTSXP if recurse => {
            for it in items(cx, x).unwrap() {
                if usenames && !d.nnames {
                    d.nnames = it.name.is_some() || has_names(cx, it.value);
                }
                answer_type(cx, it.value, recurse, usenames, d);
            }
        }
        LISTSXP => (d.flags, d.len) = (d.flags | 256, d.len + items(cx, x).unwrap().count()),
        _ => (d.flags, d.len) = (d.flags | 256, d.len + 1),
    }
}

fn mode(flags: u32) -> u8 {
    if flags & 512 != 0 {
        EXPRSXP
    } else if flags & 256 != 0 {
        VECSXP
    } else if flags & 128 != 0 {
        STRSXP
    } else if flags & 64 != 0 {
        CPLXSXP
    } else if flags & 32 != 0 {
        REALSXP
    } else if flags & 16 != 0 {
        INTSXP
    } else if flags & 2 != 0 {
        LGLSXP
    } else if flags & 1 != 0 {
        RAWSXP
    } else {
        NILSXP
    }
}

/// The top-level input to `c()` or `unlist()`, held as roots/`Args` so
/// each pass of `fill_strings` / `fill_list` re-walks it under a fresh `&Cx`.
#[derive(Clone, Copy)]
enum BindInput<'a> {
    /// `c(...)`'s arguments (`recursive` and `use.names` skipped).
    C(Args<'a>),
    Unlist(Root<'a>),
}

fn visit_top<'g, E>(cx: &'g Cx, input: BindInput<'_>, f: &mut impl FnMut(Item<'g>) -> Result<(), E>) -> Result<(), E> {
    match input {
        BindInput::C(args) => {
            for i in 0..args.len() {
                if !is_c_option(cx, args, i) {
                    f(Item { value: args.get(cx, i), name: args.name(cx, i).map(|s| s.name(cx)) })?;
                }
            }
            Ok(())
        }
        BindInput::Unlist(x) => {
            for it in items(cx, x.bind(cx)).unwrap() {
                f(it)?;
            }
            Ok(())
        }
    }
}

/// Compute `Bind { flags, len, nnames }` for `input` without allocating.
// R: bind.c:do_c_dflt, do_unlist, AnswerType
fn compute_bind(cx: &Cx, input: BindInput<'_>, recurse: bool, usenames: bool) -> Bind {
    let mut d = Bind::default();
    match input {
        BindInput::C(args) => {
            for i in 0..args.len() {
                if !is_c_option(cx, args, i) {
                    let value = args.get(cx, i);
                    let named = args.name(cx, i).is_some();
                    if usenames && !d.nnames {
                        d.nnames = named || has_names(cx, value);
                    }
                    answer_type(cx, value, recurse, usenames, &mut d);
                }
            }
        }
        BindInput::Unlist(x) => {
            let xv = x.bind(cx);
            if xv.sexptype() == VECSXP {
                if usenames && attrib::names(xv).is_some() {
                    d.nnames = true;
                }
                for it in items(cx, xv).unwrap() {
                    if usenames && !d.nnames {
                        d.nnames = has_names(cx, it.value);
                    }
                    answer_type(cx, it.value, recurse, usenames, &mut d);
                }
            } else {
                for it in items(cx, xv).unwrap() {
                    if usenames && !d.nnames {
                        d.nnames = it.name.is_some() || has_names(cx, it.value);
                    }
                    answer_type(cx, it.value, recurse, usenames, &mut d);
                }
            }
        }
    }
    d
}

fn leaves<'g>(cx: &'g Cx, x: Ref<'g>, f: &mut impl FnMut(Ref<'g>) -> Result<(), Fill>) -> Result<(), Fill> {
    match x.sexptype() {
        NILSXP => Ok(()),
        LISTSXP | VECSXP | EXPRSXP => {
            for it in items(cx, x).unwrap() {
                leaves(cx, it.value, f)?;
            }
            Ok(())
        }
        _ => f(x),
    }
}

enum Fill {
    Gc(NeedGc),
    Type(&'static str, &'static str),
}

impl From<NeedGc> for Fill {
    fn from(e: NeedGc) -> Fill {
        Fill::Gc(e)
    }
}

/// Fill the plain vector `out` from the atomic leaves of `input` with
/// `conv`, which writes a leaf's elements at `k..` or names the
/// `*Answer` function that refuses its type.
fn fill_plain<'g, T: robigo_rtcore::Plain>(
    cx: &'g Cx,
    input: BindInput<'_>,
    out: &mut [T],
    who: &'static str,
    conv: impl Fn(Ref<'g>, &mut [T]) -> bool,
) -> Result<(), Fill> {
    let mut k = 0;
    visit_top(cx, input, &mut |it| {
        leaves(cx, it.value, &mut |leaf| {
            let n = leaf.len().unwrap_or(0);
            if !conv(leaf, &mut out[k..k + n]) {
                return Err(Fill::Type(type_to_char(leaf), who));
            }
            k += n;
            Ok(())
        })
    })
}

// R: bind.c:LogicalAnswer, IntegerAnswer, RealAnswer, ComplexAnswer, RawAnswer
fn plain_answer<'g>(cx: &'g Cx, input: BindInput<'_>, ty: u8, n: usize) -> Result<Ref<'g>, Fill> {
    macro_rules! plain {
        ($t:ty, $who:literal, $conv:expr) => {{
            let mut r: FreshVec<'g, $t> = cx.alloc_vector(n)?;
            fill_plain(cx, input, r.as_mut_slice(), $who, $conv)?;
            r.finish().into()
        }};
    }
    Ok(match ty {
        LGLSXP => plain!(Lgl, "LogicalAnswer", |x, o: &mut [Lgl]| match x.view() {
            View::Lgl(v) => {
                o.copy_from_slice(v.as_slice().unwrap());
                true
            }
            View::Int(v) => {
                for (o, &y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                    *o = Lgl(if y == NA_INTEGER { NA_INTEGER } else { (y != 0) as i32 });
                }
                true
            }
            View::Raw(v) => {
                for (o, &y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                    *o = Lgl((y != 0) as i32);
                }
                true
            }
            _ => false,
        }),
        INTSXP => plain!(i32, "IntegerAnswer", |x, o: &mut [i32]| match x.view() {
            View::Lgl(v) => {
                for (o, y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                    *o = y.0;
                }
                true
            }
            View::Int(v) => {
                o.copy_from_slice(v.as_slice().unwrap());
                true
            }
            View::Raw(v) => {
                for (o, &y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                    *o = y as i32;
                }
                true
            }
            _ => false,
        }),
        REALSXP => plain!(f64, "RealAnswer", |x, o: &mut [f64]| match x.view() {
            View::Real(v) => {
                o.copy_from_slice(v.as_slice().unwrap());
                true
            }
            View::Lgl(v) => {
                for (o, y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                    *o = if y.0 == NA_INTEGER { NA_REAL } else { y.0 as f64 };
                }
                true
            }
            View::Int(v) => {
                for (o, &y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                    *o = if y == NA_INTEGER { NA_REAL } else { y as f64 };
                }
                true
            }
            View::Raw(v) => {
                for (o, &y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                    *o = y as f64;
                }
                true
            }
            _ => false,
        }),
        CPLXSXP => plain!(Rcomplex, "ComplexAnswer", |x, o: &mut [Rcomplex]| {
            let from_int = |y: i32| Rcomplex { r: if y == NA_INTEGER { NA_REAL } else { y as f64 }, i: 0.0 };
            match x.view() {
                View::Real(v) => {
                    for (o, &y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                        *o = Rcomplex { r: y, i: 0.0 };
                    }
                    true
                }
                View::Cplx(v) => {
                    o.copy_from_slice(v.as_slice().unwrap());
                    true
                }
                View::Lgl(v) => {
                    for (o, y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                        *o = from_int(y.0);
                    }
                    true
                }
                View::Int(v) => {
                    for (o, &y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                        *o = from_int(y);
                    }
                    true
                }
                View::Raw(v) => {
                    for (o, &y) in o.iter_mut().zip(v.as_slice().unwrap()) {
                        *o = Rcomplex { r: y as f64, i: 0.0 };
                    }
                    true
                }
                _ => false,
            }
        }),
        RAWSXP => plain!(u8, "RawAnswer", |x, o: &mut [u8]| match x.view() {
            View::Raw(v) => {
                o.copy_from_slice(v.as_slice().unwrap());
                true
            }
            _ => false,
        }),
        _ => unreachable!("robigo: plain atomic answer type {ty}"),
    })
}

/// `StringAnswer`: coerce every atomic leaf element to a CHARSXP through
/// [`Cx::fill_strings`], skipping leaves before `fill.start()`.
/// When `all_str` is true (every leaf is already a `STRSXP`), bulk-copy the
/// `Char` elements directly in a single allocation without per-element
/// coercion.
// R: bind.c:StringAnswer
fn string_answer(
    cx: &mut Cx,
    call: Root<'_>,
    input: BindInput<'_>,
    n: usize,
    all_str: bool,
    out: Out<'_>,
) -> RResult<()> {
    if all_str {
        return cx.build_with(out, |cx| {
            let mut r: FreshVec<'_, Char<'_>> = cx.alloc_vector(n)?;
            let mut k = 0usize;
            let res = visit_top::<Fill>(cx, input, &mut |it| {
                leaves(cx, it.value, &mut |leaf| {
                    match leaf.view() {
                        View::Str(sv) => {
                            r.copy_from(k, sv);
                            k += sv.len();
                        }
                        // `all_str` only checks SEXPTYPE (STRSXP); a nested
                        // package ALTREP string has `View::Alt` and must not
                        // be silently skipped.
                        _ => return Err(Fill::Type(type_to_char(leaf), "StringAnswer")),
                    }
                    Ok(())
                })
            });
            match res {
                Ok(()) => Ok(Built::done(r.finish())),
                Err(Fill::Gc(e)) => Err(e),
                Err(Fill::Type(t, who)) => {
                    Ok(Built::fail(Diag::error_call(Some(call), format!("type '{t}' is unimplemented in '{who}'"))))
                }
            }
        });
    }
    if !all_str && n > 0 && cx.decimal_mark_warning(&cx.out_dec()).is_some() {
        return string_answer_streaming(cx, call, input, n, out);
    }
    cx.fill_strings(out, n, |cx, fill| {
        let start = fill.start();
        let mut k = 0usize;
        let mut buf = Vec::new();
        let mut stop = false;
        let r = visit_top(cx, input, &mut |it| {
            leaves(cx, it.value, &mut |leaf| {
                if stop {
                    return Ok(());
                }
                if !crate::util::is_vector_atomic(leaf) {
                    return Err(Fill::Type(type_to_char(leaf), "StringAnswer"));
                }
                let len = leaf.len().unwrap_or(0);
                if k + len <= start {
                    k += len;
                    return Ok(());
                }
                let from = start.saturating_sub(k);
                k += from;
                for i in from..len {
                    if fill.put(k, string_elt(cx, leaf, i, &mut buf))? {
                        stop = true;
                        return Ok(());
                    }
                    k += 1;
                }
                Ok(())
            })
        });
        match r {
            Ok(()) => Ok(Ok(())),
            Err(Fill::Gc(e)) => Err(e),
            Err(Fill::Type(t, who)) => {
                Ok(Err(Diag::error_call(Some(call), format!("type '{t}' is unimplemented in '{who}'"))))
            }
        }
    })
}

/// Cold streaming path for `StringAnswer` when `OutDec` triggers
/// `decimal_mark_warning`: walks leaves in input order (matching
/// `bind.c:236-259`) with O(depth) roots so earlier real/complex leaves emit
/// their warnings before any later leaf errors, and bare `REALSXP` leaves
/// snapshot `(OutDec, scipen)` at leaf coercion time.
// R: bind.c:StringAnswer
#[cold]
#[inline(never)]
fn string_answer_streaming(cx: &mut Cx, call: Root<'_>, input: BindInput<'_>, n: usize, out: Out<'_>) -> RResult<()> {
    let res = out.root();
    cx.build(out, |cx| Ok(cx.alloc_vector::<Char<'_>>(n)?.finish().into()))?;
    let mut k = 0usize;
    let mut buf = Vec::new();
    match input {
        BindInput::C(args) => {
            for i in 0..args.len() {
                if !is_c_option(cx, args, i) {
                    string_answer_node(cx, call, args.root(i), res, &mut k, &mut buf)?;
                }
            }
            Ok(())
        }
        BindInput::Unlist(x) => string_answer_node(cx, call, x, res, &mut k, &mut buf),
    }
}

fn string_answer_node(
    cx: &mut Cx,
    call: Root<'_>,
    node: Root<'_>,
    res: Root<'_>,
    k: &mut usize,
    buf: &mut Vec<u8>,
) -> RResult<()> {
    cx.check_c_stack()?;
    let ty = node.bind(cx).sexptype();
    match ty {
        NILSXP => Ok(()),
        LISTSXP => cx.scope(|cx, s| {
            let cur = s.root(cx, node.bind(cx));
            let elt = s.out(cx).root();
            while cur.bind(cx).as_cons().is_some() {
                elt.replace_with(cx, |cx| Ok(cur.bind(cx).as_cons().unwrap().car()))?;
                cur.replace_with(cx, |cx| Ok(cur.bind(cx).as_cons().unwrap().cdr()))?;
                string_answer_node(cx, call, elt, res, k, buf)?;
            }
            Ok(())
        }),
        VECSXP | EXPRSXP => {
            let len = node.bind(cx).len().unwrap_or(0);
            cx.scope(|cx, s| {
                let elt = s.out(cx).root();
                for i in 0..len {
                    elt.replace_with(cx, |cx| {
                        Ok(match node.bind(cx).view() {
                            View::List(l) | View::Expr(l) => l.get(i),
                            _ => unreachable!("robigo: VECSXP/EXPRSXP"),
                        })
                    })?;
                    string_answer_node(cx, call, elt, res, k, buf)?;
                }
                Ok(())
            })
        }
        _ => {
            let (is_atomic, is_pkg_altrep, has_attr, len) = {
                let lv = node.bind(cx);
                (
                    crate::util::is_vector_atomic(lv),
                    lv.needs_rooted_altrep(),
                    attrib::has_attrib(lv),
                    lv.len().unwrap_or(0),
                )
            };
            if !is_atomic {
                let msg = format!("type '{}' is unimplemented in 'StringAnswer'", type_to_char(node.bind(cx)));
                return Err(cx.error_call(Some(call), &msg));
            }
            if len == 0 {
                return Ok(());
            }
            if !is_pkg_altrep && matches!(ty, REALSXP | CPLXSXP) {
                cx.scope(|cx, t| {
                    let snap = (ty == REALSXP && !has_attr).then(|| (cx.out_dec(), cx.scipen()));
                    let coerced =
                        t.capture(cx, |cx, o| crate::coerce::vector::atomic_to_strings_mode(cx, node, false, snap, o))?;
                    for i in 0..len {
                        let ch = t.root(cx, coerced.bind(cx).as_vector::<Char<'_>>().unwrap().get(i).as_ref());
                        cx.owned_list(res)?.set(*k + i, ch);
                    }
                    Ok(())
                })?;
            } else {
                for i in 0..len {
                    cx.scope(|cx, t| {
                        let ch =
                            t.capture(cx, |cx, o| cx.build(o, |cx| Ok(string_elt(cx, node.bind(cx), i, buf)?.into())))?;
                        cx.owned_list(res)?.set(*k + i, ch);
                        Ok(())
                    })?;
                }
            }
            *k += len;
            Ok(())
        }
    }
}

/// A scalar of element `i` of an atomic vector (16–32 bytes, never `LARGE`).
fn scalar<'g>(cx: &'g Cx, v: Ref<'g>, i: usize) -> Result<Ref<'g>, NeedGc> {
    Ok(match v.view() {
        View::Lgl(x) => cx.alloc_copy(&[x.get(i)])?.finish().into(),
        View::Int(x) => cx.alloc_copy(&[x.get(i)])?.finish().into(),
        View::Real(x) => cx.alloc_copy(&[x.get(i)])?.finish().into(),
        View::Cplx(x) => cx.alloc_copy(&[x.get(i)])?.finish().into(),
        View::Raw(x) => cx.alloc_copy(&[x.get(i)])?.finish().into(),
        View::Str(x) => {
            let mut s = cx.alloc_vector::<Char<'g>>(1)?;
            s.set(0, x.get(i));
            s.finish().into()
        }
        _ => unreachable!("robigo: an atomic vector"),
    })
}

/// `ListAnswer(x, recurse, data, call)` into `fill`, skipping elements
/// before `start`. Each atomic element is made whole as a 1-element scalar
/// (Rule 2) and stored through `fill.put`.
// R: bind.c:ListAnswer
fn walk_list<'g>(
    cx: &'g Cx,
    x: Ref<'g>,
    recurse: bool,
    start: usize,
    k: &mut usize,
    fill: &mut FillList<'g>,
    stop: &mut bool,
) -> Result<(), NeedGc> {
    if *stop {
        return Ok(());
    }
    match x.sexptype() {
        NILSXP => {}
        LGLSXP | RAWSXP | INTSXP | REALSXP | CPLXSXP | STRSXP => {
            let len = x.len().unwrap_or(0);
            if *k + len <= start {
                *k += len;
                return Ok(());
            }
            let from = start.saturating_sub(*k);
            *k += from;
            for i in from..len {
                if fill.put(*k, scalar(cx, x, i))? {
                    *stop = true;
                    return Ok(());
                }
                *k += 1;
            }
        }
        VECSXP | EXPRSXP | LISTSXP => {
            for it in items(cx, x).unwrap() {
                if *stop {
                    return Ok(());
                }
                if recurse {
                    walk_list(cx, it.value, true, start, k, fill, stop)?;
                } else {
                    if *k >= start && fill.put(*k, Ok(it.value))? {
                        *stop = true;
                        return Ok(());
                    }
                    *k += 1;
                }
            }
        }
        _ => {
            if *k >= start && fill.put(*k, Ok(x))? {
                *stop = true;
                return Ok(());
            }
            *k += 1;
        }
    }
    Ok(())
}

// R: bind.c:ListAnswer
fn list_answer(
    cx: &mut Cx,
    input: BindInput<'_>,
    kind: ListKind,
    recurse: bool,
    n: usize,
    out: Out<'_>,
) -> RResult<()> {
    cx.fill_list(out, kind, n, |cx, fill| {
        let start = fill.start();
        let mut k = 0usize;
        let mut stop = false;
        visit_top(cx, input, &mut |it| walk_list(cx, it.value, recurse, start, &mut k, fill, &mut stop))?;
        Ok(Ok(()))
    })
}

#[derive(Default, Clone, Copy)]
struct NameData {
    count: usize,
    seqno: usize,
}

fn utf8<'g>(cx: &'g Cx, c: Option<Char<'g>>) -> std::borrow::Cow<'g, [u8]> {
    match c {
        None => std::borrow::Cow::Borrowed(b""),
        Some(c) => {
            crate::text::to_utf8(crate::coerce::text(c), cx.locale()).unwrap_or(std::borrow::Cow::Borrowed(c.bytes()))
        }
    }
}

fn mk_utf8<'g>(cx: &'g Cx, s: &[u8]) -> Result<Char<'g>, NeedGc> {
    cx.mk_char(s, if s.is_ascii() { Encoding::Native } else { Encoding::Utf8 })
}

/// `NewBase`'s value held without allocating a fresh unrooted CHARSXP:
/// either an existing `Char` from the rooted input (preserving its original
/// encoding mark when returned verbatim for `count == 1`), or combined
/// UTF-8 bytes owned in Rust (`b1.b2...`).
enum Base<'g> {
    Char(Char<'g>),
    Utf8(Vec<u8>),
}

impl<'g> Base<'g> {
    fn utf8<'a>(&'a self, cx: &'g Cx) -> std::borrow::Cow<'a, [u8]>
    where
        'g: 'a,
    {
        match self {
            Base::Char(c) => utf8(cx, Some(*c)),
            Base::Utf8(b) => std::borrow::Cow::Borrowed(b.as_slice()),
        }
    }
}

/// The names builder over one pass of [`Cx::fill_strings`], skipping
/// elements before `start` without allocating.
struct Names<'g, 'f> {
    cx: &'g Cx,
    fill: &'f mut StringFill<'g>,
    start: usize,
    k: usize,
    stop: bool,
}

impl<'g> Names<'g, '_> {
    /// `NewBase(base, tag)` without allocating any GC object.
    // R: bind.c:NewBase
    fn new_base(&self, base: Option<&Base<'g>>, tag: Option<Char<'g>>) -> Option<Base<'g>> {
        let b = base.map(|b| b.utf8(self.cx)).unwrap_or(std::borrow::Cow::Borrowed(b""));
        let t = utf8(self.cx, tag);
        if !b.is_empty() && !t.is_empty() {
            let mut s = b.into_owned();
            s.push(b'.');
            s.extend_from_slice(&t);
            Some(Base::Utf8(s))
        } else if !t.is_empty() {
            tag.map(Base::Char)
        } else if !b.is_empty() {
            base.map(|orig| match orig {
                Base::Char(c) => Base::Char(*c),
                Base::Utf8(v) => Base::Utf8(v.clone()),
            })
        } else {
            None
        }
    }

    // R: bind.c:NewName
    fn new_name(
        &self,
        base: Option<&Base<'g>>,
        tag: Option<Char<'g>>,
        seqno: usize,
        count: usize,
    ) -> Result<Char<'g>, NeedGc> {
        let b = base.map(|b| b.utf8(self.cx)).unwrap_or(std::borrow::Cow::Borrowed(b""));
        let t = utf8(self.cx, tag);
        if !b.is_empty() {
            if !t.is_empty() {
                let mut s = b.into_owned();
                s.push(b'.');
                s.extend_from_slice(&t);
                mk_utf8(self.cx, &s)
            } else if count == 1 {
                match base.unwrap() {
                    Base::Char(c) => Ok(*c),
                    Base::Utf8(bytes) => mk_utf8(self.cx, bytes),
                }
            } else {
                let mut s = b.into_owned();
                s.extend_from_slice(seqno.to_string().as_bytes());
                mk_utf8(self.cx, &s)
            }
        } else if !t.is_empty() {
            Ok(tag.unwrap())
        } else {
            Ok(self.cx.blank_string())
        }
    }

    // R: bind.c:NewExtractNames
    fn extract(
        &mut self,
        v: Ref<'g>,
        base: Option<&Base<'g>>,
        tag: Option<Char<'g>>,
        recurse: bool,
        nd: &mut NameData,
    ) -> Result<(), NeedGc> {
        if self.stop {
            return Ok(());
        }
        let owned_base;
        let cur_base: Option<&Base<'g>>;
        let mut savecount = 0;
        let saveseqno;
        if tag.is_some() {
            owned_base = self.new_base(base, tag);
            cur_base = owned_base.as_ref();
            saveseqno = nd.seqno;
            savecount = nd.count;
            nd.count = 0;
            names_count(self.cx, v, recurse, nd);
            nd.seqno = 0;
        } else {
            cur_base = base;
            saveseqno = 0;
        }
        match v.sexptype() {
            NILSXP => {}
            LISTSXP | VECSXP | EXPRSXP => {
                for it in items(self.cx, v).unwrap() {
                    if self.stop {
                        return Ok(());
                    }
                    if recurse {
                        self.extract(it.value, cur_base, it.name, recurse, nd)?;
                    } else {
                        nd.seqno += 1;
                        if self.k >= self.start {
                            let c = self.new_name(cur_base, it.name, nd.seqno, nd.count);
                            if self.fill.put(self.k, c)? {
                                self.stop = true;
                                return Ok(());
                            }
                        }
                        self.k += 1;
                    }
                }
            }
            LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP => {
                let len = v.len().unwrap_or(0);
                if self.k + len <= self.start {
                    self.k += len;
                    nd.seqno += len;
                } else {
                    let from = self.start.saturating_sub(self.k);
                    self.k += from;
                    nd.seqno += from;
                    let names = attrib::names(v).and_then(|n| n.as_vector::<Char<'g>>());
                    for i in from..len {
                        let namei = names.map(|n| n.get(i)).filter(|c| !c.bytes().is_empty());
                        nd.seqno += 1;
                        let c = self.new_name(cur_base, namei, nd.seqno, nd.count);
                        if self.fill.put(self.k, c)? {
                            self.stop = true;
                            return Ok(());
                        }
                        self.k += 1;
                    }
                }
            }
            _ => {
                nd.seqno += 1;
                if self.k >= self.start {
                    let c = self.new_name(cur_base, None, nd.seqno, nd.count);
                    if self.fill.put(self.k, c)? {
                        self.stop = true;
                        return Ok(());
                    }
                }
                self.k += 1;
            }
        }
        if tag.is_some() {
            nd.count = savecount;
        }
        nd.seqno += saveseqno;
        Ok(())
    }
}

// R: bind.c:namesCount
fn names_count<'g>(cx: &'g Cx, v: Ref<'g>, recurse: bool, nd: &mut NameData) {
    match v.sexptype() {
        NILSXP => {}
        LISTSXP | VECSXP | EXPRSXP if recurse => {
            for it in items(cx, v).unwrap() {
                if nd.count > 1 {
                    break;
                }
                if it.name.is_none() {
                    names_count(cx, it.value, recurse, nd);
                }
            }
        }
        LISTSXP | VECSXP | EXPRSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP => {
            let n = crate::builtin::length(cx, v).unwrap_or_else(|| crate::coerce::xlength(v));
            let mut i = 0;
            while i < n && nd.count <= 1 {
                nd.count += 1;
                i += 1;
            }
        }
        _ => nd.count += 1,
    }
}

// R: bind.c:NewExtractNames
fn fill_names(cx: &mut Cx, input: BindInput<'_>, recurse: bool, n: usize, nm_out: Out<'_>) -> RResult<()> {
    cx.fill_strings(nm_out, n, |cx, fill| {
        let start = fill.start();
        let mut names = Names { cx, fill, start, k: 0, stop: false };
        match input {
            BindInput::C(_) => {
                visit_top(cx, input, &mut |it| {
                    let mut nd = NameData::default();
                    names.extract(it.value, None, it.name, recurse, &mut nd)
                })?;
            }
            BindInput::Unlist(x) if recurse => {
                let mut nd = NameData::default();
                names.extract(x.bind(cx), None, None, true, &mut nd)?;
            }
            BindInput::Unlist(_) => {
                let mut nd = NameData::default();
                visit_top(cx, input, &mut |it| names.extract(it.value, None, it.name, false, &mut nd))?;
            }
        }
        Ok(Ok(()))
    })
}

/// The result of `c()` or `unlist()` from the top-level items: GNU R's
/// shared tail of `do_c_dflt` and `do_unlist`.
///
/// `StringAnswer` and `Names` run through [`Cx::fill_strings`] and
/// `ListAnswer` through [`Cx::fill_list`], keeping the result in `out` and
/// the names vector in a scope root so collections can run inside each loop
/// with no unrooted fresh objects (`list`, `nm`, `base`).
fn bind_result(
    cx: &mut Cx,
    s: Scope<'_>,
    call: Root<'_>,
    input: BindInput<'_>,
    recurse: bool,
    usenames: bool,
    out: Out<'_>,
) -> RResult<()> {
    let d = compute_bind(cx, input, recurse, usenames);
    let ty = mode(d.flags);
    let n = d.len;
    let res = out.root();
    match ty {
        NILSXP => {
            out.set(cx, cx.nil());
            return Ok(());
        }
        STRSXP => string_answer(cx, call, input, n, d.flags == 128, out)?,
        VECSXP => list_answer(cx, input, ListKind::List, recurse, n, out)?,
        EXPRSXP => list_answer(cx, input, ListKind::Expr, recurse, n, out)?,
        _ => cx.build_with(out, |cx| match plain_answer(cx, input, ty, n) {
            Ok(r) => Ok(Built::done(r)),
            Err(Fill::Gc(e)) => Err(e),
            Err(Fill::Type(t, who)) => {
                Ok(Built::fail(Diag::error_call(Some(call), format!("type '{t}' is unimplemented in '{who}'"))))
            }
        })?,
    }
    if d.nnames && n > 0 {
        let nm = s.out(cx);
        let nm_root = nm.root();
        fill_names(cx, input, recurse, n, nm)?;
        let al =
            s.capture(cx, |cx, o| cx.build(o, |cx| cx.cons_tagged(nm_root.bind(cx), cx.nil(), cx.sym(RSym::Names))))?;
        cx.set_attrib_list(res, al);
    }
    Ok(())
}

const C: Generic = Generic::builtin("c");

fn is_c_option(cx: &Cx, args: Args<'_>, i: usize) -> bool {
    matches!(args.name(cx, i).map(|s| s.name_bytes()), Some(b"recursive" | b"use.names"))
}

// R: bind.c:do_c, do_c_dflt, c_Extract_opt
pub fn do_c(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    if args.any_package_altrep() {
        return Err(not_yet(cx, Some(call), "c() of a package ALTREP vector"));
    }
    cx.scope(|cx, s| {
        // R_listCompact(args, keep_first = TRUE): later NULLs dropped
        let args = if (1..args.len()).all(|i| args.get(cx, i).sexptype() != NILSXP) {
            args
        } else {
            let keep: Vec<usize> =
                (0..args.len()).filter(|&i| i == 0 || args.get(cx, i).sexptype() != NILSXP).collect();
            let vals: Vec<Ref<'_>> = keep.iter().map(|&i| args.get(cx, i)).collect();
            let names: Vec<Option<Sym<'_>>> = keep.iter().map(|&i| args.name(cx, i)).collect();
            s.args(cx, &vals, Some(&names))
        };
        let Dispatched::Default(out) = dispatch_or_eval(cx, &C, call, args, env, out)? else { return Ok(()) };
        // c_Extract_opt
        let mut recurse = false;
        let mut usenames = true;
        let (mut nrec, mut nuse) = (0, 0);
        for i in 0..args.len() {
            let name = args.name(cx, i).map(|s| s.name_bytes());
            match name {
                Some(b"recursive") => {
                    nrec += 1;
                    if nrec == 2 {
                        return Err(cx.error_call(Some(call), "repeated formal argument 'recursive'"));
                    }
                    let v = crate::util::as_logical(cx, args.get(cx, i));
                    if v != NA_INTEGER {
                        recurse = v != 0;
                    }
                }
                Some(b"use.names") => {
                    nuse += 1;
                    if nuse == 2 {
                        return Err(cx.error_call(Some(call), "repeated formal argument 'use.names'"));
                    }
                    let v = crate::util::as_logical(cx, args.get(cx, i));
                    if v != NA_INTEGER {
                        usenames = v != 0;
                    }
                }
                _ => {}
            }
        }
        // the answers read the elements of the lists they recurse into
        // through INTEGER, REAL, ... (the arguments themselves were
        // materialized at entry)
        if recurse {
            for i in 0..args.len() {
                if !is_c_option(cx, args, i) {
                    cx.materialize_nested(args.root(i), None)?;
                }
            }
        }
        bind_result(cx, s, call, BindInput::C(args), recurse, usenames, out)
    })
}

const UNLIST: Generic = Generic::builtin("unlist");

// R: bind.c:do_unlist
pub fn do_unlist(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("unlist", true).check_arity(cx, call, args)?;
    let Dispatched::Default(out) = dispatch_or_eval(cx, &UNLIST, call, args, env, out)? else { return Ok(()) };
    let x = args.root(0);
    let recurse = crate::util::as_bool2(cx, call, args.root(1))?;
    let usenames = crate::util::as_bool2(cx, call, args.root(2))?;
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "unlist() of a package ALTREP vector"));
    }
    if !matches!(x.bind(cx).sexptype(), NILSXP | VECSXP | LISTSXP) {
        // lenient: anything else is returned as it is
        out.set(cx, x.bind(cx));
        return Ok(());
    }
    // the answers read the elements of `x` (and with `recursive`, of the
    // lists under it) through INTEGER, REAL, ...
    cx.materialize_nested(x, if recurse { None } else { Some(1) })?;
    cx.scope(|cx, s| bind_result(cx, s, call, BindInput::Unlist(x), recurse, usenames, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{Hooks, OwnedIsolate};
    use std::cell::RefCell;

    #[derive(Default)]
    struct WarnLog(RefCell<Vec<String>>);
    robigo_rtcore::impl_rebuilt_ext!(WarnLog);

    fn record_warn(cx: &mut Cx, _call: Option<Root<'_>>, msg: &[u8]) -> RResult<()> {
        cx.ext::<WarnLog>().expect("WarnLog installed").0.borrow_mut().push(String::from_utf8_lossy(msg).into_owned());
        Ok(())
    }

    #[test]
    fn string_answer_warns_earlier_real_before_later_type_error() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.set_ext(WarnLog::default());
        cx.install_hooks(Hooks { warning: record_warn, ..Hooks::default() });
        cx.set_out_dec(b".1.");
        cx.scope(|cx, s| {
            let num = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1.5f64])?.finish().into()))).unwrap();
            let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"a")?.into()))).unwrap();
            let list = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut l = cx.alloc_vector::<Ref<'_>>(2)?;
                        l.set(0, num.bind(cx));
                        l.set(1, sym.bind(cx));
                        Ok(l.finish().into())
                    })
                })
                .unwrap();
            let nil = s.root(cx, cx.nil());
            let out = s.out(cx);
            let e = string_answer(cx, nil, BindInput::Unlist(list), 2, false, out).unwrap_err();
            let (msg, _, _) = cx.exit_objects(&e);
            let text = String::from_utf8(msg.as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec()).unwrap();
            assert_eq!(text, "type 'symbol' is unimplemented in 'StringAnswer'");
            cx.resolve_exit(e, None);
        });
        let log = cx.ext::<WarnLog>().unwrap();
        let ws = log.0.borrow();
        assert_eq!(ws.len(), 1, "expected 1 warning before error, got {ws:?}");
        assert!(ws[0].contains("more than one character wide"), "{}", ws[0]);
    }
}
