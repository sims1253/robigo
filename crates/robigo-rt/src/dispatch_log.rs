//! `ROBIGO_DISPATCH_LOG=FILE`, a measuring switch: every S3 dispatch made
//! while a closure of the compiler's namespace (cmp.R) is on the context
//! stack, one line each, appended to FILE, tab-separated:
//!
//! - the kind ([`SearchKind`]): `UseMethod`, `internal` (an internal
//!   generic's DispatchOrEval, `c`'s DispatchAnyOrEval among them),
//!   `group` (DispatchGroup), `NextMethod`, `bind` (`cbind`/`rbind`'s own
//!   dispatch);
//! - the generic (`group`: `generic|group`, `NextMethod`: `generic|base`,
//!   the two names its search looks up class by class);
//! - the object's classes, `,`-joined, `NA` for an `NA_character_` entry
//!   (GNU R's method name for it, objects.c:498), each escaped (`escape`:
//!   `%XX` for `%`, `,`, `;`, tab and newline, `%` for the empty name):
//!   the classes the search
//!   tries, but for `NextMethod`, whose search starts after the current
//!   method's class, `skipped;tried`: `.Class`'s classes up to the current
//!   method's, a `;`, then the ones tried (no `;` when the current method's
//!   class is not found: all are tried). Usemethod and NextMethod try
//!   `default` after them;
//! - `explicit` (the object has a class attribute) or `implicit` (the
//!   class is the object's implicit class: `call`, `if`, `name`,
//!   `character`, `integer,numeric`, ...). A `group` line is always
//!   `explicit` (DispatchGroup searches class attributes only), and so is
//!   a `NextMethod` line. Its classes are `.Class`'s, which the dispatch
//!   that called the method set (that dispatch's own line has the object's
//!   provenance), or when `.Class` is unbound the first argument's class
//!   attribute (explicit). NextMethod has no object at hand (GNU R's
//!   GetObject forces the first argument, which a measuring switch must
//!   not do, and `UseMethod(generic, object)` dispatches on another). A
//!   `cmp` NextMethod line comes from a closure whose top environment is
//!   base's (cmp.R calls no NextMethod; `cmp_frame`), and every such
//!   closure that calls NextMethod is a method of an explicit class;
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
    robigo_heap::once_excluding_fork(&F, || {
        robigo_inputs::var_os("ROBIGO_DISPATCH_LOG").filter(|v| !v.is_empty()).map(Into::into)
    })
    .as_deref()
}

/// Whether the log is on.
#[inline(always)]
pub fn enabled() -> bool {
    file().is_some()
}

/// The search a log line comes from: its first field, which
/// scripts/rt-cmp-dispatch.py's `KINDS` lists and its keys() switches on
/// (which searches try `default`, which look up two names).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SearchKind {
    /// usemethod, from `UseMethod`
    UseMethod,
    /// usemethod, from an internal generic's DispatchOrEval
    Internal,
    /// DispatchGroup's findmethod
    Group,
    /// do_nextmethod
    NextMethod,
    /// `cbind`/`rbind`'s own dispatch (bind.c)
    Bind,
}

impl SearchKind {
    /// Every kind, in the order of rt-cmp-dispatch.py's `KINDS`.
    pub const ALL: [SearchKind; 5] =
        [SearchKind::UseMethod, SearchKind::Internal, SearchKind::Group, SearchKind::NextMethod, SearchKind::Bind];

    /// The kind's spelling in the log.
    pub fn as_str(self) -> &'static str {
        match self {
            SearchKind::UseMethod => "UseMethod",
            SearchKind::Internal => "internal",
            SearchKind::Group => "group",
            SearchKind::NextMethod => "NextMethod",
            SearchKind::Bind => "bind",
        }
    }
}

/// Note a dispatch of `generic` (`kind`) on the classes `klass` (a
/// character vector; `explicit`: from a class attribute), its search
/// trying `klass[from..]` (`from` > 0: the class field's `skipped;tried`),
/// called from `callrho`, when cmp.R is on the stack.
#[cold]
pub fn note(cx: &Cx, kind: SearchKind, generic: &[u8], klass: Ref<'_>, from: usize, explicit: bool, callrho: Ref<'_>) {
    let Some(path) = file() else { return };
    let Some((caller, who)) = cmp_frame(cx, callrho) else { return };
    let kind = kind.as_str();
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
                escape(&String::from_utf8_lossy(c.bytes()))
            });
        }
    }
    let line = format!(
        "{kind}\t{}\t{}\t{}\t{caller}\t{who}\n",
        String::from_utf8_lossy(generic),
        if from > 0 {
            format!("{};{}", classes[..from.min(classes.len())].join(","), classes[from.min(classes.len())..].join(","))
        } else {
            classes.join(",")
        },
        if explicit { "explicit" } else { "implicit" }
    );
    let w = robigo_inputs::open_with(std::fs::OpenOptions::new().create(true).append(true), path, false);
    if let Err(e) = w.and_then(|mut f| f.write_all(line.as_bytes())) {
        panic!("robigo: ROBIGO_DISPATCH_LOG {}: {e}", path.display());
    }
}

/// A class name as the log writes it: `%`, the separators `,` and `;`, a
/// tab, a newline and a carriage return as `%XX` (their byte in hex), and
/// the empty name as a bare `%`, so a field splits back into the classes it
/// was made of (rt-cmp-dispatch.py's `unescape`).
fn escape(c: &str) -> String {
    if c.is_empty() {
        return "%".to_owned();
    }
    let mut out = String::with_capacity(c.len());
    for ch in c.chars() {
        match ch {
            '%' | ',' | ';' | '\t' | '\n' | '\r' => out.push_str(&format!("%{:02X}", ch as u32)),
            _ => out.push(ch),
        }
    }
    out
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

#[cfg(test)]
mod tests {
    use super::SearchKind;

    /// A class name the log writes splits back into itself: the
    /// separators and the empty name are escaped.
    #[test]
    fn a_class_name_is_escaped_to_one_field() {
        assert_eq!(super::escape("srcref"), "srcref");
        assert_eq!(super::escape(""), "%");
        assert_eq!(super::escape("a,b;c%d\te\nf\rg"), "a%2Cb%3Bc%25d%09e%0Af%0Dg");
        assert_eq!(super::escape("é"), "é");
    }

    /// The kinds the log writes are the ones the checker reads: its
    /// `KINDS` line lists [`SearchKind::ALL`]'s spellings, in order.
    #[test]
    fn the_checker_reads_every_kind_the_log_writes() {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/rt-cmp-dispatch.py");
        let src = robigo_inputs::read_to_string(script).unwrap();
        let spelled: Vec<String> = SearchKind::ALL.iter().map(|k| format!("{:?}", k.as_str())).collect();
        let line = format!("KINDS = ({})", spelled.join(", "));
        assert!(src.lines().any(|l| l == line), "{script} has no line `{line}`");
    }
}
