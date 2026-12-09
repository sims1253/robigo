//! The part of attrib.c these builtins need: reading attributes (under
//! `&Cx`, no code runs) and building a fresh result's attribute list the
//! way GNU R's `installAttrib`, `copyMostAttrib`, `dimgets` and `classgets`
//! leave it, in GNU R's order (attribute order is observable). Its writers
//! (`setAttrib` and the replacement builtins) are [`set`]'s.
//!
//! GNU R's `getAttrib` also marks the value it returns not mutable; a read
//! here does not, because nothing returns the value to R code: a builder
//! that installs it counts the new reference.

use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{Cx, FreshVec, NeedGc, Ref, Sym, View};

pub mod set;

pub use set::{
    classgets, dimgets, dimnamesgets, do_attrgets, do_attributesgets, do_classgets, do_comment, do_commentgets,
    do_dimgets, do_dimnamesgets, do_levelsgets, do_namesgets, do_set_class, do_unclass, namesgets, set_attrib,
};

/// An attribute: its cell's tag and value.
#[derive(Clone, Copy, Debug)]
pub struct Attr<'g> {
    pub tag: Sym<'g>,
    pub value: Ref<'g>,
}

/// `x`'s attributes, in order (none for a CHARSXP).
pub fn attrs<'g>(x: Ref<'g>) -> impl Iterator<Item = Attr<'g>> {
    let mut at = x.attrib().and_then(|a| a.as_cons());
    std::iter::from_fn(move || {
        let c = at?;
        at = c.cdr().as_cons();
        Some(Attr { tag: c.tag().as_sym()?, value: c.car() })
    })
}

/// Whether `x` has any attribute (`ATTRIB(x) != R_NilValue`).
#[inline]
pub fn has_attrib(x: Ref<'_>) -> bool {
    x.attrib().is_some_and(|a| a.sexptype() != NILSXP)
}

/// The attribute named `name` (`getAttrib0` for an ordinary name).
pub fn get<'g>(x: Ref<'g>, name: &[u8]) -> Option<Attr<'g>> {
    attrs(x).find(|a| a.tag.name_bytes() == name)
}

/// The value of the attribute named `name`.
#[inline]
pub fn get_value<'g>(x: Ref<'g>, name: &[u8]) -> Option<Ref<'g>> {
    get(x, name).map(|a| a.value)
}

/// Read-only fast path of `R_getS4DataSlot(obj, ty)` for `OBJSXP` when `ty != OBJSXP`:
/// checks `.Data` then `.xData` and returns the slot if its type matches `ty` (or `ty == ANYSXP`).
// R: attrib.c:R_getS4DataSlot
pub fn get_s4_data_slot_readonly<'g>(obj: Ref<'g>, ty: u8) -> Option<Ref<'g>> {
    debug_assert_eq!(obj.sexptype(), OBJSXP);
    debug_assert_ne!(ty, OBJSXP);
    let val = get_value(obj, b".Data")
        .filter(|v| v.sexptype() != NILSXP)
        .or_else(|| get_value(obj, b".xData").filter(|v| v.sexptype() != NILSXP))?;
    if ty == ANYSXP || val.sexptype() == ty { Some(val) } else { None }
}

/// `simple_as_environment(arg)` (`envir.c:simple_as_environment`): returns `arg`
/// if it is an `ENVSXP`, or its `.Data`/`.xData` `ENVSXP` slot if it is an S4
/// `OBJSXP`.
// R: envir.c:simple_as_environment
pub fn simple_as_environment<'g>(arg: Ref<'g>) -> Option<Ref<'g>> {
    if arg.sexptype() == ENVSXP {
        Some(arg)
    } else if arg.is_s4() && arg.sexptype() == OBJSXP {
        get_s4_data_slot_readonly(arg, ENVSXP)
    } else {
        None
    }
}

/// Value of a pre-interned attribute symbol `sym` (pointer-compared, O(1) when
/// `x` is in `AttrCache`).
#[inline(always)]
pub fn get_sym<'g>(cx: &'g Cx, x: Ref<'g>, sym: RSym) -> Option<Ref<'g>> {
    if !has_attrib(x) {
        return None;
    }
    let tag: Ref<'g> = cx.sym(sym).into();
    if let Some(hit) = cx.get_attrib_cached(x, tag) {
        return hit;
    }
    attrs(x).find(|a| a.tag.as_ref() == tag).map(|a| a.value)
}

/// GNU R's `isVector`: an atomic vector, a list or an expression vector.
#[inline]
pub fn is_vector(x: Ref<'_>) -> bool {
    matches!(x.sexptype(), LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP | VECSXP | EXPRSXP)
}

/// GNU R's `isArray`: a vector with a `dim` attribute.
pub fn is_array(x: Ref<'_>) -> bool {
    is_vector(x) && get(x, b"dim").is_some()
}

/// GNU R's `isTs`: a vector with a `tsp` attribute.
pub fn is_ts(x: Ref<'_>) -> bool {
    is_vector(x) && get(x, b"tsp").is_some()
}

/// The `dim` attribute's extents (it is always an integer vector).
#[inline(always)]
pub fn dims<'g>(x: Ref<'g>) -> Option<&'g [i32]> {
    // (a `dim` that is one of robigo's sequences is expanded: `dim<-` and
    // `attributes<-` expand their values, and unserialize what it nests)
    get_value(x, b"dim")?.std_or_expanded_ints()
}

/// GNU R's `conformable`: the same `dim`.
// R: util.c:conformable
pub fn conformable(x: Ref<'_>, y: Ref<'_>) -> bool {
    dims(x).unwrap_or(&[]) == dims(y).unwrap_or(&[])
}

/// `getAttrib(x, R_NamesSymbol)` for a vector: a one-dimensional array's
/// names are its `dimnames[[1]]` (when that is not NULL), as GNU R's
/// `getAttrib0` says.
// R: attrib.c:getAttrib0
pub fn names<'g>(x: Ref<'g>) -> Option<Ref<'g>> {
    if let Some(d) = dims(x)
        && d.len() == 1
        && let Some(dn) = get_value(x, b"dimnames")
        && let View::List(l) = dn.view()
        && !l.is_empty()
    {
        let first = l.get(0);
        if first.sexptype() != NILSXP {
            return Some(first);
        }
    }
    get_value(x, b"names")
}

/// The length of an attribute value the way `xlength` reads it (NULL: 0).
pub fn len(x: Option<Ref<'_>>) -> usize {
    x.and_then(|v| v.len()).unwrap_or(0)
}

/// GNU R's `inherits(x, what)` for an S3 class: `x` is an object whose
/// class attribute contains `what`.
pub fn inherits(x: Ref<'_>, what: &[u8]) -> bool {
    x.is_object()
        && get_value(x, b"class")
            .and_then(|c| c.as_vector::<robigo_rtcore::Char<'_>>())
            .is_some_and(|v| v.as_slice().unwrap().iter().any(|c| c.bytes() == what))
}

/// A fresh object's attribute list under construction: GNU R's
/// attribute-setting calls applied in order, then made into new cells
/// ([`Attrs::apply`]). Never shares cells with another object's list (GNU
/// R's `installAttrib` writes cells in place).
#[derive(Default)]
pub struct Attrs<'g> {
    list: Vec<Attr<'g>>,
    object: bool,
    s4: Option<bool>,
}

impl<'g> Attrs<'g> {
    pub fn new() -> Attrs<'g> {
        Attrs { list: Vec::new(), object: false, s4: None }
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty() && !self.object && self.s4.is_none()
    }

    /// `installAttrib`: replace the value of the attribute with this tag in
    /// place, or append it.
    // R: attrib.c:installAttrib
    pub fn install(&mut self, a: Attr<'g>) {
        match self.list.iter_mut().find(|b| b.tag == a.tag) {
            Some(b) => b.value = a.value,
            None => self.list.push(a),
        }
    }

    /// `removeAttrib` for an ordinary name.
    pub fn remove(&mut self, name: &[u8]) {
        self.list.retain(|a| a.tag.name_bytes() != name);
    }

    /// The value installed under `name`.
    pub fn value(&self, name: &[u8]) -> Option<Ref<'g>> {
        self.list.iter().find(|a| a.tag.name_bytes() == name).map(|a| a.value)
    }

    /// `copyMostAttrib(inp, ans)`: every attribute but names, dim and
    /// dimnames; OBJECT is set if `inp`'s is, and the S4 bit becomes
    /// `inp`'s.
    // R: attrib.c:copyMostAttrib
    pub fn copy_most(&mut self, inp: Ref<'g>) {
        for a in attrs(inp) {
            if !matches!(a.tag.name_bytes(), b"names" | b"dim" | b"dimnames") {
                self.install(a);
            }
        }
        self.object |= inp.is_object();
        self.s4 = Some(inp.is_s4());
    }

    /// `DUPLICATE_ATTRIB(to, from)` (a `shallow_duplicate`): every
    /// attribute, OBJECT and the S4 bit.
    pub fn copy_all(&mut self, from: Ref<'g>) {
        for a in attrs(from) {
            self.install(a);
        }
        if has_attrib(from) {
            self.object = from.is_object();
            self.s4 = Some(from.is_s4());
        }
    }

    /// `dimgets(vec, dims)` with a valid `dim` (the caller's checks): drop
    /// dimnames, install dim.
    // R: attrib.c:dimgets
    pub fn set_dim(&mut self, dim: Attr<'g>) {
        self.remove(b"dimnames");
        self.install(dim);
    }

    /// `classgets(vec, klass)` with a character vector or NULL: an empty
    /// class removes the attribute and clears OBJECT, any other sets both.
    // R: attrib.c:classgets
    pub fn set_class(&mut self, tag: Sym<'g>, klass: Option<Ref<'g>>) {
        match klass.filter(|k| k.len().unwrap_or(0) > 0) {
            None => {
                self.remove(b"class");
                self.object = false;
            }
            Some(k) => {
                self.install(Attr { tag, value: k });
                self.object = true;
            }
        }
    }

    /// Set the S4 bit (`asS4(val, TRUE, TRUE)` on a fresh value).
    pub fn set_s4(&mut self) {
        self.s4 = Some(true);
    }

    /// The attribute pairlist [`Attrs::apply`] sets: fresh cells, the
    /// values shared (R_NilValue for none).
    pub fn pairlist(&self, cx: &'g Cx) -> Result<Ref<'g>, NeedGc> {
        let mut head = cx.nil();
        for a in self.list.iter().rev() {
            head = cx.cons_tagged(a.value, head, a.tag)?;
        }
        Ok(head)
    }

    /// Whether [`Attrs::apply`] sets OBJECT.
    pub fn object(&self) -> bool {
        self.object
    }

    /// The S4 bit [`Attrs::apply`] sets, if it sets one.
    pub fn s4(&self) -> Option<bool> {
        self.s4
    }

    /// Make the list (new cells, in order) and set it, OBJECT and the S4 bit
    /// on the fresh vector.
    pub fn apply<T>(&self, cx: &'g Cx, v: &mut FreshVec<'g, T>) -> Result<(), NeedGc> {
        if !self.list.is_empty() {
            v.set_attrib(self.pairlist(cx)?);
        }
        if self.object {
            v.set_object(true);
        }
        if let Some(s4) = self.s4 {
            v.set_s4(s4);
        }
        Ok(())
    }
}

// ---- the attribute readers (attrib.c, objects.c), B2b ------------------------

use crate::coerce::dispatch_or_eval;
use robigo_rtcore::{Args, Char, Dispatched, Encoding, Generic, Out, RResult, Root};

/// GNU R's `getAttrib(x, name)`: a pairlist's or call's names from its
/// tags, compact `c(NA, n)` row names as `1:n`, any other attribute's
/// value. (GNU R also marks the value not mutable: here a value read is
/// counted by the binding that receives it.)
// R: attrib.c:getAttrib, getAttrib0
pub fn get_attrib<'g>(cx: &'g Cx, x: Ref<'g>, name: &[u8]) -> Result<Option<Ref<'g>>, NeedGc> {
    if name == b"names" && matches!(x.sexptype(), LISTSXP | LANGSXP | DOTSXP) {
        let mut tags = Vec::new();
        let mut c = x.as_cons();
        while let Some(cell) = c {
            tags.push(cell.tag().as_sym().map(|s| s.name(cx)));
            c = cell.cdr().as_cons();
        }
        if tags.iter().all(Option::is_none) {
            return Ok(None);
        }
        let mut s = cx.alloc_vector::<Char<'g>>(tags.len())?;
        for (i, t) in tags.iter().enumerate() {
            if let Some(t) = t {
                s.set(i, *t);
            }
        }
        return Ok(Some(s.finish().into()));
    }
    if name == b"names" {
        return Ok(names(x));
    }
    let v = get_value(x, name);
    // (GNU R makes `1:n` a compact sequence, R_compact_intrange: here, in a
    // `&Cx` build, a standard vector of the same elements)
    if name == b"row.names"
        && let Some(s) = v
        && !s.is_altrep()
        && let Some(xs) = s.as_ints()
        && xs.len() == 2
        && xs[0] == i32::MIN
    {
        let n = xs[1].unsigned_abs() as usize;
        return Ok(Some(cx.alloc_with(n, |i| (i + 1) as i32)?.finish().into()));
    }
    Ok(v)
}

/// `attributes(x)`: a named list of the attributes, a pairlist's names
/// first.
// R: attrib.c:do_attributes, R_getAttributes
pub fn do_attributes(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("attributes").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    get_attributes(cx, args.root(0), out)
}

/// `R_getAttributes(x)`'s value: `attributes(x)`. GNU R first checks the
/// C stack for an environment ("in case attributes might lead to a
/// cycle"); the C API's `R_getAttributes` does, `attributes()` does not
/// yet (its row's cost: a second read of `x`'s type). This function does
/// not check the stack itself: that check, for an environment, is the
/// caller's.
// R: attrib.c:R_getAttributes
#[inline(always)]
pub fn get_attributes(cx: &mut Cx, x: Root<'_>, out: Out<'_>) -> RResult<()> {
    cx.build(out, |cx| {
        let xv = x.bind(cx);
        let list_names = if matches!(xv.sexptype(), LISTSXP | NILSXP) { get_attrib(cx, xv, b"names")? } else { None };
        let at: Vec<Attr<'_>> = attrs(xv).collect();
        let n = at.len() + list_names.is_some() as usize;
        if n == 0 {
            return Ok(cx.nil());
        }
        let mut value = cx.alloc_vector::<Ref<'_>>(n)?;
        let mut nm = cx.alloc_vector::<Char<'_>>(n)?;
        let mut k = 0;
        if let Some(l) = list_names {
            value.set(0, l);
            nm.set(0, cx.mk_char(b"names", Encoding::Native)?);
            k = 1;
        }
        for a in &at {
            let v = get_attrib(cx, xv, a.tag.name_bytes())?.unwrap_or(a.value);
            value.set(k, v);
            nm.set(k, a.tag.name(cx));
            k += 1;
        }
        let mut al = Attrs::new();
        al.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
        al.apply(cx, &mut value)?;
        Ok(value.finish().into())
    })
}

/// `attr(x, which, exact = FALSE)`: exact or unique partial matching of
/// the attribute's name; `names` as `getAttrib` reads it.
// R: attrib.c:do_attr
pub fn do_attr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let m = crate::util::match_args(cx, call, &["x", "which", "exact"], args)?;
    let nargs = args.len();
    if !(2..=3).contains(&nargs) {
        return Err(cx.error_call(Some(call), "either 2 or 3 arguments are required"));
    }
    let x = match m.formals[0] {
        Some(i) => args.root(i),
        None => return Err(cx.error_call(Some(call), "'which' must be of mode character")),
    };
    let t = m.formals[1].map(|i| args.get(cx, i));
    let which = match t.and_then(|t| t.as_vector::<Char<'_>>()) {
        None => return Err(cx.error_call(Some(call), "'which' must be of mode character")),
        Some(v) if v.len() != 1 => {
            return Err(cx.error_call(Some(call), "exactly one attribute 'which' must be given"));
        }
        Some(v) => v.get(0),
    };
    let exact = if nargs == 3 {
        let e = m.formals[2].map(|i| args.get(cx, i)).unwrap_or(cx.nil());
        let v = crate::util::as_logical(cx, e);
        v != i32::MIN && v != 0
    } else {
        false
    };
    if which == cx.na_string() {
        out.set(cx, cx.nil());
        return Ok(());
    }
    // Fast path via AttrCache (O(1) exact hit, and O(1) miss when `exact` or
    // when `which.len() >= max_tag_len`, since no attribute can strictly extend `which`).
    {
        let wb = which.bytes();
        let xv = x.bind(cx);
        if wb != b"names"
            && wb != b"row.names"
            && let Some((hit, max_len)) = cx.lookup_attr_exact(xv, wb)
        {
            if let Some(v) = hit {
                out.set(cx, v);
                return Ok(());
            }
            if exact || (wb.len() >= max_len && !b"names".starts_with(wb)) {
                out.set(cx, cx.nil());
                return Ok(());
            }
        }
    }
    #[derive(PartialEq)]
    enum M {
        None,
        Partial,
        Partial2,
        Full,
    }
    // Single-pass scan without heap-allocating `which` or `tag` on the common
    // exact-match / miss paths.
    let mut partial_tag: Option<Vec<u8>> = None;
    let mt = {
        let wb = which.bytes();
        let xv = x.bind(cx);
        let mut mt = M::None;
        for a in attrs(xv) {
            let s = a.tag.name_bytes();
            if s.starts_with(wb) {
                if s.len() == wb.len() {
                    if s != b"names" && s != b"row.names" {
                        out.set(cx, a.value);
                        return Ok(());
                    }
                    mt = M::Full;
                    break;
                } else if mt == M::Partial || mt == M::Partial2 {
                    mt = M::Partial2;
                } else {
                    partial_tag = Some(s.to_vec());
                    mt = M::Partial;
                }
            }
        }
        mt
    };
    if mt == M::Partial2 {
        out.set(cx, cx.nil());
        return Ok(());
    }
    let str = which.bytes().to_vec();
    let (mut tag, mut mt) = (if mt == M::Full { Some(str.clone()) } else { partial_tag }, mt);
    if mt != M::Full && b"names".starts_with(&str) {
        if str.len() == 5 {
            tag = Some(b"names".to_vec());
            mt = M::Full;
        } else if mt == M::None && !exact {
            // the names, read before the warning (attrib.c:1550)
            let t = out.root();
            cx.build(out, |cx| Ok(get_attrib(cx, x.bind(cx), b"names")?.unwrap_or(cx.nil())))?;
            if t.bind(cx) != cx.nil() && cx.warn_partial_match_attr() {
                partial_attr_warning(cx, call, &str, b"names")?;
            }
            return Ok(());
        } else if mt == M::Partial && tag.as_deref() != Some(b"names") && names(x.bind(cx)).is_some() {
            out.set(cx, cx.nil());
            return Ok(());
        }
    }
    if mt == M::None || (exact && mt != M::Full) {
        out.set(cx, cx.nil());
        return Ok(());
    }
    let tag = tag.unwrap();
    if mt == M::Partial && cx.warn_partial_match_attr() {
        partial_attr_warning(cx, call, &str, &tag)?;
    }
    cx.build(out, |cx| Ok(get_attrib(cx, x.bind(cx), &tag)?.unwrap_or(cx.nil())))
}

/// `do_attr`'s partial-match warning: `R_makePartialMatchWarningCondition(
/// call, install(str), tag)`, `install`'s errors first (an empty or too
/// long name, against the context's call, as `error()`).
// R: attrib.c:do_attr (1554, 1581), names.c:installNoTrChar
fn partial_attr_warning(cx: &mut Cx, call: Root<'_>, str: &[u8], tag: &[u8]) -> RResult<()> {
    if let Err(m) = crate::text::check_install_name(str) {
        return Err(cx.error(&m));
    }
    cx.partial_match_warning(Some(call), str, tag)
}

/// `R_data_class(obj, FALSE)`: the class attribute, or the implicit class
/// (`matrix`/`array`, `function`, `numeric`, `name`, a call's head).
// R: attrib.c:R_data_class, lang2str
pub fn data_class<'g>(cx: &'g Cx, obj: Ref<'g>) -> Result<Ref<'g>, NeedGc> {
    if let Some(k) = get_value(obj, b"class").filter(|k| k.len().unwrap_or(0) > 0) {
        return Ok(k);
    }
    let one = |cx: &'g Cx, s: &[u8]| -> Result<Ref<'g>, NeedGc> {
        let mut v = cx.alloc_vector::<Char<'g>>(1)?;
        v.set(0, cx.mk_char(s, Encoding::Native)?);
        Ok(v.finish().into())
    };
    let nd = len(get_value(obj, b"dim"));
    if nd > 0 {
        if nd == 2 {
            let mut v = cx.alloc_vector::<Char<'g>>(2)?;
            v.set(0, cx.mk_char(b"matrix", Encoding::Native)?);
            v.set(1, cx.mk_char(b"array", Encoding::Native)?);
            return Ok(v.finish().into());
        }
        return one(cx, b"array");
    }
    match obj.sexptype() {
        CLOSXP | SPECIALSXP | BUILTINSXP => one(cx, b"function"),
        REALSXP => one(cx, b"numeric"),
        SYMSXP => one(cx, b"name"),
        LANGSXP => {
            let head = obj.as_cons().unwrap().car();
            let special = head
                .as_sym()
                .map(|s| s.name_bytes())
                .filter(|n| matches!(*n, b"if" | b"for" | b"while" | b"(" | b"{" | b"=" | b"<-"));
            match special {
                Some(n) => one(cx, n),
                None => one(cx, b"call"),
            }
        }
        OBJSXP => one(cx, if obj.is_s4() { b"S4" } else { b"object" }),
        t => one(cx, crate::util::type2char(t).as_bytes()),
    }
}

/// `class(x)`.
// R: attrib.c:R_do_data_class (PRIMVAL 0)
pub fn do_data_class(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("class").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let x = args.root(0);
    cx.build(out, |cx| data_class(cx, x.bind(cx)))
}

/// `oldClass(x)`: the class attribute.
// R: attrib.c:do_class
pub fn do_oldclass(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("oldClass").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let x = args.get(cx, 0);
    if x.is_s4()
        && let Some(s3) = get_value(x, b".S3Class").filter(|v| v.sexptype() != NILSXP)
    {
        out.set(cx, s3);
        return Ok(());
    }
    let v = get_value(x, b"class").unwrap_or(cx.nil());
    out.set(cx, v);
    Ok(())
}

const DIM: Generic = Generic::builtin("dim");
const DIMNAMES: Generic = Generic::builtin("dimnames");

/// `dim(x)`, `dimnames(x)`: internal generics, then the attribute.
// R: attrib.c:do_dim, do_dimnames
fn dim_or_dimnames(
    cx: &mut Cx,
    row: &'static crate::registry::Builtin,
    g: &'static Generic,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    // (the row's name is the attribute's: `dim`, `dimnames`)
    let name = row.name;
    row.check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let Dispatched::Default(out) = dispatch_or_eval(cx, g, call, args, env, out)? else { return Ok(()) };
    let v = get_value(args.get(cx, 0), name.as_bytes()).unwrap_or(cx.nil());
    out.set(cx, v);
    Ok(())
}

pub fn do_dim(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    dim_or_dimnames(cx, crate::row!("dim"), &DIM, call, args, env, out)
}

pub fn do_dimnames(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    dim_or_dimnames(cx, crate::row!("dimnames"), &DIMNAMES, call, args, env, out)
}

/// `.Internal(shortRowNames(x, type))`: the row.names attribute as stored
/// (type 0), or the number of rows it says, negative for automatic compact
/// row names (1), its absolute value (2).
// R: attrib.c:do_shortRowNames
pub fn do_short_row_names(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("shortRowNames", true).check_arity(cx, call, args)?;
    let ty = crate::coerce::vector::as_integer_warn(cx, args.root(1))?;
    if !(0..=2).contains(&ty) {
        return Err(cx.error("invalid 'type' argument"));
    }
    cx.scope(|cx, sc| {
        let s = get_value(args.get(cx, 0), b"row.names").map(|r| sc.root(cx, r));
        if ty == 0 {
            out.set(cx, s.map_or(cx.nil(), |r| r.bind(cx)));
            return Ok(());
        }
        let n = match s {
            None => 0,
            // INTEGER(s)[0] only for an integer vector of length 2: one of
            // robigo's sequences there expands (row names from C's setAttrib
            // are kept as they are); the rest is LENGTH(s)
            Some(r) if r.bind(cx).sexptype() == INTSXP && r.bind(cx).len() == Some(2) => {
                cx.materialize(r)?;
                let v = r.bind(cx).as_ints().expect("robigo: an expanded integer vector");
                if v[0] == i32::MIN { v[1] } else { 2 }
            }
            Some(r) => crate::coerce::xlength(r.bind(cx)) as i32,
        };
        let n = if ty == 1 { n } else { n.wrapping_abs() };
        cx.build_scalar(out, n)
    })
}

/// `.Internal(copyDFattr(in, out))`: `out` takes a shallow copy of `in`'s
/// attributes and its OBJECT and S4 bits, in place (GNU R's comment: "is
/// allowed to change 'out' (!!)").
// R: attrib.c:do_copyDFattr
pub fn do_copy_df_attr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("copyDFattr", true).check_arity(cx, call, args)?;
    let (inp, x) = (args.root(0), args.root(1));
    let xv = x.bind(cx);
    // (GNU R would write the attributes of R_NilValue, a symbol or a
    // primitive: shared constants here)
    if matches!(xv.sexptype(), NILSXP | SYMSXP | BUILTINSXP | SPECIALSXP | CHARSXP) {
        let what = format!("copyDFattr() into a '{}'", crate::util::type_to_char(xv));
        return Err(crate::util::not_yet(cx, Some(call), &what));
    }
    cx.scope(|cx, s| {
        let a = s.root(cx, inp.bind(cx).attrib().unwrap_or(cx.nil()));
        let o = s.out(cx);
        let dup = o.root();
        cx.shallow_duplicate(a, o)?;
        cx.set_attrib_list(x, dup);
        let (s4, obj) = (inp.bind(cx).is_s4(), inp.bind(cx).is_object());
        cx.set_s4_bit(x, s4);
        cx.set_object_bit(x, obj);
        out.set(cx, x.bind(cx));
        Ok(())
    })
}

// ---- the names builtins (attrib.c), V1b --------------------------------------

const NAMES: Generic = Generic::builtin("names");

/// `do_names`: `names(x)`: an environment's binding names (unsorted, all),
/// a vector's or pairlist's names (`getAttrib(x, R_NamesSymbol)`, which
/// marks the attribute not mutable), else NULL.
// R: attrib.c:do_names
pub fn do_names(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("names").check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let Dispatched::Default(out) = cx.try_dispatch(&NAMES, call, args, env, out)? else { return Ok(()) };
    let x = args.root(0);
    let t = x.bind(cx).sexptype();
    match t {
        ENVSXP => cx.ls_internal(x, true, out),
        LISTSXP | LANGSXP | DOTSXP | NILSXP => cx.build(out, |cx| {
            let xv = x.bind(cx);
            let mut tags = Vec::new();
            let mut any = false;
            let mut c = xv.as_cons();
            while let Some(cell) = c {
                let tg = cell.tag().as_sym().map(|s| s.name(cx));
                any |= tg.is_some();
                tags.push(tg);
                c = cell.cdr().as_cons();
            }
            if !any {
                return Ok(cx.nil());
            }
            let mut v = cx.alloc_vector::<robigo_rtcore::Char<'_>>(tags.len())?;
            for (i, tg) in tags.iter().enumerate() {
                v.set(i, tg.unwrap_or_else(|| cx.blank_string()));
            }
            Ok(v.finish().into())
        }),
        _ if is_vector(x.bind(cx)) || x.bind(cx).is_s4() => {
            if cfg!(feature = "diff-plant") && t == STRSXP && x.bind(cx).len() == Some(3) {
                // PLANT(A4, env): an attribute written on the (shared) argument itself
                cx.scope(|cx, s| -> RResult<()> {
                    let k = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.install(b"a4plant")?.into())))?;
                    let v = s.capture(cx, |cx, o| cx.build_scalar(o, 1i32))?;
                    cx.install_attrib(x, k, v)
                })?;
            }
            cx.scope(|cx, s| {
                let n = names(x.bind(cx)).map(|n| s.root(cx, n));
                match n {
                    Some(r) => {
                        cx.mark_not_mutable(r);
                        out.set(cx, r.bind(cx));
                    }
                    None => out.set(cx, cx.nil()),
                }
            });
            Ok(())
        }
        _ => {
            out.set(cx, cx.nil());
            Ok(())
        }
    }
}
