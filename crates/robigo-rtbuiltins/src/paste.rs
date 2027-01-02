//! paste.c's `.Internal(paste(list(...), sep, collapse, recycle0))` and
//! `.Internal(paste0(list(...), collapse, recycle0))`: `do_paste`, with GNU
//! R's encoding marks. Each result is built in one reused buffer and
//! interned once (docs/g3.md §7).
//!
//! GNU R stores each coerced element back into the argument list
//! (`SET_VECTOR_ELT(x, j, ...)`); here they are held in roots instead, so
//! the list an R caller passed is never changed.
use crate::coerce::{Strings, Uncoercible};
use crate::text::{to_native, to_utf8};
use crate::util::not_yet;
use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Built, Char, Cx, Diag, Encoding, Fill, NeedGc, Out, RResult, Ref, Root, View};
use robigo_text::{Enc, Str};

/// `do_paste`: `paste` (`CODE` 0, with `sep`) and `paste0` (1).
// R: paste.c:do_paste
pub fn do_paste<const CODE: u8>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    let use_sep = CODE == 0;
    let def = if use_sep { crate::row!("paste") } else { crate::row!("paste0") };
    // the arity, or one less (code byte-compiled before `recycle0`)
    let nargs = args.len();
    let correct = nargs as i32 == def.arity;
    if !correct && def.arity != nargs as i32 + 1 {
        let s = if nargs == 1 { "" } else { "s" };
        let msg = format!("{nargs} argument{s} passed to .Internal({}) which requires {}", def.name, def.arity);
        return Err(cx.error(&msg));
    }
    let x = args.root(0);
    if !matches!(x.bind(cx).sexptype(), VECSXP | EXPRSXP) {
        return Err(cx.error("invalid first argument"));
    }
    let Some(nx) = x.bind(cx).std_vector().map(|v| v.len()) else {
        return Err(not_yet(cx, Some(call), "paste() of a package ALTREP list"));
    };
    let mut recycle0 = false;
    let (sep, collapse) = if use_sep {
        let sep = args.get(cx, 1);
        match sep.as_vector::<Char<'_>>().and_then(|v| v.as_slice()).and_then(|s| s.first().copied()) {
            Some(c) if c != cx.na_string() => {
                // translateChar(sep)
                if c.enc() == Encoding::Bytes && !c.is_ascii() {
                    return Err(cx.error("translating strings with \"bytes\" encoding is not allowed"));
                }
            }
            _ => return Err(cx.error("invalid separator")),
        }
        if correct {
            recycle0 = crate::util::as_bool2(cx, call, args.root(3))?;
        }
        (Some(args.root(1)), args.root(2))
    } else {
        if correct {
            recycle0 = crate::util::as_bool2(cx, call, args.root(2))?;
        }
        (None, args.root(1))
    };
    let do_collapse = collapse.bind(cx).sexptype() != NILSXP;
    if do_collapse {
        let c = collapse.bind(cx);
        let ok = c
            .as_vector::<Char<'_>>()
            .and_then(|v| v.as_slice())
            .and_then(|s| s.first().copied())
            .is_some_and(|e| e != cx.na_string());
        if !ok {
            return Err(cx.error("invalid 'collapse' argument"));
        }
    }
    if nx == 0 {
        return zero(cx, do_collapse, out);
    }
    cx.scope(|cx, s| {
        let mut elts: Vec<Option<Root<'_>>> = Vec::with_capacity(nx);
        // Coercion-time `(OutDec, scipen)` snapshots for bare `REALSXP`
        // arguments (matching `coerceVector`'s `deferred_string` snapshot in
        // `paste.c:156`), allocated lazily only when `OutDec` warns or an S3
        // `as.character` method / warning handler mutates `OutDec` or `scipen`.
        let mut deferred_snaps: Option<Vec<Option<(robigo_rtcore::OutDec, i32)>>> = None;
        let mut any_bare_real = false;
        let (init_dec, init_scipen) = (cx.out_dec(), cx.scipen());
        // GNU R stores an object's as.character() value back into the list
        // (SET_VECTOR_ELT(x, j, ...)), whose link keeps a later method from
        // writing it in place; robigo leaves the argument as it is and links
        // the values from a list of its own, made at the first object
        let mut held: Option<Root<'_>> = None;
        let mut maxlen = 0usize;
        let mut has0 = false;
        for j in 0..nx {
            let (is_str, is_obj) = {
                let xj = elt(cx, x, j);
                (xj.sexptype() == STRSXP, xj.is_object())
            };
            let len = if is_str {
                let xj = elt(cx, x, j);
                if xj.own_class() == Some(robigo_rtcore::altrep::own::OwnClass::DeferredString) && !xj.own_is_expanded()
                {
                    let xj_r = s.root(cx, xj);
                    cx.altrep_length(xj_r)?
                } else {
                    match xj.std_vector() {
                        Some(v) => v.len(),
                        None => return Err(not_yet(cx, Some(call), "paste() of a package ALTREP character vector")),
                    }
                }
            } else if is_obj {
                let (prev_dec, prev_scipen) = (cx.out_dec(), cx.scipen());
                let xj = s.root(cx, elt(cx, x, j));
                let r = as_character(cx, s, xj, env)?;
                if any_bare_real && (*cx.out_dec() != *prev_dec || cx.scipen() != prev_scipen) {
                    backfill_bare_real_snaps(cx, x, &elts, j, nx, (prev_dec, prev_scipen), &mut deferred_snaps);
                }
                let rv = r.bind(cx);
                let len = if rv.own_class() == Some(robigo_rtcore::altrep::own::OwnClass::DeferredString)
                    && !rv.own_is_expanded()
                {
                    cx.altrep_length(r)?
                } else {
                    match rv.std_vector() {
                        Some(v) if v.sexptype() == STRSXP => v.len(),
                        Some(_) => return Err(non_string(cx, def.name)),
                        None if rv.sexptype() == STRSXP => {
                            return Err(not_yet(cx, Some(call), "paste() of a package ALTREP character vector"));
                        }
                        None => return Err(non_string(cx, def.name)),
                    }
                };
                let h = match held {
                    Some(h) => h,
                    None => {
                        let h = s.capture(cx, |cx, o| {
                            cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(nx)?.finish().into()))
                        })?;
                        held = Some(h);
                        h
                    }
                };
                cx.owned_list(h)?.set(j, r);
                elts.push(Some(r));
                len
            } else {
                let (ty, is_pkg_altrep) = {
                    let xj = elt(cx, x, j);
                    (xj.sexptype(), xj.needs_rooted_altrep())
                };
                if !is_pkg_altrep && matches!(ty, REALSXP | CPLXSXP) {
                    let has_attr = crate::attrib::has_attrib(elt(cx, x, j));
                    if ty == CPLXSXP || has_attr {
                        if cx.decimal_mark_warning(&cx.out_dec()).is_some() {
                            let (prev_dec, prev_scipen) = (cx.out_dec(), cx.scipen());
                            let xj = s.root(cx, elt(cx, x, j));
                            let r =
                                s.capture(cx, |cx, o| crate::coerce::vector::atomic_to_strings(cx, xj, false, o))?;
                            if any_bare_real && (*cx.out_dec() != *prev_dec || cx.scipen() != prev_scipen) {
                                backfill_bare_real_snaps(
                                    cx,
                                    x,
                                    &elts,
                                    j,
                                    nx,
                                    (prev_dec, prev_scipen),
                                    &mut deferred_snaps,
                                );
                            }
                            let len = r.bind(cx).len().unwrap_or(0);
                            let h = match held {
                                Some(h) => h,
                                None => {
                                    let h = s.capture(cx, |cx, o| {
                                        cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(nx)?.finish().into()))
                                    })?;
                                    held = Some(h);
                                    h
                                }
                            };
                            cx.owned_list(h)?.set(j, r);
                            elts.push(Some(r));
                            len
                        } else {
                            elt(cx, x, j).len().unwrap_or(0)
                        }
                    } else {
                        any_bare_real = true;
                        let cur_dec = cx.out_dec();
                        let cur_scipen = cx.scipen();
                        if deferred_snaps.is_some()
                            || *cur_dec != *init_dec
                            || cur_scipen != init_scipen
                            || cx.decimal_mark_warning(&cur_dec).is_some()
                        {
                            let snaps = deferred_snaps.get_or_insert_with(|| vec![None; nx]);
                            snaps[j] = Some((cur_dec, cur_scipen));
                        }
                        elt(cx, x, j).len().unwrap_or(0)
                    }
                } else {
                    if matches!(ty, VECSXP | EXPRSXP | LISTSXP | LANGSXP) {
                        let xj = s.root(cx, elt(cx, x, j));
                        cx.materialize_nested(xj, None)?;
                    }
                    match Strings::check_and_len(cx, elt(cx, x, j)) {
                        Ok(n) => n,
                        Err(e @ (Uncoercible::Type(_) | Uncoercible::Env | Uncoercible::Deparse(_))) => {
                            return Err(cx.error(&e.message()));
                        }
                        Err(Uncoercible::NotYet(what)) => return Err(not_yet(cx, Some(call), what)),
                    }
                }
            };
            if elts.len() == j {
                elts.push(None);
            }
            if recycle0 && len == 0 {
                has0 = true;
                break;
            }
            maxlen = maxlen.max(len);
        }
        if (recycle0 && has0) || maxlen == 0 {
            return zero(cx, do_collapse, out);
        }
        // R: paste.c:do_paste — expand deferred strings and bare REALSXP
        // snapshots only after zero-length/`recycle0` bailout and first-loop
        // eager coercions, and materialize CompactSeqs for slice fast paths.
        for (j, slot) in elts.iter_mut().enumerate() {
            if let Some(snap) = deferred_snaps.as_ref().and_then(|v| v[j]) {
                let xj = s.root(cx, elt(cx, x, j));
                let r =
                    s.capture(cx, |cx, o| crate::coerce::vector::atomic_to_strings_mode(cx, xj, false, Some(snap), o))?;
                let h = match held {
                    Some(h) => h,
                    None => {
                        let h = s.capture(cx, |cx, o| {
                            cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(nx)?.finish().into()))
                        })?;
                        held = Some(h);
                        h
                    }
                };
                cx.owned_list(h)?.set(j, r);
                *slot = Some(r);
            } else {
                let needs_mat = {
                    let cur = slot.map_or_else(|| elt(cx, x, j), |r| r.bind(cx));
                    cur.own_class().is_some() && !cur.own_is_expanded()
                };
                if needs_mat {
                    let r = slot.unwrap_or_else(|| s.root(cx, elt(cx, x, j)));
                    cx.materialize(r)?;
                }
            }
        }
        let too_long = || Diag::error("result would exceed 2^31-1 bytes");
        if do_collapse {
            let out = if nx == 1 && elts[0].is_none() {
                match try_collapse_fast(cx, x, collapse, out)? {
                    None => return Ok(()),
                    Some(out) => out,
                }
            } else {
                out
            };
            return cx.build_with(out, |cx| {
                let sv = paste_srcs(cx, x, &elts);
                let mut p = Pieces { pieces: Vec::new(), ans: Vec::with_capacity(maxlen) };
                if let Err(TooLong) = paste_all(cx, x, &elts, &sv, sep.map(|s| first(cx, s)), maxlen, &mut p)? {
                    return Ok(Built::fail(too_long()));
                }
                Ok(match collapse_pieces(cx, p, first(cx, collapse))? {
                    Ok(r) => Built::done(r),
                    Err(TooLong) => Built::fail(too_long()),
                })
            });
        }
        // one CHARSXP per element: a collection may run between two (the
        // arguments are in roots: `x`, and `held` for the coerced ones)
        cx.fill_strings(out, maxlen, |cx, fill| {
            let sv = paste_srcs(cx, x, &elts);
            Ok(match paste_all(cx, x, &elts, &sv, sep.map(|s| first(cx, s)), maxlen, fill)? {
                Ok(()) => Ok(()),
                Err(TooLong) => Err(too_long()),
            })
        })
    })
}

/// Outlined single-vector collapse fast path (`paste(x, collapse = ...)`).
/// Kept `#[inline(never)]` and using `cx.mk_char` so `do_paste<CODE>` stays
/// compact and `cx.mk_char_joined` keeps its single hot call site in
/// `paste_all` (critical for `e7-paste` / `d0-paste0` inlining).
#[inline(never)]
fn try_collapse_fast<'a>(cx: &mut Cx, x: Root<'_>, collapse: Root<'_>, out: Out<'a>) -> RResult<Option<Out<'a>>> {
    let fast = {
        let xv = elt(cx, x, 0).as_vector::<Char<'_>>();
        let c = first(cx, collapse);
        let na = cx.na_string();
        let utf8_loc = cx.locale().utf8;
        let is_fast = |ch: Char<'_>| {
            ch.enc() != Encoding::Bytes
                && (ch.is_ascii() || ch.enc() == Encoding::Utf8 || (ch.enc() == Encoding::Native && utf8_loc))
        };
        if let Some(v) = xv
            && let Some(slice) = v.as_slice()
            && is_fast(c)
            && slice.iter().all(|&ch| ch != na && is_fast(ch))
        {
            let mut any_utf8 = c.enc() == Encoding::Utf8;
            let cbytes = c.bytes();
            let mut total = cbytes.len().saturating_mul(slice.len().saturating_sub(1));
            for &ch in slice {
                any_utf8 |= ch.enc() == Encoding::Utf8;
                total = total.saturating_add(ch.bytes().len());
            }
            if total <= i32::MAX as usize { Some((total, any_utf8)) } else { None }
        } else {
            None
        }
    };
    let Some((total, any_utf8)) = fast else {
        return Ok(Some(out));
    };
    cx.build(out, |cx| {
        let slice = elt(cx, x, 0)
            .as_vector::<Char<'_>>()
            .and_then(|v| v.as_slice())
            .expect("x[[1]] validated as standard STRSXP");
        let cbytes = first(cx, collapse).bytes();
        let mut buf = Vec::with_capacity(total);
        for (i, &ch) in slice.iter().enumerate() {
            if i > 0 && !cbytes.is_empty() {
                buf.extend_from_slice(cbytes);
            }
            buf.extend_from_slice(ch.bytes());
        }
        let enc = if any_utf8 { Encoding::Utf8 } else { Encoding::Native };
        let ch = cx.mk_char(&buf, enc)?;
        let mut v = cx.alloc_vector::<Char<'_>>(1)?;
        v.set(0, ch);
        Ok(v.finish().into())
    })?;
    Ok(None)
}

/// `.Internal(file.path(list(...), fsep))`: the arguments' elements
/// joined by `fsep`, recycled to the longest; character(0) if any is empty.
/// Each piece is in UTF-8 in a UTF-8 locale (or when one is marked), else
/// native; "bytes" strings are an error.
// R: paste.c:do_filepath
pub fn do_filepath(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("file.path", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if !matches!(x.bind(cx).sexptype(), VECSXP | EXPRSXP) {
        return Err(cx.error("invalid first argument"));
    }
    let Some(nx) = x.bind(cx).std_vector().map(|v| v.len()) else {
        return Err(not_yet(cx, Some(call), "file.path() of a package ALTREP list"));
    };
    let empty = |cx: &mut Cx, out: Out<'_>| cx.build(out, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()));
    if nx == 0 {
        return empty(cx, out);
    }
    let sep = args.root(1);
    let sep_ok = sep.bind(cx).as_vector::<Char<'_>>().is_some_and(|v| !v.is_empty() && v.get(0) != cx.na_string());
    if !sep_ok {
        return Err(cx.error("invalid separator"));
    }
    cx.scope(|cx, s| {
        // the arguments as strings: an object through as.character(), a
        // symbol its name, anything else coerceVector(xj, STRSXP). GNU R
        // stores an object's value back into the list (SET_VECTOR_ELT),
        // whose link keeps a later method from writing it in place;
        // robigo links the values from a list of its own, as do_paste does
        let mut elts: Vec<Option<Root<'_>>> = Vec::with_capacity(nx);
        let mut deferred_snaps: Option<Vec<Option<(robigo_rtcore::OutDec, i32)>>> = None;
        let mut any_bare_real = false;
        let (init_dec, init_scipen) = (cx.out_dec(), cx.scipen());
        let mut held: Option<Root<'_>> = None;
        let mut maxlen = 0usize;
        for j in 0..nx {
            let (is_str, is_obj) = {
                let xj = elt(cx, x, j);
                (xj.sexptype() == STRSXP, xj.is_object())
            };
            let len = if is_str {
                let xj = elt(cx, x, j);
                elts.push(None);
                if xj.own_class() == Some(robigo_rtcore::altrep::own::OwnClass::DeferredString) && !xj.own_is_expanded()
                {
                    let xj_r = s.root(cx, xj);
                    cx.altrep_length(xj_r)?
                } else {
                    match xj.std_vector() {
                        Some(v) => v.len(),
                        None => {
                            return Err(not_yet(cx, Some(call), "file.path() of a package ALTREP character vector"));
                        }
                    }
                }
            } else if is_obj {
                let (prev_dec, prev_scipen) = (cx.out_dec(), cx.scipen());
                let xj = s.root(cx, elt(cx, x, j));
                let r = as_character(cx, s, xj, env)?;
                if any_bare_real && (*cx.out_dec() != *prev_dec || cx.scipen() != prev_scipen) {
                    backfill_bare_real_snaps(cx, x, &elts, j, nx, (prev_dec, prev_scipen), &mut deferred_snaps);
                }
                let rv = r.bind(cx);
                let len = if rv.own_class() == Some(robigo_rtcore::altrep::own::OwnClass::DeferredString)
                    && !rv.own_is_expanded()
                {
                    cx.altrep_length(r)?
                } else {
                    match rv.std_vector() {
                        Some(v) if v.sexptype() == STRSXP => v.len(),
                        Some(_) => return Err(non_string(cx, "file.path")),
                        None if rv.sexptype() == STRSXP => {
                            return Err(not_yet(cx, Some(call), "file.path() of a package ALTREP character vector"));
                        }
                        None => return Err(non_string(cx, "file.path")),
                    }
                };
                let h = match held {
                    Some(h) => h,
                    None => {
                        let h = s.capture(cx, |cx, o| {
                            cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(nx)?.finish().into()))
                        })?;
                        held = Some(h);
                        h
                    }
                };
                cx.owned_list(h)?.set(j, r);
                elts.push(Some(r));
                len
            } else {
                let (ty, is_pkg_altrep) = {
                    let xj = elt(cx, x, j);
                    (xj.sexptype(), xj.needs_rooted_altrep())
                };
                if !is_pkg_altrep && matches!(ty, REALSXP | CPLXSXP) {
                    let has_attr = crate::attrib::has_attrib(elt(cx, x, j));
                    if ty == CPLXSXP || has_attr {
                        if cx.decimal_mark_warning(&cx.out_dec()).is_some() {
                            let (prev_dec, prev_scipen) = (cx.out_dec(), cx.scipen());
                            let xj = s.root(cx, elt(cx, x, j));
                            let r =
                                s.capture(cx, |cx, o| crate::coerce::vector::atomic_to_strings(cx, xj, false, o))?;
                            if any_bare_real && (*cx.out_dec() != *prev_dec || cx.scipen() != prev_scipen) {
                                backfill_bare_real_snaps(
                                    cx,
                                    x,
                                    &elts,
                                    j,
                                    nx,
                                    (prev_dec, prev_scipen),
                                    &mut deferred_snaps,
                                );
                            }
                            let h = match held {
                                Some(h) => h,
                                None => {
                                    let h = s.capture(cx, |cx, o| {
                                        cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(nx)?.finish().into()))
                                    })?;
                                    held = Some(h);
                                    h
                                }
                            };
                            cx.owned_list(h)?.set(j, r);
                            elts.push(Some(r));
                            r.bind(cx).len().unwrap_or(0)
                        } else {
                            elts.push(None);
                            elt(cx, x, j).len().unwrap_or(0)
                        }
                    } else {
                        any_bare_real = true;
                        let cur_dec = cx.out_dec();
                        let cur_scipen = cx.scipen();
                        if deferred_snaps.is_some()
                            || *cur_dec != *init_dec
                            || cur_scipen != init_scipen
                            || cx.decimal_mark_warning(&cur_dec).is_some()
                        {
                            let snaps = deferred_snaps.get_or_insert_with(|| vec![None; nx]);
                            snaps[j] = Some((cur_dec, cur_scipen));
                        }
                        elts.push(None);
                        elt(cx, x, j).len().unwrap_or(0)
                    }
                } else {
                    if matches!(ty, VECSXP | EXPRSXP | LISTSXP | LANGSXP) {
                        let xj = s.root(cx, elt(cx, x, j));
                        cx.materialize_nested(xj, None)?;
                    }
                    let n = match Strings::check_and_len(cx, elt(cx, x, j)) {
                        Ok(n) => n,
                        Err(e @ (Uncoercible::Type(_) | Uncoercible::Env | Uncoercible::Deparse(_))) => {
                            return Err(cx.error(&e.message()));
                        }
                        Err(Uncoercible::NotYet(what)) => return Err(not_yet(cx, Some(call), what)),
                    };
                    elts.push(None);
                    n
                }
            };
            if len == 0 {
                return empty(cx, out);
            }
            maxlen = maxlen.max(len);
        }
        // R: paste.c:do_filepath — expand deferred strings and bare REALSXP
        // snapshots only after confirming every argument is non-empty.
        for (j, slot) in elts.iter_mut().enumerate() {
            if let Some(snap) = deferred_snaps.as_ref().and_then(|v| v[j]) {
                let xj = s.root(cx, elt(cx, x, j));
                let r =
                    s.capture(cx, |cx, o| crate::coerce::vector::atomic_to_strings_mode(cx, xj, false, Some(snap), o))?;
                let h = match held {
                    Some(h) => h,
                    None => {
                        let h = s.capture(cx, |cx, o| {
                            cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(nx)?.finish().into()))
                        })?;
                        held = Some(h);
                        h
                    }
                };
                cx.owned_list(h)?.set(j, r);
                *slot = Some(r);
            } else {
                let needs_mat = {
                    let cur = slot.map_or_else(|| elt(cx, x, j), |r| r.bind(cx));
                    cur.own_class().is_some() && !cur.own_is_expanded()
                };
                if needs_mat {
                    let r = slot.unwrap_or_else(|| s.root(cx, elt(cx, x, j)));
                    cx.materialize(r)?;
                }
            }
        }
        let loc = cx.locale();
        let utf8_locale = loc.utf8;
        // the pieces' bytes, element by element; whether element i is UTF-8
        let mut joined: Vec<(Vec<u8>, bool)> = Vec::with_capacity(maxlen);
        let bytes_found = {
            let cx = &*cx;
            let sv: Vec<Strings<'_>> = (0..nx)
                .map(|j| {
                    let e = elts[j].map_or_else(|| elt(cx, x, j), |r| r.bind(cx));
                    Strings::of(cx, e).expect("robigo: checked before")
                })
                .collect();
            let bytes_found = sv.iter().any(|v| (0..v.len()).any(|i| v.get(i).is_some_and(|t| t.enc() == Enc::Bytes)));
            let csep = first(cx, sep).bytes().to_vec();
            for i in (0..maxlen).take_while(|_| !bytes_found) {
                // (latin1locale is not modelled)
                let use_utf8 = utf8_locale
                    || sv.iter().any(|v| {
                        let t = v.get_or_na(i % v.len());
                        matches!(t.enc(), Enc::Utf8 | Enc::Latin1)
                    });
                let mut buf = Vec::new();
                for (j, v) in sv.iter().enumerate() {
                    let t = v.get_or_na(i % v.len());
                    // trCharUTF8 / translateCharFP ("bytes" was refused)
                    let piece = if use_utf8 { to_utf8(t, loc) } else { to_native(t, loc) };
                    buf.extend_from_slice(&piece.expect("robigo: no bytes string"));
                    if j != nx - 1 {
                        buf.extend_from_slice(&csep);
                    }
                }
                joined.push((buf, use_utf8));
            }
            bytes_found
        };
        if bytes_found {
            return Err(cx.error("strings with \"bytes\" encoding are not allowed"));
        }
        cx.build(out, |cx| {
            let mut ans = cx.alloc_vector::<Char<'_>>(maxlen)?;
            for (i, (b, u)) in joined.iter().enumerate() {
                ans.set(i, cx.mk_char(b, if *u { Encoding::Utf8 } else { Encoding::Native })?);
            }
            Ok(ans.finish().into())
        })
    })
}

fn zero(cx: &mut Cx, collapse: bool, out: Out<'_>) -> RResult<()> {
    cx.build(out, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(collapse as usize)?;
        if collapse {
            v.set(0, cx.blank_string());
        }
        Ok(v.finish().into())
    })
}

fn non_string(cx: &mut Cx, name: &str) -> robigo_rtcore::RError {
    cx.error(&format!("non-string argument to .Internal({name})"))
}

fn elt<'g>(cx: &'g Cx, x: Root<'_>, j: usize) -> Ref<'g> {
    match x.bind(cx).view() {
        View::List(v) | View::Expr(v) => v.get(j),
        _ => unreachable!("robigo: checked to be a list"),
    }
}

fn as_character<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, xj: Root<'_>, env: Root<'_>) -> RResult<Root<'s>> {
    let call = s.capture(cx, |cx, out| cx.build(out, |cx| cx.lang2(cx.sym(RSym::AsCharacter).into(), xj.bind(cx))))?;
    s.capture(cx, |cx, out| cx.eval(call, env, out))
}

/// Record `(dec, scipen)` for every earlier bare `REALSXP` argument `k < upto`
/// that has not yet captured a snapshot, preserving GNU R's first-loop
/// `deferred_string` snapshot when a later S3 `as.character` method or warning
/// handler mutates `options(OutDec = ...)` / `options(scipen = ...)`.
#[cold]
#[inline(never)]
fn backfill_bare_real_snaps(
    cx: &Cx,
    x: Root<'_>,
    elts: &[Option<Root<'_>>],
    upto: usize,
    nx: usize,
    snap: (robigo_rtcore::OutDec, i32),
    deferred_snaps: &mut Option<Vec<Option<(robigo_rtcore::OutDec, i32)>>>,
) {
    let snaps = deferred_snaps.get_or_insert_with(|| vec![None; nx]);
    for (k, slot) in elts.iter().enumerate().take(upto) {
        if slot.is_none() && snaps[k].is_none() {
            let xk = elt(cx, x, k);
            if !xk.is_object()
                && !xk.needs_rooted_altrep()
                && xk.sexptype() == REALSXP
                && !crate::attrib::has_attrib(xk)
            {
                snaps[k] = Some(snap);
            }
        }
    }
}

fn first<'g>(cx: &'g Cx, r: Root<'_>) -> Char<'g> {
    r.bind(cx).as_vector::<Char<'_>>().unwrap().get(0)
}

fn known(s: Str<'_>) -> bool {
    matches!(s.enc(), Enc::Latin1 | Enc::Utf8)
}

fn mark(enc: Enc) -> Encoding {
    match enc {
        Enc::Native => Encoding::Native,
        Enc::Utf8 => Encoding::Utf8,
        Enc::Latin1 => Encoding::Latin1,
        Enc::Bytes => Encoding::Bytes,
    }
}

enum PasteSrc<'g> {
    Chars(&'g [Char<'g>], Char<'g>),
    One(Char<'g>),
    Static(Vec<u8>),
    Int(&'g [i32]),
    Real(&'g [f64]),
    Lgl(&'g [robigo_rtcore::Lgl]),
    Raw(&'g [u8]),
    Empty,
    Other,
}

impl<'g> PasteSrc<'g> {
    fn of(cx: &'g Cx, e: Ref<'g>) -> Self {
        match e.view() {
            View::Str(v) => match v.as_slice() {
                Some([]) => PasteSrc::Empty,
                Some(s) => PasteSrc::Chars(s, cx.na_string()),
                None => PasteSrc::Other,
            },
            View::Null => PasteSrc::Empty,
            View::Sym(s) => PasteSrc::One(s.name(cx)),
            View::Int(v) => match v.dataptr_or_null() {
                Some([]) => PasteSrc::Empty,
                Some(&[x]) => {
                    let mut b = Vec::with_capacity(12);
                    if !crate::coerce::int_string(&mut b, x) {
                        b.extend_from_slice(b"NA");
                    }
                    PasteSrc::Static(b)
                }
                Some(s) => PasteSrc::Int(s),
                None => PasteSrc::Other,
            },
            View::Real(v) => match v.dataptr_or_null() {
                Some([]) => PasteSrc::Empty,
                Some(&[x]) => {
                    let dec = cx.out_dec();
                    if dec.is_ascii() {
                        let mut b = Vec::with_capacity(24);
                        if !crate::coerce::real_string_scipen(&mut b, x, &dec, cx.scipen()) {
                            b.extend_from_slice(b"NA");
                        }
                        PasteSrc::Static(b)
                    } else {
                        PasteSrc::Other
                    }
                }
                Some(s) => PasteSrc::Real(s),
                None => PasteSrc::Other,
            },
            View::Lgl(v) => match v.as_slice() {
                Some([]) => PasteSrc::Empty,
                Some(s) => PasteSrc::Lgl(s),
                None => PasteSrc::Other,
            },
            View::Raw(v) => match v.as_slice() {
                Some([]) => PasteSrc::Empty,
                Some(s) => PasteSrc::Raw(s),
                None => PasteSrc::Other,
            },
            _ => PasteSrc::Other,
        }
    }

    fn is_all_ascii(&self, dec_ascii: bool) -> bool {
        match self {
            PasteSrc::Chars(s, na) => s.iter().all(|&c| c == *na || c.is_ascii()),
            PasteSrc::One(c) => c.is_ascii(),
            PasteSrc::Static(_) | PasteSrc::Int(_) | PasteSrc::Lgl(_) | PasteSrc::Raw(_) | PasteSrc::Empty => true,
            PasteSrc::Real(_) => dec_ascii,
            PasteSrc::Other => false,
        }
    }

    #[inline(always)]
    fn push_ascii(&self, i: usize, dec: &[u8], scipen: i32, buf: &mut Vec<u8>) {
        match self {
            PasteSrc::Chars(s, na) => {
                let c = s[if s.len() == 1 { 0 } else { i % s.len() }];
                if c == *na {
                    buf.extend_from_slice(b"NA");
                } else {
                    buf.extend_from_slice(c.bytes());
                }
            }
            PasteSrc::One(c) => buf.extend_from_slice(c.bytes()),
            PasteSrc::Static(b) => buf.extend_from_slice(b),
            PasteSrc::Int(s) => {
                let v = s[if s.len() == 1 { 0 } else { i % s.len() }];
                if !crate::coerce::int_string(buf, v) {
                    buf.extend_from_slice(b"NA");
                }
            }
            PasteSrc::Real(s) => {
                let v = s[if s.len() == 1 { 0 } else { i % s.len() }];
                if !crate::coerce::real_string_scipen(buf, v, dec, scipen) {
                    buf.extend_from_slice(b"NA");
                }
            }
            PasteSrc::Lgl(s) => {
                let v = s[if s.len() == 1 { 0 } else { i % s.len() }].0;
                buf.extend_from_slice(crate::coerce::lgl_string(v).unwrap_or(b"NA"));
            }
            PasteSrc::Raw(s) => {
                let v = s[if s.len() == 1 { 0 } else { i % s.len() }];
                crate::coerce::raw_string(buf, v);
            }
            PasteSrc::Empty => {}
            PasteSrc::Other => unreachable!("Other is never all_ascii"),
        }
    }
}

fn paste_srcs<'a>(cx: &'a Cx, x: Root<'_>, elts: &[Option<Root<'_>>]) -> Vec<PasteSrc<'a>> {
    (0..elts.len())
        .map(|j| {
            let e = elts[j].map_or_else(|| elt(cx, x, j), |r| r.bind(cx));
            PasteSrc::of(cx, e)
        })
        .collect()
}

fn strings_of<'a>(cx: &'a Cx, x: Root<'_>, elts: &[Option<Root<'_>>]) -> Vec<Strings<'a>> {
    (0..elts.len())
        .map(|j| {
            let e = elts[j].map_or_else(|| elt(cx, x, j), |r| r.bind(cx));
            Strings::of(cx, e).expect("robigo: checked before")
        })
        .collect()
}

struct TooLong;

/// Where [`paste_all`] puts each element, joined in a buffer: interned
/// into the result (without `collapse`: [`Fill`]), or kept for the
/// collapse ([`Pieces`]). Only the `Fill` can stop the loop for a
/// collection: the collapse keeps its texts in Rust memory and allocates
/// its one result at the end, so `paste(..., collapse =)` runs its loop in
/// one interval, allocating no R object per element.
trait PasteOut<'g> {
    fn start(&self) -> usize;
    /// Element `i`, its bytes, whether ASCII, and its mark. True: stop the
    /// loop (a collection or an interrupt is due).
    fn put(&mut self, cx: &'g Cx, i: usize, buf: &[u8], ascii: bool, enc: Enc) -> Result<bool, NeedGc>;
}

impl<'g> PasteOut<'g> for Fill<'g> {
    #[inline(always)]
    fn start(&self) -> usize {
        Fill::start(self)
    }
    #[inline(always)]
    fn put(&mut self, cx: &'g Cx, i: usize, buf: &[u8], ascii: bool, enc: Enc) -> Result<bool, NeedGc> {
        // (the pieces are CHARSXPs' and coerced texts: no NUL)
        Fill::put(self, i, cx.mk_char_joined(buf, ascii, mark(enc)))
    }
}

struct Pieces {
    pieces: Vec<u8>,
    ans: Vec<(usize, Enc)>,
}

impl<'g> PasteOut<'g> for Pieces {
    #[inline(always)]
    fn start(&self) -> usize {
        0
    }
    #[inline(always)]
    fn put(&mut self, _cx: &'g Cx, _i: usize, buf: &[u8], _ascii: bool, enc: Enc) -> Result<bool, NeedGc> {
        self.pieces.extend_from_slice(buf);
        self.ans.push((self.pieces.len(), enc));
        Ok(false)
    }
}

/// The pasting of `do_paste` (under `&Cx`: nothing here can fail but the
/// allocation): the elements from `out.start()` on, each joined in one
/// reused buffer and given to `out` (which may stop the loop for a
/// collection: [`Cx::fill_strings`] runs it again from there).
// R: paste.c:do_paste
fn paste_all<'g, O: PasteOut<'g>>(
    cx: &'g Cx,
    x: Root<'_>,
    elts: &[Option<Root<'_>>],
    srcs: &[PasteSrc<'g>],
    sep: Option<Char<'_>>,
    maxlen: usize,
    out: &mut O,
) -> Result<Result<(), TooLong>, NeedGc> {
    let nx = srcs.len();
    let dec = cx.out_dec();
    let dec_ascii = dec.is_ascii();
    let sep_ascii = sep.is_none_or(|s| s.is_ascii());
    if sep_ascii && srcs.iter().all(|s| s.is_all_ascii(dec_ascii)) {
        let csep: &[u8] = sep.map_or(&[], |s| s.bytes());
        let mut buf = Vec::with_capacity(64);
        let scipen = cx.scipen();
        for i in out.start()..maxlen {
            buf.clear();
            for (j, src) in srcs.iter().enumerate() {
                src.push_ascii(i, &dec, scipen, &mut buf);
                if !csep.is_empty() && j != nx - 1 {
                    buf.extend_from_slice(csep);
                }
            }
            if buf.len() > i32::MAX as usize {
                return Ok(Err(TooLong));
            }
            if out.put(cx, i, &buf, true, Enc::Native)? {
                return Ok(Ok(()));
            }
        }
        return Ok(Ok(()));
    }
    let sv = strings_of(cx, x, elts);
    let loc = cx.locale();
    let sep = sep.map(crate::coerce::text);
    // (translateChar(sep) was checked; a sep needs none in a UTF-8 locale
    // unless latin1, which is translated per use below)
    let csep_native = sep.map(|s| to_native(s, loc).expect("robigo: sep checked")).unwrap_or_default();
    let sepw = if sep.is_some() { csep_native.len() } else { 0 };
    let (sep_ascii, sep_known, sep_utf8, sep_bytes) = match sep {
        Some(s) => (s.is_ascii(), known(s), s.enc() == Enc::Utf8, s.enc() == Enc::Bytes),
        None => (true, false, false, false),
    };
    let known_utf8 = loc.utf8;
    let mut buf = Vec::new();
    let mut pcs: Vec<Option<(Str<'_>, bool)>> = Vec::with_capacity(nx);
    for i in out.start()..maxlen {
        let (mut any_known, mut all_known, mut use_utf8, mut use_bytes) = (false, true, false, false);
        if nx > 1 {
            all_known = sep_known || sep_ascii;
            any_known = sep_known;
            use_utf8 = sep_utf8;
            use_bytes = sep_bytes;
        }
        pcs.clear();
        for s in &sv {
            let k = s.len();
            pcs.push((k > 0).then(|| s.get_or_na_ascii(i % k)));
            if let Some(Some((cs, _))) = pcs.last() {
                use_utf8 |= cs.enc() == Enc::Utf8;
                use_bytes |= cs.enc() == Enc::Bytes;
            }
        }
        if use_bytes {
            use_utf8 = false;
        }
        buf.clear();
        // whether every piece and separator added is ASCII, so the result
        // is (an ASCII text is the same in every encoding, and is never
        // ENC_KNOWN: the marks below are unchanged by it)
        let mut ascii = true;
        for (j, p) in pcs.iter().enumerate() {
            if let Some((cs, cs_ascii)) = *p {
                if cs_ascii {
                    buf.extend_from_slice(cs.bytes());
                } else {
                    ascii = false;
                    if use_utf8 {
                        buf.extend_from_slice(&to_utf8(cs, loc).expect("robigo: no bytes when use_UTF8"));
                    } else {
                        if use_bytes {
                            buf.extend_from_slice(cs.bytes());
                        } else {
                            buf.extend_from_slice(&to_native(cs, loc).expect("robigo: no bytes element here"));
                        }
                        all_known = all_known && known(cs);
                        any_known = any_known || known(cs);
                    }
                }
            }
            if sepw != 0 && j != nx - 1 {
                let sep = sep.unwrap();
                ascii &= sep_ascii;
                if use_utf8 {
                    buf.extend_from_slice(&to_utf8(sep, loc).expect("robigo: sep checked"));
                } else {
                    buf.extend_from_slice(&csep_native);
                }
            }
        }
        // (a translation of a non-ASCII piece may come out ASCII: an
        // escape in a non-UTF-8 locale)
        let ascii = ascii || buf.is_ascii();
        if buf.len() > i32::MAX as usize {
            return Ok(Err(TooLong));
        }
        let enc = if use_utf8 {
            Enc::Utf8
        } else if use_bytes {
            Enc::Bytes
        } else if any_known && all_known && known_utf8 {
            Enc::Utf8
        } else {
            Enc::Native
        };
        // mkCharCE: ASCII carries no mark
        let enc = if ascii { Enc::Native } else { enc };
        if out.put(cx, i, &buf, ascii, enc)? {
            return Ok(Ok(()));
        }
    }
    Ok(Ok(()))
}

// R: paste.c:do_paste
fn collapse_pieces<'g>(cx: &'g Cx, p: Pieces, collapse: Char<'_>) -> Result<Result<Ref<'g>, TooLong>, NeedGc> {
    let loc = cx.locale();
    let known_utf8 = loc.utf8;
    let Pieces { pieces, ans } = p;
    let mut buf = Vec::new();
    let elt = |i: usize| -> (&[u8], Enc) {
        let start = if i == 0 { 0 } else { ans[i - 1].0 };
        (&pieces[start..ans[i].0], ans[i].1)
    };
    // collapse
    let sep = crate::coerce::text(collapse);
    let mut use_utf8 = sep.enc() == Enc::Utf8;
    let mut use_bytes = sep.enc() == Enc::Bytes;
    for i in 0..ans.len() {
        let (b, e) = elt(i);
        let el = Str::new(b, e);
        use_utf8 |= el.enc() == Enc::Utf8;
        use_bytes |= el.enc() == Enc::Bytes;
    }
    let csep: Vec<u8> = if use_bytes {
        use_utf8 = false;
        sep.bytes().to_vec()
    } else if use_utf8 {
        to_utf8(sep, loc).expect("robigo: not bytes").into_owned()
    } else {
        to_native(sep, loc).expect("robigo: not bytes").into_owned()
    };
    let mut any_known = known(sep);
    let mut all_known = any_known || sep.is_ascii();
    buf.clear();
    for i in 0..ans.len() {
        let (b, e) = elt(i);
        if i > 0 {
            buf.extend_from_slice(&csep);
        }
        let el = Str::new(b, e);
        if use_utf8 {
            buf.extend_from_slice(&to_utf8(el, loc).expect("robigo: not bytes"));
        } else {
            buf.extend_from_slice(b);
        }
        all_known = all_known && (el.is_ascii() || known(el));
        any_known = any_known || known(el);
        if buf.len() > i32::MAX as usize {
            return Ok(Err(TooLong));
        }
    }
    let enc = if use_utf8 {
        Enc::Utf8
    } else if use_bytes {
        Enc::Bytes
    } else if any_known && all_known && known_utf8 {
        Enc::Utf8
    } else {
        Enc::Native
    };
    let enc = if buf.is_ascii() { Enc::Native } else { enc };
    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
    v.set(0, cx.mk_char(&buf, mark(enc))?);
    Ok(Ok(v.finish().into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{Hooks, Lgl, OwnedIsolate, Rcomplex};
    use std::cell::RefCell;

    struct WarnLog {
        warns: RefCell<Vec<String>>,
        reset_outdec: bool,
    }
    robigo_rtcore::impl_rebuilt_ext!(WarnLog);

    fn record_warning(cx: &mut Cx, _call: Option<Root<'_>>, msg: &[u8]) -> RResult<()> {
        let reset = {
            let log = cx.ext::<WarnLog>().expect("WarnLog installed");
            log.warns.borrow_mut().push(String::from_utf8_lossy(msg).into_owned());
            log.reset_outdec
        };
        if reset {
            cx.set_out_dec(b".");
        }
        Ok(())
    }

    fn eval_mutating_outdec(cx: &mut Cx, _expr: Root<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
        cx.set_out_dec(b",");
        cx.build(out, |cx| cx.mk_string(b"x", Encoding::Native))
    }

    fn setup(iso: &mut OwnedIsolate, reset_on_warn: bool) {
        let cx = iso.cx();
        cx.set_ext(WarnLog { warns: RefCell::new(Vec::new()), reset_outdec: reset_on_warn });
        cx.install_hooks(Hooks { warning: record_warning, ..Hooks::default() });
    }

    #[test]
    fn paste0_deferred_string_recycle0_emits_no_warnings() {
        let mut iso = OwnedIsolate::new();
        setup(&mut iso, false);
        let cx = iso.cx();
        cx.set_out_dec(b".1.");
        cx.scope(|cx, s| {
            let r = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1.5f64])?.finish().into()))).unwrap();
            let ds = s.capture(cx, |cx, o| cx.new_deferred_string(r, o)).unwrap();
            let empty =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()))).unwrap();
            let list = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut l = cx.alloc_vector::<Ref<'_>>(2)?;
                        l.set(0, ds.bind(cx));
                        l.set(1, empty.bind(cx));
                        Ok(l.finish().into())
                    })
                })
                .unwrap();
            let nil = s.root(cx, cx.nil());
            let t = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl::TRUE])?.finish().into()))).unwrap();
            let args = s.args(cx, &[list.bind(cx), nil.bind(cx), t.bind(cx)], None);
            let out = s.capture(cx, |cx, o| do_paste::<1>(cx, nil, args, nil, o)).unwrap();
            assert_eq!(out.bind(cx).len(), Some(0));
            assert!(!ds.bind(cx).own_is_expanded());
        });
        assert!(cx.ext::<WarnLog>().unwrap().warns.borrow().is_empty());
    }

    #[test]
    fn filepath_deferred_string_empty_emits_no_warnings() {
        let mut iso = OwnedIsolate::new();
        setup(&mut iso, false);
        let cx = iso.cx();
        cx.set_out_dec(b".1.");
        cx.scope(|cx, s| {
            let r = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1.5f64])?.finish().into()))).unwrap();
            let ds = s.capture(cx, |cx, o| cx.new_deferred_string(r, o)).unwrap();
            let empty =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()))).unwrap();
            let list = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut l = cx.alloc_vector::<Ref<'_>>(2)?;
                        l.set(0, ds.bind(cx));
                        l.set(1, empty.bind(cx));
                        Ok(l.finish().into())
                    })
                })
                .unwrap();
            let sep = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"/", Encoding::Native))).unwrap();
            let nil = s.root(cx, cx.nil());
            let args = s.args(cx, &[list.bind(cx), sep.bind(cx)], None);
            let out = s.capture(cx, |cx, o| do_filepath(cx, nil, args, nil, o)).unwrap();
            assert_eq!(out.bind(cx).len(), Some(0));
            assert!(!ds.bind(cx).own_is_expanded());
        });
        assert!(cx.ext::<WarnLog>().unwrap().warns.borrow().is_empty());
    }

    #[test]
    fn paste0_warns_eager_complex_before_deferred_string() {
        let mut iso = OwnedIsolate::new();
        setup(&mut iso, false);
        let cx = iso.cx();
        cx.scope(|cx, s| {
            cx.set_out_dec(b"");
            let r = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1.5f64])?.finish().into()))).unwrap();
            let ds = s.capture(cx, |cx, o| cx.new_deferred_string(r, o)).unwrap();
            cx.set_out_dec(b".1.");
            let z = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| Ok(cx.alloc_copy(&[Rcomplex { r: 1.5, i: 2.5 }])?.finish().into()))
                })
                .unwrap();
            let list = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut l = cx.alloc_vector::<Ref<'_>>(2)?;
                        l.set(0, ds.bind(cx));
                        l.set(1, z.bind(cx));
                        Ok(l.finish().into())
                    })
                })
                .unwrap();
            let nil = s.root(cx, cx.nil());
            let f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl::FALSE])?.finish().into()))).unwrap();
            let args = s.args(cx, &[list.bind(cx), nil.bind(cx), f.bind(cx)], None);
            let out = s.capture(cx, |cx, o| do_paste::<1>(cx, nil, args, nil, o)).unwrap();
            let got = out.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec();
            assert_eq!(got, b"151.1.5+2.1.5i");
        });
        let log = cx.ext::<WarnLog>().unwrap();
        let ws = log.warns.borrow();
        assert_eq!(ws.len(), 3, "got {ws:?}");
        assert!(ws[0].contains("more than"), "{}", ws[0]);
        assert!(ws[1].contains("more than"), "{}", ws[1]);
        assert!(ws[2].contains("less than"), "{}", ws[2]);
    }

    #[test]
    fn paste0_bare_real_keeps_snapshot_outdec_on_warning_mutation() {
        let mut iso = OwnedIsolate::new();
        setup(&mut iso, true);
        let cx = iso.cx();
        cx.set_out_dec(b".1.");
        cx.scope(|cx, s| {
            let r =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1.5f64, 2.5f64])?.finish().into()))).unwrap();
            let list = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut l = cx.alloc_vector::<Ref<'_>>(1)?;
                        l.set(0, r.bind(cx));
                        Ok(l.finish().into())
                    })
                })
                .unwrap();
            let nil = s.root(cx, cx.nil());
            let f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl::FALSE])?.finish().into()))).unwrap();
            let args = s.args(cx, &[list.bind(cx), nil.bind(cx), f.bind(cx)], None);
            let out = s.capture(cx, |cx, o| do_paste::<1>(cx, nil, args, nil, o)).unwrap();
            let sv = out.bind(cx).as_vector::<Char<'_>>().unwrap();
            assert_eq!(sv.get(0).bytes(), b"1.1.5");
            assert_eq!(sv.get(1).bytes(), b"2.1.5");
        });
        assert_eq!(cx.ext::<WarnLog>().unwrap().warns.borrow().len(), 2);
    }

    #[test]
    fn paste_bare_real_keeps_non_warning_outdec_when_s3_method_mutates() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.install_hooks(Hooks { eval: eval_mutating_outdec, ..Hooks::default() });
        cx.set_out_dec(b".");
        cx.scope(|cx, s| {
            let r = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1.5f64])?.finish().into()))).unwrap();
            let obj = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1.0f64])?.finish().into()))).unwrap();
            let cls = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"c", Encoding::Native))).unwrap();
            crate::attrib::set::set_attrib(cx, obj, b"class", cls).unwrap();
            let list = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut l = cx.alloc_vector::<Ref<'_>>(2)?;
                        l.set(0, r.bind(cx));
                        l.set(1, obj.bind(cx));
                        Ok(l.finish().into())
                    })
                })
                .unwrap();
            let sep = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b" ", Encoding::Native))).unwrap();
            let nil = s.root(cx, cx.nil());
            let f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl::FALSE])?.finish().into()))).unwrap();
            let args = s.args(cx, &[list.bind(cx), sep.bind(cx), nil.bind(cx), f.bind(cx)], None);
            let out = s.capture(cx, |cx, o| do_paste::<0>(cx, nil, args, nil, o)).unwrap();
            let sv = out.bind(cx).as_vector::<Char<'_>>().unwrap();
            assert_eq!(sv.get(0).bytes(), b"1.5 x");
            assert_eq!(&*cx.out_dec(), b",");
        });
    }
}
