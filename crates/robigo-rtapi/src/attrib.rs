//! Attribute, class, predicate, type-name, coercion, and identity exports
//! (`attrib.c`, `objects.c`, `coerce.c`, `util.c`, `identical.c`).

use crate::entry;
use crate::errors::not_yet;
use crate::memory::{alloc, safepoint};
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Global, RResult, Ref, Root, Scope, Sexp};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

/// Cached immutable length-1 STRSXPs for `Rf_type2rstr` (`util.c:InitTypeTables`),
/// initialized in [`install`] so valid `Rf_type2rstr` calls allocate nothing (L8).
#[derive(robigo_rtcore::Persist)]
struct TypeRstrs(HashMap<u8, Global>);
robigo_rtcore::impl_persist_ext!(TypeRstrs, "rtapi::TypeRstrs");

pub(crate) fn restore_after_load(
    cx: &mut Cx,
    restored: &mut robigo_rtcore::RestoredExts,
) -> Result<(), robigo_rtcore::PersistError> {
    if let Some(tr) = restored.take_tagged::<TypeRstrs>()? {
        cx.set_ext(tr);
    } else {
        install(cx);
    }
    Ok(())
}

/// Pre-populate the per-isolate `Rf_type2rstr` table (matching GNU R's
/// `InitTypeTables`).
pub(crate) fn install(cx: &mut Cx) {
    let mut map = HashMap::new();
    cx.scope(|cx, s| {
        for t in 0u8..=25u8 {
            if let Some(cs) = static_type_cstr(t) {
                let bytes = cs.to_bytes();
                let o = s.out(cx);
                let r = o.root();
                if cx
                    .build(o, |cx| {
                        let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                        v.set(0, cx.mk_char(bytes, Encoding::Native)?);
                        let v = v.finish();
                        // SAFETY: fresh length-1 vector of this isolate, marked immutable.
                        unsafe { v.as_ref().sexp().mark_not_mutable() };
                        Ok(v.into())
                    })
                    .is_ok()
                {
                    map.insert(t, cx.global(r.bind(cx)));
                }
            }
        }
    });
    cx.set_ext(TypeRstrs(map));
}

/// Helper: format a real or complex scalar as GNU R's `asChar` does, formatting
/// only element 0 and checking the CHARSXP cache before allocating (L8).
// R: util.c:asChar
pub(crate) fn as_char(cx: &mut Cx, s: Scope<'_>, x: Root<'_>) -> RResult<Sexp> {
    let r = x.bind(cx);
    match r.sexptype() {
        CHARSXP => Ok(r.sexp()),
        SYMSXP => Ok(Ref::from(r.as_sym().unwrap().name(cx)).sexp()),
        STRSXP => {
            if let Some(v) = r.as_vector::<Char<'_>>()
                && !v.is_empty()
            {
                return Ok(Ref::from(v.get(0)).sexp());
            }
            Ok(cx.na_string().as_ref().sexp())
        }
        LGLSXP => {
            if let Some(v) = r.as_vector::<robigo_rtcore::Lgl>()
                && !v.is_empty()
            {
                let b = v.get(0).0;
                if b == robigo_heap::NA_LOGICAL {
                    return Ok(cx.na_string().as_ref().sexp());
                }
                let bytes: &[u8] = if b != 0 { b"TRUE" } else { b"FALSE" };
                if let Some(c) = cx.find_char(bytes, Encoding::Native) {
                    return Ok(c.as_ref().sexp());
                }
                return alloc(cx, s, |cx| Ok(cx.mk_char(bytes, Encoding::Native)?.as_ref()));
            }
            Ok(cx.na_string().as_ref().sexp())
        }
        INTSXP => {
            if r.len().is_some_and(|n| n >= 1) {
                cx.materialize(x)?;
                let val = x.bind(cx).as_vector::<i32>().unwrap().get(0);
                if val == robigo_heap::NA_INTEGER {
                    return Ok(cx.na_string().as_ref().sexp());
                }
                let txt = val.to_string();
                let bytes = txt.as_bytes();
                if let Some(c) = cx.find_char(bytes, Encoding::Native) {
                    return Ok(c.as_ref().sexp());
                }
                return alloc(cx, s, |cx| Ok(cx.mk_char(bytes, Encoding::Native)?.as_ref()));
            }
            Ok(cx.na_string().as_ref().sexp())
        }
        REALSXP => {
            if r.len().is_some_and(|n| n >= 1) {
                cx.materialize(x)?;
                let val = x.bind(cx).as_vector::<f64>().unwrap().get(0);
                let pd = robigo_rt::print::PrintData::init(cx, None)?;
                let dec = out_dec_bytes(cx, s)?;
                let pp = pd.params(cx);
                let fmt = robigo_text::num::format_real(&[val], 0, &pp);
                let mut buf = Vec::new();
                robigo_text::num::encode_real0(&mut buf, val, fmt, &dec, &pp);
                if let Some(c) = cx.find_char(&buf, Encoding::Native) {
                    return Ok(c.as_ref().sexp());
                }
                return alloc(cx, s, |cx| Ok(cx.mk_char(&buf, Encoding::Native)?.as_ref()));
            }
            Ok(cx.na_string().as_ref().sexp())
        }
        CPLXSXP => {
            if r.len().is_some_and(|n| n >= 1) {
                cx.materialize(x)?;
                let z = x.bind(cx).as_vector::<robigo_rtcore::Rcomplex>().unwrap().get(0);
                let pd = robigo_rt::print::PrintData::init(cx, None)?;
                let dec = out_dec_bytes(cx, s)?;
                let pp = pd.params(cx);
                let (fr, fi) = robigo_text::num::format_complex(&[(z.r, z.i)], 0, &pp);
                let mut buf = Vec::new();
                robigo_text::num::encode_complex(&mut buf, (z.r, z.i), fr, fi, &dec, &pp);
                if let Some(c) = cx.find_char(&buf, Encoding::Native) {
                    return Ok(c.as_ref().sexp());
                }
                return alloc(cx, s, |cx| Ok(cx.mk_char(&buf, Encoding::Native)?.as_ref()));
            }
            Ok(cx.na_string().as_ref().sexp())
        }
        _ => Ok(cx.na_string().as_ref().sexp()),
    }
}

/// Static NUL-terminated C strings for `Rf_type2char` (`util.c:TypeTable`).
fn static_type_cstr(t: u8) -> Option<&'static CStr> {
    Some(match t {
        NILSXP => c"NULL",
        SYMSXP => c"symbol",
        LISTSXP => c"pairlist",
        CLOSXP => c"closure",
        ENVSXP => c"environment",
        PROMSXP => c"promise",
        LANGSXP => c"language",
        SPECIALSXP => c"special",
        BUILTINSXP => c"builtin",
        CHARSXP => c"char",
        LGLSXP => c"logical",
        INTSXP => c"integer",
        REALSXP => c"double",
        CPLXSXP => c"complex",
        STRSXP => c"character",
        DOTSXP => c"...",
        ANYSXP => c"any",
        VECSXP => c"list",
        EXPRSXP => c"expression",
        BCODESXP => c"bytecode",
        EXTPTRSXP => c"externalptr",
        WEAKREFSXP => c"weakref",
        RAWSXP => c"raw",
        OBJSXP => c"S4",
        _ => return None,
    })
}

/// `installAttrib(vec, name, val)` in place: updates an existing cell's CAR
/// without allocating (preserving cell identity), or appends a new cell,
/// running `R_FixupRHS` when replacing with a different value.
// R: attrib.c:installAttrib
fn install_attrib(cx: &mut Cx, s: Scope<'_>, vec: Root<'_>, tag: Root<'_>, val: Root<'_>) -> RResult<()> {
    let tag_s = tag.bind(cx).sexp();
    let nil_s = cx.nil().sexp();
    let existing = vec.bind(cx).attrib().filter(|a| a.sexptype() != NILSXP).map(|a| a.sexp());
    if let Some(mut cur) = existing {
        let mut last = cur;
        // SAFETY: `vec` is rooted and live; its ATTRIB chain consists of live LISTSXP cells.
        unsafe {
            while cur != nil_s {
                if cur.tag() == tag_s {
                    let cur_r = s.root(cx, Ref::from_sexp(cur, cx));
                    if cur.car() != val.bind(cx).sexp() {
                        robigo_rtbuiltins::subassign::fixup_rhs(cx, vec, val)?;
                        let new_v = val.bind(cx).sexp();
                        cur_r.bind(cx).sexp().set_car(new_v);
                    }
                    return Ok(());
                }
                last = cur;
                cur = cur.cdr();
            }
        }
        // SAFETY: `last` is the tail cell of `vec`'s live ATTRIB chain.
        let last_r = s.root(cx, unsafe { Ref::from_sexp(last, cx) });
        safepoint(cx)?;
        let cell_o = s.out(cx);
        let cell_r = cell_o.root();
        cx.build(cell_o, |cx| {
            let sym = tag.bind(cx).as_sym().unwrap();
            cx.cons_tagged(val.bind(cx), cx.nil(), sym)
        })?;
        // SAFETY: `last_r` and `cell_r` are rooted live cells of this isolate.
        unsafe { last_r.bind(cx).sexp().set_cdr(cell_r.bind(cx).sexp()) };
        return Ok(());
    }
    safepoint(cx)?;
    let cell_o = s.out(cx);
    let cell_r = cell_o.root();
    cx.build(cell_o, |cx| {
        let sym = tag.bind(cx).as_sym().unwrap();
        cx.cons_tagged(val.bind(cx), cx.nil(), sym)
    })?;
    cx.set_attrib_list(vec, cell_r);
    Ok(())
}

/// `copyMostAttrib(inp, ans)`: copy attributes except `names`, `dim`, `dimnames`
/// using GNU R's in-place `installAttrib` semantics (no setter validation,
/// preserves existing cell identities, roots each cell across safepoints).
// R: attrib.c:copyMostAttrib, copyMostAttribNoTs, installAttrib
pub(crate) fn copy_most_attrib(cx: &mut Cx, s: Scope<'_>, inp: Root<'_>, ans: Root<'_>, skip_tsp: bool) -> RResult<()> {
    if ans.bind(cx).sexptype() == NILSXP {
        return Err(cx.error("attempt to set an attribute on NULL"));
    }
    let mut is_object = inp.bind(cx).is_object();
    let mut is_s4_object = inp.bind(cx).is_s4();
    let mut cur = inp.bind(cx).attrib().filter(|a| a.sexptype() != NILSXP).map(|a| s.root(cx, a));
    while let Some(cell_r) = cur {
        let (tag_r, val_r, next_r) = {
            let c = cell_r.bind(cx).as_cons().unwrap();
            let t = c.tag();
            let v = c.car();
            let n = c.cdr();
            let t_root = t.as_sym().map(|sym| s.root(cx, sym));
            let v_root = s.root(cx, v);
            let n_root = (n.sexptype() != NILSXP).then(|| s.root(cx, n));
            (t_root, v_root, n_root)
        };
        if let Some(tag_r) = tag_r {
            let name = tag_r.bind(cx).as_sym().unwrap().name_bytes();
            if skip_tsp && name == b"class" {
                let has_ts = {
                    let cl = val_r.bind(cx);
                    cl.as_vector::<robigo_rtcore::Char<'_>>()
                        .is_some_and(|sv| (0..sv.len()).any(|i| sv.get(i).bytes() == b"ts"))
                };
                if !has_ts {
                    install_attrib(cx, s, ans, tag_r, val_r)?;
                } else if val_r.bind(cx).len().unwrap_or(0) <= 1 {
                    // dropping class attribute
                    is_object = false;
                    is_s4_object = false;
                } else {
                    // R: attrib.c:copyMostAttribNoTs allocates LENGTH(cl) - 1 (trailing unused entries stay R_BlankString).
                    let new_cl = s.capture(cx, |cx, o| {
                        cx.build(o, |cx| {
                            let sv = val_r.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap();
                            let l = sv.len();
                            let blank = cx.blank_string();
                            let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(l - 1)?;
                            for i in 0..l - 1 {
                                v.set(i, blank);
                            }
                            let mut j = 0;
                            for i in 0..l {
                                let el = sv.get(i);
                                if el.bytes() != b"ts" {
                                    v.set(j, el);
                                    j += 1;
                                }
                            }
                            Ok(v.finish().into())
                        })
                    })?;
                    install_attrib(cx, s, ans, tag_r, new_cl)?;
                }
            } else {
                let skip = matches!(name, b"names" | b"dim" | b"dimnames") || (skip_tsp && name == b"tsp");
                if !skip {
                    install_attrib(cx, s, ans, tag_r, val_r)?;
                }
            }
        }
        cur = next_r;
    }
    if skip_tsp {
        // R: attrib.c:copyMostAttribNoTs — SET_OBJECT(ans, is_object)
        // SAFETY: live object of this isolate, not NULL (checked above).
        unsafe { ans.bind(cx).sexp().set_object(is_object) };
    } else if is_object {
        // R: attrib.c:copyMostAttrib — if (OBJECT(inp)) SET_OBJECT(ans, 1)
        // SAFETY: live object of this isolate, not NULL (checked above).
        unsafe { ans.bind(cx).sexp().set_object(true) };
    }
    cx.set_s4_bit(ans, is_s4_object);
    Ok(())
}

/// `SHALLOW_DUPLICATE_ATTRIB(to, from)` or `DUPLICATE_ATTRIB(to, from)`.
// R: memory.c:SHALLOW_DUPLICATE_ATTRIB, DUPLICATE_ATTRIB
fn duplicate_attrib_impl(cx: &mut Cx, s: Scope<'_>, to: Root<'_>, from: Root<'_>, deep: bool) -> RResult<()> {
    let obj = from.bind(cx).is_object();
    let s4 = from.bind(cx).is_s4();
    let Some(a) = from.bind(cx).attrib().filter(|a| a.sexptype() != NILSXP) else {
        let nil = s.root(cx, cx.nil());
        cx.set_attrib_list(to, nil);
        // SAFETY: live object of this isolate.
        unsafe { to.bind(cx).sexp().set_object(obj) };
        cx.set_s4_bit(to, s4);
        return Ok(());
    };
    let ar = s.root(cx, a);
    safepoint(cx)?;
    let o = s.out(cx);
    let dup = o.root();
    if deep {
        cx.duplicate(ar, o)?;
    } else {
        cx.shallow_duplicate(ar, o)?;
    }
    cx.set_attrib_list(to, dup);
    // SAFETY: live object of this isolate.
    unsafe { to.bind(cx).sexp().set_object(obj) };
    cx.set_s4_bit(to, s4);
    Ok(())
}

/// Private helper for `R_check_class_etc(x, valid)` (GNU R's
/// `R_check_class_and_super` is `attribute_hidden`).
// R: objects.c:R_check_class_and_super
fn check_class_and_super(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, valid: *const c_void) -> RResult<c_int> {
    if !x.bind(cx).is_object() {
        return Ok(-1);
    }
    let cl_sexp = match robigo_rtbuiltins::attrib::get_value(x.bind(cx), b"class") {
        Some(c) => c.sexp(),
        None => cx.nil().sexp(),
    };
    // SAFETY: live object from `x`'s class attribute or R_NilValue.
    let cl_root = s.root(cx, unsafe { Ref::from_sexp(cl_sexp, cx) });
    let ch_sexp = as_char(cx, s, cl_root)?;
    // SAFETY: live CHARSXP returned by as_char.
    let ch_root = s.root(cx, unsafe { Ref::from_sexp(ch_sexp, cx) });
    let class_bytes = ch_root.bind(cx).as_char().map(|c| c.bytes().to_vec()).unwrap_or_default();
    let ptr = valid.cast::<*const c_char>();
    let mut valid_list: Vec<&[u8]> = Vec::new();
    let mut ans: c_int = 0;
    loop {
        // SAFETY: C's contract: array of C strings terminated by empty string `""`.
        let p = unsafe { *ptr.add(ans as usize) };
        if p.is_null() {
            break;
        }
        // SAFETY: C's contract: NUL-terminated string.
        let b = unsafe { CStr::from_ptr(p) }.to_bytes();
        if b.is_empty() {
            break;
        }
        if b == class_bytes.as_slice() {
            return Ok(ans);
        }
        valid_list.push(b);
        ans += 1;
    }
    if x.bind(cx).is_s4() {
        // R: objects.c:R_check_class_and_super S4 superclass lookup
        let methods_opt = try_find_registered_ns(cx, s, b"methods")?;
        let pkg = robigo_rtbuiltins::attrib::get_value(cl_root.bind(cx), b"package");
        let rho = if pkg.is_some() {
            // GNU R's R_MethodsNamespace defaults to R_GlobalEnv until methods loads.
            let eval_env = methods_opt.unwrap_or_else(|| s.root(cx, cx.global_env()));
            let call_o = s.out(cx);
            let call_r = call_o.root();
            cx.build(call_o, |cx| {
                let f = cx.install(b".classEnv")?;
                cx.lang2(f.as_ref(), cl_root.bind(cx))
            })?;
            let env_o = s.out(cx);
            let env_r = env_o.root();
            robigo_rt::eval(cx, call_r, eval_env, env_o)?;
            if env_r.bind(cx).sexptype() != ENVSXP {
                return Err(cx.error("could not find correct environment; please report!"));
            }
            env_r
        } else {
            s.root(cx, cx.global_env())
        };
        let Some(methods_ns) = try_find_registered_ns(cx, s, b"methods")? else {
            return Err(cx.error("'methods' package not yet loaded"));
        };
        // classDef = getClassDef(class)
        let def_call_o = s.out(cx);
        let def_call = def_call_o.root();
        cx.build(def_call_o, |cx| {
            let f = cx.install(b"getClassDef")?;
            let mut sv = cx.alloc_vector::<Char<'_>>(1)?;
            sv.set(0, ch_root.bind(cx).as_char().unwrap());
            cx.lang2(f.as_ref(), sv.finish().into())
        })?;
        let def_o = s.out(cx);
        let class_def = def_o.root();
        robigo_rt::eval(cx, def_call, methods_ns, def_o)?;
        let exts_sexp = match robigo_rtbuiltins::attrib::get_value(class_def.bind(cx), b"contains") {
            Some(v) => v.sexp(),
            None => {
                let t = crate::errors::r_type_to_char(class_def.bind(cx));
                return Err(cx.error(&format!("cannot get a slot (\"contains\") from an object of type \"{t}\"")));
            }
        };
        // SAFETY: live attribute value or R_NilValue.
        let class_exts = s.root(cx, unsafe { Ref::from_sexp(exts_sexp, cx) });
        // .selectSuperClasses(classExts, TRUE, TRUE, FALSE, TRUE)
        let sel_call_o = s.out(cx);
        let sel_call = sel_call_o.root();
        cx.build(sel_call_o, |cx| {
            let f = cx.install(b".selectSuperClasses")?;
            let t = cx.logical_value(1);
            let fl = cx.logical_value(0);
            let mut r = cx.nil();
            for item in [t, fl, t, t, class_exts.bind(cx)] {
                r = cx.cons(item, r)?;
            }
            cx.lcons(f.as_ref(), r)
        })?;
        let super_o = s.out(cx);
        let super_cl = super_o.root();
        robigo_rt::eval(cx, sel_call, rho, super_o)?;
        if let Some(sv) = super_cl.bind(cx).as_vector::<Char<'_>>() {
            for i in 0..sv.len() {
                let sc = sv.get(i).bytes();
                for (idx, &v) in valid_list.iter().enumerate() {
                    if sc == v {
                        return Ok(idx as c_int);
                    }
                }
            }
        }
    }
    Ok(-1)
}

/// Read `options("OutDec")` (defaulting to `"."`).
fn out_dec_bytes(cx: &mut Cx, s: Scope<'_>) -> RResult<Vec<u8>> {
    let opt = robigo_rtbuiltins::options::get_option(cx, s, b"OutDec")?;
    if let Some(sv) = opt.bind(cx).as_vector::<Char<'_>>()
        && sv.len() == 1
    {
        let b = sv.get(0).bytes();
        if !b.is_empty() {
            return Ok(b.to_vec());
        }
    }
    Ok(b".".to_vec())
}

/// Look up a registered namespace (e.g. `methods`) in `R_NamespaceRegistry`.
fn try_find_registered_ns<'s>(cx: &mut Cx, s: Scope<'s>, name: &[u8]) -> RResult<Option<Root<'s>>> {
    let sym_sexp = crate::memory::install(cx, s, name)?;
    // SAFETY: live symbol of this isolate.
    let sym = s.root(cx, unsafe { Ref::from_sexp(sym_sexp, cx) });
    let reg = s.root(cx, cx.namespace_registry());
    let o = s.out(cx);
    let ns = o.root();
    cx.find_var_in_frame3(reg, sym, false, o)?;
    if ns.bind(cx).sexptype() != ENVSXP {
        return Ok(None);
    }
    Ok(Some(ns))
}

entry! {
    /// `namesgets(vec, val)`: GNU R allocates on `isList(val)` (including
    /// `R_NilValue`, which installs blank `""` names), non-`STRSXP` coercion,
    /// recycling, or adding a new `names` attribute; replacing existing `names`
    /// with a same-length `STRSXP` does not allocate (L8).
    // R: attrib.c:namesgets
    [2] fn Rf_namesgets(vec: Sexp, val: Sexp) -> Sexp => |cx, s| {
        if val.bind(cx).sexptype() == NILSXP {
            safepoint(cx)?;
            let vr = vec.bind(cx);
            let n = match vr.sexptype() {
                NILSXP => 0,
                LISTSXP | LANGSXP | DOTSXP => std::iter::successors(vr.as_cons(), |c| c.cdr().as_cons()).count(),
                ENVSXP => crate::envir::env_len(cx, vr),
                _ => vr.len().unwrap_or(0),
            };
            let blank_o = s.out(cx);
            let blank_r = blank_o.root();
            cx.build(blank_o, |cx| {
                let mut sv = cx.alloc_vector::<Char<'_>>(n)?;
                let b = cx.blank_string();
                for i in 0..n {
                    sv.set(i, b);
                }
                Ok(sv.finish().into())
            })?;
            if vec.bind(cx).sexptype() == NILSXP {
                return Ok(cx.nil().sexp());
            }
            robigo_rtbuiltins::attrib::set::namesgets(cx, vec, blank_r)?;
            return Ok(vec.bind(cx).sexp());
        }
        let vr = vec.bind(cx);
        let valr = val.bind(cx);
        let in_place = valr.sexptype() == STRSXP
            && !matches!(vr.sexptype(), LISTSXP | LANGSXP | DOTSXP)
            && robigo_rtbuiltins::attrib::get(vr, b"dim").is_none()
            && robigo_rtbuiltins::attrib::get(vr, b"names").is_some()
            && valr.len() == vr.len();
        if !in_place {
            safepoint(cx)?;
        }
        robigo_rtbuiltins::attrib::set::namesgets(cx, vec, val)?;
        Ok(vec.bind(cx).sexp())
    }

    /// `classgets(vec, klass)`: removing a class (`NULL` or `character(0)`) or
    /// replacing an existing `class` attribute with a `STRSXP` allocates
    /// nothing in GNU R (L8).
    // R: attrib.c:classgets
    [2] fn Rf_classgets(vec: Sexp, klass: Sexp) -> Sexp => |cx, _s| {
        let kr = klass.bind(cx);
        let removes = kr.sexptype() == NILSXP || (kr.sexptype() == STRSXP && kr.len() == Some(0));
        let replaces = kr.sexptype() == STRSXP && robigo_rtbuiltins::attrib::get(vec.bind(cx), b"class").is_some();
        if !removes && !replaces {
            safepoint(cx)?;
        }
        robigo_rtbuiltins::attrib::set::classgets(cx, vec, klass)?;
        Ok(vec.bind(cx).sexp())
    }

    /// `dimgets(vec, val)`: removing `dim` (`NULL`) allocates nothing; setting
    /// `dim` allocates when adding the attribute or coercing `val`.
    // R: attrib.c:dimgets
    [2] fn Rf_dimgets(vec: Sexp, val: Sexp) -> Sexp => |cx, _s| {
        let valr = val.bind(cx);
        let no_alloc = valr.sexptype() == NILSXP
            || (valr.sexptype() == INTSXP && robigo_rtbuiltins::attrib::get(vec.bind(cx), b"dim").is_some());
        if !no_alloc {
            safepoint(cx)?;
        }
        robigo_rtbuiltins::attrib::set::dimgets(cx, vec, val)?;
        Ok(vec.bind(cx).sexp())
    }

    /// `dimnamesgets(vec, val)`: removing `dimnames` (`NULL` or empty list)
    /// allocates nothing in GNU R (L8).
    // R: attrib.c:dimnamesgets
    [2] fn Rf_dimnamesgets(vec: Sexp, val: Sexp) -> Sexp => |cx, _s| {
        let valr = val.bind(cx);
        let removes = valr.sexptype() == NILSXP || (valr.sexptype() == VECSXP && valr.len() == Some(0));
        if !removes {
            safepoint(cx)?;
        }
        robigo_rtbuiltins::attrib::set::dimnamesgets(cx, vec, val)?;
        Ok(vec.bind(cx).sexp())
    }

    /// `copyMostAttrib(inp, ans)`.
    // R: attrib.c:copyMostAttrib
    [2] fn Rf_copyMostAttrib(inp: Sexp, ans: Sexp) -> () => |cx, s| {
        copy_most_attrib(cx, s, inp, ans, false)
    }

    /// `copyMostAttribNoTs(inp, ans)`.
    // R: attrib.c:copyMostAttribNoTs
    [2] fn Rf_copyMostAttribNoTs(inp: Sexp, ans: Sexp) -> () => |cx, s| {
        copy_most_attrib(cx, s, inp, ans, true)
    }

    /// `Rf_duplicated(x, from_last)`.
    // R: unique.c:duplicated
    [2] fn Rf_duplicated(x: Sexp, from_last: c_int) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        robigo_rtbuiltins::unique::duplicated(cx, x, from_last != 0, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `Rf_any_duplicated(x, from_last)`.
    // R: unique.c:any_duplicated
    [2] fn Rf_any_duplicated(x: Sexp, from_last: c_int) -> isize => |cx, _s| {
        safepoint(cx)?;
        Ok(robigo_rtbuiltins::unique::any_duplicated_c(cx, x, from_last != 0)? as isize)
    }

    /// `Rf_any_duplicated3(x, incomp, from_last)`.
    // R: unique.c:any_duplicated3
    [3] fn Rf_any_duplicated3(x: Sexp, incomp: Sexp, from_last: c_int) -> isize => |cx, _s| {
        safepoint(cx)?;
        Ok(robigo_rtbuiltins::unique::any_duplicated3_c(cx, x, incomp, from_last != 0)? as isize)
    }

    /// `SHALLOW_DUPLICATE_ATTRIB(to, from)`.
    // R: memory.c:SHALLOW_DUPLICATE_ATTRIB
    [2] fn SHALLOW_DUPLICATE_ATTRIB(to: Sexp, from: Sexp) -> () => |cx, s| {
        duplicate_attrib_impl(cx, s, to, from, false)
    }

    /// `DUPLICATE_ATTRIB(to, from)`.
    // R: memory.c:DUPLICATE_ATTRIB
    [2] fn DUPLICATE_ATTRIB(to: Sexp, from: Sexp) -> () => |cx, s| {
        duplicate_attrib_impl(cx, s, to, from, true)
    }

    /// `R_data_class(obj, singleString)`.
    // R: attrib.c:R_data_class
    [2] fn R_data_class(obj: Sexp, single_string: c_int) -> Sexp => |cx, s| {
        let single = single_string != 0;
        if let Some(k) = robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b"class") {
            let n = k.len().unwrap_or(0);
            if n == 1 || (n > 0 && !single) {
                return Ok(k.sexp());
            }
            if n > 1 && single {
                return alloc(cx, s, |cx| {
                    let k = robigo_rtbuiltins::attrib::get_value(obj.bind(cx), b"class").unwrap();
                    let first = k.as_vector::<Char<'_>>().map(|v| v.get(0)).unwrap_or_else(|| cx.na_string());
                    let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                    v.set(0, first);
                    Ok(v.finish().into())
                });
            }
        }
        alloc(cx, s, |cx| {
            let dc = robigo_rtbuiltins::attrib::data_class(cx, obj.bind(cx))?;
            if single && dc.as_vector::<Char<'_>>().is_some_and(|v| v.len() > 1) {
                let first = dc.as_vector::<Char<'_>>().unwrap().get(0);
                let mut v = cx.alloc_vector::<Char<'_>>(1)?;
                v.set(0, first);
                return Ok(v.finish().into());
            }
            Ok(dc)
        })
    }

    /// `R_check_class_etc(x, valid)`.
    // R: objects.c:R_check_class_etc
    [2] fn R_check_class_etc(x: Sexp, valid: *const c_void) -> c_int => |cx, s| {
        check_class_and_super(cx, s, x, valid)
    }

    /// `type2char(lt)`: C string naming `SEXPTYPE`.
    // R: util.c:type2char
    [1] fn Rf_type2char(t: c_uint) -> *const c_char => |cx, s| {
        if let Ok(t8) = u8::try_from(t)
            && let Some(cs) = static_type_cstr(t8)
        {
            return Ok(cs.as_ptr());
        }
        let name = robigo_rtbuiltins::util::type2char_warn(cx, t)?;
        crate::memory::r_alloc_cstr(cx, s, name.as_bytes())
    }

    /// `type2str(lt)`: CHARSXP naming `SEXPTYPE`.
    // R: util.c:type2str
    [1] fn Rf_type2str(t: c_uint) -> Sexp => |cx, s| {
        let name = robigo_rtbuiltins::util::type2char_warn(cx, t)?;
        let bytes = name.as_bytes();
        if let Some(c) = cx.find_char(bytes, Encoding::Native) {
            return Ok(c.as_ref().sexp());
        }
        alloc(cx, s, |cx| Ok(cx.mk_char(bytes, Encoding::Native)?.as_ref()))
    }

    /// `type2rstr(lt)`: preserved immutable length-1 STRSXP naming `SEXPTYPE`
    /// (allocates nothing for valid types, matching `InitTypeTables`, L8).
    // R: util.c:type2rstr, type2ImmutableScalarString
    [1] fn Rf_type2rstr(t: c_uint) -> Sexp => |cx, _s| {
        if let Ok(t8) = u8::try_from(t)
            && let Some(tbl) = cx.ext::<TypeRstrs>()
            && let Some(g) = tbl.0.get(&t8)
        {
            return Ok(g.bind(cx).sexp());
        }
        Err(cx.error(&format!("type {t} is unimplemented in 'type2ImmutableScalarString'")))
    }

    /// `asChar(x)`: first element as CHARSXP.
    // R: util.c:asChar
    [1] fn Rf_asChar(x: Sexp) -> Sexp => |cx, s| {
        as_char(cx, s, x)
    }

    /// `asCharacterFactor(x)`.
    // R: coerce.c:asCharacterFactor
    [1] fn Rf_asCharacterFactor(x: Sexp) -> Sexp => |cx, s| {
        safepoint(cx)?;
        let o = s.out(cx);
        let r = o.root();
        let mut err_msg = None;
        cx.build(o, |cx| match robigo_rtbuiltins::coerce::vector::as_character_factor(cx, x.bind(cx))? {
            Ok(v) => Ok(v),
            Err(m) => {
                err_msg = Some(m);
                Ok(cx.nil())
            }
        })?;
        if let Some(m) = err_msg {
            return Err(cx.error(&m));
        }
        Ok(r.bind(cx).sexp())
    }

    /// `nrows(s)`.
    // R: util.c:nrows
    [1] fn Rf_nrows(x: Sexp) -> c_int => |cx, _s| {
        nrows(cx, x)
    }

    /// `ncols(s)`.
    // R: util.c:ncols
    [1] fn Rf_ncols(x: Sexp) -> c_int => |cx, _s| {
        ncols(cx, x)
    }

    /// `nlevels(f)`.
    // R: Rinlinedfuns.h:nlevels
    [1] fn Rf_nlevels(f: Sexp) -> c_int => |cx, _s| {
        let r = f.bind(cx);
        if r.sexptype() != INTSXP || !robigo_rtbuiltins::attrib::inherits(r, b"factor") {
            return Ok(0);
        }
        match robigo_rtbuiltins::attrib::get_value(r, b"levels") {
            Some(lv) => Ok(lv.len().unwrap_or(0) as c_int),
            None => Ok(0),
        }
    }

    /// `R_compute_identical(x, y, flags)`.
    // R: identical.c:R_compute_identical
    [3] fn R_compute_identical(x: Sexp, y: Sexp, flags: c_int) -> c_int => |cx, _s| {
        match robigo_rtbuiltins::identical::compute_identical(cx, x.bind(cx), y.bind(cx), flags as u32) {
            Ok(b) => Ok(b as c_int),
            Err(e) => Err(not_yet(cx, e.0)),
        }
    }

    /// `Rf_copyVector(s, t)`: copy elements from `t` into `s` (of the same type).
    // R: duplicate.c:copyVector
    [2] fn Rf_copyVector(dst: Sexp, src: Sexp) -> () => |cx, _s| {
        copy_vector_impl(cx, dst, src, None)
    }

    /// `Rf_copyMatrix(s, t, byrow)`: `t`'s elements into the matrix `s`,
    /// recycled, by column (copyVector) or by row.
    // R: duplicate.c:copyMatrix
    [3] fn Rf_copyMatrix(dst: Sexp, src: Sexp, byrow: c_int) -> () => |cx, _s| {
        if byrow == 0 {
            return copy_vector_impl(cx, dst, src, None);
        }
        let nr = nrows(cx, dst)?;
        let nc = ncols(cx, dst)?;
        copy_vector_impl(cx, dst, src, Some((nr.max(0) as usize, nc.max(0) as usize)))
    }

    /// `Rf_csduplicated(x)`: logical vector marking duplicate `CHARSXP` pointers in a `STRSXP`.
    // R: unique.c:Rf_csduplicated
    [1] fn Rf_csduplicated(x: Sexp) -> Sexp => |cx, s| {
        let r = x.bind(cx);
        if r.sexptype() != STRSXP {
            return Err(cx.error("C function 'Rf_csduplicated' not called on a STRSXP"));
        }
        if r.is_altrep() {
            return Err(not_yet(cx, "csduplicated on ALTREP"));
        }
        let n = r.len().unwrap_or(0);
        let out = crate::memory::alloc_vector(cx, s, LGLSXP as u32, n as isize)?;
        let mut seen = std::collections::HashSet::with_capacity(n);
        let src = x.bind(cx).sexp();
        for i in 0..n {
            // SAFETY: `src` is a live STRSXP of length `n`; `out` is a fresh LGLSXP of length `n`.
            unsafe {
                let elt = src.std_data().cast::<Sexp>().add(i).read();
                let dup = !seen.insert(elt);
                *out.std_data().cast::<i32>().add(i) = dup as i32;
            }
        }
        Ok(out)
    }

    /// `Rf_sortVector(x, decreasing)`: sort atomic vector `x` in place without
    /// allocating an R vector (preserving L8 allocation parity).
    // R: sort.c:sortVector
    [2] fn Rf_sortVector(x: Sexp, decreasing: c_int) -> () => |cx, _s| {
        sort_vector_in_place(cx, x, decreasing != 0)
    }

    /// `Rf_match(itable, ix, nmatch)`: `matchE` in the base environment.
    // R: unique.c:match
    [3] fn Rf_match(itable: Sexp, ix: Sexp, nmatch: c_int) -> Sexp => |cx, s| {
        safepoint(cx)?;
        let env = s.root(cx, cx.base_env());
        match_e(cx, s, itable, ix, nmatch, env)
    }

    /// `Rf_matchE(itable, ix, nmatch, env)`.
    // R: unique.c:matchE
    [4] fn Rf_matchE(itable: Sexp, ix: Sexp, nmatch: c_int, env: Sexp) -> Sexp => |cx, s| {
        safepoint(cx)?;
        match_e(cx, s, itable, ix, nmatch, env)
    }
}

/// `matchE(itable, ix, nmatch, env)` for the C API entries `Rf_match` and
/// `Rf_matchE`.
// R: unique.c:matchE
fn match_e(cx: &mut Cx, s: Scope<'_>, itable: Root<'_>, ix: Root<'_>, nmatch: c_int, env: Root<'_>) -> RResult<Sexp> {
    let out = s.out(cx);
    let res = out.root();
    robigo_rtbuiltins::unique::match_e(cx, itable, ix, nmatch, env, out)?;
    Ok(res.bind(cx).sexp())
}

/// In-place `Rf_sortVector(s, decreasing)` without R heap allocation (L8).
// R: sort.c:sortVector
pub(crate) fn sort_vector_in_place(cx: &mut Cx, x: Root<'_>, decreasing: bool) -> RResult<()> {
    let (ty, n, sx, is_alt) = {
        let r = x.bind(cx);
        (r.sexptype(), r.len().unwrap_or(0), r.sexp(), r.is_altrep())
    };
    if n < 2 {
        return Ok(());
    }
    if is_alt {
        return Err(not_yet(cx, "sortVector on ALTREP"));
    }
    match ty {
        LGLSXP | INTSXP => {
            // SAFETY: live standard LGLSXP/INTSXP of length `n`.
            let sl = unsafe { std::slice::from_raw_parts_mut(sx.std_data().cast::<i32>(), n) };
            if !decreasing && sl.windows(2).all(|w| w[0] <= w[1]) {
                return Ok(());
            }
            if decreasing {
                sl.sort_by(|a, b| b.cmp(a));
            } else {
                sl.sort();
            }
            Ok(())
        }
        REALSXP => {
            // SAFETY: live standard REALSXP of length `n`.
            let sl = unsafe { std::slice::from_raw_parts_mut(sx.std_data().cast::<f64>(), n) };
            let cmp = |a: &f64, b: &f64| {
                let ord = match (a.is_nan(), b.is_nan()) {
                    (true, true) => std::cmp::Ordering::Equal,
                    (true, false) => std::cmp::Ordering::Greater,
                    (false, true) => std::cmp::Ordering::Less,
                    (false, false) => a.total_cmp(b),
                };
                if decreasing { ord.reverse() } else { ord }
            };
            sl.sort_by(cmp);
            Ok(())
        }
        STRSXP => {
            let coll = robigo_rtbuiltins::text::Scollator::new(cx);
            let na = cx.na_string().as_ref().sexp();
            // SAFETY: live standard STRSXP of length `n`.
            let ptr = unsafe { sx.std_data().cast::<Sexp>() };
            let mut elts: Vec<Sexp> = (0..n)
                .map(|i| {
                    // SAFETY: `i < n` in live STRSXP.
                    unsafe { ptr.add(i).read() }
                })
                .collect();
            if elts.iter().any(|&e| {
                e.is_null()
                    // SAFETY: non-null element read from live STRSXP of this isolate.
                    || unsafe { Ref::from_sexp(e, cx) }.as_char().is_none()
            }) {
                return Err(cx.error("invalid CHARSXP element in sortVector"));
            }
            // GNU R's sortVector: isUnsorted, then ssort2 (Shell sort with
            // scmp); Scollate's first error ends it
            let chars: Vec<robigo_rtcore::Char<'_>> = elts
                .iter()
                // SAFETY: live CHARSXPs of this isolate (checked above).
                .map(|&e| unsafe { Ref::from_sexp(e, cx) }.as_char().unwrap())
                .collect();
            // SAFETY: the isolate's NA_STRING.
            let na_c = unsafe { Ref::from_sexp(na, cx) }.as_char().unwrap();
            let order = robigo_rtbuiltins::sort::ssort2_positions(&chars, decreasing, na_c, &coll);
            drop(chars);
            drop(coll);
            let Some(p) = order.map_err(|e| e.raise(cx, None))? else {
                return Ok(());
            };
            elts = p.iter().map(|&i| elts[i]).collect();
            for (i, &v) in elts.iter().enumerate() {
                // SAFETY: `i < n` in live STRSXP; `v` is a live CHARSXP of this isolate.
                unsafe { sx.store(ptr.add(i), v) };
            }
            Ok(())
        }
        _ => Err(cx.error("only atomic vectors can be sorted")),
    }
}

/// Copy elements from `src` into `dst` (same SEXPTYPE), recycling `src` to
/// `length(dst)` and handling self-copy / ALTREP sources.
// R: duplicate.c:copyVector
fn copy_vector_impl(cx: &mut Cx, dst: Root<'_>, src: Root<'_>, byrow: Option<(usize, usize)>) -> RResult<()> {
    let (dt, st, dst_pkg, src_pkg, dst_rooted, src_rooted, dst_alt) = {
        let d = dst.bind(cx);
        let s = src.bind(cx);
        (
            d.sexptype(),
            s.sexptype(),
            d.is_package_altrep(),
            s.is_package_altrep(),
            d.needs_rooted_altrep(),
            s.needs_rooted_altrep(),
            d.is_altrep(),
        )
    };
    if dt != st {
        return Err(cx.error("type mismatch in copyVector"));
    }
    if src_pkg {
        return Err(not_yet(cx, "copyVector from package ALTREP"));
    }
    if dst_pkg {
        return Err(not_yet(cx, "copyVector into package ALTREP"));
    }
    let ns = if dst_rooted { cx.altrep_length(dst)? } else { dst.bind(cx).len().unwrap_or(0) };
    let nt = if src_rooted { cx.altrep_length(src)? } else { src.bind(cx).len().unwrap_or(0) };
    if ns == 0 || nt == 0 || (byrow.is_none() && dst.bind(cx).sexp() == src.bind(cx).sexp() && ns == nt) {
        return Ok(());
    }
    // the k-th element written: copyVector's s[k] = t[k % nt], or
    // copyMatrix's by row, FILL_MATRIX_BYROW_ITERATE(0, nr, nc, nt): the
    // source index runs on across the rows. Reject malformed dims whose
    // product exceeds the destination length so `d < ns` holds unconditionally.
    let ns = match byrow {
        None => ns,
        Some((nr, nc)) => match nr.checked_mul(nc) {
            Some(n) if n <= ns => n,
            _ => return Err(cx.error("dims do not match the length of the object")),
        },
    };
    let at = |k: usize| match byrow {
        None => (k, k % nt),
        Some((nr, nc)) => {
            let d = k / nc + (k % nc) * nr;
            debug_assert!(d < ns);
            (d, k % nt)
        }
    };
    // For allocating runtime-owned ALTREP sources (e.g. `DeferredString`),
    // materialize into a rooted standard vector BEFORE binding any raw `Sexp`
    // pointers so safepoints cannot move `dst` under us.
    if dt == STRSXP && (src_rooted || dst_rooted) {
        return cx.scope(|cx, s| {
            let src_std = if src.bind(cx).needs_rooted_altrep() {
                s.capture(cx, |cx, o| cx.altrep_to_std_vec(src, false, o))?
            } else {
                src
            };
            if dst.bind(cx).is_altrep() {
                cx.materialize(dst)?;
            }
            let ds = if dst.bind(cx).is_altrep() {
                // SAFETY: materialized own-ALTREP's `cdr` is its standard backing vector.
                let e = unsafe { dst.bind(cx).sexp().cdr() };
                // SAFETY: live standard vector handed to C/writable mutation.
                unsafe { cx.hand_to_c(e) };
                e
            } else {
                dst.bind(cx).sexp()
            };
            let vals: Vec<Sexp> = {
                let sv = src_std.bind(cx).as_vector::<Char<'_>>().unwrap();
                (0..nt).map(|i| sv.get(i).as_ref().sexp()).collect()
            };
            // SAFETY: live standard STRSXP of length `ns`; no safepoints in loop.
            let ddata = unsafe { ds.std_data().cast::<Sexp>() };
            for k in 0..ns {
                let (d, s) = at(k);
                // SAFETY: `d < ns` and `vals[s]` is a live CHARSXP of this isolate.
                unsafe { ds.store(ddata.add(d), vals[s]) };
            }
            Ok(())
        });
    }
    if src_rooted || dst_rooted {
        return Err(not_yet(cx, "copyVector with allocating ALTREP"));
    }
    let ds = if dst_alt {
        cx.materialize(dst)?;
        // SAFETY: materialized own-ALTREP's data2 (`cdr`) is its live standard backing vector.
        let e = unsafe { dst.bind(cx).sexp().cdr() };
        // SAFETY: live standard vector handed to C/writable mutation.
        unsafe { cx.hand_to_c(e) };
        e
    } else {
        dst.bind(cx).sexp()
    };
    match dt {
        LGLSXP => {
            let vals: Vec<i32> = {
                let sv = src.bind(cx).as_vector::<robigo_rtcore::Lgl>().unwrap();
                (0..nt).map(|i| sv.get(i).0).collect()
            };
            // SAFETY: live standard LGLSXP of length `ns`.
            let out = unsafe { std::slice::from_raw_parts_mut(ds.std_data().cast::<i32>(), ns) };
            for k in 0..ns {
                let (d, s) = at(k);
                out[d] = vals[s];
            }
        }
        INTSXP => {
            let vals: Vec<i32> = {
                let sv = src.bind(cx).as_vector::<i32>().unwrap();
                (0..nt).map(|i| sv.get(i)).collect()
            };
            // SAFETY: live standard INTSXP of length `ns`.
            let out = unsafe { std::slice::from_raw_parts_mut(ds.std_data().cast::<i32>(), ns) };
            for k in 0..ns {
                let (d, s) = at(k);
                out[d] = vals[s];
            }
        }
        REALSXP => {
            let vals: Vec<f64> = {
                let sv = src.bind(cx).as_vector::<f64>().unwrap();
                (0..nt).map(|i| sv.get(i)).collect()
            };
            // SAFETY: live standard REALSXP of length `ns`.
            let out = unsafe { std::slice::from_raw_parts_mut(ds.std_data().cast::<f64>(), ns) };
            for k in 0..ns {
                let (d, s) = at(k);
                out[d] = vals[s];
            }
        }
        CPLXSXP => {
            let vals: Vec<robigo_rtcore::Rcomplex> = {
                let sv = src.bind(cx).as_vector::<robigo_rtcore::Rcomplex>().unwrap();
                (0..nt).map(|i| sv.get(i)).collect()
            };
            // SAFETY: live standard CPLXSXP of length `ns`.
            let out = unsafe { std::slice::from_raw_parts_mut(ds.std_data().cast::<robigo_rtcore::Rcomplex>(), ns) };
            for k in 0..ns {
                let (d, s) = at(k);
                out[d] = vals[s];
            }
        }
        RAWSXP => {
            let vals: Vec<u8> = {
                let sv = src.bind(cx).as_vector::<u8>().unwrap();
                (0..nt).map(|i| sv.get(i)).collect()
            };
            // SAFETY: live standard RAWSXP of length `ns`.
            let out = unsafe { std::slice::from_raw_parts_mut(ds.std_data().cast::<u8>(), ns) };
            for k in 0..ns {
                let (d, s) = at(k);
                out[d] = vals[s];
            }
        }
        STRSXP => {
            let vals: Vec<Sexp> = {
                let sv = src.bind(cx).as_vector::<Char<'_>>().unwrap();
                (0..nt).map(|i| sv.get(i).as_ref().sexp()).collect()
            };
            // SAFETY: live standard STRSXP of length `ns`.
            let ddata = unsafe { ds.std_data().cast::<Sexp>() };
            for k in 0..ns {
                let (d, s) = at(k);
                // SAFETY: `d < ns` and `vals[s]` is a live CHARSXP of this isolate.
                unsafe { ds.store(ddata.add(d), vals[s]) };
            }
        }
        VECSXP | EXPRSXP => {
            let vals: Vec<Sexp> = {
                let sv = src.bind(cx).as_vector::<Ref<'_>>().unwrap();
                (0..nt).map(|i| sv.get(i).sexp()).collect()
            };
            // SAFETY: live standard VECSXP/EXPRSXP of length `ns`.
            let ddata = unsafe { ds.std_data().cast::<Sexp>() };
            for k in 0..ns {
                let (d, s) = at(k);
                // SAFETY: `d < ns` and `vals[s]` is a live object of this isolate.
                unsafe { ds.store(ddata.add(d), vals[s]) };
            }
        }
        _ => return Err(cx.error("unimplemented type in copyVector")),
    }
    Ok(())
}

/// `nrows(s)`.
// R: util.c:nrows
fn nrows(cx: &mut Cx, x: Root<'_>) -> RResult<c_int> {
    let r = x.bind(cx);
    let t = r.sexptype();
    if robigo_rtbuiltins::attrib::is_vector(r) || t == NILSXP || t == LISTSXP {
        if let Some(d) = robigo_rtbuiltins::attrib::get_value(r, b"dim") {
            if let Some(iv) = d.as_vector::<i32>()
                && !iv.is_empty()
            {
                return Ok(iv.get(0));
            }
            return Err(cx.error("INTEGER() can only be applied to a 'integer', not a non-integer"));
        }
        return Ok(match t {
            NILSXP => 0,
            LISTSXP => std::iter::successors(r.as_cons(), |c| c.cdr().as_cons()).count() as c_int,
            _ => r.len().unwrap_or(0) as c_int,
        });
    }
    Err(cx.error("object is not a matrix"))
}

/// `ncols(s)`.
// R: util.c:ncols
fn ncols(cx: &mut Cx, x: Root<'_>) -> RResult<c_int> {
    let r = x.bind(cx);
    let t = r.sexptype();
    if robigo_rtbuiltins::attrib::is_vector(r) || t == NILSXP || t == LISTSXP {
        if let Some(d) = robigo_rtbuiltins::attrib::get_value(r, b"dim") {
            if let Some(iv) = d.as_vector::<i32>() {
                return Ok(if iv.len() >= 2 { iv.get(1) } else { 1 });
            }
            return Err(cx.error("INTEGER() can only be applied to a 'integer', not a non-integer"));
        }
        return Ok(1);
    }
    Err(cx.error("object is not a matrix"))
}

// ---- pure leaf predicates & helpers (no allocation, no exit) ----------------

/// `str2type(s)`: SEXPTYPE code for a type name, or -1.
///
/// # Safety
/// `s` is a NUL-terminated C string.
// R: util.c:str2type
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_str2type(s: *const c_char) -> c_int {
    if s.is_null() {
        return -1;
    }
    // SAFETY: caller's contract: NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
    robigo_rtbuiltins::util::str2type(bytes).map_or(-1, |t| t as c_int)
}

/// `inherits(s, name)`.
///
/// # Safety
/// Called from C code of the thread's isolate; `s` is a live object and `name`
/// is a NUL-terminated string.
// R: Rinlinedfuns.h:inherits
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Rf_inherits(s: Sexp, name: *const c_char) -> c_int {
    if name.is_null() {
        return 0;
    }
    // SAFETY: caller's contract: NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    // SAFETY: called from C code of the thread's isolate; reads without allocating.
    unsafe {
        robigo_rtcore::enter_leaf(|cx| robigo_rtbuiltins::attrib::inherits(Ref::from_sexp(s, cx), bytes) as c_int)
    }
}

macro_rules! leaf_pred {
    ($($(#[$m:meta])* fn $name:ident($x:ident) => $body:expr;)*) => {$(
        $(#[$m])*
        ///
        /// # Safety
        /// Called from C code of the thread's isolate with a live object.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(s: Sexp) -> c_int {
            // SAFETY: called from C code of the thread's isolate; reads without allocating.
            unsafe {
                robigo_rtcore::enter_leaf(|cx| {
                    let $x = Ref::from_sexp(s, cx);
                    ($body) as c_int
                })
            }
        }
    )*};
}

leaf_pred! {
    // R: Rinlinedfuns.h:isFactor
    fn Rf_isFactor(x) => x.sexptype() == INTSXP && robigo_rtbuiltins::attrib::inherits(x, b"factor");
    // R: util.c:isOrdered
    fn Rf_isOrdered(x) => x.sexptype() == INTSXP
        && robigo_rtbuiltins::attrib::inherits(x, b"factor")
        && robigo_rtbuiltins::attrib::inherits(x, b"ordered");
    // R: util.c:isUnordered
    fn Rf_isUnordered(x) => x.sexptype() == INTSXP
        && robigo_rtbuiltins::attrib::inherits(x, b"factor")
        && !robigo_rtbuiltins::attrib::inherits(x, b"ordered");
    // R: Rinlinedfuns.h:isNumeric
    fn Rf_isNumeric(x) => robigo_rtbuiltins::util::is_numeric(x);
    // R: Rinlinedfuns.h:isNumber
    fn Rf_isNumber(x) => robigo_rtbuiltins::util::is_number(x);
    // R: Rinlinedfuns.h:isMatrix
    fn Rf_isMatrix(x) => robigo_rtbuiltins::attrib::is_vector(x)
        && robigo_rtbuiltins::attrib::get_value(x, b"dim")
            .and_then(|d| d.as_vector::<i32>())
            .is_some_and(|d| d.len() == 2);
    // R: Rinlinedfuns.h:isArray
    fn Rf_isArray(x) => robigo_rtbuiltins::attrib::is_vector(x)
        && robigo_rtbuiltins::attrib::get_value(x, b"dim")
            .and_then(|d| d.as_vector::<i32>())
            .is_some_and(|d| !d.is_empty());
    // R: Rinlinedfuns.h:isDataFrame
    fn Rf_isDataFrame(x) => robigo_rtbuiltins::attrib::inherits(x, b"data.frame");
}

/// `R_pow(x, y)`.
// R: arithmetic.c:R_pow
#[unsafe(no_mangle)]
pub extern "C" fn R_pow(x: f64, y: f64) -> f64 {
    robigo_numerics::r_pow(x, y)
}

/// `R_pow_di(x, n)`.
// R: arithmetic.c:R_pow_di
#[unsafe(no_mangle)]
pub extern "C" fn R_pow_di(x: f64, n: c_int) -> f64 {
    robigo_numerics::r_pow_di(x, n)
}
