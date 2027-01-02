use robigo_heap::NA_LOGICAL;
use robigo_rtcore::types::*;
use robigo_rtcore::{Char, Cx, Encoding, Lgl, RResult, Root, Scope, Sexp};

/// Advance one UTF-8 character in `s[idx..]`, or return GNU R's
/// `"invalid multibyte string at '...'"` error in a UTF-8 locale.
// R: tools/src/text.c:delim_match, main/util.c:Rf_mbrtowc
#[cold]
fn next_char_len_raw(s: &[u8], idx: usize, utf8: bool) -> Result<usize, Vec<u8>> {
    if !utf8 {
        return Ok(1);
    }
    robigo_text::mbrtowc_checked(s, idx, 6).map(|(used, _)| used)
}

#[cold]
fn next_char_len(cx: &mut Cx, s: &[u8], idx: usize, utf8: bool) -> RResult<usize> {
    next_char_len_raw(s, idx, utf8).map_err(|msg| cx.error_bytes(&msg))
}

// R: tools/src/text.c:delim_match
#[cold]
pub fn delim_match(cx: &mut Cx, s: Scope<'_>, x: Root<'_>, delims: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if x.bind(cx).sexptype() != STRSXP || delims.bind(cx).sexptype() != STRSXP || delims.bind(cx).len() != Some(2) {
        return Err(cx.error("invalid argument type"));
    }
    let utf8_locale = cx.locale().utf8;
    let delims_res = {
        let dv = delims.bind(cx).as_vector::<Char<'_>>().unwrap();
        let d0 = robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(dv.get(0)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|m| m.to_string());
        let d1 = robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(dv.get(1)), cx.locale())
            .map(|b| b.into_owned())
            .map_err(|m| m.to_string());
        d0.and_then(|a| d1.map(|b| (a, b)))
    };
    let (delim_start, delim_end) = match delims_res {
        Ok(pair) => pair,
        Err(m) => return Err(cx.error(&m)),
    };
    let equal_delims = delim_start == delim_end;
    let n = x.bind(cx).as_vector::<Char<'_>>().map_or(0, |v| v.len());

    let mut starts = vec![-1i32; n];
    let mut lengths = vec![-1i32; n];

    for i in 0..n {
        let s_res = {
            let xv = x.bind(cx).as_vector::<Char<'_>>().unwrap();
            robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(xv.get(i)), cx.locale())
                .map(|b| b.into_owned())
                .map_err(|m| m.to_string())
        };
        let s_bytes = match s_res {
            Ok(b) => b,
            Err(m) => return Err(cx.error(&m)),
        };
        let mut start = -1i32;
        let mut end = -1i32;
        let mut pos = 0i32;
        let mut delim_depth = 0i32;
        let mut is_escaped = false;
        let mut idx = 0usize;

        while idx < s_bytes.len() {
            let c = s_bytes[idx];
            if c == b'\n' {
                is_escaped = false;
            } else if c == b'\\' {
                is_escaped = !is_escaped;
            } else if is_escaped {
                is_escaped = false;
            } else if c == b'%' {
                while idx < s_bytes.len() && s_bytes[idx] != b'\n' {
                    let used = next_char_len(cx, &s_bytes, idx, utf8_locale)?;
                    if used == 0 {
                        break;
                    }
                    idx += used;
                    pos += 1;
                }
                if idx >= s_bytes.len() {
                    break;
                }
            } else if s_bytes[idx..].starts_with(&delim_end) {
                if delim_depth > 1 {
                    delim_depth -= 1;
                } else if delim_depth == 1 {
                    end = pos;
                    break;
                } else if equal_delims {
                    start = pos;
                    delim_depth += 1;
                }
            } else if s_bytes[idx..].starts_with(&delim_start) {
                if delim_depth == 0 {
                    start = pos;
                }
                delim_depth += 1;
            }
            let used = next_char_len(cx, &s_bytes, idx, utf8_locale)?;
            if used == 0 {
                break;
            }
            idx += used;
            pos += 1;
        }

        if end > -1 {
            starts[i] = start + 1;
            lengths[i] = end - start + 1;
        }
    }

    crate::util::build_sexp(cx, s, |cx| {
        let mut ans = cx.alloc_copy(&starts)?;
        let ml = cx.alloc_copy(&lengths)?.finish().into();
        let sym = cx.install(b"match.length")?;
        let attr = cx.cons_tagged(ml, cx.nil(), sym)?;
        ans.set_attrib(attr);
        Ok(ans.finish().into())
    })
}

// R: tools/src/text.c:check_nonASCII
#[cold]
pub fn check_non_ascii(cx: &mut Cx, _s: Scope<'_>, text: Root<'_>, ignore_quotes: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if text.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid input"));
    }
    let ign = robigo_rtbuiltins::util::as_logical(cx, ignore_quotes.bind(cx));
    if ign == NA_LOGICAL {
        return Err(cx.error("'ignore_quotes' must be TRUE or FALSE"));
    }
    let ign = ign != 0;

    let mut found = false;
    {
        let v = text.bind(cx).as_vector::<Char<'_>>().unwrap();
        let mut nbslash = 0usize;
        let mut quote = 0u8;
        'outer: for i in 0..v.len() {
            let bytes = v.get(i).bytes();
            let mut inquote = false;
            for &b in bytes {
                if !inquote && b == b'#' {
                    break;
                }
                if (!inquote || !ign) && b > 127 {
                    found = true;
                    break 'outer;
                }
                if nbslash.is_multiple_of(2) && (b == b'"' || b == b'\'') {
                    if inquote && b == quote {
                        inquote = false;
                    } else if !inquote {
                        quote = b;
                        inquote = true;
                    }
                }
                if b == b'\\' {
                    nbslash += 1;
                } else {
                    nbslash = 0;
                }
            }
        }
    }
    Ok(cx.logical_value(found as i32).sexp())
}

// R: tools/src/text.c:check_nonASCII2
#[cold]
pub fn check_non_ascii2(cx: &mut Cx, s: Scope<'_>, text: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if text.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid input"));
    }
    let mut ind: Vec<i32> = Vec::new();
    {
        let v = text.bind(cx).as_vector::<Char<'_>>().unwrap();
        for i in 0..v.len() {
            if v.get(i).bytes().iter().any(|&b| b > 127) {
                ind.push((i + 1) as i32);
            }
        }
    }
    if ind.is_empty() {
        return Ok(cx.nil().sexp());
    }
    crate::util::build_sexp(cx, s, |cx| Ok(cx.alloc_copy(&ind)?.finish().into()))
}

// R: tools/src/text.c:doTabExpand
#[cold]
pub fn do_tab_expand(cx: &mut Cx, s: Scope<'_>, strings: Root<'_>, starts: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    let n = {
        let sr = strings.bind(cx);
        match sr.sexptype() {
            NILSXP => 0,
            LISTSXP | LANGSXP | DOTSXP => {
                let mut count = 0usize;
                let mut cur = sr;
                while let Some(c) = cur.as_cons() {
                    count += 1;
                    cur = c.cdr();
                }
                count
            }
            _ => sr.len().unwrap_or(1),
        }
    };
    if n == 0 {
        return crate::util::build_sexp(cx, s, |cx| Ok(cx.alloc_vector::<Char<'_>>(0)?.finish().into()));
    }
    if strings.bind(cx).sexptype() != STRSXP {
        let msg = format!(
            "STRING_ELT() can only be applied to a 'character vector', not a '{}'",
            robigo_rtbuiltins::util::type_to_char(strings.bind(cx))
        );
        return Err(cx.error(&msg));
    }
    if starts.bind(cx).sexptype() != INTSXP {
        let msg = format!(
            "INTEGER() can only be applied to a 'integer', not a '{}'",
            robigo_rtbuiltins::util::type_to_char(starts.bind(cx))
        );
        return Err(cx.error(&msg));
    }
    let mut results: Vec<(Vec<u8>, Encoding)> = Vec::with_capacity(n);
    {
        let Some(sv) = strings.bind(cx).as_vector::<Char<'_>>() else {
            return Err(cx.error("unsupported ALTREP character vector"));
        };
        let Some(iv) = starts.bind(cx).as_vector::<i32>() else {
            return Err(cx.error("unsupported ALTREP integer vector"));
        };
        let mut buf = Vec::with_capacity(1024);
        for i in 0..n {
            buf.clear();
            let c = sv.get(i);
            let mut start = if i < iv.len() { iv.get(i) } else { 0 };
            for &b in c.bytes() {
                if (0x80..=0xBF).contains(&b) {
                    start = start.wrapping_sub(1);
                } else if b == b'\n' {
                    start = -(buf.len() as i32) - 1;
                }
                if b == b'\t' {
                    loop {
                        buf.push(b' ');
                        if ((buf.len() as i32).wrapping_add(start) & 7) == 0 {
                            break;
                        }
                    }
                } else {
                    buf.push(b);
                }
            }
            results.push((buf.clone(), c.enc()));
        }
    }
    crate::util::build_sexp(cx, s, |cx| {
        let mut out = cx.alloc_vector::<Char<'_>>(n)?;
        for (i, (bytes, enc)) in results.iter().enumerate() {
            let ch = cx.mk_char(bytes, *enc)?;
            out.set(i, ch);
        }
        Ok(out.finish().into())
    })
}

// R: tools/src/text.c:splitString
#[cold]
pub fn split_string(cx: &mut Cx, s: Scope<'_>, string: Root<'_>, delims: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if string.bind(cx).sexptype() != STRSXP || string.bind(cx).len() != Some(1) {
        return Err(cx.error("first arg must be a single character string"));
    }
    if delims.bind(cx).sexptype() != STRSXP || delims.bind(cx).len() != Some(1) {
        return Err(cx.error("first arg must be a single character string"));
    }
    let (in_bytes, del_bytes, enc) = {
        let sv = string.bind(cx).as_vector::<Char<'_>>().unwrap();
        let dv = delims.bind(cx).as_vector::<Char<'_>>().unwrap();
        let na = cx.na_string();
        if sv.get(0) == na || dv.get(0) == na {
            return crate::util::build_sexp(cx, s, |cx| {
                let na = cx.na_string();
                let mut out = cx.alloc_vector::<Char<'_>>(1)?;
                out.set(0, na);
                Ok(out.finish().into())
            });
        }
        let sc = sv.get(0);
        (sc.bytes().to_vec(), dv.get(0).bytes().to_vec(), sc.enc())
    };

    let mut parts: Vec<(Vec<u8>, Encoding)> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    for &b in &in_bytes {
        if del_bytes.contains(&b) {
            if !cur.is_empty() {
                parts.push((std::mem::take(&mut cur), enc));
            }
            parts.push((vec![b], Encoding::Native));
        } else {
            cur.push(b);
        }
    }
    if !cur.is_empty() {
        parts.push((cur, enc));
    }

    crate::util::build_sexp(cx, s, |cx| {
        let mut out = cx.alloc_vector::<Char<'_>>(parts.len())?;
        for (i, (bytes, e)) in parts.iter().enumerate() {
            let ch = cx.mk_char(bytes, *e)?;
            out.set(i, ch);
        }
        Ok(out.finish().into())
    })
}

// R: tools/src/text.c:nonASCII
#[cold]
pub fn non_ascii(cx: &mut Cx, s: Scope<'_>, text: Root<'_>) -> RResult<Sexp> {
    crate::util::safepoint(cx)?;
    if text.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid input"));
    }
    let res: Vec<Lgl> = {
        let v = text.bind(cx).as_vector::<Char<'_>>().unwrap();
        let na = cx.na_string();
        let mut out = Vec::with_capacity(v.len());
        for i in 0..v.len() {
            let c = v.get(i);
            if c == na {
                out.push(Lgl(0));
                continue;
            }
            // R: tools/src/text.c:329 `while (*p++) if ((unsigned int)*p > 127)`
            // checks bytes[1..]; match GNU R verbatim.
            let bytes = c.bytes();
            let not_ok = bytes.get(1..).is_some_and(|rest| rest.iter().any(|&b| b > 127));
            out.push(Lgl(not_ok as i32));
        }
        out
    };
    crate::util::build_sexp(cx, s, |cx| Ok(cx.alloc_copy(&res)?.finish().into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_char_len_valid_ascii_and_utf8() {
        assert_eq!(next_char_len_raw(b"abc", 0, true), Ok(1));
        assert_eq!(next_char_len_raw("é".as_bytes(), 0, true), Ok(2));
        assert_eq!(next_char_len_raw("€".as_bytes(), 0, true), Ok(3));
        assert_eq!(next_char_len_raw("😀".as_bytes(), 0, true), Ok(4));
        assert_eq!(next_char_len_raw(b"\x00", 0, true), Ok(0));
        // Non-UTF-8 locale always advances 1 byte.
        assert_eq!(next_char_len_raw(b"\xffabc", 0, false), Ok(1));
    }

    #[test]
    fn next_char_len_invalid_utf8_reports_verbatim_error() {
        assert_eq!(next_char_len_raw(b"\xff", 0, true), Err(b"invalid multibyte string at '<ff>'".to_vec()));
        assert_eq!(next_char_len_raw(b"a\xc3(b", 1, true), Err(b"invalid multibyte string at '<c3>(b'".to_vec()));
        assert_eq!(next_char_len_raw(b"a\xc3", 1, true), Err(b"invalid multibyte string at '<c3>'".to_vec()));
        assert_eq!(
            next_char_len_raw(b"\xffabcdefg", 0, true),
            Err(b"invalid multibyte string at '<ff>abcde<66>g'".to_vec())
        );
    }
}
