//! errors.c's `.Internal(gettext(domain, string, trim))`,
//! `.Internal(ngettext(n, msg1, msg2, domain))` and
//! `.Internal(bindtextdomain(domain, dirname))`.
//!
//! Each isolate keeps its own domain-to-directory bindings and parsed `.mo`
//! catalog cache ([`TextDomains`]), looked up through [`gettext_hook`] using
//! the isolate's `LC_MESSAGES` and the `LANGUAGE` environment variable.

use robigo_rtcore::clib::{os_bytes, os_from_bytes, path_from_bytes};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use robigo_rtcore::clib::{Iconv, IconvStop};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, BindingValue, Char, Cx, Encoding, Lookup, Out, RResult, RSym, Ref, Root, View, ctxt};
use robigo_text::gettext::{MoCatalog, locale_candidates};

/// `R_NamespaceEnvSpec(rho)`'s first element (`spec[0]`): `"base"` for the
/// base namespace, or `rho$.__NAMESPACE__.$spec[1]` for any package namespace.
// R: envir.c:R_IsNamespaceEnv, R_NamespaceEnvSpec
fn namespace_domain_name(cx: &Cx, rho: Ref<'_>) -> Option<Vec<u8>> {
    if rho == cx.base_namespace() {
        return Some(b"base".to_vec());
    }
    let View::Env(e) = rho.view() else { return None };
    let info = match cx.frame_binding(e, cx.sym(RSym::NamespaceEnv)) {
        Lookup::Bound(b) => match b.get(cx) {
            BindingValue::Value(v) => v,
            _ => return None,
        },
        _ => return None,
    };
    let View::Env(info_env) = info.view() else { return None };
    let spec_sym = cx.find_symbol(b"spec")?;
    let spec = match cx.frame_binding(info_env, spec_sym) {
        Lookup::Bound(b) => match b.get(cx) {
            BindingValue::Value(v) => v,
            _ => return None,
        },
        _ => return None,
    };
    let sv = spec.as_vector::<Char<'_>>()?;
    if sv.is_empty() {
        return None;
    }
    let b = crate::text::to_native(crate::coerce::text(sv.get(0)), cx.locale()).ok()?;
    (!b.is_empty()).then(|| b.into_owned())
}

/// `determine_domain_gettext(domain, up)`: resolve the message domain (an
/// explicit non-empty string, or `NULL` resolved to `"R-<pkg>"` from the
/// enclosing namespace). Returns `Ok(None)` when no domain applies (`NA`,
/// `""`, or `NULL` outside any namespace).
// R: errors.c:determine_domain_gettext
fn determine_domain_gettext(cx: &mut Cx, domain: Root<'_>, up: bool) -> RResult<Option<Vec<u8>>> {
    let domain = domain.bind(cx);
    match domain.sexptype() {
        NILSXP => {
            let g = cx.global_context();
            let mut rho = cx.empty_env();
            if g.callflag() & ctxt::FUNCTION != 0 {
                rho = g.sysparent();
                if up {
                    // `<symbol>(<symbol>, domain = domain, ...)`
                    let c = g.call();
                    let shaped = (|| {
                        let cell = c.as_cons()?;
                        cell.car().as_sym()?;
                        let a1 = cell.cdr().as_cons()?;
                        if a1.tag().sexptype() != NILSXP {
                            return None;
                        }
                        a1.car().as_sym()?;
                        let a2 = a1.cdr().as_cons()?;
                        let t = a2.tag().as_sym()?;
                        let v = a2.car().as_sym()?;
                        (t.name_bytes() == b"domain" && v.name_bytes() == b"domain").then_some(())
                    })();
                    if shaped.is_some()
                        && let Some(p) = cx.parent_context(g, 1)
                    {
                        rho = p.sysparent();
                    }
                }
            }
            let (glob, empty) = (cx.global_env(), cx.empty_env());
            let mut cnt = 0;
            while rho != empty {
                if rho == glob {
                    break;
                }
                if let Some(pkg) = namespace_domain_name(cx, rho) {
                    let mut dom = Vec::with_capacity(2 + pkg.len());
                    dom.extend_from_slice(b"R-");
                    dom.extend_from_slice(&pkg);
                    return Ok(Some(dom));
                }
                cnt += 1;
                if cnt > 111 {
                    break;
                }
                let next = match rho.view() {
                    View::Env(e) => e.enclos(),
                    _ => break,
                };
                if next == rho {
                    break;
                }
                rho = next;
            }
            Ok(None)
        }
        STRSXP => {
            let Some(v) = domain.as_vector::<Char<'_>>() else { return Ok(None) };
            if v.is_empty() {
                return Ok(None);
            }
            let loc = cx.locale();
            let Ok(b) = crate::text::to_native(crate::coerce::text(v.get(0)), loc) else {
                return Err(cx.error("translating strings with \"bytes\" encoding is not allowed"));
            };
            Ok((!b.is_empty()).then(|| b.into_owned()))
        }
        LGLSXP if domain.len() == Some(1) && crate::util::as_logical(cx, domain) == i32::MIN => Ok(None),
        _ => {
            let msg = cx.tr_r_fmt("invalid '%s' value", &[b"domain"]);
            Err(cx.error_bytes(&msg))
        }
    }
}

/// `.Internal(gettext(domain, string, trim))`.
// R: errors.c:do_gettext
pub fn do_gettext(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let nargs = args.len();
    if !(2..=3).contains(&nargs) {
        return Err(cx.error_call_bytes(Some(call), b"either 2 or 3 arguments are required"));
    }
    let string = args.root(1);
    let s = string.bind(cx);
    let n = crate::coerce::xlength(s);
    if s.sexptype() == NILSXP || n == 0 {
        out.set(cx, s);
        return Ok(());
    }
    if s.sexptype() != STRSXP {
        let msg = cx.tr_r_fmt("invalid '%s' value", &[b"string"]);
        return Err(cx.error_bytes(&msg));
    }
    let Some(domain) = determine_domain_gettext(cx, args.root(0), true)? else {
        out.set(cx, string.bind(cx));
        return Ok(());
    };
    let trim = if nargs == 2 { true } else { crate::util::as_bool2(cx, call, args.root(2))? };
    let loc = cx.locale();
    let translated: Vec<Vec<u8>> = {
        let mut items = Vec::with_capacity(n);
        for i in 0..n {
            let native = {
                let c = string.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
                match crate::text::to_native(crate::coerce::text(c), loc) {
                    Ok(b) => b.into_owned(),
                    Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
                }
            };
            if trim {
                let head_len = native.iter().take_while(|&&b| matches!(b, b' ' | b'\t' | b'\n')).count();
                let body = &native[head_len..];
                let tail_len = body.iter().rev().take_while(|&&b| matches!(b, b' ' | b'\t' | b'\n')).count();
                let core = &body[..body.len() - tail_len];
                if core.is_empty() {
                    items.push(native);
                } else {
                    let tr = cx.dgettext(&domain, core);
                    if head_len > 0 || tail_len > 0 {
                        let mut buf = Vec::with_capacity(head_len + tr.len() + tail_len);
                        buf.extend_from_slice(&native[..head_len]);
                        buf.extend_from_slice(&tr);
                        buf.extend_from_slice(&body[body.len() - tail_len..]);
                        items.push(buf);
                    } else {
                        items.push(tr.into_owned());
                    }
                }
            } else if native.is_empty() {
                items.push(native);
            } else {
                items.push(cx.dgettext(&domain, &native).into_owned());
            }
        }
        items
    };
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(n)?;
        for (i, b) in translated.iter().enumerate() {
            ans.set(i, cx.mk_char(b, Encoding::Native)?);
        }
        Ok(ans.finish().into())
    })
}

/// `.Internal(ngettext(n, msg1, msg2, domain))`.
// R: errors.c:do_ngettext
pub fn do_ngettext(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    // asInteger(CAR(args)) before checkArity: CAR of no arguments is NULL,
    // whose asInteger is NA
    let n = if !args.is_empty() { crate::coerce::vector::as_integer_warn(cx, args.root(0))? } else { i32::MIN };
    crate::row!("ngettext", true).check_arity(cx, call, args)?;
    if n == i32::MIN || n < 0 {
        let msg = cx.tr_r_fmt("invalid '%s' argument", &[b"n"]);
        return Err(cx.error_bytes(&msg));
    }
    let one = |x: Ref<'_>| x.sexptype() == STRSXP && x.len() == Some(1);
    if !one(args.get(cx, 1)) {
        let msg = cx.tr_r_fmt("'%s' must be a character string", &[b"msg1"]);
        return Err(cx.error_bytes(&msg));
    }
    if !one(args.get(cx, 2)) {
        let msg = cx.tr_r_fmt("'%s' must be a character string", &[b"msg2"]);
        return Err(cx.error_bytes(&msg));
    }
    let pick = if n == 1 { args.root(1) } else { args.root(2) };
    if let Some(domain) = determine_domain_gettext(cx, args.root(3), false)?
        && !args.get(cx, 1).as_vector::<Char<'_>>().unwrap().get(0).bytes().is_empty()
    {
        let loc = cx.locale();
        let m1 = {
            let c = args.get(cx, 1).as_vector::<Char<'_>>().unwrap().get(0);
            match crate::text::to_native(crate::coerce::text(c), loc) {
                Ok(b) => b.into_owned(),
                Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
            }
        };
        let m2 = {
            let c = args.get(cx, 2).as_vector::<Char<'_>>().unwrap().get(0);
            match crate::text::to_native(crate::coerce::text(c), loc) {
                Ok(b) => b.into_owned(),
                Err(_) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
            }
        };
        let tr = cx.dngettext(&domain, &m1, &m2, n as u64).into_owned();
        return cx.build(out, |cx| cx.mk_string(&tr, Encoding::Native));
    }
    out.set(cx, pick.bind(cx));
    Ok(())
}

type CacheKey = (Vec<u8>, String, Vec<u8>);
/// `(domain, lc_messages, utf8, msgid)` — mirrors glibc `dcigettext.c`'s
/// `known_translation_t` tree, flushed by `bindtextdomain`/`textdomain`/
/// `bind_textdomain_codeset`.
type KnownKey = (Vec<u8>, Vec<u8>, bool, Vec<u8>);

/// The isolate's message domains, bound directories, and parsed `.mo` catalog
/// cache: GNU R's libintl domain table kept strictly per isolate.
#[derive(robigo_rtcore::Persist)]
#[persist(crate = "robigo_rtcore")]
pub struct TextDomains {
    bound: RefCell<Vec<(Vec<u8>, Vec<u8>)>>,
    /// Per-domain output codeset overrides from `bind_textdomain_codeset()`.
    codesets: RefCell<Vec<(Vec<u8>, Vec<u8>)>>,
    /// `None`: the C library answered NULL (`do_bindtextdomain`'s NULL).
    default: Option<Vec<u8>>,
    /// Current default domain for `gettext()`/`ngettext()`/`textdomain()`.
    current_domain: RefCell<Vec<u8>>,
    /// `(resolved_dir, lang, domain) -> Option<Arc<MoCatalog>>` (caches misses
    /// too until `bindtextdomain(NULL, NULL)` or a rebind clears the cache).
    #[persist(rebuild = "Default::default()")]
    cache: RefCell<HashMap<CacheKey, Option<Arc<MoCatalog>>>>,
    /// Successful translation cache `(domain, lc_messages, utf8, msgid) -> (cat, converted_full_entry)`.
    #[persist(rebuild = "Default::default()")]
    known: RefCell<HashMap<KnownKey, (Arc<MoCatalog>, Vec<u8>)>>,
    /// `Cx::locale_generation()` when `known` was last populated/flushed.
    #[persist(rebuild = "Cell::new(0)")]
    known_locale_gen: Cell<u64>,
}
robigo_rtcore::impl_persist_ext!(TextDomains, "rtbuiltins::TextDomains");

pub(crate) fn restore_after_load(
    cx: &mut Cx,
    restored: &mut robigo_rtcore::RestoredExts,
) -> Result<(), robigo_rtcore::PersistError> {
    if let Some(td) = restored.take_tagged::<TextDomains>()? {
        cx.set_ext(td);
    }
    Ok(())
}

impl TextDomains {
    fn dir_for(&self, domain: &[u8]) -> Option<Vec<u8>> {
        self.bound
            .borrow()
            .iter()
            .find(|(k, _)| k.as_slice() == domain)
            .map_or_else(|| self.default.clone(), |(_, v)| Some(v.clone()))
    }

    fn codeset_for(&self, domain: &[u8]) -> Option<Vec<u8>> {
        self.codesets.borrow().iter().find(|(k, _)| k.as_slice() == domain).map(|(_, v)| v.clone())
    }

    fn load_catalog(&self, dir: &[u8], lang: &str, domain: &[u8]) -> Option<Arc<MoCatalog>> {
        // Resolve relative (including empty "") bindings against CWD (matching
        // glibc `dcigettext.c` lines 647-679).
        let base_path = path_from_bytes(dir);
        let resolved_dir: Vec<u8> = if base_path.is_absolute() {
            dir.to_vec()
        } else if let Ok(cwd) = robigo_inputs::current_dir() {
            let mut p = cwd;
            if !dir.is_empty() {
                p.push(base_path.as_ref());
            }
            os_bytes(p.as_os_str()).to_vec()
        } else {
            dir.to_vec()
        };
        let key = (resolved_dir.clone(), lang.to_string(), domain.to_vec());
        if let Some(hit) = self.cache.borrow().get(&key) {
            return hit.clone();
        }
        let mut path = path_from_bytes(&resolved_dir).into_owned();
        path.push(lang);
        path.push("LC_MESSAGES");
        let mut file = domain.to_vec();
        file.extend_from_slice(b".mo");
        path.push(&*os_from_bytes(&file));
        let loaded = robigo_inputs::read(&path).ok().and_then(MoCatalog::parse).map(Arc::new);
        self.cache.borrow_mut().insert(key, loaded.clone());
        loaded
    }
}

/// Normalize a charset name to lowercase ASCII alphanumerics for identity checks.
fn norm_charset(s: &str) -> String {
    s.bytes().filter(|b| b.is_ascii_alphanumeric()).map(|b| (b as char).to_ascii_lowercase()).collect()
}

/// Convert a complete NUL-separated catalog entry from its declared `charset=`
/// to `output_codeset` (from `bind_textdomain_codeset`) or the session's native
/// encoding (`UTF-8//TRANSLIT` or `ANSI_X3.4-1968//TRANSLIT`), matching glibc
/// `dcigettext.c:_nl_find_msg`. Returns `None` when conversion fails so the
/// entire entry is rejected and the caller falls back.
// R: src/extra/intl/dcigettext.c:_nl_find_msg
fn convert_translation(
    tr: &[u8],
    cat_charset: Option<&str>,
    output_codeset: Option<&[u8]>,
    utf8: bool,
) -> Option<Vec<u8>> {
    let Some(from) = cat_charset else {
        return Some(tr.to_vec());
    };
    let norm = norm_charset(from);
    let to_buf: Vec<u8>;
    let to: &[u8] = if let Some(cs) = output_codeset.filter(|c| !c.is_empty()) {
        let cs_str = String::from_utf8_lossy(cs);
        if norm == norm_charset(&cs_str) {
            return Some(tr.to_vec());
        }
        if cs.contains(&b'/') {
            cs
        } else {
            to_buf = [cs, b"//TRANSLIT"].concat();
            &to_buf
        }
    } else {
        if utf8 && norm == "utf8" {
            return Some(tr.to_vec());
        }
        if !utf8 && matches!(norm.as_str(), "ansix341968" | "ascii" | "usascii") {
            return Some(tr.to_vec());
        }
        if utf8 { b"UTF-8//TRANSLIT".as_slice() } else { b"ANSI_X3.4-1968//TRANSLIT".as_slice() }
    };
    let mut cd = Iconv::open(to, from.as_bytes(), utf8).ok()?;
    let mut out = Vec::with_capacity(tr.len().saturating_mul(2).max(32));
    let mut scratch = [0u8; 256];
    let mut pos = 0;
    while pos < tr.len() {
        let (read, written, stop) = cd.iconv(Some(&tr[pos..]), &mut scratch);
        out.extend_from_slice(&scratch[..written]);
        pos += read;
        match stop {
            None => break,
            Some(IconvStop::TooBig) => continue,
            Some(IconvStop::Illegal | IconvStop::Incomplete) => return None,
        }
    }
    loop {
        let (_, written, stop) = cd.iconv(None, &mut scratch);
        out.extend_from_slice(&scratch[..written]);
        match stop {
            None => break,
            Some(IconvStop::TooBig) => continue,
            Some(IconvStop::Illegal | IconvStop::Incomplete) => return None,
        }
    }
    Some(out)
}

/// Read or update the isolate's current `textdomain()` (for native C packages).
pub fn native_textdomain(cx: &Cx, domain: Option<&[u8]>) -> Option<Vec<u8>> {
    let domains = cx.ext::<TextDomains>()?;
    if let Some(d) = domain {
        let new_dom = if d.is_empty() { b"messages".to_vec() } else { d.to_vec() };
        *domains.current_domain.borrow_mut() = new_dom.clone();
        domains.cache.borrow_mut().clear();
        domains.known.borrow_mut().clear();
        Some(new_dom)
    } else {
        Some(domains.current_domain.borrow().clone())
    }
}

/// Read or update a domain directory in the isolate's `TextDomains` (for native
/// C `bindtextdomain()` and R's `.Internal(bindtextdomain())`).
///
/// Mirrors glibc `bindtextdom.c:set_binding_values`: rebinding a domain to its
/// existing directory is a no-op (preserving cached translations); adding a new
/// binding or changing an existing one invalidates the global translation cache
/// (`++_nl_msg_cat_cntr`).
pub fn native_bindtextdomain(cx: &Cx, domain: &[u8], dirname: Option<&[u8]>) -> Option<Vec<u8>> {
    if domain.is_empty() {
        return None;
    }
    let domains = cx.ext::<TextDomains>()?;
    let mut b = domains.bound.borrow_mut();
    match dirname {
        Some(dir) => {
            let changed = match b.iter_mut().find(|(k, _)| k.as_slice() == domain) {
                Some(e) if e.1.as_slice() == dir => false,
                Some(e) => {
                    e.1 = dir.to_vec();
                    true
                }
                None => {
                    b.push((domain.to_vec(), dir.to_vec()));
                    true
                }
            };
            if changed {
                domains.cache.borrow_mut().clear();
                domains.known.borrow_mut().clear();
            }
            Some(dir.to_vec())
        }
        None => b
            .iter()
            .find(|(k, _)| k.as_slice() == domain)
            .map_or_else(|| domains.default.clone(), |(_, v)| Some(v.clone())),
    }
}

/// Read or update a domain's output codeset in the isolate's `TextDomains`
/// (for native C `bind_textdomain_codeset()`).
///
/// Mirrors glibc `bindtextdom.c`: only invalidates the global translation cache
/// when a binding is added or its codeset actually changes.
pub fn native_bind_textdomain_codeset(cx: &Cx, domain: &[u8], codeset: Option<&[u8]>) -> Option<Vec<u8>> {
    if domain.is_empty() {
        return None;
    }
    let domains = cx.ext::<TextDomains>()?;
    let mut cs = domains.codesets.borrow_mut();
    match codeset {
        Some(val) => {
            let changed = match cs.iter_mut().find(|(k, _)| k.as_slice() == domain) {
                Some(e) if e.1.as_slice() == val => false,
                Some(e) => {
                    e.1 = val.to_vec();
                    true
                }
                None => {
                    cs.push((domain.to_vec(), val.to_vec()));
                    true
                }
            };
            if changed {
                domains.known.borrow_mut().clear();
            }
            Some(val.to_vec())
        }
        None => cs.iter().find(|(k, _)| k.as_slice() == domain).map(|(_, v)| v.clone()),
    }
}

/// Shared lookup path for both R-level `gettext_hook` (`allow_header = false`)
/// and native C `dcgettext`/`dcngettext` (`allow_header = true`, so
/// `dgettext(domain, "")` returns the catalog header).
fn lookup_translated(
    cx: &Cx,
    domain: &[u8],
    msg1: &[u8],
    plural: Option<(&[u8], u64)>,
    allow_header: bool,
) -> Option<Vec<u8>> {
    if domain.is_empty() || (!allow_header && msg1.is_empty()) {
        return None;
    }
    let domains = cx.ext::<TextDomains>()?;
    let loc_gen = cx.locale_generation();
    if domains.known_locale_gen.get() != loc_gen {
        domains.known.borrow_mut().clear();
        domains.known_locale_gen.set(loc_gen);
    }
    let lc_messages = cx.locale_name(robigo_rtcore::clib::category::LC_MESSAGES);
    if robigo_text::gettext::is_c_locale(&lc_messages) {
        return None;
    }
    let utf8 = cx.locale().utf8;
    let known_key: KnownKey = (domain.to_vec(), lc_messages.clone(), utf8, msg1.to_vec());
    if let Some((cat, converted)) = domains.known.borrow().get(&known_key) {
        let idx = match plural {
            None => 0,
            Some((_, n)) => cat.plural_index(n),
        };
        return Some(MoCatalog::select_form(converted, idx).to_vec());
    }
    let dir = domains.dir_for(domain)?;
    let codeset_override = domains.codeset_for(domain);
    let language = robigo_rtcore::clib::with_env_shared(|| {
        robigo_inputs::var_os("LANGUAGE").map(|v| os_bytes(v.as_os_str()).to_vec())
    });
    let candidates = locale_candidates(&lc_messages, language.as_deref());
    for lang in candidates {
        let Some(cat) = domains.load_catalog(&dir, &lang, domain) else {
            continue;
        };
        let raw = if allow_header { cat.lookup_raw_with_header(msg1) } else { cat.lookup_raw(msg1) };
        if let Some(raw_entry) = raw
            && let Some(converted) = convert_translation(raw_entry, cat.charset(), codeset_override.as_deref(), utf8)
        {
            let idx = match plural {
                None => 0,
                Some((_, n)) => cat.plural_index(n),
            };
            let out = MoCatalog::select_form(&converted, idx).to_vec();
            domains.known.borrow_mut().insert(known_key, (cat, converted));
            return Some(out);
        }
    }
    None
}

/// Native C `dcgettext`/`dcngettext` lookup (preserves empty-msgid header lookup).
pub fn native_dgettext(cx: &Cx, domain: &[u8], msg1: &[u8], plural: Option<(&[u8], u64)>) -> Option<Vec<u8>> {
    lookup_translated(cx, domain, msg1, plural, true)
}

/// Hook installed into `Hooks::gettext`: look up `msg1` (or plural `(msg1,
/// msg2, n)`) in `domain` using the isolate's `LC_MESSAGES`, `LANGUAGE`, and
/// bound `.mo` catalogs.
pub fn gettext_hook(cx: &Cx, domain: &[u8], msg1: &[u8], plural: Option<(&[u8], u64)>) -> Option<Vec<u8>> {
    lookup_translated(cx, domain, msg1, plural, false)
}

/// `BindDomain(R_Home)` at start-up: "R" and "R-base" bound to
/// `R_TRANSLATIONS`, or `R_HOME/library/translations` (no binding without
/// an R home). An empty `R_TRANSLATIONS` is GNU R's fatal error
/// (`Rasprintf_malloc` of "" fails): its message, for `R_Suicide`.
// R: main.c:BindDomain
pub fn bind_domain(cx: &mut Cx) -> Result<(), &'static str> {
    let localedir = match robigo_inputs::var_os("R_TRANSLATIONS") {
        Some(p) if p.is_empty() => return Err("allocation failure in BindDomain"),
        Some(p) => Some(os_bytes(p.as_os_str()).to_vec()),
        None => robigo_inputs::var_os("R_HOME").map(|h| {
            let mut v = os_bytes(h.as_os_str()).to_vec();
            v.extend_from_slice(b"/library/translations");
            v
        }),
    };
    let bound = match localedir {
        Some(d) => vec![(b"R".to_vec(), d.clone()), (b"R-base".to_vec(), d)],
        None => Vec::new(),
    };
    cx.set_ext(TextDomains {
        bound: RefCell::new(bound),
        codesets: RefCell::new(Vec::new()),
        default: robigo_rtcore::clib::default_textdomain_dir(),
        current_domain: RefCell::new(b"messages".to_vec()),
        cache: RefCell::new(HashMap::new()),
        known: RefCell::new(HashMap::new()),
        known_locale_gen: Cell::new(cx.locale_generation()),
    });
    Ok(())
}

/// `.Internal(bindtextdomain(domain, dirname))`: bind `domain`'s messages
/// to `dirname` (with NULL, ask): the directory now bound, NULL if that
/// failed; `bindtextdomain(NULL, NULL)` flushes the catalogue cache (TRUE).
// R: errors.c:do_bindtextdomain (ENABLE_NLS)
pub fn do_bindtextdomain(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("bindtextdomain", true).check_arity(cx, call, args)?;
    let (d, p) = (args.get(cx, 0), args.get(cx, 1));
    if d.sexptype() == NILSXP && p.sexptype() == NILSXP {
        if let Some(t) = cx.ext::<TextDomains>() {
            t.cache.borrow_mut().clear();
            t.known.borrow_mut().clear();
        }
        return cx.build(out, |cx| Ok(cx.logical_value(1)));
    }
    if d.sexptype() != STRSXP || d.len() != Some(1) {
        let msg = cx.tr_r_fmt("invalid '%s' value", &[b"domain"]);
        return Err(cx.error_bytes(&msg));
    }
    if p.sexptype() != NILSXP && (p.sexptype() != STRSXP || p.len() != Some(1)) {
        let msg = cx.tr_r_fmt("invalid '%s' value", &[b"dirname"]);
        return Err(cx.error_bytes(&msg));
    }
    // translateChar of each
    let loc = cx.locale();
    let tr = |x: Ref<'_>| -> Result<Vec<u8>, ()> {
        let c = x.as_vector::<Char<'_>>().unwrap().get(0);
        crate::text::to_native(crate::coerce::text(c), loc).map(|b| b.into_owned()).map_err(|_| ())
    };
    let Ok(domain) = tr(d) else {
        return Err(cx.error("translating strings with \"bytes\" encoding is not allowed"));
    };
    let dirname = if p.sexptype() == NILSXP {
        None
    } else {
        match tr(p) {
            Ok(v) => Some(v),
            Err(()) => return Err(cx.error("translating strings with \"bytes\" encoding is not allowed")),
        }
    };
    // libintl refuses an empty domain name: bindtextdomain returns NULL
    if domain.is_empty() {
        out.set(cx, cx.nil());
        return Ok(());
    }
    if cx.ext::<TextDomains>().is_none() {
        return Err(crate::util::not_yet(cx, Some(call), "bindtextdomain() before the start-up's BindDomain"));
    }
    let res = native_bindtextdomain(cx, &domain, dirname.as_deref());
    // (the C call's NULL is R_NilValue)
    let Some(res) = res else {
        out.set(cx, cx.nil());
        return Ok(());
    };
    cx.build(out, |cx| cx.mk_string(&res, Encoding::Native))
}
