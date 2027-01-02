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
//! - `SYMVALUE(op)` of a call's function: under `DeparseMode::Forcing`, a
//!   `PROMSXP` base binding is forced via `eval(val, R_BaseEnv)` matching
//!   `deparse.c:1424-1428` (so promise errors/effects happen and rebound
//!   `::`/`:::` closures deparse as infix). Under `DeparseMode::ReadOnly`,
//!   base bindings are read without forcing.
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

pub const MIN_CUTOFF: i32 = 20;
pub const DEFAULT_CUTOFF: i32 = 60;
pub const MAX_CUTOFF: i32 = 500;

const SIMPLE_OPTS: i32 = !QUOTEEXPRESSIONS & !SHOWATTRIBUTES & !DELAYPROMISES;
const SHOW_ATTR_OR_NMS: i32 = SHOWATTRIBUTES | NICE_NAMES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deparsed {
    pub lines: Vec<Vec<u8>>,
    pub sourceable: bool,
}

pub type Fail = String;

enum Stop {
    Msg(Fail),
    Err(robigo_rtcore::RError),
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

const UNFORCED: &str = "robigo: deparse of an unforced promise (it forces it) is not implemented yet here";

impl Stop {
    fn message(self) -> Fail {
        match self {
            Stop::Msg(m) => m,
            Stop::Err(_) => {
                unreachable!("robigo: an R error stop of a deparse that does not force")
            }
        }
    }
}

type DResult = Result<(), Stop>;

/// Unified object handle for [`State`]: either a direct `Ref` under
/// [`DeparseMode::ReadOnly`] (zero rooting overhead) or an index into
/// [`DeparseMode::Forcing`]'s global root stack (updated across moving GCs).
#[derive(Clone, Copy)]
enum Handle<'g> {
    Ref(Ref<'g>),
    Pin(usize),
}

enum DeparseMode<'g> {
    ReadOnly(&'g Cx),
    Forcing {
        cx: &'g mut Cx,
        globals: Vec<robigo_rtcore::Global>,
        /// Cached `methods::getClassDef` for the duration of this deparse call
        /// (GNU R caches `R_getClassDef` statically in `deparse.c:906`).
        get_class_def: Option<robigo_rtcore::Global>,
    },
}

/// Non-generic capability wrapper for deparsing: avoids monomorphizing the
/// entire deparse traversal twice across `&Cx` and `&mut Cx`.
struct DeparseCx<'g>(DeparseMode<'g>);

impl Drop for DeparseCx<'_> {
    fn drop(&mut self) {
        if let DeparseMode::Forcing { cx, globals, get_class_def } = &mut self.0 {
            for g in globals.drain(..) {
                cx.release_global(g);
            }
            if let Some(g) = get_class_def.take() {
                cx.release_global(g);
            }
        }
    }
}

impl<'g> DeparseCx<'g> {
    fn read_only(cx: &'g Cx) -> Self {
        Self(DeparseMode::ReadOnly(cx))
    }

    fn forcing(cx: &'g mut Cx, root: robigo_rtcore::Root<'_>) -> (Self, Handle<'g>) {
        let g = cx.global(root.bind(cx));
        (Self(DeparseMode::Forcing { cx, globals: vec![g], get_class_def: None }), Handle::Pin(0))
    }

    #[inline(always)]
    fn cx(&self) -> &Cx {
        match &self.0 {
            DeparseMode::ReadOnly(cx) => cx,
            DeparseMode::Forcing { cx, .. } => cx,
        }
    }

    #[inline(always)]
    fn bind(&self, h: Handle<'g>) -> Ref<'_> {
        match (&self.0, h) {
            (DeparseMode::ReadOnly(_), Handle::Ref(r)) => r,
            (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) => globals[i].bind(cx),
            _ => unreachable!("robigo: mismatched DeparseCx handle"),
        }
    }

    #[inline(never)]
    fn pin_child(&mut self, parent: Handle<'g>, f: for<'a> fn(&'a Cx, Ref<'a>) -> Ref<'a>) -> Handle<'g> {
        match (&mut self.0, parent) {
            (DeparseMode::ReadOnly(cx), Handle::Ref(r)) => Handle::Ref(f(cx, r)),
            (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) => {
                let g = {
                    let r = f(cx, globals[i].bind(cx));
                    cx.global(r)
                };
                let idx = globals.len();
                globals.push(g);
                Handle::Pin(idx)
            }
            _ => unreachable!("robigo: mismatched DeparseCx handle"),
        }
    }

    #[inline(never)]
    fn pin_child_opt(
        &mut self,
        parent: Handle<'g>,
        f: for<'a> fn(&'a Cx, Ref<'a>) -> Option<Ref<'a>>,
    ) -> Option<Handle<'g>> {
        match (&mut self.0, parent) {
            (DeparseMode::ReadOnly(cx), Handle::Ref(r)) => f(cx, r).map(Handle::Ref),
            (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) => {
                let g = {
                    let r = f(cx, globals[i].bind(cx))?;
                    cx.global(r)
                };
                let idx = globals.len();
                globals.push(g);
                Some(Handle::Pin(idx))
            }
            _ => unreachable!("robigo: mismatched DeparseCx handle"),
        }
    }

    #[inline(never)]
    fn replace_pin(
        &mut self,
        slot: Handle<'g>,
        f: for<'a> fn(&'a Cx, Ref<'a>) -> Option<Ref<'a>>,
    ) -> Option<Handle<'g>> {
        match (&mut self.0, slot) {
            (DeparseMode::ReadOnly(cx), Handle::Ref(r)) => f(cx, r).map(Handle::Ref),
            (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) => {
                let g = {
                    let r = f(cx, globals[i].bind(cx))?;
                    cx.global(r)
                };
                let old = std::mem::replace(&mut globals[i], g);
                cx.release_global(old);
                Some(Handle::Pin(i))
            }
            _ => unreachable!("robigo: mismatched DeparseCx handle"),
        }
    }

    #[inline(never)]
    fn pin_list_elt(&mut self, parent: Handle<'g>, k: usize) -> Handle<'g> {
        #[inline(always)]
        fn get(r: Ref<'_>, k: usize) -> Ref<'_> {
            match r.view() {
                robigo_rtcore::View::List(l) | robigo_rtcore::View::Expr(l) => l.get(k),
                _ => unreachable!(),
            }
        }
        match (&mut self.0, parent) {
            (DeparseMode::ReadOnly(_), Handle::Ref(r)) => Handle::Ref(get(r, k)),
            (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) => {
                let g = cx.global(get(globals[i].bind(cx), k));
                let idx = globals.len();
                globals.push(g);
                Handle::Pin(idx)
            }
            _ => unreachable!("robigo: mismatched DeparseCx handle"),
        }
    }

    #[inline(never)]
    fn pin_list_elt_non_nil(&mut self, parent: Handle<'g>, k: usize) -> Option<Handle<'g>> {
        #[inline(always)]
        fn get(r: Ref<'_>, k: usize) -> Option<Ref<'_>> {
            match r.view() {
                robigo_rtcore::View::List(l) if l.len() > k => {
                    let elt = l.get(k);
                    (elt.sexptype() != NILSXP).then_some(elt)
                }
                _ => None,
            }
        }
        match (&mut self.0, parent) {
            (DeparseMode::ReadOnly(_), Handle::Ref(r)) => get(r, k).map(Handle::Ref),
            (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) => {
                let g = cx.global(get(globals[i].bind(cx), k)?);
                let idx = globals.len();
                globals.push(g);
                Some(Handle::Pin(idx))
            }
            _ => unreachable!("robigo: mismatched DeparseCx handle"),
        }
    }

    #[inline(always)]
    fn mark(&self) -> usize {
        match &self.0 {
            DeparseMode::ReadOnly(_) => 0,
            DeparseMode::Forcing { globals, .. } => globals.len(),
        }
    }

    #[inline(never)]
    fn release_to(&mut self, mark: usize) {
        if let DeparseMode::Forcing { cx, globals, .. } = &mut self.0 {
            while globals.len() > mark {
                let g = globals.pop().unwrap();
                cx.release_global(g);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn force_promise(&mut self, h: Handle<'g>) -> Result<Handle<'g>, Stop> {
        let (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) = (&mut self.0, h) else {
            return Err(UNFORCED.into());
        };
        let pg = cx.global(globals[i].bind(cx));
        let res = cx.scope(|cx, s| {
            let p = s.root(cx, pg.bind(cx));
            let e = s.root(cx, cx.empty_env());
            // eval uses env of promise
            let v = s.capture(cx, |cx, o| crate::eval(cx, p, e, o))?;
            Ok::<_, robigo_rtcore::RError>(cx.global(v.bind(cx)))
        });
        cx.release_global(pg);
        let val_g = res.map_err(Stop::Err)?;
        let idx = globals.len();
        globals.push(val_g);
        Ok(Handle::Pin(idx))
    }

    #[cold]
    #[inline(never)]
    fn eval_s4(&mut self, h: Handle<'g>) -> Result<(Option<Handle<'g>>, Option<Handle<'g>>), Stop> {
        let (DeparseMode::Forcing { cx, globals, get_class_def }, Handle::Pin(i)) = (&mut self.0, h) else {
            return Err("robigo: deparse of an S4 object is not implemented yet".into());
        };
        let pg = cx.global(globals[i].bind(cx));
        let entry = eval_s4_deparse(cx, &pg, get_class_def);
        cx.release_global(pg);
        let (sl, s3) = entry.map_err(Stop::Err)?;
        let sl_h = sl.map(|g| {
            let idx = globals.len();
            globals.push(g);
            Handle::Pin(idx)
        });
        let s3_h = s3.map(|g| {
            let idx = globals.len();
            globals.push(g);
            Handle::Pin(idx)
        });
        Ok((sl_h, s3_h))
    }

    #[cold]
    #[inline(never)]
    fn eval_srcref(&mut self, h: Handle<'g>) -> Result<Vec<Vec<u8>>, Stop> {
        let (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) = (&mut self.0, h) else {
            return Err("robigo: deparse from a srcref outside print and deparse is not implemented yet".into());
        };
        // src2buff1: as.character(srcref) evaluated in base
        // R: deparse.c:src2buff1
        let pg = cx.global(globals[i].bind(cx));
        let lines = cx.scope(|cx, s| {
            let sr = s.root(cx, pg.bind(cx));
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
            if v.bind(cx).own_class().is_some() {
                cx.materialize(v)?;
            }
            let v = v.bind(cx);
            let mut lines = Vec::new();
            if let Some(c) = v.as_vector::<robigo_rtcore::Char<'_>>() {
                for j in 0..c.len() {
                    // translateChar: the line in the native encoding
                    let st = robigo_rtbuiltins::coerce::text(c.get(j));
                    match robigo_rtbuiltins::text::to_native(st, cx.locale()) {
                        Ok(b) => lines.push(b.to_vec()),
                        Err(_) => lines.push(c.get(j).bytes().to_vec()),
                    }
                }
            }
            Ok::<_, robigo_rtcore::RError>(lines)
        });
        cx.release_global(pg);
        lines.map_err(Stop::Err)
    }

    #[cold]
    #[inline(never)]
    fn materialize_altrep(&mut self, h: Handle<'g>) -> Result<Handle<'g>, Stop> {
        let (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) = (&mut self.0, h) else {
            return Err("robigo: deparse of a package ALTREP vector is not implemented yet".into());
        };
        let pg = cx.global(globals[i].bind(cx));
        let mat = cx.scope(|cx, s| {
            let orig = s.root(cx, pg.bind(cx));
            let m = s.capture(cx, |cx, o| crate::print::materialize_for_print(cx, orig, o))?;
            Ok::<_, robigo_rtcore::RError>(cx.global(m.bind(cx)))
        });
        cx.release_global(pg);
        let mg = mat.map_err(Stop::Err)?;
        let idx = globals.len();
        globals.push(mg);
        Ok(Handle::Pin(idx))
    }

    /// `val = SYMVALUE(op); if (TYPEOF(val) == PROMSXP) val = eval(val, R_BaseEnv);`
    /// returning whether `TYPEOF(val) == CLOSXP`. Under [`DeparseMode::ReadOnly`],
    /// reads without forcing promises.
    // R: deparse.c:1424-1428
    fn force_base_symvalue_is_closure(&mut self, op: Handle<'g>) -> Result<bool, Stop> {
        match (&mut self.0, op) {
            (DeparseMode::ReadOnly(cx), Handle::Ref(op_r)) => {
                let Some(sym) = op_r.as_sym() else { return Ok(false) };
                let val = cx.symvalue(sym);
                if val.sexptype() == PROMSXP {
                    let robigo_rtcore::View::Promise(p) = val.view() else { unreachable!() };
                    Ok(p.value().sexp() != cx.unbound().sexp() && p.value().sexptype() == CLOSXP)
                } else {
                    Ok(val.sexptype() == CLOSXP)
                }
            }
            (DeparseMode::Forcing { cx, globals, .. }, Handle::Pin(i)) => {
                let op_r = globals[i].bind(cx);
                let Some(sym) = op_r.as_sym() else { return Ok(false) };
                let val = cx.symvalue(sym);
                if val.sexptype() != PROMSXP {
                    return Ok(val.sexptype() == CLOSXP);
                }
                let robigo_rtcore::View::Promise(p) = val.view() else { unreachable!() };
                if p.value().sexp() != cx.unbound().sexp() {
                    return Ok(p.value().sexptype() == CLOSXP);
                }
                force_base_symvalue_slow(cx, &globals[i])
            }
            _ => unreachable!("robigo: mismatched DeparseCx handle"),
        }
    }
}

// R: deparse.c:1424-1428
#[cold]
#[inline(never)]
fn force_base_symvalue_slow(cx: &mut Cx, op_g: &robigo_rtcore::Global) -> Result<bool, Stop> {
    cx.scope(|cx, s| {
        let Some(sym) = op_g.bind(cx).as_sym() else { return Ok(false) };
        let val = cx.symvalue(sym);
        if val.sexptype() != PROMSXP {
            return Ok(val.sexptype() == CLOSXP);
        }
        let val_root = s.root(cx, val);
        let base = s.root(cx, cx.base_env());
        let forced = s.capture(cx, |cx, o| crate::eval(cx, val_root, base, o))?;
        Ok::<_, robigo_rtcore::RError>(forced.bind(cx).sexptype() == CLOSXP)
    })
    .map_err(Stop::Err)
}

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
    deparse_run(DeparseCx::read_only(cx), Handle::Ref(call), abbrev, cutoff, backtick, opts, nlines)
        .map_err(Stop::message)
}

/// [`deparse1_with_cutoff`] forcing promises and evaluating S4 objects,
/// srcrefs, and package ALTREPs inline in a single pass, matching GNU R's
/// exact traversal order and `nlines` cutoff semantics. The outer error is
/// one the forcing raised; the inner one the deparse's message, for the
/// caller to raise as it raises it.
// R: deparse.c:deparse2buff (case PROMSXP, IS_S4_OBJECT, src2buff1)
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
    let (dcx, root_h) = DeparseCx::forcing(cx, call);
    match deparse_run(dcx, root_h, abbrev, cutoff, backtick, opts, nlines) {
        Ok(d) => Ok(Ok(d)),
        Err(Stop::Msg(m)) => Ok(Err(m)),
        Err(Stop::Err(e)) => Err(e),
    }
}

// R: deparse.c:deparse2buff (IS_S4_OBJECT)
#[cold]
#[inline(never)]
fn eval_s4_deparse(
    cx: &mut Cx,
    g: &robigo_rtcore::Global,
    cached_get_cd: &mut Option<robigo_rtcore::Global>,
) -> robigo_rtcore::RResult<(Option<robigo_rtcore::Global>, Option<robigo_rtcore::Global>)> {
    cx.scope(|cx, sc| {
        let obj = sc.root(cx, g.bind(cx));
        let cls = match robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b"class") {
            Some(c) => sc.root(cx, c),
            None => return Ok((None, None)),
        };
        let get_cd_fn = match cached_get_cd {
            Some(cd) => sc.root(cx, cd.bind(cx)),
            None => {
                let ns = crate::s4::methods_namespace(cx, sc);
                let base_ns = sc.root(cx, cx.base_namespace());
                let get_cd_sym = cx.install_rooted(sc, b"getClassDef")?;
                let f = sc.capture(cx, |cx, o| crate::dispatch::lookup_method(cx, get_cd_sym, ns, ns, base_ns, o))?;
                *cached_get_cd = Some(cx.global(f.bind(cx)));
                f
            }
        };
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

#[allow(clippy::too_many_arguments)]
fn deparse_run<'g>(
    dcx: DeparseCx<'g>,
    call: Handle<'g>,
    abbrev: bool,
    cutoff: i32,
    backtick: bool,
    opts: i32,
    nlines: i32,
) -> Result<Deparsed, Stop> {
    let maxlines = if nlines > 0 { nlines as usize } else { usize::MAX };
    // PrintDefaults(), then R_print.digits = DBL_DIG
    let pp =
        PrintParams { digits: 15, locale: robigo_rtbuiltins::text::ctype(dcx.cx().locale()), ..PrintParams::DEFAULT };
    let mut d = State {
        dcx,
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
        pp,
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

// R: deparse.c:deparse1, deparse1m
pub fn deparse1(cx: &Cx, call: Ref<'_>, abbrev: bool, opts: i32) -> Result<Deparsed, Fail> {
    deparse1_with_cutoff(cx, call, abbrev, DEFAULT_CUTOFF, true, opts, 0)
}

// R: deparse.c:deparse1w
pub fn deparse1w(cx: &Cx, call: Ref<'_>, abbrev: bool, opts: i32, cutoff: i32) -> Result<Deparsed, Fail> {
    deparse1_with_cutoff(cx, call, abbrev, cutoff, true, opts, -1)
}

// R: deparse.c:deparse1s
pub fn deparse1s(cx: &Cx, call: Ref<'_>) -> Result<Vec<u8>, Fail> {
    let d = deparse1_with_cutoff(cx, call, false, DEFAULT_CUTOFF, true, DEFAULTDEPARSE, 1)?;
    Ok(d.lines.into_iter().next().unwrap_or_default())
}

// R: deparse.c:deparse1line_ex, deparse1line
pub fn deparse1line(cx: &Cx, call: Ref<'_>, abbrev: bool, opts: i32) -> Result<Vec<u8>, Fail> {
    let d = deparse1_with_cutoff(cx, call, abbrev, MAX_CUTOFF, true, opts, -1)?;
    Ok(d.lines.join(&b'\n'))
}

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

struct State<'g> {
    dcx: DeparseCx<'g>,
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
    fnarg: bool,
    pp: PrintParams<'static>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum AttrType {
    Unknown,
    Simple,
    OkNames,
    StrucAttr,
    StrucNmsA,
}

fn sym_name<'g>(cx: &'g Cx, x: Ref<'g>) -> Char<'g> {
    x.as_sym().expect("robigo: a symbol").name(cx)
}

fn sym_is(x: Ref<'_>, name: &[u8]) -> bool {
    x.as_sym().is_some_and(|s| s.name_bytes() == name)
}

fn is_valid_name(b: &[u8]) -> bool {
    std::str::from_utf8(b).is_ok_and(robigo_syntax::is_valid_name)
}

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

// R: deparse.c:curlyahead
fn curlyahead(s: Ref<'_>) -> bool {
    matches!(s.sexptype(), LISTSXP | LANGSXP | NILSXP) && s.as_cons().is_some_and(|c| sym_is(c.car(), b"{"))
}

fn cells<'g>(s: Ref<'g>) -> impl Iterator<Item = robigo_rtcore::Cons<'g>> {
    let mut at = s.as_cons();
    std::iter::from_fn(move || {
        let c = at?;
        at = c.cdr().as_cons();
        Some(c)
    })
}

fn plen(s: Ref<'_>) -> usize {
    cells(s).count()
}

fn nth<'g>(cx: &'g Cx, s: Ref<'g>, n: usize) -> Ref<'g> {
    cells(s).nth(n).map(|c| c.car()).unwrap_or(cx.nil())
}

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

    // R: deparse.c:printtab2buff
    fn printtab(&mut self, ntab: i32) {
        for i in 1..=ntab {
            let t: &[u8] = if i <= 4 { b"    " } else { b"  " };
            self.buffer.extend_from_slice(t);
            self.len += t.len();
        }
    }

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

    // R: deparse.c:quotify
    fn quotify_sym(&mut self, h: Handle<'g>, quote: u8) -> Result<(), Fail> {
        let mut out = None;
        let print_raw = {
            let cx = self.dcx.cx();
            let name = sym_name(cx, self.dcx.bind(h));
            let b = name.bytes();
            if b.is_empty()
                || robigo_rtbuiltins::character::check_valid_name(cx.locale(), b)
                    .map_err(|m| String::from_utf8_lossy(&m).into_owned())?
            {
                Some(b.to_vec())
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
                out = Some(e);
                None
            }
        };
        if let Some(raw) = print_raw {
            self.print(&raw);
        } else if let Some(e) = out {
            self.print(&e);
        }
        Ok(())
    }

    fn native(&self, c: Char<'_>) -> Result<Vec<u8>, Fail> {
        robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), self.dcx.cx().locale())
            .map(|b| b.into_owned())
            .map_err(|e| e.to_string())
    }

    // R: deparse.c:attr1
    fn attr1(&mut self, s: Handle<'g>) -> AttrType {
        let attr = {
            let cx = self.dcx.cx();
            let sr = self.dcx.bind(s);
            let nm = Names::get(cx, sr);
            let nice_names = self.opts & NICE_NAMES != 0;
            let show_attr = self.opts & SHOWATTRIBUTES != 0;
            let has_names = nm.is_some();
            let mut attr = AttrType::Unknown;
            if let Some(nm) = &nm {
                // ok only if there's no NA_character_,.. in names() nor all ""
                let ok_names = nice_names && usable_nice_names(cx, nm, robigo_rtbuiltins::util::is_vector_atomic(sr));
                if !ok_names {
                    attr = if show_attr { AttrType::StrucNmsA } else { AttrType::OkNames }; // even when not ok
                }
            }
            if attr == AttrType::Unknown {
                for a in robigo_rtbuiltins::attrib::attrs(sr) {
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
            attr
        };
        if attr >= AttrType::StrucAttr {
            self.print(b"structure(");
        }
        attr
    }

    // R: deparse.c:attr2
    fn attr2(&mut self, s: Handle<'g>, not_names: bool) -> DResult {
        let mark = self.dcx.mark();
        let mut cur = self.dcx.pin_child_opt(s, |_cx, r| r.attrib().filter(|a| a.sexptype() != NILSXP));
        while let Some(cell) = cur {
            let step_mark = self.dcx.mark();
            let (is_cons, skip, tag_name) = {
                let r = self.dcx.bind(cell);
                match r.as_cons() {
                    None => (false, true, None),
                    Some(c) => match c.tag().as_sym() {
                        None => (true, true, None),
                        Some(tag_sym) => {
                            let n = tag_sym.name_bytes();
                            let skip = n == b"srcref" || (n == b"names" && not_names);
                            (true, skip, (!skip).then(|| n.to_vec()))
                        }
                    },
                }
            };
            if !is_cons {
                break;
            }
            if !skip {
                let n = tag_name.unwrap();
                self.print(b", ");
                match n.as_slice() {
                    b"dim" | b"dimnames" | b"names" | b"tsp" | b"levels" => self.print(&n),
                    _ => {
                        // TAG(a) might contain spaces etc
                        let tag = self.dcx.pin_child(cell, |_cx, r| r.as_cons().unwrap().tag());
                        let opts = self.opts;
                        self.opts = SIMPLEDEPARSE; // turn off quote()ing
                        if is_valid_name(&n) {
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
                let val = self.dcx.pin_child(cell, |_cx, r| r.as_cons().unwrap().car());
                let fnarg = self.fnarg;
                self.fnarg = true;
                self.deparse2buff(val)?;
                self.fnarg = fnarg;
            }
            self.dcx.release_to(step_mark);
            cur = self.dcx.replace_pin(cell, |_cx, r| r.as_cons().map(|c| c.cdr()).filter(|c| c.sexptype() != NILSXP));
        }
        self.dcx.release_to(mark);
        self.print(b")");
        Ok(())
    }

    // R: deparse.c:deparse2buff
    fn deparse2buff(&mut self, s: Handle<'g>) -> DResult {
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
        let mark = self.dcx.mark();
        let res = self.deparse2buff_inner(s, fnarg, prev_left, d_opts_in);
        self.dcx.release_to(mark);
        self.left = prev_left;
        res
    }

    fn deparse2buff_inner(&mut self, s: Handle<'g>, fnarg: bool, prev_left: u8, d_opts_in: i32) -> DResult {
        if self.dcx.bind(s).is_s4() {
            // R: deparse.c:deparse2buff (IS_S4_OBJECT)
            enum S4Kind {
                Regular(Vec<u8>),
                Prototype,
                Fallback,
            }
            let kind = {
                let cx = self.dcx.cx();
                let sr = self.dcx.bind(s);
                let class = robigo_rtbuiltins::attrib::get_value(sr, b"class");
                let cl_def = class.and_then(|c| c.as_vector::<Char<'_>>()).filter(|v| !v.is_empty()).map(|v| v.get(0));
                if let Some(cl_ch) = cl_def {
                    let st = robigo_rtbuiltins::coerce::text(cl_ch);
                    let name = match robigo_rtbuiltins::text::to_native(st, cx.locale()) {
                        Ok(b) => b.into_owned(),
                        Err(_) => cl_ch.bytes().to_vec(),
                    };
                    S4Kind::Regular(name)
                } else if class.is_none() && !robigo_rtbuiltins::attrib::has_attrib(sr) {
                    S4Kind::Prototype
                } else {
                    S4Kind::Fallback
                }
            };
            match kind {
                S4Kind::Regular(cl_name) => {
                    let (sl, s3) = self.dcx.eval_s4(s)?;
                    self.print(b"new(\"");
                    self.print(&cl_name);
                    self.print(b"\", ");
                    if let Some(sl_h) = sl {
                        self.vec2buff(sl_h, true)?;
                    }
                    if let Some(s3_h) = s3 {
                        self.print(b", ");
                        self.deparse2buff(s3_h)?;
                    }
                    self.print(b")");
                }
                S4Kind::Prototype => {
                    self.print(b"getClass(\"S4\")@prototype");
                }
                S4Kind::Fallback => {
                    self.sourceable = false;
                    self.print(b"<S4 object of class ");
                    let cls_h = self.dcx.pin_child(s, |cx, r| {
                        robigo_rtbuiltins::attrib::get_value(r, b"class").unwrap_or_else(|| cx.nil())
                    });
                    self.deparse2buff(cls_h)?;
                    self.print(b">");
                }
            }
            return Ok(());
        }
        // a package class's length and elements are its C methods' (M5), and
        // so are its names' or dimnames' when they are one
        let s = if crate::print::has_package_altrep(self.dcx.bind(s)) { self.dcx.materialize_altrep(s)? } else { s };
        let stype = self.dcx.bind(s).sexptype();
        match stype {
            NILSXP => self.print(b"NULL"),
            SYMSXP => {
                let (is_empty, raw_bytes) = {
                    let cx = self.dcx.cx();
                    let name = sym_name(cx, self.dcx.bind(s));
                    (name.bytes().is_empty(), name.bytes().to_vec())
                };
                let doquote = d_opts_in & QUOTEEXPRESSIONS != 0 && !is_empty;
                let mut attr = AttrType::Simple;
                if doquote {
                    attr = if d_opts_in & SHOW_ATTR_OR_NMS != 0 { self.attr1(s) } else { AttrType::Simple };
                    self.print(b"quote(");
                }
                if d_opts_in & S_COMPAT != 0 {
                    self.quotify_sym(s, b'"')?;
                } else if self.backtick {
                    self.quotify_sym(s, b'`')?;
                } else {
                    self.print(&raw_bytes);
                }
                if doquote {
                    self.print(b")");
                    if attr >= AttrType::StrucAttr {
                        self.attr2(s, attr == AttrType::StrucAttr)?;
                    }
                }
            }
            CHARSXP => {
                let t = {
                    let c = self.dcx.bind(s).as_char().unwrap();
                    self.native(c)?
                };
                self.print(&t);
            }
            SPECIALSXP | BUILTINSXP => {
                let pname = prims::prim_name(self.dcx.cx(), self.dcx.bind(s)).unwrap_or("");
                self.print(b".Primitive(\"");
                self.print(pname.as_bytes());
                self.print(b"\")");
            }
            PROMSXP => {
                if self.opts & DELAYPROMISES != 0 {
                    self.sourceable = false;
                    self.print(b"<promise: ");
                    self.opts &= !QUOTEEXPRESSIONS; // don't want delay(quote())
                    // PREXPR: byte code's source for a promise of
                    // compiled code
                    let code_h = self.dcx.pin_child(s, |cx, r| {
                        let robigo_rtcore::View::Promise(p) = r.view() else { unreachable!() };
                        robigo_rtbuiltins::bytecode::expr(cx, p.code())
                    });
                    self.deparse2buff(code_h)?;
                    self.opts = d_opts_in;
                    self.print(b">");
                } else {
                    let forced_val = self.dcx.pin_child_opt(s, |cx, r| {
                        let robigo_rtcore::View::Promise(p) = r.view() else { unreachable!() };
                        (p.value().sexp() != cx.unbound().sexp()).then(|| p.value())
                    });
                    if let Some(val_h) = forced_val {
                        // eval uses env of promise: a forced one is its value
                        self.deparse2buff(val_h)?;
                    } else {
                        let val_h = self.dcx.force_promise(s)?;
                        self.deparse2buff(val_h)?;
                    }
                }
            }
            CLOSXP => {
                let attr = if d_opts_in & SHOW_ATTR_OR_NMS != 0 { self.attr1(s) } else { AttrType::Simple };
                // with useSource, a function with a srcref is its source text
                // (src2buff1: as.character(srcref) evaluated in base)
                // R: deparse.c:deparse2buff (case CLOSXP), src2buff1
                if self.opts & USESOURCE != 0
                    && let Some(sr) = self.dcx.pin_child_opt(s, |_cx, r| {
                        robigo_rtbuiltins::attrib::get_value(r, b"srcref").filter(|sr| sr.sexptype() != NILSXP)
                    })
                {
                    self.src2buff1(sr)?;
                    if attr >= AttrType::StrucAttr {
                        self.attr2(s, attr == AttrType::StrucAttr)?;
                    }
                    return Ok(());
                }
                let formals = self.dcx.pin_child(s, |_cx, r| {
                    let robigo_rtcore::View::Closure(c) = r.view() else { unreachable!() };
                    c.formals()
                });
                let body = self.dcx.pin_child(s, |cx, r| {
                    let robigo_rtcore::View::Closure(c) = r.view() else { unreachable!() };
                    robigo_rtbuiltins::bytecode::expr(cx, c.body())
                });
                self.opts &= SIMPLE_OPTS & !USESOURCE;
                self.print(b"function (");
                self.args2buff(formals, false, true)?;
                self.print(b") ");
                self.writeline();
                // BODY_EXPR(s): byte code's source
                self.deparse2buff(body)?;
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
                if self.dcx.bind(s).len() == Some(0) {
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
                let missing = {
                    let cx = self.dcx.cx();
                    let m = cx.missing_arg().sexp();
                    cells(self.dcx.bind(s)).any(|c| c.car().sexp() == m)
                };
                self.print(if missing { b"as.pairlist(alist(" as &[u8] } else { b"pairlist(" });
                self.inlist += 1;
                let mut cur = self.dcx.pin_child_opt(s, |_cx, r| r.as_cons().map(|c| c.as_ref()));
                while let Some(cell) = cur {
                    if !self.active {
                        break;
                    }
                    let step_mark = self.dcx.mark();
                    let tag = self.dcx.pin_child_opt(cell, |_cx, r| {
                        let t = r.as_cons()?.tag();
                        (t.sexptype() != NILSXP).then_some(t)
                    });
                    let car = self.dcx.pin_child(cell, |_cx, r| r.as_cons().unwrap().car());
                    if let Some(tag_h) = tag {
                        self.opts = SIMPLEDEPARSE; // turn off quote()ing
                        self.deparse2buff(tag_h)?;
                        self.opts = d_opts_in;
                        self.print(b" = ");
                    }
                    self.deparse2buff(car)?;
                    self.dcx.release_to(step_mark);
                    cur = self
                        .dcx
                        .replace_pin(cell, |_cx, r| r.as_cons().map(|c| c.cdr()).filter(|c| c.as_cons().is_some()));
                    if cur.is_some() {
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
                let addr = match self.dcx.bind(s).view() {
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
        Ok(())
    }

    // R: deparse.c:deparse2buff (case LANGSXP)
    fn language(&mut self, s0: Handle<'g>, fnarg: bool, prev_left: u8, d_opts_in: i32) -> DResult {
        let (has_attr, op_is_sym, op_is_tilde) = {
            let r = self.dcx.bind(s0);
            let op = r.as_cons().unwrap().car();
            (robigo_rtbuiltins::attrib::has_attrib(r), op.sexptype() == SYMSXP, sym_is(op, b"~"))
        };
        if has_attr {
            self.sourceable = false;
        }
        let op = self.dcx.pin_child(s0, |_cx, r| r.as_cons().unwrap().car());
        let mut doquote = false;
        let maybe_quote = d_opts_in & QUOTEEXPRESSIONS != 0;
        if maybe_quote {
            // do *not* quote() formulas
            doquote = !op_is_tilde;
            if doquote {
                self.print(b"quote(");
                self.opts &= SIMPLE_OPTS;
            } else {
                self.opts &= !QUOTEEXPRESSIONS;
            }
        }
        if op_is_sym {
            let op_info = {
                let cx = self.dcx.cx();
                let op_r = self.dcx.bind(op);
                let prim = sym_prim(cx, op_r);
                let userbinop = prim.is_none() && is_user_binop(op_r);
                if prim.is_some() || userbinop {
                    let s_r = self.dcx.bind(s0).as_cons().unwrap().cdr();
                    let opname = sym_name(cx, op_r).bytes().to_vec();
                    let mut fop = if userbinop {
                        if Names::get(cx, s_r).is_none() {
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
                    let slen = plen(s_r);
                    match fop.kind {
                        PpKind::Binary => match slen {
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
                            if slen != 2 {
                                fop.kind = PpKind::Funcall;
                            } else if userbinop {
                                fop.kind = PpKind::Binary;
                            }
                        }
                        PpKind::Dollar => {
                            if slen != 2 {
                                fop.kind = PpKind::Funcall;
                            } else {
                                let rhs = nth(cx, s_r, 1);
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
                    Some((fop, opname, single_bracket, slen))
                } else {
                    None
                }
            };
            if let Some((fop, opname, single_bracket, slen)) = op_info {
                let s = self.dcx.pin_child(s0, |_cx, r| r.as_cons().unwrap().cdr());
                let car = self.dcx.pin_child(s, |cx, r| nth(cx, r, 0));
                let cadr = self.dcx.pin_child(s, |cx, r| nth(cx, r, 1));
                let needs_parens = |state: &Self, arg: Handle<'g>, left: bool, deep_left: u8| {
                    needsparens(state.dcx.cx(), fop, state.dcx.bind(arg), left, deep_left)
                };
                match fop.kind {
                    PpKind::If => {
                        self.print(b"if (");
                        // print the predicate
                        self.deparse2buff(car)?;
                        self.print(b") ");
                        let mut lookahead = false;
                        if self.incurly != 0 && self.inlist == 0 {
                            lookahead = curlyahead(self.dcx.bind(cadr));
                            if !lookahead {
                                self.writeline();
                                self.indent += 1;
                            }
                        }
                        // need to find out if there is an else
                        if slen > 2 {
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
                            let caddr = self.dcx.pin_child(s, |cx, r| nth(cx, r, 2));
                            self.deparse2buff(caddr)?;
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
                        let caddr = self.dcx.pin_child(s, |cx, r| nth(cx, r, 2));
                        self.deparse2buff(caddr)?;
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
                        let mut cur = self.dcx.pin_child_opt(s, |_cx, r| r.as_cons().map(|c| c.as_ref()));
                        while let Some(cell) = cur {
                            if !self.active {
                                break;
                            }
                            let step_mark = self.dcx.mark();
                            let stmt = self.dcx.pin_child(cell, |_cx, r| r.as_cons().unwrap().car());
                            self.deparse2buff(stmt)?;
                            self.writeline();
                            self.dcx.release_to(step_mark);
                            cur = self.dcx.replace_pin(cell, |_cx, r| {
                                r.as_cons().and_then(|c| c.cdr().as_cons()).map(|c| c.as_ref())
                            });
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
                        let parens = needs_parens(self, car, true, prev_left);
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
                        let rest = self.dcx.pin_child(s, |cx, r| r.as_cons().map(|c| c.cdr()).unwrap_or(cx.nil()));
                        self.args2buff(rest, false, false)?;
                        self.print(if single { b"]" as &[u8] } else { b"]]" });
                    }
                    PpKind::Funcall | PpKind::Return => {
                        if self.backtick {
                            self.quotify_sym(op, b'`')?;
                        } else {
                            self.quotify_sym(op, b'"')?;
                        }
                        self.print(b"(");
                        self.inlist += 1;
                        self.args2buff(s, false, false)?;
                        self.inlist -= 1;
                        self.print(b")");
                    }
                    PpKind::Foreign => {
                        self.print(&opname); // ASCII
                        self.print(b"(");
                        self.inlist += 1;
                        self.args2buff(s, true, false)?;
                        self.inlist -= 1;
                        self.print(b")");
                    }
                    PpKind::Function => {
                        let srcs = self.dcx.pin_child(s, |cx, r| nth(cx, r, 2));
                        if self.opts & USESOURCE == 0 || self.dcx.bind(srcs).sexptype() != STRSXP {
                            self.print(&opname); // ASCII
                            self.print(b"(");
                            self.args2buff(car, false, true)?;
                            self.print(b") ");
                            self.deparse2buff(cadr)?;
                        } else {
                            let srcs = if self.dcx.bind(srcs).needs_rooted_altrep() {
                                self.dcx.materialize_altrep(srcs)?
                            } else {
                                srcs
                            };
                            let lines: Vec<Vec<u8>> = {
                                let v = self.dcx.bind(srcs).as_vector::<Char<'_>>().unwrap();
                                (0..v.len()).map(|i| self.native(v.get(i))).collect::<Result<_, _>>()?
                            };
                            for t in lines {
                                self.print(&t);
                                self.writeline();
                            }
                        }
                    }
                    PpKind::Assign | PpKind::Assign2 => {
                        let outerparens = fnarg && opname.as_slice() == b"=";
                        if outerparens {
                            self.print(b"(");
                        }
                        let mut parens = needs_parens(self, car, true, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { fop.prec as u8 };
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        self.print(b" ");
                        self.print(&opname); // ASCII
                        self.print(b" ");
                        parens = needs_parens(self, cadr, false, prev_left);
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
                        let mut parens = needs_parens(self, car, true, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { fop.prec as u8 };
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        self.print(&opname); // ASCII
                        // temp fix to handle printing of x$a's
                        let valid_str0 = self.dcx.pin_child_opt(cadr, |cx, r| {
                            let c = (r.sexptype() == STRSXP)
                                .then(|| r.as_vector::<Char<'_>>().unwrap())
                                .filter(|v| !v.is_empty())
                                .map(|v| v.get(0))?;
                            let ok = is_valid_name(
                                &robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                                    .unwrap_or_else(|_| std::borrow::Cow::Borrowed(c.bytes())),
                            );
                            ok.then(|| c.as_ref())
                        });
                        if let Some(ch) = valid_str0 {
                            self.deparse2buff(ch)?;
                        } else {
                            parens = needs_parens(self, cadr, false, prev_left);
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
                        let mut parens = needs_parens(self, car, true, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { fop.prec as u8 };
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        self.print(b" ");
                        self.print(&opname); // ASCII
                        self.print(b" ");
                        self.linebreak(&mut lbreak);
                        parens = needs_parens(self, cadr, false, prev_left);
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
                        let mut parens = needs_parens(self, car, true, prev_left);
                        if parens {
                            self.print(b"(");
                        }
                        self.left = if parens { 0 } else { fop.prec as u8 };
                        self.deparse2buff(car)?;
                        if parens {
                            self.print(b")");
                        }
                        self.print(&opname); // ASCII
                        parens = needs_parens(self, cadr, false, prev_left);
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
                        self.print(&opname); // ASCII
                        let parens = needs_parens(self, car, false, prev_left);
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
                            self.print(&opname); // ASCII
                            self.print(b"'(");
                        } else {
                            self.print(b"`");
                            self.print(&opname); // ASCII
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
                // R: deparse.c:1422-1455
                let val_is_clos = self.dcx.force_base_symvalue_is_closure(op)?;
                let colon: Option<&[u8]> = if val_is_clos {
                    let op_r = self.dcx.bind(op);
                    if sym_is(op_r, b"::") {
                        Some(b"::")
                    } else if sym_is(op_r, b":::") {
                        Some(b":::")
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(colon) = colon {
                    let cadr = self.dcx.pin_child(s0, |cx, r| nth(cx, r.as_cons().unwrap().cdr(), 0));
                    let caddr = self.dcx.pin_child(s0, |cx, r| nth(cx, r.as_cons().unwrap().cdr(), 1));
                    self.deparse2buff(cadr)?;
                    self.print(colon);
                    self.deparse2buff(caddr)?;
                } else {
                    if d_opts_in & S_COMPAT != 0 {
                        self.quotify_sym(op, b'\'')?;
                    } else {
                        self.quotify_sym(op, b'`')?;
                    }
                    self.print(b"(");
                    let rest = self.dcx.pin_child(s0, |_cx, r| r.as_cons().unwrap().cdr());
                    self.args2buff(rest, false, false)?;
                    self.print(b")");
                }
            }
        } else {
            // a function object, or a lambda expression
            let parens = parenthesize_caller(self.dcx.cx(), self.dcx.bind(op));
            if parens {
                self.print(b"(");
                self.deparse2buff(op)?;
                self.print(b")");
            } else {
                self.deparse2buff(op)?;
            }
            self.print(b"(");
            let rest = self.dcx.pin_child(s0, |_cx, r| r.as_cons().unwrap().cdr());
            self.args2buff(rest, false, false)?;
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

    // R: deparse.c:deparse2buf_name
    fn name_eq_attr(&mut self, nv: Option<Handle<'g>>, i: usize) -> DResult {
        let Some(nv_h) = nv else { return Ok(()) };
        let res = {
            let r = self.dcx.bind(nv_h);
            let Some(v) = r.as_vector::<Char<'_>>() else { return Ok(()) };
            if i >= v.len() {
                return Ok(());
            }
            let c = v.get(i);
            if c.bytes().is_empty() {
                return Ok(());
            }
            self.native(c)?
        };
        if is_valid_name(&res) {
            self.print(&res);
        } else if self.backtick {
            self.print(b"`");
            self.print(&res);
            self.print(b"`");
        } else {
            self.print(b"\"");
            self.print(&res);
            self.print(b"\"");
        }
        self.print(b" = ");
        Ok(())
    }

    // R: deparse.c:vector2buff
    fn vector2buff(&mut self, vector: Handle<'g>) -> DResult {
        let d_opts_in = self.opts;
        let (t, tlen, int_seq, has_names) = {
            let cx = self.dcx.cx();
            let v_ref = self.dcx.bind(vector);
            let t = v_ref.sexptype();
            let tlen = v_ref.len().unwrap();
            // := true iff integer sequence 'm:n' (up *or* down)
            let mut int_seq = false;
            if t == INTSXP && tlen > 1 {
                if v_ref.is_compact_seq() && !v_ref.own_is_expanded() {
                    let (_, n1, inc) = v_ref.compact_info();
                    let last = n1 + inc * (tlen - 1) as f64;
                    let lo = (i32::MIN + 1) as f64;
                    let hi = i32::MAX as f64;
                    int_seq = inc.abs() == 1.0 && n1 >= lo && n1 <= hi && last >= lo && last <= hi;
                } else {
                    let v = v_ref.as_vector::<i32>().unwrap();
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
            }
            let has_names = d_opts_in & SHOW_ATTR_OR_NMS != 0 && Names::get(cx, v_ref).is_some();
            (t, tlen, int_seq, has_names)
        };
        let quote = if t == STRSXP { b'"' } else { 0 };
        let mut surround = false;
        let mut do_names = has_names;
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
        } else if t == INTSXP {
            // We treat integer separately, as S_compatible is relevant.
            if int_seq {
                // m:n
                buf.clear();
                encode_element(self.dcx.cx(), self.dcx.bind(vector), 0, b'"', &self.pp, &mut buf);
                self.print(&buf);
                self.print(b":");
                buf.clear();
                encode_element(self.dcx.cx(), self.dcx.bind(vector), tlen - 1, b'"', &self.pp, &mut buf);
                self.print(&buf);
            } else {
                let add_l = self.opts & KEEPINTEGER != 0 && self.opts & S_COMPAT == 0;
                let mut all_na = self.opts & KEEPNA != 0 || add_l;
                {
                    let vec = self.dcx.bind(vector).as_vector::<i32>().unwrap();
                    if (0..tlen).any(|i| vec.get(i) != i32::MIN) {
                        all_na = false;
                    }
                }
                if self.opts & KEEPINTEGER != 0 && self.opts & S_COMPAT != 0 {
                    self.print(b"as.integer(");
                    surround = true;
                }
                all_na = all_na && self.opts & S_COMPAT == 0;
                if need_c {
                    self.print(b"c(");
                }
                let nv = if do_names {
                    self.dcx.pin_child_opt(vector, |cx, r| match Names::get(cx, r)? {
                        Names::Attr(a) => Some(a),
                        Names::Tags(_) => None,
                    })
                } else {
                    None
                };
                for i in 0..tlen {
                    if do_names {
                        self.name_eq_attr(nv, i)?;
                    }
                    let val_i = self.dcx.bind(vector).as_vector::<i32>().unwrap().get(i);
                    if all_na && val_i == i32::MIN {
                        self.print(b"NA_integer_");
                    } else {
                        buf.clear();
                        encode_element(self.dcx.cx(), self.dcx.bind(vector), i, quote, &self.pp, &mut buf);
                        self.print(&buf);
                        if add_l && val_i != i32::MIN {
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
            if keepna && t == REALSXP {
                let v = self.dcx.bind(vector).as_vector::<f64>().unwrap();
                if (0..tlen).any(|i| !is_na(v.get(i))) {
                    all_na = false;
                }
                if all_na && scompat {
                    self.print(b"as.double(");
                    surround = true;
                }
            } else if keepna && t == CPLXSXP {
                let v = self.dcx.bind(vector).as_vector::<Rcomplex>().unwrap();
                if (0..tlen).any(|i| !is_na(v.get(i).r) && !is_na(v.get(i).i)) {
                    all_na = false;
                }
                if all_na && scompat {
                    self.print(b"as.complex(");
                    surround = true;
                }
            } else if keepna && t == STRSXP {
                let cx = self.dcx.cx();
                let v = self.dcx.bind(vector).as_vector::<Char<'_>>().unwrap();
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
            let nv = if do_names {
                self.dcx.pin_child_opt(vector, |cx, r| match Names::get(cx, r)? {
                    Names::Attr(a) => Some(a),
                    Names::Tags(_) => None,
                })
            } else {
                None
            };
            for i in 0..tlen {
                if do_names {
                    self.name_eq_attr(nv, i)?;
                }
                buf.clear();
                {
                    let cx = self.dcx.cx();
                    let v_ref = self.dcx.bind(vector);
                    let reals = (t == REALSXP).then(|| v_ref.as_vector::<f64>().unwrap());
                    let cplx = (t == CPLXSXP).then(|| v_ref.as_vector::<Rcomplex>().unwrap());
                    let strs = (t == STRSXP).then(|| v_ref.as_vector::<Char<'_>>().unwrap());
                    if all_na && reals.is_some_and(|v| is_na(v.get(i))) {
                        buf.extend_from_slice(b"NA_real_");
                    } else if let Some(z) = cplx.map(|v| v.get(i))
                        && is_na(z.r)
                        && is_na(z.i)
                    {
                        if all_na {
                            buf.extend_from_slice(b"NA_complex_");
                        } else {
                            encode_element(cx, v_ref, i, quote, &self.pp, &mut buf);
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
                        encode_raw(&mut buf, v_ref.as_vector::<u8>().unwrap().get(i), b"0x");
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
                                    encode_element(cx, v_ref, i, quote, &self.pp, &mut buf);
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
                                    encode_element(cx, v_ref, i, quote, &self.pp, &mut buf);
                                }
                            }
                        }
                    } else {
                        encode_element(cx, v_ref, i, quote, &self.pp, &mut buf);
                    }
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

    // R: deparse.c:src2buff1
    fn src2buff1(&mut self, sr: Handle<'g>) -> DResult {
        let lines = self.dcx.eval_srcref(sr)?;
        let n = lines.len();
        for (i, l) in lines.iter().enumerate() {
            self.print(l);
            if i + 1 < n {
                self.writeline();
            }
        }
        Ok(())
    }

    // R: deparse.c:src2buff
    fn src2buff(&mut self, sv: Option<Handle<'g>>, k: usize) -> Result<bool, Stop> {
        let Some(sv_h) = sv else { return Ok(false) };
        let Some(t_h) = self.dcx.pin_list_elt_non_nil(sv_h, k) else { return Ok(false) };
        self.src2buff1(t_h)?;
        Ok(true)
    }

    // R: deparse.c:vec2buff
    fn vec2buff(&mut self, v: Handle<'g>, do_names: bool) -> DResult {
        let mark = self.dcx.mark();
        let mut lbreak = false;
        let n = self.dcx.bind(v).len().unwrap();
        let nv = if do_names {
            self.dcx.pin_child_opt(v, |cx, r| match Names::get(cx, r)? {
                Names::Attr(a) => Some(a),
                Names::Tags(_) => None,
            })
        } else {
            None
        };
        // with useSource, an element with a srcref is its source text
        let sv = if self.opts & USESOURCE != 0 {
            self.dcx.pin_child_opt(v, |_cx, r| {
                robigo_rtbuiltins::attrib::get_value(r, b"srcref").filter(|s| s.sexptype() == VECSXP)
            })
        } else {
            None
        };
        for i in 0..n {
            if !self.active {
                break;
            }
            if i > 0 {
                self.print(b", ");
            }
            self.linebreak(&mut lbreak);
            if nv.is_some() {
                self.name_eq_attr(nv, i)?;
            }
            let step_mark = self.dcx.mark();
            if !self.src2buff(sv, i)? {
                let elt = self.dcx.pin_list_elt(v, i);
                self.deparse2buff(elt)?;
            }
            self.dcx.release_to(step_mark);
        }
        self.dcx.release_to(mark);
        if lbreak {
            self.indent -= 1;
        }
        Ok(())
    }

    // R: deparse.c:args2buff
    fn args2buff(&mut self, arglist: Handle<'g>, _lineb: bool, formals: bool) -> DResult {
        let mark = self.dcx.mark();
        let mut lbreak = false;
        let mut cur = self.dcx.pin_child_opt(arglist, |_cx, r| (r.sexptype() != NILSXP).then_some(r));
        while let Some(a) = cur {
            if !self.active {
                break;
            }
            let atype = self.dcx.bind(a).sexptype();
            if !matches!(atype, LISTSXP | LANGSXP) {
                self.dcx.release_to(mark);
                return Err("badly formed function expression".into());
            }
            let step_mark = self.dcx.mark();
            let (has_tag, tag_is_dots, car_is_missing) = {
                let cx = self.dcx.cx();
                let c = self.dcx.bind(a).as_cons().unwrap();
                let tag = c.tag();
                let has_tag = tag.sexptype() != NILSXP;
                let tag_is_dots = has_tag && sym_name(cx, tag).bytes() == b"...";
                let car_is_missing = c.car().sexp() == cx.missing_arg().sexp();
                (has_tag, tag_is_dots, car_is_missing)
            };
            let car = self.dcx.pin_child(a, |_cx, r| r.as_cons().unwrap().car());
            if has_tag {
                if tag_is_dots {
                    self.print(b"...");
                } else {
                    let tag = self.dcx.pin_child(a, |_cx, r| r.as_cons().unwrap().tag());
                    if self.backtick {
                        self.quotify_sym(tag, b'`')?;
                    } else {
                        self.quotify_sym(tag, b'"')?;
                    }
                }
                if formals {
                    if !car_is_missing {
                        self.print(b" = ");
                        self.fnarg = true;
                        self.deparse2buff(car)?;
                    }
                } else {
                    self.print(b" = ");
                    if !car_is_missing {
                        self.fnarg = true;
                        self.deparse2buff(car)?;
                    }
                }
            } else {
                self.fnarg = true;
                self.deparse2buff(car)?;
            }
            self.dcx.release_to(step_mark);
            cur = self.dcx.replace_pin(a, |_cx, r| {
                let cdr = r.as_cons().unwrap().cdr();
                (cdr.sexptype() != NILSXP).then_some(cdr)
            });
            if cur.is_some() {
                self.print(b", ");
                self.linebreak(&mut lbreak);
            }
        }
        self.dcx.release_to(mark);
        if lbreak {
            self.indent -= 1;
        }
        Ok(())
    }
}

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

// R: printutils.c:EncodeElement0
pub fn encode_element(cx: &Cx, x: Ref<'_>, i: usize, quote: u8, pp: &PrintParams, out: &mut Vec<u8>) {
    encode_element0(cx, x, i, quote, b".", pp, out);
}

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

#[cfg(test)]
mod tests {
    use super::{DEFAULT_CUTOFF, DEFAULTDEPARSE, deparse1_with_cutoff, deparse1_with_cutoff_forcing};
    use robigo_rtcore::{OwnedIsolate, Ref};

    fn parse_one<'s>(cx: &mut robigo_rtcore::Cx, s: robigo_rtcore::Scope<'s>, src: &str) -> robigo_rtcore::Root<'s> {
        let ex = s.out(cx);
        let exr = ex.root();
        crate::lower::parse(cx, src, ex).expect("parse failed");
        s.root(cx, exr.bind(cx).as_vector::<Ref<'_>>().unwrap().get(0))
    }

    fn bind_base_promise(cx: &mut robigo_rtcore::Cx, name: &[u8], expr_src: &str) {
        cx.scope(|cx, s| {
            let sym = cx.install_rooted(s, name).unwrap();
            let expr = parse_one(cx, s, expr_src);
            let global = s.root(cx, cx.global_env());
            let base = s.root(cx, cx.base_env());
            let prom = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_promise(expr.bind(cx), global.bind(cx)))).unwrap();
            cx.define_var(sym, prom, base).unwrap();
        });
    }

    #[test]
    fn forcing_deparse_forces_base_promise_and_readonly_does_not() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        crate::install(cx);

        // Bind a base promise that errors when forced (`+` is a primitive installed by `crate::install`).
        bind_base_promise(cx, b"myfn", "1 + \"a\"");
        // Bind a base promise with an observable side effect (`<<-` is a primitive).
        bind_base_promise(cx, b"myeff", "{ forced_count <<- 1L; NULL }");
        // Bind a user binop base promise; R's deparse.c:1126-1128 takes the operator branch and does not force it.
        bind_base_promise(cx, b"%myop%", "1 + \"a\"");
        // Bind `::` in base to a promise returning a closure; R's deparse.c:1424-1435 forces it and prints infix.
        bind_base_promise(cx, b"::", "function(a, b) NULL");

        cx.scope(|cx, s| {
            let call = parse_one(cx, s, "myfn(1)");

            // ReadOnly mode MUST NOT force the base promise.
            let ro = deparse1_with_cutoff(cx, call.bind(cx), false, DEFAULT_CUTOFF, true, DEFAULTDEPARSE, -1)
                .expect("readonly deparse must not force");
            assert_eq!(ro.lines, vec![b"myfn(1)".to_vec()]);
            // Verify the promise is still unforced.
            let sym = cx.install_rooted(s, b"myfn").unwrap();
            let val = cx.symvalue(sym.bind(cx).as_sym().unwrap());
            let robigo_rtcore::View::Promise(p) = val.view() else { panic!("expected PROMSXP") };
            assert_eq!(p.value().sexp(), cx.unbound().sexp());

            // Forcing mode MUST force the base promise and propagate the error.
            let g = s.root(cx, cx.global_env());
            let base = s.root(cx, cx.base_env());
            let mut forced_err = false;
            let done = cx
                .toplevel(g, base, |cx| {
                    match deparse1_with_cutoff_forcing(cx, call, false, DEFAULT_CUTOFF, true, DEFAULTDEPARSE, -1) {
                        Ok(_) => Ok(()),
                        Err(e) => {
                            forced_err = true;
                            Err(e)
                        }
                    }
                })
                .expect("toplevel caught error");
            assert!(!done && forced_err, "forcing deparse must force base promise and raise its error");

            // Side-effect base promise: not forced under ReadOnly, forced under Forcing.
            let eff_call = parse_one(cx, s, "myeff(1)");
            let eff_ro = deparse1_with_cutoff(cx, eff_call.bind(cx), false, DEFAULT_CUTOFF, true, DEFAULTDEPARSE, -1)
                .expect("readonly deparse ok");
            assert_eq!(eff_ro.lines, vec![b"myeff(1)".to_vec()]);
            let flag_sym = cx.install_rooted(s, b"forced_count").unwrap();
            let g_env = match cx.global_env().view() {
                robigo_rtcore::View::Env(e) => e,
                _ => unreachable!(),
            };
            assert!(matches!(
                cx.frame_binding(g_env, flag_sym.bind(cx).as_sym().unwrap()),
                robigo_rtcore::Lookup::Unbound
            ));
            let eff_forced =
                deparse1_with_cutoff_forcing(cx, eff_call, false, DEFAULT_CUTOFF, true, DEFAULTDEPARSE, -1)
                    .expect("forcing myeff ok")
                    .expect("deparse ok");
            assert_eq!(eff_forced.lines, vec![b"myeff(1)".to_vec()]);
            let g_env = match cx.global_env().view() {
                robigo_rtcore::View::Env(e) => e,
                _ => unreachable!(),
            };
            assert!(matches!(
                cx.frame_binding(g_env, flag_sym.bind(cx).as_sym().unwrap()),
                robigo_rtcore::Lookup::Bound(_)
            ));

            // User binop takes the operator branch and does NOT force its base promise.
            let binop_call = parse_one(cx, s, "1 %myop% 2");
            let binop_res =
                deparse1_with_cutoff_forcing(cx, binop_call, false, DEFAULT_CUTOFF, true, DEFAULTDEPARSE, -1)
                    .expect("user binop must not force")
                    .expect("deparse ok");
            assert_eq!(binop_res.lines, vec![b"1 %myop% 2".to_vec()]);

            // `::` bound to a base promise evaluating to a closure forces and deparses as infix.
            let colon_call = parse_one(cx, s, "a::b");
            let colon_ro =
                deparse1_with_cutoff(cx, colon_call.bind(cx), false, DEFAULT_CUTOFF, true, DEFAULTDEPARSE, -1)
                    .expect("readonly deparse ok");
            assert_eq!(colon_ro.lines, vec![b"`::`(a, b)".to_vec()]);
            let colon_forced =
                deparse1_with_cutoff_forcing(cx, colon_call, false, DEFAULT_CUTOFF, true, DEFAULTDEPARSE, -1)
                    .expect("forcing :: promise ok")
                    .expect("deparse ok");
            assert_eq!(colon_forced.lines, vec![b"a::b".to_vec()]);
        });
    }
}
