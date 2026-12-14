//! Deparsing: an object back to R source text, ported from GNU R 4.6.2's
//! `deparse.c` (`deparse1WithCutoff`, `deparse2buff`, `args2buff`,
//! `vec2buff`, `vector2buff`, `attr1`/`attr2`, `needsparens`,
//! `parenthesizeCaller`, `linebreak`, `writeline`).
//!
//! Deparsing reads objects and writes text: it runs under `&Cx`, allocates
//! nothing on the heap and returns the lines, which the caller makes a
//! character vector of (`do_deparse`), prints (`PrintLanguage`) or puts in
//! a message (`deparse1s`, the calls of errors and warnings). The few
//! places where GNU R's deparse runs code are handled without it:
//!
//! - a promise (`case PROMSXP`, `eval(s, R_EmptyEnv)`): its value when it
//!   is forced. An unforced one stops the deparse; the `*_forcing` entries
//!   (deparse(), dput(), printing a language object, matchArgs' message)
//!   force it and start again, so promises are forced in GNU R's order. A
//!   caller under `&Cx` (an error's call, the deparse hook) says "not
//!   implemented" instead;
//! - `SYMVALUE(op)` of a call's function is read from base without
//!   forcing; GNU R forces a lazy base binding only to see whether it is
//!   the closure of `::` or `:::`, which are primitives in R 4.6.2, so the
//!   forced value never changes the text;
//! - S4 objects (`new("cls", ...)` through methods), srcrefs
//!   (`as.character(srcref)`) and the `hexNumeric`, `digits17` and `S_compatible`
//!   encodings of numbers say "not implemented".
//!
//! `R_BrowseLines` is 0 and `getOption("deparse.max.lines")` unset (no
//! `options()` yet), so `deparse1m` is `deparse1`.

use crate::prims;
use robigo_heap::types::*;
use robigo_rtbuiltins::registry::{PpInfo, PpKind, Prec, pp_info};
use robigo_rtcore::{Char, Cx, Rcomplex, Ref};
use robigo_text::num::{
    encode_complex, encode_integer, encode_logical, encode_raw, encode_real0, format_complex, format_integer,
    format_logical, format_real,
};
use robigo_text::string::{Justify, encode_string, format_string};
use robigo_text::{PrintParams, Str, is_na};

// The deparse options (Defn.h).
pub const KEEPINTEGER: i32 = 1;
pub const QUOTEEXPRESSIONS: i32 = 2;
pub const SHOWATTRIBUTES: i32 = 4;
pub const USESOURCE: i32 = 8;
pub const WARNINCOMPLETE: i32 = 16;
pub const DELAYPROMISES: i32 = 32;
pub const KEEPNA: i32 = 64;
pub const S_COMPAT: i32 = 128;
pub const HEXNUMERIC: i32 = 256;
pub const DIGITS17: i32 = 512;
pub const NICE_NAMES: i32 = 1024;
pub const SIMPLEDEPARSE: i32 = 0;
/// KEEPINTEGER | KEEPNA | NICE_NAMES, used for calls.
pub const DEFAULTDEPARSE: i32 = 1089;

/// `MIN_Cutoff`, `DEFAULT_Cutoff`, `MAX_Cutoff`: deparse's line widths.
pub const MIN_CUTOFF: i32 = 20;
pub const DEFAULT_CUTOFF: i32 = 60;
pub const MAX_CUTOFF: i32 = 500;

/// keep KEEPINTEGER | USESOURCE | KEEPNA | S_COMPAT, also WARNINCOMPLETE
const SIMPLE_OPTS: i32 = !QUOTEEXPRESSIONS & !SHOWATTRIBUTES & !DELAYPROMISES;
const SHOW_ATTR_OR_NMS: i32 = SHOWATTRIBUTES | NICE_NAMES;

/// What a deparse made: its lines (native encoding) and whether it is
/// "sourceable" (`deparse may be incomplete` otherwise, under
/// `WARNINCOMPLETE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deparsed {
    pub lines: Vec<Vec<u8>>,
    pub sourceable: bool,
}

/// Why a deparse stopped: the message of the error to raise (GNU R's, or
/// robigo's "not implemented" for what is not ported).
pub type Fail = String;

/// Why the deparser stopped: an error's message, or an unforced promise
/// GNU R would force here (`eval(s, R_EmptyEnv)`), which only a caller with
/// `&mut Cx` can do ([`deparse1_with_cutoff_forcing`]).
enum Stop {
    Msg(Fail),
    /// (a handle the forcing caller releases)
    Unforced(robigo_rtcore::Global),
    /// A srcref whose text the deparse needs (`as.character(srcref)`, R
    /// code): the forcing caller evaluates it and deparses again.
    Source(robigo_rtcore::Global),
    /// An S4 object whose class definition / slots / `asS3()` the deparse
    /// needs to evaluate via R code: the forcing caller evaluates them and
    /// deparses again.
    S4(robigo_rtcore::Global),
    /// A package ALTREP vector (or object with package ALTREP attributes)
    /// that the forcing caller materializes before deparsing again.
    Altrep(robigo_rtcore::Global),
}

impl From<String> for Stop {
    fn from(m: String) -> Stop {
        Stop::Msg(m)
    }
}

impl From<&str> for Stop {
    fn from(m: &str) -> Stop {
        Stop::Msg(m.to_owned())
    }
}

/// The message of a deparse that met an unforced promise where it cannot
/// force one (a caller under `&Cx`: a call in an error message, a hook).
const UNFORCED: &str = "robigo: deparse of an unforced promise (it forces it) is not implemented yet here";

impl Stop {
    /// The message, for a caller that does not force ([`State::forcing`]
    /// off: never an `Unforced`).
    fn message(self) -> Fail {
        match self {
            Stop::Msg(m) => m,
            Stop::Unforced(_) | Stop::Source(_) | Stop::S4(_) | Stop::Altrep(_) => {
                unreachable!("robigo: an Unforced, Source, S4, or Altrep stop of a deparse that does not force")
            }
        }
    }
}

type DResult = Result<(), Stop>;

/// `deparse1WithCutoff(call, abbrev, cutoff, backtick, opts, nlines)`:
/// `nlines > 0` keeps at most that many lines, otherwise all (nlines is
/// -1 from R, 0 from C callers; `R_BrowseLines` is 0).
// R: deparse.c:deparse1WithCutoff
pub fn deparse1_with_cutoff(
    cx: &Cx,
    call: Ref<'_>,
    abbrev: bool,
    cutoff: i32,
    backtick: bool,
    opts: i32,
    nlines: i32,
) -> Result<Deparsed, Fail> {
    deparse_run(cx, call, abbrev, cutoff, backtick, opts, nlines, false, &[], &[], &[]).map_err(Stop::message)
}

/// [`deparse1_with_cutoff`] forcing the promises it meets, as GNU R's
/// `deparse2buff` forces each (`eval(s, R_EmptyEnv)`): the deparse stops
/// at the first unforced promise, which is forced here, and starts again;
/// so promises are forced in the order GNU R's walk forces them, and the
/// text is made once all of them are values. The outer error is one the
/// forcing raised; the inner one the deparse's message, for the caller to
/// raise as it raises it.
// R: deparse.c:deparse2buff (case PROMSXP)
#[allow(clippy::too_many_arguments)]
pub fn deparse1_with_cutoff_forcing(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    abbrev: bool,
    cutoff: i32,
    backtick: bool,
    opts: i32,
    nlines: i32,
) -> robigo_rtcore::RResult<Result<Deparsed, Fail>> {
    // the srcrefs' texts evaluated so far: (the srcref's address, its
    // lines), each srcref held by the Global of the same index in `held`
    let mut sources: Vec<(usize, Vec<Vec<u8>>)> = Vec::new();
    let mut held: Vec<robigo_rtcore::Global> = Vec::new();
    let mut s4_entries: Vec<(usize, Option<robigo_rtcore::Global>, Option<robigo_rtcore::Global>)> = Vec::new();
    let mut s4_held: Vec<robigo_rtcore::Global> = Vec::new();
    let mut altreps: Vec<(robigo_rtcore::Global, robigo_rtcore::Global)> = Vec::new();
    let r = loop {
        // the addresses now: a collection since the text was evaluated may
        // have moved its srcref (and put another object where it was); a
        // run reads with &Cx, so they hold through it
        for ((k, _), g) in sources.iter_mut().zip(&held) {
            *k = g.bind(cx).sexp().as_ptr() as usize;
        }
        for ((k, _, _), g) in s4_entries.iter_mut().zip(&s4_held) {
            *k = g.bind(cx).sexp().as_ptr() as usize;
        }
        let r = {
            let alt_refs: Vec<(usize, Ref<'_>)> =
                altreps.iter().map(|(orig, mat)| (orig.bind(cx).sexp().as_ptr() as usize, mat.bind(cx))).collect();
            deparse_run(
                cx,
                call.bind(cx),
                abbrev,
                cutoff,
                backtick,
                opts,
                nlines,
                true,
                &sources,
                &s4_entries,
                &alt_refs,
            )
        };
        match r {
            Ok(d) => break Ok(Ok(d)),
            Err(Stop::Msg(m)) => break Ok(Err(m)),
            Err(Stop::Altrep(g)) => {
                let mat = cx.scope(|cx, s| {
                    let orig = s.root(cx, g.bind(cx));
                    let m = s.capture(cx, |cx, o| crate::print::materialize_for_print(cx, orig, o))?;
                    Ok::<_, robigo_rtcore::RError>(cx.global(m.bind(cx)))
                });
                match mat {
                    Ok(mg) => altreps.push((g, mg)),
                    Err(e) => {
                        cx.release_global(g);
                        break Err(e);
                    }
                }
            }
            Err(Stop::Source(g)) => {
                // src2buff1: as.character(srcref) evaluated in base, each
                // line written out (the srcref held until the deparse is
                // done, so its address, read afresh each run, names it)
                // R: deparse.c:src2buff1
                let lines = cx.scope(|cx, s| {
                    let sr = s.root(cx, g.bind(cx));
                    let f = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"as.character")?.into())))?;
                    let call = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let nil = cx.nil();
                            let args = cx.cons(sr.bind(cx), nil)?;
                            cx.lcons(f.bind(cx), args)
                        })
                    })?;
                    let base = s.root(cx, cx.base_env());
                    let v = s.capture(cx, |cx, o| crate::eval(cx, call, base, o))?;
                    let v = v.bind(cx);
                    let mut lines = Vec::new();
                    if let Some(c) = v.as_vector::<robigo_rtcore::Char<'_>>() {
                        for i in 0..c.len() {
                            // translateChar: the line in the native encoding
                            let st = robigo_rtbuiltins::coerce::text(c.get(i));
                            match robigo_rtbuiltins::text::to_native(st, cx.locale()) {
                                Ok(b) => lines.push(b.to_vec()),
                                Err(_) => lines.push(c.get(i).bytes().to_vec()),
                            }
                        }
                    }
                    Ok::<_, robigo_rtcore::RError>(lines)
                });
                match lines {
                    Ok(l) => {
                        sources.push((g.bind(cx).sexp().as_ptr() as usize, l));
                        held.push(g);
                    }
                    Err(e) => {
                        cx.release_global(g);
                        break Err(e);
                    }
                }
            }
            Err(Stop::S4(g)) => {
                // R: deparse.c:deparse2buff (IS_S4_OBJECT)
                let entry = eval_s4_deparse(cx, &g);
                match entry {
                    Ok((slotlist, s3_s)) => {
                        s4_entries.push((g.bind(cx).sexp().as_ptr() as usize, slotlist, s3_s));
                        s4_held.push(g);
                    }
                    Err(e) => {
                        cx.release_global(g);
                        break Err(e);
                    }
                }
            }
            Err(Stop::Unforced(g)) => {
                let forced = cx.scope(|cx, s| {
                    let p = s.root(cx, g.bind(cx));
                    let e = s.root(cx, cx.empty_env());
                    let o = s.out(cx);
                    // eval uses env of promise
                    crate::eval(cx, p, e, o)
                });
                cx.release_global(g);
                if let Err(e) = forced {
                    break Err(e);
                }
            }
        }
    };
    for g in held {
        cx.release_global(g);
    }
    for (_, sl, s3) in s4_entries {
        if let Some(g) = sl {
            cx.release_global(g);
        }
        if let Some(g) = s3 {
            cx.release_global(g);
        }
    }
    for g in s4_held {
        cx.release_global(g);
    }
    for (orig, mat) in altreps {
        cx.release_global(orig);
        cx.release_global(mat);
    }
    r
}

/// Evaluate the R expressions `deparse.c:deparse2buff` needs for an S4 object:
/// `methods::getClassDef(class)@slots`, each slot via `R_do_slot`, and `asS3(s)`
/// when `s` is not an `OBJSXP` and has no `.Data` slot.
// R: deparse.c:deparse2buff (IS_S4_OBJECT)
fn eval_s4_deparse(
    cx: &mut Cx,
    g: &robigo_rtcore::Global,
) -> robigo_rtcore::RResult<(Option<robigo_rtcore::Global>, Option<robigo_rtcore::Global>)> {
    cx.scope(|cx, sc| {
        let obj = sc.root(cx, g.bind(cx));
        let cls = match robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b"class") {
            Some(c) => sc.root(cx, c),
            None => return Ok((None, None)),
        };
        let ns = crate::s4::methods_namespace(cx, sc);
        let base_ns = sc.root(cx, cx.base_namespace());
        let get_cd_sym = cx.install_rooted(sc, b"getClassDef")?;
        let get_cd_fn = sc.capture(cx, |cx, o| crate::dispatch::lookup_method(cx, get_cd_sym, ns, ns, base_ns, o))?;
        let cd_call = sc.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(get_cd_fn.bind(cx), cls.bind(cx))))?;
        let base_env = sc.root(cx, cx.base_env());
        let cl_def = sc.capture(cx, |cx, o| crate::eval(cx, cd_call, base_env, o))?;
        let slots_sym = cx.install_rooted(sc, b"slots")?;
        let slots_val = sc.capture(cx, |cx, o| crate::s4::do_slot(cx, cl_def, slots_sym, o))?;
        let slot_nms = robigo_rtbuiltins::attrib::get_value(slots_val.bind(cx), b"names").map(|n| sc.root(cx, n));
        let has_s4_t = obj.bind(cx).sexptype() == OBJSXP;
        let mut has_data = false;
        let slotlist_global = if let Some(sn) = slot_nms
            && let Some(n) = sn.bind(cx).as_vector::<Char<'_>>().map(|v| v.len())
            && n > 0
        {
            let mut vals: Vec<robigo_rtcore::Root<'_>> = Vec::with_capacity(n);
            for i in 0..n {
                let Some(sv) = sn.bind(cx).as_vector::<Char<'_>>() else {
                    return Err(cx.error("the 'slots' of an S4 class definition lack character names"));
                };
                let sname_bytes = sv.get(i).bytes().to_vec();
                if !has_s4_t && !has_data && sname_bytes == b".Data" {
                    has_data = true;
                }
                let sym = cx.install_rooted(sc, &sname_bytes)?;
                let sv = sc.capture(cx, |cx, o| crate::s4::do_slot(cx, obj, sym, o))?;
                vals.push(sv);
            }
            let sl = sc.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut v = cx.alloc_vector::<Ref<'_>>(n)?;
                    for (i, r) in vals.iter().enumerate() {
                        v.set(i, r.bind(cx));
                    }
                    let mut a = robigo_rtbuiltins::attrib::Attrs::new();
                    a.install(robigo_rtbuiltins::attrib::Attr {
                        tag: cx.sym(robigo_rtcore::RSym::Names),
                        value: sn.bind(cx),
                    });
                    a.apply(cx, &mut v)?;
                    Ok(v.finish().into())
                })
            })?;
            Some(cx.global(sl.bind(cx)))
        } else {
            None
        };
        let s3_global = if !has_s4_t && !has_data {
            let as_s3_sym = cx.install_rooted(sc, b"asS3")?;
            let e = sc.capture(cx, |cx, o| cx.build(o, |cx| cx.lang2(as_s3_sym.bind(cx), obj.bind(cx))))?;
            match sc.capture(cx, |cx, o| crate::eval(cx, e, base_env, o)) {
                Ok(s3) => Some(cx.global(s3.bind(cx))),
                Err(err) => {
                    if let Some(sl_g) = slotlist_global {
                        cx.release_global(sl_g);
                    }
                    return Err(err);
                }
            }
        } else {
            None
        };
        Ok((slotlist_global, s3_global))
    })
}

/// The deparse itself ([`deparse1_with_cutoff`]).
#[allow(clippy::too_many_arguments)]
fn deparse_run<'g>(
    cx: &'g Cx,
    call: Ref<'g>,
    abbrev: bool,
    cutoff: i32,
    backtick: bool,
    opts: i32,
    nlines: i32,
    forcing: bool,
    sources: &'g [(usize, Vec<Vec<u8>>)],
    s4_entries: &'g [(usize, Option<robigo_rtcore::Global>, Option<robigo_rtcore::Global>)],
    altreps: &'g [(usize, Ref<'g>)],
) -> Result<Deparsed, Stop> {
    let maxlines = if nlines > 0 { nlines as usize } else { usize::MAX };
    let mut d = State {
        cx,
        lines: Vec::new(),
        linenumber: 0,
        len: 0,
        incurly: 0,
        inlist: 0,
        startline: true,
        indent: 0,
        left: 0,
        buffer: Vec::new(),
        cutoff: cutoff as usize,
        backtick,
        opts,
        sourceable: true,
        maxlines,
        active: true,
        fnarg: false,
        forcing,
        sources,
        s4_entries,
        altreps,
        // PrintDefaults(), then R_print.digits = DBL_DIG
        pp: PrintParams { digits: 15, locale: robigo_rtbuiltins::text::ctype(cx.locale()), ..PrintParams::DEFAULT },
    };
    // deparse2(): GNU R runs it once to count the lines and once to fill
    // them; one pass makes the same text
    d.deparse2buff(call)?;
    d.writeline();
    let mut lines = d.lines;
    if abbrev {
        let first = lines.first().cloned().unwrap_or_default();
        let mut data: Vec<u8> = first.iter().copied().take(10).collect();
        if first.len() > 10 {
            data.extend_from_slice(b"...");
        }
        lines = vec![data];
    }
    Ok(Deparsed { lines, sourceable: d.sourceable })
}

/// `deparse1(call, abbrev, opts)`: every line, the default cutoff,
/// backticks.
// R: deparse.c:deparse1, deparse1m
pub fn deparse1(cx: &Cx, call: Ref<'_>, abbrev: bool, opts: i32) -> Result<Deparsed, Fail> {
    deparse1_with_cutoff(cx, call, abbrev, DEFAULT_CUTOFF, true, opts, 0)
}

/// `deparse1w(call, abbrev, opts)`: for printing language objects, at
/// `R_print.cutoff`.
// R: deparse.c:deparse1w
pub fn deparse1w(cx: &Cx, call: Ref<'_>, abbrev: bool, opts: i32, cutoff: i32) -> Result<Deparsed, Fail> {
    deparse1_with_cutoff(cx, call, abbrev, cutoff, true, opts, -1)
}

/// `deparse1s(call)`: the first line, for the calls of errors and warnings.
// R: deparse.c:deparse1s
pub fn deparse1s(cx: &Cx, call: Ref<'_>) -> Result<Vec<u8>, Fail> {
    let d = deparse1_with_cutoff(cx, call, false, DEFAULT_CUTOFF, true, DEFAULTDEPARSE, 1)?;
    Ok(d.lines.into_iter().next().unwrap_or_default())
}

/// `deparse1line_ex(call, abbrev, opts)`: all lines joined by newlines,
/// at `MAX_Cutoff`.
// R: deparse.c:deparse1line_ex, deparse1line
pub fn deparse1line(cx: &Cx, call: Ref<'_>, abbrev: bool, opts: i32) -> Result<Vec<u8>, Fail> {
    let d = deparse1_with_cutoff(cx, call, abbrev, MAX_CUTOFF, true, opts, -1)?;
    Ok(d.lines.join(&b'\n'))
}

/// [`deparse1line`] forcing the promises it meets
/// ([`deparse1_with_cutoff_forcing`]).
// R: deparse.c:deparse1line_ex
pub fn deparse1line_forcing(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    abbrev: bool,
    opts: i32,
) -> robigo_rtcore::RResult<Result<Vec<u8>, Fail>> {
    let d = deparse1_with_cutoff_forcing(cx, call, abbrev, MAX_CUTOFF, true, opts, -1)?;
    Ok(d.map(|d| d.lines.join(&b'\n')))
}

/// `LocalParseData`.
struct State<'g> {
    cx: &'g Cx,
    /// Whether an unforced promise stops the deparse for the caller to
    /// force it ([`deparse1_with_cutoff_forcing`]), or is an error.
    forcing: bool,
    /// The srcrefs' texts the forcing caller has evaluated (by address).
    sources: &'g [(usize, Vec<Vec<u8>>)],
    /// Pre-evaluated S4 `(slotlist, asS3)` objects (by address).
    s4_entries: &'g [(usize, Option<robigo_rtcore::Global>, Option<robigo_rtcore::Global>)],
    /// Materialized copies of package ALTREP objects (by original address).
    altreps: &'g [(usize, Ref<'g>)],
    lines: Vec<Vec<u8>>,
    linenumber: usize,
    len: usize,
    incurly: i32,
    inlist: i32,
    startline: bool,
    indent: i32,
    /// the precedence of the operator whose left operand is being
    /// deparsed (`d->left`), 0 elsewhere
    left: u8,
    buffer: Vec<u8>,
    cutoff: usize,
    backtick: bool,
    opts: i32,
    sourceable: bool,
    maxlines: usize,
    active: bool,
    /// a function argument: parenthesize `=` as an assignment
    fnarg: bool,
    pp: PrintParams<'static>,
}

/// `attr_type`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum AttrType {
    Unknown,
    Simple,
    /// no structure(*); names written as (n1 = v1, ..)
    OkNames,
    /// structure(*, <attr> = *, ..) for non-names only
    StrucAttr,
    /// structure(*, <attr> = *, ..) for names, too
    StrucNmsA,
}

fn sym_name<'g>(cx: &'g Cx, x: Ref<'g>) -> Char<'g> {
    x.as_sym().expect("robigo: a symbol").name(cx)
}

fn sym_is(x: Ref<'_>, name: &[u8]) -> bool {
    x.as_sym().is_some_and(|s| s.name_bytes() == name)
}

/// `isValidName` of a native string.
fn is_valid_name(b: &[u8]) -> bool {
    std::str::from_utf8(b).is_ok_and(robigo_syntax::is_valid_name)
}

/// `isUserBinop(s)`: a symbol `%...%`.
// R: Rinlinedfuns.h:isUserBinop
fn is_user_binop(s: Ref<'_>) -> bool {
    s.as_sym().is_some_and(|s| {
        let b = s.name_bytes();
        b.len() >= 2 && b[0] == b'%' && b[b.len() - 1] == b'%'
    })
}

/// `PPINFO(SYMVALUE(op))` when `op`'s base binding is a primitive, with
/// whether it is `[` (`PRIMVAL == 1` of `PP_SUBSET`).
///
/// GNU R binds every primitive of names.c in base; robigo-rt's base binds
/// the subset's. A names.c primitive that is unbound here is read as GNU R
/// has it bound: its `PPINFO` from names.c's table. (Only the kinds other
/// than `PP_FUNCALL` change the text: a `PP_FUNCALL` primitive deparses
/// as a closure's call does.)
fn sym_prim(cx: &Cx, op: Ref<'_>) -> Option<(PpInfo, bool)> {
    let sym = op.as_sym()?;
    let base = cx.base_env();
    let robigo_rtcore::View::Env(rho) = base.view() else { return None };
    match cx.frame_binding(rho, sym) {
        robigo_rtcore::Lookup::Bound(b) => match b.get(cx) {
            robigo_rtcore::BindingValue::Value(v) => {
                let name = prims::prim_name(cx, v)?;
                Some((pp_info(name), name == "["))
            }
            _ => None,
        },
        robigo_rtcore::Lookup::Unbound => {
            let name = std::str::from_utf8(sym.name_bytes()).ok()?;
            let info = pp_info(name);
            (info.kind != PpKind::Funcall).then_some((info, name == "["))
        }
        _ => None,
    }
}

/// `curlyahead(s)`: a call (or pairlist) whose function is `{`.
// R: deparse.c:curlyahead
fn curlyahead(s: Ref<'_>) -> bool {
    matches!(s.sexptype(), LISTSXP | LANGSXP | NILSXP) && s.as_cons().is_some_and(|c| sym_is(c.car(), b"{"))
}

/// The cells of a pairlist or call.
fn cells<'g>(s: Ref<'g>) -> impl Iterator<Item = robigo_rtcore::Cons<'g>> {
    let mut at = s.as_cons();
    std::iter::from_fn(move || {
        let c = at?;
        at = c.cdr().as_cons();
        Some(c)
    })
}

/// `length()` of a pairlist or call.
fn plen(s: Ref<'_>) -> usize {
    cells(s).count()
}

/// The `n`-th car of a pairlist (`CAR`, `CADR`, `CADDR`).
fn nth<'g>(cx: &'g Cx, s: Ref<'g>, n: usize) -> Ref<'g> {
    cells(s).nth(n).map(|c| c.car()).unwrap_or(cx.nil())
}

/// `needsparens(mainop, arg, left, deepLeft)`: whether `arg`, an operand
/// of `mainop` (on its left when `left`), needs parentheses.
// R: deparse.c:needsparens
fn needsparens(cx: &Cx, mainop: PpInfo, arg: Ref<'_>, left: bool, deep_left: u8) -> bool {
    let mp = mainop.prec as u8;
    if arg.sexptype() == LANGSXP {
        let head = arg.as_cons().unwrap().car();
        if head.sexptype() == SYMSXP {
            if let Some((mut arginfo, _)) = sym_prim(cx, head) {
                // Not all binary ops are binary!
                if matches!(arginfo.kind, PpKind::Binary | PpKind::Binary2) {
                    match plen(arg.as_cons().unwrap().cdr()) {
                        1 => {
                            // binary +/- precedence upgraded as unary
                            if arginfo.prec == Prec::Sum {
                                arginfo.prec = Prec::Sign;
                            }
                            arginfo.kind = PpKind::Unary;
                        }
                        2 => {}
                        _ => return false,
                    }
                }
                let ap = arginfo.prec as u8;
                let binary_like = |cmp: bool| {
                    if cmp && mainop.prec == Prec::Compare && arginfo.prec == Prec::Compare {
                        return true; // a < b < c is not legal syntax
                    }
                    mp > ap || (mp == ap && left == mainop.right_assoc)
                };
                return match arginfo.kind {
                    PpKind::Subset => {
                        if matches!(mainop.kind, PpKind::Dollar | PpKind::Subset) && mp > ap {
                            return false;
                        }
                        binary_like(true)
                    }
                    PpKind::Binary | PpKind::Binary2 => binary_like(true),
                    PpKind::Assign | PpKind::Assign2 | PpKind::Dollar => binary_like(false),
                    PpKind::Unary => (left && mp > ap) || (deep_left != 0 && deep_left > ap),
                    PpKind::For | PpKind::If | PpKind::While | PpKind::Repeat => left || deep_left != 0,
                    _ => false,
                };
            } else if is_user_binop(head) {
                let pc = Prec::Percent as u8;
                if mp > pc || (mp == pc && left == mainop.right_assoc) {
                    return true;
                }
            }
        }
    } else if arg.sexptype() == CPLXSXP && arg.len() == Some(1) {
        let ps = Prec::Sum as u8;
        if mp > ps || (mp == ps && left == mainop.right_assoc) {
            return true;
        }
    }
    false
}

/// `parenthesizeCaller(s)`: whether the function of a call needs
/// parentheses (`(f+g)(z)`, `(function(x) 1)(x)`; not `x$f(z)`, `x[n](z)`).
// R: deparse.c:parenthesizeCaller
fn parenthesize_caller(cx: &Cx, s: Ref<'_>) -> bool {
    if s.sexptype() == LANGSXP {
        let op = s.as_cons().unwrap().car();
        if op.sexptype() == SYMSXP {
            if is_user_binop(op) {
                return true; // %foo%
            }
            if let Some((info, _)) = sym_prim(cx, op) {
                return !(info.prec >= Prec::Subset
                    || matches!(info.kind, PpKind::Funcall | PpKind::Paren | PpKind::Curly));
            }
            false // regular function call
        } else {
            true // something strange, like (1)(x)
        }
    } else {
        s.sexptype() == CLOSXP
    }
}

/// `getAttrib(x, R_NamesSymbol)`: the names attribute, a pairlist's or a
/// call's tags (None when it has no tag), or a one-dimensional array's
/// first dimnames.
// R: attrib.c:getAttrib
enum Names<'g> {
    Attr(Ref<'g>),
    Tags(Vec<Char<'g>>),
}

impl<'g> Names<'g> {
    fn get(cx: &'g Cx, x: Ref<'g>) -> Option<Names<'g>> {
        if matches!(x.sexptype(), LISTSXP | LANGSXP | DOTSXP) {
            let mut any = false;
            let mut v = Vec::new();
            for c in cells(x) {
                let t = c.tag();
                if let Some(s) = t.as_sym() {
                    any = true;
                    v.push(s.name(cx));
                } else {
                    v.push(cx.blank_string());
                }
            }
            return any.then_some(Names::Tags(v));
        }
        let attrib = |n: &[u8]| robigo_rtbuiltins::attrib::get_value(x, n);
        if robigo_rtbuiltins::attrib::is_vector(x)
            && let Some(dim) = attrib(b"dim")
            && dim.len() == Some(1)
        {
            // isOneDimensionalArray
            if let Some(dn) = attrib(b"dimnames")
                && let robigo_rtcore::View::List(l) = dn.view()
            {
                let first = l.get(0);
                return (first.sexptype() != NILSXP).then_some(Names::Attr(first));
            }
            return None;
        }
        attrib(b"names").filter(|n| n.sexptype() != NILSXP).map(Names::Attr)
    }

    /// The `i`-th name (`NA_STRING` included).
    fn at(&self, i: usize) -> Option<Char<'g>> {
        match self {
            Names::Tags(v) => v.get(i).copied(),
            Names::Attr(a) => {
                let s = a.as_vector::<Char<'g>>()?;
                (i < s.len()).then(|| s.get(i))
            }
        }
    }

    fn strings(&self, cx: &'g Cx) -> Option<Vec<Char<'g>>> {
        match self {
            Names::Tags(v) => Some(v.clone()),
            Names::Attr(a) => {
                let _ = cx;
                let s = a.as_vector::<Char<'g>>()?;
                Some((0..s.len()).map(|i| s.get(i)).collect())
            }
        }
    }
}

impl<'g> State<'g> {
    /// `print2buff(strng, d)`.
    // R: deparse.c:print2buff
    fn print(&mut self, s: &[u8]) {
        if self.startline {
            self.startline = false;
            // if at the start of a line tab over
            self.printtab(self.indent);
        }
        self.buffer.extend_from_slice(s);
        self.len += s.len();
    }

    /// `printtab2buff(ntab, d)`: four spaces for each of the first four
    /// levels, then two.
    // R: deparse.c:printtab2buff
    fn printtab(&mut self, ntab: i32) {
        for i in 1..=ntab {
            let t: &[u8] = if i <= 4 { b"    " } else { b"  " };
            self.buffer.extend_from_slice(t);
            self.len += t.len();
        }
    }

    /// `writeline(d)`.
    // R: deparse.c:writeline
    fn writeline(&mut self) {
        if self.linenumber < self.maxlines {
            self.lines.push(std::mem::take(&mut self.buffer));
        }
        self.linenumber += 1;
        if self.linenumber >= self.maxlines {
            self.active = false;
        }
        // reset
        self.len = 0;
        self.buffer.clear();
        self.startline = true;
    }

    /// `linebreak(&lbreak, d)`.
    // R: deparse.c:linebreak
    fn linebreak(&mut self, lbreak: &mut bool) {
        if self.len > self.cutoff {
            if !*lbreak {
                *lbreak = true;
                self.indent += 1;
            }
            self.writeline();
        }
    }

    /// `quotify(name, quote)`: the name if it is syntactic (or empty), else
    /// `EncodeString(name, 0, quote, Rprt_adj_none)`.
    // R: deparse.c:quotify
    fn quotify(&mut self, name: Char<'_>, quote: u8) -> Result<(), Fail> {
        let b = name.bytes();
        if b.is_empty()
            || robigo_rtbuiltins::character::check_valid_name(self.cx.locale(), b)
                .map_err(|m| String::from_utf8_lossy(&m).into_owned())?
        {
            self.print(b);
        } else {
            let mut e = Vec::new();
            encode_string(
                &mut e,
                Some(robigo_rtbuiltins::coerce::text(name)),
                0,
                quote,
                Justify::None,
                false,
                &self.pp,
            );
            self.print(&e);
        }
        Ok(())
    }

    /// `translateChar(s)`.
    fn native(&self, c: Char<'_>) -> Result<Vec<u8>, Fail> {
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), self.cx.locale())
            .map(|b| b.into_owned())
            .map_err(|e| e.to_string())
    }

    /// `attr1(s, d)`: how the attributes of `s` are written; prints
    /// `structure(` when they need it.
    // R: deparse.c:attr1
    fn attr1(&mut self, s: Ref<'g>) -> AttrType {
        let cx = self.cx;
        let nm = Names::get(cx, s);
        let nice_names = self.opts & NICE_NAMES != 0;
        let show_attr = self.opts & SHOWATTRIBUTES != 0;
        let has_names = nm.is_some();
        let mut attr = AttrType::Unknown;
        if let Some(nm) = &nm {
            // ok only if there's no NA_character_,.. in names() nor all ""
            let ok_names = nice_names && usable_nice_names(cx, nm, robigo_rtbuiltins::util::is_vector_atomic(s));
            if !ok_names {
                attr = if show_attr { AttrType::StrucNmsA } else { AttrType::OkNames }; // even when not ok
            }
        }
        if attr == AttrType::Unknown {
            for a in robigo_rtbuiltins::attrib::attrs(s) {
                let tag = a.tag.as_ref();
                if has_names && sym_is(tag, b"names") {
                    // also ok_names = true
                } else if show_attr && !sym_is(tag, b"srcref") {
                    attr = AttrType::StrucAttr;
                    break;
                }
            }
        }
        if attr == AttrType::Unknown {
            attr = if has_names { AttrType::OkNames } else { AttrType::Simple };
        }
        if attr >= AttrType::StrucAttr {
            self.print(b"structure(");
        }
        attr
    }

    /// `attr2(s, d, not_names)`: `, tag = value` for each attribute, then
    /// `)`.
    // R: deparse.c:attr2
    fn attr2(&mut self, s: Ref<'g>, not_names: bool) -> DResult {
        for a in robigo_rtbuiltins::attrib::attrs(s) {
            let tag = a.tag.as_ref();
            if sym_is(tag, b"srcref") || (sym_is(tag, b"names") && not_names) {
                continue;
            }
            self.print(b", ");
            let n = a.tag.name_bytes();
            match n {
                b"dim" | b"dimnames" | b"names" | b"tsp" | b"levels" => self.print(n),
                _ => {
                    // TAG(a) might contain spaces etc
                    let opts = self.opts;
                    self.opts = SIMPLEDEPARSE; // turn off quote()ing
                    if is_valid_name(n) {
                        self.deparse2buff(tag)?;
                    } else {
                        self.print(b"\"");
                        self.deparse2buff(tag)?;
                        self.print(b"\"");
                    }
                    self.opts = opts;
                }
            }
            self.print(b" = ");
            let fnarg = self.fnarg;
            self.fnarg = true;
            self.deparse2buff(a.value)?;
            self.fnarg = fnarg;
        }
        self.print(b")");
        Ok(())
    }

    /// `deparse2buff(s, d)`: the recursive part of deparsing.
    // R: deparse.c:deparse2buff
    fn deparse2buff(&mut self, s: Ref<'g>) -> DResult {
        let cx = self.cx;
        let fnarg = self.fnarg;
        let d_opts_in = self.opts;
        self.fnarg = false;
        // This flag should only be set when recursing through the LHS of
        // binary ops, so by default we reset to zero
        let prev_left = self.left;
        self.left = 0;
        if !self.active {
            return Ok(());
        }
        if s.is_s4() {
            // R: deparse.c:deparse2buff (IS_S4_OBJECT)
            let class = robigo_rtbuiltins::attrib::get_value(s, b"class");
            let cl_def = class.and_then(|c| c.as_vector::<Char<'_>>()).filter(|v| !v.is_empty()).map(|v| v.get(0));
            if let Some(cl_ch) = cl_def {
                let addr = s.sexp().as_ptr() as usize;
                let Some((_, sl, s3)) = self.s4_entries.iter().find(|(k, _, _)| *k == addr) else {
                    if self.forcing {
                        return Err(Stop::S4(self.cx.global(s)));
                    }
                    return Err("robigo: deparse of an S4 object is not implemented yet".into());
                };
                self.print(b"new(\"");
                let st = robigo_rtbuiltins::coerce::text(cl_ch);
                match robigo_rtbuiltins::text::to_native(st, self.cx.locale()) {
                    Ok(b) => self.print(&b),
                    Err(_) => self.print(cl_ch.bytes()),
                }
                self.print(b"\", ");
                if let Some(sl_g) = sl {
                    self.vec2buff(sl_g.bind(self.cx), true)?;
                }
                if let Some(s3_g) = s3 {
                    self.print(b", ");
                    self.deparse2buff(s3_g.bind(self.cx))?;
                }
                self.print(b")");
            } else if class.is_none() && !robigo_rtbuiltins::attrib::has_attrib(s) {
                self.print(b"getClass(\"S4\")@prototype");
            } else {
                self.sourceable = false;
                self.print(b"<S4 object of class ");
                self.deparse2buff(class.unwrap_or_else(|| self.cx.nil()))?;
                self.print(b">");
            }
            return Ok(());
        }
        // a package class's length and elements are its C methods' (M5), and
        // so are its names' or dimnames' when they are one
        let s = if crate::print::has_package_altrep(s) {
            let addr = s.sexp().as_ptr() as usize;
            if let Some(&(_, mat)) = self.altreps.iter().find(|&&(a, _)| a == addr) {
                mat
            } else if self.forcing {
                return Err(Stop::Altrep(self.cx.global(s)));
            } else {
                return Err("robigo: deparse of a package ALTREP vector is not implemented yet".into());
            }
        } else {
            s
        };
        match s.sexptype() {
            NILSXP => self.print(b"NULL"),
            SYMSXP => {
                let name = sym_name(self.cx, s);
                let doquote = d_opts_in & QUOTEEXPRESSIONS != 0 && !name.bytes().is_empty();
                let mut attr = AttrType::Simple;
                if doquote {
                    attr = if d_opts_in & SHOW_ATTR_OR_NMS != 0 { self.attr1(s) } else { AttrType::Simple };
                    self.print(b"quote(");
                }
                if d_opts_in & S_COMPAT != 0 {
                    self.quotify(name, b'"')?;
                } else if self.backtick {
                    self.quotify(name, b'`')?;
                } else {
                    self.print(name.bytes());
                }
                if doquote {
                    self.print(b")");
                    if attr >= AttrType::StrucAttr {
                        self.attr2(s, attr == AttrType::StrucAttr)?;
                    }
                }
            }
            CHARSXP => {
                let t = self.native(s.as_char().unwrap())?;
                self.print(&t);
            }
            SPECIALSXP | BUILTINSXP => {
                self.print(b".Primitive(\"");
                self.print(prims::prim_name(cx, s).unwrap_or("").as_bytes());
                self.print(b"\")");
            }
            PROMSXP => {
                let p = match s.view() {
                    robigo_rtcore::View::Promise(p) => p,
                    _ => unreachable!(),
                };
                if self.opts & DELAYPROMISES != 0 {
                    self.sourceable = false;
                    self.print(b"<promise: ");
                    self.opts &= !QUOTEEXPRESSIONS; // don't want delay(quote())
                    // PREXPR: byte code's source for a promise of
                    // compiled code
                    self.deparse2buff(robigo_rtbuiltins::bytecode::expr(cx, p.code()))?;
                    self.opts = d_opts_in;
                    self.print(b">");
                } else if p.value().sexp() != cx.unbound().sexp() {
                    // eval uses env of promise: a forced one is its value
                    self.deparse2buff(p.value())?;
                } else if self.forcing {
                    // eval(s, R_EmptyEnv): the caller forces it and deparses
                    // again (deparse1_with_cutoff_forcing)
                    return Err(Stop::Unforced(cx.global(s)));
                } else {
                    return Err(UNFORCED.into());
                }
            }
            CLOSXP => {
                let clo = match s.view() {
                    robigo_rtcore::View::Closure(c) => c,
                    _ => unreachable!(),
                };
                let attr = if d_opts_in & SHOW_ATTR_OR_NMS != 0 { self.attr1(s) } else { AttrType::Simple };
                // with useSource, a function with a srcref is its source text
                // (src2buff1: as.character(srcref) evaluated in base)
                // R: deparse.c:deparse2buff (case CLOSXP), src2buff1
                if self.opts & USESOURCE != 0
                    && let Some(sr) = robigo_rtbuiltins::attrib::get_value(s, b"srcref")
                    && sr.sexptype() != NILSXP
                {
                    self.src2buff1(sr)?;
                    if attr >= AttrType::StrucAttr {
                        self.attr2(s, attr == AttrType::StrucAttr)?;
                    }
                    return Ok(());
                }
                // We have established that we don't want to use the source
                // for this function
                self.opts &= SIMPLE_OPTS & !USESOURCE;
                self.print(b"function (");
                self.args2buff(clo.formals(), false, true)?;
                self.print(b") ");
                self.writeline();
                // BODY_EXPR(s): byte code's source
                self.deparse2buff(robigo_rtbuiltins::bytecode::expr(self.cx, clo.body()))?;
                self.opts = d_opts_in;
                if attr >= AttrType::StrucAttr {
                    self.attr2(s, attr == AttrType::StrucAttr)?;
                }
            }
            ENVSXP => {
                self.sourceable = false;
                self.print(b"<environment>");
            }
            VECSXP => {
                let attr = if d_opts_in & SHOW_ATTR_OR_NMS != 0 { self.attr1(s) } else { AttrType::Simple };
                self.print(b"list(");
                self.opts = d_opts_in; // vec2buff() must use unchanged d
                self.vec2buff(s, attr == AttrType::OkNames || attr == AttrType::StrucAttr)?;
                self.opts |= NICE_NAMES;
                self.print(b")");
                if attr >= AttrType::StrucAttr {
                    self.attr2(s, attr == AttrType::StrucAttr)?;
                }
                self.opts = d_opts_in;
            }
            EXPRSXP => {
                let attr = if d_opts_in & SHOW_ATTR_OR_NMS != 0 { self.attr1(s) } else { AttrType::Simple };
                if s.len() == Some(0) {
                    self.print(b"expression()");
                } else {
                    let loc = self.opts;
                    self.print(b"expression(");
                    self.opts &= SIMPLE_OPTS;
                    self.vec2buff(s, attr == AttrType::OkNames || attr == AttrType::StrucAttr)?;
                    self.opts = loc;
                    self.print(b")");
                }
                if attr >= AttrType::StrucAttr {
                    self.attr2(s, attr == AttrType::StrucAttr)?;
                }
                self.opts = d_opts_in;
            }
            LISTSXP => {
                let attr = if d_opts_in & SHOW_ATTR_OR_NMS != 0 { self.attr1(s) } else { AttrType::Simple };
                // pairlist(x=) cannot be evaluated, hence with missings we
                // use as.pairlist(alist(...)) to allow evaluation of
                // deparsed formals
                let missing = cells(s).any(|c| c.car().sexp() == cx.missing_arg().sexp());
                self.print(if missing { b"as.pairlist(alist(" as &[u8] } else { b"pairlist(" });
                self.inlist += 1;
                let all: Vec<_> = cells(s).collect();
                for (k, c) in all.iter().enumerate() {
                    if c.tag().sexptype() != NILSXP {
                        self.opts = SIMPLEDEPARSE; // turn off quote()ing
                        self.deparse2buff(c.tag())?;
                        self.opts = d_opts_in;
                        self.print(b" = ");
                    }
                    self.deparse2buff(c.car())?;
                    if k + 1 < all.len() {
                        self.print(b", ");
                    }
                }
                self.print(if missing { b"))" as &[u8] } else { b")" });
                self.inlist -= 1;
                if attr >= AttrType::StrucAttr {
                    self.attr2(s, attr == AttrType::StrucAttr)?;
                }
            }
            LANGSXP => self.language(s, fnarg, prev_left, d_opts_in)?,
            STRSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP => self.vector2buff(s)?,
            EXTPTRSXP => {
                self.sourceable = false;
                let addr = match s.view() {
                    robigo_rtcore::View::ExtPtr(p) => p.addr(),
                    _ => unreachable!(),
                };
                let t = format!("<pointer: {}>", crate::print::c_pointer(addr as usize));
                let t = &t.as_bytes()[..t.len().min(31)];
                self.print(t);
            }
            BCODESXP => {
                self.sourceable = false;
                self.print(b"<bytecode>");
            }
            WEAKREFSXP => {
                self.sourceable = false;
                self.print(b"<weak reference>");
            }
            OBJSXP => {
                self.sourceable = false;
                self.print(b"<object>");
            }
            t => {
                // UNIMPLEMENTED_TYPE("deparse2buff", s)
                let msg =
                    format!("unimplemented type '{}' in '{}'\n", robigo_rtbuiltins::util::type2char(t), "deparse2buff");
                return Err(msg.into());
            }
        }
        self.left = prev_left;
        Ok(())
    }

    /// The LANGSXP case of `deparse2buff`.
    // R: deparse.c:deparse2buff (case LANGSXP)
    fn language(&mut self, s0: Ref<'g>, fnarg: bool, prev_left: u8, d_opts_in: i32) -> DResult {
        let cx = self.cx;
        if robigo_rtbuiltins::attrib::has_attrib(s0) {
            self.sourceable = false;
        }
        let op = s0.as_cons().unwrap().car();
        let mut doquote = false;
        let maybe_quote = d_opts_in & QUOTEEXPRESSIONS != 0;
        if maybe_quote {
            // do *not* quote() formulas
            doquote = !sym_is(op, b"~");
            if doquote {
                self.print(b"quote(");
                self.opts &= SIMPLE_OPTS;
            } else {
                self.opts &= !QUOTEEXPRESSIONS;
            }
        }
        if op.sexptype() == SYMSXP {
            let prim = sym_prim(cx, op);
            let userbinop = prim.is_none() && is_user_binop(op);
            if prim.is_some() || userbinop {
                let s = s0.as_cons().unwrap().cdr();
                let opname = sym_name(self.cx, op).bytes();
                let mut fop = if userbinop {
                    if Names::get(cx, s).is_none() {
                        // not quite right for spacing, but can't be unary
                        PpInfo { kind: PpKind::Binary2, prec: Prec::Percent, right_assoc: false }
                    } else {
                        // if args are named, deparse as function call (PR#15350)
                        PpInfo { kind: PpKind::Funcall, prec: Prec::Fn, right_assoc: false }
                    }
                } else {
                    prim.unwrap().0
                };
                let single_bracket = prim.is_some_and(|p| p.1);
                match fop.kind {
                    PpKind::Binary => match plen(s) {
                        1 => {
                            fop.kind = PpKind::Unary;
                            if fop.prec == Prec::Sum {
                                // binary +/- precedence upgraded as unary
                                fop.prec = Prec::Sign;
                            }
                        }
                        2 => {}
                        _ => fop.kind = PpKind::Funcall,
                    },
                    PpKind::Binary2 => {
                        if plen(s) != 2 {
                            fop.kind = PpKind::Funcall;
                        } else if userbinop {
                            fop.kind = PpKind::Binary;
                        }
                    }
                    PpKind::Dollar => {
                        if plen(s) != 2 {
                            fop.kind = PpKind::Funcall;
                        } else {
                            let rhs = nth(cx, s, 1);
                            let valid_string = rhs.sexptype() == STRSXP
                                && rhs.len().unwrap_or(0) > 0
                                && rhs.as_vector::<Char<'_>>().unwrap().get(0) != cx.na_string();
                            if rhs.sexptype() != SYMSXP && !valid_string {
                                fop.kind = PpKind::Funcall;
                            }
                        }
                    }
                    _ => {}
                }
                let car = nth(cx, s, 0);
                let cadr = nth(cx, s, 1);
                match fop.kind {
                    PpKind::If => {
                        self.print(b"if (");
                        // print the predicate
                        self.deparse2buff(car)?;
                        self.print(b") ");
                        let mut lookahead = false;
                        if self.incurly != 0 && self.inlist == 0 {
                            lookahead = curlyahead(cadr);
                            if !lookahead {
                                self.writeline();
                                self.indent += 1;
                            }
                        }
                        // need to find out if there is an else
                        if plen(s) > 2 {
                            self.deparse2buff(cadr)?;
                            if self.incurly != 0 && self.inlist == 0 {
                                self.writeline();
                                if !lookahead {
                                    self.indent -= 1;
                                }
                            } else {
                                self.print(b" ");
                            }
                            self.print(b"else ");
                            self.deparse2buff(nth(cx, s, 2))?;
                        } else {
                            self.deparse2buff(cadr)?;
                            if self.incurly != 0 && !lookahead && self.inlist == 0 {
                                self.indent -= 1;
                            }
                        }
                    }
                    PpKind::While => {
                        self.print(b"while (");
                        self.deparse2buff(car)?;
                        self.print(b") ");
                        self.deparse2buff(cadr)?;
                    }
                    PpKind::For => {
                        self.print(b"for (");
                        self.deparse2buff(car)?;
                        self.print(b" in ");
                        self.deparse2buff(cadr)?;
                        self.print(b") ");
                        self.deparse2buff(nth(cx, s, 2))?;
                    }
                    PpKind::Repeat => {
                        self.print(b"repeat ");
                        self.deparse2buff(car)?;
                    }
                    PpKind::Curly => {
                        self.print(b"{");
                        self.incurly += 1;
                        self.indent += 1;
                        self.writeline();
                        for c in cells(s) {
                            self.deparse2buff(c.car())?;
                            self.writeline();
                        }
                        self.indent -= 1;
                        self.print(b"}");
                        self.incurly -= 1;
                    }
                    PpKind::Paren => {
                        self.print(b"(");
                        self.deparse2buff(car)?;
                        self.print(b")");
                    }
                    PpKind::Subset => {
                        let parens = needsparens(cx, fop, car, true, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        // PRIMVAL(SYMVALUE(op)) == 1 is `[`
                        let single = single_bracket;
                        self.print(if single { b"[" as &[u8] } else { b"[[" });
                        self.args2buff(s.as_cons().map(|c| c.cdr()).unwrap_or(cx.nil()), false, false)?;
                        self.print(if single { b"]" as &[u8] } else { b"]]" });
                    }
                    PpKind::Funcall | PpKind::Return => {
                        let name = sym_name(self.cx, op);
                        if self.backtick {
                            self.quotify(name, b'`')?;
                        } else {
                            self.quotify(name, b'"')?;
                        }
                        self.print(b"(");
                        self.inlist += 1;
                        self.args2buff(s, false, false)?;
                        self.inlist -= 1;
                        self.print(b")");
                    }
                    PpKind::Foreign => {
                        self.print(opname); // ASCII
                        self.print(b"(");
                        self.inlist += 1;
                        self.args2buff(s, true, false)?;
                        self.inlist -= 1;
                        self.print(b")");
                    }
                    PpKind::Function => {
                        let srcs = nth(cx, s, 2);
                        if self.opts & USESOURCE == 0 || srcs.sexptype() != STRSXP {
                            self.print(opname); // ASCII
                            self.print(b"(");
                            self.args2buff(car, false, true)?;
                            self.print(b") ");
                            self.deparse2buff(cadr)?;
                        } else {
                            let srcs = if srcs.needs_rooted_altrep() {
                                let addr = srcs.sexp().as_ptr() as usize;
                                if let Some(&(_, mat)) = self.altreps.iter().find(|&&(a, _)| a == addr) {
                                    mat
                                } else if self.forcing {
                                    return Err(Stop::Altrep(self.cx.global(srcs)));
                                } else {
                                    return Err(
                                        "robigo: deparse of a package ALTREP vector is not implemented yet".into()
                                    );
                                }
                            } else {
                                srcs
                            };
                            let v = srcs.as_vector::<Char<'_>>().unwrap();
                            for i in 0..v.len() {
                                let t = self.native(v.get(i))?;
                                self.print(&t);
                                self.writeline();
                            }
                        }
                    }
                    PpKind::Assign | PpKind::Assign2 => {
                        let outerparens = fnarg && opname == b"=";
                        if outerparens {
                            self.print(b"(");
                        }
                        let mut parens = needsparens(cx, fop, car, true, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { fop.prec as u8 };
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        self.print(b" ");
                        self.print(opname); // ASCII
                        self.print(b" ");
                        parens = needsparens(cx, fop, cadr, false, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { prev_left };
                        self.deparse2buff(cadr)?;
                        if parens {
                            self.print(b")");
                        }
                        if outerparens {
                            self.print(b")");
                        }
                        self.left = 0;
                    }
                    PpKind::Dollar => {
                        let mut parens = needsparens(cx, fop, car, true, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { fop.prec as u8 };
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        self.print(opname); // ASCII
                        // temp fix to handle printing of x$a's
                        let str0 = (cadr.sexptype() == STRSXP)
                            .then(|| cadr.as_vector::<Char<'_>>().unwrap())
                            .filter(|v| !v.is_empty())
                            .map(|v| v.get(0));
                        if let Some(c) = str0
                            && is_valid_name(
                                &robigo_rtbuiltins::text::to_native(
                                    robigo_rtbuiltins::coerce::text(c),
                                    self.cx.locale(),
                                )
                                .unwrap_or_else(|_| std::borrow::Cow::Borrowed(c.bytes())),
                            )
                        {
                            self.deparse2buff(c.as_ref())?;
                        } else {
                            parens = needsparens(cx, fop, cadr, false, prev_left);
                            if parens {
                                self.print(b"(");
                            }
                            self.left = if parens { 0 } else { prev_left };
                            self.deparse2buff(cadr)?;
                            if parens {
                                self.print(b")");
                            }
                        }
                        self.left = 0;
                    }
                    PpKind::Binary => {
                        let mut lbreak = false;
                        let mut parens = needsparens(cx, fop, car, true, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { fop.prec as u8 };
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        self.print(b" ");
                        self.print(opname); // ASCII
                        self.print(b" ");
                        self.linebreak(&mut lbreak);
                        parens = needsparens(cx, fop, cadr, false, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { prev_left };
                        self.deparse2buff(cadr)?;
                        if parens {
                            self.print(b")");
                        }
                        if lbreak {
                            self.indent -= 1;
                        }
                        self.left = 0;
                    }
                    PpKind::Binary2 => {
                        // no space between op and args
                        let mut parens = needsparens(cx, fop, car, true, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { fop.prec as u8 };
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        self.print(opname); // ASCII
                        parens = needsparens(cx, fop, cadr, false, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { prev_left };
                        self.deparse2buff(cadr)?;
                        if parens {
                            self.print(b")");
                        }
                        self.left = 0;
                    }
                    PpKind::Unary => {
                        self.print(opname); // ASCII
                        let parens = needsparens(cx, fop, car, false, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { prev_left };
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        self.left = 0;
                    }
                    PpKind::Break => self.print(b"break"),
                    PpKind::Next => self.print(b"next"),
                    PpKind::Subass => {
                        if self.opts & S_COMPAT != 0 {
                            self.print(b"\"");
                            self.print(opname); // ASCII
                            self.print(b"'(");
                        } else {
                            self.print(b"`");
                            self.print(opname); // ASCII
                            self.print(b"`(");
                        }
                        self.args2buff(s, false, false)?;
                        self.print(b")");
                    }
                    PpKind::Invalid => {
                        self.sourceable = false;
                        return Err("unimplemented feature in deparse2buff".into());
                    }
                }
            } else {
                // a closure, or unbound in base: a regular call (`::` and
                // `:::`, the special cases here, are primitives in 4.6.2)
                if d_opts_in & S_COMPAT != 0 {
                    self.quotify(sym_name(self.cx, op), b'\'')?;
                } else {
                    self.quotify(sym_name(self.cx, op), b'`')?;
                }
                self.print(b"(");
                self.args2buff(s0.as_cons().unwrap().cdr(), false, false)?;
                self.print(b")");
            }
        } else {
            // a function object, or a lambda expression
            if parenthesize_caller(cx, op) {
                self.print(b"(");
                self.deparse2buff(op)?;
                self.print(b")");
            } else {
                self.deparse2buff(op)?;
            }
            self.print(b"(");
            self.args2buff(s0.as_cons().unwrap().cdr(), false, false)?;
            self.print(b")");
        }
        if maybe_quote {
            self.opts = d_opts_in;
            if doquote {
                self.print(b")");
            }
        }
        Ok(())
    }

    /// `deparse2buf_name(nv, i, d)`: `name = ` for element `i`, when it
    /// has a name.
    // R: deparse.c:deparse2buf_name
    fn name_eq(&mut self, nv: &Option<Names<'g>>, i: usize) -> DResult {
        // (NA_STRING is a name: CHAR(NA_STRING) is "NA", not syntactic)
        let Some(c) = nv.as_ref().and_then(|nv| nv.at(i)) else { return Ok(()) };
        if c.bytes().is_empty() {
            return Ok(());
        }
        let t = self.native(c)?;
        if is_valid_name(&t) {
            self.deparse2buff(c.as_ref())?;
        } else if self.backtick {
            self.print(b"`");
            self.deparse2buff(c.as_ref())?;
            self.print(b"`");
        } else {
            self.print(b"\"");
            self.deparse2buff(c.as_ref())?;
            self.print(b"\"");
        }
        self.print(b" = ");
        Ok(())
    }

    /// One element of an atomic vector as `EncodeElement(x, i, quote, '.')`
    /// writes it: in its own format, at 15 digits.
    // R: printutils.c:EncodeElement0
    fn encode_element(&self, x: Ref<'_>, i: usize, quote: u8, out: &mut Vec<u8>) {
        encode_element(self.cx, x, i, quote, &self.pp, out);
    }

    /// `vector2buff(vector, d)`: an atomic vector.
    // R: deparse.c:vector2buff
    fn vector2buff(&mut self, vector: Ref<'g>) -> DResult {
        let cx = self.cx;
        let d_opts_in = self.opts;
        let t = vector.sexptype();
        let tlen = vector.len().unwrap();
        let quote = if t == STRSXP { b'"' } else { 0 };
        let mut surround = false;
        // := true iff integer sequence 'm:n' (up *or* down)
        let mut int_seq = false;
        let ints = (t == INTSXP).then(|| vector.as_vector::<i32>().unwrap());
        if let Some(v) = ints
            && tlen > 1
        {
            let d_i = v.get(1) as f64 - v.get(0) as f64;
            int_seq = v.get(0) != i32::MIN && v.get(1) != i32::MIN && d_i.abs() == 1.0;
            if int_seq {
                for i in 2..tlen {
                    if v.get(i) == i32::MIN || (v.get(i) as f64 - v.get(i - 1) as f64) != d_i {
                        int_seq = false;
                        break;
                    }
                }
            }
        }
        let mut nv = None;
        let mut do_names = d_opts_in & SHOW_ATTR_OR_NMS != 0;
        if do_names {
            nv = Names::get(cx, vector);
            if nv.is_none() {
                do_names = false;
            }
        }
        let str_names = do_names && (int_seq || tlen == 0);
        let mut need_c = tlen > 1;
        if str_names {
            self.opts &= !NICE_NAMES;
        }
        let attr = if d_opts_in & SHOW_ATTR_OR_NMS != 0 { self.attr1(vector) } else { AttrType::Simple };
        if do_names {
            do_names = attr == AttrType::OkNames || attr == AttrType::StrucAttr;
        }
        if !need_c {
            need_c = do_names; // c(a = *) but not c(1)
        }
        let mut buf = Vec::new();
        if tlen == 0 {
            self.print(match t {
                LGLSXP => b"logical(0)" as &[u8],
                INTSXP => b"integer(0)",
                REALSXP => b"numeric(0)",
                CPLXSXP => b"complex(0)",
                STRSXP => b"character(0)",
                _ => b"raw(0)",
            });
        } else if let Some(vec) = ints {
            // We treat integer separately, as S_compatible is relevant.
            if int_seq {
                // m:n
                self.encode_element(vector, 0, b'"', &mut buf);
                self.print(&buf);
                self.print(b":");
                buf.clear();
                self.encode_element(vector, tlen - 1, b'"', &mut buf);
                self.print(&buf);
            } else {
                let add_l = self.opts & KEEPINTEGER != 0 && self.opts & S_COMPAT == 0;
                let mut all_na = self.opts & KEEPNA != 0 || add_l;
                if (0..tlen).any(|i| vec.get(i) != i32::MIN) {
                    all_na = false;
                }
                if self.opts & KEEPINTEGER != 0 && self.opts & S_COMPAT != 0 {
                    self.print(b"as.integer(");
                    surround = true;
                }
                all_na = all_na && self.opts & S_COMPAT == 0;
                if need_c {
                    self.print(b"c(");
                }
                for i in 0..tlen {
                    if do_names {
                        self.name_eq(&nv, i)?;
                    }
                    if all_na && vec.get(i) == i32::MIN {
                        self.print(b"NA_integer_");
                    } else {
                        buf.clear();
                        self.encode_element(vector, i, quote, &mut buf);
                        self.print(&buf);
                        if add_l && vec.get(i) != i32::MIN {
                            self.print(b"L");
                        }
                    }
                    if i < tlen - 1 {
                        self.print(b", ");
                    }
                    if tlen > 1 && self.len > self.cutoff {
                        self.writeline();
                    }
                    if !self.active {
                        break;
                    }
                }
                if need_c {
                    self.print(b")");
                }
                if surround {
                    self.print(b")");
                }
            }
        } else {
            let keepna = self.opts & KEEPNA != 0;
            let scompat = self.opts & S_COMPAT != 0;
            let mut all_na = keepna;
            let reals = (t == REALSXP).then(|| vector.as_vector::<f64>().unwrap());
            let cplx = (t == CPLXSXP).then(|| vector.as_vector::<Rcomplex>().unwrap());
            let strs = (t == STRSXP).then(|| vector.as_vector::<Char<'_>>().unwrap());
            if keepna && let Some(v) = reals {
                if (0..tlen).any(|i| !is_na(v.get(i))) {
                    all_na = false;
                }
                if all_na && scompat {
                    self.print(b"as.double(");
                    surround = true;
                }
            } else if keepna && let Some(v) = cplx {
                if (0..tlen).any(|i| !is_na(v.get(i).r) && !is_na(v.get(i).i)) {
                    all_na = false;
                }
                if all_na && scompat {
                    self.print(b"as.complex(");
                    surround = true;
                }
            } else if keepna && let Some(v) = strs {
                if (0..tlen).any(|i| v.get(i) != cx.na_string()) {
                    all_na = false;
                }
                if all_na && scompat {
                    self.print(b"as.character(");
                    surround = true;
                }
            } else if t == RAWSXP {
                self.print(b"as.raw(");
                surround = true;
            }
            if need_c {
                self.print(b"c(");
            }
            all_na = all_na && !scompat;
            for i in 0..tlen {
                if do_names {
                    self.name_eq(&nv, i)?;
                }
                buf.clear();
                if all_na && reals.is_some_and(|v| is_na(v.get(i))) {
                    buf.extend_from_slice(b"NA_real_");
                } else if let Some(z) = cplx.map(|v| v.get(i))
                    && is_na(z.r)
                    && is_na(z.i)
                {
                    if all_na {
                        buf.extend_from_slice(b"NA_complex_");
                    } else {
                        self.encode_element(vector, i, quote, &mut buf);
                    }
                } else if let Some(z) = cplx.map(|v| v.get(i))
                    && (z.r.is_nan() || !z.i.is_finite())
                {
                    self.encode_non_finite_complex(z, &mut buf);
                } else if all_na && strs.is_some_and(|v| v.get(i) == cx.na_string()) {
                    buf.extend_from_slice(b"NA_character_");
                } else if t == REALSXP && scompat {
                    // R: deparse.c:1771-1774, printutils.c:EncodeReal2
                    let x = reals.unwrap().get(i);
                    let f = format_real(&[x], 0, &self.pp);
                    encode_real2(&mut buf, x, f, &self.pp);
                } else if t == RAWSXP {
                    encode_raw(&mut buf, vector.as_vector::<u8>().unwrap().get(i), b"0x");
                } else if matches!(t, REALSXP | CPLXSXP) && self.opts & (HEXNUMERIC | DIGITS17) != 0 {
                    // R: deparse.c:1786-1816
                    let hex = self.opts & HEXNUMERIC != 0;
                    let fmt_f64 = |spec: &[u8], x: f64, out: &mut Vec<u8>| {
                        robigo_text::printf::Spec::parse(spec).unwrap().double(out, x);
                    };
                    match t {
                        REALSXP => {
                            let x = reals.unwrap().get(i);
                            if x.is_finite() {
                                fmt_f64(if hex { b"%a" } else { b"%.17g" }, x, &mut buf);
                            } else {
                                self.encode_element(vector, i, quote, &mut buf);
                            }
                        }
                        _ => {
                            let z = cplx.unwrap().get(i);
                            if z.r.is_finite() && z.i.is_finite() {
                                if hex {
                                    fmt_f64(b"%a", z.r, &mut buf);
                                    buf.extend_from_slice(b" + ");
                                    fmt_f64(b"%a", z.i, &mut buf);
                                    buf.push(b'i');
                                } else {
                                    fmt_f64(b"%.17g", z.r, &mut buf);
                                    fmt_f64(b"%+.17g", z.i, &mut buf);
                                    buf.push(b'i');
                                }
                            } else {
                                self.encode_element(vector, i, quote, &mut buf);
                            }
                        }
                    }
                } else {
                    self.encode_element(vector, i, quote, &mut buf);
                }
                self.print(&buf);
                if i < tlen - 1 {
                    self.print(b", ");
                }
                if tlen > 1 && self.len > self.cutoff {
                    self.writeline();
                }
                if !self.active {
                    break;
                }
            }
            if need_c {
                self.print(b")");
            }
            if surround {
                self.print(b")");
            }
        }
        if attr >= AttrType::StrucAttr {
            self.attr2(vector, attr == AttrType::StrucAttr)?;
        }
        if str_names {
            self.opts = d_opts_in;
        }
        Ok(())
    }

    /// `EncodeNonFiniteComplexElement(x, buff)`: `complex(real=, imaginary=)`,
    /// since `1+Infi` or `3+NaNi` do not parse.
    // R: deparse.c:EncodeNonFiniteComplexElement
    fn encode_non_finite_complex(&self, x: Rcomplex, out: &mut Vec<u8>) {
        let (fr, fi) = format_complex(&[(x.r, x.i)], 0, &self.pp);
        out.extend_from_slice(b"complex(real=");
        encode_real0(out, x.r, fr, b".", &self.pp);
        out.extend_from_slice(b", imaginary=");
        encode_real0(out, x.i, fi, b".", &self.pp);
        out.push(b')');
    }

    /// `src2buff1(srcref, d)`: the srcref's text, `as.character(srcref)`
    /// evaluated in base, line by line. That is R code: the deparse stops
    /// for it ([`Stop::Source`]) and the forcing caller evaluates it and
    /// deparses again with the text.
    // R: deparse.c:src2buff1
    fn src2buff1(&mut self, sr: Ref<'g>) -> DResult {
        let key = sr.sexp().as_ptr() as usize;
        let Some((_, lines)) = self.sources.iter().find(|(k, _)| *k == key) else {
            if !self.forcing {
                return Err("robigo: deparse from a srcref outside print and deparse is not implemented yet".into());
            }
            return Err(Stop::Source(self.cx.global(sr)));
        };
        let n = lines.len();
        for (i, l) in lines.iter().enumerate() {
            self.print(l);
            if i + 1 < n {
                self.writeline();
            }
        }
        Ok(())
    }

    /// `src2buff(sv, k, d)`: source element `k` of the srcref list `sv`, if
    /// it has one (true), else nothing (false).
    // R: deparse.c:src2buff
    fn src2buff(&mut self, sv: Option<Ref<'g>>, k: usize) -> Result<bool, Stop> {
        let Some(sv) = sv else { return Ok(false) };
        let t = match sv.view() {
            robigo_rtcore::View::List(l) if l.len() > k => l.get(k),
            _ => return Ok(false),
        };
        if t.sexptype() == NILSXP {
            return Ok(false);
        }
        self.src2buff1(t)?;
        Ok(true)
    }

    /// `vec2buff(v, d, do_names)`: the elements of a list or expression
    /// vector.
    // R: deparse.c:vec2buff
    fn vec2buff(&mut self, v: Ref<'g>, do_names: bool) -> DResult {
        let cx = self.cx;
        let mut lbreak = false;
        let n = v.len().unwrap();
        let nv = if do_names { Names::get(cx, v) } else { None };
        // with useSource, an element with a srcref is its source text
        let sv = if self.opts & USESOURCE != 0 {
            robigo_rtbuiltins::attrib::get_value(v, b"srcref").filter(|s| s.sexptype() == VECSXP)
        } else {
            None
        };
        let elts = match v.view() {
            robigo_rtcore::View::List(l) | robigo_rtcore::View::Expr(l) => l,
            _ => unreachable!(),
        };
        for i in 0..n {
            if i > 0 {
                self.print(b", ");
            }
            self.linebreak(&mut lbreak);
            if nv.is_some() {
                self.name_eq(&nv, i)?;
            }
            if !self.src2buff(sv, i)? {
                self.deparse2buff(elts.get(i))?;
            }
        }
        if lbreak {
            self.indent -= 1;
        }
        Ok(())
    }

    /// `args2buff(arglist, lineb, formals, d)`: the arguments of a call, or
    /// a function's formals.
    // R: deparse.c:args2buff
    fn args2buff(&mut self, arglist: Ref<'g>, _lineb: bool, formals: bool) -> DResult {
        let cx = self.cx;
        let mut lbreak = false;
        let mut a = arglist;
        while a.sexptype() != NILSXP {
            if !matches!(a.sexptype(), LISTSXP | LANGSXP) {
                return Err("badly formed function expression".into());
            }
            let c = a.as_cons().unwrap();
            let tag = c.tag();
            if tag.sexptype() != NILSXP {
                let name = sym_name(self.cx, tag);
                if name.bytes() == b"..." {
                    self.print(b"...");
                } else if self.backtick {
                    self.quotify(name, b'`')?;
                } else {
                    self.quotify(name, b'"')?;
                }
                if formals {
                    if c.car().sexp() != cx.missing_arg().sexp() {
                        self.print(b" = ");
                        self.fnarg = true;
                        self.deparse2buff(c.car())?;
                    }
                } else {
                    self.print(b" = ");
                    if c.car().sexp() != cx.missing_arg().sexp() {
                        self.fnarg = true;
                        self.deparse2buff(c.car())?;
                    }
                }
            } else {
                self.fnarg = true;
                self.deparse2buff(c.car())?;
            }
            a = c.cdr();
            if a.sexptype() != NILSXP {
                self.print(b", ");
                self.linebreak(&mut lbreak);
            }
        }
        if lbreak {
            self.indent -= 1;
        }
        Ok(())
    }
}

/// `usable_nice_names(x, isAtomic)`: names with no `NA_character_` and not
/// all empty (for an atomic vector, none "recursive" or "use.names").
// R: deparse.c:usable_nice_names
fn usable_nice_names<'g>(cx: &'g Cx, nm: &Names<'g>, is_atomic: bool) -> bool {
    let Some(v) = nm.strings(cx) else { return true };
    let mut all_0 = true;
    for c in v {
        if c == cx.na_string() || (is_atomic && matches!(c.bytes(), b"recursive" | b"use.names")) {
            return false;
        } else if all_0 && !c.bytes().is_empty() {
            all_0 = false;
        }
    }
    !all_0
}

/// `EncodeElement0(x, indx, quote, dec)`: element `i` of an atomic vector
/// in its own format (`formatX` of the one element, then `EncodeX`), under
/// the print settings `pp`.
// R: printutils.c:EncodeElement0
pub fn encode_element(cx: &Cx, x: Ref<'_>, i: usize, quote: u8, pp: &PrintParams, out: &mut Vec<u8>) {
    encode_element0(cx, x, i, quote, b".", pp, out);
}

/// `EncodeReal2(x, w, d, e)`: S-compatible real formatting (`%#w.df` / `%#w.de`).
// R: printutils.c:EncodeReal2
fn encode_real2(out: &mut Vec<u8>, x: f64, fmt: robigo_text::num::RealFormat, pp: &PrintParams) {
    let x = if x == 0.0 { 0.0 } else { x };
    let w = (fmt.w.max(0) as usize).min(999);
    if !x.is_finite() {
        let s: &[u8] = if is_na(x) {
            pp.na_string.bytes()
        } else if x.is_nan() {
            b"NaN"
        } else if x > 0.0 {
            b"Inf"
        } else {
            b"-Inf"
        };
        let pad = w.saturating_sub(s.len());
        out.extend(std::iter::repeat_n(b' ', pad));
        out.extend_from_slice(s);
    } else {
        let spec = if fmt.e != 0 {
            if fmt.d != 0 { format!("%#{w}.{}e", fmt.d) } else { format!("%{w}.{}e", fmt.d) }
        } else {
            format!("%#{w}.{}f", fmt.d)
        };
        robigo_text::printf::Spec::parse(spec.as_bytes()).unwrap().double(out, x);
    }
}

/// `EncodeElement0(x, indx, quote, dec)` with explicit decimal separator `dec`.
// R: printutils.c:EncodeElement0
pub fn encode_element0(cx: &Cx, x: Ref<'_>, i: usize, quote: u8, dec: &[u8], pp: &PrintParams, out: &mut Vec<u8>) {
    match x.view() {
        robigo_rtcore::View::Lgl(v) => {
            let e = [v.get(i).0];
            let w = format_logical(&e, pp);
            encode_logical(out, e[0], w, pp);
        }
        robigo_rtcore::View::Int(v) => {
            let e = [v.get(i)];
            let w = format_integer(&e, pp);
            encode_integer(out, e[0], w, pp);
        }
        robigo_rtcore::View::Real(v) => {
            let e = [v.get(i)];
            let f = format_real(&e, 0, pp);
            encode_real0(out, e[0], f, dec, pp);
        }
        robigo_rtcore::View::Str(v) => {
            let c = v.get(i);
            let s: Option<Str<'_>> = (c != cx.na_string()).then(|| robigo_rtbuiltins::coerce::text(c));
            let w = format_string([s], quote, pp);
            encode_string(out, s, w, quote, Justify::Left, false, pp);
        }
        robigo_rtcore::View::Cplx(v) => {
            let z = v.get(i);
            let (fr, fi) = format_complex(&[(z.r, z.i)], 0, pp);
            encode_complex(out, (z.r, z.i), fr, fi, dec, pp);
        }
        robigo_rtcore::View::Raw(v) => encode_raw(out, v.get(i), b""),
        _ => panic!("robigo: EncodeElement of a non-atomic vector"),
    }
}
