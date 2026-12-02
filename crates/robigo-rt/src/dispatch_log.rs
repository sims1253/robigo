//! `ROBIGO_DISPATCH_LOG=FILE`, a measuring switch: every S3 dispatch made
//! while a closure of the compiler's namespace (cmp.R) is on the context
//! stack, one line each, appended to FILE, tab-separated:
//!
//! - the kind: `UseMethod`, `internal` (an internal generic's
//!   DispatchOrEval), `group` (DispatchGroup), `NextMethod`, `bind`
//!   (`c`/`cbind`/`rbind`'s own dispatch);
//! - the generic (`group`: `generic|group`, `NextMethod`: `generic|base`);
//! - the class vector tried, `,`-joined, `NA` for an `NA_character_`
//!   entry (GNU R's method name for it, objects.c:498); usemethod tries
//!   `default` after it;
//! - `explicit` (the object has a class attribute) or `implicit` (the
//!   class is the object's implicit class: `call`, `if`, `name`,
//!   `character`, `integer,numeric`, ...);
//! - `cmp` when cmp.R made the dispatch, `user` when other code did (a
//!   method, a condition handler cmp.R's call reached, a promise's code
//!   cmp.R forced): by the environment the dispatch was called from, its
//!   top environment the compiler's namespace (cmp.R's) or another but
//!   base's (other code's); from base's (`lapply`, `union`, `warning`),
//!   by the innermost closure on the stack that is not base's;
//! - the innermost cmp.R function on the stack.
//!
//! The rt-ci step that compiles every closure of base and the compiler
//! with cmp.R checks the lines against `tests/rt/cmp-dispatch.txt`, the
//! table of the method names cmp.R's dispatches may look up, which the
//! JIT's routing watches ([`crate::purity`]). Off (the variable unset), a
//! dispatch pays one load of a cached flag.
#![allow(unsafe_code)]

use robigo_heap::Sexp;
use robigo_heap::types::*;
use robigo_rtcore::{Char, Cx, Ref};
use std::io::Write as _;
use std::sync::OnceLock;

fn file() -> Option<&'static std::path::Path> {
    static F: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    F.get_or_init(|| std::env::var_os("ROBIGO_DISPATCH_LOG").filter(|v| !v.is_empty()).map(Into::into)).as_deref()
}

/// Whether the log is on.
#[inline(always)]
pub fn enabled() -> bool {
    file().is_some()
}

/// Note a dispatch of `generic` (`kind`) on the classes `klass` (a
/// character vector; `explicit`: from a class attribute), called from
/// `callrho`, when cmp.R is on the stack.
#[cold]
pub fn note(cx: &Cx, kind: &str, generic: &[u8], klass: Ref<'_>, explicit: bool, callrho: Ref<'_>) {
    let Some(path) = file() else { return };
    let Some((caller, who)) = cmp_frame(cx, callrho) else { return };
    let mut classes = Vec::new();
    if klass.sexptype() == STRSXP
        && let Some(v) = klass.as_vector::<Char<'_>>()
    {
        for i in 0..v.len() {
            let c = v.get(i);
            // R: objects.c:498 (NA_STRING's method name, "NA")
            classes.push(if c == cx.na_string() {
                "NA".to_owned()
            } else {
                String::from_utf8_lossy(c.bytes()).into_owned()
            });
        }
    }
    let line = format!(
        "{kind}\t{}\t{}\t{}\t{caller}\t{who}\n",
        String::from_utf8_lossy(generic),
        classes.join(","),
        if explicit { "explicit" } else { "implicit" }
    );
    let w = std::fs::OpenOptions::new().create(true).append(true).open(path);
    if let Err(e) = w.and_then(|mut f| f.write_all(line.as_bytes())) {
        panic!("robigo: ROBIGO_DISPATCH_LOG {}: {e}", path.display());
    }
}

/// `("cmp" | "user", f)` with `f` the innermost closure of the compiler's
/// namespace on the context stack (by its call's function name): "cmp"
/// when `callrho`'s top environment is the compiler's namespace, or base's
/// and no closure but base's is above `f`; None when cmp.R is not on the
/// stack.
fn cmp_frame(cx: &Cx, callrho: Ref<'_>) -> Option<(&'static str, String)> {
    // SAFETY: the registry, a live environment; a read allocates nothing.
    let ns = unsafe { crate::cenv::binding_value(cx, cx.namespace_registry().sexp(), b"compiler") }.ok()??;
    let (base, base_ns) = (cx.base_env().sexp(), cx.base_namespace().sexp());
    let top = if callrho.sexptype() == ENVSXP { crate::dispatch::topenv(cx, None, callrho).sexp() } else { base };
    let mut caller = (top != ns && top != base && top != base_ns).then_some("user");
    if top == ns {
        caller = Some("cmp");
    }
    let mut c = Some(cx.global_context());
    while let Some(r) = c {
        let f = r.callfun();
        if f.sexptype() == CLOSXP {
            // SAFETY: a record's live function; CLOENV of a closure.
            let env = unsafe { Ref::from_sexp(f.sexp().tag(), cx) };
            let top = crate::dispatch::topenv(cx, None, env).sexp();
            if top == ns {
                return Some((caller.unwrap_or("cmp"), head_name(cx, r.call())));
            }
            if caller.is_none() && top != base && top != base_ns {
                caller = Some("user");
            }
        }
        c = r.next();
    }
    None
}

fn head_name(cx: &Cx, call: Ref<'_>) -> String {
    // SAFETY: a record's live call; CAR of a call cell.
    let head: Sexp = unsafe { if call.sexptype() == LANGSXP { call.sexp().car() } else { call.sexp() } };
    // SAFETY: a live object.
    let head = unsafe { Ref::from_sexp(head, cx) };
    match head.as_sym() {
        Some(s) => String::from_utf8_lossy(s.name(cx).bytes()).into_owned(),
        None => crate::deparse::deparse1line(cx, head, false, 0)
            .map(|d| String::from_utf8_lossy(&d).into_owned())
            .unwrap_or_else(|_| "?".to_owned()),
    }
}
