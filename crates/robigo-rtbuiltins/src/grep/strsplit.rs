use super::{
    Elt, Fail, Input, Pcre, Report, Subj, append_wide_utf8, bytes_new, have, input, is_posix_ere_literal,
    mark_bytes_old, mark_known, only_ascii, pattern, pcre_exec_error, strings, tr_char, tre_comp_native, tre_exec_with,
    tre_fail, utf8clen, wide_input, wtrans,
};
use crate::attrib::{self, Attr, Attrs};
use crate::util::{as_bool2, mk_char_checked};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, LARGE, ListKind, Out, RResult, RSym, Ref, Root, Safepoint};
use robigo_text::tre::{self, Match, Regex};
use std::ops::Range;

// After warnings and collections, rebind the subject through x or read
// from the one translated buffer for this subject.
struct Pieces {
    translated: Option<Vec<u8>>,
    ranges: Vec<Range<usize>>,
    enc: Encoding,
}

impl Pieces {
    fn from_input(buf: Input<'_>, ranges: Vec<Range<usize>>, enc: Encoding) -> Self {
        Self { translated: buf.into_owned_bytes(), ranges, enc }
    }

    fn from_owned(buf: Vec<u8>, ranges: Vec<Range<usize>>, enc: Encoding) -> Self {
        Self { translated: Some(buf), ranges, enc }
    }

    fn bytes<'a>(&'a self, xi: Char<'a>) -> &'a [u8] {
        self.translated.as_deref().unwrap_or_else(|| xi.bytes())
    }
}

#[derive(Clone, Copy)]
struct Mode {
    fixed: bool,
    perl: bool,
    use_bytes: bool,
    use_utf8: bool,
    have_bytes_input: bool,
    loc: robigo_rtcore::Locale,
}

fn piece_mark(m: &Mode, xi: Char<'_>) -> Encoding {
    if m.use_bytes {
        bytes_new(m.have_bytes_input)
    } else if m.use_utf8 {
        Encoding::Utf8
    } else {
        mark_known(xi, m.loc)
    }
}

// R: grep.c:do_strsplit
pub fn do_strsplit(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("strsplit", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    let tok = args.root(1);
    let fixed = as_bool2(cx, call, args.root(2))?;
    let mut perl = as_bool2(cx, call, args.root(3))?;
    let use_bytes = as_bool2(cx, call, args.root(4))?;
    if fixed && perl {
        cx.warning("argument 'perl = TRUE' will be ignored")?;
        perl = false;
    }
    if x.bind(cx).sexptype() != STRSXP || tok.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("non-character argument"));
    }
    // A single ASCII string split into characters needs no range table.
    // Short strings (< 4096) build directly in one `cx.build` pass to avoid
    // per-byte `fill_strings` poll/scope overhead; longer strings use
    // `fill_strings` so collections can run between pieces.
    let xv = strings(x.bind(cx));
    let tv = strings(tok.bind(cx));
    if xv.len() == 1
        && (tv.is_empty() || (tv.len() == 1 && tv.get(0) != cx.na_string() && tv.get(0).bytes().is_empty()))
    {
        let xi = xv.get(0);
        if xi != cx.na_string() && xi.is_ascii() {
            let enc = bytes_new(xi.enc() == Encoding::Bytes || (!tv.is_empty() && tv.get(0).enc() == Encoding::Bytes));
            let n = xi.bytes().len();
            if n < 4096 {
                let has_names = attrib::names(x.bind(cx)).is_some();
                return cx.build(out, |cx| {
                    let b = strings(x.bind(cx)).get(0).bytes();
                    let mut t = cx.alloc_vector::<Char<'_>>(b.len())?;
                    let mut ascii_cache: [Option<Char<'_>>; 128] = [None; 128];
                    for (j, &byte) in b.iter().enumerate() {
                        let slot = &mut ascii_cache[(byte & 0x7f) as usize];
                        let ch = match *slot {
                            Some(c) => c,
                            None => {
                                let c = cx.mk_char(&[byte], enc)?;
                                *slot = Some(c);
                                c
                            }
                        };
                        t.set(j, ch);
                    }
                    let mut list = cx.alloc_vector::<Ref<'_>>(1)?;
                    list.set(0, t.finish().into());
                    if has_names {
                        let mut a = Attrs::new();
                        if let Some(nm) = attrib::names(x.bind(cx)) {
                            a.install(Attr { tag: cx.sym(RSym::Names), value: nm });
                        }
                        a.apply(cx, &mut list)?;
                    }
                    Ok(list.finish().into())
                });
            }
            return cx.scope(|cx, s| {
                let t = s.capture(cx, |cx, slot| {
                    cx.fill_strings(slot, n, |cx, fill| {
                        let b = strings(x.bind(cx)).get(0).bytes();
                        let mut cache = [None; 128];
                        for j in fill.start()..n {
                            let entry = &mut cache[(b[j] & 0x7f) as usize];
                            let ch = match *entry {
                                Some(ch) => Ok(ch),
                                None => cx.mk_char(&b[j..=j], enc).inspect(|&ch| *entry = Some(ch)),
                            };
                            if fill.put(j, ch)? {
                                break;
                            }
                        }
                        Ok(Ok(()))
                    })
                })?;
                cx.build(out, |cx| {
                    let mut list = cx.alloc_vector::<Ref<'_>>(1)?;
                    list.set(0, t.bind(cx));
                    if let Some(nm) = attrib::names(x.bind(cx)) {
                        let mut a = Attrs::new();
                        a.install(Attr { tag: cx.sym(RSym::Names), value: nm });
                        a.apply(cx, &mut list)?;
                    }
                    Ok(list.finish().into())
                })
            });
        }
    }
    if perl {
        Pcre::ensure_cache(cx);
    }
    let loc = cx.locale();
    let mut rep = Report::default();
    let mut rows = Vec::new();
    let n = strings(x.bind(cx)).len();
    let res = {
        let blank = [cx.blank_string()];
        let tv = strings(tok.bind(cx));
        let toks = if tv.is_empty() { &blank[..] } else { tv.as_slice().unwrap() };
        let xs = strings(x.bind(cx)).as_slice().unwrap();
        // One byte-mode token and no per-element conversion or PCRE
        // warnings: match each run of identical CHARSXPs once.
        let mut runs = Vec::new();
        let mut run_starts = Vec::new();
        let xs = if !perl
            && toks.len() == 1
            && (use_bytes || (toks[0].is_ascii() && only_ascii(cx, xs)))
            && xs.windows(2).any(|w| w[0] == w[1])
        {
            rows.reserve(n);
            for (orig_i, &xi) in xs.iter().enumerate() {
                if runs.last() != Some(&xi) {
                    runs.push(xi);
                    run_starts.push(orig_i);
                }
                rows.push(runs.len() - 1);
            }
            &runs[..]
        } else {
            xs
        };
        split_all(cx, xs, &run_starts, toks, fixed, perl, use_bytes, loc, &mut rep)
    };
    let pieces = rep.finish(cx, call, res)?;
    let row = |i: usize| if rows.is_empty() { i } else { rows[i] };
    let res = out.root();
    // Large elements need collection points within the inner STRSXP.
    let needs_inner_fill =
        pieces.iter().flatten().any(|p| p.ranges.len() >= 4096 || p.ranges.iter().any(|r| r.len() >= LARGE));
    if !needs_inner_fill {
        cx.fill_list(out, ListKind::List, n, |cx, fill| {
            let xv = strings(x.bind(cx));
            let mut last = None;
            for i in fill.start()..n {
                let k = row(i);
                let t: Ref<'_> = if let Some((prev, t)) = last
                    && prev == k
                {
                    // List stores maintain the reference counts for copy-on-modify.
                    t
                } else if let Some(p) = &pieces[k] {
                    let b = p.bytes(xv.get(i));
                    let mut t = cx.alloc_vector::<Char<'_>>(p.ranges.len())?;
                    for (j, r) in p.ranges.iter().enumerate() {
                        t.set(j, cx.mk_char(&b[r.clone()], p.enc)?);
                    }
                    t.finish().into()
                } else {
                    let mut t = cx.alloc_vector::<Char<'_>>(1)?;
                    t.set(0, cx.na_string());
                    t.finish().into()
                };
                last = Some((k, t));
                if fill.put(i, Ok(t))? {
                    break;
                }
            }
            Ok(Ok(()))
        })?;
    } else {
        cx.build(out, |cx| Ok(cx.alloc_vector::<Ref<'_>>(n)?.finish().into()))?;
        cx.scope(|cx, s| {
            let slot = s.root(cx, cx.nil());
            for i in 0..n {
                if i == 0 || row(i) != row(i - 1) {
                    let p = pieces[row(i)].as_ref();
                    let len = p.map_or(1, |p| p.ranges.len());
                    let elt_out = slot.reset(cx);
                    cx.fill_strings(elt_out, len, |cx, fill| {
                        if let Some(p) = p {
                            let b = p.bytes(strings(x.bind(cx)).get(i));
                            for j in fill.start()..len {
                                if fill.put(j, mk_char_checked(cx, &b[p.ranges[j].clone()], p.enc))? {
                                    break;
                                }
                            }
                        } else {
                            fill.put(0, Ok(cx.na_string()))?;
                        }
                        Ok(Ok(()))
                    })?;
                }
                cx.set_vector_elt_shared(res, i, slot)?;
                if cx.gc_due() {
                    cx.safepoint(Safepoint::Loop)?;
                }
            }
            Ok(())
        })?;
    }
    if attrib::names(x.bind(cx)).is_some() {
        cx.scope(|cx, s| {
            let al = s.capture(cx, |cx, o| {
                cx.build(o, |cx| {
                    let mut a = Attrs::new();
                    if let Some(nm) = attrib::names(x.bind(cx)) {
                        a.install(Attr { tag: cx.sym(RSym::Names), value: nm });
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

#[allow(clippy::too_many_arguments)]
fn split_all(
    cx: &Cx,
    xs: &[Char<'_>],
    orig_idx: &[usize],
    toks: &[Char<'_>],
    fixed: bool,
    perl: bool,
    use_bytes: bool,
    loc: robigo_rtcore::Locale,
    rep: &mut Report,
) -> Result<Vec<Option<Pieces>>, Fail> {
    let (len, tlen) = (xs.len(), toks.len());
    let have_bytes_input = have(toks, Encoding::Bytes) || have(xs, Encoding::Bytes);
    let mut use_bytes = use_bytes;
    if !use_bytes {
        use_bytes = only_ascii(cx, toks) && only_ascii(cx, xs);
    }
    if !use_bytes {
        use_bytes = have_bytes_input;
    }
    let mut use_utf8 = false;
    if !use_bytes {
        // use_UTF8 means use wchar_t* for the TRE engine
        if !fixed && loc.utf8 {
            use_utf8 = true;
        }
        if !use_utf8 {
            use_utf8 = have(toks, Encoding::Utf8) || have(xs, Encoding::Utf8);
        }
        // (not a latin1 locale)
        if !use_utf8 {
            use_utf8 = have(toks, Encoding::Latin1) || have(xs, Encoding::Latin1);
        }
    }
    let m = Mode { fixed, perl, use_bytes, use_utf8, have_bytes_input, loc };
    let mut ans: Vec<Option<Pieces>> = (0..len).map(|_| None).collect();
    let mut scratch = tre::ExecScratch::default();
    // group by token for efficiency with PCRE/TRE versions
    for (itok, &this) in toks.iter().enumerate() {
        let elts = (itok..len).step_by(tlen);
        if this == cx.na_string() {
            // NA token doesn't split
            for i in elts {
                if let Elt::Str(b, enc) = mark_bytes_old(cx, xs[i], m.use_bytes, m.have_bytes_input) {
                    let ranges = std::iter::once(0..b.len()).collect();
                    ans[i] = Some(Pieces::from_owned(b, ranges, enc));
                }
            }
        } else if this.bytes().is_empty() {
            for i in elts {
                ans[i] = split_chars(cx, &m, xs[i], i, rep);
            }
        } else if m.fixed || (!m.perl && m.use_bytes && is_posix_ere_literal(this.bytes())) {
            split_fixed(cx, &m, this, itok, xs, elts, &mut ans, rep)?;
        } else if m.perl {
            split_perl(cx, &m, this, itok, xs, elts, &mut ans, rep)?;
        } else if !m.use_bytes && m.use_utf8 {
            split_wide(cx, &m, this, itok, xs, elts, &mut ans, rep, &mut scratch)?;
        } else {
            split_bytes(cx, &m, this, itok, xs, orig_idx, elts, &mut ans, rep, &mut scratch)?;
        }
    }
    Ok(ans)
}

fn split_chars(cx: &Cx, m: &Mode, xi: Char<'_>, i: usize, rep: &mut Report) -> Option<Pieces> {
    if xi == cx.na_string() {
        return None;
    }
    let buf = input(xi, i, m.use_bytes, m.use_utf8, m.loc, rep)?;
    let mut ranges = Vec::with_capacity(buf.len());
    if !m.use_bytes && (m.use_utf8 || m.loc.utf8) && !xi.is_ascii() {
        let mut p = 0;
        while p < buf.len() {
            let end = (p + utf8clen(buf[p])).min(buf.len());
            ranges.push(p..end);
            p = end;
        }
    } else {
        ranges.extend((0..buf.len()).map(|i| i..i + 1));
    }
    let enc = if !m.use_bytes && (m.use_utf8 || m.loc.utf8) && !xi.is_ascii() {
        if m.use_utf8 { Encoding::Utf8 } else { mark_known(xi, m.loc) }
    } else if m.use_bytes {
        bytes_new(m.have_bytes_input)
    } else {
        mark_known(xi, m.loc)
    };
    Some(Pieces::from_input(buf, ranges, enc))
}

fn split_string<'a>(
    m: &Mode,
    this: Char<'a>,
    itok: usize,
    rep: &mut Report,
) -> Result<std::borrow::Cow<'a, [u8]>, Fail> {
    pattern(this, || format!("'split' string {}", itok + 1), m.use_bytes, m.use_utf8, m.loc, rep)
}

#[allow(clippy::too_many_arguments)]
fn split_fixed(
    cx: &Cx,
    m: &Mode,
    this: Char<'_>,
    itok: usize,
    xs: &[Char<'_>],
    elts: impl Iterator<Item = usize>,
    ans: &mut [Option<Pieces>],
    rep: &mut Report,
) -> Result<(), Fail> {
    let split = split_string(m, this, itok, rep)?;
    let slen = split.len();
    let finder = (slen > 1).then(|| memchr::memmem::Finder::new(&split));
    for i in elts {
        let xi = xs[i];
        if xi == cx.na_string() {
            continue;
        }
        let Some(buf) = input(xi, i, m.use_bytes, m.use_utf8, m.loc, rep) else { continue };
        let enc = piece_mark(m, xi);
        // This is UTF-8 safe since it compares whole strings
        let mut t = Vec::new();
        let mut last = 0;
        let emit = |p| {
            t.push(last..p);
            last = p + slen;
        };
        if let Some(finder) = &finder {
            finder.find_iter(&buf).for_each(emit);
        } else {
            memchr::memchr_iter(split[0], &buf).for_each(emit);
        }
        if last < buf.len() {
            t.push(last..buf.len());
        }
        ans[i] = Some(Pieces::from_input(buf, t, enc));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn split_perl(
    cx: &Cx,
    m: &Mode,
    this: Char<'_>,
    itok: usize,
    xs: &[Char<'_>],
    elts: impl Iterator<Item = usize>,
    ans: &mut [Option<Pieces>],
    rep: &mut Report,
) -> Result<(), Fail> {
    let split = split_string(m, this, itok, rep)?;
    let re = Pcre::prepare_cached(cx, &split, m.use_utf8, false, m.loc, rep)?;
    let mut pm = re.matcher(cx);
    for i in elts {
        let xi = xs[i];
        if xi == cx.na_string() {
            continue;
        }
        let Some(buf) = input(xi, i, m.use_bytes, m.use_utf8, m.loc, rep) else { continue };
        let enc = piece_mark(m, xi);
        let subject = buf.subject();
        let mut t = Vec::new();
        let mut p = 0;
        // each match on the rest of the string, without PCRE2_NOTBOL
        while p < buf.len() {
            // Keep byte 0 of UTF-8 slices on a character boundary so PCRE2's
            // `PCRE2_NO_UTF_CHECK` (`BACKCHAR`/`OP_VREVERSE`) stays sound even
            // when a prior `\C` match left `p` inside a multibyte character.
            let (tail, offset) = subject.slice_from(p).expect("robigo: p < buf.len()");
            let rest = &tail.as_bytes()[offset..];
            match pm.match_at(tail, offset, false) {
                Ok(true) => {
                    let (so, eo) = pm.get(0).expect("robigo: a match has offsets");
                    debug_assert!(so >= offset && eo >= offset);
                    let rel_so = so.saturating_sub(offset);
                    let rel_eo = eo.saturating_sub(offset);
                    if rel_eo > 0 {
                        // Match was non-empty.
                        t.push(p..p + rel_so);
                        p += rel_eo;
                    } else {
                        // Match was empty: the next character.
                        // Only use_UTF8 input has been validated as UTF-8.
                        let clen = if m.use_utf8 { utf8clen(rest[0]) } else { 1 };
                        t.push(p..p + clen.min(rest.len()));
                        p += clen;
                    }
                }
                Ok(false) => break,
                Err(e) => {
                    rep.warn(pcre_exec_error(e, i));
                    break;
                }
            }
        }
        if p < buf.len() {
            t.push(p..buf.len());
        }
        ans[i] = Some(Pieces::from_input(buf, t, enc));
    }
    Ok(())
}

fn tre_first(
    re: &Regex,
    s: Subj<'_>,
    scratch: &mut tre::ExecScratch,
) -> Result<Result<Option<Match>, tre::Status>, Fail> {
    let mut pm = [Match::UNSET];
    Ok(tre_exec_with(re, s, &mut pm, 0, scratch)?.map(|m| m.then_some(pm[0])))
}

#[allow(clippy::too_many_arguments)]
fn split_wide(
    cx: &Cx,
    m: &Mode,
    this: Char<'_>,
    itok: usize,
    xs: &[Char<'_>],
    elts: impl Iterator<Item = usize>,
    ans: &mut [Option<Pieces>],
    rep: &mut Report,
    scratch: &mut tre::ExecScratch,
) -> Result<(), Fail> {
    let Some(wsplit) = wtrans(this, m.loc, rep) else {
        return Err(Fail::Error(format!("'split' string {} is invalid", itok + 1)));
    };
    let re = Regex::new(&wsplit, tre::REG_EXTENDED, crate::text::ctype(m.loc))
        .map_err(|e| tre_fail(e, Some(&tr_char(this, m.loc)), rep))?;
    let ascii_split = this.is_ascii();
    for i in elts {
        let xi = xs[i];
        if xi == cx.na_string() {
            continue;
        }
        let Some(wbuf) = wide_input(xi, i, m.loc, rep) else { continue };
        let maybe_ascii = ascii_split && xi.is_ascii();
        let mut t = Vec::new();
        let mut buf = Vec::new();
        let mut emit = |wc: &[i32], n| {
            let start = buf.len();
            append_wide_utf8(&mut buf, wc, n, maybe_ascii);
            t.push(start..buf.len());
        };
        let mut p = 0;
        while p < wbuf.len() {
            let rest = &wbuf[p..];
            // (do_strsplit ignores tre_regwexec's errors)
            let Ok(Some(mt)) = tre_first(&re, Subj::Wide(rest), scratch)? else { break };
            let (so, eo) = (mt.so as usize, mt.eo as usize);
            if eo > 0 {
                // Match was non-empty.
                emit(&rest[..so], so);
                p += eo;
            } else {
                // Match was empty: the next character, made with length
                // rm_so (0) as the C does
                emit(&rest[..1], so);
                p += 1;
            }
        }
        if p < wbuf.len() {
            let rest = &wbuf[p..];
            emit(rest, rest.len());
        }
        ans[i] = Some(Pieces::from_owned(buf, t, Encoding::Utf8));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn split_bytes(
    cx: &Cx,
    m: &Mode,
    this: Char<'_>,
    itok: usize,
    xs: &[Char<'_>],
    orig_idx: &[usize],
    elts: impl Iterator<Item = usize>,
    ans: &mut [Option<Pieces>],
    rep: &mut Report,
    scratch: &mut tre::ExecScratch,
) -> Result<(), Fail> {
    // never use_UTF8
    let split = split_string(m, this, itok, rep)?;
    let compiled = if m.use_bytes {
        Regex::new_bytes(&split, tre::REG_EXTENDED, crate::text::ctype(m.loc))
    } else {
        tre_comp_native(&split, tre::REG_EXTENDED, m.loc)
    };
    let re = compiled.map_err(|e| tre_fail(e, Some(&String::from_utf8_lossy(&split)), rep))?;
    for i in elts {
        let xi = xs[i];
        if xi == cx.na_string() {
            continue;
        }
        let Some(buf) = input(xi, i, m.use_bytes, false, m.loc, rep) else { continue };
        let enc = if m.use_bytes { bytes_new(m.have_bytes_input) } else { mark_known(xi, m.loc) };
        let mut t = Vec::new();
        let mut p = 0;
        while p < buf.len() {
            let rest = &buf[p..];
            let mt = match tre_first(&re, Subj::Bytes(rest), scratch)? {
                Ok(Some(mt)) => mt,
                Ok(None) => break,
                Err(st) => {
                    // AFAICS the only possible error report is REG_ESPACE
                    if st == tre::Status::Espace {
                        let elem = orig_idx.get(i).copied().unwrap_or(i) + 1;
                        rep.warn(format!("Out-of-memory error in regexp matching for element {elem}"));
                    }
                    break;
                }
            };
            let (so, eo) = (mt.so as usize, mt.eo as usize);
            if eo > 0 {
                // Match was non-empty.
                t.push(p..p + so);
                p += eo;
            } else {
                // Match was empty.
                t.push(p..p + 1);
                p += 1;
            }
        }
        if p < buf.len() {
            t.push(p..buf.len());
        }
        ans[i] = Some(Pieces::from_input(buf, t, enc));
    }
    Ok(())
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::{Mode, Pcre, Report, split_perl, strings};
    use robigo_rtcore::{Char, Encoding, OwnedIsolate};

    fn run_split_perl(input: &str, split: &str) -> Vec<Vec<u8>> {
        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        Pcre::ensure_cache(cx);
        let mode = Mode {
            fixed: false,
            perl: true,
            use_bytes: false,
            use_utf8: true,
            have_bytes_input: false,
            loc: cx.locale(),
        };
        cx.scope(|cx, s| {
            let pair = s
                .capture(cx, |cx, out| {
                    cx.build(out, |cx| {
                        let mut v = cx.alloc_vector::<Char<'_>>(2)?;
                        let x_ch = cx.mk_char(input.as_bytes(), Encoding::Utf8)?;
                        let tok_ch = cx.mk_char(split.as_bytes(), Encoding::Utf8)?;
                        v.set(0, x_ch);
                        v.set(1, tok_ch);
                        Ok(v.finish().into())
                    })
                })
                .unwrap();
            let sv = strings(pair.bind(cx));
            let xi = sv.get(0);
            let tok = sv.get(1);
            let xs = [xi];
            let mut ans = vec![None];
            let mut rep = Report::default();
            split_perl(cx, &mode, tok, 0, &xs, 0..1, &mut ans, &mut rep).unwrap();
            assert!(rep.warnings().is_empty(), "unexpected warnings: {:?}", rep.warnings());
            let pieces = ans[0].as_ref().unwrap();
            let bytes = pieces.bytes(xi);
            pieces.ranges.iter().map(|r| bytes[r.clone()].to_vec()).collect()
        })
    }

    #[test]
    fn split_perl_mid_character_lookbehind_and_boundaries() {
        // Basic mid-character split via `\C`
        assert_eq!(run_split_perl("\u{e9}a", "\\C"), vec![b"".to_vec(), b"".to_vec(), b"".to_vec()]);
        // Regression: OP_VREVERSE variable lookbehind after `\C` mid-character split
        assert_eq!(run_split_perl("\u{e9}a", "\\C(?<=.{0,3})|\\C"), vec![b"".to_vec(), b"".to_vec(), b"".to_vec()]);
        assert_eq!(
            run_split_perl("\u{20ac}a", "\\C(?<=.{0,3})|\\C"),
            vec![b"".to_vec(), b"".to_vec(), b"".to_vec(), b"".to_vec()]
        );
        // Fixed lookbehind (OP_REVERSE) and word boundaries (\b) after `\C`
        assert_eq!(run_split_perl("\u{e9}a", "\\C(?<=.)|\\C"), vec![b"".to_vec(), b"".to_vec(), b"".to_vec()]);
        assert_eq!(run_split_perl("\u{e9}a", "\\C\\b|\\C"), vec![b"".to_vec(), b"".to_vec(), b"".to_vec()]);
        // Char-boundary `^` and empty splits remain unchanged
        assert_eq!(run_split_perl("\u{e9}a", "^"), vec!["\u{e9}".as_bytes().to_vec(), b"a".to_vec()]);
        assert_eq!(run_split_perl("\u{e9}a", ""), vec!["\u{e9}".as_bytes().to_vec(), b"a".to_vec()]);
    }
}
