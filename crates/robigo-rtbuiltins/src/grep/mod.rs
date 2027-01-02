//! grep.c: `strsplit`, `grep`/`grepl`, `sub`/`gsub`, `regexpr`/`gregexpr`
//! and `regexec`, over TRE (`robigo_text::tre`, `perl = FALSE`) and the
//! system's PCRE2 (`perl = TRUE`).
//!
//! A builtin runs in three phases, so that what it reports comes in GNU
//! R's order while nothing is allocated until the results are known:
//!
//! 1. its arguments are checked under `&mut Cx` (GNU R's errors and
//!    warnings before the loop);
//! 2. the matching runs over borrowed strings, recording the warnings GNU R
//!    gives as it goes ([`Report`]) and ending at the first error;
//! 3. the warnings are given, in order, then the error, or the result is
//!    built.
//!
//! A warning that a handler turns into an exit ends the builtin there, as it
//! would in GNU R: what phase 2 did after it is never seen.

// named after its C function (do_grep), like its siblings
pub mod agrep;
#[allow(clippy::module_inception)]
pub mod grep;
pub mod regexpr;
pub mod strsplit;
pub mod sub;

pub use agrep::{do_adist, do_agrep, do_aregexec, do_grepraw, do_pcre_config};
pub use grep::do_grep;
pub use regexpr::{do_regexec, do_regexpr};
pub use strsplit::do_strsplit;
pub use sub::do_gsub;

use crate::coerce::text;
use crate::text::ctype;
use crate::util::not_yet;
use robigo_rtcore::pcre2;
use robigo_rtcore::{Char, Cx, Encoding, Locale, RError, Root};
use robigo_text::tre::{self, Match, Regex};
use robigo_text::{Untranslatable, WideError};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::sync::OnceLock;

pub(crate) const NWARN: usize = 5;

#[derive(Debug)]
pub(crate) enum Fail {
    Error(Vec<u8>),
    NotYet(String),
}

impl Fail {
    pub(crate) fn error(msg: impl Into<Vec<u8>>) -> Self {
        Self::Error(msg.into())
    }
}

#[derive(Default)]
pub(crate) struct Report {
    warnings: Vec<Vec<u8>>,
    nwarn: usize,
}

impl Report {
    #[cfg(test)]
    pub(crate) fn warnings(&self) -> &[Vec<u8>] {
        &self.warnings
    }

    pub(crate) fn warn(&mut self, msg: impl Into<Vec<u8>>) {
        self.warnings.push(msg.into());
    }

    pub(crate) fn warn_capped<M: Into<Vec<u8>>>(&mut self, msg: impl FnOnce() -> M) {
        if self.nwarn < NWARN {
            self.warnings.push(msg().into());
        }
        self.nwarn += 1;
    }

    pub(crate) fn finish<T>(self, cx: &mut Cx, call: Root<'_>, r: Result<T, Fail>) -> Result<T, RError> {
        for w in &self.warnings {
            // (Cx::warning_bytes drops one trailing newline, as errors.c:warning)
            cx.warning_bytes(w)?;
        }
        match r {
            Ok(t) => Ok(t),
            Err(Fail::Error(m)) => Err(cx.error_bytes(&m)),
            Err(Fail::NotYet(what)) => Err(not_yet(cx, Some(call), &what)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Elt {
    Na,
    Str(Vec<u8>, Encoding),
}

impl Elt {
    /// The CHARSXP, upholding H's Rule 1 for `fill_strings` (`LARGE` check).
    pub(crate) fn make_checked<'g>(&self, cx: &'g Cx) -> Result<Char<'g>, robigo_rtcore::NeedGc> {
        match self {
            Elt::Na => Ok(cx.na_string()),
            Elt::Str(b, e) => crate::util::mk_char_checked(cx, b, *e),
        }
    }

    pub(crate) fn of(cx: &Cx, c: Char<'_>) -> Elt {
        if c == cx.na_string() { Elt::Na } else { Elt::Str(c.bytes().to_vec(), c.enc()) }
    }
}

// ---- the encodings of the inputs ---------------------------------------

pub(crate) fn strings<'g>(x: robigo_rtcore::Ref<'g>) -> robigo_rtcore::Vector<'g, Char<'g>> {
    x.as_vector::<Char<'g>>().expect("robigo: a character vector")
}

// R: grep.c:only_ascii
pub(crate) fn only_ascii(cx: &Cx, x: &[Char<'_>]) -> bool {
    x.iter().all(|&c| c.is_ascii() || c == cx.na_string())
}

// R: grep.c:have_bytes, have_utf8, have_latin1
pub(crate) fn have(x: &[Char<'_>], enc: Encoding) -> bool {
    x.iter().any(|c| c.enc() == enc)
}

// ---- the marks of the results -------------------------------------------

/// `StringTrue(getenv(name))`, read once as GNU R does.
fn env_true(name: &str) -> bool {
    robigo_inputs::var(name).is_ok_and(|v| matches!(v.as_str(), "T" | "True" | "TRUE" | "true"))
}

fn mark_old_as_bytes() -> bool {
    static F: OnceLock<bool> = OnceLock::new();
    *robigo_rtcore::once_excluding_fork(&F, || env_true("_R_REGEX_MARK_OLD_RESULT_AS_BYTES_"))
}

fn mark_new_as_bytes() -> bool {
    static F: OnceLock<bool> = OnceLock::new();
    *robigo_rtcore::once_excluding_fork(&F, || env_true("_R_REGEX_MARK_NEW_RESULT_AS_BYTES_"))
}

// R: grep.c:markBytesOld
pub(crate) fn mark_bytes_old(cx: &Cx, x: Char<'_>, use_bytes: bool, have_bytes_input: bool) -> Elt {
    if !mark_old_as_bytes()
        || !have_bytes_input
        || !use_bytes
        || x.is_ascii()
        || x.enc() == Encoding::Bytes
        || x == cx.na_string()
    {
        Elt::of(cx, x)
    } else {
        Elt::Str(x.bytes().to_vec(), Encoding::Bytes)
    }
}

// R: grep.c:mkBytesNew
pub(crate) fn bytes_new(have_bytes_input: bool) -> Encoding {
    if have_bytes_input || mark_new_as_bytes() { Encoding::Bytes } else { Encoding::Native }
}

// R: util.c:markKnown
pub(crate) fn mark_known(r: Char<'_>, loc: Locale) -> Encoding {
    if matches!(r.enc(), Encoding::Utf8 | Encoding::Latin1) && loc.utf8 { Encoding::Utf8 } else { Encoding::Native }
}

/// `mkCharWLenASCII(wc, nc, maybe_ascii)` with `wc` NUL-terminated after
/// its last element: UTF-8. As in the C, only `wc[..nc]` is read when it
/// is all ASCII and `maybe_ascii`; otherwise `wcstoutf8` converts what of
/// `wc` fits in `(nc + 1) * 4` bytes with the terminator (all of it beyond
/// 8192).
// R: grep.c:mkCharWLenASCII, util.c:wcstoutf8, util.c:Rwcrtomb32
pub(crate) fn wide_utf8(wc: &[i32], nc: usize, maybe_ascii: bool) -> Vec<u8> {
    let mut out = Vec::new();
    append_wide_utf8(&mut out, wc, nc, maybe_ascii);
    out
}

fn append_wide_utf8(out: &mut Vec<u8>, wc: &[i32], nc: usize, maybe_ascii: bool) {
    if maybe_ascii && wc[..nc].iter().all(|&u| (u as u32) <= 127) {
        out.extend(wc[..nc].iter().map(|&u| u as u8));
        return;
    }
    let nb = (nc + 1) * 4;
    let limit = if nb <= 8192 { out.len() + nb } else { usize::MAX };
    out.reserve(nb.min(4 * wc.len() + 1));
    for &u in wc {
        let c = u as u32;
        // utf8_table1: the length of the UTF-8 form, up to 6 bytes
        let n = match c {
            0..=0x7f => 1,
            0x80..=0x7ff => 2,
            0x800..=0xffff => 3,
            0x1_0000..=0x1f_ffff => 4,
            0x20_0000..=0x3ff_ffff => 5,
            _ => 6,
        };
        // need space for the terminal null
        if out.len() + n > limit.saturating_sub(1) {
            break;
        }
        match char::from_u32(c) {
            Some(ch) => out.extend_from_slice(ch.encode_utf8(&mut [0u8; 4]).as_bytes()),
            None => {
                // a surrogate or beyond U+10FFFF, which no conversion here
                // gives: Rwcrtomb32's bytes
                debug_assert!(false, "robigo: wide character {c:#x} from a conversion");
                let mut buf = [0u8; 6];
                let mut v = c;
                for j in (1..n).rev() {
                    buf[j] = 0x80 | (v & 0x3f) as u8;
                    v >>= 6;
                }
                const TABLE2: [u8; 6] = [0, 0xc0, 0xe0, 0xf0, 0xf8, 0xfc];
                buf[0] = TABLE2[n - 1] | v as u8;
                out.extend_from_slice(&buf[..n]);
            }
        }
    }
}

// ---- validity and translation ---------------------------------------------

// R: util.c:utf8clen
#[inline]
pub(crate) fn utf8clen(c: u8) -> usize {
    if c & 0xc0 != 0xc0 {
        return 1;
    }
    const T4: [u8; 64] = [
        1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2,
        2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5,
    ];
    1 + T4[(c & 0x3f) as usize] as usize
}

// R: util.c:utf8Valid, valid_utf8.h
#[inline]
pub(crate) fn utf8_valid(b: &[u8]) -> bool {
    std::str::from_utf8(b).is_ok()
}

// R: util.c:mbcsValid
pub(crate) fn mbcs_valid(b: &[u8]) -> bool {
    let mut i = 0;
    loop {
        match robigo_text::mbrtowc_utf8(b, i) {
            (0, _) => break true,
            (n, _) if n < 0 => break false,
            (n, _) => i += n as usize,
        }
    }
}

// R: sysutils.c:trCharUTF82
pub(crate) fn tr_utf8<'a>(c: Char<'a>, loc: Locale, rep: &mut Report) -> Option<Cow<'a, [u8]>> {
    match robigo_text::translate_char_utf8_2(text(c), ctype(loc)) {
        Ok(b) => Some(b),
        Err(Untranslatable::Failed(m)) => {
            rep.warn(format!("unable to translate '{m}' to UTF-8"));
            None
        }
        Err(Untranslatable::Bytes) => unreachable!("robigo: a \"bytes\" string is matched as bytes"),
    }
}

// R: sysutils.c:translateCharFP2
pub(crate) fn tr_native<'a>(c: Char<'a>, loc: Locale, rep: &mut Report) -> Option<Cow<'a, [u8]>> {
    match robigo_text::translate_char2(text(c), ctype(loc)) {
        Ok(b) => Some(b),
        Err(Untranslatable::Failed(m)) => {
            rep.warn(format!("unable to translate '{m}' to native encoding"));
            None
        }
        Err(Untranslatable::Bytes) => unreachable!("robigo: a \"bytes\" string is matched as bytes"),
    }
}

// R: sysutils.c:translateChar
pub(crate) fn tr_char(c: Char<'_>, loc: Locale) -> Vec<u8> {
    match robigo_text::translate_char(text(c), ctype(loc)) {
        Ok(b) => b.into_owned(),
        Err(_) => c.bytes().to_vec(),
    }
}

// R: sysutils.c:wtransChar2
pub(crate) fn wtrans<'a>(c: Char<'a>, loc: Locale, rep: &mut Report) -> Option<Vec<i32>> {
    match robigo_text::wtrans_char2(text(c), ctype(loc)) {
        Ok(w) => Some(w),
        Err(WideError::Invalid(m)) => {
            rep.warn(format!("unable to translate '{m}' to a wide string"));
            None
        }
        Err(WideError::Bytes) => unreachable!("robigo: a \"bytes\" string is matched as bytes"),
    }
}

/// Keep the result of UTF-8 validation through matching, including when
/// translation produced a new buffer. Byte-mode subjects can be arbitrary.
pub(crate) enum Input<'a> {
    Bytes(Cow<'a, [u8]>),
    Utf8(Cow<'a, str>),
}

impl<'a> Input<'a> {
    fn utf8(bytes: Cow<'a, [u8]>) -> Option<Self> {
        Some(Self::Utf8(match bytes {
            Cow::Borrowed(b) => Cow::Borrowed(std::str::from_utf8(b).ok()?),
            Cow::Owned(b) => Cow::Owned(String::from_utf8(b).ok()?),
        }))
    }

    fn subject(&self) -> pcre2::Subject<'_> {
        match self {
            Self::Bytes(b) => pcre2::Subject::Bytes(b),
            Self::Utf8(s) => pcre2::Subject::Utf8(s),
        }
    }

    pub(crate) fn into_owned_bytes(self) -> Option<Vec<u8>> {
        match self {
            Self::Bytes(Cow::Owned(b)) => Some(b),
            Self::Utf8(Cow::Owned(s)) => Some(s.into_bytes()),
            Self::Bytes(Cow::Borrowed(_)) | Self::Utf8(Cow::Borrowed(_)) => None,
        }
    }
}

impl std::ops::Deref for Input<'_> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.subject().as_bytes()
    }
}

// R: grep.c (the `useBytes` / `use_UTF8` / native preamble of each loop)
pub(crate) fn input<'a>(
    c: Char<'a>,
    i: usize,
    use_bytes: bool,
    use_utf8: bool,
    loc: Locale,
    rep: &mut Report,
) -> Option<Input<'a>> {
    if use_bytes {
        Some(Input::Bytes(Cow::Borrowed(c.bytes())))
    } else if use_utf8 {
        let b = tr_utf8(c, loc, rep).and_then(Input::utf8);
        if b.is_none() {
            rep.warn_capped(|| format!("input string {} is invalid UTF-8", i + 1));
        }
        b
    } else {
        let b = tr_native(c, loc, rep).filter(|b| !loc.utf8 || mbcs_valid(b));
        if b.is_none() {
            rep.warn_capped(|| format!("input string {} is invalid in this locale", i + 1));
        }
        b.map(Input::Bytes)
    }
}

pub(crate) fn pattern<'a>(
    c: Char<'a>,
    what: impl Fn() -> String,
    use_bytes: bool,
    use_utf8: bool,
    loc: Locale,
    rep: &mut Report,
) -> Result<Cow<'a, [u8]>, Fail> {
    if use_bytes {
        Ok(Cow::Borrowed(c.bytes()))
    } else if use_utf8 {
        tr_utf8(c, loc, rep)
            .filter(|b| utf8_valid(b))
            .ok_or_else(|| Fail::error(format!("{} is invalid UTF-8", what())))
    } else {
        tr_native(c, loc, rep)
            .filter(|b| !loc.utf8 || mbcs_valid(b))
            .ok_or_else(|| Fail::error(format!("{} is invalid in this locale", what())))
    }
}

// ---- TRE ------------------------------------------------------------------

// R: grep.c:reg_report
pub(crate) fn tre_fail(e: tre::Error, pat: Option<&[u8]>, rep: &mut Report) -> Fail {
    match e {
        tre::Error::Status(s) => {
            let errbuf = s.message();
            match pat {
                Some(pat) => {
                    // PR#16600 - the regex may be so long that the TRE error
                    // description is truncated out from the message, so give
                    // also a warning
                    rep.warn(format!("TRE pattern compilation error '{errbuf}'"));
                    let mut msg = Vec::with_capacity(pat.len() + errbuf.len() + 40);
                    msg.extend_from_slice(b"invalid regular expression '");
                    msg.extend_from_slice(pat);
                    msg.extend_from_slice(b"', reason '");
                    msg.extend_from_slice(errbuf.as_bytes());
                    msg.push(b'\'');
                    Fail::Error(msg)
                }
                None => Fail::error(format!("invalid regular expression, reason '{errbuf}'")),
            }
        }
        e => exec_fail(e),
    }
}

pub(crate) enum Text<'a> {
    Bytes(Input<'a>),
    Wide(Vec<i32>),
}

impl Text<'_> {
    pub(crate) fn subj(&self) -> Subj<'_> {
        match self {
            Text::Bytes(b) => Subj::Bytes(b),
            Text::Wide(w) => Subj::Wide(w),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Subj<'a> {
    Bytes(&'a [u8]),
    Wide(&'a [i32]),
}

pub(crate) fn tre_exec_with(
    re: &Regex,
    s: Subj<'_>,
    pm: &mut [Match],
    eflags: i32,
    scratch: &mut tre::ExecScratch,
) -> Result<Result<bool, tre::Status>, Fail> {
    let r = match s {
        Subj::Bytes(b) => re.exec_bytes_with(b, pm, eflags, scratch),
        Subj::Wide(w) => re.exec_wide_with(w, pm, eflags, scratch),
    };
    match r {
        Ok(m) => Ok(Ok(m)),
        Err(tre::Error::Status(st)) => Ok(Err(st)),
        Err(e) => Err(exec_fail(e)),
    }
}

pub(crate) fn wide_input(c: Char<'_>, i: usize, loc: Locale, rep: &mut Report) -> Option<Vec<i32>> {
    let w = wtrans(c, loc, rep);
    if w.is_none() {
        rep.warn_capped(|| format!("input string {} is invalid", i + 1));
    }
    w
}

pub(crate) fn exec_fail(e: tre::Error) -> Fail {
    match e {
        tre::Error::Unsupported(what) => Fail::NotYet(format!("'{what}'")),
        e => Fail::error(e.message()),
    }
}

pub(crate) fn tre_comp_native(p: &[u8], cflags: i32, loc: Locale) -> Result<Regex, tre::Error> {
    let w: Vec<i32> = if loc.utf8 {
        robigo_text::wtrans_char2(robigo_text::Str::new(p, robigo_text::Enc::Utf8), ctype(loc))
            .expect("robigo: a valid pattern")
    } else {
        p.iter().map(|&b| b as i32).collect()
    };
    Regex::new(&w, cflags, ctype(loc))
}

// ---- fixed ----------------------------------------------------------------

// R: grep.c:fgrep_one
pub(crate) fn fgrep_one(
    pat: &[u8],
    target: &[u8],
    use_bytes: bool,
    use_utf8: bool,
    loc: Locale,
) -> Option<(usize, usize)> {
    let plen = pat.len();
    if plen == 0 {
        return Some((0, 1));
    }
    let mbcs = loc.utf8;
    if plen == 1 && (use_bytes || !(mbcs || use_utf8)) {
        // a single byte is a common case
        return memchr::memchr(pat[0], target).map(|i| (i, i + 1));
    }
    if !use_bytes && use_utf8 {
        let ib = find(target, pat)?;
        // count leading UTF-8 bytes
        let i = target[..ib].iter().filter(|&&b| b & 0xc0 != 0x80).count();
        Some((i, ib + plen))
    } else if !use_bytes && mbcs {
        // skip along by chars (the string is valid in the locale)
        let (mut ib, mut i) = (0, 0);
        while ib + plen <= target.len() {
            if target[ib..].starts_with(pat) {
                return Some((i, ib + plen));
            }
            ib += utf8clen(target[ib]);
            i += 1;
        }
        None
    } else {
        find(target, pat).map(|i| (i, i + plen))
    }
}

// R: grep.c:fgrep_one_bytes
pub(crate) fn fgrep_one_bytes(
    pat: &[u8],
    target: &[u8],
    use_bytes: bool,
    use_utf8: bool,
    loc: Locale,
) -> Option<usize> {
    let plen = pat.len();
    if plen == 0 {
        return Some(0);
    }
    let mbcs = loc.utf8;
    // UTF-8 allows for byte-based search of valid pattern string inside
    // valid target string, because lead and continuation bytes are taken
    // from distinct ranges.
    if plen == 1 && (use_bytes || use_utf8 || !mbcs) {
        return memchr::memchr(pat[0], target);
    }
    if !use_utf8 && !use_bytes && mbcs {
        // skip along by chars
        let mut ib = 0;
        while ib + plen <= target.len() {
            if target[ib..].starts_with(pat) {
                return Some(ib);
            }
            ib += utf8clen(target[ib]);
        }
        None
    } else {
        find(target, pat)
    }
}

/// Whether `pat` is a non-empty short literal pattern with no POSIX ERE /
/// PCRE2 metacharacters (or NUL), so case-sensitive byte-mode matching is
/// equivalent to fixed substring search. The length cap keeps huge patterns
/// on the real regex engine so engine-specific compile limits (e.g. PCRE2's
/// pattern size limit) still fire.
#[inline]
pub(crate) fn is_posix_ere_literal(pat: &[u8]) -> bool {
    !pat.is_empty()
        && pat.len() <= 4096
        && !pat.iter().any(|&b| {
            matches!(
                b,
                0 | b'.' | b'*' | b'+' | b'?' | b'[' | b']' | b'(' | b')' | b'{' | b'}' | b'^' | b'$' | b'|' | b'\\'
            )
        })
}

enum FixedAtom {
    Byte(u8),
    Class([u64; 4]),
}

impl FixedAtom {
    #[inline]
    fn matches(&self, b: u8) -> bool {
        match *self {
            FixedAtom::Byte(c) => b == c,
            FixedAtom::Class(bits) => (bits[(b >> 6) as usize] & (1u64 << (b & 63))) != 0,
        }
    }
}

struct FixedBranch {
    anchor_off: usize,
    anchor: Vec<u8>,
    checks: Vec<(usize, FixedAtom)>,
}

impl FixedBranch {
    #[inline]
    fn matches_checks(&self, s: &[u8], start: usize) -> bool {
        self.checks.iter().all(|(off, atom)| atom.matches(s[start + *off]))
    }
}

pub(crate) struct FixedLenAlt {
    len: usize,
    branches: Vec<FixedBranch>,
}

impl FixedLenAlt {
    /// Compile `pat` if it is a byte-mode POSIX ERE / PCRE2 alternation of
    /// 1..=16 equal-length branches (`L >= 3`), each a sequence of literal
    /// non-metacharacter ASCII bytes and simple ASCII `[...]` / `[^...]`
    /// classes (no `\`, `[`, `-`, `]`), with a literal run of length >= 3 in
    /// every branch.
    pub(crate) fn try_compile(pat: &[u8]) -> Option<Self> {
        if pat.is_empty() || pat.len() > 4096 {
            return None;
        }
        let mut branch_len: Option<usize> = None;
        let mut branches: Vec<FixedBranch> = Vec::new();
        let mut atoms: Vec<FixedAtom> = Vec::new();
        let mut i = 0;
        loop {
            atoms.clear();
            while i < pat.len() && pat[i] != b'|' {
                let b = pat[i];
                if b == b'[' {
                    i += 1;
                    let neg = i < pat.len() && pat[i] == b'^';
                    if neg {
                        i += 1;
                    }
                    let start = i;
                    let mut bits = if neg { [!1u64, !0u64, !0u64, !0u64] } else { [0u64; 4] };
                    while i < pat.len() && pat[i] != b']' {
                        let cb = pat[i];
                        if cb == 0 || cb >= 0x80 || matches!(cb, b'\\' | b'[' | b'-') {
                            return None;
                        }
                        let mask = 1u64 << (cb & 63);
                        if neg {
                            bits[(cb >> 6) as usize] &= !mask;
                        } else {
                            bits[(cb >> 6) as usize] |= mask;
                        }
                        i += 1;
                    }
                    if i == start || i >= pat.len() {
                        return None;
                    }
                    i += 1; // consume `]`
                    atoms.push(FixedAtom::Class(bits));
                } else {
                    if b == 0
                        || b >= 0x80
                        || matches!(
                            b,
                            b'.' | b'*' | b'+' | b'?' | b']' | b'(' | b')' | b'{' | b'}' | b'^' | b'$' | b'\\'
                        )
                    {
                        return None;
                    }
                    atoms.push(FixedAtom::Byte(b));
                    i += 1;
                }
            }
            if atoms.len() < 3 {
                return None;
            }
            match branch_len {
                Some(expected) if atoms.len() != expected => return None,
                None => branch_len = Some(atoms.len()),
                _ => {}
            }
            // Find the longest contiguous run of literal bytes in this branch.
            let (mut best_off, mut best_len) = (0usize, 0usize);
            let mut j = 0;
            while j < atoms.len() {
                if matches!(atoms[j], FixedAtom::Byte(_)) {
                    let start = j;
                    while j < atoms.len() && matches!(atoms[j], FixedAtom::Byte(_)) {
                        j += 1;
                    }
                    if j - start > best_len {
                        best_off = start;
                        best_len = j - start;
                    }
                } else {
                    j += 1;
                }
            }
            if best_len < 3 {
                return None;
            }
            let mut anchor = Vec::with_capacity(best_len);
            let mut checks = Vec::with_capacity(atoms.len() - best_len);
            for (idx, atom) in atoms.drain(..).enumerate() {
                if idx >= best_off && idx < best_off + best_len {
                    if let FixedAtom::Byte(b) = atom {
                        anchor.push(b);
                    }
                } else {
                    checks.push((idx, atom));
                }
            }
            branches.push(FixedBranch { anchor_off: best_off, anchor, checks });
            if branches.len() > 16 {
                return None;
            }
            if i >= pat.len() {
                break;
            }
            i += 1; // consume `|`
            if i == pat.len() {
                return None; // trailing `|` -> empty branch
            }
        }
        Some(FixedLenAlt { len: branch_len?, branches })
    }

    #[inline]
    pub(crate) fn match_len(&self) -> usize {
        self.len
    }

    #[inline]
    fn find_branch_from(
        br: &FixedBranch,
        finder: &memchr::memmem::Finder<'_>,
        s: &[u8],
        len: usize,
        min_start: usize,
    ) -> Option<usize> {
        let tail = len - br.anchor_off - br.anchor.len();
        let hay = &s[br.anchor_off..s.len() - tail];
        let mut pos = min_start;
        while pos + br.anchor.len() <= hay.len() {
            let rel = finder.find(&hay[pos..])?;
            let cand = pos + rel;
            if br.matches_checks(s, cand) {
                return Some(cand);
            }
            pos = cand + 1;
        }
        None
    }

    /// Find all non-overlapping left-to-right matches (1-based byte starts),
    /// merging one pending hit per branch and advancing past each emitted match.
    pub(crate) fn find_all(&self, s: &[u8]) -> Vec<i32> {
        if s.len() < self.len {
            return Vec::new();
        }
        let n = self.branches.len();
        let finders: Vec<memchr::memmem::Finder<'_>> =
            self.branches.iter().map(|br| memchr::memmem::Finder::new(&br.anchor)).collect();
        let mut pending = [None::<usize>; 16];
        for k in 0..n {
            pending[k] = Self::find_branch_from(&self.branches[k], &finders[k], s, self.len, 0);
        }
        let mut out = Vec::new();
        loop {
            let mut best = None::<usize>;
            for &hit in &pending[..n] {
                if let Some(p) = hit
                    && best.is_none_or(|b| p < b)
                {
                    best = Some(p);
                }
            }
            let Some(pos) = best else { break };
            out.push(pos as i32 + 1);
            let next_allowed = pos + self.len;
            if next_allowed + self.len > s.len() {
                break;
            }
            for k in 0..n {
                if pending[k].is_some_and(|p| p < next_allowed) {
                    pending[k] = Self::find_branch_from(&self.branches[k], &finders[k], s, self.len, next_allowed);
                }
            }
        }
        out
    }

    /// Find the leftmost match start (0-based byte offset).
    pub(crate) fn find_first(&self, s: &[u8]) -> Option<usize> {
        if s.len() < self.len {
            return None;
        }
        let mut best: Option<usize> = None;
        for br in &self.branches {
            let finder = memchr::memmem::Finder::new(&br.anchor);
            let tail = self.len - br.anchor_off - br.anchor.len();
            let max_end = match best {
                Some(b) => (b + br.anchor_off + br.anchor.len() - 1).min(s.len() - tail),
                None => s.len() - tail,
            };
            if max_end < br.anchor_off + br.anchor.len() {
                continue;
            }
            let hay = &s[br.anchor_off..max_end];
            let mut pos = 0;
            while let Some(rel) = finder.find(&hay[pos..]) {
                let cand = pos + rel;
                if best.is_some_and(|b| cand >= b) {
                    break;
                }
                if br.matches_checks(s, cand) {
                    best = Some(cand);
                    break;
                }
                pos = cand + 1;
            }
        }
        best
    }

    pub(crate) fn is_match(&self, s: &[u8]) -> bool {
        if s.len() < self.len {
            return false;
        }
        for br in &self.branches {
            let finder = memchr::memmem::Finder::new(&br.anchor);
            let tail = self.len - br.anchor_off - br.anchor.len();
            let hay = &s[br.anchor_off..s.len() - tail];
            let mut pos = 0;
            while let Some(rel) = finder.find(&hay[pos..]) {
                let cand = pos + rel;
                if br.matches_checks(s, cand) {
                    return true;
                }
                pos = cand + 1;
            }
        }
        false
    }
}

#[inline]
pub(crate) fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() == 1 {
        return memchr::memchr(needle[0], hay);
    }
    memchr::memmem::find(hay, needle)
}

// ---- PCRE -----------------------------------------------------------------

/// A compiled pattern, as the builtins with `perl = TRUE` use it.
pub(crate) struct Pcre {
    re: pcre2::Regex,
    use_jit: bool,
}

#[derive(Default)]
struct PcreCache {
    entries: std::cell::RefCell<Vec<(Vec<u8>, bool, bool, bool, std::rc::Rc<Pcre>)>>,
    stack_size: OnceCell<usize>,
    context: OnceCell<pcre2::MatchContext>,
}
robigo_rtcore::impl_rebuilt_ext!(PcreCache);

const PCRE_CACHE_CAP: usize = 32;

impl PcreCache {
    fn get(cx: &Cx) -> &Self {
        cx.ext::<Self>().expect("robigo: perl builtins install the PCRE cache before matching")
    }

    /// Read and diagnose the stack limit once per isolate. Literal shortcuts
    /// need the warning but have no need for the JIT stack itself.
    // R: grep.c:jit_stack_size
    fn stack_size(&self, rep: &mut Report) -> usize {
        *self.stack_size.get_or_init(|| {
            if let Some(p) = robigo_inputs::var_os("R_PCRE_JIT_STACK_MAXSIZE") {
                let (x, _) = robigo_text::strtod::r_strtod(p.to_string_lossy().as_bytes());
                if (0.0..=1000.0).contains(&x) {
                    return (x * 1024.0 * 1024.0) as usize;
                }
                rep.warn("R_PCRE_JIT_STACK_MAXSIZE invalid and ignored");
            }
            64 * 1024 * 1024
        })
    }
}

impl Pcre {
    pub(crate) fn prepare_cached(
        cx: &Cx,
        pattern: &[u8],
        use_utf8: bool,
        caseless: bool,
        loc: Locale,
        rep: &mut Report,
    ) -> Result<std::rc::Rc<Pcre>, Fail> {
        let use_jit = cx.pcre_use_jit();
        let cache = PcreCache::get(cx);
        {
            let mut entries = cache.entries.borrow_mut();
            if let Some(pos) = entries.iter().position(|(p, u, c, j, _)| {
                *u == use_utf8 && *c == caseless && *j == use_jit && p.as_slice() == pattern
            }) {
                let item = entries.remove(pos);
                let rc = std::rc::Rc::clone(&item.4);
                entries.push(item);
                return Ok(rc);
            }
        }
        let warn_before = rep.warnings.len();
        let compiled = std::rc::Rc::new(Self::prepare(cache, pattern, use_utf8, caseless, use_jit, loc, rep)?);
        // Only cache clean compilations (no warnings).
        if rep.warnings.len() == warn_before {
            let mut entries = cache.entries.borrow_mut();
            if entries.len() >= PCRE_CACHE_CAP {
                entries.remove(0);
            }
            entries.push((pattern.to_vec(), use_utf8, caseless, use_jit, std::rc::Rc::clone(&compiled)));
        }
        Ok(compiled)
    }

    pub(crate) fn ensure_cache(cx: &mut Cx) {
        if cx.ext::<PcreCache>().is_none() {
            cx.set_ext(PcreCache::default());
        }
    }

    pub(crate) fn check_jit_stack_warning(cx: &Cx, rep: &mut Report) {
        if cx.pcre_use_jit() {
            PcreCache::get(cx).stack_size(rep);
        }
    }

    // R: grep.c:R_pcre2_prepare
    fn prepare(
        cache: &PcreCache,
        pattern: &[u8],
        use_utf8: bool,
        caseless: bool,
        use_jit: bool,
        loc: Locale,
        rep: &mut Report,
    ) -> Result<Pcre, Fail> {
        let mut re = pcre2::Regex::new(pattern, use_utf8, caseless).map_err(|(e, off)| {
            let msg = e.message();
            let tail = pcre_native(&pattern[off..], use_utf8, loc);
            let mut w = Vec::with_capacity(msg.len() + tail.len() + 48);
            w.extend_from_slice(b"PCRE pattern compilation error\n\t'");
            w.extend_from_slice(msg.as_bytes());
            w.extend_from_slice(b"'\n\tat '");
            w.extend_from_slice(&tail);
            w.extend_from_slice(b"'\n");
            rep.warn(w);

            let full = pcre_native(pattern, use_utf8, loc);
            let mut err = Vec::with_capacity(full.len() + 32);
            err.extend_from_slice(b"invalid regular expression '");
            err.extend_from_slice(&full);
            err.push(b'\'');
            Fail::Error(err)
        })?;
        if use_jit {
            match re.jit_compile() {
                Ok(()) => {
                    cache.context.get_or_init(|| pcre2::MatchContext::new(cache.stack_size(rep)));
                }
                Err(e) if e.is_jit_unsupported() => {}
                Err(e) => rep.warn(format!("PCRE JIT compilation error\n\t'{}'", e.message())),
            }
        }
        Ok(Pcre { re, use_jit })
    }

    pub(crate) fn capture_names(&self) -> Vec<String> {
        self.re.capture_names()
    }

    /// The matcher for one builtin call's strings: make it once, outside the
    /// loop over them.
    pub(crate) fn matcher<'a>(&'a self, cx: &'a Cx) -> pcre2::Matcher<'a> {
        let ctx = if self.use_jit { PcreCache::get(cx).context.get() } else { None };
        self.re.matcher(ctx)
    }
}

// R: grep.c:R_pcre_exec_error
pub(crate) fn pcre_exec_error(e: pcre2::Error, i: usize) -> String {
    let mut buf = e.message();
    if buf == "recursion limit exceeded" {
        buf.push_str(": consider increasing the C stack size for the R process");
    }
    format!("PCRE error\n\t'{buf}'\n\tfor element {}", i + 1)
}

/// grep.c's `to_native(str, use_UTF8)`: `reEnc(str, CE_UTF8, CE_NATIVE, 1)`
/// for UTF-8 (what the native encoding lacks as `<xx>`), or the original bytes
/// verbatim otherwise.
// R: grep.c:to_native
fn pcre_native(s: &[u8], use_utf8: bool, loc: Locale) -> Cow<'_, [u8]> {
    if use_utf8 && !loc.utf8 {
        let mut out = Vec::with_capacity(s.len());
        for &b in s {
            if b < 0x80 {
                out.push(b);
            } else {
                use std::io::Write;
                let _ = write!(out, "<{b:02x}>");
            }
        }
        Cow::Owned(out)
    } else {
        Cow::Borrowed(s)
    }
}

#[cfg(test)]
mod tests {
    use super::{FixedLenAlt, is_posix_ere_literal};

    #[test]
    fn pcre_context_is_lazy_and_scoped_to_one_isolate() {
        use super::{Pcre, PcreCache, Report};
        use robigo_rtcore::{OwnedIsolate, pcre2};

        let mut a = OwnedIsolate::new();
        let mut b = OwnedIsolate::new();
        let (a, b) = (a.cx(), b.cx());
        for cx in [&mut *a, &mut *b] {
            assert!(cx.ext::<PcreCache>().is_none());
            Pcre::ensure_cache(cx);
            Pcre::check_jit_stack_warning(cx, &mut Report::default());
            assert!(PcreCache::get(cx).context.get().is_none());
        }
        let mut rep = Report::default();
        let re = Pcre::prepare_cached(a, b"(a+)", false, false, a.locale(), &mut rep).unwrap();
        assert!(PcreCache::get(b).context.get().is_none());
        let mut outer = re.matcher(a);
        assert_eq!(outer.match_at(pcre2::Subject::Bytes(b"aaa"), 0, false), Ok(true));
        {
            let nested = Pcre::prepare_cached(a, b"(a+)", false, false, a.locale(), &mut rep).unwrap();
            assert!(std::rc::Rc::ptr_eq(&re, &nested));
            let mut inner = nested.matcher(a);
            assert_eq!(inner.match_at(pcre2::Subject::Bytes(b"a"), 0, false), Ok(true));
            assert_eq!(inner.get(1), Some((0, 1)));
        }
        let other = Pcre::prepare_cached(b, b"(a+)", false, false, b.locale(), &mut rep).unwrap();
        assert!(!std::rc::Rc::ptr_eq(&re, &other));
        if pcre2::is_jit_available() {
            let first = PcreCache::get(a).context.get().unwrap();
            let second = PcreCache::get(b).context.get().unwrap();
            assert!(!std::ptr::eq(first, second));
        }
        assert_eq!(outer.get(1), Some((0, 3)));
        drop(outer);
        // Flipping `PCRE_use_JIT` produces a separate cache entry and skips JIT context setup.
        a.set_pcre_use_jit(false);
        let no_jit = Pcre::prepare_cached(a, b"(a+)", false, false, a.locale(), &mut rep).unwrap();
        assert!(!std::rc::Rc::ptr_eq(&re, &no_jit));
        assert!(!no_jit.use_jit);
        a.set_pcre_use_jit(true);
        let jit_again = Pcre::prepare_cached(a, b"(a+)", false, false, a.locale(), &mut rep).unwrap();
        assert!(std::rc::Rc::ptr_eq(&re, &jit_again));
    }

    #[test]
    fn pcre_compile_error_preserves_raw_bytes() {
        use super::{Fail, Pcre, Report};
        use robigo_rtcore::OwnedIsolate;

        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        Pcre::ensure_cache(cx);
        let mut rep = Report::default();
        let err = Pcre::prepare_cached(cx, b"\xe9(", false, false, cx.locale(), &mut rep).err().unwrap();
        match err {
            Fail::Error(bytes) => assert_eq!(bytes, b"invalid regular expression '\xe9('"),
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(rep.warnings().len(), 1);
    }

    #[test]
    fn fixed_len_alt_handles_overlaps_and_classes() {
        // Overlapping anchor `aaa` where first occurrence fails `[b]` check
        let alt = FixedLenAlt::try_compile(b"[b]aaa").unwrap();
        assert_eq!(alt.find_all(b"aaaaabaaa"), vec![6]);
        assert_eq!(alt.find_first(b"aaaaabaaa"), Some(5));
        assert!(alt.is_match(b"aaaaabaaa"));
        assert!(!alt.is_match(b"aaaaaa"));

        // Overlapping cross-branch matches must pick leftmost non-overlapping
        let alt = FixedLenAlt::try_compile(b"abc|bcd").unwrap();
        assert_eq!(alt.find_all(b"abcdabcd"), vec![1, 5]);
        assert_eq!(alt.find_first(b"xbcdabc"), Some(1));

        // Negated class in fixed-length alternation
        let alt = FixedLenAlt::try_compile(b"[^a]bbb|ccc[^d]").unwrap();
        assert_eq!(alt.find_all(b"abbbxbbbcccdccce"), vec![5, 13]);

        // Huge literal pattern stays off the fixed-literal shortcut so PCRE2
        // compile limits still apply.
        let huge = vec![b'a'; 5000];
        assert!(!is_posix_ere_literal(&huge));
    }
}
