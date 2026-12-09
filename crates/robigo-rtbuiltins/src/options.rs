//! options.c: the option list `.Options` (a tagged pairlist bound in base),
//! `.Internal(options(...))` and `.Internal(getOption(x))`.
//!
//! [`init_options`] is `InitOptions`: the 31 options it sets, in its order,
//! from the C state where GNU R has one (`R_NoEcho`, `R_Quiet`, the error
//! reports' settings, ...) and from `R_KEEP_PKG_SOURCE`,
//! `R_KEEP_PKG_PARSE_DATA` and `R_C_BOUNDS_CHECK`. The rest of an Rscript's
//! initial list is the system profile's (`Common.R`'s `warn`, `scipen`,
//! `defaultPackages`, ..., `Rprofile.unix`'s `papersize`, `browser`,
//! `useFancyQuotes`, ...), which the start runs from the tree; without a
//! profile they are unset, as in GNU R.
//!
//! Options robigo-rt does not honor yet ([`UNHONORED`]: `verbose` and
//! `warnPartialMatchDollar`) cannot be set: GNU R's checks of the value
//! run, then "not implemented yet". `width`, `digits`, `max.print` and
//! `deparse.cutoff` are read where GNU R reads them (robigo-rt's
//! `PrintInit`).
//!
//! GNU R changes `.Options` in place (`SETCAR`, `SETCDR`); here an
//! assignment rebinds `.Options` to an updated copy of the list, which
//! differs only for code that holds the old list itself.

use crate::attrib::{Attr, Attrs};
use crate::coerce::vector::{NA_INTEGER, as_integer, as_logical};
use crate::util::not_yet;
use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Lgl, NeedGc, Out, RResult, Ref, Root, Sym, View};

/// An option's initial value.
enum Init {
    Str(&'static [u8]),
    Int(i32),
    Lgl(i32),
}

/// Whether the environment variable `var` is `yes` (`getenv(var)` and
/// `strcmp(p, "yes") == 0`).
fn env_yes(var: &str) -> i32 {
    std::env::var_os(var).is_some_and(|v| v == "yes") as i32
}

/// `InitOptions()`'s list, in its order, with the values it reads from the
/// C state and the environment now.
// R: options.c:InitOptions
fn init_list(cx: &Cx) -> [(&'static str, Init); 31] {
    let r = cx.report_options();
    let keep_source = env_yes("R_KEEP_PKG_SOURCE");
    [
        ("prompt", Init::Str(b"> ")),
        ("continue", Init::Str(b"+ ")),
        ("expressions", Init::Int(cx.expressions())),
        ("width", Init::Int(80)),
        ("deparse.cutoff", Init::Int(60)),
        ("digits", Init::Int(7)),
        ("echo", Init::Lgl(!cx.no_echo() as i32)),
        ("quiet", Init::Lgl(cx.quiet() as i32)),
        // R_Verbose: R_DefParams' FALSE (robigo-rt refuses --verbose and
        // options(verbose = ), so it is never set)
        ("verbose", Init::Lgl(0)),
        // no checking
        ("check.bounds", Init::Lgl(0)),
        // R_KeepSource (keep.source is overridden in Common.R)
        ("keep.source", Init::Lgl(keep_source)),
        ("keep.source.pkgs", Init::Lgl(keep_source)),
        ("keep.parse.data", Init::Lgl(1)),
        ("keep.parse.data.pkgs", Init::Lgl(env_yes("R_KEEP_PKG_PARSE_DATA"))),
        ("warning.length", Init::Int(r.warn_length.get() as i32)),
        ("nwarnings", Init::Int(cx.nwarnings() as i32)),
        // OutDec
        ("OutDec", Init::Str(b".")),
        // R_CBoundsCheck
        ("CBoundsCheck", Init::Lgl(env_yes("R_C_BOUNDS_CHECK"))),
        // R_Matprod: MATPROD_DEFAULT
        ("matprod", Init::Str(b"default")),
        // R_PCRE_study: -2 (HAVE_PCRE2), FALSE
        ("PCRE_study", Init::Lgl(0)),
        ("PCRE_use_JIT", Init::Lgl(1)),
        ("PCRE_limit_recursion", Init::Lgl(i32::MIN)),
        ("max.contour.segments", Init::Int(25000)),
        ("warnPartialMatchDollar", Init::Lgl(0)),
        ("warnPartialMatchArgs", Init::Lgl(cx.warn_partial_match_args() as i32)),
        ("warnPartialMatchAttr", Init::Lgl(cx.warn_partial_match_attr() as i32)),
        ("showWarnCalls", Init::Lgl(r.show_warn_calls.get() as i32)),
        ("showErrorCalls", Init::Lgl(r.show_error_calls.get() as i32)),
        ("showNCalls", Init::Int(r.n_show_calls.get() as i32)),
        // R_DisableNLinBrowser
        ("browserNLdisabled", Init::Lgl(0)),
        // HAVE_RL_COMPLETION_MATCHES (the oracle build has readline): the
        // value from Rf_initialize_R
        ("rl_word_breaks", Init::Str(b" \t\n\"\\'`><=;,|&{()}")),
    ]
}

/// The `.Options` symbol.
fn options_sym(cx: &Cx) -> Result<Sym<'_>, NeedGc> {
    cx.install(b".Options")
}

/// Bind `.Options` in base to `InitOptions()`' list ([`init_list`]).
// R: options.c:InitOptions
pub fn init_options(cx: &mut Cx) -> RResult<()> {
    cx.scope(|cx, s| {
        let l = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut head = cx.nil();
                for (name, init) in init_list(cx).iter().rev() {
                    let v: Ref<'_> = match init {
                        Init::Str(b) => cx.mk_string(b, Encoding::Native)?,
                        Init::Int(i) => cx.alloc_copy(&[*i])?.finish().into(),
                        // ScalarLogical: the shared value
                        Init::Lgl(i) => cx.logical_value(*i),
                    };
                    head = cx.cons_tagged(v, head, cx.install(name.as_bytes())?)?;
                }
                Ok(head)
            })
        })?;
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(options_sym(cx)?.into())))?;
        let base = s.root(cx, cx.base_env());
        cx.define_var(sym, l, base)
    })
}

/// The option list (`SYMVALUE(.Options)`), rooted in `s`.
fn options_list<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>) -> RResult<Root<'s>> {
    let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(options_sym(cx)?.into())))?;
    let base = s.root(cx, cx.base_env());
    let l = s.capture(cx, |cx, o| cx.find_var_in_frame3(base, sym, true, o))?;
    let v = l.bind(cx);
    if !(v.sexptype() == LISTSXP || v.sexptype() == NILSXP) {
        return Err(cx.error("corrupted options list"));
    }
    Ok(l)
}

/// `FindTaggedItem(lst, tag)`'s value: None when there is no such option.
// R: options.c:FindTaggedItem, GetOption1
fn find<'g>(cx: &'g Cx, l: Ref<'g>, name: &[u8]) -> Result<Option<Ref<'g>>, String> {
    let _ = cx;
    let mut c = l.as_cons();
    while let Some(cell) = c {
        if cell.tag().as_sym().is_some_and(|t| t.name_bytes() == name) {
            if cell.car().sexptype() == NILSXP {
                return Err(format!("option {} has NULL value", String::from_utf8_lossy(name)));
            }
            return Ok(Some(cell.car()));
        }
        c = cell.cdr().as_cons();
    }
    Ok(None)
}

/// `GetOption1(install(name))` for code below `rt`: the option's value, or
/// NULL.
pub fn get_option<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, name: &[u8]) -> RResult<Root<'s>> {
    let l = options_list(cx, s)?;
    let r = find(cx, l.bind(cx), name).map(|v| v.unwrap_or(cx.nil()));
    match r {
        Ok(v) => Ok(s.root(cx, v)),
        Err(m) => Err(cx.error(&m)),
    }
}

/// `.Internal(getOption(x))`: a duplicate of the option's value, as GNU R
/// returns (a package comparing it with `ScalarLogical(TRUE)` sees a new
/// vector, not the shared one the option holds).
// R: options.c:do_getOption
pub fn do_get_option(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("getOption", true).check_arity(cx, call, args)?;
    let Some(name) = args.get(cx, 0).as_scalar::<Char<'_>>().map(|c| c.bytes().to_vec()) else {
        return Err(cx.error("'x' must be a character string"));
    };
    cx.scope(|cx, s| {
        let v = get_option(cx, s, &name)?;
        cx.duplicate(v, out)
    })
}

/// The list with `name` set to `value` (`SetOption`: replaced in place,
/// or appended), or removed for None; and the old value.
///
/// INTERIM(B): a new list, not SetOption's in-place `SETCAR`. The in-place
/// port is unblocked: with the boot freeze's frozen-reachability pass a
/// frozen cell written in place or removed is noted, and what it held thaws
/// (docs/ledger/g3/2026-11-23-h-frozen-pass.md).
// R: options.c:SetOption
fn set_option<'g>(cx: &'g Cx, l: Ref<'g>, name: &[u8], value: Option<Ref<'g>>) -> Result<(Ref<'g>, Ref<'g>), NeedGc> {
    // sized once: the list's length, and one more for a new option (grown
    // from empty it reallocated as the start set its ~60 options)
    let mut len = 0;
    let mut c = l.as_cons();
    while let Some(cell) = c {
        len += 1;
        c = cell.cdr().as_cons();
    }
    let mut items: Vec<(Sym<'g>, Ref<'g>)> = Vec::with_capacity(len + 1);
    let mut c = l.as_cons();
    while let Some(cell) = c {
        items.push((cell.tag().as_sym().expect("robigo: a tagged option"), cell.car()));
        c = cell.cdr().as_cons();
    }
    let pos = items.iter().position(|(t, _)| t.name_bytes() == name);
    let old = pos.map_or(cx.nil(), |p| items[p].1);
    match (pos, value) {
        (Some(p), None) => {
            items.remove(p);
        }
        (None, None) => return Ok((l, old)),
        (Some(p), Some(v)) => items[p].1 = v,
        (None, Some(v)) => items.push((cx.install(name)?, v)),
    }
    let mut head = cx.nil();
    for (t, v) in items.iter().rev() {
        head = cx.cons_tagged(*v, head, *t)?;
    }
    Ok((head, old))
}

/// GNU R's `mandatory[]`: options that cannot be removed.
const MANDATORY: &[&str] = &[
    "prompt",
    "continue",
    "expressions",
    "width",
    "deparse.cutoff",
    "digits",
    "echo",
    "quiet",
    "verbose",
    "check.bounds",
    "keep.source",
    "keep.source.pkgs",
    "keep.parse.data",
    "keep.parse.data.pkgs",
    "warning.length",
    "nwarnings",
    "OutDec",
    "CBoundsCheck",
    "matprod",
    "PCRE_study",
    "PCRE_use_JIT",
    "PCRE_limit_recursion",
    "rl_word_breaks",
    "max.contour.segments",
    "warnPartialMatchDollar",
    "warnPartialMatchArgs",
    "warnPartialMatchAttr",
    "showWarnCalls",
    "showErrorCalls",
    "showNCalls",
    "browserNLdisabled",
    "warn",
    "max.print",
    "show.error.messages",
    "scipen",
];

/// Options GNU R reads (or mirrors in C state) where robigo-rt does not
/// yet: setting one would be accepted without effect, so it is refused
/// (after GNU R's own checks of the value).
const UNHONORED: &[&str] = &["verbose"];

/// `.Internal(options(...))`: the sorted list with no arguments; else, per
/// argument, a query (an unnamed string) or an assignment (`name =
/// value`), the old values returned, invisibly unless something was
/// queried.
// R: options.c:do_options
pub fn do_options(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let l = options_list(cx, s)?;
        if args.is_empty() {
            return all_options(cx, s, call, l, out);
        }
        // a single unnamed list (or pairlist) argument is the arguments
        let mut items: Vec<(Option<Vec<u8>>, Root<'_>)> = Vec::new();
        let single = args.len() == 1 && args.name(cx, 0).is_none() && {
            let t = args.get(cx, 0).sexptype();
            matches!(t, LISTSXP | VECSXP | EXPRSXP | NILSXP)
        };
        if single {
            let a = args.get(cx, 0);
            match a.view() {
                View::List(v) | View::Expr(v) => {
                    let n = v.len();
                    let names = crate::attrib::names(a).and_then(|x| x.as_vector::<Char<'_>>());
                    if n > 0 && names.is_none_or(|nm| nm.len() != n) {
                        return Err(cx.error("list argument has no valid names"));
                    }
                    let elts: Vec<(Option<Vec<u8>>, Ref<'_>)> =
                        (0..n).map(|i| (Some(names.unwrap().get(i).bytes().to_vec()), v.get(i))).collect();
                    for (nm, e) in elts {
                        let r = s.root(cx, e);
                        items.push((nm.filter(|b| !b.is_empty()), r));
                    }
                }
                _ => {
                    let mut c = a.as_cons();
                    let mut elts = Vec::new();
                    while let Some(cell) = c {
                        elts.push((cell.tag().as_sym().map(|t| t.name_bytes().to_vec()), cell.car()));
                        c = cell.cdr().as_cons();
                    }
                    for (nm, e) in elts {
                        let r = s.root(cx, e);
                        items.push((nm, r));
                    }
                }
            }
        } else {
            for i in 0..args.len() {
                items.push((args.name(cx, i).map(|t| t.name_bytes().to_vec()), args.root(i)));
            }
        }
        let n = items.len();
        let values: Vec<Root<'_>> = (0..n).map(|_| s.root(cx, cx.nil())).collect();
        let mut names: Vec<Vec<u8>> = vec![Vec::new(); n];
        let mut visible = false;
        // (the loop's scratch roots, made once: no slot per option)
        let nlr = s.out(cx).root();
        let oldr = s.out(cx).root();
        let sym = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(options_sym(cx)?.into())))?;
        for (i, (name, argi)) in items.iter().enumerate() {
            match name {
                Some(nm) => {
                    names[i] = nm.clone();
                    let v = check_option(cx, s, call, nm, *argi)?;
                    if v.is_some() && UNHONORED.contains(&std::str::from_utf8(nm).unwrap_or("")) {
                        let msg = format!("options({} = )", String::from_utf8_lossy(nm));
                        return Err(not_yet(cx, Some(call), &msg));
                    }
                    if v.is_none() && MANDATORY.contains(&std::str::from_utf8(nm).unwrap_or("")) {
                        let msg = format!("option '{}' cannot be deleted", String::from_utf8_lossy(nm));
                        return Err(cx.error(&msg));
                    }
                    let nl = nlr.reset(cx);
                    let old = oldr.reset(cx);
                    cx.build(nl, |cx| {
                        let (newl, _) = set_option(cx, l.bind(cx), nm, v.map(|r| r.bind(cx)))?;
                        Ok(newl)
                    })?;
                    cx.build(old, |cx| {
                        let (_, o) = set_option(cx, l.bind(cx), nm, v.map(|r| r.bind(cx)))?;
                        Ok(o)
                    })?;
                    values[i].replace_from(cx, oldr);
                    l.replace_from(cx, nlr);
                    // (GNU R's SETCAR changes the bound list in place: past
                    // base's locks, as SET_SYMVALUE)
                    cx.set_symvalue(sym, l);
                }
                None => {
                    let tag = match argi.bind(cx).as_vector::<Char<'_>>() {
                        Some(v) if !v.is_empty() => v.get(0),
                        _ => return Err(cx.error("invalid argument")),
                    };
                    if tag.bytes() == b"par.ask.default" {
                        return Err(cx.error("\"par.ask.default\" has been replaced by \"device.ask.default\""));
                    }
                    let tb = tag.bytes().to_vec();
                    if let Err(m) = find(cx, l.bind(cx), &tb) {
                        return Err(cx.error(&m));
                    }
                    values[i].replace_with(cx, |cx| Ok(find(cx, l.bind(cx), &tb).unwrap().unwrap_or(cx.nil())))?;
                    names[i] = tb;
                    visible = true;
                }
            }
        }
        cx.build(out, |cx| {
            let mut ans = cx.alloc_vector::<Ref<'_>>(n)?;
            for (i, v) in values.iter().enumerate() {
                ans.set(i, v.bind(cx));
            }
            let mut nm = cx.alloc_vector::<Char<'_>>(n)?;
            for (i, b) in names.iter().enumerate() {
                nm.set(i, cx.mk_char(b, Encoding::Native)?);
            }
            let mut a = Attrs::new();
            a.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
            a.apply(cx, &mut ans)?;
            Ok(ans.finish().into())
        })?;
        cx.set_visible(visible);
        Ok(())
    })
}

/// `options()`: every option, duplicated, in the order of their names
/// (`orderVector1`: `Scollate`, ties in the list's order), visibly.
// R: options.c:do_options (the zero argument case), sort.c:orderVector1
fn all_options<'s>(cx: &mut Cx, s: robigo_rtcore::Scope<'s>, call: Root<'_>, l: Root<'s>, out: Out<'_>) -> RResult<()> {
    let mut names: Vec<(Vec<u8>, Encoding)> = Vec::new();
    let mut values: Vec<Root<'s>> = Vec::new();
    {
        let mut c = l.bind(cx).as_cons();
        while let Some(cell) = c {
            let nm = cell.tag().as_sym().map(|t| t.name(cx));
            names.push(nm.map_or((Vec::new(), Encoding::Native), |n| (n.bytes().to_vec(), n.enc())));
            values.push(s.root(cx, cell.car()));
            c = cell.cdr().as_cons();
        }
    }
    for v in values.iter_mut() {
        let x = *v;
        *v = s.capture(cx, |cx, o| cx.duplicate(x, o))?;
    }
    // orderVector1(indx, n, names, TRUE, FALSE, R_NilValue) of the names
    let names_v = s.capture(cx, |cx, o| {
        cx.build(o, |cx| {
            let mut v = cx.alloc_vector::<Char<'_>>(names.len())?;
            for (i, (b, e)) in names.iter().enumerate() {
                v.set(i, cx.mk_char(b, *e)?);
            }
            Ok(v.finish().into())
        })
    })?;
    let mut idx: Vec<usize> = (0..names.len()).collect();
    let (na, loc, icu_ov, custom) = (cx.na_string(), cx.locale(), cx.icu_override(), cx.icu_collator());
    if let Err(e) =
        crate::sort::order_vector1(&mut idx, names_v.bind(cx), true, false, na, loc, icu_ov, custom.as_deref())
    {
        return Err(e.raise(cx, call));
    }
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Ref<'_>>(idx.len())?;
        let mut nm = cx.alloc_vector::<Char<'_>>(idx.len())?;
        for (k, &i) in idx.iter().enumerate() {
            ans.set(k, values[i].bind(cx));
            nm.set(k, cx.mk_char(&names[i].0, names[i].1)?);
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })?;
    cx.set_visible(true);
    Ok(())
}

/// The value an assignment `name = argi` stores (GNU R's per-option checks
/// and normalizations), None for a removal (NULL); the options GNU R also
/// mirrors in C state are mirrored where robigo reads them.
fn check_option<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    call: Root<'_>,
    name: &[u8],
    argi: Root<'_>,
) -> RResult<Option<Root<'s>>> {
    let a = argi.bind(cx);
    if a.sexptype() == NILSXP {
        return Ok(None);
    }
    let nm = String::from_utf8_lossy(name).into_owned();
    let invalid = |cx: &mut Cx| -> robigo_rtcore::RError { cx.error(&format!("invalid value for '{nm}'")) };
    let int = |cx: &mut Cx, s: robigo_rtcore::Scope<'s>, k: i32| -> RResult<Root<'s>> {
        s.capture(cx, |cx, o| cx.build_scalar(o, k))
    };
    // SetOption(tag, ScalarLogical(k)): the shared value
    let lgl =
        |cx: &mut Cx, s: robigo_rtcore::Scope<'s>, k: i32| -> RResult<Root<'s>> { Ok(s.root(cx, cx.logical_value(k))) };
    let tf = |cx: &mut Cx| -> RResult<bool> {
        let a = argi.bind(cx);
        if a.sexptype() != LGLSXP || a.len() != Some(1) || crate::util::as_logical(cx, a) == i32::MIN {
            return Err(cx.error(&format!("invalid value for '{nm}'")));
        }
        Ok(crate::util::as_logical(cx, a) != 0)
    };
    let as_int = |cx: &mut Cx| crate::coerce::vector::as_integer_warn(cx, argi);
    Ok(Some(match name {
        b"width" => {
            let k = as_int(cx)?;
            if !(10..=10000).contains(&k) {
                return Err(cx.error(&format!("invalid '{nm}' parameter, allowed 10...10000")));
            }
            int(cx, s, k)?
        }
        b"deparse.cutoff" => {
            let k = as_int(cx)?;
            int(cx, s, k)?
        }
        b"digits" => {
            let k = as_int(cx)?;
            // R_MIN_DIGITS_OPT ... R_MAX_DIGITS_OPT (Print.h)
            if !(1..=22).contains(&k) {
                return Err(cx.error(&format!("invalid '{nm}' parameter, allowed 1...22")));
            }
            int(cx, s, k)?
        }
        b"expressions" => {
            let k = as_int(cx)?;
            if !(25..=500000).contains(&k) {
                return Err(cx.error(&format!("invalid '{nm}' parameter, allowed 25...500000")));
            }
            // R_Expressions = R_Expressions_keep = k
            cx.set_expressions(k);
            int(cx, s, k)?
        }
        b"keep.source" | b"check.bounds" | b"echo" | b"quiet" | b"verbose" => {
            let a = argi.bind(cx);
            if a.sexptype() != LGLSXP || a.len() != Some(1) {
                return Err(invalid(cx));
            }
            let k = if matches!(name, b"check.bounds" | b"echo") {
                crate::util::as_logical(cx, a)
            } else {
                crate::util::as_bool2(cx, call, argi)? as i32
            };
            if name == b"echo" {
                // R_NoEcho = !k: the console reads it at each prompt (NA
                // is true, so echoes)
                cx.set_no_echo(k == 0);
            } else if name == b"quiet" {
                // R_Quiet = k
                cx.set_quiet(k != 0);
            }
            lgl(cx, s, k)?
        }
        b"warn" => {
            let a = argi.bind(cx);
            if !crate::util::is_numeric(a) || a.len() != Some(1) {
                return Err(invalid(cx));
            }
            let k = match a.view() {
                View::Real(v) => crate::coerce::vector::integer_from_real(v.get(0), &mut 0),
                _ => as_int(cx)?,
            };
            if k == i32::MIN {
                return Err(invalid(cx));
            }
            int(cx, s, k)?
        }
        b"warning.length" => {
            let k = as_int(cx)?;
            if !(100..=8170).contains(&k) {
                return Err(invalid(cx));
            }
            cx.report_options().warn_length.set(k as usize);
            s.root(cx, argi.bind(cx))
        }
        b"warning.expression" => {
            if !matches!(argi.bind(cx).sexptype(), LANGSXP | EXPRSXP) {
                return Err(invalid(cx));
            }
            s.root(cx, argi.bind(cx))
        }
        b"error" => {
            let t = argi.bind(cx).sexptype();
            if matches!(t, CLOSXP | BUILTINSXP | SPECIALSXP) {
                // makeErrorCall(fun)
                s.capture(cx, |cx, o| cx.build(o, |cx| cx.lang1(argi.bind(cx))))?
            } else if matches!(t, LANGSXP | EXPRSXP) {
                s.root(cx, argi.bind(cx))
            } else {
                return Err(invalid(cx));
            }
        }
        b"max.print" => {
            let k = as_int(cx)?;
            if k < 1 {
                return Err(invalid(cx));
            }
            int(cx, s, k)?
        }
        b"nwarnings" => {
            let k = as_int(cx)?;
            if k < 1 {
                return Err(invalid(cx));
            }
            // R_nwarnings = k; R_CollectWarnings = 0 (a reset)
            cx.set_nwarnings(k as usize);
            int(cx, s, k)?
        }
        b"show.error.messages" => {
            let on = tf(cx)?;
            cx.report_options().show_error_messages.set(on);
            s.root(cx, argi.bind(cx))
        }
        b"showWarnCalls" | b"showErrorCalls" => {
            tf(cx)?;
            let on = crate::util::as_bool2(cx, call, argi)?;
            let r = cx.report_options();
            if name == b"showWarnCalls" {
                r.show_warn_calls.set(on)
            } else {
                r.show_error_calls.set(on)
            }
            s.root(cx, argi.bind(cx))
        }
        b"catch.script.errors" | b"browserNLdisabled" | b"CBoundsCheck" => {
            tf(cx)?;
            s.root(cx, argi.bind(cx))
        }
        b"warnPartialMatchDollar" => {
            let on = tf(cx)?;
            cx.set_warn_partial_match_dollar(on);
            s.root(cx, argi.bind(cx))
        }
        b"warnPartialMatchArgs" => {
            let on = tf(cx)?;
            cx.set_warn_partial_match_args(on);
            s.root(cx, argi.bind(cx))
        }
        b"warnPartialMatchAttr" => {
            let on = tf(cx)?;
            cx.set_warn_partial_match_attr(on);
            s.root(cx, argi.bind(cx))
        }
        b"showNCalls" => {
            let k = as_int(cx)?;
            if !(30..=500).contains(&k) || argi.bind(cx).len() != Some(1) {
                return Err(invalid(cx));
            }
            cx.report_options().n_show_calls.set(k as usize);
            int(cx, s, k)?
        }
        b"par.ask.default" => {
            return Err(cx.error("\"par.ask.default\" has been replaced by \"device.ask.default\""));
        }
        // FixupScipen(argi, iWARN)
        b"scipen" => {
            let a = argi.bind(cx);
            if !crate::util::is_numeric(a) || a.len() != Some(1) {
                return Err(cx.error("invalid 'scipen'"));
            }
            let d = match a.view() {
                // (preventing a warning + an error)
                View::Real(v) => {
                    let x = v.get(0);
                    if x.is_nan() {
                        i32::MIN
                    } else if x >= i32::MAX as f64 + 1.0 || x <= i32::MIN as f64 {
                        let mut g = Vec::new();
                        robigo_text::printf::Spec::parse(b"%g").unwrap().double(&mut g, x);
                        let msg = format!("setting scipen={} is out of range", String::from_utf8_lossy(&g));
                        return Err(cx.error(&msg));
                    } else {
                        x as i32
                    }
                }
                _ => as_int(cx)?,
            };
            // R_MIN_SCIPEN_OPT ... R_MAX_SCIPEN_OPT (Print.h)
            let k = if d == i32::MIN || !(-9..=9999).contains(&d) {
                let dnew = if d == i32::MIN {
                    0
                } else if d < -9 {
                    -9
                } else {
                    9999
                };
                cx.warning(&format!("invalid 'scipen' {d}, used {dnew}"))?;
                dnew
            } else {
                d
            };
            int(cx, s, k)?
        }
        // R: options.c:641-646
        b"editor" => {
            if argi.bind(cx).sexptype() == STRSXP {
                let first = argi.bind(cx).as_vector::<Char<'_>>().filter(|v| !v.is_empty()).map(|v| v.get(0));
                let ok = first.is_some_and(|ch| ch != cx.na_string() && !ch.bytes().is_empty());
                if !ok {
                    return Err(cx.error("invalid value for 'editor'"));
                }
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| {
                    let ch = argi.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
                    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                    v.set(0, ch);
                    Ok(v.finish().into())
                })?;
                r
            } else {
                s.root(cx, argi.bind(cx))
            }
        }
        b"contrasts" => {
            if !matches!(argi.bind(cx).as_vector::<Char<'_>>(), Some(v) if v.len() == 2) {
                return Err(invalid(cx));
            }
            s.root(cx, argi.bind(cx))
        }
        b"OutDec" => {
            // R: options.c:755-766
            let a = argi.bind(cx);
            let bytes = match a.view() {
                View::Str(v) if v.len() == 1 => v.get(0).bytes().to_vec(),
                _ => return Err(invalid(cx)),
            };
            let nchars = if cx.locale().utf8 {
                std::str::from_utf8(&bytes).map_or(bytes.len(), |s| s.chars().count())
            } else {
                bytes.len()
            };
            if nchars != 1 {
                cx.warning("'OutDec' must be a string of one character")?;
            }
            cx.set_out_dec(&bytes);
            s.capture(cx, |cx, o| cx.duplicate(argi, o))?
        }
        // R: options.c:647-662
        b"prompt" | b"continue" => {
            let dec = cx.out_dec();
            let bytes = {
                let x = argi.bind(cx);
                let mut buf = Vec::new();
                let ok = match x.sexptype() {
                    STRSXP => x
                        .as_vector::<Char<'_>>()
                        .filter(|v| !v.is_empty())
                        .map(|v| v.get(0))
                        .filter(|&ch| ch != cx.na_string() && !ch.bytes().is_empty())
                        .map(|ch| {
                            crate::text::to_native(crate::coerce::text(ch), cx.locale())
                                .map(|b| buf.extend_from_slice(&b))
                        }),
                    CHARSXP => {
                        let ch = x.as_char().unwrap();
                        if ch != cx.na_string() && !ch.bytes().is_empty() {
                            Some(
                                crate::text::to_native(crate::coerce::text(ch), cx.locale())
                                    .map(|b| buf.extend_from_slice(&b)),
                            )
                        } else {
                            None
                        }
                    }
                    SYMSXP => {
                        let ch = x.as_sym().unwrap().name(cx);
                        if ch != cx.na_string() && !ch.bytes().is_empty() {
                            Some(
                                crate::text::to_native(crate::coerce::text(ch), cx.locale())
                                    .map(|b| buf.extend_from_slice(&b)),
                            )
                        } else {
                            None
                        }
                    }
                    LGLSXP => x
                        .as_vector::<Lgl>()
                        .filter(|v| !v.is_empty())
                        .and_then(|v| crate::coerce::lgl_string(v.get(0).0))
                        .map(|b| {
                            buf.extend_from_slice(b);
                            Ok(())
                        }),
                    INTSXP => x
                        .as_vector::<i32>()
                        .filter(|v| !v.is_empty())
                        .filter(|v| crate::coerce::int_string(&mut buf, v.get(0)))
                        .map(|_| Ok(())),
                    REALSXP => x
                        .as_vector::<f64>()
                        .filter(|v| !v.is_empty())
                        .filter(|v| crate::coerce::real_string(&mut buf, v.get(0), &dec))
                        .map(|_| Ok(())),
                    CPLXSXP => x
                        .as_vector::<robigo_rtcore::Rcomplex>()
                        .filter(|v| !v.is_empty())
                        .filter(|v| crate::coerce::complex_string(&mut buf, v.get(0), &dec))
                        .map(|_| Ok(())),
                    _ => None,
                };
                match ok {
                    Some(Ok(())) => buf,
                    Some(Err(_)) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
                    None => return Err(invalid(cx)),
                }
            };
            let o = s.out(cx);
            let r = o.root();
            cx.build(o, |cx| {
                let ch = cx.mk_char(&bytes, Encoding::Native)?;
                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                v.set(0, ch);
                Ok(v.finish().into())
            })?;
            r
        }
        b"matprod" => {
            // R: options.c:SetOption — validate via asChar (STRSXP[0] or SYMSXP printname)
            let ok = matprod_name(cx, argi.bind(cx))
                .is_some_and(|b| matches!(b, b"default" | b"internal" | b"blas" | b"default.simd"));
            if !ok {
                return Err(cx.error_call(Some(call), "invalid value for 'matprod'"));
            }
            s.root(cx, argi.bind(cx))
        }
        b"stringsAsFactors" => {
            // R: options.c:do_options (stringsAsFactors)
            let x = argi.bind(cx);
            let v = if x.sexptype() == LGLSXP && x.as_vector::<Lgl>().is_some_and(|lv| lv.len() == 1) {
                x.as_vector::<Lgl>().unwrap().get(0).0
            } else {
                NA_INTEGER
            };
            if v == NA_INTEGER {
                return Err(invalid(cx));
            }
            if v != 0 {
                cx.warning("'options(stringsAsFactors = TRUE)' is deprecated and will be disabled")?;
            }
            s.root(cx, cx.logical_value(v))
        }
        b"PCRE_use_JIT" => {
            // R: options.c:do_options (PCRE_use_JIT)
            let v = as_logical(cx, argi.bind(cx));
            let flag = i32::from(v > 0);
            s.root(cx, cx.logical_value(flag))
        }
        b"PCRE_limit_recursion" => {
            // R: options.c:do_options (PCRE_limit_recursion)
            let v = as_logical(cx, argi.bind(cx));
            s.root(cx, cx.logical_value(v))
        }
        b"PCRE_study" => {
            // R: options.c:do_options (PCRE_study)
            let x = argi.bind(cx);
            if x.sexptype() == LGLSXP {
                let v = as_logical(cx, x);
                if v != 0 {
                    cx.warning("'PCRE_study' has no effect with PCRE2")?;
                }
                s.root(cx, cx.logical_value(v))
            } else {
                let (v, _) = as_integer(cx, x);
                if v == NA_INTEGER || v < 0 {
                    return Err(invalid(cx));
                }
                cx.warning("'PCRE_study' has no effect with PCRE2")?;
                let o = s.out(cx);
                let r = o.root();
                cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))?;
                r
            }
        }
        b"max.contour.segments" => {
            // R: options.c:do_options (max.contour.segments)
            let (v, _) = as_integer(cx, argi.bind(cx));
            if v == NA_INTEGER || v < 0 {
                return Err(invalid(cx));
            }
            let o = s.out(cx);
            let r = o.root();
            cx.build(o, |cx| Ok(cx.alloc_copy(&[v])?.finish().into()))?;
            r
        }
        b"rl_word_breaks" => {
            return Err(not_yet(cx, Some(call), &format!("options({nm} = ) (its checks and C state)")));
        }
        // anything else: duplicate(argi)
        _ => s.root(cx, argi.bind(cx)),
    }))
}

/// Extract the option string as GNU R's `asChar()` does for `options(matprod = )`:
/// element 0 of a non-empty character vector (non-NA) or a symbol's printname.
// R: util.c:asChar, options.c:SetOption
pub(crate) fn matprod_name<'g>(cx: &'g Cx, v: Ref<'g>) -> Option<&'g [u8]> {
    if let Some(sv) = v.as_vector::<Char<'g>>() {
        if sv.is_empty() {
            return None;
        }
        let c = sv.get(0);
        return (c != cx.na_string()).then_some(c.bytes());
    }
    v.as_sym().map(|sym| sym.name_bytes())
}
