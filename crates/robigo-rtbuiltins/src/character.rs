use crate::arith::names_dim_dimnames;
use crate::attrib::{self, Attrs};
use crate::coerce::{Strings, Uncoercible};
use crate::text::to_native;
use crate::util::{as_logical, not_yet};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Built, Char, Cx, Diag, Dispatched, Encoding, Generic, Lgl, Out, RResult, Root};

const NA_INTEGER: i32 = i32::MIN;
use robigo_text::{Enc, Str};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NcharType {
    Bytes,
    Chars,
    Width,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Nchar {
    Count(i32),
    /// GNU R's -1: invalid multibyte string
    Invalid,
    /// GNU R's -2: not computable in "bytes" encoding
    Bytes,
}

/// `SHALLOW_DUPLICATE_ATTRIB(dst, src)` onto a rooted result (e.g. after
/// [`Cx::fill_strings`] or [`Cx::fill_list`]). Lives in `character` (which
/// `rtapi-cold-text.ld` places in `.text.cold`) so hot `.text` stays slim.
// R: attrib.c:shallow_duplicate
#[cold]
#[inline(never)]
pub(crate) fn shallow_duplicate_attrib(cx: &mut Cx, dst: Root<'_>, src: Root<'_>) -> RResult<()> {
    if !attrib::has_attrib(src.bind(cx)) {
        return Ok(());
    }
    cx.scope(|cx, s| {
        let (object, s4) = {
            let mut a = Attrs::new();
            a.copy_all(src.bind(cx));
            (a.object(), a.s4())
        };
        let al = s.capture(cx, |cx, o| {
            cx.build(o, |cx| {
                let mut a = Attrs::new();
                a.copy_all(src.bind(cx));
                a.pairlist(cx)
            })
        })?;
        if al.bind(cx).sexptype() != NILSXP {
            cx.set_attrib_list(dst, al);
        }
        if object {
            cx.set_object_bit(dst, true);
        }
        if let Some(b) = s4 {
            cx.set_s4_bit(dst, b);
        }
        Ok(())
    })
}

// R: character.c:R_nchar
#[inline]
fn ascii_width(p: &[u8]) -> i32 {
    let mut w = 0usize;
    for &b in p {
        w += usize::from(b.wrapping_sub(0x20) < 0x5f);
    }
    w as i32
}

#[cold]
#[inline(never)]
fn mbstowcs_len(s: &[u8]) -> Option<usize> {
    let mut n = 0;
    let mut i = 0;
    while i < s.len() {
        let (len, _) = robigo_text::mbrtowc_utf8(s, i);
        if len <= 0 {
            return None;
        }
        n += 1;
        i += len as usize;
    }
    Some(n)
}

#[cold]
#[inline(never)]
fn mbstowcs_width(s: &[u8]) -> Option<i32> {
    // Ri18n_wcswidth, which is -1 for a character of width -1 (then the count
    // of characters). Still validates the entire string before returning.
    let mut w = 0i32;
    let mut count = 0i32;
    let mut bad = false;
    let mut i = 0;
    while i < s.len() {
        let (len, wc) = robigo_text::mbrtowc_utf8(s, i);
        if len <= 0 {
            return None;
        }
        count += 1;
        if !bad {
            let now = robigo_text::ri18n_wcwidth(wc as u32);
            if now == -1 {
                bad = true;
            } else {
                w += now;
            }
        }
        i += len as usize;
    }
    Some(if bad { count } else { w })
}

#[cold]
#[inline(never)]
fn r_nchar_non_ascii(s: Str<'_>, ty: NcharType, allow_na: bool, loc: robigo_rtcore::Locale) -> Nchar {
    const NA: i32 = i32::MIN;
    let p = s.bytes();
    let invalid = || if allow_na { Nchar::Count(NA) } else { Nchar::Invalid };
    match (ty, s.enc()) {
        (NcharType::Chars, Enc::Utf8) => match std::str::from_utf8(p) {
            Ok(t) => Nchar::Count(t.chars().count() as i32),
            Err(_) => invalid(),
        },
        (NcharType::Chars, Enc::Native) if loc.utf8 => match mbstowcs_len(p) {
            Some(n) => Nchar::Count(n as i32),
            None => invalid(),
        },
        (NcharType::Width, Enc::Utf8) => match std::str::from_utf8(p) {
            Ok(t) => Nchar::Count(t.chars().map(|ch| robigo_text::ri18n_wcwidth(ch as u32)).sum()),
            Err(_) => invalid(),
        },
        (NcharType::Width, Enc::Native) if loc.utf8 => match mbstowcs_width(p) {
            Some(w) => Nchar::Count(w),
            None => invalid(),
        },
        _ => Nchar::Count(p.len() as i32),
    }
}

#[inline]
fn r_nchar_with_ascii(
    s: Option<Str<'_>>,
    known_ascii: Option<bool>,
    ty: NcharType,
    allow_na: bool,
    keep_na: bool,
    loc: robigo_rtcore::Locale,
) -> Nchar {
    const NA: i32 = i32::MIN;
    let Some(s) = s else {
        return Nchar::Count(if keep_na { NA } else { 2 });
    };
    let p = s.bytes();
    if ty == NcharType::Bytes {
        return Nchar::Count(p.len() as i32);
    }
    match s.enc() {
        Enc::Bytes => {
            if allow_na {
                Nchar::Count(NA)
            } else {
                Nchar::Bytes
            }
        }
        Enc::Latin1 => Nchar::Count(p.len() as i32),
        enc if known_ascii.unwrap_or_else(|| p.is_ascii()) => {
            Nchar::Count(if ty == NcharType::Width && (enc == Enc::Utf8 || loc.utf8) {
                ascii_width(p)
            } else {
                p.len() as i32
            })
        }
        _ => r_nchar_non_ascii(s, ty, allow_na, loc),
    }
}

// R: character.c:R_nchar
pub fn r_nchar(s: Option<Str<'_>>, ty: NcharType, allow_na: bool, keep_na: bool, loc: robigo_rtcore::Locale) -> Nchar {
    r_nchar_with_ascii(s, None, ty, allow_na, keep_na, loc)
}

// R: util.c:utf8clen
fn utf8clen(c: u8) -> usize {
    if c & 0xc0 != 0xc0 {
        return 1;
    }
    1 + match c & 0x3f {
        0x00..=0x1f => 1,
        0x20..=0x2f => 2,
        0x30..=0x37 => 3,
        0x38..=0x3b => 4,
        _ => 5,
    }
}

fn mbstowcs(s: &[u8]) -> Option<Vec<u32>> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let (len, wc) = robigo_text::mbrtowc_utf8(s, i);
        if len <= 0 {
            return None;
        }
        out.push(wc as u32);
        i += len as usize;
    }
    Some(out)
}

// R: character.c:do_nchar
pub fn do_nchar(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let nargs = args.len();
    if !(3..=4).contains(&nargs) {
        let n_s = nargs.to_string();
        let msg = cx.tr_r_nfmt(
            "%d argument passed to '%s' which requires %d to %d",
            "%d arguments passed to '%s' which requires %d to %d",
            nargs as u64,
            &[n_s.as_bytes(), b"nchar", b"3", b"4"],
        );
        return Err(cx.error_bytes(&msg));
    }
    let out = match cx.try_dispatch(&NCHAR, call, args, env, out)? {
        Dispatched::Done => return Ok(()),
        Dispatched::Default(out) => out,
    };
    let x = args.root(0);
    let requires = "'nchar()' requires a character vector";
    if x.bind(cx).sexptype() == INTSXP && attrib::inherits(x.bind(cx), b"factor") {
        return Err(cx.error(requires));
    }
    match Strings::check_and_len(cx, x.bind(cx)).map(|_| ()) {
        Ok(()) => {}
        Err(e @ (Uncoercible::Type(_) | Uncoercible::Env | Uncoercible::Deparse(_))) => {
            return Err(cx.error(&e.message()));
        }
        Err(Uncoercible::NotYet(what)) => return Err(not_yet(cx, Some(call), what)),
    }
    let ty = {
        let st = args.get(cx, 1);
        let t = st.as_vector::<Char<'_>>().and_then(|v| v.as_slice()).filter(|s| s.len() == 1).map(|s| s[0].bytes());
        match t {
            Some(t) if !t.is_empty() && b"bytes".starts_with(t) => Some(NcharType::Bytes),
            Some(t) if !t.is_empty() && b"chars".starts_with(t) => Some(NcharType::Chars),
            Some(t) if !t.is_empty() && b"width".starts_with(t) => Some(NcharType::Width),
            _ => None,
        }
    };
    let Some(ty) = ty else {
        if cfg!(feature = "diff-plant") {
            // PLANT(A4, error call): errorcall instead of GNU R's error()
            return Err(cx.error_call(Some(call), "invalid 'type' argument"));
        }
        return Err(cx.error("invalid 'type' argument"));
    };
    let allow_na = match as_logical(cx, args.get(cx, 2)) {
        i32::MIN => false,
        v => v != 0,
    };
    let keep_na = if nargs >= 4 {
        match as_logical(cx, args.get(cx, 3)) {
            i32::MIN => ty != NcharType::Width,
            v => v != 0,
        }
    } else {
        ty != NcharType::Width
    };
    let loc = cx.locale();
    // R: character.c:do_nchar coerces non-character inputs to STRSXP before
    // measuring; when `OutDec` warns, coerce REALSXP/CPLXSXP eagerly under
    // `&mut Cx` so `EncodeRealDrop0`/`EncodeComplex` warnings fire here.
    cx.scope(|cx, s| {
        let (ty_x, is_pkg_altrep) = {
            let r = x.bind(cx);
            (r.sexptype(), r.needs_rooted_altrep())
        };
        let sx = if !is_pkg_altrep
            && matches!(ty_x, REALSXP | CPLXSXP)
            && cx.decimal_mark_warning(&cx.out_dec()).is_some()
        {
            let snap = (ty_x == REALSXP && !attrib::has_attrib(x.bind(cx))).then(|| (cx.out_dec(), cx.scipen()));
            s.capture(cx, |cx, o| crate::coerce::vector::atomic_to_strings_mode(cx, x, false, snap, o))?
        } else {
            x
        };
        // allocVector(INTSXP, len), then the counts into it: an element GNU R
        // cannot count ends the attempt with its error, raised after it
        cx.build_with(out, |cx| {
            let v = Strings::of(cx, sx.bind(cx)).expect("robigo: checked");
            let mut r = cx.alloc_vector::<i32>(v.len())?;
            for (i, slot) in r.as_mut_slice().iter_mut().enumerate() {
                let res = match v.get_ascii(i) {
                    Some((s, ascii)) => r_nchar_with_ascii(Some(s), Some(ascii), ty, allow_na, keep_na, loc),
                    None => r_nchar_with_ascii(None, None, ty, allow_na, keep_na, loc),
                };
                match res {
                    // PLANT(A4, value): one more for the first of three strings
                    Nchar::Count(n) => *slot = n + (cfg!(feature = "diff-plant") && v.len() == 3 && i == 0) as i32,
                    e => return Ok(Built::fail(Diag::error(nchar_error(e, ty, i)))),
                }
            }
            let mut a = Attrs::new();
            names_dim_dimnames(cx, &mut a, x.bind(cx))?;
            a.apply(cx, &mut r)?;
            Ok(Built::done(r.finish()))
        })
    })
}

// R: character.c:do_nchar
fn nchar_error(e: Nchar, ty: NcharType, i: usize) -> String {
    match (e, ty) {
        (Nchar::Invalid, _) => format!("invalid multibyte string, element {}", i + 1),
        (_, NcharType::Chars) => {
            format!("number of characters is not computable in \"bytes\" encoding, element {}", i + 1)
        }
        _ => format!("width is not computable in \"bytes\" encoding, element {}", i + 1),
    }
}

const NCHAR: Generic = Generic::builtin("nchar");

// ---- strrep ---------------------------------------------------------------------

fn fill_repeat(buf: &mut Vec<u8>, b: &[u8], times: usize) {
    let total = b.len() * times;
    if total == 0 {
        return;
    }
    if b.len() == 1 {
        buf.resize(total, b[0]);
        return;
    }
    buf.reserve(total);
    buf.extend_from_slice(b);
    while buf.len() * 2 <= total {
        buf.extend_from_within(..);
    }
    if buf.len() < total {
        buf.extend_from_within(..total - buf.len());
    }
}

// R: character.c:do_strrep
pub fn do_strrep(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("strrep", true).check_arity(cx, call, args)?;
    let (x, n) = (args.root(0), args.root(1));
    // (a package ALTREP vector has no length or data robigo reads)
    if x.bind(cx).needs_rooted_altrep() || n.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "strrep() of a package ALTREP vector"));
    }
    let length = |cx: &Cx, v: Root<'_>| {
        let v = v.bind(cx);
        v.len().ok_or_else(|| format!("LENGTH or similar applied to {} object", crate::util::type2char(v.sexptype())))
    };
    let (nx, nn) = match (length(cx, x), length(cx, n)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(m), _) | (_, Err(m)) => return Err(cx.error(&m)),
    };
    if nx == 0 || nn == 0 {
        return cx.build(out, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()));
    }
    // STRING_ELT(x, .) and INTEGER(n) of anything else
    for (v, accessor, what, ty) in [(x, "STRING_ELT", "character vector", STRSXP), (n, "INTEGER", "integer", INTSXP)] {
        let t = v.bind(cx).sexptype();
        if t != ty {
            let m = format!("{accessor}() can only be applied to a '{what}', not a '{}'", crate::util::type2char(t));
            return Err(cx.error(&m));
        }
    }
    let ns = nx.max(nn);
    let res = out.root();
    cx.fill_strings(out, ns, |cx, fill| {
        let (xv, nv) = (x.bind(cx), n.bind(cx));
        let xs = xv.as_vector::<Char<'_>>().unwrap();
        let times = nv.as_ints().unwrap();
        let na = cx.na_string();
        let mut buf = Vec::new();
        // Fast cache for `nx == 1` (e.g. `strrep("x", (1:100000) %% 40)`):
        // cache the interned CHARSXP for small non-negative repeat counts.
        let mut single_cache: [Option<Char<'_>>; 64] = [None; 64];
        for i in fill.start()..ns {
            let el = if nx == 1 { xs.get(0) } else { xs.get(i % nx) };
            let ni = if nn == 1 { times[0] } else { times[i % nn] };
            let ch = if el == na || ni == NA_INTEGER {
                Ok(na)
            } else if ni < 0 {
                return Ok(Err(Diag::error("invalid 'times' value")));
            } else if nx == 1 && (ni as usize) < single_cache.len() {
                if let Some(cached) = single_cache[ni as usize] {
                    Ok(cached)
                } else {
                    let b = el.bytes();
                    if b.len() as f64 * ni as f64 > i32::MAX as f64 {
                        return Ok(Err(Diag::error("R character strings are limited to 2^31-1 bytes")));
                    }
                    buf.clear();
                    fill_repeat(&mut buf, b, ni as usize);
                    match cx.mk_char(&buf, el.enc()) {
                        Ok(c) => {
                            single_cache[ni as usize] = Some(c);
                            Ok(c)
                        }
                        Err(e) => Err(e),
                    }
                }
            } else {
                let b = el.bytes();
                // a feasible length, in double against integer overflow
                if b.len() as f64 * ni as f64 > i32::MAX as f64 {
                    return Ok(Err(Diag::error("R character strings are limited to 2^31-1 bytes")));
                }
                buf.clear();
                fill_repeat(&mut buf, b, ni as usize);
                cx.mk_char(&buf, el.enc())
            };
            if fill.put(i, ch)? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })?;
    // the names, if not recycled
    if ns == nx && attrib::names(x.bind(cx)).is_some() {
        cx.scope(|cx, s| {
            let al = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut a = Attrs::new();
                    if let Some(d) = attrib::names(x.bind(cx)) {
                        a.install(attrib::Attr { tag: cx.sym(robigo_rtcore::RSym::Names), value: d });
                    }
                    a.pairlist(cx)
                })
            })?;
            if al.bind(cx).sexptype() != NILSXP {
                cx.set_attrib_list(res, al);
            }
            Ok(())
        })?;
    }
    Ok(())
}

// ---- substr, startsWith (B2b) ------------------------------------------------

#[cold]
#[inline(never)]
fn substr_non_ascii<'g>(
    cx: &'g Cx,
    el: Char<'g>,
    start: i32,
    stop: i32,
    i: usize,
    mbcs: bool,
    last_valid: &mut Option<Char<'g>>,
) -> Result<Result<Char<'g>, robigo_rtcore::NeedGc>, Diag<'static>> {
    let b = el.bytes();
    let enc = el.enc();
    let by_char = enc == Encoding::Utf8 || (enc == Encoding::Native && mbcs);
    let (from, to) = if by_char {
        // R: character.c:substr — UTF-8-marked strings use strict
        // RFC 3629 validation (utf8ValidStr); native-encoded strings
        // in a UTF-8 locale use mbrtowc (which accepts 5/6-byte forms).
        if *last_valid != Some(el) {
            if enc == Encoding::Utf8 {
                if std::str::from_utf8(b).is_err() {
                    return Err(Diag::error(format!("invalid multibyte string, element {}", i + 1)));
                }
            } else if mbstowcs_len(b).is_none() {
                return Err(Diag::error(format!("invalid multibyte string, element {}", i + 1)));
            }
            *last_valid = Some(el);
        }
        let mut p = 0;
        let mut ci = 0;
        while ci < start - 1 && p < b.len() {
            p += utf8clen(b[p]);
            ci += 1;
        }
        let from = p.min(b.len());
        while ci < stop && p < b.len() {
            p += utf8clen(b[p]);
            ci += 1;
        }
        (from, p.min(b.len()))
    } else {
        let (sa_u, so_u) = (start as usize, stop as usize);
        if sa_u - 1 < b.len() { (sa_u - 1, so_u.min(b.len())) } else { (0, 0) }
    };
    Ok(if from == to {
        Ok(cx.blank_string())
    } else if from == 0 && to == b.len() {
        Ok(el)
    } else {
        crate::util::mk_char_checked(cx, &b[from..to], enc)
    })
}

// R: character.c:do_substr, substr
pub fn do_substr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("substr", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("extracting substrings from a non-character object"));
    }
    if x.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "substr() of a package ALTREP vector"));
    }
    let len = x.bind(cx).len().unwrap_or(0);
    let (sa_root, so_root) = (args.root(1), args.root(2));
    if len > 0 {
        let (sa, so) = (sa_root.bind(cx), so_root.bind(cx));
        let k = sa.len().unwrap_or(0);
        let l = so.len().unwrap_or(0);
        if sa.sexptype() != INTSXP || k == 0 || (so.sexptype() != NILSXP && (so.sexptype() != INTSXP || l == 0)) {
            return Err(cx.error("invalid substring arguments"));
        }
    }
    let mbcs = cx.locale().utf8;
    let res = out.root();
    cx.fill_strings(out, len, |cx, fill| {
        if len == 0 {
            return Ok(Ok(()));
        }
        let v = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        let sa_view = match sa_root.bind(cx).view() {
            robigo_rtcore::View::Int(v) => v,
            _ => unreachable!("checked INTSXP"),
        };
        let so_ref = so_root.bind(cx);
        let so_view = if so_ref.sexptype() == NILSXP {
            None
        } else {
            match so_ref.view() {
                robigo_rtcore::View::Int(v) => Some(v),
                _ => unreachable!("checked INTSXP"),
            }
        };
        let k = sa_view.len();
        let l = so_view.as_ref().map_or(1, |v| v.len());
        let na = cx.na_string();
        let blank = cx.blank_string();
        let mut last_valid: Option<Char<'_>> = None;
        for i in fill.start()..len {
            let mut start = sa_view.get(if k == 1 { 0 } else { i % k });
            let stop = match &so_view {
                None => i32::MAX,
                Some(sv) => sv.get(if l == 1 { 0 } else { i % l }),
            };
            let el = v.get(i);
            let ch = if el == na || start == NA_INTEGER || stop == NA_INTEGER {
                Ok(na)
            } else {
                if start < 1 {
                    start = 1;
                }
                if start > stop {
                    Ok(blank)
                } else if el.is_ascii() {
                    let b = el.bytes();
                    let (sa_u, so_u) = (start as usize, stop as usize);
                    if sa_u > b.len() {
                        Ok(blank)
                    } else if sa_u == 1 && so_u >= b.len() {
                        Ok(el)
                    } else {
                        crate::util::mk_char_joined_checked(cx, &b[sa_u - 1..so_u.min(b.len())], true, Encoding::Native)
                    }
                } else {
                    match substr_non_ascii(cx, el, start, stop, i, mbcs, &mut last_valid) {
                        Ok(ch) => ch,
                        Err(d) => return Ok(Err(d)),
                    }
                }
            };
            if fill.put(i, ch)? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })?;
    shallow_duplicate_attrib(cx, res, x)?;
    Ok(())
}

#[inline]
fn fix_matches(a: &[u8], b: &[u8], ends: bool) -> i32 {
    (if ends { a.ends_with(b) } else { a.starts_with(b) }) as i32
}

#[cold]
#[inline(never)]
fn starts_with_general<'g>(
    cx: &'g Cx,
    xv: robigo_rtcore::Vector<'g, Char<'g>>,
    fv: robigo_rtcore::Vector<'g, Char<'g>>,
    n: usize,
    ends: bool,
    loc: robigo_rtcore::Locale,
) -> Result<Built<'g, 'static, ()>, robigo_rtcore::NeedGc> {
    use std::borrow::Cow;
    let na = cx.na_string();
    let (n1, n2) = (xv.len(), fv.len());
    let to_utf8_cow = |c: Char<'g>| -> Result<Option<Cow<'g, [u8]>>, Diag<'static>> {
        if c == na {
            return Ok(None);
        }
        if c.is_ascii() {
            return Ok(Some(Cow::Borrowed(c.bytes())));
        }
        crate::text::to_utf8(crate::coerce::text(c), loc).map(Some).map_err(|e| Diag::error(e.to_string()))
    };
    let mut r = cx.alloc_vector::<Lgl>(n)?;
    let dst = r.as_mut_slice();
    if n2 <= 64 && n2 <= n1 {
        let mut ys: Vec<Option<Cow<'g, [u8]>>> = Vec::with_capacity(n2);
        for j in 0..n2 {
            match to_utf8_cow(fv.get(j)) {
                Ok(b) => ys.push(b),
                Err(d) => return Ok(Built::fail(d)),
            }
        }
        for (i, slot) in dst.iter_mut().enumerate() {
            let a = match to_utf8_cow(xv.get(i)) {
                Ok(b) => b,
                Err(d) => return Ok(Built::fail(d)),
            };
            *slot = match (a, &ys[if n2 == 1 { 0 } else { i % n2 }]) {
                (Some(a), Some(b)) => Lgl(fix_matches(&a, b, ends)),
                _ => Lgl::NA,
            };
        }
    } else {
        for (i, slot) in dst.iter_mut().enumerate() {
            let a = match to_utf8_cow(xv.get(if n1 == 1 { 0 } else { i % n1 })) {
                Ok(b) => b,
                Err(d) => return Ok(Built::fail(d)),
            };
            let b = match to_utf8_cow(fv.get(if n2 == 1 { 0 } else { i % n2 })) {
                Ok(b) => b,
                Err(d) => return Ok(Built::fail(d)),
            };
            *slot = match (a, b) {
                (Some(a), Some(b)) => Lgl(fix_matches(&a, &b, ends)),
                _ => Lgl::NA,
            };
        }
    }
    Ok(Built::done(r.finish()))
}

fn do_starts_with_impl(cx: &mut Cx, call: Root<'_>, args: Args<'_>, out: Out<'_>, ends: bool) -> RResult<()> {
    let row = if ends { crate::row!("endsWith", true) } else { crate::row!("startsWith", true) };
    row.check_arity(cx, call, args)?;
    let (x, fix) = (args.root(0), args.root(1));
    if x.bind(cx).sexptype() != STRSXP || fix.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("non-character object(s)"));
    }
    let loc = cx.locale();
    cx.build_with(out, |cx| {
        let xv = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        let fv = fix.bind(cx).as_vector::<Char<'_>>().unwrap();
        let (n1, n2) = (xv.len(), fv.len());
        let n = if n1 > 0 && n2 > 0 { n1.max(n2) } else { 0 };
        if n == 0 {
            return Ok(Built::done(cx.alloc_vector::<Lgl>(0)?.finish()));
        }
        let na = cx.na_string();
        if n2 == 1 {
            let f0 = fv.get(0);
            if f0 == na {
                return Ok(Built::done(cx.alloc_with(n, |_| Lgl::NA)?.finish()));
            }
            if f0.is_ascii() {
                // R: character.c:do_startsWith — ASCII matching does not
                // translate `x` in UTF-8 or single-byte locales.
                let y = f0.bytes();
                let r = cx.alloc_with(n, |i| {
                    let c = xv.get(i);
                    if c == na { Lgl::NA } else { Lgl(fix_matches(c.bytes(), y, ends)) }
                })?;
                return Ok(Built::done(r.finish()));
            }
        }
        starts_with_general(cx, xv, fv, n, ends, loc)
    })
}

/// `.Internal(startsWith(x, prefix))` (`CODE` 0), `endsWith` (1).
// R: character.c:do_startsWith
pub fn do_starts_with<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    do_starts_with_impl(cx, call, args, out, CODE != 0)
}

/// `nzchar(x, keepNA = FALSE)`: whether each string of `x` (coerced to
/// character) is not empty; NA is TRUE (its "NA"), or NA with `keepNA`.
// R: character.c:do_nzchar
pub fn do_nzchar(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let nargs = args.len();
    if !(1..=2).contains(&nargs) {
        let n_s = nargs.to_string();
        let msg = cx.tr_r_nfmt(
            "%d argument passed to '%s' which requires %d to %d",
            "%d arguments passed to '%s' which requires %d to %d",
            nargs as u64,
            &[n_s.as_bytes(), b"nzchar", b"1", b"2"],
        );
        return Err(cx.error_call_bytes(Some(call), &msg));
    }
    crate::util::check1arg(cx, args, call, "x")?;
    if cfg!(feature = "diff-plant") && nargs == 2 && args.get(cx, 0).len() == Some(3) {
        // PLANT(A4, stdout): output GNU R does not print (for two arguments:
        // the driver's and base's own calls pass one)
        cx.rprintf(b"a4plant\n");
    }
    let x0 = args.get(cx, 0);
    if x0.sexptype() == INTSXP && attrib::inherits(x0, b"factor") {
        return Err(cx.error("'nzchar()' requires a character vector"));
    }
    let keep_na = nargs > 1 && {
        let k = as_logical(cx, args.get(cx, 1));
        k != i32::MIN && k != 0
    };
    let x = args.root(0);
    let fill_nz = |cx: &mut Cx, s: Root<'_>, out: Out<'_>| -> RResult<()> {
        cx.build_with(out, |cx| {
            let Some(v) = s.bind(cx).as_vector::<Char<'_>>() else {
                return Ok(Built::fail(Diag::error("'nzchar()' requires a character vector")));
            };
            let na = cx.na_string();
            let mut ans = cx.alloc_vector::<Lgl>(v.len())?;
            for (i, dst) in ans.as_mut_slice().iter_mut().enumerate() {
                let c = v.get(i);
                *dst = if keep_na && c == na { Lgl::NA } else { Lgl(!c.bytes().is_empty() as i32) };
            }
            Ok(Built::done(ans.finish()))
        })
    };
    if x.bind(cx).sexptype() == STRSXP {
        return fill_nz(cx, x, out);
    }
    cx.scope(|cx, s| {
        let coerced = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector_with(cx, x, STRSXP, false, o))?;
        fill_nz(cx, coerced, out)
    })
}

// R: util.c:do_encodeString
pub fn do_encode_string(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    use robigo_text::string::Justify;
    crate::row!("encodeString", true).check_arity(cx, call, args)?;
    let x = args.get(cx, 0);
    if x.sexptype() != STRSXP {
        return Err(cx.error("a character vector argument expected"));
    }
    const NA: i32 = i32::MIN;
    let wa = args.get(cx, 1);
    let mut w = if wa.sexptype() == NILSXP {
        NA
    } else {
        let (v, warn) = crate::coerce::vector::as_integer(cx, wa).map_err(|m| cx.error_bytes(&m))?;
        crate::coerce::vector::coercion_warning(cx, warn)?;
        v
    };
    if w != NA && w < 0 {
        return Err(cx.error("invalid 'width' value"));
    }
    let q = args.get(cx, 2);
    let qv = q.as_vector::<Char<'_>>().filter(|v| v.len() == 1);
    let Some(qv) = qv else {
        return Err(cx.error("invalid 'quote' value"));
    };
    let loc = cx.locale();
    let cs = match to_native(crate::coerce::text(qv.get(0)), loc) {
        Ok(c) => c.into_owned(),
        Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
    };
    let quote = cs.first().copied().unwrap_or(0);
    if cs.len() > 1 {
        cx.warning("only the first character of 'quote' will be used")?;
    }
    let (justify, jwarn) = crate::coerce::vector::as_integer(cx, args.get(cx, 3)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, jwarn)?;
    if justify == NA || !(0..=3).contains(&justify) {
        return Err(cx.error("invalid 'justify' value"));
    }
    if justify == 3 {
        w = 0;
    }
    let na = as_logical(cx, args.get(cx, 4));
    if na == NA {
        return Err(cx.error("invalid 'na.encode' value"));
    }
    let na = na != 0;
    let pp = robigo_text::PrintParams { locale: crate::text::ctype(loc), ..robigo_text::PrintParams::DEFAULT };
    let jt = [Justify::Left, Justify::Right, Justify::Centre, Justify::None][justify as usize];
    let x = args.root(0);
    if x.bind(cx).needs_rooted_altrep() {
        return cx.scope(|cx, s| {
            let mat = s.capture(cx, |cx, o| cx.altrep_to_std_vec(x, false, o))?;
            encode_string_std(cx, mat, x, w, quote, jt, na, &pp, out)
        });
    }
    encode_string_std(cx, x, x, w, quote, jt, na, &pp, out)
}

#[allow(clippy::too_many_arguments)]
fn encode_string_std(
    cx: &mut Cx,
    src: Root<'_>,
    attr_src: Root<'_>,
    w: i32,
    quote: u8,
    jt: robigo_text::string::Justify,
    na: bool,
    pp: &robigo_text::PrintParams<'_>,
    out: Out<'_>,
) -> RResult<()> {
    use robigo_text::string::{Justify, encode_string, rstrlen};
    cx.build(out, |cx| {
        let xv = src.bind(cx).as_vector::<Char<'_>>().unwrap();
        let nas = cx.na_string();
        let mut w = w;
        if w == i32::MIN && !matches!(jt, Justify::None) {
            w = 0;
            for i in 0..xv.len() {
                let c = xv.get(i);
                if na || c != nas {
                    let t = if c == nas { robigo_text::Str::ascii(b"NA") } else { crate::coerce::text(c) };
                    w = w.max(rstrlen(t, quote, pp.locale));
                }
            }
            if quote != 0 {
                w += 2;
            }
        }
        let mut ans = cx.alloc_vector::<Char<'_>>(xv.len())?;
        let mut b = Vec::new();
        for i in 0..xv.len() {
            let c = xv.get(i);
            if !na && c == nas {
                ans.set(i, c);
                continue;
            }
            b.clear();
            let utf8 = c != nas && c.enc() == Encoding::Utf8;
            let s = (c != nas).then(|| crate::coerce::text(c));
            encode_string(&mut b, s, w, quote, jt, utf8, pp);
            ans.set(i, cx.mk_char(&b, if utf8 { Encoding::Utf8 } else { Encoding::Native })?);
        }
        let mut a = crate::attrib::Attrs::new();
        a.copy_all(attr_src.bind(cx));
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

fn native_bytes(cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<Vec<u8>> {
    let r = {
        let c = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
        to_native(crate::coerce::text(c), cx.locale()).map(|b| b.into_owned())
    };
    r.map_err(|_| cx.error("translating strings with \"bytes\" encoding is not allowed"))
}

/// `iswctype(wc, class)` in the C library's locale (`isalpha` and the like
/// of a byte in a single-byte locale: ASCII only, the C locale's).
#[inline]
fn isw(class: robigo_text::tre::Class, wc: u32, loc: robigo_text::Locale) -> bool {
    class.contains(wc, loc)
}

const RESERVED: [&[u8]; 19] = [
    b"NULL",
    b"NA",
    b"TRUE",
    b"FALSE",
    b"Inf",
    b"NaN",
    b"NA_integer_",
    b"NA_real_",
    b"NA_character_",
    b"NA_complex_",
    b"function",
    b"while",
    b"repeat",
    b"for",
    b"if",
    b"in",
    b"else",
    b"next",
    b"break",
];

// R: gram.y:isValidName
pub fn check_valid_name(locale: robigo_rtcore::Locale, name: &[u8]) -> Result<bool, Vec<u8>> {
    use robigo_text::tre::Class;
    let loc = crate::text::ctype(locale);
    if loc.mbcs() {
        let mut n = name.len();
        let (used, wc) = robigo_text::mbrtowc_checked(name, 0, n)?;
        let mut p = used;
        n -= used;
        if used == 0 {
            return Ok(false);
        }
        if wc != b'.' as i32 && !isw(Class::Alpha, wc as u32, loc) {
            return Ok(false);
        }
        // we don't care about other than ASCII digits
        if wc == b'.' as i32 && name.get(p).is_some_and(u8::is_ascii_digit) {
            return Ok(false);
        }
        loop {
            let (used, wc) = robigo_text::mbrtowc_checked(name, p, n)?;
            if used == 0 {
                break;
            }
            if !(isw(Class::Alnum, wc as u32, loc) || wc == b'.' as i32 || wc == b'_' as i32) {
                break;
            }
            p += used;
            n -= used;
        }
        if p != name.len() {
            return Ok(false);
        }
    } else {
        let c = name.first().copied().unwrap_or(0);
        if c != b'.' && !isw(Class::Alpha, c as u32, loc) {
            return Ok(false);
        }
        if c == b'.' && name.get(1).is_some_and(u8::is_ascii_digit) {
            return Ok(false);
        }
        if !name[1..].iter().all(|&c| isw(Class::Alnum, c as u32, loc) || c == b'.' || c == b'_') {
            return Ok(false);
        }
    }
    Ok(name == b"..." || !RESERVED.contains(&name))
}

/// `isValidName(name)`: whether the native string `name` is a syntactic
/// name (a letter, or a dot not followed by a digit, then letters, digits,
/// dots and underscores, by the C library's classes) and not a reserved
/// word. An invalid multibyte string before the first character that
/// disqualifies it is `Mbrtowc`'s error.
// R: gram.y:isValidName
pub fn is_valid_name(cx: &mut Cx, name: &[u8]) -> RResult<bool> {
    check_valid_name(cx.locale(), name).map_err(|msg| cx.error_bytes(&msg))
}

#[cold]
#[inline(never)]
fn make_name_non_ascii(
    el: Char<'_>,
    i: usize,
    allow: bool,
    rloc: robigo_rtcore::Locale,
    loc: robigo_text::Locale,
    tmp: &mut Vec<u8>,
) -> Result<(), Diag<'static>> {
    use robigo_text::tre::Class;
    let this = to_native(crate::coerce::text(el), rloc)
        .map_err(|_| Diag::error("translating strings with \"bytes\" encoding is not allowed"))?;
    let need_prefix = if loc.mbcs() && !this.is_empty() {
        let (used, wc) = robigo_text::mbrtowc_checked(&this, 0, 6).map_err(Diag::error_bytes)?;
        if wc == b'.' as i32 {
            this.len() > used && {
                let (_, wc) = robigo_text::mbrtowc_checked(&this, used, 6).map_err(Diag::error_bytes)?;
                isw(Class::Digit, wc as u32, loc)
            }
        } else {
            !isw(Class::Alpha, wc as u32, loc)
        }
    } else if this.first() == Some(&b'.') {
        this.get(1).is_some_and(u8::is_ascii_digit)
    } else {
        !isw(Class::Alpha, this.first().copied().unwrap_or(0) as u32, loc)
    };
    tmp.clear();
    tmp.reserve(this.len() + 2);
    if need_prefix {
        tmp.push(b'X');
    }
    tmp.extend_from_slice(&this);
    let keep = |wc: u32| wc == b'.' as u32 || (allow && wc == b'_' as u32) || isw(Class::Alnum, wc, loc);
    if loc.mbcs() {
        // this cannot lengthen the string
        let Some(wstr) = mbstowcs(tmp) else {
            return Err(Diag::error(format!("invalid multibyte string {}", i + 1)));
        };
        tmp.clear();
        for wc in wstr {
            crate::raw::inttomb(if keep(wc) { wc } else { b'.' as u32 } as i32, tmp);
        }
    } else {
        for b in tmp.iter_mut() {
            if !keep(*b as u32) {
                *b = b'.';
            }
        }
    }
    // do we have a reserved word? If so the name is invalid
    if !check_valid_name(rloc, tmp).map_err(Diag::error_bytes)? {
        tmp.push(b'.');
    }
    Ok(())
}

// R: character.c:do_makenames
pub fn do_make_names(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("make.names", true).check_arity(cx, call, args)?;
    let names_root = args.root(0);
    if names_root.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("non-character names"));
    }
    if names_root.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "make.names() of a package ALTREP vector"));
    }
    let n = names_root.bind(cx).len().unwrap();
    if args.get(cx, 1).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "make.names() of a package ALTREP vector"));
    }
    let allow = as_logical(cx, args.get(cx, 1));
    if allow == NA_INTEGER {
        return Err(cx.error("invalid 'allow_' value"));
    }
    let allow = allow != 0;
    let rloc = cx.locale();
    let loc = crate::text::ctype(rloc);
    cx.fill_strings(out, n, |cx, fill| {
        let xv = names_root.bind(cx).as_vector::<Char<'_>>().unwrap();
        let mut tmp = Vec::with_capacity(64);
        for i in fill.start()..n {
            let el = xv.get(i);
            let ch = if el.is_ascii() {
                let b = el.bytes();
                let need_prefix = match b.first() {
                    Some(b'.') => b.get(1).is_some_and(u8::is_ascii_digit),
                    Some(&c) => !c.is_ascii_alphabetic(),
                    None => true,
                };
                let all_ok = !need_prefix
                    && b[1..].iter().all(|&c| c.is_ascii_alphanumeric() || c == b'.' || (allow && c == b'_'));
                if all_ok && (b == b"..." || !RESERVED.contains(&b)) {
                    // Already a valid syntactic ASCII name (never NA_STRING,
                    // since "NA" is in RESERVED).
                    Ok(el)
                } else {
                    tmp.clear();
                    tmp.reserve(b.len() + 2);
                    if need_prefix {
                        tmp.push(b'X');
                    }
                    for &c in b {
                        tmp.push(if c.is_ascii_alphanumeric() || c == b'.' || (allow && c == b'_') { c } else { b'.' });
                    }
                    if tmp != b"..." && RESERVED.contains(&tmp.as_slice()) {
                        tmp.push(b'.');
                    }
                    crate::util::mk_char_joined_checked(cx, &tmp, true, Encoding::Native)
                }
            } else {
                if let Err(d) = make_name_non_ascii(el, i, allow, rloc, loc, &mut tmp) {
                    return Ok(Err(d));
                }
                crate::util::mk_char_checked(cx, &tmp, Encoding::Native)
            };
            if fill.put(i, ch)? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })
}

enum Cased {
    Na,
    Text(Vec<u8>, Encoding),
}

/// `.Internal(tolower(x))` (CODE 0) and `.Internal(toupper(x))` (CODE 1):
/// each string with its characters mapped by the C library's `towlower`
/// or `towupper`; a UTF-8 (or latin1, in a locale that is not latin1)
/// string comes back UTF-8, another native; the attributes are kept.
// R: character.c:do_tolower
pub fn do_tolower<const CODE: i32>(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    _env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    use robigo_text::tre::{towlower, towupper};
    let row = if CODE == 1 { crate::row!("toupper", true) } else { crate::row!("tolower", true) };
    row.check_arity(cx, call, args)?;
    let x = args.root(0);
    // coercion is done in wrapper
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("non-character argument"));
    }
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "tolower/toupper of a package ALTREP vector"));
    }
    let n = x.bind(cx).len().unwrap();
    // Fast path: when every element is NA or ASCII, case conversion is pure
    // ASCII byte mapping into one reused buffer via `cx.fill_strings` (no
    // per-string Vec allocations, no wide-char conversion, no GC restart).
    let all_ascii = {
        let xv = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        let na = cx.na_string();
        xv.as_slice().is_some_and(|s| s.iter().all(|&c| c == na || c.is_ascii()))
    };
    if all_ascii {
        let res = out.root();
        cx.fill_strings(out, n, |cx, fill| {
            let xs = x.bind(cx).as_vector::<Char<'_>>().unwrap().as_slice().unwrap();
            let na = cx.na_string();
            let mut buf = Vec::with_capacity(64);
            for i in fill.start()..n {
                let c = xs[i];
                let ch = if c == na {
                    Ok(na)
                } else {
                    let b = c.bytes();
                    buf.clear();
                    buf.extend_from_slice(b);
                    if CODE == 1 {
                        buf.make_ascii_uppercase();
                    } else {
                        buf.make_ascii_lowercase();
                    }
                    cx.mk_char(&buf, Encoding::Native)
                };
                if fill.put(i, ch)? {
                    return Ok(Ok(()));
                }
            }
            Ok(Ok(()))
        })?;
        // SHALLOW_DUPLICATE_ATTRIB(y, x): this copies the class, if any
        shallow_duplicate_attrib(cx, res, x)?;
        return Ok(());
    }
    let rloc = cx.locale();
    let loc = crate::text::ctype(rloc);
    let map = |wc: u32| if CODE == 1 { towupper(wc, loc) } else { towlower(wc, loc) };
    // IS_UTF8, or IS_LATIN1 in a locale that is not latin1 (none here is)
    let use_utf8 = (0..n).any(|i| {
        let e = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i).enc();
        matches!(e, Encoding::Utf8 | Encoding::Latin1)
    });
    let mut ys: Vec<Cased> = Vec::with_capacity(n);
    for i in 0..n {
        let c = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
        if c == cx.na_string() {
            ys.push(Cased::Na);
            continue;
        }
        if !(loc.mbcs() || use_utf8) {
            let mut xi = native_bytes(cx, x, i)?;
            for b in xi.iter_mut() {
                *b = map(*b as u32) as u8;
            }
            ys.push(Cased::Text(xi, Encoding::Native));
            continue;
        }
        let enc = c.enc();
        if use_utf8 && matches!(enc, Encoding::Utf8 | Encoding::Latin1) {
            // (latin1 by translateCharUTF8, in case it is really in CP1252)
            let xi = match crate::text::to_utf8(crate::coerce::text(c), rloc) {
                Ok(b) => b.into_owned(),
                Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
            };
            let mut cbuf = Vec::with_capacity(xi.len());
            for wc in utf8towcs(cx, &xi)? {
                crate::raw::inttomb(map(wc) as i32, &mut cbuf);
            }
            ys.push(Cased::Text(cbuf, Encoding::Utf8));
        } else {
            let xi = native_bytes(cx, x, i)?;
            if !loc.mbcs() && !xi.is_ascii() {
                return Err(not_yet(cx, None, "tolower/toupper of a native non-ASCII string in a single-byte locale"));
            }
            let Some(wc) = mbstowcs(&xi) else {
                return Err(cx.error(&format!("invalid multibyte string {}", i + 1)));
            };
            let mut cbuf = Vec::with_capacity(xi.len());
            for w in wc {
                crate::raw::inttomb(map(w) as i32, &mut cbuf);
            }
            // markKnown(cbuf, el): the string was native
            ys.push(Cased::Text(cbuf, Encoding::Native));
        }
    }
    cx.build(out, |cx| {
        let mut y = cx.alloc_vector::<Char<'_>>(n)?;
        for (i, s) in ys.iter().enumerate() {
            y.set(
                i,
                match s {
                    Cased::Na => cx.na_string(),
                    Cased::Text(b, e) => cx.mk_char(b, *e)?,
                },
            );
        }
        // SHALLOW_DUPLICATE_ATTRIB(y, x): this copies the class, if any
        let mut a = Attrs::new();
        a.copy_all(x.bind(cx));
        a.apply(cx, &mut y)?;
        Ok(y.finish().into())
    })
}

#[derive(Clone, Copy)]
struct TrRange {
    first: u32,
    last: u32,
}

/// `tr_build_spec(s, trs)` / `wtr_build_spec(s, trs)`: `s` as characters
/// and ranges (`a-z`), the decreasing range's error raised as each is
/// read. `fmt` writes a character into the message (`%c` / `%lc`). With
/// `bytes` (tr_build_spec's `const char *`) the range ends compare as
/// x86's signed `char`.
// R: character.c:wtr_build_spec, character.c:tr_build_spec
fn tr_build_spec(cx: &mut Cx, s: &[u32], bytes: bool, fmt: fn(u32, &mut Vec<u8>)) -> RResult<Vec<TrRange>> {
    let key = |c: u32| if bytes { c as u8 as i8 as i64 } else { c as i64 };
    let len = s.len();
    let mut out = Vec::with_capacity(len);
    let mut i = 0;
    while i + 2 < len {
        if s[i + 1] == b'-' as u32 {
            if key(s[i]) > key(s[i + 2]) {
                let mut m = b"decreasing range specification ('".to_vec();
                fmt(s[i], &mut m);
                m.push(b'-');
                fmt(s[i + 2], &mut m);
                m.extend_from_slice(b"')");
                return Err(cx.error_bytes(&m));
            }
            out.push(TrRange { first: s[i], last: s[i + 2] });
            i += 3;
        } else {
            out.push(TrRange { first: s[i], last: s[i] });
            i += 1;
        }
    }
    for &c in &s[i..] {
        out.push(TrRange { first: c, last: c });
    }
    Ok(out)
}

/// The characters a specification stands for, in order, as
/// `tr_get_next_char_from_spec` gives them: a range counts up from its
/// first to its last (an `unsigned char` wraps, `mask` 0xff, for a range
/// the signed check let through), and `'\0'` once the spec is done (or
/// where a wrapped range reaches it).
// R: character.c:wtr_get_next_char_from_spec, character.c:tr_get_next_char_from_spec
fn tr_chars(spec: &[TrRange], mask: u32) -> impl Iterator<Item = u32> + '_ {
    spec.iter()
        .flat_map(move |r| {
            let mut c = Some(r.first);
            std::iter::from_fn(move || {
                let v = c?;
                c = (v != r.last).then(|| v.wrapping_add(1) & mask);
                Some(v)
            })
        })
        .chain(std::iter::repeat(0))
}

// R: util.c:utf8towcs
fn utf8towcs_raw(s: &[u8]) -> Result<Vec<u32>, Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut t = 0;
    loop {
        let (m, wc) = robigo_text::utf8toucs(s, t);
        if m < 0 {
            let mut msg = b"invalid input '".to_vec();
            msg.extend_from_slice(s);
            msg.extend_from_slice(b"' in 'utf8towcs'");
            return Err(msg);
        }
        if m == 0 {
            break;
        }
        // (a 4-byte form is one wchar_t on Linux: no surrogate comes out)
        out.push(wc as u32);
        t += m as usize;
    }
    Ok(out)
}

// R: util.c:utf8towcs
fn utf8towcs(cx: &mut Cx, s: &[u8]) -> RResult<Vec<u32>> {
    utf8towcs_raw(s).map_err(|msg| cx.error_bytes(&msg))
}

fn chartr_wide_arg(cx: &mut Cx, c: Root<'_>, use_wc: bool, what: &str) -> RResult<Vec<u32>> {
    let (enc, bytes) = {
        let ch = c.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
        (ch.enc(), ch.bytes().to_vec())
    };
    if use_wc && enc == Encoding::Utf8 {
        return utf8towcs(cx, &bytes);
    }
    if use_wc && enc == Encoding::Latin1 {
        let s = Str::new(&bytes, crate::coerce::text_enc(enc));
        let u = crate::text::to_utf8(s, cx.locale()).map(|b| b.into_owned());
        let u = u.map_err(|e| cx.error(&e.to_string()))?;
        return utf8towcs(cx, &u);
    }
    let s = native_bytes(cx, c, 0)?;
    if !crate::text::ctype(cx.locale()).mbcs() && !s.is_ascii() {
        return Err(not_yet(cx, None, "chartr() of a native non-ASCII string in a single-byte locale"));
    }
    mbstowcs(&s).ok_or_else(|| cx.error(&format!("invalid multibyte string '{what}'")))
}

fn tr_byte_fmt(c: u32, m: &mut Vec<u8>) {
    m.push(c as u8);
}

fn tr_wide_fmt(c: u32, m: &mut Vec<u8>) {
    crate::raw::inttomb(c as i32, m);
}

fn build_byte_tr_table(cx: &mut Cx, old_b: &[u8], new_b: &[u8]) -> RResult<[u8; 256]> {
    let mut xtable: [u8; 256] = std::array::from_fn(|i| i as u8);
    let o: Vec<u32> = old_b.iter().map(|&b| b as u32).collect();
    let trs_old = tr_build_spec(cx, &o, true, tr_byte_fmt)?;
    let nw: Vec<u32> = new_b.iter().map(|&b| b as u32).collect();
    let trs_new = tr_build_spec(cx, &nw, true, tr_byte_fmt)?;
    let mut newc = tr_chars(&trs_new, 0xff);
    for c_old in tr_chars(&trs_old, 0xff).take_while(|&c| c != 0) {
        match newc.next() {
            Some(0) | None => return Err(cx.error("'old' is longer than 'new'")),
            Some(c_new) => xtable[c_old as usize] = c_new as u8,
        }
    }
    Ok(xtable)
}

#[cold]
#[inline(never)]
fn chartr_ascii_non_ascii_elt(
    el: Char<'_>,
    i: usize,
    xtable: &[u8; 256],
    mbcs: bool,
    use_wc: bool,
    rloc: robigo_rtcore::Locale,
    buf: &mut Vec<u8>,
) -> Result<Encoding, Diag<'static>> {
    let marked = |e: Encoding| matches!(e, Encoding::Utf8 | Encoding::Latin1);
    if mbcs || use_wc {
        let enc = el.enc();
        let utf8 = use_wc && enc == Encoding::Utf8;
        if utf8 {
            let bytes = el.bytes();
            if std::str::from_utf8(bytes).is_ok() {
                buf.resize(bytes.len(), 0);
                for (dst, &src) in buf.iter_mut().zip(bytes) {
                    *dst = xtable[src as usize];
                }
            } else {
                let wc = utf8towcs_raw(bytes).map_err(Diag::error_bytes)?;
                buf.clear();
                buf.reserve(bytes.len());
                for c in wc {
                    let mapped = if c < 128 { xtable[c as usize] as u32 } else { c };
                    crate::raw::inttomb(mapped as i32, buf);
                }
            }
            Ok(Encoding::Utf8)
        } else {
            let xi = to_native(crate::coerce::text(el), rloc)
                .map_err(|_| Diag::error("translating strings with \"bytes\" encoding is not allowed"))?;
            if !mbcs && !xi.is_ascii() {
                return Err(crate::util::not_yet_diag(
                    None,
                    "chartr() of a native non-ASCII string in a single-byte locale",
                ));
            }
            if mbstowcs_len(&xi).is_none() {
                return Err(Diag::error(format!("invalid input multibyte string {}", i + 1)));
            }
            buf.resize(xi.len(), 0);
            for (dst, &src) in buf.iter_mut().zip(xi.iter()) {
                *dst = xtable[src as usize];
            }
            Ok(if marked(enc) && rloc.utf8 { Encoding::Utf8 } else { Encoding::Native })
        }
    } else {
        let xi = to_native(crate::coerce::text(el), rloc)
            .map_err(|_| Diag::error("translating strings with \"bytes\" encoding is not allowed"))?;
        buf.resize(xi.len(), 0);
        for (dst, &src) in buf.iter_mut().zip(xi.iter()) {
            *dst = xtable[src as usize];
        }
        Ok(Encoding::Native)
    }
}

#[cold]
#[inline(never)]
fn chartr_non_ascii_args(
    cx: &mut Cx,
    old: Root<'_>,
    new: Root<'_>,
    x: Root<'_>,
    n: usize,
    out: Out<'_>,
) -> RResult<()> {
    let rloc = cx.locale();
    let mbcs = crate::text::ctype(rloc).mbcs();
    let marked = |e: Encoding| matches!(e, Encoding::Utf8 | Encoding::Latin1);
    let use_wc = {
        let enc0 = |r: Root<'_>, cx: &Cx| r.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).enc();
        (0..n).any(|i| marked(x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i).enc()))
            || marked(enc0(old, cx))
            || marked(enc0(new, cx))
    };
    let res = out.root();
    enum Table {
        Wide(Vec<(u32, u32)>),
        Bytes([u8; 256]),
    }
    let table = if mbcs || use_wc {
        let wc = chartr_wide_arg(cx, old, use_wc, "old")?;
        let trs_old = tr_build_spec(cx, &wc, false, tr_wide_fmt)?;
        let wc = chartr_wide_arg(cx, new, use_wc, "new")?;
        let trs_new = tr_build_spec(cx, &wc, false, tr_wide_fmt)?;
        let mut newc = tr_chars(&trs_new, u32::MAX);
        let mut xtable: Vec<(u32, u32)> = Vec::new();
        for c_old in tr_chars(&trs_old, u32::MAX).take_while(|&c| c != 0) {
            match newc.next() {
                Some(0) | None => return Err(cx.error("'old' is longer than 'new'")),
                Some(c_new) => xtable.push((c_old, c_new)),
            }
        }
        xtable.sort_by_key(|&(o, _)| o);
        let mut tbl: Vec<(u32, u32)> = Vec::with_capacity(xtable.len());
        for e in xtable {
            match tbl.last_mut() {
                Some(l) if l.0 == e.0 => *l = e,
                _ => tbl.push(e),
            }
        }
        Table::Wide(tbl)
    } else {
        let o = native_bytes(cx, old, 0)?;
        let nw = native_bytes(cx, new, 0)?;
        Table::Bytes(build_byte_tr_table(cx, &o, &nw)?)
    };
    cx.fill_strings(out, n, |cx, fill| {
        let xv = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        let na = cx.na_string();
        let mut cbuf = Vec::with_capacity(64);
        for i in fill.start()..n {
            let el = xv.get(i);
            let ch = if el == na {
                Ok(na)
            } else {
                match &table {
                    Table::Wide(tbl) => {
                        let enc = el.enc();
                        let utf8 = use_wc && enc == Encoding::Utf8;
                        let mut wc = if utf8 {
                            match utf8towcs_raw(el.bytes()) {
                                Ok(w) => w,
                                Err(msg) => return Ok(Err(Diag::error_bytes(msg))),
                            }
                        } else {
                            let xi = match to_native(crate::coerce::text(el), rloc) {
                                Ok(b) => b,
                                Err(_) => {
                                    return Ok(Err(Diag::error(
                                        "translating strings with \"bytes\" encoding is not allowed",
                                    )));
                                }
                            };
                            if !mbcs && !xi.is_ascii() {
                                return Ok(Err(crate::util::not_yet_diag(
                                    None,
                                    "chartr() of a native non-ASCII string in a single-byte locale",
                                )));
                            }
                            match mbstowcs(&xi) {
                                Some(w) => w,
                                None => {
                                    return Ok(Err(Diag::error(format!("invalid input multibyte string {}", i + 1))));
                                }
                            }
                        };
                        for c in wc.iter_mut() {
                            if let Ok(k) = tbl.binary_search_by_key(c, |&(o, _)| o) {
                                *c = tbl[k].1;
                            }
                        }
                        cbuf.clear();
                        cbuf.reserve(el.bytes().len());
                        for &c in &wc {
                            crate::raw::inttomb(c as i32, &mut cbuf);
                        }
                        if !utf8 && !mbcs && !cbuf.is_ascii() {
                            return Ok(Err(crate::util::not_yet_diag(
                                None,
                                "chartr() to a non-ASCII character in a single-byte locale",
                            )));
                        }
                        let e = if utf8 || (marked(enc) && rloc.utf8) { Encoding::Utf8 } else { Encoding::Native };
                        crate::util::mk_char_checked(cx, &cbuf, e)
                    }
                    Table::Bytes(xtable) => {
                        let xi = match to_native(crate::coerce::text(el), rloc) {
                            Ok(b) => b,
                            Err(_) => {
                                return Ok(Err(Diag::error(
                                    "translating strings with \"bytes\" encoding is not allowed",
                                )));
                            }
                        };
                        cbuf.resize(xi.len(), 0);
                        for (dst, &src) in cbuf.iter_mut().zip(xi.iter()) {
                            *dst = xtable[src as usize];
                        }
                        crate::util::mk_char_checked(cx, &cbuf, Encoding::Native)
                    }
                }
            };
            if fill.put(i, ch)? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })?;
    shallow_duplicate_attrib(cx, res, x)?;
    Ok(())
}

/// `.Internal(chartr(old, new, x))`: each string of `x` with the
/// characters of `old` (with ranges `a-z`) replaced by those of `new` at
/// the same place; a character `old` names twice maps as its last place
/// says. Wide characters in a multibyte locale or when a string is
/// marked; the attributes of `x` are kept.
// R: character.c:do_chartr
pub fn do_chartr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("chartr", true).check_arity(cx, call, args)?;
    let (old, new, x) = (args.root(0), args.root(1), args.root(2));
    for (a, name) in [(old, "old"), (new, "new")] {
        let v = a.bind(cx);
        if v.sexptype() == STRSXP && v.needs_rooted_altrep() {
            return Err(not_yet(cx, Some(call), "chartr() of a package ALTREP vector"));
        }
        let bad = v.sexptype() != STRSXP || v.len() == Some(0) || {
            let c = v.as_vector::<Char<'_>>().unwrap().get(0);
            c == cx.na_string()
        };
        if bad {
            return Err(cx.error(&format!("invalid '{name}' argument")));
        }
        if a.bind(cx).len().unwrap() > 1 {
            cx.warning(&format!("argument '{name}' has length > 1 and only the first element will be used"))?;
        }
    }
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'x' argument"));
    }
    if x.bind(cx).needs_rooted_altrep() {
        return Err(not_yet(cx, Some(call), "chartr() of a package ALTREP vector"));
    }
    let n = x.bind(cx).len().unwrap();
    let old_new_ascii = {
        let o0 = old.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
        let n0 = new.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
        o0.is_ascii() && n0.is_ascii()
    };
    if !old_new_ascii {
        return chartr_non_ascii_args(cx, old, new, x, n, out);
    }
    let old_b = old.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec();
    let new_b = new.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes().to_vec();
    let xtable = build_byte_tr_table(cx, &old_b, &new_b)?;
    let rloc = cx.locale();
    let mbcs = crate::text::ctype(rloc).mbcs();
    let marked = |e: Encoding| matches!(e, Encoding::Utf8 | Encoding::Latin1);
    let use_wc = (0..n).any(|i| marked(x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i).enc()));
    let res = out.root();
    cx.fill_strings(out, n, |cx, fill| {
        let xv = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        let na = cx.na_string();
        let mut buf = Vec::with_capacity(64);
        for i in fill.start()..n {
            let el = xv.get(i);
            let ch = if el == na {
                Ok(na)
            } else if el.is_ascii() {
                let b = el.bytes();
                buf.resize(b.len(), 0);
                for (dst, &src) in buf.iter_mut().zip(b) {
                    *dst = xtable[src as usize];
                }
                crate::util::mk_char_joined_checked(cx, &buf, true, Encoding::Native)
            } else {
                let e = match chartr_ascii_non_ascii_elt(el, i, &xtable, mbcs, use_wc, rloc, &mut buf) {
                    Ok(e) => e,
                    Err(d) => return Ok(Err(d)),
                };
                crate::util::mk_char_checked(cx, &buf, e)
            };
            if fill.put(i, ch)? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })?;
    shallow_duplicate_attrib(cx, res, x)?;
    Ok(())
}

// R: glibc stdlib/strtol_l.c
fn strtol_whole(s: &[u8], base: u32) -> Option<i64> {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let neg = match s.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut base = base;
    let hex = s.get(i) == Some(&b'0') && matches!(s.get(i + 1), Some(b'x' | b'X'));
    if base == 0 {
        base = if hex {
            i += 2;
            16
        } else if s.get(i) == Some(&b'0') {
            8
        } else {
            10
        };
    } else if base == 16 && hex {
        i += 2;
    }
    let start = i;
    // the magnitude, in u64 with room for i64::MIN's
    let mut v: u64 = 0;
    let mut overflow = false;
    while let Some(d) = s.get(i).and_then(|&c| (c as char).to_digit(36)).filter(|&d| d < base) {
        match v.checked_mul(base as u64).and_then(|x| x.checked_add(d as u64)) {
            Some(x) => v = x,
            None => overflow = true,
        }
        i += 1;
    }
    // no digits: endp is the start, a non-empty string's first byte
    if i == start || i != s.len() {
        return None;
    }
    let limit = if neg { i64::MIN.unsigned_abs() } else { i64::MAX as u64 };
    if overflow || v > limit {
        // ERANGE
        return None;
    }
    Some(if neg { (v as i64).wrapping_neg() } else { v as i64 })
}

// R: character.c:do_strtoi, strtoi
pub fn do_strtoi(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("strtoi", true).check_arity(cx, call, args)?;
    let altrep = |cx: &mut Cx| not_yet(cx, Some(call), "strtoi() of a package ALTREP vector");
    let b = args.get(cx, 1);
    if b.needs_rooted_altrep() {
        return Err(altrep(cx));
    }
    // isInteger(b): an INTSXP, not a factor
    let base = match b.view() {
        robigo_rtcore::View::Int(v) if !attrib::inherits(b, b"factor") && !v.is_empty() => v.get(0),
        _ => return Err(cx.error("invalid 'base' argument")),
    };
    if base != 0 && !(2..=36).contains(&base) {
        return Err(cx.error("invalid 'base' argument"));
    }
    let x = args.get(cx, 0);
    if x.needs_rooted_altrep() {
        return Err(altrep(cx));
    }
    if x.len() == Some(0) || x.sexptype() == NILSXP {
        // LENGTH(x) is 0: no STRING_ELT is read
        return cx.build(out, |cx| Ok(cx.alloc_vector::<i32>(0)?.finish().into()));
    }
    let robigo_rtcore::View::Str(xs) = x.view() else {
        // STRING_ELT on another type
        let msg = format!(
            "STRING_ELT() can only be applied to a 'character vector', not a '{}'",
            crate::util::type_to_char(x)
        );
        return Err(cx.error(&msg));
    };
    let na = cx.na_string();
    let vals: Vec<i32> = (0..xs.len())
        .map(|i| {
            let c = xs.get(i);
            if c == na || c.bytes().is_empty() {
                return i32::MIN;
            }
            match strtol_whole(c.bytes(), base as u32) {
                Some(r) if (i32::MIN as i64..=i32::MAX as i64).contains(&r) => r as i32,
                _ => i32::MIN,
            }
        })
        .collect();
    cx.build(out, |cx| Ok(cx.alloc_copy(&vals)?.finish().into()))
}

/// Replace the substring `buf[sa..=so]` (1-based character or byte indices)
/// by `rep` into `res`, matching `character.c:substrset`.
// R: character.c:substrset
#[allow(clippy::too_many_arguments)]
fn substrset_into(
    rloc: robigo_rtcore::Locale,
    buf: &[u8],
    rep: &[u8],
    ienc: Encoding,
    sa: i32,
    so: i32,
    xidx: usize,
    vidx: usize,
    res: &mut Vec<u8>,
) -> Result<(), String> {
    res.clear();
    let utf8_mode = ienc == Encoding::Utf8 || (ienc == Encoding::Native && rloc.utf8);
    if utf8_mode {
        if !crate::raw::utf8_valid(buf) {
            return Err(format!("invalid multibyte string, element {}", xidx + 1));
        }
        if !crate::raw::utf8_valid(rep) {
            return Err(format!("invalid multibyte string, value element {}", vidx + 1));
        }
        let s = std::str::from_utf8(buf).unwrap();
        let v = std::str::from_utf8(rep).unwrap();
        let mut s_pos = 0usize;
        let mut s_chars = s.chars();
        for _ in 1..sa {
            if let Some(ch) = s_chars.next() {
                s_pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let mut out_bytes = 0usize;
        let mut in_bytes = 0usize;
        let mut v_chars = v.chars();
        for _ in sa..=so {
            match (s_chars.next(), v_chars.next()) {
                (Some(sc), Some(vc)) => {
                    out_bytes += sc.len_utf8();
                    in_bytes += vc.len_utf8();
                }
                _ => break,
            }
        }
        res.reserve(buf.len() - out_bytes + in_bytes);
        res.extend_from_slice(&buf[..s_pos]);
        res.extend_from_slice(&rep[..in_bytes]);
        res.extend_from_slice(&buf[s_pos + out_bytes..]);
        Ok(())
    } else {
        res.extend_from_slice(buf);
        let start = (sa - 1) as usize;
        if start < res.len() {
            let out_len = ((so - sa + 1) as usize).min(res.len() - start);
            let copy_len = rep.len().min(out_len);
            res[start..start + copy_len].copy_from_slice(&rep[..copy_len]);
        }
        Ok(())
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn substrgets_non_ascii(
    el: Char<'_>,
    vel: Char<'_>,
    start: i32,
    stop: i32,
    i: usize,
    vidx: usize,
    rloc: robigo_rtcore::Locale,
    buf: &mut Vec<u8>,
) -> Result<Encoding, Diag<'static>> {
    let el_enc = el.enc();
    let v_enc = vel.enc();
    let v_ascii = vel.is_ascii();
    let ienc2 = if v_enc != el_enc && !v_ascii { Encoding::Native } else { el_enc };
    let res = if v_enc != el_enc && !v_ascii {
        let s1 = to_native(crate::coerce::text(el), rloc)
            .map_err(|_| Diag::error("translating strings with \"bytes\" encoding is not allowed"))?;
        let s2 = to_native(crate::coerce::text(vel), rloc)
            .map_err(|_| Diag::error("translating strings with \"bytes\" encoding is not allowed"))?;
        substrset_into(rloc, &s1, &s2, ienc2, start, stop, i, vidx, buf)
    } else {
        substrset_into(rloc, el.bytes(), vel.bytes(), ienc2, start, stop, i, vidx, buf)
    };
    res.map_err(Diag::error)?;
    Ok(ienc2)
}

// R: character.c:do_substrgets
pub fn do_substrgets(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("substr<-", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("replacing substrings in a non-character object"));
    }
    let len = x.bind(cx).as_vector::<Char<'_>>().unwrap().len();
    if len == 0 {
        return cx.build(out, |cx| {
            let mut s = cx.alloc_vector::<Char<'_>>(0)?;
            let mut a = Attrs::new();
            a.copy_all(x.bind(cx));
            a.apply(cx, &mut s)?;
            Ok(s.finish().into())
        });
    }

    let sa = args.root(1);
    let so = args.root(2);
    match sa.bind(cx).view() {
        robigo_rtcore::View::Int(v) if !attrib::inherits(sa.bind(cx), b"factor") && !v.is_empty() => {}
        _ => return Err(cx.error("invalid substring arguments")),
    }
    let so_is_nil = so.bind(cx).sexptype() == NILSXP;
    if !so_is_nil {
        match so.bind(cx).view() {
            robigo_rtcore::View::Int(v) if !attrib::inherits(so.bind(cx), b"factor") && !v.is_empty() => {}
            _ => return Err(cx.error("invalid substring arguments")),
        }
    }
    let value = args.root(3);
    let vlen = match value.bind(cx).view() {
        robigo_rtcore::View::Str(v) if !v.is_empty() => v.len(),
        _ => return Err(cx.error("invalid value")),
    };

    let rloc = cx.locale();
    let res = out.root();
    cx.fill_strings(out, len, |cx, fill| {
        let xv = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        let vv = value.bind(cx).as_vector::<Char<'_>>().unwrap();
        let sa_view = match sa.bind(cx).view() {
            robigo_rtcore::View::Int(v) => v,
            _ => unreachable!("checked INTSXP"),
        };
        let so_view = if so_is_nil {
            None
        } else {
            match so.bind(cx).view() {
                robigo_rtcore::View::Int(v) => Some(v),
                _ => unreachable!("checked INTSXP"),
            }
        };
        let k = sa_view.len();
        let l = so_view.as_ref().map_or(1, |v| v.len());
        let na = cx.na_string();
        let mut buf = Vec::with_capacity(64);
        for i in fill.start()..len {
            let mut start = sa_view.get(if k == 1 { 0 } else { i % k });
            let mut stop = match &so_view {
                None => i32::MAX,
                Some(sv) => sv.get(if l == 1 { 0 } else { i % l }),
            };
            let vidx = if vlen == 1 { 0 } else { i % vlen };
            let el = xv.get(i);
            let vel = vv.get(vidx);
            let ch = if el == na || vel == na || start == i32::MIN || stop == i32::MIN {
                Ok(na)
            } else {
                let eb = el.bytes();
                let slen = eb.len() as i32;
                if start < 1 {
                    start = 1;
                }
                if stop > slen {
                    stop = slen;
                }
                if start > stop {
                    Ok(el)
                } else if el.is_ascii() && vel.is_ascii() {
                    let vb = vel.bytes();
                    let sa_u = (start - 1) as usize;
                    let out_len = ((stop - start + 1) as usize).min(eb.len() - sa_u);
                    let copy_len = vb.len().min(out_len);
                    buf.clear();
                    buf.reserve(eb.len());
                    buf.extend_from_slice(&eb[..sa_u]);
                    buf.extend_from_slice(&vb[..copy_len]);
                    buf.extend_from_slice(&eb[sa_u + copy_len..]);
                    crate::util::mk_char_joined_checked(cx, &buf, true, Encoding::Native)
                } else {
                    let ienc2 = match substrgets_non_ascii(el, vel, start, stop, i, vidx, rloc, &mut buf) {
                        Ok(e) => e,
                        Err(d) => return Ok(Err(d)),
                    };
                    crate::util::mk_char_checked(cx, &buf, ienc2)
                }
            };
            if fill.put(i, ch)? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })?;
    shallow_duplicate_attrib(cx, res, x)?;
    Ok(())
}

// Lower-case vowels in English plus accented versions (character.c:vowels).
const ABBREV_VOWELS: &[u32] = &[
    0x61, 0x65, 0x69, 0x6f, 0x75, 0xe0, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe8, 0xe9, 0xea, 0xeb, 0xec, 0xed, 0xee, 0xef,
    0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd, 0x101, 0x103, 0x105, 0x113, 0x115, 0x117, 0x119,
    0x11b, 0x129, 0x12b, 0x12d, 0x12f, 0x131, 0x14d, 0x14f, 0x151, 0x169, 0x16b, 0x16d, 0x16f, 0x171, 0x173,
];

fn is_ascii_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

// R: character.c:stripchars
fn stripchars(inchar: &[u8], minlen: i32, usecl: bool) -> Vec<u8> {
    let mut s = inchar.to_vec();
    let minlen_u = minlen as usize;
    let mut nspace = 0usize;

    let done = |s: &mut Vec<u8>| {
        let upper = s.len() as i32;
        if upper > minlen {
            let mut i = s.len().saturating_sub(1);
            while i > 0 {
                if is_ascii_space(s[i]) {
                    s.remove(i);
                }
                i -= 1;
            }
        }
    };

    if s.len() < minlen_u {
        done(&mut s);
        return s;
    }

    let mut trailing = true;
    let mut i = s.len().saturating_sub(1);
    while i > 0 {
        if is_ascii_space(s[i]) {
            if trailing {
                s.truncate(i);
            } else {
                nspace += 1;
            }
        } else {
            trailing = false;
        }
        if s.len().wrapping_sub(nspace) <= minlen_u {
            done(&mut s);
            return s;
        }
        i -= 1;
    }

    let first_char = |s: &[u8], idx: usize| is_ascii_space(s[idx - 1]);
    let last_char =
        |s: &[u8], idx: usize| !is_ascii_space(s[idx - 1]) && (idx + 1 >= s.len() || is_ascii_space(s[idx + 1]));
    let is_vowel = |b: u8| matches!(b, b'a' | b'e' | b'i' | b'o' | b'u');

    if usecl {
        let mut i = s.len().saturating_sub(1);
        while i > 0 {
            if is_vowel(s[i]) && last_char(&s, i) {
                s.remove(i);
            }
            if s.len().wrapping_sub(nspace) <= minlen_u {
                done(&mut s);
                return s;
            }
            i -= 1;
        }
        let mut i = s.len().saturating_sub(1);
        while i > 0 {
            if is_vowel(s[i]) && !first_char(&s, i) {
                s.remove(i);
            }
            if s.len().wrapping_sub(nspace) <= minlen_u {
                done(&mut s);
                return s;
            }
            i -= 1;
        }
        let mut i = s.len().saturating_sub(1);
        while i > 0 {
            if s[i].is_ascii_lowercase() && last_char(&s, i) {
                s.remove(i);
            }
            if s.len().wrapping_sub(nspace) <= minlen_u {
                done(&mut s);
                return s;
            }
            i -= 1;
        }
        let mut i = s.len().saturating_sub(1);
        while i > 0 {
            if s[i].is_ascii_lowercase() && !first_char(&s, i) {
                s.remove(i);
            }
            if s.len().wrapping_sub(nspace) <= minlen_u {
                done(&mut s);
                return s;
            }
            i -= 1;
        }
    }

    let mut i = s.len().saturating_sub(1);
    while i > 0 {
        if !first_char(&s, i) && !is_ascii_space(s[i]) {
            s.remove(i);
        }
        if s.len().wrapping_sub(nspace) <= minlen_u {
            done(&mut s);
            return s;
        }
        i -= 1;
    }

    done(&mut s);
    s
}

/// `character.c:wstripchars`: Unicode abbreviation over raw UCS-4 code points
/// (preserving values > U+10FFFF that `utf8towcs` decodes from 4–6 byte UTF-8).
// R: character.c:wstripchars
fn wstripchars(inchar: &[u32], minlen: i32, usecl: bool) -> Vec<u8> {
    let mut wc = inchar.to_vec();
    let minlen_u = minlen as usize;
    let mut nspace = 0usize;
    let is_wspace = |c: u32| char::from_u32(c).is_some_and(char::is_whitespace);
    let is_wlower = |c: u32| char::from_u32(c).is_some_and(char::is_lowercase);

    let done = |wc: &mut Vec<u32>| -> Vec<u8> {
        let upper = wc.len() as i32;
        if upper > minlen {
            let mut i = wc.len().saturating_sub(1);
            while i > 0 {
                if is_wspace(wc[i]) {
                    wc.remove(i);
                }
                i -= 1;
            }
        }
        let mut out = Vec::with_capacity(wc.len());
        for &c in wc.iter() {
            crate::raw::inttomb(c as i32, &mut out);
        }
        out
    };

    if wc.len() < minlen_u {
        return done(&mut wc);
    }

    let mut trailing = true;
    let mut i = wc.len().saturating_sub(1);
    while i > 0 {
        if is_wspace(wc[i]) {
            if trailing {
                wc.truncate(i);
            } else {
                nspace += 1;
            }
        } else {
            trailing = false;
        }
        if wc.len().wrapping_sub(nspace) <= minlen_u {
            return done(&mut wc);
        }
        i -= 1;
    }

    let first_char = |wc: &[u32], idx: usize| is_wspace(wc[idx - 1]);
    let last_char = |wc: &[u32], idx: usize| !is_wspace(wc[idx - 1]) && (idx + 1 >= wc.len() || is_wspace(wc[idx + 1]));
    let is_wvowel = |c: u32| ABBREV_VOWELS.contains(&c);

    if usecl {
        let mut i = wc.len().saturating_sub(1);
        while i > 0 {
            if is_wvowel(wc[i]) && last_char(&wc, i) {
                wc.remove(i);
            }
            if wc.len().wrapping_sub(nspace) <= minlen_u {
                return done(&mut wc);
            }
            i -= 1;
        }
        let mut i = wc.len().saturating_sub(1);
        while i > 0 {
            if is_wvowel(wc[i]) && !first_char(&wc, i) {
                wc.remove(i);
            }
            if wc.len().wrapping_sub(nspace) <= minlen_u {
                return done(&mut wc);
            }
            i -= 1;
        }
        let mut i = wc.len().saturating_sub(1);
        while i > 0 {
            if is_wlower(wc[i]) && last_char(&wc, i) {
                wc.remove(i);
            }
            if wc.len().wrapping_sub(nspace) <= minlen_u {
                return done(&mut wc);
            }
            i -= 1;
        }
        let mut i = wc.len().saturating_sub(1);
        while i > 0 {
            if is_wlower(wc[i]) && !first_char(&wc, i) {
                wc.remove(i);
            }
            if wc.len().wrapping_sub(nspace) <= minlen_u {
                return done(&mut wc);
            }
            i -= 1;
        }
    }

    let mut i = wc.len().saturating_sub(1);
    while i > 0 {
        if !first_char(&wc, i) && !is_wspace(wc[i]) {
            wc.remove(i);
        }
        if wc.len().wrapping_sub(nspace) <= minlen_u {
            return done(&mut wc);
        }
        i -= 1;
    }

    done(&mut wc)
}

// R: character.c:do_abbrev
pub fn do_abbrev(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("abbreviate", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("the first argument must be a character vector"));
    }
    let (minlen, w) = crate::coerce::vector::as_integer(cx, args.get(cx, 1)).map_err(|m| cx.error_bytes(&m))?;
    crate::coerce::vector::coercion_warning(cx, w)?;
    if minlen == i32::MIN {
        return Err(cx.error("invalid 'minlength' argument"));
    }
    let usecl_i = crate::util::as_logical(cx, args.get(cx, 2));
    if usecl_i == i32::MIN {
        return Err(cx.error("invalid 'use.classes' argument"));
    }
    let usecl = usecl_i != 0;
    let len = x.bind(cx).as_vector::<Char<'_>>().unwrap().len();
    let loc = cx.locale();

    enum Item {
        Na,
        Keep(usize),
        Made(Vec<u8>, Encoding),
    }

    let mut items = Vec::with_capacity(len);
    let mut warn = false;
    for i in 0..len {
        let (is_na, is_ascii, bytes, text_res) = {
            let el = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
            if el == cx.na_string() {
                (true, true, Vec::new(), Ok(Vec::new()))
            } else {
                let b = el.bytes();
                if b.is_ascii() {
                    (false, true, b.to_vec(), Ok(Vec::new()))
                } else {
                    let t = crate::text::to_utf8(crate::coerce::text(el), loc).map(|c| c.into_owned());
                    (false, false, Vec::new(), t)
                }
            }
        };
        if is_na {
            items.push(Item::Na);
        } else if is_ascii {
            if bytes.len() > (minlen as usize) {
                items.push(Item::Made(stripchars(&bytes, minlen, usecl), Encoding::Native));
            } else {
                items.push(Item::Keep(i));
            }
        } else {
            let Ok(utf8) = text_res else {
                return Err(cx.error("translating strings with \"bytes\" encoding is not allowed"));
            };
            let nc = utf8towcs(cx, &utf8)?.len() as i32;
            if nc > minlen {
                warn = true;
                // wtransChar uses mbstowcs (mbrtowc_utf8) for wide chars.
                let mut wc = Vec::with_capacity(nc as usize);
                let mut p = 0;
                while p < utf8.len() {
                    let (nb, c) = robigo_text::mbrtowc_utf8(&utf8, p);
                    if nb == 0 {
                        break;
                    }
                    if nb < 0 {
                        for eb in format!("<{:02x}>", utf8[p]).bytes() {
                            wc.push(eb as u32);
                        }
                        p += 1;
                    } else {
                        wc.push(c as u32);
                        p += nb as usize;
                    }
                }
                items.push(Item::Made(wstripchars(&wc, minlen, usecl), Encoding::Utf8));
            } else {
                items.push(Item::Keep(i));
            }
        }
    }

    if usecl && warn {
        cx.warning("abbreviate used with non-ASCII chars")?;
    }

    cx.build(out, |cx| {
        let xv = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        let mut ans = cx.alloc_vector::<Char<'_>>(len)?;
        for (i, item) in items.iter().enumerate() {
            let ch = match item {
                Item::Na => cx.na_string(),
                Item::Keep(idx) => xv.get(*idx),
                Item::Made(b, enc) => cx.mk_char(b, *enc)?,
            };
            ans.set(i, ch);
        }
        let mut a = Attrs::new();
        a.copy_all(x.bind(cx));
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

#[cold]
#[inline(never)]
fn strtrim_non_ascii(
    el: Char<'_>,
    w: i32,
    rloc: robigo_rtcore::Locale,
    buf: &mut Vec<u8>,
) -> Result<Encoding, Diag<'static>> {
    let el_enc = el.enc();
    let native = to_native(crate::coerce::text(el), rloc)
        .map_err(|_| Diag::error("translating strings with \"bytes\" encoding is not allowed"))?;
    buf.clear();
    buf.reserve(native.len());
    let mut wsum = 0i32;
    if rloc.utf8 {
        let mut p = 0usize;
        while p < native.len() {
            let (nb, c) = robigo_text::mbrtowc_checked(&native, p, native.len() - p).map_err(Diag::error_bytes)?;
            if nb == 0 {
                break;
            }
            let w0 = robigo_text::ri18n_wcwidth(c as u32);
            if w0 < 0 {
                p += nb;
                continue;
            }
            wsum += w0;
            if wsum <= w {
                buf.extend_from_slice(&native[p..p + nb]);
                p += nb;
            } else {
                break;
            }
        }
    } else {
        for (p, &b) in native.iter().enumerate() {
            if b >= 0x80 {
                robigo_text::mbrtowc_checked(&native, p, 1).map_err(Diag::error_bytes)?;
            }
            let w0 = robigo_text::ri18n_wcwidth(b as u32);
            if w0 < 0 {
                continue;
            }
            wsum += w0;
            if wsum <= w {
                buf.push(b);
            } else {
                break;
            }
        }
    }
    Ok(if buf.is_ascii() {
        Encoding::Native
    } else if matches!(el_enc, Encoding::Utf8 | Encoding::Latin1) {
        if rloc.utf8 { Encoding::Utf8 } else { Encoding::Latin1 }
    } else {
        Encoding::Native
    })
}

// R: character.c:do_strtrim
pub fn do_strtrim(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("strtrim", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if x.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("strtrim() requires a character vector"));
    }
    let len = x.bind(cx).as_vector::<Char<'_>>().unwrap().len();
    if len == 0 {
        return cx.build(out, |cx| {
            let mut s = cx.alloc_vector::<Char<'_>>(0)?;
            let mut a = Attrs::new();
            a.copy_all(x.bind(cx));
            a.apply(cx, &mut s)?;
            Ok(s.finish().into())
        });
    }

    let widths: Vec<i32> = cx.scope(|cx, s| {
        let w = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, args.root(1), INTSXP, o))?;
        let wv = w.bind(cx).as_vector::<i32>().unwrap();
        let nw = wv.len();
        if nw == 0 || (nw < len && !len.is_multiple_of(nw)) {
            return Err(cx.error("invalid 'width' argument"));
        }
        let mut out_w = Vec::with_capacity(nw);
        for i in 0..nw {
            let val = wv.get(i);
            if val == i32::MIN || val < 0 {
                return Err(cx.error("invalid 'width' argument"));
            }
            out_w.push(val);
        }
        Ok(out_w)
    })?;

    let nw = widths.len();
    let rloc = cx.locale();
    let res = out.root();
    cx.fill_strings(out, len, |cx, fill| {
        let xv = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        let na = cx.na_string();
        let mut buf = Vec::with_capacity(64);
        for i in fill.start()..len {
            let el = xv.get(i);
            let ch = if el == na {
                Ok(na)
            } else {
                let w = widths[if nw == 1 { 0 } else { i % nw }];
                if el.is_ascii() {
                    let b = el.bytes();
                    let mut wsum = 0i32;
                    let mut end = 0usize;
                    for (idx, &byte) in b.iter().enumerate() {
                        wsum += i32::from(byte.wrapping_sub(0x20) < 0x5f);
                        if wsum <= w {
                            end = idx + 1;
                        } else {
                            break;
                        }
                    }
                    if end == b.len() {
                        Ok(el)
                    } else {
                        crate::util::mk_char_joined_checked(cx, &b[..end], true, Encoding::Native)
                    }
                } else {
                    let enc = match strtrim_non_ascii(el, w, rloc, &mut buf) {
                        Ok(e) => e,
                        Err(d) => return Ok(Err(d)),
                    };
                    crate::util::mk_char_checked(cx, &buf, enc)
                }
            };
            if fill.put(i, ch)? {
                return Ok(Ok(()));
            }
        }
        Ok(Ok(()))
    })?;
    shallow_duplicate_attrib(cx, res, x)?;
    Ok(())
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
    fn nchar_bare_real_keeps_snapshot_outdec_when_handler_mutates() {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.set_ext(WarnLog::default());
        cx.install_hooks(Hooks { warning: reset_outdec_on_warn, ..Hooks::default() });
        cx.set_out_dec(b".1.");
        cx.scope(|cx, s| {
            let x =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[1.5f64, 2.5f64])?.finish().into()))).unwrap();
            let ty = s.capture(cx, |cx, o| cx.build(o, |cx| cx.mk_string(b"chars", Encoding::Native))).unwrap();
            let allow_na =
                s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_copy(&[Lgl::FALSE])?.finish().into()))).unwrap();
            let nil = s.root(cx, cx.nil());
            let args = s.args(cx, &[x.bind(cx), ty.bind(cx), allow_na.bind(cx)], None);
            let out = s.capture(cx, |cx, o| do_nchar(cx, nil, args, nil, o)).unwrap();
            let iv = out.bind(cx).as_vector::<i32>().unwrap();
            assert_eq!(iv.as_slice().unwrap(), &[5, 5]);
        });
        assert_eq!(cx.ext::<WarnLog>().unwrap().0.borrow().len(), 2);
    }
}
