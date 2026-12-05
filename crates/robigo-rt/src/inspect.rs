//! `.Internal(inspect(x, maxdepth, pvec))` (`src/main/inspect.c`).
//!
//! Low-level debugging display of an R object's internal representation,
//! matching GNU R 4.6.2's `inspect.c` formatting (`@<addr> <type> <typename>
//! g<gen>c<cls> [<flags>] ...`).

use robigo_heap::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Lgl, Out, RResult, Ref, Root, View};
use std::fmt::Write as _;

/// `inspect.c:pp(pre)`: indentation using tabs for groups of 8, then spaces.
fn push_indent(buf: &mut String, mut pre: usize) {
    while pre >= 8 {
        buf.push('\t');
        pre -= 8;
    }
    for _ in 0..pre {
        buf.push(' ');
    }
}

/// `inspect.c:typename(v)`.
fn type_name(v: Ref<'_>) -> &'static str {
    let t = v.sexptype();
    if t == OBJSXP && v.is_s4() {
        return "S4SXP";
    }
    robigo_rtbuiltins::util::sexptype2char(t)
}

/// `inspect.c:PrintEnvironment(x)`.
fn format_env(cx: &Cx, v: Ref<'_>, buf: &mut String) {
    let s = v.sexp();
    if s == cx.global_env().sexp() {
        buf.push_str("<R_GlobalEnv>");
    } else if s == cx.base_env().sexp() {
        buf.push_str("<base>");
    } else if s == cx.empty_env().sexp() {
        buf.push_str("<R_EmptyEnv>");
    } else if s == cx.base_namespace().sexp() {
        buf.push_str("<namespace:base>");
    } else if let Some(name) = robigo_rtbuiltins::attrib::get_value(v, b"name")
        && let Some(sv) = name.as_vector::<Char<'_>>()
        && !sv.is_empty()
    {
        let _ = write!(buf, "<{}>", String::from_utf8_lossy(sv.get(0).bytes()));
    } else {
        let _ = write!(buf, "<{:p}>", s.as_ptr());
    }
}

/// Format an `f64` in C `%g` style for `inspect.c` inline vector previews.
fn format_g(x: f64, buf: &mut String) {
    if x.is_nan() {
        if x.to_bits() == robigo_heap::NA_REAL.to_bits() {
            buf.push_str("nan");
        } else {
            buf.push_str("nan");
        }
    } else if x.is_infinite() {
        if x.is_sign_negative() {
            buf.push_str("-inf");
        } else {
            buf.push_str("inf");
        }
    } else if x == 0.0 {
        if x.is_sign_negative() {
            buf.push_str("-0");
        } else {
            buf.push('0');
        }
    } else {
        // Match C printf("%g") (6 significant digits, strip trailing zeros).
        let abs = x.abs();
        if (1e-4..1e6).contains(&abs) {
            let exp = abs.log10().floor() as i32;
            let prec = (5 - exp).max(0) as usize;
            let s = format!("{x:.prec$}");
            if s.contains('.') {
                let trimmed = s.trim_end_matches('0').trim_end_matches('.');
                buf.push_str(trimmed);
            } else {
                buf.push_str(&s);
            }
        } else {
            let s = format!("{x:.5e}");
            if let Some((mant, exp)) = s.split_once('e') {
                let mant = if mant.contains('.') { mant.trim_end_matches('0').trim_end_matches('.') } else { mant };
                let e: i32 = exp.parse().unwrap_or(0);
                let _ = write!(buf, "{mant}e{e:+03}");
            } else {
                buf.push_str(&s);
            }
        }
    }
}

/// `inspect.c:inspect_tree(pre, v, deep, pvec)`.
fn inspect_tree(cx: &Cx, pre: usize, v: Ref<'_>, deep: i32, pvec: usize, buf: &mut String) {
    push_indent(buf, pre);
    let typ = v.sexptype();
    let addr = v.sexp().as_ptr() as usize;
    let _ = write!(buf, "@{addr:x} {typ:02} {} g0c0 [", type_name(v));
    let mut any_flag = false;
    let mut push_flag = |buf: &mut String, flag: &str| {
        if any_flag {
            buf.push(',');
        }
        buf.push_str(flag);
        any_flag = true;
    };
    if v.is_object() {
        push_flag(buf, "OBJ");
    }
    let rc = v.refcnt();
    if rc > 0 {
        push_flag(buf, &format!("REF({rc})"));
    }
    if v.is_s4() {
        push_flag(buf, "S4");
    }
    #[allow(unsafe_code)]
    if typ == ENVSXP {
        // SAFETY: `v` is a live ENVSXP; `gp()` reads its header flags.
        let gp = unsafe { v.sexp().gp() };
        if gp & (1 << 14) != 0 {
            push_flag(buf, "LCK");
        }
    }
    if typ == PROMSXP
        && let View::Promise(p) = v.view()
        && p.value().sexp() != cx.unbound().sexp()
    {
        push_flag(buf, "VAL");
    }
    if v.attrib().is_some_and(|a| a.sexptype() != NILSXP) {
        push_flag(buf, "ATT");
    }
    buf.push_str("] ");

    // R: inspect.c:126 — ALTREP inspection (compact_intseq / compact_realseq)
    #[allow(unsafe_code)]
    if v.is_altrep() {
        // SAFETY: `v` is a live ALTREP object of this isolate.
        if let Some(own_cls) = unsafe { robigo_rtcore::altrep::own::own_class(v.sexp()) } {
            // SAFETY: `v` is a live own compact sequence (`own_class` returned `Some`).
            let (n, n1, inc) = unsafe { robigo_rtcore::altrep::own::compact_info(v.sexp()) };
            let n2 = n1 + (n.saturating_sub(1) as f64) * inc;
            // SAFETY: `v` is a live own ALTREP instance.
            let exp = unsafe { robigo_rtcore::altrep::own::expanded(v.sexp()) };
            let kind = if exp.is_some() { "expanded" } else { "compact" };
            match own_cls {
                robigo_rtcore::altrep::own::OwnClass::CompactIntseq => {
                    let _ = writeln!(buf, " {} : {} ({kind})", n1 as i64, n2 as i64);
                }
                robigo_rtcore::altrep::own::OwnClass::CompactRealseq => {
                    let _ = writeln!(buf, " {n1:.0} : {n2:.0} ({kind})");
                }
            }
        } else {
            let _ = writeln!(buf, "(ALTREP)");
        }
        if let Some(attr) = v.attrib().filter(|a| a.sexptype() != NILSXP) {
            push_indent(buf, pre);
            buf.push_str("ATTRIB:\n");
            inspect_tree(cx, pre + 2, attr, deep, pvec, buf);
        }
        return;
    }

    match typ {
        VECSXP | STRSXP | LGLSXP | INTSXP | RAWSXP | REALSXP | CPLXSXP | EXPRSXP => {
            let len = v.len().unwrap_or(0);
            let tl = if v.is_altrep() { 0 } else { v.truelength() };
            if v.is_growable() {
                let _ = write!(buf, "(len={len}, tl={tl}, gr)");
            } else {
                let _ = write!(buf, "(len={len}, tl={tl})");
            }
        }
        ENVSXP => format_env(cx, v, buf),
        CHARSXP => {
            if let Some(c) = v.as_char() {
                match c.enc() {
                    Encoding::Bytes => buf.push_str("[bytes] "),
                    Encoding::Latin1 => buf.push_str("[latin1] "),
                    Encoding::Utf8 => buf.push_str("[UTF8] "),
                    Encoding::Native => {}
                }
                if c.is_ascii() {
                    buf.push_str("[ASCII] ");
                }
                buf.push_str("[cached] ");
                let _ = write!(buf, "\"{}\"", String::from_utf8_lossy(c.bytes()));
                if c == cx.na_string() {
                    buf.push_str(" [NA]");
                }
            }
        }
        SYMSXP => {
            let s = v.sexp();
            if s == cx.unbound().sexp() {
                buf.push_str("[unbound value]");
            } else if s == cx.missing_arg().sexp() {
                buf.push_str("[missing argument]");
            } else if let Some(sym) = v.as_sym() {
                let _ = write!(buf, "\"{}\"", String::from_utf8_lossy(sym.name_bytes()));
            }
        }
        EXTPTRSXP => {
            if let View::ExtPtr(e) = v.view() {
                let _ = write!(buf, "<{:p}>", e.addr());
            }
        }
        _ => {}
    }

    // Inline preview of atomic vector elements.
    match typ {
        LGLSXP => {
            if let Some(vec) = v.as_vector::<Lgl>() {
                let n = vec.len();
                let show = n.min(pvec);
                for i in 0..show {
                    let sep = if i > 0 { "," } else { " " };
                    let _ = write!(buf, "{sep}{}", vec.get(i).0);
                }
                if show < n {
                    buf.push_str(",...");
                }
            }
        }
        INTSXP => {
            if let Some(vec) = v.as_vector::<i32>() {
                let n = vec.len();
                let show = n.min(pvec);
                for i in 0..show {
                    let sep = if i > 0 { "," } else { " " };
                    let _ = write!(buf, "{sep}{}", vec.get(i));
                }
                if show < n {
                    buf.push_str(",...");
                }
            }
        }
        RAWSXP => {
            if let Some(vec) = v.as_vector::<u8>() {
                let n = vec.len();
                let show = n.min(pvec);
                for i in 0..show {
                    let sep = if i > 0 { "," } else { " " };
                    let _ = write!(buf, "{sep}{:02x}", vec.get(i));
                }
                if show < n {
                    buf.push_str(",...");
                }
            }
        }
        REALSXP => {
            if let Some(vec) = v.as_vector::<f64>() {
                let n = vec.len();
                let show = n.min(pvec);
                for i in 0..show {
                    buf.push_str(if i > 0 { "," } else { " " });
                    format_g(vec.get(i), buf);
                }
                if show < n {
                    buf.push_str(",...");
                }
            }
        }
        _ => {}
    }
    buf.push('\n');

    if deep != 0 {
        let next_deep = if deep > 0 { deep - 1 } else { deep };
        match typ {
            VECSXP | EXPRSXP => {
                if let Some(vec) = v.as_vector::<Ref<'_>>() {
                    let n = vec.len();
                    let show = n.min(pvec);
                    for i in 0..show {
                        inspect_tree(cx, pre + 2, vec.get(i), next_deep, pvec, buf);
                    }
                    if show < n {
                        push_indent(buf, pre + 2);
                        buf.push_str("...\n");
                    }
                }
            }
            STRSXP => {
                if let Some(vec) = v.as_vector::<Char<'_>>() {
                    let n = vec.len();
                    let show = n.min(pvec);
                    for i in 0..show {
                        inspect_tree(cx, pre + 2, vec.get(i).as_ref(), next_deep, pvec, buf);
                    }
                    if show < n {
                        push_indent(buf, pre + 2);
                        buf.push_str("...\n");
                    }
                }
            }
            LISTSXP | LANGSXP => {
                let mut lc = v;
                while lc.sexptype() != NILSXP {
                    let t = lc.sexptype();
                    if t != LISTSXP && t != LANGSXP {
                        push_indent(buf, pre + 2);
                        buf.push_str(".\n");
                        inspect_tree(cx, pre + 2, lc, next_deep, pvec, buf);
                        break;
                    }
                    let c = lc.as_cons().unwrap();
                    if c.tag().sexptype() != NILSXP {
                        push_indent(buf, pre + 2);
                        buf.push_str("TAG: ");
                        inspect_tree(cx, 0, c.tag(), next_deep, pvec, buf);
                    }
                    inspect_tree(cx, pre + 2, c.car(), next_deep, pvec, buf);
                    lc = c.cdr();
                }
            }
            ENVSXP => {
                if let View::Env(e) = v.view() {
                    push_indent(buf, pre);
                    buf.push_str("ENCLOS:\n");
                    inspect_tree(cx, pre + 2, e.enclos(), 0, pvec, buf);
                }
            }
            CLOSXP => {
                if let View::Closure(cl) = v.view() {
                    push_indent(buf, pre);
                    buf.push_str("FORMALS:\n");
                    inspect_tree(cx, pre + 2, cl.formals(), next_deep, pvec, buf);
                    push_indent(buf, pre);
                    buf.push_str("BODY:\n");
                    inspect_tree(cx, pre + 2, cl.body(), next_deep, pvec, buf);
                    push_indent(buf, pre);
                    buf.push_str("CLOENV:\n");
                    inspect_tree(cx, pre + 2, cl.env(), 0, pvec, buf);
                }
            }
            EXTPTRSXP => {
                if let View::ExtPtr(e) = v.view() {
                    if e.prot().sexptype() != NILSXP {
                        push_indent(buf, pre);
                        buf.push_str("PROTECTED:\n");
                        inspect_tree(cx, pre + 2, e.prot(), next_deep, pvec, buf);
                    }
                    if e.tag().sexptype() != NILSXP {
                        push_indent(buf, pre);
                        buf.push_str("TAG:\n");
                        inspect_tree(cx, pre + 2, e.tag(), next_deep, pvec, buf);
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(attr) = v.attrib().filter(|a| a.sexptype() != NILSXP)
        && typ != CHARSXP
    {
        push_indent(buf, pre);
        buf.push_str("ATTRIB:\n");
        inspect_tree(cx, pre + 2, attr, deep, pvec, buf);
    }
}

/// `.Internal(inspect(x, maxdepth = -1, pvec = 5))`.
// R: inspect.c:do_inspect
pub fn do_inspect(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let deep = if args.len() >= 2 { robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(1))? } else { -1 };
    let pvec = if args.len() >= 3 {
        robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(2))? as u32 as usize
    } else {
        5
    };
    let obj = if args.is_empty() { cx.nil() } else { args.get(cx, 0) };
    let mut buf = String::new();
    inspect_tree(cx, 0, obj, deep, pvec, &mut buf);
    cx.rprintf(buf.as_bytes());
    out.set(cx, if args.is_empty() { cx.nil() } else { args.get(cx, 0) });
    Ok(())
}
