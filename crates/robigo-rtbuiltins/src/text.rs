//! String comparison and translation as GNU R does them: `Seql`,
//! `Scollate` (C collation, or ICU's root collator through
//! `robigo_text::collate`), `translateChar` and `translateCharUTF8`, over
//! `robigo-text`'s strings.

use robigo_rtcore::{Cx, Diag, IcuCollate, Locale, RError, Root};
use robigo_text::{Enc, Str, TranslateError, translate_char};
use std::borrow::Cow;
use std::cmp::Ordering;

/// `robigo-text`'s view of the isolate's `LC_CTYPE`.
#[inline]
pub fn ctype(loc: Locale) -> robigo_text::Locale {
    if loc.utf8 { robigo_text::Locale::Utf8 } else { robigo_text::Locale::C }
}

/// GNU R's `ENC_KNOWN`: marked latin1 or UTF-8 (the mask, so two marks
/// compare).
fn enc_known(s: Str<'_>) -> u8 {
    match s.enc() {
        Enc::Latin1 => 1,
        Enc::Utf8 => 2,
        _ => 0,
    }
}

/// `translateCharUTF8(s)`: `s` in UTF-8 (what iconv cannot convert written
/// `<xx>`). A "bytes" string is GNU R's error.
// R: sysutils.c:translateCharUTF8, needsTranslationUTF8, translateToUTF8
pub fn to_utf8(s: Str<'_>, loc: Locale) -> Result<Cow<'_, [u8]>, TranslateError> {
    if s.is_ascii() {
        return Ok(Cow::Borrowed(s.bytes()));
    }
    match s.enc() {
        Enc::Utf8 => Ok(Cow::Borrowed(s.bytes())),
        Enc::Bytes => Err(TranslateError),
        // CP1252 to UTF-8, as translate_char does into a UTF-8 locale
        Enc::Latin1 => translate_char(s, robigo_text::Locale::Utf8),
        Enc::Native if loc.utf8 => Ok(Cow::Borrowed(s.bytes())),
        // iconv from the C locale's ASCII: every high byte fails
        Enc::Native => {
            let mut out = Vec::with_capacity(s.bytes().len() + 8);
            for &b in s.bytes() {
                if b < 0x80 {
                    out.push(b);
                } else {
                    out.extend_from_slice(format!("<{b:02x}>").as_bytes());
                }
            }
            Ok(Cow::Owned(out))
        }
    }
}

/// `translateChar(s)`: `s` in the native encoding.
// R: sysutils.c:translateChar
#[inline]
pub fn to_native(s: Str<'_>, loc: Locale) -> Result<Cow<'_, [u8]>, TranslateError> {
    translate_char(s, ctype(loc))
}

/// `translateChar(STRING_ELT(x, i))`: element `i` (below `x`'s length, the
/// caller's part) of the character vector `x` in the native encoding, or
/// GNU R's error for one it cannot be (a "bytes" string). An `x` that is
/// not a character vector is `STRING_ELT`'s error, a package ALTREP one
/// robigo's "not implemented" error: never a panic.
// R: sysutils.c:translateChar
pub fn native_elt(cx: &mut Cx, x: Root<'_>, i: usize) -> robigo_rtcore::RResult<Vec<u8>> {
    let v = x.bind(cx);
    if v.sexptype() != robigo_rtcore::types::STRSXP {
        let msg = format!(
            "STRING_ELT() can only be applied to a 'character vector', not a '{}'",
            crate::util::type_to_char(v)
        );
        return Err(cx.error(&msg));
    }
    if v.needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, None, "translateChar() of a package ALTREP vector"));
    }
    let r = {
        let ch = x.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap().get(i);
        to_native(crate::coerce::text(ch), cx.locale()).map(|b| b.into_owned())
    };
    r.map_err(|e| cx.error(&e.to_string()))
}

/// GNU R's "unable to translate '%s' to native encoding", of the text
/// [`robigo_text::translate_char_warn`] and its siblings give.
// R: sysutils.c:translateToNative
pub fn unable_to_translate(text: &str) -> String {
    format!("unable to translate '{text}' to native encoding")
}

/// `installTrChar(c)`'s name: `c` in the native encoding
/// (`translateToNative(mustWork = 2)`: what iconv cannot convert escaped),
/// with the complete text of the warning GNU R then gives
/// ([`unable_to_translate`], not `translate_char_warn`'s fragment); or the
/// error it raises, after that warning: a "bytes" string, or (`install`,
/// `installNoTrChar`) a name of no bytes or of more than 10000.
// R: sysutils.c:installTrChar, names.c:installNoTrChar, names.c:install
pub fn install_tr_name(s: Str<'_>, loc: Locale) -> Result<(Cow<'_, [u8]>, Option<String>), Diag<'static>> {
    let (n, w) = robigo_text::translate_char_warn(s, ctype(loc)).map_err(|e| Diag::error(e.to_string()))?;
    let w = w.map(|t| unable_to_translate(&t));
    // (translateToNative's warning comes before install's error)
    match check_install_name(&n) {
        Err(m) => Err(Diag::error(m).after_warnings(w.into_iter().collect())),
        Ok(()) => Ok((n, w)),
    }
}

/// `install(name)`'s checks of a name.
// R: names.c:install, names.c:installNoTrChar
pub fn check_install_name(name: &[u8]) -> Result<(), String> {
    if name.is_empty() {
        return Err("attempt to use zero-length variable name".into());
    }
    if name.len() > MAXIDSIZE {
        return Err(format!("variable names are limited to {MAXIDSIZE} bytes"));
    }
    Ok(())
}

/// GNU R's `MAXIDSIZE`: the longest symbol name, in bytes.
pub const MAXIDSIZE: usize = 10000;

/// `installTrChar(STRING_ELT(c, i))`, rooted in `s`: the symbol named by
/// the native translation of element `i` of the character vector `c`,
/// with GNU R's warning for what could not be translated (given before an
/// error of `install`'s) and its errors ([`install_tr_name`]). A name the
/// isolate has already is found in place. A package ALTREP `c` is robigo's
/// "not implemented" error (`STRING_ELT` would run its method); a `c` that
/// is not a character vector, or an `i` past its end, `STRING_ELT`'s
/// error.
// R: sysutils.c:installTrChar
pub fn install_tr_char<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    c: Root<'_>,
    i: usize,
) -> robigo_rtcore::RResult<Root<'s>> {
    // (STRING_ELT tests the type before it runs a class's method)
    if c.bind(cx).sexptype() == robigo_rtcore::types::STRSXP && c.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, None, "installTrChar() of a package ALTREP vector"));
    }
    let r = {
        let cx = &*cx;
        let x = c.bind(cx);
        match x.as_vector::<robigo_rtcore::Char<'_>>() {
            // R: memory.c:STRING_ELT
            None => Err(Diag::error(format!(
                "STRING_ELT() can only be applied to a 'character vector', not a '{}'",
                crate::util::type_to_char(x)
            ))),
            Some(v) if i >= v.len() => Err(Diag::error(format!("attempt access index {i}/{} in STRING_ELT", v.len()))),
            Some(v) => {
                let ch = v.get(i);
                let b = ch.bytes();
                if ch.as_ref() != cx.na_string().as_ref()
                    && !b.is_empty()
                    && b.len() <= MAXIDSIZE
                    && ch.enc() != robigo_rtcore::Encoding::Bytes
                    && b.is_ascii()
                {
                    if let Some(y) = cx.find_symbol(b) {
                        return Ok(s.root(cx, y.as_ref()));
                    }
                    Ok((None, None))
                } else {
                    match install_tr_name(crate::coerce::text(ch), cx.locale()) {
                        Ok((n, None)) => match cx.find_symbol(&n) {
                            Some(y) => return Ok(s.root(cx, y.as_ref())),
                            None => match n {
                                Cow::Borrowed(_) => Ok((None, None)),
                                Cow::Owned(owned) => Ok((Some(owned), None)),
                            },
                        },
                        Ok((n, w)) => Ok((Some(n.into_owned()), w)),
                        Err(d) => Err(d),
                    }
                }
            }
        }
    };
    let (name, w) = r.map_err(|d| cx.raise(d))?;
    if let Some(w) = w {
        cx.warning(&w)?;
    }
    // (a new symbol's PRINTNAME is the string itself, mark and all, when
    // no translation was needed: `Cx::install_tr`, names.c:installNoTrChar)
    let o = s.out(cx);
    let r = o.root();
    cx.build(o, |cx| {
        let ch = c.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap().get(i);
        let bytes = name.as_deref().unwrap_or_else(|| ch.bytes());
        Ok(cx.install_tr(ch, bytes)?.into())
    })?;
    Ok(r)
}

/// Resolve the non-empty `names` of `x` (`0..n`) in forward order via
/// `installTrChar` (`coerce.c`: `do_asfunction`, `do_ascall`, `do_docall`;
/// `subassign.c`: `VectorToPairList`). Returns an empty `Vec` when `x` has
/// no character `names` attribute.
pub(crate) fn install_names<'s>(
    cx: &mut Cx,
    s: robigo_rtcore::Scope<'s>,
    x: Root<'_>,
    n: usize,
) -> robigo_rtcore::RResult<Vec<Option<Root<'s>>>> {
    let Some(nm) = crate::attrib::names(x.bind(cx))
        .filter(|nm| nm.sexptype() == robigo_rtcore::types::STRSXP)
        .map(|nm| s.root(cx, nm))
    else {
        return Ok(Vec::new());
    };
    let len = nm.bind(cx).len().unwrap_or(0).min(n);
    let mut tags = Vec::with_capacity(len);
    for i in 0..len {
        let empty = nm.bind(cx).as_vector::<robigo_rtcore::Char<'_>>().unwrap().get(i).bytes().is_empty();
        let tag = if empty { None } else { Some(install_tr_char(cx, s, nm, i)?) };
        tags.push(tag);
    }
    Ok(tags)
}

/// `translateCharFP(s)`: `s` in the native encoding, or the message of GNU
/// R's `error()`: a "bytes" string, or what iconv could not convert.
// R: sysutils.c:translateCharFP, translateToNative(mustWork = 1)
pub fn to_native_fp(s: Str<'_>, loc: Locale) -> Result<Cow<'_, [u8]>, String> {
    match robigo_text::translate_char2(s, ctype(loc)) {
        Ok(b) => Ok(b),
        Err(robigo_text::Untranslatable::Bytes) => {
            Err("translating strings with \"bytes\" encoding is not allowed".to_owned())
        }
        Err(robigo_text::Untranslatable::Failed(m)) => Err(unable_to_translate(&m)),
    }
}

/// GNU R's `Seql(a, b)`: the same CHARSXP, or, for strings whose
/// `ENC_KNOWN` differ and neither "bytes", the same text in UTF-8. (Two
/// different cached CHARSXPs with the same `ENC_KNOWN` differ.)
// R: memory.c:Seql
pub fn seql(a: Str<'_>, b: Str<'_>, loc: Locale) -> bool {
    // a CHARSXP is its bytes and its mark (ASCII never carries one)
    if a.bytes() == b.bytes() && a.enc() == b.enc() {
        return true;
    }
    // two cached CHARSXPs whose ENC_KNOWN agree ("bytes" counts as none)
    if enc_known(a) == enc_known(b) {
        return false;
    }
    if a.enc() == Enc::Bytes || b.enc() == Enc::Bytes {
        return false;
    }
    match (to_utf8(a, loc), to_utf8(b, loc)) {
        (Ok(p), Ok(q)) => p == q,
        _ => false,
    }
}

/// Why `Scollate` failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollateError {
    /// `translateChar` of a "bytes" string.
    Bytes,
    /// A string ICU's root collator would read without normalizing, which
    /// ICU4X cannot (not in FCD form; robigo_text::collate).
    NotFcd,
    /// `R_ICU_LOCALE` names an ICU locale: robigo has the root collation only.
    IcuLocale,
    /// The environment's `LC_COLLATE` is a locale whose ICU collation may
    /// tailor the root one (not C, `C.UTF-8` or English).
    EnvLocale,
    /// The C library has no locale of the session's `LC_COLLATE` name
    /// (which it had when the name was set).
    Strcoll,
    /// `ucol_strcollUTF8` returned an ICU error status (e.g. invalid UTF-8).
    IcuFailed,
}

impl CollateError {
    /// The error GNU R raises (`Bytes`, `IcuFailed`), or what robigo has not
    /// implemented (reported against `call`, as `not_yet`).
    pub fn diag<'r>(self, call: Option<Root<'r>>) -> Diag<'r> {
        let what = match self {
            // translateChar's error(), against the context
            CollateError::Bytes => return Diag::error("translating strings with \"bytes\" encoding is not allowed"),
            // R: util.c:Scollate: if (U_FAILURE(status)) error("could not collate using ICU")
            CollateError::IcuFailed => return Diag::error("could not collate using ICU"),
            CollateError::NotFcd => {
                "ordering strings not in FCD form (ICU collates them unnormalized, ICU4X only normalized)"
            }
            CollateError::IcuLocale => "ICU collation in the locale R_ICU_LOCALE names",
            CollateError::Strcoll => "strcoll in an LC_COLLATE locale the C library no longer has",
            CollateError::EnvLocale => {
                "ICU collation in the locale LC_COLLATE names (other than C, C.UTF-8 and English)"
            }
        };
        Diag::error_call(call, format!("robigo: {what} is not implemented yet"))
    }

    /// [`CollateError::diag`], raised.
    pub fn raise(self, cx: &mut Cx, call: Option<Root<'_>>) -> RError {
        cx.raise(self.diag(call))
    }
}

/// What `Scollate` compares with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Collation {
    /// `strcoll` of the native translations (`collator == NULL`) in C or
    /// C.UTF-8: `strcmp` (code point order).
    C,
    /// ICU's root collator, `C.UTF-8`'s.
    Root,
    /// ICU's collator of the locale `R_ICU_LOCALE` names.
    Other,
    /// ICU's collator of the session's `LC_COLLATE`, a locale that may
    /// tailor the root collation.
    OtherEnv,
    /// `strcoll` (no collator) in an `LC_COLLATE` locale that is not C or
    /// C.UTF-8 (the environment's `LC_ALL` or `R_ICU_LOCALE` is "C", or
    /// `icuSetCollate(locale = "none")`).
    Strcoll,
}

/// The session's `LC_COLLATE` is one in which `strcoll` is `strcmp`
/// (C, POSIX, C.UTF-8).
fn c_like_collate(cx: &Cx) -> bool {
    matches!(
        cx.locale_name(robigo_rtcore::clib::category::LC_COLLATE).as_slice(),
        b"C" | b"POSIX" | b"C.UTF-8" | b"C.utf8"
    )
}

/// The decision `Scollate` makes at its first call after startup or a
/// reset (`resetICUcollator`, which `Sys.setlocale` of `LC_COLLATE` and
/// `LC_ALL` makes): C when `LC_ALL` (or, unset or empty, `LC_COLLATE`) is
/// "C" in the environment, or when `getLocale()` (`R_ICU_LOCALE` when set
/// and not empty, else the session's `setlocale(LC_COLLATE, NULL)`) is
/// "C"; ICU's collator for that locale otherwise, of which robigo has
/// root's (`C.UTF-8`'s and English's: ICU's "en" has no tailoring).
// R: util.c:Scollate, getLocale
fn decide(cx: &Cx) -> robigo_rtcore::Collation {
    use robigo_rtcore::Collation as D;
    let no_collator = || if c_like_collate(cx) { D::C } else { D::Strcoll };
    let get = |n: &str| robigo_inputs::var_os(n).filter(|v| !v.is_empty());
    let envl = get("LC_ALL").or_else(|| robigo_inputs::var_os("LC_COLLATE"));
    if envl.is_some_and(|v| v.as_encoded_bytes() == b"C") {
        return no_collator();
    }
    if let Some(p) = get("R_ICU_LOCALE") {
        return if p.as_encoded_bytes() == b"C" { no_collator() } else { D::IcuLocale };
    }
    let name = cx.locale_name(robigo_rtcore::clib::category::LC_COLLATE);
    let b = name.as_slice();
    // (glibc names POSIX "C"; robigo's ICU has no "POSIX" tailoring either)
    if matches!(b, b"C" | b"POSIX") {
        D::C
    } else if b.starts_with(b"C.") || b == b"en" || b.starts_with(b"en_") || b.starts_with(b"en.") {
        D::IcuRoot
    } else {
        D::EnvLocale
    }
}

/// GNU R's `Scollate` for one builtin call: the isolate's collator as
/// util.c keeps it (`collator`, `collationLocaleSet`), the
/// `icuSetCollate` override and custom collator included. The collation is
/// decided ([`decide`]) at the first comparison after startup or a reset,
/// not when the handle is made, and cached in the
/// isolate; that comparison also puts ICU in use (`icuGetCollate`) when the
/// collator is ICU's root one.
// R: util.c:Scollate (collationLocaleSet, collator)
pub struct Scollator<'c> {
    cx: &'c Cx,
    loc: Locale,
    custom: Option<std::rc::Rc<robigo_rtcore::icu::Collator>>,
    /// This handle's decision, once made (the isolate's is the same).
    decided: std::cell::Cell<Option<Collation>>,
    /// The `LC_COLLATE` locale `strcoll` compares in, made at the first
    /// such comparison.
    strcoll: std::cell::OnceCell<Option<robigo_rtcore::clib::CollateLocale>>,
}

impl<'c> Scollator<'c> {
    /// The isolate's collator, undecided until a comparison needs it.
    pub fn new(cx: &'c Cx) -> Scollator<'c> {
        Scollator {
            cx,
            loc: cx.locale(),
            custom: cx.icu_collator(),
            decided: std::cell::Cell::new(None),
            strcoll: std::cell::OnceCell::new(),
        }
    }

    /// The session's locale (the translations' native encoding).
    pub fn loc(&self) -> Locale {
        self.loc
    }

    /// What the collator compares with, decided now if not yet.
    fn collation(&self) -> Collation {
        if let Some(c) = self.decided.get() {
            return c;
        }
        let cx = self.cx;
        let c = if cx.icu_override() {
            // icuSetCollate: "ASCII" is strcmp (collationLocaleSet 2),
            // "none" no collator (strcoll), a locale ICU's
            match cx.icu_collate() {
                IcuCollate::Ascii => Collation::C,
                IcuCollate::None if c_like_collate(cx) => Collation::C,
                IcuCollate::None => Collation::Strcoll,
                _ => Collation::Root,
            }
        } else {
            let mut d = cx.locale().collation;
            if d == robigo_rtcore::Collation::Unset {
                d = decide(cx);
                cx.cache_collation(d);
            }
            match d {
                robigo_rtcore::Collation::C => Collation::C,
                robigo_rtcore::Collation::Strcoll => Collation::Strcoll,
                robigo_rtcore::Collation::IcuRoot => Collation::Root,
                robigo_rtcore::Collation::IcuLocale => Collation::Other,
                robigo_rtcore::Collation::EnvLocale => Collation::OtherEnv,
                robigo_rtcore::Collation::Unset => unreachable!("decided above"),
            }
        };
        if c == Collation::Root && cx.icu_collate() == IcuCollate::NotInUse {
            cx.mark_icu_default();
        }
        self.decided.set(Some(c));
        c
    }

    /// `Scollate(a, b)`: `strcoll` of the native translations under C
    /// collation, else ICU's collator over the UTF-8 translations. It
    /// decides the collation even for the same string: a caller whose GNU R
    /// code skips `Scollate` for one CHARSXP (`scmp`, `x != y` tests) checks
    /// that first.
    // R: util.c:Scollate
    pub fn cmp(&self, a: Str<'_>, b: Str<'_>) -> Result<Ordering, CollateError> {
        let loc = self.loc;
        if let Some(coll) = &self.custom {
            let p = to_utf8(a, loc).map_err(|_| CollateError::Bytes)?;
            let q = to_utf8(b, loc).map_err(|_| CollateError::Bytes)?;
            return coll.cmp(&p, &q).map_err(|_| CollateError::IcuFailed);
        }
        match self.collation() {
            Collation::C => {
                let p = to_native(a, loc).map_err(|_| CollateError::Bytes)?;
                let q = to_native(b, loc).map_err(|_| CollateError::Bytes)?;
                Ok(p.as_ref().cmp(q.as_ref()))
            }
            Collation::Root => {
                let p = to_utf8(a, loc).map_err(|_| CollateError::Bytes)?;
                let q = to_utf8(b, loc).map_err(|_| CollateError::Bytes)?;
                static ROOT_COLLATE_PRIMED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
                robigo_rtcore::once_excluding_fork(&ROOT_COLLATE_PRIMED, robigo_text::collate::prime);
                robigo_text::collate::root_strcoll(&p, &q).map_err(|_| CollateError::NotFcd)
            }
            Collation::Other => Err(CollateError::IcuLocale),
            Collation::OtherEnv => Err(CollateError::EnvLocale),
            Collation::Strcoll => {
                let name = || self.cx.locale_name(robigo_rtcore::clib::category::LC_COLLATE);
                let l = self.strcoll.get_or_init(|| robigo_rtcore::clib::CollateLocale::new(&name()));
                let Some(l) = l else { return Err(CollateError::Strcoll) };
                let p = to_native(a, loc).map_err(|_| CollateError::Bytes)?;
                let q = to_native(b, loc).map_err(|_| CollateError::Bytes)?;
                Ok(l.strcoll(p.as_ref(), q.as_ref()))
            }
        }
    }
}
