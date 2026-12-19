//! Small pieces of GNU R's util.c and coerce.c every builtin here uses:
//! type names for messages, the type predicates, `asLogical`, and the
//! error for what is not implemented yet.

use crate::attrib;
use crate::kernel::logic;
use robigo_rtcore::types::*;
use robigo_rtcore::{
    Args, Char, Cx, Diag, Encoding, LARGE, NeedGc, Out, RError, RResult, RSym, Rcomplex, Ref, Root, View,
};

/// GNU R's `sexptype2char`: a type's C name ("REALSXP"), as memory.c's
/// messages give it.
// R: memory.c:sexptype2char
pub fn sexptype2char(t: u8) -> &'static str {
    match t {
        NILSXP => "NILSXP",
        SYMSXP => "SYMSXP",
        LISTSXP => "LISTSXP",
        CLOSXP => "CLOSXP",
        ENVSXP => "ENVSXP",
        PROMSXP => "PROMSXP",
        LANGSXP => "LANGSXP",
        SPECIALSXP => "SPECIALSXP",
        BUILTINSXP => "BUILTINSXP",
        CHARSXP => "CHARSXP",
        LGLSXP => "LGLSXP",
        INTSXP => "INTSXP",
        REALSXP => "REALSXP",
        CPLXSXP => "CPLXSXP",
        STRSXP => "STRSXP",
        DOTSXP => "DOTSXP",
        ANYSXP => "ANYSXP",
        VECSXP => "VECSXP",
        EXPRSXP => "EXPRSXP",
        BCODESXP => "BCODESXP",
        EXTPTRSXP => "EXTPTRSXP",
        WEAKREFSXP => "WEAKREFSXP",
        OBJSXP => "OBJSXP",
        RAWSXP => "RAWSXP",
        30 => "NEWSXP",
        31 => "FREESXP",
        _ => "<unknown>",
    }
}

/// GNU R's `type2char` without its warning: the first name `TypeTable`
/// gives a type, and "unknown type #N" for a code it has no name for. Every
/// object's type has a name; a code from outside (the C API's
/// `allocVector`, `coerceVector`) is warned about where it comes in
/// ([`type2char_warn`]).
// R: util.c:TypeTable, util.c:type2char
pub fn type2char(t: u8) -> &'static str {
    static UNKNOWN: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    type_name(t).unwrap_or_else(|| {
        &robigo_rtcore::once_excluding_fork(&UNKNOWN, || (0..=255).map(|t| format!("unknown type #{t}")).collect())
            [t as usize]
    })
}

/// GNU R's `type2char` of a type code from outside, of any width: the
/// type's name, or, for a code `Type2Table` has no name for, the warning
/// "type N is unimplemented in 'type2char'" and "unknown type #N".
// R: util.c:type2char
pub fn type2char_warn(cx: &mut Cx, t: u32) -> robigo_rtcore::RResult<std::borrow::Cow<'static, str>> {
    if let Some(n) = u8::try_from(t).ok().and_then(type_name) {
        return Ok(n.into());
    }
    cx.warning(&format!("type {t} is unimplemented in 'type2char'"))?;
    Ok(format!("unknown type #{t}").into())
}

/// `TypeTable`'s first name for a type, or None (util.c's `Type2Table`
/// entry with no `cstrName`: 11, 12 and 26 to 31, and any code past it).
// R: util.c:TypeTable
pub fn type_name(t: u8) -> Option<&'static str> {
    Some(match t {
        NILSXP => "NULL",
        SYMSXP => "symbol",
        LISTSXP => "pairlist",
        CLOSXP => "closure",
        ENVSXP => "environment",
        PROMSXP => "promise",
        LANGSXP => "language",
        SPECIALSXP => "special",
        BUILTINSXP => "builtin",
        CHARSXP => "char",
        LGLSXP => "logical",
        INTSXP => "integer",
        REALSXP => "double",
        CPLXSXP => "complex",
        STRSXP => "character",
        DOTSXP => "...",
        ANYSXP => "any",
        EXPRSXP => "expression",
        VECSXP => "list",
        EXTPTRSXP => "externalptr",
        BCODESXP => "bytecode",
        WEAKREFSXP => "weakref",
        RAWSXP => "raw",
        OBJSXP => "S4",
        _ => return None,
    })
}

/// GNU R's `R_typeToChar(x)`: `type2char`, but an OBJSXP that is not S4 is
/// "object".
// R: util.c:R_typeToChar
pub fn type_to_char(x: Ref<'_>) -> &'static str {
    if x.sexptype() == OBJSXP && !x.is_s4() { "object" } else { type2char(x.sexptype()) }
}

/// GNU R's `str2type`: the type a name stands for (the aliases `numeric`
/// and `name` included), None for none.
// R: util.c:str2type
pub fn str2type(s: &[u8]) -> Option<u8> {
    Some(match s {
        b"NULL" => NILSXP,
        b"symbol" | b"name" => SYMSXP,
        b"pairlist" => LISTSXP,
        b"closure" => CLOSXP,
        b"environment" => ENVSXP,
        b"promise" => PROMSXP,
        b"language" => LANGSXP,
        b"special" => SPECIALSXP,
        b"builtin" => BUILTINSXP,
        b"char" => CHARSXP,
        b"logical" => LGLSXP,
        b"integer" => INTSXP,
        b"double" | b"numeric" => REALSXP,
        b"complex" => CPLXSXP,
        b"character" => STRSXP,
        b"..." => DOTSXP,
        b"any" => ANYSXP,
        b"expression" => EXPRSXP,
        b"list" => VECSXP,
        b"externalptr" => EXTPTRSXP,
        b"bytecode" => BCODESXP,
        b"weakref" => WEAKREFSXP,
        b"raw" => RAWSXP,
        b"S4" | b"object" => OBJSXP,
        _ => return None,
    })
}

/// GNU R's `isNumeric`: integer (not a factor), logical or double.
pub fn is_numeric(x: Ref<'_>) -> bool {
    match x.sexptype() {
        INTSXP => !attrib::inherits(x, b"factor"),
        LGLSXP | REALSXP => true,
        _ => false,
    }
}

/// GNU R's `isNumber`: [`is_numeric`] or complex.
pub fn is_number(x: Ref<'_>) -> bool {
    is_numeric(x) || x.sexptype() == CPLXSXP
}

/// GNU R's `isVectorAtomic`.
pub fn is_vector_atomic(x: Ref<'_>) -> bool {
    matches!(x.sexptype(), LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP)
}

/// `StringTrue` / `StringFalse` (util.c): the spellings `as.logical` reads.
// R: util.c:StringTrue, util.c:StringFalse
fn logical_from_string(c: Char<'_>, na: Char<'_>) -> i32 {
    if c == na {
        return logic::NA;
    }
    match c.bytes() {
        b"T" | b"True" | b"TRUE" | b"true" => 1,
        b"F" | b"False" | b"FALSE" | b"false" => 0,
        _ => logic::NA,
    }
}

/// `LogicalFromComplex`.
// R: coerce.c:LogicalFromComplex
pub fn logical_from_complex(z: Rcomplex) -> i32 {
    if z.r.is_nan() || z.i.is_nan() { logic::NA } else { (z.r != 0.0 || z.i != 0.0) as i32 }
}

/// GNU R's `asLogical2(x, checking = 0)`, i.e. `asLogical`: the first
/// element of an atomic vector as a logical; NA for anything else (and
/// for a package ALTREP vector, which the callers reject first).
// R: coerce.c:asLogical2
pub fn as_logical(cx: &Cx, x: Ref<'_>) -> i32 {
    as_logical_n(cx, x).0
}

/// [`as_logical`] and the vector's length (for `asLogical2`'s checking
/// mode, which refuses more than one element).
pub fn as_logical_n(cx: &Cx, x: Ref<'_>) -> (i32, usize) {
    let n = x.len().unwrap_or(0);
    if !is_vector_atomic(x) || n < 1 || x.needs_rooted_altrep() {
        return (logic::NA, n);
    }
    let v = match x.view() {
        robigo_rtcore::View::Lgl(v) => v.get(0).0,
        robigo_rtcore::View::Int(v) => logic::from_int(v.get(0)),
        robigo_rtcore::View::Real(v) => logic::from_real(v.get(0)),
        robigo_rtcore::View::Cplx(v) => logical_from_complex(v.get(0)),
        robigo_rtcore::View::Str(v) => logical_from_string(v.get(0), cx.na_string()),
        robigo_rtcore::View::Raw(v) => logic::from_int(v.get(0) as i32),
        _ => logic::NA,
    };
    (v, n)
}

/// The error for a builtin path robigo does not have yet (AGENTS rule 6),
/// reported against `call`.
#[cold]
pub fn not_yet(cx: &mut Cx, call: Option<Root<'_>>, what: &str) -> RError {
    cx.error_call(call, &format!("robigo: {what} is not implemented yet"))
}

/// The same "not implemented yet" diagnostic as [`not_yet`], as a [`Diag`]
/// for `&Cx` build/fill loops.
#[cold]
pub fn not_yet_diag<'r>(call: Option<Root<'r>>, what: &str) -> Diag<'r> {
    Diag::error_call(call, format!("robigo: {what} is not implemented yet"))
}

/// [`Cx::mk_char`] upholding H's Rule 1 for `fill_strings`: refuse a `LARGE`
/// (`>= 1 MiB`) CHARSXP request while a collection is due so the fill serves
/// the safepoint before allocating it.
#[inline]
pub fn mk_char_checked<'g>(cx: &'g Cx, bytes: &[u8], enc: Encoding) -> Result<Char<'g>, NeedGc> {
    if bytes.len() >= LARGE && cx.gc_due() {
        return Err(NeedGc::new(CHARSXP, bytes.len()));
    }
    cx.mk_char(bytes, enc)
}

/// GNU R's `asLogical2(x, checking = 1, call)`: [`as_logical`], and an
/// atomic vector of more than one element an error ("'length = %lld' in
/// coercion to 'logical(1)'") against `call` (None: R_NilValue). The length
/// check is for atomic vectors only and a zero-length one is NA.
// R: coerce.c:asLogical2
pub fn as_logical_checked(
    cx: &mut Cx,
    call: Option<robigo_rtcore::Root<'_>>,
    x: robigo_rtcore::Root<'_>,
) -> robigo_rtcore::RResult<i32> {
    let (v, n) = as_logical_n(cx, x.bind(cx));
    if is_vector_atomic(x.bind(cx)) && n > 1 {
        let msg = format!("'length = {n}' in coercion to 'logical(1)'");
        return Err(cx.error_call(call, &msg));
    }
    Ok(v)
}

/// GNU R's `asBool2(x, call)`: [`as_logical_checked`] against `call`, NA an
/// error ("NA in coercion to boolean") against `call` too. A list, or
/// `logical(0)`, is "NA in coercion to boolean".
// R: coerce.c:asBool2
pub fn as_bool2(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    x: robigo_rtcore::Root<'_>,
) -> robigo_rtcore::RResult<bool> {
    let v = as_logical_checked(cx, Some(call), x)?;
    if v == logic::NA {
        return Err(cx.error_call(Some(call), "NA in coercion to boolean"));
    }
    Ok(v != 0)
}

/// GNU R's public `asBool(x)`, the C API's: as [`as_bool2`] with no call,
/// except that NA is `error()`'s, reported against the context call.
// R: coerce.c:asBool
pub fn as_bool(cx: &mut Cx, x: robigo_rtcore::Root<'_>) -> robigo_rtcore::RResult<bool> {
    let v = as_logical_checked(cx, None, x)?;
    if v == logic::NA {
        return Err(cx.error("NA in coercion to boolean"));
    }
    Ok(v != 0)
}

/// What [`match_args`] matched: for each formal, the index of the
/// supplied argument bound to it (None: missing); and the arguments that
/// went to `...`, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched {
    pub formals: Vec<Option<usize>>,
    pub dots: Vec<usize>,
}

/// GNU R's `matchArgs_NR(formals, supplied, call)` for a builtin that
/// matches its own arguments (`rep`, `seq.int`, `anyNA`): exact names,
/// then partial names (exact after `...`), then by position; GNU R's
/// errors against `call`. `formals` names the formals, `...` among them.
// R: match.c:matchArgs_NR
pub fn match_args(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    formals: &[&str],
    args: robigo_rtcore::Args<'_>,
) -> robigo_rtcore::RResult<Matched> {
    let n = args.len();
    // The common shape: each argument untagged or tagged with its own
    // position's formal and no other (`match.call`'s formals are a
    // closure's, which may repeat a name), none missing, no `...` among
    // those formals: the three passes below give argument i to formal i,
    // so skip them (and their allocations).
    let identity = n <= formals.len() && {
        let missing = cx.missing_arg();
        (0..n).all(|i| {
            formals[i] != "..."
                && match args.name(cx, i) {
                    None => true,
                    Some(t) => {
                        let t = t.name_bytes();
                        t == formals[i].as_bytes()
                            && args.get(cx, i) != missing
                            && formals.iter().enumerate().all(|(j, f)| j == i || f.as_bytes() != t)
                    }
                }
        })
    };
    if identity {
        let formals = (0..formals.len()).map(|i| (i < n).then_some(i)).collect();
        return Ok(Matched { formals, dots: Vec::new() });
    }
    let tags: Vec<Option<Vec<u8>>> = (0..n).map(|i| args.name(cx, i).map(|s| s.name_bytes().to_vec())).collect();
    let mut actual: Vec<Option<usize>> = vec![None; formals.len()];
    let mut fused = vec![0u8; formals.len()];
    let mut used = vec![0u8; n];
    // first pass: exact matches by tag
    for (fi, f) in formals.iter().enumerate() {
        if *f == "..." {
            continue;
        }
        for (i, t) in tags.iter().enumerate() {
            if t.as_deref() == Some(f.as_bytes()) {
                if fused[fi] == 2 {
                    let msg =
                        cx.tr_r_fmt("formal argument \"%s\" matched by multiple actual arguments", &[f.as_bytes()]);
                    return Err(cx.error_call_bytes(Some(call), &msg));
                }
                if used[i] == 2 {
                    let idx = (i + 1).to_string();
                    let msg = cx.tr_r_fmt("argument %d matches multiple formal arguments", &[idx.as_bytes()]);
                    return Err(cx.error_call_bytes(Some(call), &msg));
                }
                actual[fi] = Some(i);
                used[i] = 2;
                fused[fi] = 2;
            }
        }
    }
    // second pass: partial matches (exact after the first `...`)
    let mut dots = None;
    let mut seendots = false;
    for (fi, f) in formals.iter().enumerate() {
        if fused[fi] != 0 {
            continue;
        }
        if *f == "..." && !seendots {
            dots = Some(fi);
            seendots = true;
            continue;
        }
        for (i, t) in tags.iter().enumerate() {
            let Some(t) = t else { continue };
            let hit = if seendots { t == f.as_bytes() } else { f.as_bytes().starts_with(t) };
            if used[i] != 2 && hit {
                if used[i] != 0 {
                    let idx = (i + 1).to_string();
                    let msg = cx.tr_r_fmt("argument %d matches multiple formal arguments", &[idx.as_bytes()]);
                    return Err(cx.error_call_bytes(Some(call), &msg));
                }
                if fused[fi] == 1 {
                    let msg =
                        cx.tr_r_fmt("formal argument \"%s\" matched by multiple actual arguments", &[f.as_bytes()]);
                    return Err(cx.error_call_bytes(Some(call), &msg));
                }
                if cx.warn_partial_match_args() {
                    // R: match.c:277-283 (R_makePartialMatchWarningCondition)
                    cx.partial_match_warning(Some(call), t, f.as_bytes())?;
                }
                actual[fi] = Some(i);
                used[i] = 1;
                fused[fi] = 1;
            }
        }
    }
    // third pass: by position, up to `...`
    let missing = cx.missing_arg();
    let (mut fi, mut b) = (0, 0);
    while fi < formals.len() && b < n {
        if formals[fi] == "..." {
            break;
        }
        let filled = actual[fi].is_some_and(|j| args.get(cx, j) != missing);
        if filled {
            fi += 1;
        } else if used[b] != 0 || tags[b].is_some() {
            b += 1;
        } else {
            actual[fi] = Some(b);
            used[b] = 1;
            b += 1;
            fi += 1;
        }
    }
    let rest: Vec<usize> = (0..n).filter(|&i| used[i] == 0).collect();
    if dots.is_none() && !rest.is_empty() {
        // "unused argument(s) (deparsed)"
        let text = cx.scope(|cx, s| {
            let l = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut l = cx.nil();
                    for &i in rest.iter().rev() {
                        l = match args.name(cx, i) {
                            Some(t) => cx.cons_tagged(args.get(cx, i), l, t)?,
                            None => cx.cons(args.get(cx, i), l)?,
                        };
                    }
                    Ok(l)
                })
            });
            l.map(|l| cx.deparse1line(l.bind(cx), 0))
        })?;
        let text = text.unwrap_or_default();
        let tail = text.iter().position(|&c| c == b'(').map_or(&text[..], |p| &text[p..]);
        let msg = cx.tr_r_nfmt("unused argument %s", "unused arguments %s", rest.len() as u64, &[tail]);
        return Err(cx.error_call_bytes(Some(call), &msg));
    }
    Ok(Matched { formals: actual, dots: if dots.is_some() { rest } else { Vec::new() } })
}

/// GNU R's `check1arg(args, call, formal)`: the first argument, if named,
/// must be a prefix of `formal`; a partial match warns under
/// `options(warnPartialMatchArgs)` (the `partialMatchWarning`, against
/// `call`).
// R: util.c:Rf_check1arg, errors.c:R_makePartialMatchWarningCondition
pub fn check1arg(
    cx: &mut Cx,
    args: robigo_rtcore::Args<'_>,
    call: robigo_rtcore::Root<'_>,
    formal: &str,
) -> robigo_rtcore::RResult<()> {
    let Some(tag) = (!args.is_empty()).then(|| args.name(cx, 0)).flatten() else { return Ok(()) };
    let supplied = String::from_utf8_lossy(tag.name_bytes()).into_owned();
    if !formal.starts_with(&supplied) {
        let msg = format!("supplied argument name '{supplied}' does not match '{formal}'");
        return Err(cx.error_call(Some(call), &msg));
    }
    if cx.warn_partial_match_args() && !supplied.is_empty() && supplied.len() < formal.len() {
        let supplied_tag = tag.name_bytes().to_vec();
        cx.partial_match_warning(Some(call), &supplied_tag, formal.as_bytes())?;
    }
    Ok(())
}

/// `.Internal(Encoding(x))`: each string's mark, "unknown" for none.
// R: util.c:do_encoding
pub fn do_encoding(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    args: robigo_rtcore::Args<'_>,
    _env: robigo_rtcore::Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> robigo_rtcore::RResult<()> {
    use robigo_rtcore::Encoding;
    crate::row!("Encoding", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("a character vector argument expected"));
    }
    cx.build(out, |cx| {
        let v = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        let mut ans = cx.alloc_vector::<Char<'_>>(v.len())?;
        for i in 0..v.len() {
            let tmp: &[u8] = match v.get(i).enc() {
                Encoding::Bytes => b"bytes",
                Encoding::Latin1 => b"latin1",
                Encoding::Utf8 => b"UTF-8",
                Encoding::Native => b"unknown",
            };
            ans.set(i, cx.mk_char(tmp, Encoding::Native)?);
        }
        Ok(ans.finish().into())
    })
}

/// `.Internal(setEncoding(x, value))`: `x` with each string re-marked
/// (`value` recycled; "latin1", "UTF-8", "bytes", anything else native;
/// NA kept), attributes kept.
// R: util.c:do_setencoding
pub fn do_setencoding(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    args: robigo_rtcore::Args<'_>,
    _env: robigo_rtcore::Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> robigo_rtcore::RResult<()> {
    use robigo_rtcore::Encoding;
    crate::row!("setEncoding", true).check_arity(cx, call, args)?;
    let (x, enc) = (args.root(0), args.root(1));
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("a character vector argument expected"));
    }
    if enc.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("a character vector 'value' expected"));
    }
    if enc.bind(cx).len().unwrap_or(0) == 0 {
        return Err(cx.error("'value' must be of positive length"));
    }
    // (GNU R writes x, or its duplicate when referenced: a new vector with
    // x's attributes is the same value)
    cx.build(out, |cx| {
        let xv = x.bind(cx);
        let v = xv.as_vector::<Char<'_>>().unwrap();
        let e = enc.bind(cx).as_vector::<Char<'_>>().unwrap();
        let na = cx.na_string();
        let mut ans = cx.alloc_vector::<Char<'_>>(v.len())?;
        for i in 0..v.len() {
            let ienc = match e.get(i % e.len()).bytes() {
                b"latin1" => Encoding::Latin1,
                b"UTF-8" => Encoding::Utf8,
                b"bytes" => Encoding::Bytes,
                _ => Encoding::Native,
            };
            let tmp = v.get(i);
            let c = if tmp == na || tmp.enc() == ienc { tmp } else { cx.mk_char(tmp.bytes(), ienc)? };
            ans.set(i, c);
        }
        let mut a = attrib::Attrs::new();
        a.copy_all(xv);
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

/// `compareNumericVersion(x, y)` of two version components: -1, 0 or 1,
/// trailing zeros of the longer ignored; NA when either is empty; the
/// error's message when one is not an integer vector.
// R: util.c:compareNumericVersion
fn compare_numeric_version(x: Ref<'_>, y: Ref<'_>) -> Result<i32, &'static str> {
    let ints = |v: Ref<'_>| v.sexptype() == INTSXP && !attrib::inherits(v, b"factor");
    if !ints(x) {
        return Err("invalid 'x' argument");
    }
    if !ints(y) {
        return Err("invalid 'y' argument");
    }
    // (element by element: a compact sequence is read without expanding)
    let (ix, iy) = (x.as_vector::<i32>().unwrap(), y.as_vector::<i32>().unwrap());
    let (nx, ny) = (ix.len(), iy.len());
    let nc = nx.min(ny);
    if nc == 0 {
        return Ok(i32::MIN);
    }
    for i in 0..nc {
        let (a, b) = (ix.get(i), iy.get(i));
        if a > b {
            return Ok(1);
        }
        if a < b {
            return Ok(-1);
        }
    }
    if nc < nx {
        if (nc..nx).any(|i| ix.get(i) > 0) {
            return Ok(1);
        }
    } else if nc < ny && (nc..ny).any(|i| iy.get(i) > 0) {
        return Ok(-1);
    }
    Ok(0)
}

/// `.Internal(compareNumericVersion(x, y))`: the elementwise comparison
/// of two lists of version components, recycled.
// R: util.c:do_compareNumericVersion
pub fn do_compare_numeric_version(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    args: robigo_rtcore::Args<'_>,
    _env: robigo_rtcore::Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> robigo_rtcore::RResult<()> {
    crate::row!("compareNumericVersion", true).check_arity(cx, call, args)?;
    let (x, y) = (args.root(0), args.root(1));
    if !attrib::is_vector(x.bind(cx)) {
        return Err(cx.error("invalid 'x' argument"));
    }
    if !attrib::is_vector(y.bind(cx)) {
        return Err(cx.error("invalid 'y' argument"));
    }
    let (nx, ny) = (x.bind(cx).len().unwrap_or(0), y.bind(cx).len().unwrap_or(0));
    let na = if nx > 0 && ny > 0 { nx.max(ny) } else { 0 };
    if na > 0 {
        for v in [x, y] {
            let r = v.bind(cx);
            if !matches!(r.sexptype(), VECSXP | EXPRSXP) {
                // VECTOR_ELT of an atomic vector
                let msg = format!("VECTOR_ELT() can only be applied to a 'list', not a '{}'", type_to_char(r));
                return Err(cx.error(&msg));
            }
        }
    }
    // (a package ALTREP component's INTEGER() is its class's Dataptr)
    let alt = |v: robigo_rtcore::Root<'_>, cx: &Cx| {
        v.bind(cx).as_vector::<Ref<'_>>().is_some_and(|l| (0..l.len()).any(|i| l.get(i).needs_rooted_altrep()))
    };
    if na > 0 && (alt(x, cx) || alt(y, cx)) {
        return Err(not_yet(cx, Some(call), "compareNumericVersion() of a package ALTREP vector"));
    }
    let res: Result<Vec<i32>, &'static str> =
        match (x.bind(cx).as_vector::<Ref<'_>>(), y.bind(cx).as_vector::<Ref<'_>>()) {
            (Some(xl), Some(yl)) => (0..na).map(|i| compare_numeric_version(xl.get(i % nx), yl.get(i % ny))).collect(),
            // (no comparison: one of them is empty)
            _ => Ok(Vec::new()),
        };
    let ans = match res {
        Ok(a) => a,
        Err(m) => return Err(cx.error(m)),
    };
    cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}

/// `.Internal(validUTF8(x))`: whether each string is valid UTF-8 (NA's
/// "NA" is).
// R: util.c:do_validUTF8
pub fn do_valid_utf8(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    args: robigo_rtcore::Args<'_>,
    _env: robigo_rtcore::Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> robigo_rtcore::RResult<()> {
    crate::row!("validUTF8", true).check_arity(cx, call, args)?;
    let ans: Vec<robigo_rtcore::Lgl> = match args.get(cx, 0).view() {
        robigo_rtcore::View::Str(v) => {
            (0..v.len()).map(|i| robigo_rtcore::Lgl(crate::raw::utf8_valid(v.get(i).bytes()) as i32)).collect()
        }
        _ => return Err(cx.error("invalid 'x' argument")),
    };
    cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}

/// `.Internal(validEnc(x))`: whether each string is valid in its
/// encoding: "bytes" and latin1 always; UTF-8 (marked, or native in a
/// UTF-8 locale) when it is valid UTF-8; native in the C locale always.
// R: util.c:do_validEnc
pub fn do_valid_enc(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    args: robigo_rtcore::Args<'_>,
    _env: robigo_rtcore::Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> robigo_rtcore::RResult<()> {
    crate::row!("validEnc", true).check_arity(cx, call, args)?;
    let utf8locale = cx.locale().utf8;
    let ans: Vec<robigo_rtcore::Lgl> = match args.get(cx, 0).view() {
        robigo_rtcore::View::Str(v) => (0..v.len())
            .map(|i| {
                let p = v.get(i);
                let ok = match p.enc() {
                    robigo_rtcore::Encoding::Bytes | robigo_rtcore::Encoding::Latin1 => true,
                    robigo_rtcore::Encoding::Utf8 => crate::raw::utf8_valid(p.bytes()),
                    // (mbcslocale is utf8locale in the locales robigo models)
                    _ if utf8locale => crate::raw::utf8_valid(p.bytes()),
                    _ => true,
                };
                robigo_rtcore::Lgl(ok as i32)
            })
            .collect(),
        _ => return Err(cx.error("invalid 'x' argument")),
    };
    cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}

/// `enc2native(x)` (code 0) and `enc2utf8(x)` (code 1): the strings in
/// that encoding, `x` itself when none needs translating, else a
/// duplicate. In a UTF-8 locale, `enc2native` is `enc2utf8`.
// R: util.c:do_enc2
pub fn do_enc2<const CODE: i32>(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    args: robigo_rtcore::Args<'_>,
    _env: robigo_rtcore::Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> robigo_rtcore::RResult<()> {
    let row = if CODE == 1 { crate::row!("enc2utf8") } else { crate::row!("enc2native") };
    row.check_arity(cx, call, args)?;
    check1arg(cx, args, call, "x")?;
    let x = args.root(0);
    let n = match x.bind(cx).view() {
        robigo_rtcore::View::Str(v) => v.len(),
        _ => return Err(cx.error_call(Some(call), "argument is not a character vector")),
    };
    let loc = cx.locale();
    let to_utf8 = CODE == 1 || loc.utf8;
    // (i, translated bytes, encoding) for each string that changes
    let mut changed: Vec<(usize, Vec<u8>, robigo_rtcore::Encoding)> = Vec::new();
    for i in 0..n {
        let c = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
        if c == cx.na_string() {
            continue;
        }
        let t = crate::coerce::text(c);
        let enc = c.enc();
        let ascii = t.is_ascii();
        if to_utf8 {
            if enc == robigo_rtcore::Encoding::Utf8 || ascii || enc == robigo_rtcore::Encoding::Bytes {
                continue;
            }
            match crate::text::to_utf8(t, loc) {
                Ok(b) => changed.push((i, b.into_owned(), robigo_rtcore::Encoding::Utf8)),
                Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
            }
        } else if matches!(enc, robigo_rtcore::Encoding::Utf8 | robigo_rtcore::Encoding::Latin1) {
            // ENC_KNOWN: to the native encoding (the C locale: neither
            // latin1 nor UTF-8)
            if ascii {
                continue;
            }
            match crate::text::to_native(t, loc) {
                Ok(b) => changed.push((i, b.into_owned(), robigo_rtcore::Encoding::Native)),
                Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
            }
        }
    }
    if changed.is_empty() {
        out.set(cx, x.bind(cx));
        return Ok(());
    }
    cx.scope(|cx, s| {
        let d = s.capture(cx, |cx, o| cx.duplicate(x, o))?;
        for (i, b, enc) in &changed {
            // one scope per string: its root ends with it (a scope for all
            // of them would hold one value-stack slot per string)
            cx.scope(|cx, s| {
                let c = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.mk_char(b, *enc)?.into())))?;
                cx.owned_list(d)?.set(*i, c);
                Ok(())
            })?;
        }
        out.set(cx, d.bind(cx));
        Ok(())
    })
}

/// A4's planted divergences (feature `diff-plant`, scripts/builtin-diff.py
/// plant) that a builtin the driver itself calls must not trip: whether
/// `call` is a case's own call, whose first argument is the case's symbol
/// `a1` (the driver's and base's calls never name it). Always false in a
/// build without the feature.
#[inline(always)]
pub fn a4_plant_case(cx: &Cx, call: robigo_rtcore::Root<'_>) -> bool {
    cfg!(feature = "diff-plant")
        && call
            .bind(cx)
            .as_cons()
            .and_then(|c| c.cdr().as_cons())
            .and_then(|a| a.car().as_sym())
            .is_some_and(|s| s.name(cx).bytes() == b"a1")
}

/// `.Internal(tabulate(bin, nbins))`: how often each of `1..nbins` occurs
/// in the integer vector `bin` (NA and values outside the range are
/// skipped); a double result for a long `bin`.
// R: util.c:do_tabulate
pub fn do_tabulate(
    cx: &mut Cx,
    call: robigo_rtcore::Root<'_>,
    args: robigo_rtcore::Args<'_>,
    _env: robigo_rtcore::Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> robigo_rtcore::RResult<()> {
    crate::row!("tabulate", true).check_arity(cx, call, args)?;
    let (input, nbin) = (args.root(0), args.root(1));
    if input.bind(cx).sexptype() != INTSXP {
        return Err(cx.error("invalid input"));
    }
    // XLENGTH(in)
    if input.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "tabulate() of a package ALTREP vector"));
    }
    if nbin.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "tabulate() with a package ALTREP 'nbins'"));
    }
    let nb = crate::coerce::vector::as_integer_warn(cx, nbin)?;
    if nb == crate::coerce::vector::NA_INTEGER || nb < 0 {
        return Err(cx.error("invalid 'nbin' argument"));
    }
    let nb = nb as usize;
    cx.build(out, |cx| {
        let x = input.bind(cx).as_vector::<i32>().unwrap();
        let n = x.len();
        // each x[i] that is not NA and in 1..=nb counts in y[x[i] - 1]
        fn count<Y: Copy + std::ops::AddAssign>(y: &mut [Y], one: Y, xs: impl Iterator<Item = i32>) {
            let nb = y.len();
            for v in xs {
                // (NA_INTEGER is negative)
                if v > 0 && v as usize <= nb {
                    y[v as usize - 1] += one;
                }
            }
        }
        if n > i32::MAX as usize {
            let mut ans = cx.alloc_vector::<f64>(nb)?;
            match x.dataptr_or_null() {
                Some(s) => count(ans.as_mut_slice(), 1.0, s.iter().copied()),
                None => count(ans.as_mut_slice(), 1.0, (0..n).map(|i| x.get(i))),
            }
            Ok(ans.finish().into())
        } else {
            let mut ans = cx.alloc_vector::<i32>(nb)?;
            match x.dataptr_or_null() {
                Some(s) => count(ans.as_mut_slice(), 1, s.iter().copied()),
                None => count(ans.as_mut_slice(), 1, (0..n).map(|i| x.get(i))),
            }
            Ok(ans.finish().into())
        }
    })
}

/// CRC-64/XZ as liblzma's `lzma_crc64` computes it (poly 0xC96C5795D7870F42,
/// reflected, init and final xor of all ones).
// R: xz src/liblzma/check/crc64_table.c + crc64_fast.c:lzma_crc64
fn lzma_crc64(bytes: &[u8]) -> u64 {
    const POLY: u64 = 0xC96C_5795_D787_0F42;
    const TABLE: [u64; 256] = {
        let mut t = [0u64; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u64;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 { (c >> 1) ^ POLY } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    let mut crc = !0u64;
    for &b in bytes {
        crc = TABLE[((crc ^ b as u64) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

/// `.Internal(crc64(input))`.
// R: util.c:do_crc64
pub fn do_crc64(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("crc64", true).check_arity(cx, call, args)?;
    let input = args.get(cx, 0);
    if input.sexptype() != STRSXP {
        return Err(cx.error("input must be a character string"));
    }
    let v = input.as_vector::<Char<'_>>().unwrap();
    let bytes: Vec<u8> = if v.is_empty() {
        Vec::new()
    } else {
        let c = v.get(0);
        if c == cx.na_string() { b"NA".to_vec() } else { c.bytes().to_vec() }
    };
    let hex = format!("{:x}", lzma_crc64(&bytes));
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(1)?;
        ans.set(0, cx.mk_char(hex.as_bytes(), Encoding::Native)?);
        Ok(ans.finish().into())
    })
}

/// `.Internal(icuSetCollate(...))`.
// R: util.c:do_ICUset
pub fn do_icuset(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    for i in 0..args.len() {
        let Some(tag) = args.name(cx, i) else {
            return Err(cx.error("all arguments must be named"));
        };
        let name = tag.name_bytes().to_vec();
        let x = args.get(cx, i);
        let val: Vec<u8> = match x.view() {
            View::Str(v) if v.len() == 1 => {
                let c = v.get(0);
                if c == cx.na_string() { b"NA".to_vec() } else { c.bytes().to_vec() }
            }
            _ => {
                let nm = String::from_utf8_lossy(&name);
                return Err(cx.error(&format!("invalid '{nm}' argument")));
            }
        };
        if name.as_slice() == b"locale" {
            match val.as_slice() {
                b"ASCII" => {
                    cx.set_icu_collate(robigo_rtcore::IcuCollate::Ascii);
                    cx.set_icu_override(true);
                }
                b"none" => {
                    cx.set_icu_collate(robigo_rtcore::IcuCollate::None);
                    cx.set_icu_override(true);
                }
                other => {
                    let s = String::from_utf8_lossy(other);
                    let target = if other == b"default" {
                        let env_icu = robigo_inputs::var("R_ICU_LOCALE").ok().filter(|v| !v.is_empty());
                        env_icu.unwrap_or_else(|| String::from_utf8_lossy(cx.locale_names().collate()).into_owned())
                    } else {
                        s.into_owned()
                    };
                    match robigo_rtcore::icu::Collator::open_default(&target) {
                        Ok(coll) => {
                            cx.set_icu_collator(coll);
                            cx.set_icu_override(true);
                        }
                        Err(robigo_rtcore::icu::OpenError::Locale(e)) => {
                            let orig = String::from_utf8_lossy(other);
                            return Err(cx.error(&format!("failed to set ICU locale {orig} ({e})")));
                        }
                        Err(robigo_rtcore::icu::OpenError::Collator(e)) => {
                            return Err(cx.error(&format!("failed to open ICU collator ({e})")));
                        }
                    }
                }
            }
        } else {
            let nm = String::from_utf8_lossy(&name);
            let sv = String::from_utf8_lossy(&val);
            let find = |k: &str| robigo_rtcore::icu::AT_TABLE.iter().find(|(n, _)| *n == k).map_or(-1, |&(_, v)| v);
            let (at, attr_val) = (find(&nm), find(&sv));
            if at >= 0 && attr_val >= 0 {
                // Lazily materialize system ICU collator if we were on the fast ICU4X root path.
                if cx.icu_collate() == robigo_rtcore::IcuCollate::Default {
                    let target = robigo_inputs::var("R_ICU_LOCALE")
                        .ok()
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| String::from_utf8_lossy(cx.locale_names().collate()).into_owned());
                    if let Ok(coll) = robigo_rtcore::icu::Collator::open_default(&target) {
                        cx.set_icu_collator(coll);
                    }
                }
                if let Some(coll) = cx.icu_collator() {
                    if at == 999 {
                        coll.set_strength(attr_val);
                    } else if coll.set_attribute(at, attr_val).is_err() {
                        return Err(cx.error("failed to set ICU collator attribute"));
                    }
                }
            }
        }
    }
    cx.build(out, |cx| Ok(cx.nil()))
}

/// `.Internal(icuGetCollate(type))`.
// R: util.c:do_ICUget
pub fn do_icuget(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("icuGetCollate", true).check_arity(cx, call, args)?;
    let owned: String;
    let ans: &[u8] = match cx.icu_collate() {
        robigo_rtcore::IcuCollate::Ascii => b"ASCII",
        robigo_rtcore::IcuCollate::Default => {
            let (ty, w) = crate::coerce::vector::as_integer(cx, args.get(cx, 0)).map_err(|m| cx.error_bytes(&m))?;
            crate::coerce::vector::coercion_warning(cx, w)?;
            if !(1..=2).contains(&ty) {
                return Err(cx.error("invalid 'type' value"));
            }
            b"root"
        }
        robigo_rtcore::IcuCollate::Custom => {
            let (ty, w) = crate::coerce::vector::as_integer(cx, args.get(cx, 0)).map_err(|m| cx.error_bytes(&m))?;
            crate::coerce::vector::coercion_warning(cx, w)?;
            if !(1..=2).contains(&ty) {
                return Err(cx.error("invalid 'type' value"));
            }
            owned = cx.icu_collator().and_then(|c| c.locale(ty == 2)).unwrap_or_else(|| "unknown".to_string());
            owned.as_bytes()
        }
        robigo_rtcore::IcuCollate::NotInUse | robigo_rtcore::IcuCollate::None => b"ICU not in use",
    };
    cx.build(out, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(1)?;
        v.set(0, cx.mk_char(ans, Encoding::Native)?);
        Ok(v.finish().into())
    })
}

/// `appl/pretty.c:R_pretty`: the "pretty" interval algorithm.
// R: appl/pretty.c:R_pretty
#[allow(clippy::too_many_arguments)]
pub fn r_pretty(
    cx: &mut Cx,
    lo: &mut f64,
    up: &mut f64,
    ndiv: &mut i32,
    min_n: i32,
    shrink_sml: f64,
    high_u_fact: [f64; 3],
    eps_correction: i32,
    return_bounds: bool,
) -> RResult<f64> {
    const ROUNDING_EPS: f64 = 1e-10;
    let h = high_u_fact[0];
    let h5 = high_u_fact[1];
    let f_min = high_u_fact[2];

    let (lo_, up_) = (*lo, *up);
    let dx = up_ - lo_;
    let cell;
    let i_small;
    if dx == 0.0 && up_ == 0.0 {
        cell = 1.0;
        i_small = true;
    } else {
        cell = lo_.abs().max(up_.abs());
        let mut u = 1.0 + if h5 >= 1.5 * h + 0.5 { 1.0 / (1.0 + h) } else { 1.5 / (1.0 + h5) };
        u *= 1.max(*ndiv) as f64 * f64::EPSILON;
        i_small = dx < cell * u * 3.0;
    }
    let cell = if i_small {
        let mut c = cell;
        if c > 10.0 {
            c = 9.0 + c / 10.0;
        }
        c *= shrink_sml;
        if min_n > 1 {
            c /= min_n as f64;
        }
        c
    } else {
        let mut c = dx;
        if c.is_finite() {
            if *ndiv > 1 {
                c /= *ndiv as f64;
            }
        } else if *ndiv < 2 {
            cx.warning(&format!("R_pretty(): infinite range; *ndiv={}, should have ndiv >= 2", *ndiv))?;
        } else {
            c = up_ / (*ndiv as f64) - lo_ / (*ndiv as f64);
        }
        c
    };

    let max_f = 1.25;
    let mut cell = cell;
    let subsmall = {
        let s = f_min * f64::MIN_POSITIVE;
        if s == 0.0 { f64::MIN_POSITIVE } else { s }
    };
    let fmt_g = |spec: &[u8], x: f64| -> String {
        if x.is_nan() {
            return "NaN".to_string();
        }
        if !x.is_finite() {
            return if x.is_sign_negative() { "-inf" } else { "inf" }.to_string();
        }
        let mut b = Vec::new();
        robigo_text::printf::Spec::parse(spec).unwrap().double(&mut b, x);
        String::from_utf8_lossy(&b).into_owned()
    };
    if cell < subsmall {
        if cell > 0.0 {
            let c_str = fmt_g(b"%.3g", cell);
            let s_str = fmt_g(b"%g", subsmall);
            cx.warning(&format!("R_pretty(): very small range 'cell'={c_str}, increased to {s_str}"))?;
        }
        cell = subsmall;
    } else if cell > f64::MAX / max_f {
        let lim = f64::MAX / max_f;
        let c_str = fmt_g(b"%.3g", cell);
        let l_str = fmt_g(b"%g", lim);
        cx.warning(&format!("R_pretty(): very large range 'cell'={c_str}, decreased to {l_str}"))?;
        cell = lim;
    }

    let base = 10.0f64.powf(cell.log10().floor());
    let mut unit = base;
    let u2 = 2.0 * base;
    if u2 - cell < h * (cell - unit) {
        unit = u2;
        let u5 = 5.0 * base;
        if u5 - cell < h5 * (cell - unit) {
            unit = u5;
            let u10 = 10.0 * base;
            if u10 - cell < h * (cell - unit) {
                unit = u10;
            }
        }
    }

    let mut ns = (lo_ / unit + ROUNDING_EPS).floor();
    let mut nu = (up_ / unit - ROUNDING_EPS).ceil();
    if eps_correction != 0 && (eps_correction > 1 || !i_small) {
        let eps = f64::EPSILON;
        let d_max = f64::MAX * (1.0 - 0.5 * eps);
        if lo_ < 0.0 {
            *lo *= 1.0 + eps;
        } else if lo_ > 0.0 {
            *lo *= 1.0 - eps;
        } else {
            *lo = -unit.min(f64::MIN_POSITIVE);
        }
        if up_ < 0.0 {
            *up *= 1.0 - eps;
        } else if up_ > 0.0 {
            if up_ < d_max {
                *up *= 1.0 + eps;
            }
        } else {
            *up = unit.min(f64::MIN_POSITIVE);
        }
    }
    while ns * unit > *lo + ROUNDING_EPS * unit {
        ns -= 1.0;
    }
    while !(ns * unit).is_finite() {
        ns += 1.0;
    }
    while nu * unit < *up - ROUNDING_EPS * unit {
        nu += 1.0;
    }
    while !(nu * unit).is_finite() {
        nu -= 1.0;
    }

    let mut k = (0.5 + nu - ns) as i32;
    if k < min_n {
        k = min_n - k;
        if lo_ == 0.0 && ns == 0.0 && up_ != 0.0 {
            nu += k as f64;
        } else if up_ == 0.0 && nu == 0.0 && lo_ != 0.0 {
            ns -= k as f64;
        } else if ns >= 0.0 {
            nu += (k / 2) as f64;
            ns -= (k / 2 + k % 2) as f64;
        } else {
            ns -= (k / 2) as f64;
            nu += (k / 2 + k % 2) as f64;
        }
        *ndiv = min_n;
    } else {
        *ndiv = k;
    }
    if return_bounds {
        if ns * unit < *lo {
            *lo = ns * unit;
        }
        if nu * unit > *up {
            *up = nu * unit;
        }
    } else {
        *lo = ns;
        *up = nu;
    }
    Ok(unit)
}

/// `.Internal(pretty(l, u, n, min.n, shrink.sml, high.u.fact, eps.correct, bounds))`.
// R: util.c:do_pretty
pub fn do_pretty(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("pretty", true).check_arity(cx, call, args)?;
    let (mut lo, w) = crate::coerce::vector::as_real(cx, args.get(cx, 0)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    if !lo.is_finite() {
        return Err(cx.error("invalid 'l' argument"));
    }
    let (mut up, w) = crate::coerce::vector::as_real(cx, args.get(cx, 1)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    if !up.is_finite() {
        return Err(cx.error("invalid 'u' argument"));
    }
    let (mut n, w) = crate::coerce::vector::as_integer(cx, args.get(cx, 2)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    if n == i32::MIN || n < 0 {
        return Err(cx.error("invalid 'n' argument"));
    }
    let (min_n, w) = crate::coerce::vector::as_integer(cx, args.get(cx, 3)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    if min_n == i32::MIN || min_n < 0 || min_n > n {
        return Err(cx.error("invalid 'min.n' argument"));
    }
    let (shrink, w) = crate::coerce::vector::as_real(cx, args.get(cx, 4)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    if !shrink.is_finite() || shrink <= 0.0 {
        return Err(cx.error("invalid 'shrink.sml' argument"));
    }
    let hf: [f64; 3] = cx.scope(|cx, s| {
        let hi = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, args.root(5), REALSXP, o))?;
        let hv = hi.bind(cx).as_vector::<f64>().unwrap();
        let z = |k: usize| if k < hv.len() { hv.get(k) } else { f64::NAN };
        let z0 = z(0);
        let z1 = z(1);
        let z2 = z(2);
        if !z0.is_finite() || z0 < 0.0 {
            return Err(cx.error("invalid 'high.u.bias' argument"));
        }
        if !z1.is_finite() || z1 < 0.0 {
            return Err(cx.error("invalid 'u5.bias' argument"));
        }
        if !z2.is_finite() || z2 <= 0.0 {
            return Err(cx.error("invalid 'f.min' argument"));
        }
        Ok([z0, z1, z2])
    })?;
    let (eps, w) = crate::coerce::vector::as_integer(cx, args.get(cx, 6)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    if eps == i32::MIN || !(0..=2).contains(&eps) {
        return Err(cx.error("'eps.correct' must be 0, 1, or 2"));
    }
    let bounds = as_logical(cx, args.get(cx, 7));
    if bounds == i32::MIN {
        return Err(cx.error("'bounds' must be TRUE or FALSE"));
    }
    let return_bounds = bounds != 0;
    let unit = r_pretty(cx, &mut lo, &mut up, &mut n, min_n, shrink, hf, eps, return_bounds)?;
    cx.build(out, |cx| {
        let l_ans = if return_bounds { 3 } else { 4 };
        let mut ans = cx.alloc_vector::<Ref<'_>>(l_ans)?;
        ans.set(0, cx.alloc_copy(&[lo])?.finish().into());
        ans.set(1, cx.alloc_copy(&[up])?.finish().into());
        ans.set(2, cx.alloc_copy(&[n])?.finish().into());
        let mut nm = cx.alloc_vector::<Char<'_>>(l_ans)?;
        if return_bounds {
            nm.set(0, cx.mk_char(b"l", Encoding::Native)?);
            nm.set(1, cx.mk_char(b"u", Encoding::Native)?);
            nm.set(2, cx.mk_char(b"n", Encoding::Native)?);
        } else {
            nm.set(0, cx.mk_char(b"ns", Encoding::Native)?);
            nm.set(1, cx.mk_char(b"nu", Encoding::Native)?);
            nm.set(2, cx.mk_char(b"n", Encoding::Native)?);
            nm.set(3, cx.mk_char(b"unit", Encoding::Native)?);
            ans.set(3, cx.alloc_copy(&[unit])?.finish().into());
        }
        let mut a = crate::attrib::Attrs::new();
        a.install(crate::attrib::Attr { tag: cx.sym(RSym::Names), value: nm.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}
