use crate::attrib::{Attr, Attrs};
use robigo_rtcore::RSym;
use robigo_rtcore::clib::category as lc;
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Diag, Encoding, LARGE, Lgl, ListKind, NeedGc, Out, RResult, Ref, Root};

/// The session's `R_Interactive`, which the front end sets
/// ([`set_interactive`]) as `Rf_initialize_R` computes it; FALSE until then.
/// In an embedding application's session it is the application's global
/// ([`bind_interactive`]), read and written where GNU R reads and writes it.
enum Interactive {
    Own(bool),
    Host(HostFlag),
}
robigo_rtcore::impl_rebuilt_ext!(Interactive);

/// An embedding application's C global (`Rinterface.h`'s `R_Interactive`),
/// read and written at each use.
#[derive(Clone, Copy)]
pub struct HostFlag {
    pub get: fn() -> bool,
    pub set: fn(bool),
}

pub fn interactive(cx: &Cx) -> bool {
    match cx.ext::<Interactive>() {
        Some(Interactive::Own(on)) => *on,
        Some(Interactive::Host(h)) => (h.get)(),
        None => false,
    }
}

pub fn set_interactive(cx: &mut Cx, on: bool) {
    if let Some(Interactive::Host(h)) = cx.ext::<Interactive>() {
        (h.set)(on);
        return;
    }
    // (set_ext replaces the state of its type)
    cx.set_ext(Interactive::Own(on));
}

/// Make the embedding application's global the session's `R_Interactive`
/// (robigo-libr's `setup_Rmainloop`): GNU R reads it at every use, so the
/// application's later writes take effect.
pub fn bind_interactive(cx: &mut Cx, host: HostFlag) {
    cx.set_ext(Interactive::Host(host));
}

// R: sysutils.c:do_interactive
pub fn do_interactive(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("interactive").check_arity(cx, call, args)?;
    let on = interactive(cx);
    cx.build_scalar(out, Lgl(on as i32))
}

// R: sysutils.c:do_getenv
pub fn do_getenv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.getenv", true).check_arity(cx, call, args)?;
    if args.get(cx, 0).sexptype() != STRSXP {
        return Err(cx.error("wrong type for argument"));
    }
    let u = args.get(cx, 1);
    if u.sexptype() == STRSXP && u.needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "Sys.getenv() of a package ALTREP 'unset'"));
    }
    if u.sexptype() != STRSXP || u.len() != Some(1) {
        return Err(cx.error("wrong type for argument"));
    }
    let (x, unset) = (args.root(0), args.root(1));
    if x.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "Sys.getenv() of a package ALTREP vector"));
    }
    if crate::util::a4_plant_case(cx, call) && x.bind(cx).len() == Some(3) {
        // PLANT(A4, files): a file GNU R does not write (said on stderr when
        // it cannot be, so that the plant check's failure is explained)
        if let Err(e) = robigo_inputs::write("a4plant", b"") {
            eprintln!("robigo: the a4plant divergence was not planted: {e}");
        }
    }
    // getenv(translateChar(STRING_ELT(CAR(args), j))) (of NA_STRING: "NA")
    let n = x.bind(cx).len().unwrap_or(0);
    let mut tr: Vec<Vec<u8>> = Vec::with_capacity(n);
    for j in 0..n {
        tr.push(crate::text::native_elt(cx, x, j)?);
    }
    let utf8 = cx.locale().utf8;
    cx.build(out, |cx| {
        let names = x.bind(cx).as_vector::<Char<'_>>().unwrap();
        if names.is_empty() {
            // (under the environment's lock: a writer may run on another
            // isolate's thread)
            let all: Vec<Vec<u8>> = robigo_rtcore::clib::env_vars()
                .into_iter()
                .map(|(k, v)| {
                    let mut b = robigo_rtcore::clib::os_bytes(k.as_os_str()).to_vec();
                    b.push(b'=');
                    b.extend_from_slice(robigo_rtcore::clib::os_bytes(v.as_os_str()));
                    b
                })
                .collect();
            let mut ans = cx.alloc_vector::<Char<'_>>(all.len())?;
            for (i, e) in all.iter().enumerate() {
                ans.set(i, cx.mk_char(e, Encoding::Native)?);
            }
            return Ok(ans.finish().into());
        }
        let mut ans = cx.alloc_vector::<Char<'_>>(names.len())?;
        for (i, name) in tr.iter().enumerate() {
            let val = {
                let os_name = robigo_rtcore::clib::os_from_bytes(name);
                robigo_inputs::var_os(&*os_name)
            };
            let c = match val {
                None => unset.bind(cx).as_vector::<Char<'_>>().unwrap().get(0),
                Some(v) => {
                    // known_to_be_utf8: marked UTF-8
                    cx.mk_char(
                        robigo_rtcore::clib::os_bytes(v.as_os_str()),
                        if utf8 { Encoding::Utf8 } else { Encoding::Native },
                    )?
                }
            };
            ans.set(i, c);
        }
        Ok(ans.finish().into())
    })
}

/// `translateChar(STRING_ELT(x, i))` of a character vector that is not a
/// package ALTREP one (checked by the caller), or the message of GNU R's
/// error, raised by the caller once it holds no environment writer.
// R: sysutils.c:translateChar
fn translated(cx: &Cx, x: Root<'_>, i: usize) -> Result<Vec<u8>, String> {
    let ch = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
    crate::text::to_native(crate::coerce::text(ch), cx.locale()).map(|b| b.into_owned()).map_err(|e| e.to_string())
}

fn refused(cx: &mut Cx, call: Root<'_>, f: &str, why: robigo_rtcore::clib::EnvWriteRefused) -> robigo_rtcore::RError {
    use robigo_rtcore::clib::EnvWriteRefused::*;
    let what = match why {
        NotGranted => format!("{f} in an isolate that was not given the process environment"),
        SeveralIsolates => {
            let (maj, min) = robigo_rtcore::clib::MIN_GLIBC;
            format!("{f} with several isolates on glibc older than {maj}.{min}")
        }
        UnderLoader => format!("{f} inside a shared library initializer or finalizer"),
    };
    crate::util::not_yet(cx, Some(call), &what)
}

// R: sysutils.c:do_setenv
pub fn do_setenv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.setenv", true).check_arity(cx, call, args)?;
    let (nm, val) = (args.get(cx, 0), args.get(cx, 1));
    if nm.sexptype() != STRSXP {
        return Err(cx.error("wrong type for argument"));
    }
    if val.sexptype() != STRSXP {
        return Err(cx.error("wrong type for argument"));
    }
    if nm.needs_rooted_altrep() || val.needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "Sys.setenv() of a package ALTREP vector"));
    }
    if nm.len() != val.len() {
        return Err(cx.error("'names' and 'val' are of different lengths"));
    }
    let n = val.len().unwrap();
    let (nm, val) = (args.root(0), args.root(1));
    // one write permission for the whole call, taken before the first
    // element: a refusal changes nothing
    let w = match n {
        0 => None,
        _ => match robigo_rtcore::clib::env_writer(cx) {
            Ok(w) => Some(w),
            Err(why) => return Err(refused(cx, call, "Sys.setenv()", why)),
        },
    };
    // each set as it is translated, as GNU R's loop does (an error leaves
    // the earlier ones set). Nothing here starts an isolate or reads the
    // environment through clib: translation is robigo-text's own code, and
    // its error is raised after the writer is dropped.
    let mut ok = Vec::with_capacity(n);
    for i in 0..n {
        let pair = translated(cx, nm, i).and_then(|name| Ok((name, translated(cx, val, i)?)));
        match (pair, &w) {
            (Ok((name, value)), Some(w)) => ok.push(Lgl(w.set(&name, &value) as i32)),
            (Err(m), _) => {
                drop(w);
                return Err(cx.error(&m));
            }
            (Ok(_), None) => unreachable!("robigo: an element of an empty vector"),
        }
    }
    drop(w);
    cx.build(out, |cx| Ok(cx.alloc_copy(&ok)?.finish().into()))
}

// R: sysutils.c:do_unsetenv
pub fn do_unsetenv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.unsetenv", true).check_arity(cx, call, args)?;
    let x = args.get(cx, 0);
    if x.sexptype() != STRSXP {
        return Err(cx.error("wrong type for argument"));
    }
    if x.needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "Sys.unsetenv() of a package ALTREP vector"));
    }
    let n = x.len().unwrap();
    let nm = args.root(0);
    if n == 0 {
        return cx.build(out, |cx| Ok(cx.alloc_vector::<Lgl>(0)?.finish().into()));
    }
    // one write permission for the whole call (both passes: the second
    // reads an environment no one else changes meanwhile); as for setenv
    let w = match robigo_rtcore::clib::env_writer(cx) {
        Ok(w) => w,
        Err(why) => return Err(refused(cx, call, "Sys.unsetenv()", why)),
    };
    for i in 0..n {
        match translated(cx, nm, i) {
            Ok(name) => w.unset(&name),
            Err(m) => {
                drop(w);
                return Err(cx.error(&m));
            }
        }
    }
    let mut ok = Vec::with_capacity(n);
    for i in 0..n {
        // (translated above, so it cannot fail now)
        let name = translated(cx, nm, i).unwrap_or_default();
        ok.push(Lgl(!w.has(&name) as i32));
    }
    drop(w);
    cx.build(out, |cx| Ok(cx.alloc_copy(&ok)?.finish().into()))
}

// R: platform.c:do_l10n_info
pub fn do_l10n_info(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("l10n_info", true).check_arity(cx, call, args)?;
    let utf8 = cx.locale().utf8;
    cx.build(out, |cx| {
        fn lgl(cx: &Cx, b: bool) -> Result<Ref<'_>, robigo_rtcore::NeedGc> {
            Ok(cx.alloc_copy(&[Lgl(b as i32)])?.finish().into())
        }
        #[cfg(windows)]
        let (mut ans, names) = {
            let mut ans = cx.alloc_vector::<Ref<'_>>(5)?;
            ans.set(0, lgl(cx, utf8)?);
            ans.set(1, lgl(cx, utf8)?);
            ans.set(2, lgl(cx, false)?);
            let cp = if utf8 { 65001i32 } else { 0i32 };
            ans.set(3, cx.alloc_copy(&[cp])?.finish().into());
            ans.set(4, cx.alloc_copy(&[65001i32])?.finish().into());
            let mut names = cx.alloc_vector::<Char<'_>>(5)?;
            for (i, n) in [&b"MBCS"[..], b"UTF-8", b"Latin-1", b"codepage", b"system.codepage"].iter().enumerate() {
                names.set(i, cx.mk_char(n, Encoding::Native)?);
            }
            (ans, names)
        };
        #[cfg(not(windows))]
        let (mut ans, names) = {
            let mut ans = cx.alloc_vector::<Ref<'_>>(4)?;
            ans.set(0, lgl(cx, utf8)?);
            ans.set(1, lgl(cx, utf8)?);
            ans.set(2, lgl(cx, false)?);
            ans.set(3, cx.mk_string(if utf8 { b"UTF-8" } else { b"ANSI_X3.4-1968" }, robigo_rtcore::Encoding::Native)?);
            let mut names = cx.alloc_vector::<Char<'_>>(4)?;
            for (i, n) in [&b"MBCS"[..], b"UTF-8", b"Latin-1", b"codeset"].iter().enumerate() {
                names.set(i, cx.mk_char(n, Encoding::Native)?);
            }
            (ans, names)
        };
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

struct Conv {
    cd: robigo_rtcore::clib::Iconv,
    from_utf8: bool,
    /// True when both source and target encodings are strictly ASCII-preserving
    /// stateless encodings (no BOM, no shift sequences, no transliteration):
    /// any pure ASCII byte sequence (`0x00..=0x7F`) maps 1:1 to itself.
    ascii_identity: bool,
}

/// Encodings where every byte `0x00..=0x7F` encodes the exact ASCII character
/// identically with no BOM, shift state, or transliteration. `""` is the
/// isolate's native encoding (`UTF-8` or `ANSI_X3.4-1968`).
fn is_ascii_compat_encoding(enc: &[u8]) -> bool {
    enc.is_empty()
        || enc.eq_ignore_ascii_case(b"UTF-8")
        || enc.eq_ignore_ascii_case(b"ASCII")
        || enc.eq_ignore_ascii_case(b"US-ASCII")
        || enc.eq_ignore_ascii_case(b"ANSI_X3.4-1968")
        || enc.eq_ignore_ascii_case(b"latin1")
        || enc.eq_ignore_ascii_case(b"ISO-8859-1")
        || enc.eq_ignore_ascii_case(b"ISO_8859-1")
        || enc.eq_ignore_ascii_case(b"ISO8859-1")
        || enc.eq_ignore_ascii_case(b"CP1252")
        || enc.eq_ignore_ascii_case(b"WINDOWS-1252")
}

/// `Riconv_open(to, from)` for `do_iconv` (Linux: `iconv_open`, "utf8"
/// as UTF-8). The C library reads "" as the process's charset; robigo-rt's
/// process stays in "C" and the locale is the isolate's, so "" is the
/// isolate's charset here, as GNU R's is its process's.
// R: sysutils.c:Riconv_open
fn riconv_open(utf8_locale: bool, to: &[u8], from: &[u8]) -> Result<Option<robigo_rtcore::clib::Iconv>, Diag<'static>> {
    let native: &[u8] = if utf8_locale { b"UTF-8" } else { b"ANSI_X3.4-1968" };
    let fix = |e: &[u8]| -> Vec<u8> {
        if e.is_empty() {
            native.to_vec()
        } else if e.eq_ignore_ascii_case(b"utf8") {
            b"UTF-8".to_vec()
        } else {
            e.to_vec()
        }
    };
    use robigo_rtcore::clib::{Iconv, IconvOpenError};
    match Iconv::open(&fix(to), &fix(from), utf8_locale) {
        Ok(cd) => Ok(Some(cd)),
        Err(IconvOpenError::Unsupported) => Ok(None),
        Err(IconvOpenError::NoLocale) => {
            Err(Diag::error("robigo: the C library has no locale object for iconv()'s LC_CTYPE"))
        }
    }
}

struct IconvCache {
    utf8_locale: bool,
    from: Vec<u8>,
    to: Vec<u8>,
    sub: Option<Vec<u8>>,
    arg_obj: Option<Conv>,
    latin1_obj: Option<Conv>,
    utf8_obj: Option<Conv>,
}

enum IconvOut<'a> {
    Failed,
    Identity,
    Converted(&'a [u8]),
}

impl IconvCache {
    fn unsupported(f: &[u8], t: &[u8]) -> Diag<'static> {
        Diag::error(format!(
            "unsupported conversion from '{}' to '{}'",
            String::from_utf8_lossy(f),
            String::from_utf8_lossy(t)
        ))
    }

    fn convert<'a, 'r>(
        &mut self,
        raw_list: bool,
        enc: Encoding,
        inp: &[u8],
        is_ascii: bool,
        buf: &'a mut Vec<u8>,
        call: Root<'r>,
    ) -> Result<IconvOut<'a>, Diag<'r>> {
        // With 'from = ""', encoding flags are used in preference of native
        // encoding
        let obj: &mut Conv = if !raw_list && enc == Encoding::Utf8 && self.from.is_empty() {
            if self.utf8_obj.is_none() {
                let mut cd = riconv_open(self.utf8_locale, &self.to, b"UTF-8")?;
                if cd.is_none() && self.to == b"ASCII//TRANSLIT" {
                    self.to = b"ASCII".to_vec();
                    cd = riconv_open(self.utf8_locale, &self.to, b"UTF-8")?;
                    if self.sub.is_none() {
                        self.sub = Some(b"c99".to_vec());
                    }
                }
                let Some(cd) = cd else { return Err(Self::unsupported(b"UTF-8", &self.to)) };
                self.utf8_obj = Some(Conv { cd, from_utf8: true, ascii_identity: is_ascii_compat_encoding(&self.to) });
            }
            self.utf8_obj.as_mut().unwrap()
        } else if !raw_list && enc == Encoding::Latin1 && self.from.is_empty() {
            if self.latin1_obj.is_none() {
                let mut cd = riconv_open(self.utf8_locale, &self.to, b"latin1")?;
                if cd.is_none() && self.to == b"ASCII//TRANSLIT" {
                    self.to = b"ASCII".to_vec();
                    cd = riconv_open(self.utf8_locale, &self.to, b"latin1")?;
                    if self.sub.is_none() {
                        self.sub = Some(b"?".to_vec());
                    }
                }
                let Some(cd) = cd else { return Err(Self::unsupported(b"latin1", &self.to)) };
                self.latin1_obj =
                    Some(Conv { cd, from_utf8: false, ascii_identity: is_ascii_compat_encoding(&self.to) });
            }
            self.latin1_obj.as_mut().unwrap()
        } else {
            if self.arg_obj.is_none() {
                let mut cd = riconv_open(self.utf8_locale, &self.to, &self.from)?;
                if cd.is_none() && self.to == b"ASCII//TRANSLIT" {
                    self.to = b"ASCII".to_vec();
                    cd = riconv_open(self.utf8_locale, &self.to, &self.from)?;
                    if self.sub.is_none() {
                        self.sub = Some(b"?".to_vec());
                    }
                }
                let Some(cd) = cd else { return Err(Self::unsupported(&self.from, &self.to)) };
                let from_utf8 = self.from == b"UTF-8" || (self.from.is_empty() && self.utf8_locale);
                let ascii_identity = is_ascii_compat_encoding(&self.from) && is_ascii_compat_encoding(&self.to);
                self.arg_obj = Some(Conv { cd, from_utf8, ascii_identity });
            }
            self.arg_obj.as_mut().unwrap()
        };
        if obj.ascii_identity && is_ascii {
            return Ok(IconvOut::Identity);
        }
        match convert_one(obj, inp, self.sub.as_deref(), &self.from, buf) {
            Ok(Some(len)) => Ok(IconvOut::Converted(&buf[..len])),
            Ok(None) => Ok(IconvOut::Failed),
            Err(what) => Err(crate::util::not_yet_diag(Some(call), what)),
        }
    }
}

/// `.Internal(iconv(x, from, to, sub, mark, toRaw))`: each string (or raw
/// vector of a list) converted by the C library's `iconv`; what it cannot
/// convert is NA (NULL with `toRaw`) unless `sub` says what to write
/// instead: `"byte"` (`<xx>` per byte), `"Unicode"` (`<U+XXXX>`) and `"c99"`
/// (`\uxxxx`, `\Uxxxxxxxx`) for UTF-8 input, or any string. `x = NULL`
/// lists the conversions: NULL on Linux (glibc has no `iconvlist`).
// R: sysutils.c:do_iconv
pub fn do_iconv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("iconv", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if x.bind(cx).sexptype() == NILSXP {
        // (HAVE_ICONVLIST is libiconv's)
        out.set(cx, cx.nil());
        return Ok(());
    }
    let one_string = |cx: &Cx, i: usize| -> Option<Option<Vec<u8>>> {
        let v = args.get(cx, i);
        if v.sexptype() != STRSXP || v.len() != Some(1) {
            return None;
        }
        let c = v.as_vector::<Char<'_>>().unwrap().get(0);
        Some((c != cx.na_string()).then(|| c.bytes().to_vec()))
    };
    for (i, name) in [(1, "from"), (2, "to"), (3, "sub")] {
        if args.get(cx, i).needs_rooted_altrep() {
            return Err(crate::util::not_yet(cx, Some(call), "iconv() of a package ALTREP vector"));
        }
        if one_string(cx, i).is_none() {
            return Err(cx.error(&format!("invalid '{name}' argument")));
        }
    }
    // (ASCII: CHAR as is; NA reads as "NA")
    let from = one_string(cx, 1).unwrap().unwrap_or_else(|| b"NA".to_vec());
    let to = one_string(cx, 2).unwrap().unwrap_or_else(|| b"NA".to_vec());
    let sub: Option<Vec<u8>> = match one_string(cx, 3).unwrap() {
        None => None,
        Some(_) => Some(crate::text::native_elt(cx, args.root(3), 0)?),
    };
    let mark = crate::util::as_logical(cx, args.get(cx, 4));
    if mark == i32::MIN {
        return Err(cx.error("invalid 'mark' argument"));
    }
    let to_raw = crate::util::as_logical(cx, args.get(cx, 5));
    if to_raw == i32::MIN {
        return Err(cx.error("invalid 'toRaw' argument"));
    }
    let (mark, to_raw) = (mark != 0, to_raw != 0);
    // some iconv's allow "UTF8", but GNU libiconv does not
    let from = if from.eq_ignore_ascii_case(b"UTF8") { b"UTF-8".to_vec() } else { from };
    let to = if to.eq_ignore_ascii_case(b"UTF8") { b"UTF-8".to_vec() } else { to };
    let utf8_locale = cx.locale().utf8;
    let is_utf8 = to == b"UTF-8" || (to.is_empty() && utf8_locale);
    let is_latin1 = [&b"latin1"[..], b"ISO_8859-1", b"CP1252"].iter().any(|e| to.eq_ignore_ascii_case(e));
    let xv = x.bind(cx);
    let raw_list = xv.sexptype() == VECSXP;
    if !raw_list && xv.sexptype() != STRSXP {
        return Err(cx.error("'x' must be a character vector"));
    }
    if xv.needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "iconv() of a package ALTREP vector"));
    }
    let n = xv.len().unwrap();
    let ienc = if !mark {
        Encoding::Native
    } else if is_latin1 {
        Encoding::Latin1
    } else if is_utf8 {
        Encoding::Utf8
    } else {
        Encoding::Native
    };
    let mut cache = IconvCache { utf8_locale, from, to, sub, arg_obj: None, latin1_obj: None, utf8_obj: None };
    let mut buf: Vec<u8> = Vec::new();
    let res = out.root();
    if to_raw {
        cx.fill_list(out, ListKind::List, n, |cx, fill| {
            let xv = x.bind(cx);
            let na = cx.na_string();
            for i in fill.start()..n {
                let (inp, enc, is_ascii) = if raw_list {
                    let si = xv.as_vector::<Ref<'_>>().unwrap().get(i);
                    match si.sexptype() {
                        NILSXP => {
                            if fill.put(i, Ok(cx.nil()))? {
                                return Ok(Ok(()));
                            }
                            continue;
                        }
                        RAWSXP if si.needs_rooted_altrep() => {
                            return Ok(Err(crate::util::not_yet_diag(
                                Some(call),
                                "iconv() of a package ALTREP vector",
                            )));
                        }
                        RAWSXP => {
                            let s = si.as_vector::<u8>().unwrap().as_slice().unwrap();
                            (s, Encoding::Native, s.is_ascii())
                        }
                        _ => {
                            return Ok(Err(Diag::error(
                                "'x' must be a character vector or a list of NULL or raw vectors",
                            )));
                        }
                    }
                } else {
                    let c = xv.as_vector::<Char<'_>>().unwrap().get(i);
                    if c == na {
                        if fill.put(i, Ok(cx.nil()))? {
                            return Ok(Ok(()));
                        }
                        continue;
                    }
                    (c.bytes(), c.enc(), c.is_ascii())
                };
                let conv = match cache.convert(raw_list, enc, inp, is_ascii, &mut buf, call) {
                    Ok(c) => c,
                    Err(d) => return Ok(Err(d)),
                };
                let v = match conv {
                    IconvOut::Identity => {
                        if inp.len() >= LARGE && cx.gc_due() {
                            Err(NeedGc::new(RAWSXP, inp.len()))
                        } else {
                            cx.alloc_copy(inp).map(|v| v.finish().into())
                        }
                    }
                    IconvOut::Converted(b) => {
                        if b.len() >= LARGE && cx.gc_due() {
                            Err(NeedGc::new(RAWSXP, b.len()))
                        } else {
                            cx.alloc_copy(b).map(|v| v.finish().into())
                        }
                    }
                    // (a raw list's duplicate keeps the input; a character
                    // vector's new list has NULL)
                    IconvOut::Failed if raw_list => Ok(xv.as_vector::<Ref<'_>>().unwrap().get(i)),
                    IconvOut::Failed => Ok(cx.nil()),
                };
                if fill.put(i, v)? {
                    return Ok(Ok(()));
                }
            }
            Ok(Ok(()))
        })?;
    } else {
        cx.fill_strings(out, n, |cx, fill| {
            let xv = x.bind(cx);
            let na = cx.na_string();
            for i in fill.start()..n {
                let (c_opt, inp, enc, is_ascii) = if raw_list {
                    let si = xv.as_vector::<Ref<'_>>().unwrap().get(i);
                    match si.sexptype() {
                        NILSXP => {
                            if fill.put(i, Ok(na))? {
                                return Ok(Ok(()));
                            }
                            continue;
                        }
                        RAWSXP if si.needs_rooted_altrep() => {
                            return Ok(Err(crate::util::not_yet_diag(
                                Some(call),
                                "iconv() of a package ALTREP vector",
                            )));
                        }
                        RAWSXP => {
                            let s = si.as_vector::<u8>().unwrap().as_slice().unwrap();
                            (None, s, Encoding::Native, s.is_ascii())
                        }
                        _ => {
                            return Ok(Err(Diag::error(
                                "'x' must be a character vector or a list of NULL or raw vectors",
                            )));
                        }
                    }
                } else {
                    let c = xv.as_vector::<Char<'_>>().unwrap().get(i);
                    if c == na {
                        if fill.put(i, Ok(na))? {
                            return Ok(Ok(()));
                        }
                        continue;
                    }
                    (Some(c), c.bytes(), c.enc(), c.is_ascii())
                };
                let conv = match cache.convert(raw_list, enc, inp, is_ascii, &mut buf, call) {
                    Ok(c) => c,
                    Err(d) => return Ok(Err(d)),
                };
                let ch = match conv {
                    IconvOut::Identity => {
                        if let Some(c) = c_opt {
                            // An ASCII CHARSXP always carries the ASCII bit and
                            // no encoding mark regardless of `ienc` / `mark`.
                            Ok(c)
                        } else if memchr::memchr(0, inp).is_some() {
                            // Triggers GNU R's verbatim embedded-NUL error
                            // immediately before element i + 1 is inspected.
                            cx.mk_char(inp, ienc)
                        } else {
                            crate::util::mk_char_joined_checked(cx, inp, true, ienc)
                        }
                    }
                    IconvOut::Converted(b) => {
                        if memchr::memchr(0, b).is_some() {
                            cx.mk_char(b, ienc)
                        } else {
                            crate::util::mk_char_checked(cx, b, ienc)
                        }
                    }
                    IconvOut::Failed => Ok(na),
                };
                if fill.put(i, ch)? {
                    return Ok(Ok(()));
                }
            }
            Ok(Ok(()))
        })?;
    }
    crate::attrib::shallow_duplicate_attrib(cx, res, x)?;
    Ok(())
}

// R: memory.c:R_AllocStringBuffer
fn string_buffer_size(cur: usize, blen: usize) -> usize {
    const BSIZE: usize = 8192;
    if blen < cur {
        return cur;
    }
    let blen1 = blen + 1;
    let b = (blen1 / BSIZE) * BSIZE;
    if b < blen1 { b + BSIZE } else { b }
}

/// One element through `obj`, do_iconv's loop from `top_of_loop` reusing
/// `buf` across elements (as GNU R's `cbuff` does): a full buffer is doubled
/// and the element converted again from the start, after the reset of the
/// descriptor's state (whose shift sequence then starts the output, as in
/// GNU R). Returns the number of output bytes written to `buf[..o]`, `None`
/// when the conversion stopped with no `sub`, or the not-implemented case
/// GNU R loops on for ever.
// R: sysutils.c:do_iconv
fn convert_one(
    obj: &mut Conv,
    inp: &[u8],
    sub: Option<&[u8]>,
    from: &[u8],
    buf: &mut Vec<u8>,
) -> Result<Option<usize>, &'static str> {
    use robigo_rtcore::clib::IconvStop;
    use std::io::Write;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    if buf.is_empty() {
        buf.resize(string_buffer_size(0, 0), 0);
    }
    'top_of_loop: loop {
        let mut pos = 0;
        let (mut o, mut outb) = (0usize, buf.len() - 1);
        // First initialize output
        let (_, w, _) = obj.cd.iconv(None, &mut buf[o..o + outb]);
        o += w;
        outb -= w;
        // next_char:
        loop {
            // Then convert input
            let (k, w, stop) = obj.cd.iconv(Some(&inp[pos..]), &mut buf[o..o + outb]);
            pos += k;
            o += w;
            outb -= w;
            let grow = |buf: &mut Vec<u8>| {
                let next = string_buffer_size(buf.len(), 2 * buf.len());
                buf.resize(next, 0);
            };
            match (stop, sub) {
                (None, _) => {
                    // (res != -1 && inb == 0)
                    return Ok((pos == inp.len()).then_some(o));
                }
                (Some(IconvStop::TooBig), _) => {
                    grow(buf);
                    continue 'top_of_loop;
                }
                (Some(_), None) => return Ok(None),
                (Some(_), Some(sub)) => {
                    // (EILSEQ or EINVAL: it seems this gets thrown for
                    // non-convertible input too)
                    let left = inp.len() - pos;
                    if obj.from_utf8 && (sub == b"Unicode" || sub == b"c99") {
                        if outb < if sub == b"Unicode" { 13 } else { 11 } {
                            grow(buf);
                            continue 'top_of_loop;
                        }
                        let (clen, wc) = robigo_text::utf8toucs(inp, pos);
                        if !(clen > 0 && left >= clen as usize) {
                            // (GNU R goes to next_char without consuming:
                            // it loops for ever on what is not UTF-8)
                            return Err("iconv() with sub = \"Unicode\" or \"c99\" of input that is not UTF-8");
                        }
                        let ucs = if robigo_text::is_high_surrogate(wc) {
                            robigo_text::utf8toucs32(wc, inp, pos)
                        } else {
                            wc as u32
                        };
                        pos += clen as usize;
                        let mut tmp = [0u8; 16];
                        let mut cur = std::io::Cursor::new(&mut tmp[..]);
                        match (sub == b"Unicode", ucs < 65536) {
                            (true, _) => {
                                let _ = write!(cur, "<U+{ucs:04X}>");
                            }
                            (false, true) => {
                                let _ = write!(cur, "\\u{ucs:04x}");
                            }
                            (false, false) => {
                                let _ = write!(cur, "\\U{ucs:08x}");
                            }
                        }
                        let n = cur.position() as usize;
                        buf[o..o + n].copy_from_slice(&tmp[..n]);
                        o += n;
                        outb -= n;
                        continue;
                    }
                    let pick = |p: &[u8], n: usize| from.len() >= n && from[..n].eq_ignore_ascii_case(p);
                    let unit = if pick(b"UTF-16", 6) || pick(b"UCS-2", 5) {
                        2
                    } else if pick(b"UTF-32", 6) || pick(b"UCS-4", 5) {
                        4
                    } else {
                        1
                    };
                    let mut u = 0;
                    while u < unit && pos < inp.len() {
                        if sub == b"byte" {
                            if outb < 5 {
                                grow(buf);
                                continue 'top_of_loop;
                            }
                            let b = inp[pos];
                            buf[o..o + 4].copy_from_slice(&[
                                b'<',
                                HEX[(b >> 4) as usize],
                                HEX[(b & 0x0f) as usize],
                                b'>',
                            ]);
                            o += 4;
                            outb -= 4;
                        } else {
                            if outb < sub.len() {
                                grow(buf);
                                continue 'top_of_loop;
                            }
                            buf[o..o + sub.len()].copy_from_slice(sub);
                            o += sub.len();
                            outb -= sub.len();
                        }
                        pos += 1;
                        u += 1;
                    }
                }
            }
        }
    }
}

/// R's locale category numbers (`Sys.getlocale`'s `category` index):
/// 1 `LC_ALL`, 2 `LC_COLLATE`, ... 9 `LC_MEASUREMENT`.
fn r_category(cat: i32) -> Option<lc::c_int> {
    Some(match cat {
        1 => lc::LC_ALL,
        2 => lc::LC_COLLATE,
        3 => lc::LC_CTYPE,
        4 => lc::LC_MONETARY,
        5 => lc::LC_NUMERIC,
        6 => lc::LC_TIME,
        7 => lc::LC_MESSAGES,
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        8 => lc::LC_PAPER,
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        9 => lc::LC_MEASUREMENT,
        _ => return None,
    })
}

fn category_number(cx: &mut Cx, args: Args<'_>) -> RResult<i32> {
    let cat = crate::coerce::vector::as_integer_warn(cx, args.root(0))?;
    if cat == i32::MIN || cat < 0 {
        return Err(cx.error("invalid 'category' argument"));
    }
    Ok(cat)
}

// R: platform.c:do_getlocale
pub fn do_getlocale(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.getlocale", true).check_arity(cx, call, args)?;
    let cat = category_number(cx, args)?;
    let p = r_category(cat).map(|c| cx.locale_name(c)).unwrap_or_default();
    cx.build(out, |cx| cx.mk_string(&p, Encoding::Native))
}

/// A C-like locale: what robigo-rt does in every category but
/// `LC_COLLATE` and `LC_CTYPE` (the C library's "C", "C.UTF-8", and Darwin's
/// "UTF-8").
fn c_like(name: &[u8]) -> bool {
    matches!(name, b"C" | b"POSIX" | b"C.UTF-8" | b"C.utf8" | b"UTF-8")
}

/// `R_check_locale`'s `known_to_be_utf8` for the `LC_CTYPE` locale `name`:
/// `None` for a codeset robigo-rt does not model (neither UTF-8 nor
/// ASCII), or a name the C library does not have.
// R: platform.c:R_check_locale
fn ctype_utf8(name: &[u8]) -> Option<bool> {
    let cs = robigo_rtcore::clib::ctype_codeset(name)?;
    if cs.eq_ignore_ascii_case(b"UTF-8") {
        Some(true)
    } else if matches!(cs.as_slice(), b"ANSI_X3.4-1968" | b"US-ASCII" | b"ASCII") {
        Some(false)
    } else {
        None
    }
}

/// `.Internal(Sys.setlocale(category, locale))`: set the category's
/// locale; the new name ("" with a warning when the C library has no such
/// locale). robigo-rt models a change to a C-like locale and back to the
/// name the session started with (for `LC_CTYPE`, its codeset; for
/// `LC_COLLATE`, `Scollate`'s choice by name); any other change is
/// refused.
// R: platform.c:do_setlocale
pub fn do_setlocale(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.setlocale", true).check_arity(cx, call, args)?;
    let cat = category_number(cx, args)?;
    let l = match args.get(cx, 1).as_vector::<Char<'_>>() {
        Some(v) if v.len() == 1 => v.get(0).bytes().to_vec(),
        _ => return Err(cx.error("invalid 'locale' argument")),
    };
    let Some(c) = r_category(cat) else {
        return Err(cx.error("invalid 'category' argument"));
    };
    let old = cx.locale_names();
    let mut new = old.clone();
    let p = if c == lc::LC_ALL {
        // assume we can set LC_CTYPE iff we can set the rest
        new.set(lc::LC_CTYPE, &l).map(|_| {
            for c in [lc::LC_COLLATE, lc::LC_MONETARY, lc::LC_TIME] {
                new.set(c, &l);
            }
            new.get(lc::LC_ALL)
        })
    } else {
        if c == lc::LC_NUMERIC && l != b"C" {
            // do not complain about C locale - that's the only reliable way
            // to restore sanity
            cx.warning("setting 'LC_NUMERIC' may cause R to function strangely")?;
        }
        new.set(c, &l)
    };
    // what robigo-rt models of the change (before any of it is made)
    let checks: &[(lc::c_int, &str)] = &[
        (lc::LC_CTYPE, "LC_CTYPE"),
        (lc::LC_COLLATE, "LC_COLLATE"),
        (lc::LC_MONETARY, "LC_MONETARY"),
        (lc::LC_NUMERIC, "LC_NUMERIC"),
        (lc::LC_TIME, "LC_TIME"),
        (lc::LC_MESSAGES, "LC_MESSAGES"),
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        (lc::LC_PAPER, "LC_PAPER"),
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        (lc::LC_MEASUREMENT, "LC_MEASUREMENT"),
    ];
    for &(c, n) in checks {
        let (a, b) = (old.get(c), new.get(c));
        let modelled = a == b
            || c == lc::LC_MESSAGES
            || ((c_like(&b) || b == cx.startup_locale_name(c)) && (c != lc::LC_CTYPE || ctype_utf8(&b).is_some()));
        if !modelled {
            let (a, b) = (String::from_utf8_lossy(&a), String::from_utf8_lossy(&b));
            return Err(
                cx.error(&format!("robigo: Sys.setlocale() changing {n} from '{a}' to '{b}' is not implemented yet"))
            );
        }
    }
    cx.set_locale_names(new.clone());
    let mut loc = cx.locale();
    let mut loc_changed = false;
    if c == lc::LC_CTYPE || (c == lc::LC_ALL && p.is_some()) {
        // R_check_locale (checked above: the codeset is one robigo-rt has)
        loc.utf8 = ctype_utf8(&new.get(lc::LC_CTYPE)).unwrap_or(loc.utf8);
        loc_changed = true;
    }
    if c == lc::LC_COLLATE || (c == lc::LC_ALL && p.is_some()) {
        // resetICUcollator(!strcmp(l, "C")): "C" disables ICU (strcoll),
        // anything else leaves the choice to Scollate's next call
        loc.collation = if l == b"C" { robigo_rtcore::Collation::C } else { robigo_rtcore::Collation::Unset };
        loc_changed = true;
        cx.set_icu_override(false);
        cx.set_icu_collate(robigo_rtcore::IcuCollate::NotInUse);
    }
    if loc_changed {
        cx.set_locale(loc);
    }
    let Some(p) = p else {
        cx.build(out, |cx| cx.mk_string(b"", Encoding::Native))?;
        let l = String::from_utf8_lossy(&l).into_owned();
        return cx.warning(&format!("OS reports request to set locale to \"{l}\" cannot be honored"));
    };
    cx.build(out, |cx| cx.mk_string(&p, Encoding::Native))
}

// ---- the session's temporary directory --------------------------------------

/// `srand(TimeToSeed())`: the C library's `rand()` (which `tempfile` names
/// read) seeded as GNU R's startup seeds it, before `InitTempDir`.
// R: main.c:setup_Rmainloop
pub fn seed_rand() {
    robigo_rtcore::clib::srand(crate::rng::time_to_seed(robigo_inputs::Why::process(
        "srand(TimeToSeed()) at startup",
        "the C library's rand state, outside the heap, seeded by the front end on every start; a draw is recorded where it is made",
    )));
}

/// `R_reInitTempDir(die_on_fail)`: unless the session has one, a new
/// directory `<TMPDIR, TMP, TEMP or /tmp>/RtmpXXXXXX` made (the first of
/// them a writable directory), `R_SESSION_TMPDIR` set to it, and it made
/// the session's (`R_TempDir`). The error's message otherwise, which the
/// caller raises: at startup (`die_on_fail`) `R_Suicide`'s, else
/// `errorcall(R_NilValue, ...)`'s. The process environment is written only
/// when the embedder granted it (`EnvWrites`); without the grant the
/// directory is still made and `R_SESSION_TMPDIR` left as it is.
// R: sysutils.c:R_reInitTempDir
pub fn init_temp_dir(cx: &Cx, die_on_fail: bool) -> Result<(), String> {
    use robigo_rtcore::clib;
    let _ = die_on_fail; // (the caller's: how the message is raised)
    if cx.temp_dir().is_some() {
        return Ok(()); // someone else set it
    }
    let var = |n: &str| robigo_inputs::var_os(n).map(|v| clib::os_bytes(v.as_os_str()).to_vec());
    let mut tm = var("TMPDIR");
    if !clib::is_writeable_dir(tm.as_deref()) {
        tm = var("TMP");
        if !clib::is_writeable_dir(tm.as_deref()) {
            tm = var("TEMP");
            if !clib::is_writeable_dir(tm.as_deref()) {
                tm = Some(b"/tmp".to_vec());
            }
        }
    }
    let tm = tm.unwrap_or_default();
    // make sure no spaces in path (isspace, the C locale's)
    if tm.iter().any(|&c| matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')) {
        return Err("'R_TempDir' contains space".into());
    }
    let mut template = tm;
    template.extend_from_slice(b"/RtmpXXXXXX");
    let Some(tmp) = clib::mkdtemp(
        &template,
        robigo_inputs::Why::rebuilt(
            "InitTempDir: the session's temporary directory (tempdir())",
            "made by the front end on every start; R_SESSION_TMPDIR and the isolate's name are rebuilt with it",
        ),
    ) else {
        return Err("cannot create 'R_TempDir'".into());
    };
    if let Ok(w) = clib::env_writer(cx)
        && !w.set(b"R_SESSION_TMPDIR", &tmp)
    {
        drop(w);
        return Err("unable to set R_SESSION_TMPDIR".into());
    }
    cx.set_temp_dir(Some(tmp));
    Ok(())
}

// R: platform.c:R_CleanTempDir
pub fn clean_temp_dir(cx: &Cx) {
    cx.clean_temp_dir();
}

// R: sysutils.c:do_tempdir
pub fn do_tempdir(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("tempdir", true).check_arity(cx, call, args)?;
    let check = crate::util::as_bool2(cx, call, args.root(0))?;
    // (an embedder's isolate that ran no InitTempDir gets one now: GNU R's
    // session always has one)
    let none = cx.temp_dir().is_none();
    if none || (check && !robigo_rtcore::clib::is_writeable_dir(cx.temp_dir().as_deref())) {
        cx.set_temp_dir(None);
        if let Err(m) = init_temp_dir(cx, false) {
            return Err(cx.error_call(None, &m));
        }
    }
    let d = cx.temp_dir().unwrap_or_default();
    cx.build(out, |cx| cx.mk_string(&d, Encoding::Native))
}

const R_PATH_MAX: usize = 4096;

// R: sysutils.c:R_tmpnam2
pub(crate) fn r_tmpnam2(prefix: &[u8], tempdir: &[u8], fileext: &[u8]) -> Result<Vec<u8>, &'static str> {
    let why = robigo_inputs::Why::blocks("R_tmpnam2: a temporary file's name (tempfile())");
    let pid = robigo_inputs::pid(why);
    for _ in 0..100 {
        // RAND_MAX > 16777215: one random number at the end
        let r1 = robigo_rtcore::clib::rand(why);
        let mut res = tempdir.to_vec();
        res.push(b'/');
        res.extend_from_slice(prefix);
        res.extend_from_slice(format!("{pid:x}{r1:x}").as_bytes());
        res.extend_from_slice(fileext);
        // (snprintf's length and the NUL)
        if res.len() + 1 > R_PATH_MAX {
            return Err("temporary name too long");
        }
        // R_FileExists: stat
        if !robigo_inputs::exists(robigo_rtcore::clib::path_from_bytes(&res).as_ref()) {
            return Ok(res);
        }
    }
    Err("cannot find unused tempfile name")
}

// R: sysutils.c:do_tempfile
pub fn do_tempfile(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("tempfile", true).check_arity(cx, call, args)?;
    let (pattern, tempdir, fileext) = (args.root(0), args.root(1), args.root(2));
    let len = |cx: &mut Cx, x: Root<'_>| crate::builtin::length_mut(cx, x).map(|n| n.unwrap_or(0));
    let n1 = len(cx, pattern)?;
    let n2 = len(cx, tempdir)?;
    let n3 = len(cx, fileext)?;
    if pattern.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid filename pattern"));
    }
    if tempdir.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'tempdir' value"));
    }
    if fileext.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid file extension"));
    }
    if n1 < 1 {
        return Err(cx.error("no 'pattern'"));
    }
    if n2 < 1 {
        return Err(cx.error("no 'tempdir'"));
    }
    if n3 < 1 {
        return Err(cx.error("no 'fileext'"));
    }
    for x in [pattern, tempdir, fileext] {
        if x.bind(cx).needs_rooted_altrep() {
            return Err(crate::util::not_yet(cx, Some(call), "tempfile() of a package ALTREP vector"));
        }
    }
    let slen = n1.max(n2).max(n3);
    let mut names: Vec<Vec<u8>> = Vec::with_capacity(slen);
    for i in 0..slen {
        let tr = |cx: &Cx, x: Root<'_>, n: usize| -> Result<Vec<u8>, String> {
            let c = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i % n);
            crate::text::to_native_fp(crate::coerce::text(c), cx.locale()).map(|b| b.into_owned())
        };
        let (tn, td, te) = match (tr(cx, pattern, n1), tr(cx, tempdir, n2), tr(cx, fileext, n3)) {
            (Ok(a), Ok(b), Ok(c)) => (a, b, c),
            (Err(m), _, _) | (_, Err(m), _) | (_, _, Err(m)) => return Err(cx.error(&m)),
        };
        // try to get a new file name
        match r_tmpnam2(&tn, &td, &te) {
            Ok(n) => names.push(n),
            Err(m) => return Err(cx.error(m)),
        }
    }
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(slen)?;
        for (i, n) in names.iter().enumerate() {
            ans.set(i, cx.mk_char(n, Encoding::Native)?);
        }
        Ok(ans.finish().into())
    })
}

// ---- commandArgs, readRenviron, system --------------------------------------

struct CommandArgs(Vec<Vec<u8>>);
robigo_rtcore::impl_rebuilt_ext!(CommandArgs);

// R: CommandLineArgs.c:R_set_command_line_arguments
pub fn set_command_args(cx: &mut Cx, args: Vec<Vec<u8>>) {
    cx.set_ext(CommandArgs(args));
}

// R: CommandLineArgs.c:do_commandArgs
pub fn do_command_args(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("commandArgs", true).check_arity(cx, call, args)?;
    let cli = cx.ext::<CommandArgs>().map(|c| c.0.clone()).unwrap_or_default();
    // the command line, an input of a start that reads it (robigo-inputs;
    // the front end gives the same `argv` to a comparison)
    if robigo_inputs::recording() {
        robigo_inputs::given("argv", &cli.join(&0u8));
    }
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(cli.len())?;
        for (i, a) in cli.iter().enumerate() {
            ans.set(i, cx.mk_char(a, Encoding::Native)?);
        }
        Ok(ans.finish().into())
    })
}

// R: Renviron.c:do_readEnviron
pub fn do_read_renviron(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("readRenviron", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if x.bind(cx).sexptype() != STRSXP || x.bind(cx).len() != Some(1) {
        return Err(cx.error("argument 'x' must be a character string"));
    }
    if x.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "readRenviron() of a package ALTREP vector"));
    }
    let name = crate::text::native_elt(cx, x, 0)?;
    let fn_ = crate::platform::r_expand_file_name(cx, &name)?;
    let w = match robigo_rtcore::clib::env_writer(cx) {
        Ok(w) => w,
        Err(why) => return Err(refused(cx, call, "readRenviron()", why)),
    };
    let mut warnings: Vec<String> = Vec::new();
    let res = crate::renviron::read_renviron(&fn_, &|k| w.get(k), &mut |k, v| w.set(k, v), &mut |m| {
        warnings.push(String::from_utf8_lossy(m).into_owned())
    });
    drop(w);
    for msg in warnings {
        // R: Renviron.c:Renviron_warning uses warningcall(R_NilValue, ...)
        cx.warning_call(None, &msg)?;
    }
    if !res {
        cx.warning(&format!("file '{}' cannot be opened for reading", String::from_utf8_lossy(&fn_)))?;
    }
    cx.build_scalar(out, Lgl(res as i32))
}

fn split_intern_lines(out: &[u8]) -> Vec<&[u8]> {
    if out.is_empty() {
        return Vec::new();
    }
    out.split_inclusive(|&b| b == b'\n').map(|line| line.strip_suffix(b"\n").unwrap_or(line)).collect()
}

// R: unix/sys-unix.c:do_system (last_is_amp)
fn ends_with_amp(cmd: &[u8]) -> bool {
    let mut last_is_amp = false;
    for &b in cmd {
        if b == b'&' {
            last_is_amp = true;
        } else if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            last_is_amp = false;
        }
    }
    last_is_amp
}

// R: unix/sys-unix.c:cmdError
fn raise_cmd_error(cx: &mut Cx, cmd: &[u8], msg: &str, errno: Option<i32>) -> robigo_rtcore::RError {
    cx.scope(|cx, s| {
        let o_cmd = s.out(cx);
        let cmd_val = o_cmd.root();
        if let Err(e) = cx.build(o_cmd, |cx| cx.mk_string(cmd, Encoding::Native)) {
            return e;
        }
        if let Some(code) = errno {
            let o_errno = s.out(cx);
            let errno_val = o_errno.root();
            if let Err(e) = cx.build_scalar(o_errno, code) {
                return e;
            }
            let err_str = crate::platform::strerror(&std::io::Error::from_raw_os_error(code));
            let o_err = s.out(cx);
            let err_val = o_err.root();
            if let Err(e) = cx.build(o_err, |cx| cx.mk_string(err_str.as_bytes(), Encoding::Native)) {
                return e;
            }
            let cond = robigo_rtcore::ErrorCond {
                class: "cmdError",
                subclass: None,
                msg: msg.as_bytes(),
                fields: &[("cmd", cmd_val), ("errno", errno_val), ("error", err_val)],
                exit_only: false,
            };
            cx.error_condition(&cond)
        } else {
            let cond = robigo_rtcore::ErrorCond {
                class: "cmdError",
                subclass: None,
                msg: msg.as_bytes(),
                fields: &[("cmd", cmd_val)],
                exit_only: false,
            };
            cx.error_condition(&cond)
        }
    })
}

// R: unix/sys-unix.c:do_system
/// `system(timeout = )`'s clock: the command's run and its grace period,
/// measured in this process only.
const SYSTEM_TIMEOUT: robigo_inputs::Why =
    robigo_inputs::Why::process("system(timeout = ): the command's elapsed time", "a duration within this process");

pub fn do_system(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    use robigo_rtcore::clib;
    #[cfg(unix)]
    use std::ffi::OsStr;
    #[cfg(unix)]
    use std::io::Read;
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    #[cfg(unix)]
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    crate::row!("system", true).check_arity(cx, call, args)?;
    let cmd_arg = args.root(0);
    if cmd_arg.bind(cx).sexptype() == STRSXP && cmd_arg.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "system() of a package ALTREP command"));
    }
    // R: isValidStringF(x) accepts NA_STRING ("NA") and rejects only ""
    let valid_cmd = {
        let v = cmd_arg.bind(cx);
        v.sexptype() == STRSXP
            && v.len().unwrap_or(0) >= 1
            && !v.as_vector::<Char<'_>>().unwrap().get(0).bytes().is_empty()
    };
    if !valid_cmd {
        return Err(cx.error("non-empty character argument expected"));
    }
    #[cfg(windows)]
    let (intern, timeout, consignals) = {
        let flag = crate::coerce::vector::as_integer_warn(cx, args.root(1))?;
        let intern = i32::from((flag % 10) == 3);
        let timeout = crate::coerce::vector::as_integer_warn(cx, args.root(5))?;
        if timeout == i32::MIN || timeout < 0 {
            return Err(cx.error("invalid 'timeout' argument"));
        }
        let consignals = crate::util::as_logical(cx, args.get(cx, 6));
        if consignals == i32::MIN {
            return Err(cx.error("'receive.console.signals' must be logical and not NA"));
        }
        (intern, timeout, consignals)
    };
    #[cfg(not(windows))]
    let (intern, timeout, consignals) = {
        let intern = crate::util::as_logical(cx, args.get(cx, 1));
        if intern == i32::MIN {
            return Err(cx.error("'intern' must be logical and not NA"));
        }
        let timeout = crate::coerce::vector::as_integer_warn(cx, args.root(2))?;
        if timeout == i32::MIN || timeout < 0 {
            return Err(cx.error("invalid 'timeout' argument"));
        }
        let consignals = crate::util::as_logical(cx, args.get(cx, 3));
        if consignals == i32::MIN {
            return Err(cx.error("'receive.console.signals' must be logical and not NA"));
        }
        (intern, timeout, consignals)
    };
    let cmd = crate::platform::translate_fp(cx, cmd_arg, 0)?;
    let cmd_str = String::from_utf8_lossy(&cmd).into_owned();
    let last_is_amp = ends_with_amp(&cmd);
    if timeout > 0 && last_is_amp {
        return Err(cx.error("Timeout with background running processes is not supported."));
    }
    cx.flush_console();
    let _ = std::io::stdout().flush();

    let env_snap = clib::env_vars_for_child();
    #[cfg(unix)]
    let (status, stdout, timed_out) = {
        let use_pg_no_timeout = intern == 0 && timeout == 0 && interactive(cx) && last_is_amp && consignals == 0;
        let raw_status = |s: std::process::ExitStatus, intern: bool| -> i32 {
            if intern { s.code().unwrap_or(0) } else { s.code().unwrap_or_else(|| s.into_raw()) }
        };
        if timeout > 0 {
            let mut command = robigo_inputs::command(
                "/bin/sh",
                robigo_inputs::Why::blocks("system(timeout = ): a command run with a time limit"),
            );
            command
                .arg0("sh")
                .arg("-c")
                .arg(OsStr::from_bytes(&cmd))
                .env_clear()
                .envs(env_snap)
                .stdin(std::process::Stdio::null())
                .process_group(0);
            if intern != 0 {
                command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::inherit());
            }
            let mut child = match command.spawn() {
                Ok(c) => c,
                Err(e) if intern != 0 => {
                    // R: unix/sys-unix.c:R_popen_timeout — child exec failures (e.g. E2BIG)
                    // exit 127 ("error in running command"), while parent pipe/fork failures
                    // report "cannot popen" with errno/error fields.
                    const E2BIG: i32 = 7;
                    if e.raw_os_error() == Some(E2BIG) {
                        return Err(raise_cmd_error(cx, &cmd, "error in running command", None));
                    }
                    let msg = format!("cannot popen '{cmd_str}', probable reason '{}'", crate::platform::strerror(&e));
                    return Err(raise_cmd_error(cx, &cmd, &msg, e.raw_os_error()));
                }
                Err(_) => {
                    cx.warning("error in running command")?;
                    cx.set_visible(false);
                    return cx.build_scalar(out, 127i32);
                }
            };
            let pid = child.id() as i32;
            let start = robigo_inputs::instant(SYSTEM_TIMEOUT);
            let limit = std::time::Duration::from_secs(timeout as u64);
            use std::os::fd::AsFd;
            let mut pipe = child.stdout.take();
            if let Some(ref p) = pipe {
                let _ = clib::set_nonblocking(p.as_fd(), true);
            }
            let drain_pipe = |pipe: &mut Option<std::process::ChildStdout>, buf: &mut Vec<u8>| {
                let Some(p) = pipe.as_mut() else { return };
                let mut tmp = [0u8; 8192];
                loop {
                    match p.read(&mut tmp) {
                        Ok(0) => {
                            *pipe = None;
                            break;
                        }
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            *pipe = None;
                            break;
                        }
                    }
                }
            };
            let wait_step = |pipe: &Option<std::process::ChildStdout>, dur: std::time::Duration| {
                if let Some(p) = pipe {
                    let ms = dur.as_millis().clamp(1, i32::MAX as u128) as i32;
                    clib::poll_readable(p.as_fd(), ms);
                } else {
                    std::thread::sleep(dur);
                }
            };
            let mut status = None;
            let mut timed_out = false;
            let mut buf = Vec::new();
            loop {
                if cx.take_user_interrupt() {
                    clib::signal_pg(pid, clib::SIGINT);
                }
                // Keep `child` unreaped while `pipe` is open so its PID/PGID
                // cannot be reused before timeout signals are delivered, and keep
                // enforcing `limit` even after stdout reaches EOF.
                drain_pipe(&mut pipe, &mut buf);
                if pipe.is_none()
                    && let Some(s) = child.try_wait().ok().flatten()
                {
                    status = Some(s);
                    break;
                }
                let now = start.elapsed();
                if now >= limit {
                    timed_out = true;
                    // R: unix/sys-unix.c:timeout_handler — SIGINT, then SIGTERM, then SIGKILL,
                    // with EMERGENCY_TIMEOUT = 20s between escalation signals.
                    const EMERGENCY_TIMEOUT_MS: u64 = 20_000;
                    for (sig, grace_ms) in [
                        (clib::SIGINT, EMERGENCY_TIMEOUT_MS),
                        (clib::SIGTERM, EMERGENCY_TIMEOUT_MS),
                        (clib::SIGKILL, 0u64),
                    ] {
                        if status.is_some() && pipe.is_none() {
                            break;
                        }
                        clib::signal_pg(pid, sig);
                        if grace_ms == 0 {
                            if let Some(mut p) = pipe.take() {
                                let _ = clib::set_nonblocking(p.as_fd(), false);
                                let _ = p.read_to_end(&mut buf);
                            }
                            if status.is_none() {
                                status = child.wait().ok();
                            }
                            break;
                        }
                        let grace_start = robigo_inputs::instant(SYSTEM_TIMEOUT);
                        let grace = std::time::Duration::from_millis(grace_ms);
                        while grace_start.elapsed() < grace {
                            if cx.take_user_interrupt() {
                                clib::signal_pg(pid, clib::SIGINT);
                            }
                            drain_pipe(&mut pipe, &mut buf);
                            if pipe.is_none() {
                                if status.is_none() {
                                    status = child.try_wait().ok().flatten();
                                }
                                if status.is_some() {
                                    break;
                                }
                            }
                            wait_step(&pipe, std::time::Duration::from_millis(5));
                        }
                    }
                    break;
                }
                wait_step(&pipe, (limit - now).min(std::time::Duration::from_millis(10)));
            }
            let code = status.map_or(0, |s| raw_status(s, intern != 0));
            (code, buf, timed_out)
        } else if intern != 0 {
            // (a recorded command: a later start runs it again to compare)
            let mut command = robigo_inputs::shell(&cmd);
            command
                .env_clear()
                .envs(env_snap)
                .stdin(std::process::Stdio::inherit())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::inherit());
            let output = match command.output() {
                Ok(o) => o,
                Err(e) => {
                    robigo_inputs::note_command(&cmd, true, 127, b"");
                    let msg = format!("cannot popen '{cmd_str}', probable reason '{}'", crate::platform::strerror(&e));
                    return Err(raise_cmd_error(cx, &cmd, &msg, e.raw_os_error()));
                }
            };
            let status = raw_status(output.status, true);
            // Preserve signal exit status in the start-input record so a crashed
            // command never compares equal to a clean exit code 0.
            let rec_status = output.status.code().unwrap_or_else(|| output.status.into_raw());
            robigo_inputs::note_command(&cmd, true, rec_status, &output.stdout);
            (status, output.stdout, false)
        } else {
            // (in the background, `&`, the command's effects outlive its status)
            let mut command = if last_is_amp {
                robigo_inputs::command(
                    "/bin/sh",
                    robigo_inputs::Why::blocks("system(\"... &\"): a command left running in the background"),
                )
            } else {
                robigo_inputs::shell(&cmd)
            };
            if last_is_amp {
                command.arg0("sh").arg("-c").arg(OsStr::from_bytes(&cmd));
            }
            command.env_clear().envs(env_snap);
            if use_pg_no_timeout {
                command.stdin(std::process::Stdio::null()).process_group(0);
            }
            let code = match command.status() {
                Ok(s) => raw_status(s, false),
                Err(_) => 127,
            };
            if !last_is_amp {
                robigo_inputs::note_command(&cmd, false, code, b"");
            }
            (code, Vec::new(), false)
        }
    };
    #[cfg(windows)]
    let (status, stdout, timed_out) = {
        use std::os::windows::process::CommandExt;

        let _ = (consignals, interactive(cx));
        // R: base/R/windows/system.R — `.Internal(system(cmd, flag, f, stdout, stderr, timeout, consignals))`
        let stdin_path: Option<Vec<u8>> = {
            let v = args.root(2);
            if v.bind(cx).sexptype() == STRSXP && v.bind(cx).len().unwrap_or(0) >= 1 {
                let s = crate::platform::translate_fp(cx, v, 0)?;
                (!s.is_empty()).then_some(s)
            } else {
                None
            }
        };
        enum WinRedir {
            Inherit,
            Null,
            Pipe,
            File(Vec<u8>),
        }
        let parse_redir = |cx: &mut Cx, arg: Root<'_>, name: &str| -> RResult<WinRedir> {
            let ty = arg.bind(cx).sexptype();
            if ty == LGLSXP {
                let b = crate::util::as_logical(cx, arg.bind(cx));
                if b == i32::MIN {
                    return Err(cx.error(&format!("invalid '{name}' argument")));
                }
                Ok(if b == 1 { WinRedir::Pipe } else { WinRedir::Null })
            } else if ty == STRSXP && arg.bind(cx).len().unwrap_or(0) >= 1 {
                let s = crate::platform::translate_fp(cx, arg, 0)?;
                if s.is_empty() { Ok(WinRedir::Inherit) } else { Ok(WinRedir::File(s)) }
            } else {
                Err(cx.error(&format!("invalid '{name}' argument")))
            }
        };
        let mut out_redir = parse_redir(cx, args.root(3), "stdout")?;
        let mut err_redir = parse_redir(cx, args.root(4), "stderr")?;
        // R: gnuwin32/sys-win32.c:304-330 & base/R/windows/system.R:81-83 —
        // On non-RGui (`Rterm`), `intern != 0` captures only the streams whose
        // argument is `TRUE` (`WinRedir::Pipe`): `system(..., intern = TRUE)`
        // passes `stdout = TRUE, stderr = ""` (keeping stderr on the console),
        // while `system2(..., stdout = "", stderr = TRUE)` captures only stderr.
        // If neither stream is piped when `intern != 0`, GNU R errors with
        // `error(_("invalid %s argument"), "flag")` ("invalid flag argument").
        // When `intern == 0`, any `TRUE` (`Pipe`) argument is treated as
        // inherited console so `command.status()` never deadlocks on an
        // undrained pipe.
        let capture_stdout = intern != 0 && matches!(out_redir, WinRedir::Pipe);
        let capture_stderr = intern != 0 && matches!(err_redir, WinRedir::Pipe);
        if intern != 0 && !capture_stdout && !capture_stderr {
            return Err(cx.error("invalid flag argument"));
        }
        if intern == 0 {
            if matches!(out_redir, WinRedir::Pipe) {
                out_redir = WinRedir::Inherit;
            }
            if matches!(err_redir, WinRedir::Pipe) {
                err_redir = WinRedir::Inherit;
            }
        }

        let shell_prog = robigo_inputs::var_os("COMSPEC").unwrap_or_else(|| std::ffi::OsString::from("cmd.exe"));
        let mut command =
            robigo_inputs::command(&shell_prog, robigo_inputs::Why::blocks("system(): runs a shell command"));
        // Use `/S /C "<cmd>"` with `raw_arg` so Rust's MSVC-style quoting does
        // not escape internal `"` as `\"` (which cmd.exe does not unescape).
        command.raw_arg(format!("/S /C \"{cmd_str}\"")).env_clear().envs(env_snap);
        if let Some(ref p) = stdin_path {
            let f = robigo_inputs::open(clib::path_from_bytes(p)).map_err(|e| {
                let msg = format!(
                    "cannot open file '{}', probable reason '{}'",
                    String::from_utf8_lossy(p),
                    crate::platform::strerror(&e)
                );
                raise_cmd_error(cx, &cmd, &msg, e.raw_os_error())
            })?;
            command.stdin(std::process::Stdio::from(f));
        }
        // R: reuse one handle when stdout and stderr name the same file so
        // concurrent writes share a single file position instead of clobbering.
        let mut shared_out_err = match (&out_redir, &err_redir) {
            (WinRedir::File(a), WinRedir::File(b)) if a == b => {
                let f = robigo_inputs::create(clib::path_from_bytes(a)).map_err(|e| {
                    let msg = format!(
                        "cannot open file '{}', probable reason '{}'",
                        String::from_utf8_lossy(a),
                        crate::platform::strerror(&e)
                    );
                    raise_cmd_error(cx, &cmd, &msg, e.raw_os_error())
                })?;
                let f2 = f.try_clone().map_err(|e| {
                    let msg = format!(
                        "cannot open file '{}', probable reason '{}'",
                        String::from_utf8_lossy(a),
                        crate::platform::strerror(&e)
                    );
                    raise_cmd_error(cx, &cmd, &msg, e.raw_os_error())
                })?;
                Some((f, f2))
            }
            _ => None,
        };
        if let Some((f_out, f_err)) = shared_out_err.take() {
            command.stdout(std::process::Stdio::from(f_out));
            command.stderr(std::process::Stdio::from(f_err));
        } else {
            match out_redir {
                WinRedir::Inherit => {
                    command.stdout(std::process::Stdio::inherit());
                }
                WinRedir::Null => {
                    command.stdout(std::process::Stdio::null());
                }
                WinRedir::Pipe => {
                    command.stdout(std::process::Stdio::piped());
                }
                WinRedir::File(ref p) => {
                    let f = robigo_inputs::create(clib::path_from_bytes(p)).map_err(|e| {
                        let msg = format!(
                            "cannot open file '{}', probable reason '{}'",
                            String::from_utf8_lossy(p),
                            crate::platform::strerror(&e)
                        );
                        raise_cmd_error(cx, &cmd, &msg, e.raw_os_error())
                    })?;
                    command.stdout(std::process::Stdio::from(f));
                }
            }
            match err_redir {
                WinRedir::Inherit => {
                    command.stderr(std::process::Stdio::inherit());
                }
                WinRedir::Null => {
                    command.stderr(std::process::Stdio::null());
                }
                WinRedir::Pipe => {
                    command.stderr(std::process::Stdio::piped());
                }
                WinRedir::File(ref p) => {
                    let f = robigo_inputs::create(clib::path_from_bytes(p)).map_err(|e| {
                        let msg = format!(
                            "cannot open file '{}', probable reason '{}'",
                            String::from_utf8_lossy(p),
                            crate::platform::strerror(&e)
                        );
                        raise_cmd_error(cx, &cmd, &msg, e.raw_os_error())
                    })?;
                    command.stderr(std::process::Stdio::from(f));
                }
            }
        }
        if timeout > 0 {
            let mut child = match command.spawn() {
                Ok(c) => c,
                Err(e) if intern != 0 => {
                    let msg = format!("cannot popen '{cmd_str}', probable reason '{}'", crate::platform::strerror(&e));
                    return Err(raise_cmd_error(cx, &cmd, &msg, e.raw_os_error()));
                }
                Err(_) => {
                    cx.warning("error in running command")?;
                    cx.set_visible(false);
                    return cx.build_scalar(out, 127i32);
                }
            };
            let mut pipe = child.stdout.take();
            let mut err_pipe = child.stderr.take();
            // Both piped streams drain into the shared capture buffer as whole
            // per-stream chunks on a 10 ms poll (approximate interleaving;
            // GNU R's single capture pipe `m == 3` sees exact arrival order).
            let mut buf = Vec::new();
            let start = robigo_inputs::instant(SYSTEM_TIMEOUT);
            let limit = std::time::Duration::from_secs(timeout as u64);
            let mut timed_out = false;
            let status = loop {
                if let Some(p) = pipe.as_mut()
                    && clib::drain_pipe_nonblocking(p, &mut buf)
                {
                    pipe = None;
                }
                if let Some(p) = err_pipe.as_mut()
                    && clib::drain_pipe_nonblocking(p, &mut buf)
                {
                    err_pipe = None;
                }
                if let Some(s) = child.try_wait().ok().flatten() {
                    if let Some(mut p) = pipe.take() {
                        let _ = std::io::Read::read_to_end(&mut p, &mut buf);
                    }
                    if let Some(mut p) = err_pipe.take() {
                        let _ = std::io::Read::read_to_end(&mut p, &mut buf);
                    }
                    break Some(s);
                }
                if cx.take_user_interrupt() || start.elapsed() >= limit {
                    timed_out = start.elapsed() >= limit;
                    let _ = child.kill();
                    let s = child.wait().ok();
                    if let Some(mut p) = pipe.take() {
                        let _ = std::io::Read::read_to_end(&mut p, &mut buf);
                    }
                    if let Some(mut p) = err_pipe.take() {
                        let _ = std::io::Read::read_to_end(&mut p, &mut buf);
                    }
                    break s;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            (
                status.and_then(|s| s.code()).unwrap_or(0),
                if capture_stdout || capture_stderr { buf } else { Vec::new() },
                timed_out,
            )
        } else if capture_stdout || capture_stderr {
            match command.output() {
                Ok(o) => {
                    let mut combined = if capture_stdout { o.stdout } else { Vec::new() };
                    if capture_stderr {
                        combined.extend_from_slice(&o.stderr);
                    }
                    (o.status.code().unwrap_or(0), combined, false)
                }
                Err(e) => {
                    let msg = format!("cannot popen '{cmd_str}', probable reason '{}'", crate::platform::strerror(&e));
                    return Err(raise_cmd_error(cx, &cmd, &msg, e.raw_os_error()));
                }
            }
        } else {
            let code = match command.status() {
                Ok(s) => s.code().unwrap_or(0),
                Err(_) => 127,
            };
            (code, Vec::new(), false)
        }
    };
    #[cfg(not(any(unix, windows)))]
    let (status, stdout, timed_out) = {
        let _ = (consignals, interactive(cx), env_snap, SYSTEM_TIMEOUT);
        if intern != 0 {
            let e = std::io::Error::from_raw_os_error(clib::ENOSYS);
            let msg = format!("cannot popen '{cmd_str}', probable reason '{}'", crate::platform::strerror(&e));
            return Err(raise_cmd_error(cx, &cmd, &msg, Some(clib::ENOSYS)));
        }
        (127, Vec::new(), false)
    };

    if intern != 0 {
        // R: unix/sys-unix.c:1012 — checked before timed_out overrides status to 124.
        if (status & 0xff) == 127 {
            return Err(raise_cmd_error(cx, &cmd, "error in running command", None));
        }
        let status = if timed_out {
            cx.warning(&format!("command '{cmd_str}' timed out after {timeout}s"))?;
            124
        } else {
            if status != 0 {
                cx.warning(&format!("running command '{cmd_str}' had status {status}"))?;
            }
            status
        };
        let lines = split_intern_lines(&stdout);
        cx.set_visible(true);
        cx.build(out, |cx| {
            let mut ans = cx.alloc_vector::<Char<'_>>(lines.len())?;
            for (i, line) in lines.iter().enumerate() {
                // R: mkChar(buf) stops at the first NUL byte.
                let end = line.iter().position(|&b| b == 0).unwrap_or(line.len());
                ans.set(i, cx.mk_char(&line[..end], Encoding::Native)?);
            }
            if status != 0 {
                let mut a = Attrs::new();
                let st = cx.alloc_copy(&[status])?.finish().into();
                a.install(Attr { tag: cx.install(b"status")?, value: st });
                a.apply(cx, &mut ans)?;
            }
            Ok(ans.finish().into())
        })
    } else {
        if status == 127 {
            cx.warning("error in running command")?;
        }
        let status = if timed_out {
            cx.warning(&format!("command '{cmd_str}' timed out after {timeout}s"))?;
            124
        } else {
            status
        };
        cx.set_visible(false);
        cx.build_scalar(out, status)
    }
}

// R: gnuwin32/extra.c:do_syswhich
#[cfg(not(unix))]
pub fn do_sys_which(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.which", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    let n = match x.bind(cx).view() {
        robigo_rtcore::View::Str(sv) => sv.len(),
        _ => return Err(cx.error("character argument expected")),
    };
    let path_var = robigo_inputs::var_os("PATH").unwrap_or_default();
    #[cfg(windows)]
    let dirs: Vec<std::path::PathBuf> = std::env::split_paths(&path_var).collect();
    #[cfg(not(windows))]
    let dirs: Vec<std::path::PathBuf> = robigo_rtcore::clib::os_bytes(&path_var)
        .split(|&b| b == b':')
        .filter(|s| !s.is_empty())
        .map(|s| robigo_rtcore::clib::path_from_bytes(s).into_owned())
        .collect();
    let exts: &[&str] = if cfg!(windows) { &["", ".exe", ".com", ".bat", ".cmd"] } else { &[""] };
    let mut results: Vec<(Option<Vec<u8>>, Option<Vec<u8>>)> = Vec::with_capacity(n);
    for i in 0..n {
        let ch = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
        if ch == cx.na_string() {
            results.push((None, None));
            continue;
        }
        let name = ch.bytes().to_vec();
        let name_str = String::from_utf8_lossy(&name);
        let mut found = Vec::new();
        if !name.is_empty() {
            'outer: for dir in &dirs {
                for ext in exts {
                    let cand = dir.join(format!("{name_str}{ext}"));
                    if robigo_inputs::is_file(&cand) {
                        found = cand.to_string_lossy().into_owned().into_bytes();
                        break 'outer;
                    }
                }
            }
        }
        results.push((Some(name), Some(found)));
    }
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(n)?;
        let mut nms = cx.alloc_vector::<Char<'_>>(n)?;
        for (i, (k, v)) in results.iter().enumerate() {
            match (k, v) {
                (Some(k), Some(v)) => {
                    nms.set(i, cx.mk_char(k, Encoding::Native)?);
                    ans.set(i, cx.mk_char(v, Encoding::Native)?);
                }
                _ => {
                    nms.set(i, cx.na_string());
                    ans.set(i, cx.na_string());
                }
            }
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: nms.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

#[cfg(windows)]
pub fn do_shell_exec(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    crate::row!("shell.exec", true).check_arity(cx, call, args)?;
    Err(crate::util::not_yet(cx, Some(call), "'shell.exec'"))
}

#[cfg(windows)]
pub fn do_mkjunction(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, _out: Out<'_>) -> RResult<()> {
    crate::row!("mkjunction", true).check_arity(cx, call, args)?;
    Err(crate::util::not_yet(cx, Some(call), "'mkjunction'"))
}
