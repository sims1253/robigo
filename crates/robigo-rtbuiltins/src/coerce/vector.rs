//! coerce.c's `coerceVector` and what it is made of: the element
//! conversions (`LogicalFromString`, `IntegerFromReal`, ...), the
//! `coerceTo*` loops, the list and pairlist coercions, `asLogical`,
//! `asInteger`, `asReal` and `asComplex`, and `CoercionWarning`.
//!
//! A coercion is built under `&Cx` ([`coerce`]); the warnings GNU R gives
//! along the way are recorded in order ([`Warns`]) and signalled after the
//! build ([`Warns::signal`]), where GNU R calls `warning()` (reported
//! against the context's call).
//!
//! GNU R makes an integer or double vector without attributes into a
//! deferred string ALTREP (`R_deferred_coerceToString`); robigo has no
//! robigo ALTREP classes yet (docs/g3.md §8), so the strings are made at
//! once: the same values, only `.Internal(inspect())` tells.
use crate::attrib::{self, Attr, Attrs};
use crate::coerce::{
    complex_string_scipen, decimal_mark_warns_for_elem, int_string, lgl_string, raw_string, real_string_scipen,
};
use crate::util::{is_vector_atomic, type_to_char, type2char};
use robigo_rtcore::RSym;
use robigo_rtcore::types::*;
use robigo_rtcore::{
    Built, Char, Cx, Diag, Encoding, FreshVec, LARGE, Lgl, ListKind, NeedGc, Out, RResult, Rcomplex, Ref, Root, Sym,
    Vector, View,
};
use robigo_text::Locale;
use robigo_text::strtod::{is_blank_string, r_strtod};

pub const NA_INTEGER: i32 = i32::MIN;
pub const NA_LOGICAL: i32 = i32::MIN;
pub const NA_REAL: f64 = robigo_text::NA_REAL;

pub const WARN_NA: u8 = 1;
pub const WARN_INT_NA: u8 = 2;
pub const WARN_IMAG: u8 = 4;
pub const WARN_RAW: u8 = 8;

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Warns(Vec<Warn>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Warn {
    Bits(u8),
    Message(String),
}

impl Warns {
    pub fn new() -> Warns {
        Warns(Vec::new())
    }

    pub fn push_message(&mut self, msg: String) {
        self.0.push(Warn::Message(msg));
    }

    pub fn push(&mut self, warn: u8) {
        if warn != 0 {
            self.0.push(Warn::Bits(warn));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn extend(&mut self, other: Warns) {
        self.0.extend(other.0);
    }

    pub fn signal(&self, cx: &mut Cx) -> RResult<()> {
        for w in &self.0 {
            match w {
                &Warn::Bits(b) => coercion_warning(cx, b)?,
                Warn::Message(m) => cx.warning(m)?,
            }
        }
        Ok(())
    }

    pub fn take_messages(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        for w in self.0.drain(..) {
            match w {
                Warn::Bits(b) => push_coercion_warnings(b, &mut out),
                Warn::Message(m) => out.push(m),
            }
        }
        out
    }
}

fn push_coercion_warnings(warn: u8, out: &mut Vec<String>) {
    if warn & WARN_NA != 0 {
        out.push("NAs introduced by coercion".into());
    }
    if warn & WARN_INT_NA != 0 {
        out.push("NAs introduced by coercion to integer range".into());
    }
    if warn & WARN_IMAG != 0 {
        out.push("imaginary parts discarded in coercion".into());
    }
    if warn & WARN_RAW != 0 {
        out.push("out-of-range values treated as 0 in coercion to raw".into());
    }
}

// R: coerce.c:CoercionWarning
#[inline]
pub fn coercion_warning(cx: &mut Cx, warn: u8) -> RResult<()> {
    if warn == 0 {
        return Ok(());
    }
    coercion_warning_slow(cx, warn)
}

#[cold]
#[inline(never)]
fn coercion_warning_slow(cx: &mut Cx, warn: u8) -> RResult<()> {
    if warn & WARN_NA != 0 {
        cx.warning("NAs introduced by coercion")?;
    }
    if warn & WARN_INT_NA != 0 {
        cx.warning("NAs introduced by coercion to integer range")?;
    }
    if warn & WARN_IMAG != 0 {
        cx.warning("imaginary parts discarded in coercion")?;
    }
    if warn & WARN_RAW != 0 {
        cx.warning("out-of-range values treated as 0 in coercion to raw")?;
    }
    Ok(())
}

// ---- element conversions ---------------------------------------------------

// R: coerce.c:LogicalFromInteger
#[inline]
pub fn logical_from_integer(x: i32) -> i32 {
    if x == NA_INTEGER { NA_LOGICAL } else { (x != 0) as i32 }
}

// R: coerce.c:LogicalFromReal
#[inline]
pub fn logical_from_real(x: f64) -> i32 {
    if x.is_nan() { NA_LOGICAL } else { (x != 0.0) as i32 }
}

// R: coerce.c:LogicalFromComplex
#[inline]
pub fn logical_from_complex(x: Rcomplex) -> i32 {
    if x.r.is_nan() || x.i.is_nan() { NA_LOGICAL } else { (x.r != 0.0 || x.i != 0.0) as i32 }
}

// R: coerce.c:LogicalFromString, util.c:StringTrue, util.c:StringFalse
pub fn logical_from_string(s: Option<&[u8]>) -> i32 {
    match s {
        Some(b"T" | b"True" | b"TRUE" | b"true") => 1,
        Some(b"F" | b"False" | b"FALSE" | b"false") => 0,
        _ => NA_LOGICAL,
    }
}

// R: coerce.c:IntegerFromLogical
#[inline]
pub fn integer_from_logical(x: i32) -> i32 {
    x
}

// R: coerce.c:IntegerFromReal
#[inline]
pub fn integer_from_real(x: f64, warn: &mut u8) -> i32 {
    if x.is_nan() {
        NA_INTEGER
    } else if x >= i32::MAX as f64 + 1.0 || x <= i32::MIN as f64 {
        *warn |= WARN_INT_NA;
        NA_INTEGER
    } else {
        x as i32
    }
}

// R: coerce.c:IntegerFromComplex
#[inline]
pub fn integer_from_complex(x: Rcomplex, warn: &mut u8) -> i32 {
    if x.r.is_nan() || x.i.is_nan() {
        return NA_INTEGER;
    }
    if x.r > i32::MAX as f64 + 1.0 || x.r <= i32::MIN as f64 {
        *warn |= WARN_INT_NA;
        return NA_INTEGER;
    }
    if x.i != 0.0 {
        *warn |= WARN_IMAG;
    }
    // (int) x.r: 2^31 itself gets here (`x.r > INT_MAX+1.` lets it
    // through), outside int's range, where GNU R's x86-64 build gives
    // INT_MIN (cvttsd2si), which is NA_INTEGER
    if x.r >= i32::MAX as f64 + 1.0 { NA_INTEGER } else { x.r as i32 }
}

// R: coerce.c:IntegerFromString
pub fn integer_from_string(s: Option<&[u8]>, loc: Locale, warn: &mut u8) -> Result<i32, Vec<u8>> {
    if let Some(s) = s
        && !is_blank_string(s, loc)?
    {
        let (x, used) = r_strtod(s);
        if is_blank_string(&s[used..], loc)? {
            if x >= i32::MAX as f64 + 1.0 || x <= i32::MIN as f64 {
                *warn |= WARN_INT_NA;
                return Ok(NA_INTEGER);
            }
            // C's (int) of a NaN ("NaN" parses) is INT_MIN, NA_INTEGER
            // (Rust's cast would give 0)
            if x.is_nan() {
                return Ok(NA_INTEGER);
            }
            return Ok(x as i32);
        }
        *warn |= WARN_NA;
    }
    Ok(NA_INTEGER)
}

// R: coerce.c:RealFromLogical, RealFromInteger
#[inline]
pub fn real_from_integer(x: i32) -> f64 {
    if x == NA_INTEGER { NA_REAL } else { x as f64 }
}

// R: coerce.c:RealFromComplex
#[inline]
pub fn real_from_complex(x: Rcomplex, warn: &mut u8) -> f64 {
    if x.r.is_nan() || x.i.is_nan() {
        return NA_REAL;
    }
    if x.i != 0.0 {
        *warn |= WARN_IMAG;
    }
    x.r
}

// R: coerce.c:RealFromString
pub fn real_from_string(s: Option<&[u8]>, loc: Locale, warn: &mut u8) -> Result<f64, Vec<u8>> {
    if let Some(s) = s
        && !is_blank_string(s, loc)?
    {
        let (x, used) = r_strtod(s);
        if is_blank_string(&s[used..], loc)? {
            return Ok(x);
        }
        *warn |= WARN_NA;
    }
    Ok(NA_REAL)
}

/// `ComplexFromLogical`, `ComplexFromInteger` (no `NA_TO_COMPLEX_NA` in
/// 4.6.2: NA is `NA_REAL + 0i`).
// R: coerce.c:ComplexFromInteger
#[inline]
pub fn complex_from_integer(x: i32) -> Rcomplex {
    Rcomplex { r: real_from_integer(x), i: 0.0 }
}

// R: coerce.c:ComplexFromReal
#[inline]
pub fn complex_from_real(x: f64) -> Rcomplex {
    Rcomplex { r: x, i: 0.0 }
}

// R: coerce.c:ComplexFromString
pub fn complex_from_string(s: Option<&[u8]>, loc: Locale, warn: &mut u8) -> Result<Rcomplex, Vec<u8>> {
    let mut z = Rcomplex { r: NA_REAL, i: NA_REAL };
    let Some(s) = s else { return Ok(z) };
    if is_blank_string(s, loc)? {
        return Ok(z);
    }
    let (xr, used) = r_strtod(s);
    let rest = &s[used..];
    if is_blank_string(rest, loc)? {
        z = Rcomplex { r: xr, i: 0.0 };
    } else if rest.first() == Some(&b'i') && is_blank_string(&rest[1..], loc)? {
        z = Rcomplex { r: 0.0, i: xr };
    } else if matches!(rest.first(), Some(b'+' | b'-')) {
        let (xi, used2) = r_strtod(rest);
        let rest2 = &rest[used2..];
        if rest2.first() == Some(&b'i') && is_blank_string(&rest2[1..], loc)? {
            z = Rcomplex { r: xr, i: xi };
        } else {
            *warn |= WARN_NA;
        }
    } else {
        *warn |= WARN_NA;
    }
    Ok(z)
}

#[inline]
fn cx_locale(cx: &Cx) -> Locale {
    if cx.locale().utf8 { Locale::Utf8 } else { Locale::C }
}

#[inline]
fn str_of<'g>(c: Char<'g>, na: Char<'g>) -> Option<&'g [u8]> {
    (c != na).then(|| c.bytes())
}

// R: coerce.c:asLogical2
pub fn as_logical(cx: &Cx, x: Ref<'_>) -> i32 {
    crate::util::as_logical(cx, x)
}

// R: coerce.c:asInteger
#[inline]
pub fn as_integer(cx: &Cx, x: Ref<'_>) -> Result<(i32, u8), Vec<u8>> {
    let mut w = 0;
    if x.sexptype() == CHARSXP {
        let c = x.as_char().unwrap();
        return Ok((integer_from_string(str_of(c, cx.na_string()), cx_locale(cx), &mut w)?, w));
    }
    if !is_vector_atomic(x) || x.len().unwrap_or(0) < 1 || x.needs_rooted_altrep() {
        return Ok((NA_INTEGER, 0));
    }
    let v = match x.view() {
        View::Raw(v) => v.get(0) as i32,
        View::Lgl(v) => integer_from_logical(v.get(0).0),
        View::Int(v) => v.get(0),
        View::Real(v) => integer_from_real(v.get(0), &mut w),
        View::Cplx(v) => integer_from_complex(v.get(0), &mut w),
        View::Str(v) => integer_from_string(str_of(v.get(0), cx.na_string()), cx_locale(cx), &mut w)?,
        _ => NA_INTEGER,
    };
    Ok((v, w))
}

// R: coerce.c:asReal
#[inline]
pub fn as_real(cx: &Cx, x: Ref<'_>) -> Result<(f64, u8), Vec<u8>> {
    let mut w = 0;
    if x.sexptype() == CHARSXP {
        let c = x.as_char().unwrap();
        return Ok((real_from_string(str_of(c, cx.na_string()), cx_locale(cx), &mut w)?, w));
    }
    if !is_vector_atomic(x) || x.len().unwrap_or(0) < 1 || x.needs_rooted_altrep() {
        return Ok((NA_REAL, 0));
    }
    let v = match x.view() {
        View::Lgl(v) => real_from_integer(v.get(0).0),
        View::Int(v) => real_from_integer(v.get(0)),
        View::Real(v) => v.get(0),
        View::Cplx(v) => real_from_complex(v.get(0), &mut w),
        View::Str(v) => real_from_string(str_of(v.get(0), cx.na_string()), cx_locale(cx), &mut w)?,
        // UNIMPLEMENTED_TYPE("asReal", x) in GNU R; the callers here
        // never pass a raw vector (`asReal` of raw is an error there)
        _ => NA_REAL,
    };
    Ok((v, w))
}

// R: coerce.c:asComplex
#[inline]
pub fn as_complex(cx: &Cx, x: Ref<'_>) -> Result<(Rcomplex, u8), Vec<u8>> {
    let mut w = 0;
    let na = Rcomplex { r: NA_REAL, i: NA_REAL };
    if x.sexptype() == CHARSXP {
        let c = x.as_char().unwrap();
        return Ok((complex_from_string(str_of(c, cx.na_string()), cx_locale(cx), &mut w)?, w));
    }
    if !is_vector_atomic(x) || x.len().unwrap_or(0) < 1 || x.needs_rooted_altrep() {
        return Ok((na, 0));
    }
    let v = match x.view() {
        View::Lgl(v) => complex_from_integer(v.get(0).0),
        View::Int(v) => complex_from_integer(v.get(0)),
        View::Real(v) => complex_from_real(v.get(0)),
        View::Cplx(v) => v.get(0),
        View::Str(v) => complex_from_string(str_of(v.get(0), cx.na_string()), cx_locale(cx), &mut w)?,
        _ => na,
    };
    Ok((v, w))
}

#[inline]
pub fn as_integer_warn(cx: &mut Cx, x: Root<'_>) -> RResult<i32> {
    let (v, w) = as_integer(cx, x.bind(cx)).map_err(|m| cx.error_bytes(&m))?;
    coercion_warning(cx, w)?;
    Ok(v)
}

#[inline]
pub fn as_real_warn(cx: &mut Cx, x: Root<'_>) -> RResult<f64> {
    let (v, w) = as_real(cx, x.bind(cx)).map_err(|m| cx.error_bytes(&m))?;
    coercion_warning(cx, w)?;
    Ok(v)
}

// ---- strings from elements -------------------------------------------------

pub(crate) fn string_elt<'g>(cx: &'g Cx, v: Ref<'g>, i: usize, buf: &mut Vec<u8>) -> Result<Char<'g>, NeedGc> {
    buf.clear();
    let ok = match v.view() {
        View::Lgl(x) => match lgl_string(x.get(i).0) {
            Some(s) => {
                buf.extend_from_slice(s);
                true
            }
            None => false,
        },
        View::Int(x) => int_string(buf, x.get(i)),
        View::Real(x) => real_string_scipen(buf, x.get(i), &cx.out_dec(), cx.scipen()),
        View::Cplx(x) => complex_string_scipen(buf, x.get(i), &cx.out_dec(), cx.scipen()),
        View::Raw(x) => {
            raw_string(buf, x.get(i));
            true
        }
        View::Str(x) => return Ok(x.get(i)),
        _ => unreachable!("robigo: an atomic vector"),
    };
    if ok { cx.mk_char(buf, Encoding::Native) } else { Ok(cx.na_string()) }
}

// ---- the coercion ----------------------------------------------------------

pub type Coerced<'g> = Built<'g, 'static, Warns>;

fn fail<'g>(msg: String) -> Result<Coerced<'g>, NeedGc> {
    Ok(Built::fail(Diag::error(msg)))
}

fn done<'g>(r: impl Into<Ref<'g>>, w: Warns) -> Result<Coerced<'g>, NeedGc> {
    Ok(Built::done(r).with(w))
}

fn coerce_error(v: Ref<'_>, ty: u8) -> String {
    format!("cannot coerce type '{}' to vector of type '{}'", type_to_char(v), type2char(ty))
}

/// allocVector's `intCHARSXP` (memory.c), a type it allocates although no
/// object has it.
const INTCHARSXP: u8 = 73;

/// The error of `coercePairList`'s and `coerceVectorList`'s vectorizable
/// branch (`fun`) for a target other than the atomic types it fills, or None
/// for those. GNU R allocates `allocVector(type, n)` first, so:
/// - a type it cannot allocate gets its "invalid type/length" error (an
///   unnamed code's name is type2char's "unknown type #N");
/// - CHARSXP gets its defunct error;
/// - a type it allocates but the switch does not fill (a call, NULL,
///   intCHARSXP) gets UNIMPLEMENTED_TYPE.
// R: coerce.c:coercePairList, coerce.c:coerceVectorList, memory.c:allocVector3
fn vectorizable_refusal(ty: u8, n: usize, fun: &str, v: Ref<'_>) -> Option<String> {
    Some(match ty {
        LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP => return None,
        CHARSXP => "use of allocVector(CHARSXP ...) is defunct\n".into(),
        LANGSXP | NILSXP | INTCHARSXP => unimplemented_type(fun, v),
        _ => format!("invalid type/length ({}/{n}) in vector allocation", type2char(ty)),
    })
}

/// Whether [`coerce`]`(v, ty)` ends in an error that names `ty` through
/// `type2char`, as GNU R's does for a target no type names: the C API's
/// `coerceVector` then gives type2char's warning before it. It follows
/// [`coerce`]'s dispatch, and is false where that returns or errors before
/// naming the target:
/// - a source of that type;
/// - a package ALTREP vector or an S4 object, which robigo-rt does not
///   coerce yet;
/// - an environment ("environments cannot be coerced to other types");
/// - a vectorizable pairlist or list to a type allocVector accepts but
///   coercePairList/coerceVectorList does not fill: UNIMPLEMENTED_TYPE.
///
/// (compact ALTREP coerces only to types with a name.)
// R: coerce.c:coerceVector, coerce.c:coercePairList, memory.c:allocVector3
pub fn error_names_target(v: Ref<'_>, ty: u8) -> bool {
    let t = v.sexptype();
    if t == ty || v.needs_rooted_altrep() || (v.is_s4() && t == OBJSXP) || t == ENVSXP {
        return false;
    }
    if matches!(ty, LANGSXP | NILSXP | INTCHARSXP) {
        let mut items = Vec::new();
        if matches!(t, NILSXP | LISTSXP) {
            let mut c = v.as_cons();
            while let Some(cell) = c {
                items.push(cell.car());
                c = cell.cdr().as_cons();
            }
        } else if t == VECSXP {
            let l = v.as_vector::<Ref<'_>>().unwrap();
            items.extend((0..l.len()).map(|i| l.get(i)));
        } else {
            return true;
        }
        return !vectorizable(&items);
    }
    true
}

/// `coerceVector(v, type)` under `&Cx`: the result (`v` itself when it has
/// the type) with its warnings, or the error GNU R raises. `keep_attrs`
/// false skips the `SHALLOW_DUPLICATE_ATTRIB` of the atomic conversions,
/// for a caller that clears them after (`CLEAR_ATTRIB`).
// R: coerce.c:coerceVector
pub fn coerce<'g>(cx: &'g Cx, v: Ref<'g>, ty: u8, keep_attrs: bool) -> Result<Coerced<'g>, NeedGc> {
    let t = v.sexptype();
    if t == ty {
        return done(v, Warns::new());
    }
    if v.needs_rooted_altrep() {
        return fail("robigo: coercing a package ALTREP vector (ALTREP_COERCE) is not implemented yet".into());
    }
    if v.is_altrep()
        && let Some(r) = cx.coerce_compact(v, ty)?
    {
        return done(r, Warns::new());
    }
    if v.is_s4() && t == OBJSXP {
        // R: coerce.c:coerceVector — R_getS4DataSlot(v, ANYSXP)
        let data = crate::attrib::get_s4_data_slot_readonly(v, ANYSXP);
        return match data {
            Some(d) => coerce(cx, d, ty, keep_attrs),
            None => fail("no method for coercing this S4 class to a vector".into()),
        };
    }
    match t {
        SYMSXP => coerce_symbol(cx, v, ty),
        NILSXP | LISTSXP if ty == LISTSXP => done(v, Warns::new()),
        NILSXP | LISTSXP => coerce_pairlist(cx, v, ty),
        LANGSXP if ty != STRSXP => coerce_pairlist(cx, v, ty),
        LANGSXP => {
            // the first element of a call to a symbol is its name, not
            // backquoted
            let mut items = Vec::new();
            let mut c = v.as_cons();
            let mut first = true;
            while let Some(cell) = c {
                items.push((cell.car(), first && cell.car().sexptype() == SYMSXP));
                first = false;
                c = cell.cdr().as_cons();
            }
            let mut ans = cx.alloc_vector::<Char<'g>>(items.len())?;
            for (i, &(e, op)) in items.iter().enumerate() {
                let s = if op {
                    e.as_sym().unwrap().name(cx)
                } else {
                    match deparsed_or_string(cx, e, 0)? {
                        Ok(s) => s,
                        Err(m) => return fail(m),
                    }
                };
                ans.set(i, s);
            }
            done(ans.finish(), Warns::new())
        }
        VECSXP | EXPRSXP => coerce_vector_list(cx, v, ty),
        ENVSXP => fail("environments cannot be coerced to other types".into()),
        LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP => match ty {
            SYMSXP => coerce_to_symbol(cx, v),
            LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP | STRSXP => {
                let mut a = Attrs::new();
                if keep_attrs {
                    a.copy_all(v);
                }
                match atomic(cx, v, ty, &a)? {
                    Ok((r, w)) => done(r, w),
                    Err(m) => Ok(Built::fail(Diag::error_bytes(m))),
                }
            }
            EXPRSXP | VECSXP => done(atomic_to_list(cx, v, ty)?, Warns::new()),
            LISTSXP => atomic_to_pairlist(cx, v),
            _ => fail(coerce_error(v, ty)),
        },
        _ => fail(coerce_error(v, ty)),
    }
}

// R: coerce.c:asCharacterFactor
pub fn as_character_factor<'g>(cx: &'g Cx, x: Ref<'g>) -> Result<Result<Ref<'g>, String>, NeedGc> {
    if !crate::attrib::inherits(x, b"factor") {
        return Ok(Err("attempting to coerce non-factor".into()));
    }
    let labels = crate::attrib::get_value(x, b"levels");
    let Some(labels) = labels.and_then(|l| l.as_vector::<Char<'g>>()) else {
        return Ok(Err("malformed factor".into()));
    };
    // INTEGER_ELT: a logical vector's codes too (GNU R reads any other
    // type's bytes as integers, unchecked)
    let codes: Vec<i32> = match x.view() {
        // (by element: one of robigo's sequences stays as it is, as GNU R's
        // INTEGER_ELT leaves it)
        View::Int(v) => v.elements().into_owned(),
        View::Lgl(v) => (0..v.len()).map(|i| v.get(i).0).collect(),
        _ if crate::coerce::xlength(x) == 0 => Vec::new(),
        _ => {
            let msg = format!("robigo: the labels of a factor of type '{}' are not implemented yet", type_to_char(x));
            return Ok(Err(msg));
        }
    };
    let nl = labels.len();
    let mut ans = cx.alloc_vector::<Char<'g>>(codes.len())?;
    for (i, &c) in codes.iter().enumerate() {
        if c == NA_INTEGER {
            ans.set(i, cx.na_string());
        } else if c >= 1 && c as usize <= nl {
            ans.set(i, labels.get(c as usize - 1));
        } else {
            return Ok(Err("malformed factor".into()));
        }
    }
    Ok(Ok(ans.finish().into()))
}

pub fn coerce_vector(cx: &mut Cx, v: Root<'_>, ty: u8, out: Out<'_>) -> RResult<()> {
    coerce_vector_with(cx, v, ty, true, out)
}

/// GNU R's `coerceVector(v, ty)` with lazy `DeferredString` creation for bare
/// `INTSXP`/`REALSXP` -> `STRSXP` coercions (`coerce.c:1295-1301`).
/// Used by user-facing coercion entry points (`as.character`, `as.vector`,
/// `storage.mode<-`, `Rf_coerceVector`).
/// Internal Rust callers that immediately read `View::Str` / `as_vector::<Char>`
/// use [`coerce_vector`] / [`coerce_vector_with`] instead.
///
/// `keep_attrs` only applies to the eager fallback: the lazy branch is taken
/// only for attribute-free inputs, so it always produces an attribute-free
/// `STRSXP` regardless of `keep_attrs`.
// R: coerce.c:coerceVector
pub fn coerce_vector_lazy(cx: &mut Cx, v: Root<'_>, ty: u8, keep_attrs: bool, out: Out<'_>) -> RResult<()> {
    let r = v.bind(cx);
    let t = r.sexptype();
    if ty == STRSXP && matches!(t, INTSXP | REALSXP) && !attrib::has_attrib(r) && !r.needs_rooted_altrep() {
        return cx.new_deferred_string(v, out);
    }
    coerce_vector_with(cx, v, ty, keep_attrs, out)
}

pub fn coerce_vector_with(cx: &mut Cx, v: Root<'_>, ty: u8, keep_attrs: bool, out: Out<'_>) -> RResult<()> {
    let r = v.bind(cx);
    let t = r.sexptype();
    // the same type: `v` itself, no warnings (as `coerce` returns it)
    if t == ty {
        out.set(cx, r);
        return Ok(());
    }
    let res = out.root();
    if r.needs_rooted_altrep() {
        return coerce_package_altrep(cx, v, ty, keep_attrs, out);
    }
    let traced = r.rtrace();
    // R: coerce.c:461, 514, 567, 620, 674, 752, 811, 860, 1074
    // Only these exact source/target pairs report and propagate RTRACE in GNU R.
    let should_trace = traced
        && ((is_vector_atomic(r)
            && matches!(ty, LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP | STRSXP | VECSXP | EXPRSXP))
            || (t == EXPRSXP && ty == VECSXP)
            || (t == VECSXP && ty == EXPRSXP)
            || (matches!(t, VECSXP | EXPRSXP) && ty == STRSXP));
    let mut deferred_warns: Option<Warns> = None;
    if !r.needs_rooted_altrep() && !(r.is_s4() && t == OBJSXP) {
        if ty == REALSXP
            && r.own_class() == Some(robigo_rtcore::altrep::own::OwnClass::CompactIntseq)
            && !attrib::has_attrib(r)
        {
            cx.coerce_compact_to_real(v, out)?;
        } else if ty == STRSXP && to_strings_fills(r) {
            atomic_to_strings(cx, v, keep_attrs, out)?;
        } else if ty == STRSXP && matches!(t, VECSXP | EXPRSXP | LISTSXP | LANGSXP) {
            list_or_pairlist_to_strings_fill(cx, v, keep_attrs, out)?;
        } else if matches!(ty, VECSXP | EXPRSXP) && is_vector_atomic(r) {
            atomic_to_list_fill(cx, v, ty, out)?;
        } else if ty == LISTSXP && is_vector_atomic(r) {
            atomic_to_pairlist_fill(cx, v, out)?;
        } else if ty == LISTSXP && matches!(t, VECSXP | EXPRSXP) {
            cx.scope(|cx, s| {
                let res = s.capture(cx, |cx, o| vector_to_pair_list_fill(cx, v, o))?;
                if res.bind(cx).sexptype() != NILSXP {
                    let tags_vals: Vec<_> = attrib::attrs(v.bind(cx))
                        .filter(|a| !matches!(a.tag.name_bytes(), b"names" | b"dim" | b"dimnames"))
                        .map(|a| (s.root(cx, a.tag.as_ref()), s.root(cx, a.value)))
                        .collect();
                    for (tag, val) in tags_vals {
                        cx.install_attrib(res, tag, val)?;
                    }
                }
                out.set(cx, res.bind(cx));
                Ok(())
            })?;
        } else {
            deferred_warns = Some(cx.build_with(out, |cx| coerce(cx, v.bind(cx), ty, keep_attrs))?);
        }
    } else {
        deferred_warns = Some(cx.build_with(out, |cx| coerce(cx, v.bind(cx), ty, keep_attrs))?);
    }
    // Report and propagate RTRACE before warning handlers run (matching coerce.c).
    if should_trace {
        let src = v.bind(cx);
        let dst = res.bind(cx);
        if src != dst {
            cx.memtrace_report_refs(src, dst);
            cx.set_rtrace(dst, true);
        }
    }
    if let Some(w) = deferred_warns {
        w.signal(cx)?;
    }
    Ok(())
}

/// Coerce a package ALTREP vector: try `ALTREP_COERCE(v, ty)` first (copying
/// attributes shallowly on success, matching `coerce.c:1182-1190`); if NULL,
/// materialize into a temporary standard vector via `Elt` and coerce that.
// R: coerce.c:coerceVector (ALTREP_COERCE)
#[cold]
#[inline(never)]
fn coerce_package_altrep(cx: &mut Cx, v: Root<'_>, ty: u8, keep_attrs: bool, out: Out<'_>) -> RResult<()> {
    cx.scope(|cx, s| {
        let co = s.out(cx);
        let ans = co.root();
        if cx.altrep_coerce(v, ty, co)? {
            if keep_attrs {
                let (has_attr, is_obj, is_s4) = {
                    let vv = v.bind(cx);
                    (vv.attrib().is_some_and(|a| a.sexptype() != NILSXP), vv.is_object(), vv.is_s4())
                };
                if has_attr {
                    let attr = s.root(cx, v.bind(cx).attrib().unwrap());
                    let dup = s.capture(cx, |cx, o| cx.shallow_duplicate(attr, o))?;
                    cx.set_attrib_list(ans, dup);
                    cx.set_object_bit(ans, is_obj);
                    cx.set_s4_bit(ans, is_s4);
                }
            }
            out.set(cx, ans.bind(cx));
            return Ok(());
        }
        let tmp = s.capture(cx, |cx, o| cx.altrep_to_std_vec(v, false, o))?;
        if keep_attrs
            && let Some(attr) = v.bind(cx).attrib()
            && attr.sexptype() != NILSXP
        {
            let ar = s.root(cx, attr);
            cx.set_attrib_list(tmp, ar);
        }
        coerce_vector_with(cx, tmp, ty, keep_attrs, out)
    })
}

fn attach_names(cx: &mut Cx, dst: Root<'_>, src: Root<'_>) -> RResult<()> {
    if attrib::names(src.bind(cx)).is_none() {
        return Ok(());
    }
    cx.scope(|cx, s| {
        let al = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let Some(nm) = attrib::names(src.bind(cx)) else {
                    return Ok(cx.nil());
                };
                cx.cons_tagged(nm, cx.nil(), cx.sym(RSym::Names))
            })
        })?;
        if al.bind(cx).sexptype() != NILSXP {
            cx.set_attrib_list(dst, al);
        }
        Ok(())
    })
}

// R: coerce.c:coerceToVectorList, coerceToExpression
pub fn atomic_to_list_fill(cx: &mut Cx, v: Root<'_>, ty: u8, out: Out<'_>) -> RResult<()> {
    let n = v.bind(cx).len().unwrap_or(0);
    let kind = if ty == EXPRSXP { ListKind::Expr } else { ListKind::List };
    let res = out.root();
    cx.fill_list(out, kind, n, |cx, fill| {
        let vv = v.bind(cx);
        for i in fill.start()..n {
            if fill.put(i, scalar_elt(cx, vv, i))? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })?;
    if ty == VECSXP {
        attach_names(cx, res, v)?;
    }
    Ok(())
}

// R: coerce.c:VectorToPairList, attrib.c:namesgets
fn pairlist_tag_elt<'g>(
    cx: &'g Cx,
    names: Option<Vector<'g, Char<'g>>>,
    i: usize,
    skip_na: bool,
) -> Result<Result<(Option<Sym<'g>>, Option<String>), Diag<'static>>, NeedGc> {
    let Some(nm) = names else { return Ok(Ok((None, None))) };
    if i >= nm.len() {
        return Ok(Ok((None, None)));
    }
    let s = nm.get(i);
    if s.bytes().is_empty() || (skip_na && s == cx.na_string()) {
        return Ok(Ok((None, None)));
    }
    let (name, untranslated) = match crate::text::install_tr_name(crate::coerce::text(s), cx.locale()) {
        Ok(r) => r,
        Err(d) => return Ok(Err(d)),
    };
    let sym = cx.install_tr(s, &name)?;
    Ok(Ok((Some(sym), untranslated)))
}

/// `coerceToPairList(v)` of an atomic vector via [`Cx::fill_pairlist`]:
/// front-to-back chain of scalars, tags installed from `names(v)` skipping
/// `""` and `NA_STRING` (`namesgets` semantics), with collections and
/// per-element `installTrChar` warnings served between cells.
// R: coerce.c:coerceToPairList, attrib.c:namesgets
pub fn atomic_to_pairlist_fill(cx: &mut Cx, v: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = v.bind(cx).len().unwrap_or(0);
    cx.fill_pairlist(out, n, |cx, fill| {
        let vv = v.bind(cx);
        let nm = attrib::names(vv).and_then(|nm| nm.as_vector::<Char<'_>>());
        for i in fill.start()..n {
            let e = match scalar_elt(cx, vv, i) {
                Ok(e) => e,
                Err(err) => {
                    fill.put(i, Err(err))?;
                    unreachable!()
                }
            };
            let (tag, warn) = match pairlist_tag_elt(cx, nm, i, true) {
                Ok(Ok(r)) => r,
                Ok(Err(d)) => return Ok(Err(d)),
                Err(err) => {
                    fill.put(i, Err(err))?;
                    unreachable!()
                }
            };
            if fill.put(i, Ok((e, tag, warn)))? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })
}

/// `VectorToPairList(v)` of a list or expression vector via
/// [`Cx::fill_pairlist`]: front-to-back chain of elements, tags installed
/// from `names(v)` skipping `""` only (`VectorToPairList` semantics), with
/// collections and per-element `installTrChar` warnings served between cells.
// R: coerce.c:VectorToPairList
pub fn vector_to_pair_list_fill(cx: &mut Cx, v: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = match v.bind(cx).view() {
        View::List(l) | View::Expr(l) => l.len(),
        _ => 0,
    };
    cx.fill_pairlist(out, n, |cx, fill| {
        let vv = v.bind(cx);
        let list = match vv.view() {
            View::List(l) | View::Expr(l) => l,
            _ => return Ok(Ok(())),
        };
        let nm = attrib::names(vv).and_then(|nm| nm.as_vector::<Char<'_>>());
        for i in fill.start()..n {
            let e = list.get(i);
            let (tag, warn) = match pairlist_tag_elt(cx, nm, i, false) {
                Ok(Ok(r)) => r,
                Ok(Err(d)) => return Ok(Err(d)),
                Err(err) => {
                    fill.put(i, Err(err))?;
                    unreachable!()
                }
            };
            if fill.put(i, Ok((e, tag, warn)))? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })
}

// R: coerce.c:coerceVectorList, coerce.c:coercePairList, coerce.c:coerceVector
pub fn list_or_pairlist_to_strings_fill(cx: &mut Cx, v: Root<'_>, keep_names: bool, out: Out<'_>) -> RResult<()> {
    let (ty, n) = {
        let vv = v.bind(cx);
        let ty = vv.sexptype();
        let n = match vv.view() {
            View::List(l) | View::Expr(l) => l.len(),
            _ => {
                let mut count = 0;
                let mut c = vv.as_cons();
                while let Some(cell) = c {
                    count += 1;
                    c = cell.cdr().as_cons();
                }
                count
            }
        };
        (ty, n)
    };
    let opts = if matches!(ty, VECSXP | EXPRSXP) { 1024 } else { 0 };
    let res = out.root();
    cx.fill_strings(out, n, |cx, fill| {
        let vv = v.bind(cx);
        let start = fill.start();
        if matches!(ty, VECSXP | EXPRSXP) {
            let list = match vv.view() {
                View::List(l) | View::Expr(l) => l,
                _ => unreachable!("robigo: a list"),
            };
            for i in start..n {
                let c = match deparsed_or_string_checked(cx, list.get(i), opts) {
                    Ok(Ok(c)) => c,
                    Ok(Err(m)) => return Ok(Err(Diag::error(m))),
                    Err(err) => {
                        fill.put(i, Err(err))?;
                        unreachable!()
                    }
                };
                if fill.put(i, Ok(c))? {
                    return Ok(Ok(()));
                }
            }
        } else {
            let mut c = vv.as_cons();
            for _ in 0..start {
                c = c.and_then(|cell| cell.cdr().as_cons());
            }
            for i in start..n {
                let cell = c.expect("robigo: pairlist shortened during coercion");
                let e = cell.car();
                let ch = if ty == LANGSXP && i == 0 && e.sexptype() == SYMSXP {
                    e.as_sym().unwrap().name(cx)
                } else {
                    match deparsed_or_string_checked(cx, e, opts) {
                        Ok(Ok(ch)) => ch,
                        Ok(Err(m)) => return Ok(Err(Diag::error(m))),
                        Err(err) => {
                            fill.put(i, Err(err))?;
                            unreachable!()
                        }
                    }
                };
                if fill.put(i, Ok(ch))? {
                    return Ok(Ok(()));
                }
                c = cell.cdr().as_cons();
            }
        }
        Ok(Ok(()))
    })?;
    if keep_names {
        if matches!(ty, VECSXP | EXPRSXP) {
            attach_names(cx, res, v)?;
        } else if ty == LISTSXP {
            cx.scope(|cx, s| {
                let al = s.capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        let mut tags = Vec::new();
                        let mut named = false;
                        let mut c = v.bind(cx).as_cons();
                        while let Some(cell) = c {
                            let t = cell.tag().as_sym().map(|sym| sym.name(cx));
                            named |= t.is_some();
                            tags.push(t);
                            c = cell.cdr().as_cons();
                        }
                        if !named {
                            return Ok(cx.nil());
                        }
                        let mut nm = cx.alloc_vector::<Char<'_>>(tags.len())?;
                        for (i, t) in tags.iter().enumerate() {
                            if let Some(t) = t {
                                nm.set(i, *t);
                            }
                        }
                        cx.cons_tagged(nm.finish().into(), cx.nil(), cx.sym(RSym::Names))
                    })
                })?;
                if al.bind(cx).sexptype() != NILSXP {
                    cx.set_attrib_list(res, al);
                }
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// [`deparsed_or_string`] with H's Rule 1 check before a `LARGE` CHARSXP
/// allocation inside a fill loop.
fn deparsed_or_string_checked<'g>(cx: &'g Cx, e: Ref<'g>, opts: i32) -> Result<Result<Char<'g>, String>, NeedGc> {
    if e.sexptype() == STRSXP && e.len() == Some(1) {
        return Ok(Ok(e.as_vector::<Char<'g>>().unwrap().get(0)));
    }
    match cx.deparse1line(e, opts) {
        Ok(b) => {
            if b.len() >= LARGE && cx.gc_due() {
                return Err(NeedGc::new(CHARSXP, b.len()));
            }
            let enc = if b.is_ascii() { Encoding::Native } else { Encoding::Utf8 };
            Ok(Ok(cx.mk_char(&b, enc)?))
        }
        Err(m) => Ok(Err(m)),
    }
}

/// Whether `coerceVector(v, STRSXP)` of `v` is what [`atomic_to_strings`]
/// makes: a logical, integer, double, complex or raw vector (one of
/// robigo's compact sequences among them: their coercion to strings is the
/// element loop's too), not a package ALTREP, whose coercion is its class's.
pub fn to_strings_fills(v: Ref<'_>) -> bool {
    matches!(v.sexptype(), LGLSXP | INTSXP | REALSXP | CPLXSXP | RAWSXP) && !v.needs_rooted_altrep()
}

/// Cold streaming path for `coerceToString` / `deferred_string` expansion
/// of `REALSXP` / `CPLXSXP` when `OutDec` triggers `decimal_mark_warning`.
///
/// When `snapshot` is `Some((dec, scipen))` (deferred-string coercion of an
/// attribute-free `REALSXP`), every non-NA element warns and formats using the
/// coercion-time snapshot `(dec, scipen)`, matching `altclasses.c:717-735`.
/// Otherwise (eager `coerceToString` of attributed `REALSXP` or `CPLXSXP`),
/// `OutDec` is re-read once per element (and shared by the real & imaginary
/// parts of a complex element, matching `coerce.c:342-350` / `printutils.c:353-381`).
// R: coerce.c:coerceToString, printutils.c:StringFromReal, coerce.c:StringFromComplex
#[cold]
#[inline(never)]
fn atomic_to_strings_streaming(
    cx: &mut Cx,
    v: Root<'_>,
    n: usize,
    snapshot: Option<(robigo_rtcore::OutDec, i32)>,
    out: Out<'_>,
) -> RResult<()> {
    let ty = v.bind(cx).sexptype();
    let res = out.root();
    cx.build(out, |cx| Ok(cx.alloc_vector::<Char<'_>>(n)?.finish().into()))?;
    let mut buf = Vec::with_capacity(32);
    for i in 0..n {
        cx.scope(|cx, s| {
            buf.clear();
            let ok = match ty {
                REALSXP => {
                    let x = v.bind(cx).as_vector::<f64>().unwrap().get(i);
                    if robigo_text::is_na(x) {
                        false
                    } else if let Some((dec, scipen)) = snapshot {
                        if let Some(m) = cx.decimal_mark_warning(&dec) {
                            cx.warning(m)?;
                        }
                        real_string_scipen(&mut buf, x, &dec, scipen)
                    } else {
                        let dec = cx.out_dec();
                        if let Some(m) = cx.decimal_mark_warning(&dec) {
                            cx.warning(m)?;
                        }
                        let dec = cx.out_dec();
                        real_string_scipen(&mut buf, x, &dec, cx.scipen())
                    }
                }
                CPLXSXP => {
                    let z = v.bind(cx).as_vector::<Rcomplex>().unwrap().get(i);
                    if robigo_text::is_na(z.r) || robigo_text::is_na(z.i) {
                        false
                    } else {
                        // R: coerce.c:349, printutils.c:371-376 — `formatComplex`
                        // reads `scipen` before `EncodeComplex`, and `EncodeComplex`
                        // receives one `OutDec` per complex element for both
                        // `EncodeReal0` calls.
                        let dec = cx.out_dec();
                        let scipen = cx.scipen();
                        if let Some(m) = cx.decimal_mark_warning(&dec) {
                            cx.warning(m)?;
                            cx.warning(m)?;
                        }
                        complex_string_scipen(&mut buf, z, &dec, scipen)
                    }
                }
                _ => unreachable!("robigo: streaming OutDec path is only for REALSXP/CPLXSXP"),
            };
            let ch = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let c = if ok { cx.mk_char(&buf, Encoding::Native)? } else { cx.na_string() };
                    Ok(c.into())
                })
            })?;
            cx.owned_list(res)?.set(i, ch);
            Ok(())
        })?;
    }
    Ok(())
}

/// `coerceToString(v)` of a vector [`to_strings_fills`] takes: a CHARSXP
/// per element (`StringFromLogical`, `StringFromInteger`, ...) made with
/// GNU R's collections between elements ([`Cx::fill_strings`]; the loop
/// only makes CHARSXPs from the elements' text, so it rides on
/// tests/rt/strings/paste-collect.R by fill.rs's rule), then, with
/// `keep_attrs`, `SHALLOW_DUPLICATE_ATTRIB(ans, v)` (as [`coerce`]'s own
/// path, which [`Attrs::apply`] does). When `OutDec` triggers
/// `decimal_mark_warning`, `REALSXP` and `CPLXSXP` stream element-by-element
/// under `&mut Cx` so warnings match GNU R's `EncodeRealDrop0`/`EncodeComplex`.
// R: coerce.c:coerceToString
pub fn atomic_to_strings(cx: &mut Cx, v: Root<'_>, keep_attrs: bool, out: Out<'_>) -> RResult<()> {
    atomic_to_strings_mode(cx, v, keep_attrs, None, out)
}

/// Like [`atomic_to_strings`], with an optional coercion-time `(OutDec, scipen)`
/// snapshot for attribute-free `REALSXP` vectors coerced lazily via GNU R's
/// `deferred_string` (`coerce.c:1295-1301`, `altclasses.c:717-735`).
pub fn atomic_to_strings_mode(
    cx: &mut Cx,
    v: Root<'_>,
    keep_attrs: bool,
    snapshot: Option<(robigo_rtcore::OutDec, i32)>,
    out: Out<'_>,
) -> RResult<()> {
    let (ty, n) = {
        let r = v.bind(cx);
        (r.sexptype(), r.len().unwrap_or(0))
    };
    let res = out.root();
    let check_dec = snapshot.map_or_else(|| cx.out_dec(), |(d, _)| d);
    if matches!(ty, REALSXP | CPLXSXP) && n > 0 && cx.decimal_mark_warning(&check_dec).is_some() {
        atomic_to_strings_streaming(cx, v, n, snapshot, out)?;
    } else {
        cx.fill_strings(out, n, |cx, fill| {
            let v = v.bind(cx);
            let mut buf = Vec::new();
            if let Some((dec, scipen)) = snapshot
                && ty == REALSXP
            {
                let rv = v.as_vector::<f64>().expect("robigo: REALSXP");
                for i in fill.start()..n {
                    buf.clear();
                    let ch = if real_string_scipen(&mut buf, rv.get(i), &dec, scipen) {
                        cx.mk_char(&buf, Encoding::Native)
                    } else {
                        Ok(cx.na_string())
                    };
                    if fill.put(i, ch)? {
                        return Ok(Ok(()));
                    }
                }
            } else {
                for i in fill.start()..n {
                    if fill.put(i, string_elt(cx, v, i, &mut buf))? {
                        return Ok(Ok(()));
                    }
                }
            }
            Ok(Ok(()))
        })?;
    }
    if keep_attrs && attrib::has_attrib(v.bind(cx)) {
        cx.scope(|cx, s| {
            let (object, s4) = {
                let mut a = Attrs::new();
                a.copy_all(v.bind(cx));
                (a.object(), a.s4())
            };
            let al = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut a = Attrs::new();
                    a.copy_all(v.bind(cx));
                    a.pairlist(cx)
                })
            })?;
            if al.bind(cx).sexptype() != NILSXP {
                cx.set_attrib_list(res, al);
            }
            if object {
                cx.set_object_bit(res, true);
            }
            if let Some(b) = s4 {
                cx.set_s4_bit(res, b);
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn deparsed_or_string<'g>(cx: &'g Cx, e: Ref<'g>, opts: i32) -> Result<Result<Char<'g>, String>, NeedGc> {
    if e.sexptype() == STRSXP && e.len() == Some(1) {
        return Ok(Ok(e.as_vector::<Char<'g>>().unwrap().get(0)));
    }
    match cx.deparse1line(e, opts) {
        Ok(b) => {
            let enc = if b.is_ascii() { Encoding::Native } else { Encoding::Utf8 };
            Ok(Ok(cx.mk_char(&b, enc)?))
        }
        Err(m) => Ok(Err(m)),
    }
}

// R: coerce.c:coerceToLogical, coerceToInteger, coerceToReal,
// coerceToComplex, coerceToRaw, coerceToString
fn atomic<'g>(cx: &'g Cx, v: Ref<'g>, ty: u8, a: &Attrs<'g>) -> Result<Result<(Ref<'g>, Warns), Vec<u8>>, NeedGc> {
    let n = v.len().unwrap_or(0);
    let na = cx.na_string();
    let loc = cx_locale(cx);
    let mut warn = 0u8;
    macro_rules! fill {
        ($t:ty, $f:expr) => {{
            let f = $f;
            let mut r: FreshVec<'g, $t> = cx.alloc_with(n, |i| f(i, &mut warn))?;
            a.apply(cx, &mut r)?;
            r.finish().into()
        }};
    }
    macro_rules! try_fill {
        ($t:ty, $f:expr) => {{
            let f = $f;
            let mut r: FreshVec<'g, $t> = cx.alloc_vector(n)?;
            let dst = r.as_mut_slice();
            for i in 0..n {
                match f(i, &mut warn) {
                    Ok(val) => dst[i] = val,
                    Err(m) => return Ok(Err(m)),
                }
            }
            a.apply(cx, &mut r)?;
            r.finish().into()
        }};
    }
    let r: Ref<'g> = match (v.view(), ty) {
        (View::Int(x), LGLSXP) => fill!(Lgl, |i, _: &mut u8| Lgl(logical_from_integer(x.get(i)))),
        (View::Real(x), LGLSXP) => fill!(Lgl, |i, _: &mut u8| Lgl(logical_from_real(x.get(i)))),
        (View::Cplx(x), LGLSXP) => fill!(Lgl, |i, _: &mut u8| Lgl(logical_from_complex(x.get(i)))),
        (View::Str(x), LGLSXP) => fill!(Lgl, |i, _: &mut u8| Lgl(logical_from_string(str_of(x.get(i), na)))),
        (View::Raw(x), LGLSXP) => fill!(Lgl, |i, _: &mut u8| Lgl(logical_from_integer(x.get(i) as i32))),
        (View::Lgl(x), INTSXP) => fill!(i32, |i, _: &mut u8| integer_from_logical(x.get(i).0)),
        (View::Real(x), INTSXP) => fill!(i32, |i, w: &mut u8| integer_from_real(x.get(i), w)),
        (View::Cplx(x), INTSXP) => fill!(i32, |i, w: &mut u8| integer_from_complex(x.get(i), w)),
        (View::Str(x), INTSXP) => try_fill!(i32, |i, w: &mut u8| integer_from_string(str_of(x.get(i), na), loc, w)),
        (View::Raw(x), INTSXP) => fill!(i32, |i, _: &mut u8| x.get(i) as i32),
        (View::Lgl(x), REALSXP) => fill!(f64, |i, _: &mut u8| real_from_integer(x.get(i).0)),
        (View::Int(x), REALSXP) => fill!(f64, |i, _: &mut u8| real_from_integer(x.get(i))),
        (View::Cplx(x), REALSXP) => fill!(f64, |i, w: &mut u8| real_from_complex(x.get(i), w)),
        (View::Str(x), REALSXP) => try_fill!(f64, |i, w: &mut u8| real_from_string(str_of(x.get(i), na), loc, w)),
        (View::Raw(x), REALSXP) => fill!(f64, |i, _: &mut u8| x.get(i) as f64),
        (View::Lgl(x), CPLXSXP) => fill!(Rcomplex, |i, _: &mut u8| complex_from_integer(x.get(i).0)),
        (View::Int(x), CPLXSXP) => fill!(Rcomplex, |i, _: &mut u8| complex_from_integer(x.get(i))),
        (View::Real(x), CPLXSXP) => fill!(Rcomplex, |i, _: &mut u8| complex_from_real(x.get(i))),
        (View::Str(x), CPLXSXP) => {
            try_fill!(Rcomplex, |i, w: &mut u8| complex_from_string(str_of(x.get(i), na), loc, w))
        }
        (View::Raw(x), CPLXSXP) => fill!(Rcomplex, |i, _: &mut u8| complex_from_integer(x.get(i) as i32)),
        (_, RAWSXP) => {
            // every source through an integer; NA and out of range are 0
            let to_raw = |t: i32, w: &mut u8| -> u8 {
                if t == NA_INTEGER || !(0..=255).contains(&t) {
                    *w |= WARN_RAW;
                    0
                } else {
                    t as u8
                }
            };
            match v.view() {
                View::Lgl(x) => fill!(u8, |i, w: &mut u8| to_raw(integer_from_logical(x.get(i).0), w)),
                View::Int(x) => fill!(u8, |i, w: &mut u8| to_raw(x.get(i), w)),
                View::Real(x) => fill!(u8, |i, w: &mut u8| {
                    let t = integer_from_real(x.get(i), w);
                    to_raw(t, w)
                }),
                View::Cplx(x) => fill!(u8, |i, w: &mut u8| {
                    let t = integer_from_complex(x.get(i), w);
                    to_raw(t, w)
                }),
                View::Str(x) => try_fill!(u8, |i, w: &mut u8| {
                    let t = integer_from_string(str_of(x.get(i), na), loc, w)?;
                    Ok(to_raw(t, w))
                }),
                _ => unreachable!("robigo: a raw vector is not coerced to raw"),
            }
        }
        (_, STRSXP) => {
            let mut r = cx.alloc_vector::<Char<'g>>(n)?;
            let mut buf = Vec::new();
            let mut dec_warns = 0usize;
            let dec_warn = cx.decimal_mark_warning(&cx.out_dec());
            for i in 0..n {
                if dec_warn.is_some() {
                    dec_warns += decimal_mark_warns_for_elem(v, i);
                }
                r.set(i, string_elt(cx, v, i, &mut buf)?);
            }
            a.apply(cx, &mut r)?;
            let mut w = Warns::new();
            if let Some(m) = dec_warn {
                for _ in 0..dec_warns {
                    w.push_message(m.to_owned());
                }
            }
            return Ok(Ok((r.finish().into(), w)));
        }
        _ => unreachable!("robigo: an atomic coercion between distinct types"),
    };
    let mut w = Warns::new();
    w.push(warn);
    Ok(Ok((r, w)))
}

fn scalar_elt<'g>(cx: &'g Cx, v: Ref<'g>, i: usize) -> Result<Ref<'g>, NeedGc> {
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

fn names_only<'g>(cx: &'g Cx, names: Option<Ref<'g>>) -> Result<Attrs<'g>, NeedGc> {
    let mut a = Attrs::new();
    if let Some(n) = names {
        a.install(Attr { tag: cx.sym(RSym::Names), value: n });
    }
    Ok(a)
}

// R: coerce.c:coerceToVectorList, coerceToExpression
fn atomic_to_list<'g>(cx: &'g Cx, v: Ref<'g>, ty: u8) -> Result<Ref<'g>, NeedGc> {
    let n = v.len().unwrap_or(0);
    let mut r = if ty == EXPRSXP { cx.alloc_expression(n)? } else { cx.alloc_vector::<Ref<'g>>(n)? };
    for i in 0..n {
        r.set(i, scalar_elt(cx, v, i)?);
    }
    if ty == VECSXP {
        names_only(cx, attrib::names(v))?.apply(cx, &mut r)?;
    }
    Ok(r.finish().into())
}

/// Translate names `0..n` in forward order via `installTrChar`, skipping
/// empty strings (and `NA_STRING` when `skip_na` is true). Any
/// `unable to translate` warnings are collected in order; on an error,
/// earlier warnings are prepended to the returned `Diag` so `Cx::raise`
/// signals them first.
// R: coerce.c:VectorToPairList, attrib.c:namesgets
pub(crate) fn pairlist_tags<'g>(
    cx: &'g Cx,
    names: Option<Ref<'g>>,
    n: usize,
    skip_na: bool,
) -> Result<Result<(Vec<Option<robigo_rtcore::Sym<'g>>>, Warns), Diag<'static>>, NeedGc> {
    let Some(nm) = names.and_then(|nm| nm.as_vector::<Char<'g>>()) else {
        return Ok(Ok((Vec::new(), Warns::new())));
    };
    let na = cx.na_string();
    let loc = cx.locale();
    let len = nm.len().min(n);
    let mut tags = Vec::with_capacity(len);
    let mut warns = Vec::new();
    for i in 0..len {
        let s = nm.get(i);
        if s.bytes().is_empty() || (skip_na && s == na) {
            tags.push(None);
            continue;
        }
        let (name, untranslated) = match crate::text::install_tr_name(crate::coerce::text(s), loc) {
            Ok(r) => r,
            Err(d) => return Ok(Err(d.prepend_warnings(warns))),
        };
        if let Some(m) = untranslated {
            warns.push(m);
        }
        tags.push(Some(cx.install_tr(s, &name)?));
    }
    let mut w = Warns::new();
    for m in warns {
        w.push_message(m);
    }
    Ok(Ok((tags, w)))
}

/// `coerceToPairList(v)` of an atomic vector (names set via `namesgets`,
/// which skips `""` and `NA_STRING` and installs tags via `installTrChar`).
// R: coerce.c:coerceToPairList, attrib.c:namesgets
fn atomic_to_pairlist<'g>(cx: &'g Cx, v: Ref<'g>) -> Result<Coerced<'g>, NeedGc> {
    let n = v.len().unwrap_or(0);
    let (tags, w) = match pairlist_tags(cx, attrib::names(v), n, true)? {
        Ok(r) => r,
        Err(d) => return Ok(Built::fail(d)),
    };
    let mut head = cx.nil();
    for i in (0..n).rev() {
        let e = scalar_elt(cx, v, i)?;
        head = match tags.get(i).copied().flatten() {
            Some(t) => cx.cons_tagged(e, head, t)?,
            None => cx.cons(e, head)?,
        };
    }
    done(head, w)
}

// R: coerce.c:coerceSymbol
fn coerce_symbol<'g>(cx: &'g Cx, v: Ref<'g>, ty: u8) -> Result<Coerced<'g>, NeedGc> {
    match ty {
        EXPRSXP => {
            let mut r = cx.alloc_expression(1)?;
            r.set(0, v);
            done(r.finish(), Warns::new())
        }
        STRSXP => {
            let mut r = cx.alloc_vector::<Char<'g>>(1)?;
            r.set(0, v.as_sym().unwrap().name(cx));
            done(r.finish(), Warns::new())
        }
        _ => fail(format!("'symbol' object cannot be coerced to type '{}'", type2char(ty))),
    }
}

// R: coerce.c:coerceToSymbol
fn coerce_to_symbol<'g>(cx: &'g Cx, v: Ref<'g>) -> Result<Coerced<'g>, NeedGc> {
    if v.len().unwrap_or(0) == 0 {
        return fail(format!("invalid data of mode '{}' (too short)", type_to_char(v)));
    }
    let mut w = Warns::new();
    if let Some(m) = cx.decimal_mark_warning(&cx.out_dec()) {
        for _ in 0..decimal_mark_warns_for_elem(v, 0) {
            w.push_message(m.to_owned());
        }
    }
    let s = string_elt(cx, v, 0, &mut Vec::new())?;
    // installTrChar(ans) (of NA_STRING: the symbol `NA`)
    let (name, untranslated) = match crate::text::install_tr_name(crate::coerce::text(s), cx.locale()) {
        Ok(r) => r,
        Err(d) => return Ok(Built::fail(d)),
    };
    if let Some(m) = untranslated {
        w.push_message(m);
    }
    let sym = cx.install_tr(s, &name)?;
    done(sym, w)
}

// R: Rinlinedfuns.h:isVectorizable
fn vectorizable(items: &[Ref<'_>]) -> bool {
    items.iter().all(|&e| attrib::is_vector(e) && e.len().unwrap_or(0) <= 1)
}

fn from_scalars<'g>(
    cx: &'g Cx,
    items: &[Ref<'g>],
    ty: u8,
    a: &Attrs<'g>,
    w: &mut Warns,
) -> Result<Result<Ref<'g>, Diag<'static>>, NeedGc> {
    let n = items.len();
    macro_rules! try_fill {
        ($t:ty, $f:expr) => {{
            let mut f = $f;
            let mut r: FreshVec<'g, $t> = cx.alloc_vector(n)?;
            let dst = r.as_mut_slice();
            for i in 0..n {
                match f(i) {
                    Ok(val) => dst[i] = val,
                    Err(m) => return Ok(Err(Diag::error_bytes(m).after_warnings(w.take_messages()))),
                }
            }
            a.apply(cx, &mut r)?;
            r.finish().into()
        }};
    }
    Ok(Ok(match ty {
        LGLSXP => {
            let mut r = cx.alloc_with(n, |i| Lgl(as_logical(cx, items[i])))?;
            a.apply(cx, &mut r)?;
            r.finish().into()
        }
        INTSXP => try_fill!(i32, |i| {
            let (v, b) = as_integer(cx, items[i])?;
            w.push(b);
            Ok(v)
        }),
        REALSXP => try_fill!(f64, |i| {
            let (v, b) = as_real(cx, items[i])?;
            w.push(b);
            Ok(v)
        }),
        CPLXSXP => try_fill!(Rcomplex, |i| {
            let (v, b) = as_complex(cx, items[i])?;
            w.push(b);
            Ok(v)
        }),
        RAWSXP => {
            let mut raw = 0u8;
            let r = try_fill!(u8, |i| {
                let (t, b) = as_integer(cx, items[i])?;
                w.push(b);
                Ok(if !(0..=255).contains(&t) {
                    raw |= WARN_RAW;
                    0
                } else {
                    t as u8
                })
            });
            w.push(raw);
            r
        }
        _ => unreachable!("robigo: an atomic type"),
    }))
}

fn deparsed_all<'g>(
    cx: &'g Cx,
    items: &[Ref<'g>],
    opts: i32,
    a: &Attrs<'g>,
) -> Result<Result<Ref<'g>, String>, NeedGc> {
    let mut s = cx.alloc_vector::<Char<'g>>(items.len())?;
    for (i, &e) in items.iter().enumerate() {
        match deparsed_or_string(cx, e, opts)? {
            Ok(c) => s.set(i, c),
            Err(m) => return Ok(Err(m)),
        }
    }
    a.apply(cx, &mut s)?;
    Ok(Ok(s.finish().into()))
}

// R: coerce.c:coercePairList
fn coerce_pairlist<'g>(cx: &'g Cx, v: Ref<'g>, ty: u8) -> Result<Coerced<'g>, NeedGc> {
    if ty == EXPRSXP {
        let mut r = cx.alloc_expression(1)?;
        r.set(0, v);
        return done(r.finish(), Warns::new());
    }
    if ty == VECSXP {
        return done(pair_to_vector_list(cx, v)?, Warns::new());
    }
    let mut items = Vec::new();
    let mut tags = Vec::new();
    let mut c = v.as_cons();
    while let Some(cell) = c {
        items.push(cell.car());
        tags.push(cell.tag().as_sym().map(|s| s.name(cx)));
        c = cell.cdr().as_cons();
    }
    let mut a = Attrs::new();
    if tags.iter().any(|t| t.is_some()) {
        let mut nm = cx.alloc_vector::<Char<'g>>(tags.len())?;
        for (i, t) in tags.iter().enumerate() {
            if let Some(t) = t {
                nm.set(i, *t);
            }
        }
        a = names_only(cx, Some(nm.finish().into()))?;
    }
    let mut w = Warns::new();
    let pairs = matches!(v.sexptype(), NILSXP | LISTSXP);
    let r: Ref<'g> = if ty == STRSXP {
        match deparsed_all(cx, &items, 0, &a)? {
            Ok(r) => r,
            Err(m) => return fail(m),
        }
    } else if pairs && vectorizable(&items) {
        if let Some(m) = vectorizable_refusal(ty, items.len(), "coercePairList", v) {
            return fail(m);
        }
        match from_scalars(cx, &items, ty, &a, &mut w)? {
            Ok(r) => r,
            Err(d) => return Ok(Built::fail(d)),
        }
    } else {
        return fail(format!("'{}' object cannot be coerced to type '{}'", type_to_char(v), type2char(ty)));
    };
    done(r, w)
}

// R: errors.c:UNIMPLEMENTED_TYPEt
fn unimplemented_type(s: &str, x: Ref<'_>) -> String {
    format!("unimplemented type '{}' in '{}'\n", type2char(x.sexptype()), s)
}

// R: coerce.c:coerceVectorList
fn coerce_vector_list<'g>(cx: &'g Cx, v: Ref<'g>, ty: u8) -> Result<Coerced<'g>, NeedGc> {
    let items: Vec<Ref<'g>> = match v.view() {
        View::List(x) | View::Expr(x) => x.as_slice().unwrap().to_vec(),
        _ => unreachable!("robigo: a list"),
    };
    let n = items.len();
    // expression <-> list: the same elements and attributes, retyped
    if (ty == VECSXP && v.sexptype() == EXPRSXP) || (ty == EXPRSXP && v.sexptype() == VECSXP) {
        let mut r = if ty == EXPRSXP { cx.alloc_expression(n)? } else { cx.alloc_vector::<Ref<'g>>(n)? };
        for (i, &e) in items.iter().enumerate() {
            r.set(i, e);
        }
        let mut a = Attrs::new();
        a.copy_all(v);
        a.apply(cx, &mut r)?;
        return done(r.finish(), Warns::new());
    }
    if ty == LISTSXP {
        if attrib::attrs(v).any(|a| a.tag.name_bytes() != b"names") {
            // VectorToPairList's copyMostAttrib onto a pairlist
            return fail("robigo: as.pairlist() of a list with attributes besides names is not implemented yet".into());
        }
        return vector_to_pair_list(cx, v);
    }
    let a = names_only(cx, attrib::names(v))?;
    let mut w = Warns::new();
    let r: Ref<'g> = if ty == STRSXP {
        // deparse1line_ex(elt, FALSE, NICE_NAMES)
        match deparsed_all(cx, &items, 1024, &a)? {
            Ok(r) => r,
            Err(m) => return fail(m),
        }
    } else if v.sexptype() == VECSXP && vectorizable(&items) {
        if let Some(m) = vectorizable_refusal(ty, items.len(), "coerceVectorList", v) {
            return fail(m);
        }
        match from_scalars(cx, &items, ty, &a, &mut w)? {
            Ok(r) => r,
            Err(d) => return Ok(Built::fail(d)),
        }
    } else {
        return fail(format!("'list' object cannot be coerced to type '{}'", type2char(ty)));
    };
    done(r, w)
}

// R: coerce.c:PairToVectorList
pub fn pair_to_vector_list<'g>(cx: &'g Cx, x: Ref<'g>) -> Result<Ref<'g>, NeedGc> {
    let mut items = Vec::new();
    let mut tags = Vec::new();
    let mut named = false;
    let mut c = x.as_cons();
    while let Some(cell) = c {
        items.push(cell.car());
        let t = cell.tag().as_sym().map(|s| s.name(cx));
        named |= t.is_some();
        tags.push(t);
        c = cell.cdr().as_cons();
    }
    let mut r = cx.alloc_vector::<Ref<'g>>(items.len())?;
    for (i, &e) in items.iter().enumerate() {
        r.set(i, e);
    }
    let mut a = Attrs::new();
    if named {
        let mut nm = cx.alloc_vector::<Char<'g>>(tags.len())?;
        for (i, t) in tags.iter().enumerate() {
            nm.set(i, t.unwrap_or_else(|| cx.blank_string()));
        }
        a.install(Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
    }
    if x.sexptype() != NILSXP {
        a.copy_most(x);
    }
    a.apply(cx, &mut r)?;
    Ok(r.finish().into())
}

/// `VectorToPairList(x)`: a list's elements as a pairlist, its non-empty
/// names installed as tags via `installTrChar`; for a list whose only
/// attribute is its names (the caller refuses others: GNU R's
/// `copyMostAttrib` onto a pairlist).
// R: coerce.c:VectorToPairList
pub fn vector_to_pair_list<'g>(cx: &'g Cx, x: Ref<'g>) -> Result<Coerced<'g>, NeedGc> {
    let items: Vec<Ref<'g>> = match x.view() {
        View::List(v) | View::Expr(v) => v.as_slice().unwrap().to_vec(),
        _ => Vec::new(),
    };
    let (tags, w) = match pairlist_tags(cx, attrib::names(x), items.len(), false)? {
        Ok(r) => r,
        Err(d) => return Ok(Built::fail(d)),
    };
    let mut head = cx.nil();
    for (i, &e) in items.iter().enumerate().rev() {
        head = match tags.get(i).copied().flatten() {
            Some(t) => cx.cons_tagged(e, head, t)?,
            None => cx.cons(e, head)?,
        };
    }
    done(head, w)
}

// R: coerce.c:do_asCharacterFactor
pub fn do_as_character_factor(
    cx: &mut robigo_rtcore::Cx,
    call: robigo_rtcore::Root<'_>,
    args: robigo_rtcore::Args<'_>,
    _env: robigo_rtcore::Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> robigo_rtcore::RResult<()> {
    crate::row!("asCharacterFactor", true).check_arity(cx, call, args)?;
    crate::util::check1arg(cx, args, call, "x")?;
    let x = args.root(0);
    cx.build_with(out, |cx| {
        Ok(match as_character_factor(cx, x.bind(cx))? {
            Ok(v) => Built::done(v),
            Err(m) => Built::fail(Diag::error(m)),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{Hooks, OwnedIsolate};
    use std::cell::RefCell;

    #[derive(Default)]
    struct WarnLog(RefCell<Vec<String>>);
    robigo_rtcore::impl_rebuilt_ext!(WarnLog);

    fn reset_outdec_on_warn(cx: &mut Cx, _call: Option<Root<'_>>, msg: &[u8]) -> RResult<()> {
        cx.ext::<WarnLog>().expect("WarnLog installed").0.borrow_mut().push(String::from_utf8_lossy(msg).into_owned());
        cx.set_out_dec(b".");
        Ok(())
    }

    #[test]
    fn complex_outdec_keeps_one_mark_per_element_when_handler_mutates() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.set_ext(WarnLog::default());
        cx.install_hooks(Hooks { warning: reset_outdec_on_warn, ..Hooks::default() });
        cx.set_out_dec(b".1.");
        cx.scope(|cx, s| {
            let z = s
                .capture(cx, |cx, o| {
                    cx.build(o, |cx| {
                        Ok(cx.alloc_copy(&[Rcomplex { r: 1.5, i: 2.5 }, Rcomplex { r: 3.5, i: 4.5 }])?.finish().into())
                    })
                })
                .unwrap();
            let out = s.capture(cx, |cx, o| atomic_to_strings(cx, z, false, o)).unwrap();
            let sv = out.bind(cx).as_vector::<Char<'_>>().unwrap();
            // Element 0 keeps `.1.` for both real & imag (2 warnings); element 1
            // observes the mutated `.` (0 warnings).
            assert_eq!(sv.get(0).bytes(), b"1.1.5+2.1.5i");
            assert_eq!(sv.get(1).bytes(), b"3.5+4.5i");
        });
        assert_eq!(cx.ext::<WarnLog>().unwrap().0.borrow().len(), 2);
    }
}
