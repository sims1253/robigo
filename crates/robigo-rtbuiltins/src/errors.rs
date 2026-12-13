//! errors.c's `.Internal(gettext(domain, string, trim))`,
//! `.Internal(ngettext(n, msg1, msg2, domain))` and
//! `.Internal(bindtextdomain(domain, dirname))`.
//!
//! Each isolate keeps its own domain-to-directory bindings and parsed `.mo`
//! catalog cache ([`TextDomains`]), looked up through [`gettext_hook`] using
//! the isolate's `LC_MESSAGES` and the `LANGUAGE` environment variable.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Arc;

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
        _ => Err(cx.error("invalid 'domain' value")),
    }
}

/// `.Internal(gettext(domain, string, trim))`.
// R: errors.c:do_gettext
pub fn do_gettext(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let nargs = args.len();
    if !(2..=3).contains(&nargs) {
        return Err(cx.error_call(Some(call), "either 2 or 3 arguments are required"));
    }
    let string = args.root(1);
    let s = string.bind(cx);
    let n = crate::coerce::xlength(s);
    if s.sexptype() == NILSXP || n == 0 {
        out.set(cx, s);
        return Ok(());
    }
    if s.sexptype() != STRSXP {
        return Err(cx.error("invalid 'string' value"));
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
        return Err(cx.error("invalid 'n' argument"));
    }
    let one = |x: Ref<'_>| x.sexptype() == STRSXP && x.len() == Some(1);
    if !one(args.get(cx, 1)) {
        return Err(cx.error("'msg1' must be a character string"));
    }
    if !one(args.get(cx, 2)) {
        return Err(cx.error("'msg2' must be a character string"));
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

/// The isolate's message domains, bound directories, and parsed `.mo` catalog
/// cache: GNU R's libintl domain table kept strictly per isolate.
pub struct TextDomains {
    bound: RefCell<Vec<(Vec<u8>, Vec<u8>)>>,
    /// `None`: the C library answered NULL (`do_bindtextdomain`'s NULL).
    default: Option<Vec<u8>>,
    /// `(dir, lang, domain) -> Option<Arc<MoCatalog>>` (caches misses too until
    /// `bindtextdomain(NULL, NULL)` or a rebind clears the cache).
    cache: RefCell<HashMap<CacheKey, Option<Arc<MoCatalog>>>>,
}

impl TextDomains {
    fn dir_for(&self, domain: &[u8]) -> Option<Vec<u8>> {
        self.bound
            .borrow()
            .iter()
            .find(|(k, _)| k.as_slice() == domain)
            .map_or_else(|| self.default.clone(), |(_, v)| Some(v.clone()))
    }

    fn load_catalog(&self, dir: &[u8], lang: &str, domain: &[u8]) -> Option<Arc<MoCatalog>> {
        let key = (dir.to_vec(), lang.to_string(), domain.to_vec());
        if let Some(hit) = self.cache.borrow().get(&key) {
            return hit.clone();
        }
        let mut path = PathBuf::from(OsStr::from_bytes(dir));
        path.push(lang);
        path.push("LC_MESSAGES");
        let mut file = domain.to_vec();
        file.extend_from_slice(b".mo");
        path.push(OsStr::from_bytes(&file));
        let loaded = std::fs::read(&path).ok().and_then(MoCatalog::parse).map(Arc::new);
        self.cache.borrow_mut().insert(key, loaded.clone());
        loaded
    }
}

/// Hook installed into `Hooks::gettext`: look up `msg1` (or plural `(msg1,
/// msg2, n)`) in `domain` using the isolate's `LC_MESSAGES`, `LANGUAGE`, and
/// bound `.mo` catalogs.
pub fn gettext_hook(cx: &Cx, domain: &[u8], msg1: &[u8], plural: Option<(&[u8], u64)>) -> Option<Vec<u8>> {
    if domain.is_empty() || msg1.is_empty() {
        return None;
    }
    let domains = cx.ext::<TextDomains>()?;
    let dir = domains.dir_for(domain)?;
    if dir.is_empty() {
        return None;
    }
    let lc_messages = cx.locale_name(robigo_rtcore::clib::category::LC_MESSAGES);
    let language = robigo_rtcore::clib::with_env_shared(|| std::env::var_os("LANGUAGE").map(|v| v.as_bytes().to_vec()));
    let candidates = locale_candidates(&lc_messages, language.as_deref());
    for lang in candidates {
        let Some(cat) = domains.load_catalog(&dir, &lang, domain) else {
            continue;
        };
        let found = match plural {
            None => cat.lookup(msg1),
            Some((msg2, n)) => cat.lookup_plural(msg1, msg2, n),
        };
        if let Some(tr) = found {
            if !cx.locale().utf8 && !tr.is_ascii() {
                let s = String::from_utf8_lossy(tr);
                return Some(s.chars().map(|ch| if ch.is_ascii() { ch as u8 } else { b'?' }).collect());
            }
            return Some(tr.to_vec());
        }
    }
    None
}

/// `BindDomain(R_Home)` at start-up: "R" and "R-base" bound to
/// `R_TRANSLATIONS`, or `R_HOME/library/translations` (no binding without
/// an R home). An empty `R_TRANSLATIONS` is GNU R's fatal error
/// (`Rasprintf_malloc` of "" fails): its message, for `R_Suicide`.
// R: main.c:BindDomain
pub fn bind_domain(cx: &mut Cx) -> Result<(), &'static str> {
    let localedir = match std::env::var_os("R_TRANSLATIONS") {
        Some(p) if p.is_empty() => return Err("allocation failure in BindDomain"),
        Some(p) => Some(p.as_bytes().to_vec()),
        None => std::env::var_os("R_HOME").map(|h| {
            let mut v = h.as_bytes().to_vec();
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
        default: robigo_rtcore::clib::default_textdomain_dir(),
        cache: RefCell::new(HashMap::new()),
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
        }
        return cx.build(out, |cx| Ok(cx.logical_value(1)));
    }
    if d.sexptype() != STRSXP || d.len() != Some(1) {
        return Err(cx.error("invalid 'domain' value"));
    }
    if p.sexptype() != NILSXP && (p.sexptype() != STRSXP || p.len() != Some(1)) {
        return Err(cx.error("invalid 'dirname' value"));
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
    let res = {
        let Some(t) = cx.ext::<TextDomains>() else {
            return Err(crate::util::not_yet(cx, Some(call), "bindtextdomain() before the start-up's BindDomain"));
        };
        let mut b = t.bound.borrow_mut();
        match dirname {
            Some(dir) => {
                t.cache.borrow_mut().retain(|(_, _, dom), _| dom != &domain);
                match b.iter_mut().find(|(k, _)| *k == domain) {
                    Some(e) => e.1 = dir.clone(),
                    None => b.push((domain, dir.clone())),
                }
                Some(dir)
            }
            None => b.iter().find(|(k, _)| *k == domain).map_or_else(|| t.default.clone(), |(_, v)| Some(v.clone())),
        }
    };
    // (the C call's NULL is R_NilValue)
    let Some(res) = res else {
        out.set(cx, cx.nil());
        return Ok(());
    };
    cx.build(out, |cx| cx.mk_string(&res, Encoding::Native))
}
