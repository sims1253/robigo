use robigo_heap::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Lgl, Out, RResult, Ref, Root, View};
use std::fmt::Write as _;

fn push_indent(buf: &mut String, mut pre: usize) {
    while pre >= 8 {
        buf.push('\t');
        pre -= 8;
    }
    for _ in 0..pre {
        buf.push(' ');
    }
}

fn type_name(v: Ref<'_>) -> &'static str {
    let t = v.sexptype();
    if t == OBJSXP && v.is_s4() {
        return "S4SXP";
    }
    robigo_rtbuiltins::util::sexptype2char(t)
}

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

/// Machine-entry trampoline installed by `robigo-rtapi` for `ALTREP_INSPECT`'s
/// `inspect_subtree(SEXP, int, int, int)` callback so that nested inspection
/// closes the C scan segment, roots `x`, and propagates errors cleanly.
pub struct InspectSubtreeHook(pub unsafe extern "C" fn(robigo_heap::CSexp, i32, i32, i32));
robigo_rtcore::impl_rebuilt_ext!(InspectSubtreeHook);

// R: inspect.c:inspect_subtree
pub fn inspect_subtree_entry(cx: &mut Cx, x: Root<'_>, pre: i32, deep: i32, pvec: i32) -> RResult<()> {
    let mut buf = String::new();
    let res = inspect_tree(cx, (pre + 2).max(0) as usize, x, deep.saturating_sub(1), pvec as u32 as usize, &mut buf);
    if !buf.is_empty() {
        cx.rprintf(buf.as_bytes());
    }
    res
}

/// Fallback C callback when `robigo-rtapi` is not installed (no package ALTREP
/// can be registered without `robigo-rtapi`).
#[allow(unsafe_code)]
unsafe extern "C" fn inspect_subtree_uninstalled(_x: robigo_heap::CSexp, _pre: i32, _deep: i32, _pvec: i32) {}

/// GNU R's `NODE_CLASS` (`sxpinfo.gccls`, `memory.c:allocVector3`): small
/// vector size classes 1..=5 for 1, 2, 4, 8, 16 VECRECs (8-byte units), 6 for
/// larger vectors, 0 for non-vectors / ALTREP / empty vectors.
fn gnu_gccls(v: Ref<'_>) -> u8 {
    if v.is_altrep() {
        return 0;
    }
    let nbytes = match v.sexptype() {
        CHARSXP => v.as_char().map_or(0, |c| c.bytes().len() + 1),
        RAWSXP => v.len().unwrap_or(0),
        LGLSXP | INTSXP => v.len().unwrap_or(0).saturating_mul(4),
        REALSXP | STRSXP | VECSXP | EXPRSXP => v.len().unwrap_or(0).saturating_mul(8),
        CPLXSXP => v.len().unwrap_or(0).saturating_mul(16),
        _ => return 0,
    };
    let vecrecs = nbytes.div_ceil(8);
    match vecrecs {
        0 => 0,
        1 => 1,
        2 => 2,
        3..=4 => 3,
        5..=8 => 4,
        9..=16 => 5,
        _ => 6,
    }
}

fn inspect_tree(cx: &mut Cx, pre: usize, vr: Root<'_>, deep: i32, pvec: usize, buf: &mut String) -> RResult<()> {
    let v = vr.bind(cx);
    push_indent(buf, pre);
    let typ = v.sexptype();
    let addr = v.sexp().as_ptr() as usize;
    let gccls = gnu_gccls(v);
    let _ = write!(buf, "@{addr:x} {typ:02} {} g0c{gccls} [", type_name(v));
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
    // SAFETY: `v` is a live object of this isolate; `gp()` reads its header flags.
    #[allow(unsafe_code)]
    let mut gp = unsafe { v.sexp().gp() };
    if typ == ENVSXP {
        if gp & (1 << 14) != 0 {
            push_flag(buf, "LCK");
        }
        if v.sexp() == cx.global_env().sexp() {
            push_flag(buf, "GL");
            gp |= 0x8000;
        }
    }
    if typ == CHARSXP
        && let Some(c) = v.as_char()
    {
        gp |= 0x20; // CACHED_MASK
        if c.is_ascii() {
            gp |= 0x40; // ASCII_MASK
        }
        match c.enc() {
            Encoding::Bytes => gp |= 0x02,
            Encoding::Latin1 => gp |= 0x04,
            Encoding::Utf8 => gp |= 0x08,
            Encoding::Native => {}
        }
    }
    if typ == PROMSXP
        && let View::Promise(p) = v.view()
        && p.value().sexp() != cx.unbound().sexp()
    {
        push_flag(buf, "VAL");
    }
    if gp != 0 {
        push_flag(buf, &format!("gp=0x{gp:x}"));
    }
    if v.attrib().is_some_and(|a| a.sexptype() != NILSXP) {
        push_flag(buf, "ATT");
    }
    buf.push_str("] ");

    // R: inspect.c:126 — ALTREP inspection (own compact sequences and package ALTREP)
    #[allow(unsafe_code)]
    if v.is_altrep() {
        // SAFETY: `v` is a live ALTREP object of this isolate.
        if let Some(own_cls) = unsafe { robigo_rtcore::altrep::own::own_class(v.sexp()) } {
            // SAFETY: `v` is a live own ALTREP instance.
            let exp = unsafe { robigo_rtcore::altrep::own::expanded(v.sexp()) };
            let kind = if exp.is_some() { "expanded" } else { "compact" };
            match own_cls {
                robigo_rtcore::altrep::own::OwnClass::CompactIntseq => {
                    // SAFETY: `v` is a live `CompactIntseq` (`AltrepStorage::CompactSeq`).
                    let (n, n1, inc) = unsafe { robigo_rtcore::altrep::own::compact_info(v.sexp()) };
                    let n2 = n1 + (n.saturating_sub(1) as f64) * inc;
                    let _ = writeln!(buf, " {} : {} ({kind})", n1 as i64, n2 as i64);
                }
                robigo_rtcore::altrep::own::OwnClass::CompactRealseq => {
                    // SAFETY: `v` is a live `CompactRealseq` (`AltrepStorage::CompactSeq`).
                    let (n, n1, inc) = unsafe { robigo_rtcore::altrep::own::compact_info(v.sexp()) };
                    let n2 = n1 + (n.saturating_sub(1) as f64) * inc;
                    let _ = writeln!(buf, " {n1:.0} : {n2:.0} ({kind})");
                }
                robigo_rtcore::altrep::own::OwnClass::DeferredString => {
                    // R: altclasses.c:deferred_string_Inspect
                    cx.scope(|cx, s| {
                        let st_out = s.out(cx);
                        let st_root = st_out.root();
                        if cx.deferred_string_fixup_and_state(vr, st_out)? {
                            buf.push_str("  <deferred string conversion>\n");
                            if deep != 0 {
                                let arg = s.root(
                                    cx,
                                    st_root
                                        .bind(cx)
                                        .as_cons()
                                        .expect(
                                            "robigo: deferred_string_fixup_and_state(Ok(true)) implies a cons state",
                                        )
                                        .car(),
                                );
                                inspect_tree(cx, pre + 2, arg, deep - 1, pvec, buf)?;
                            }
                        } else {
                            buf.push_str("  <expanded string conversion>\n");
                            if deep != 0 {
                                // SAFETY: expanded `DeferredString` holds a live STRSXP in `cdr()`.
                                let exp_ref = unsafe { Ref::from_sexp(vr.bind(cx).sexp().cdr(), cx) };
                                let exp_r = s.root(cx, exp_ref);
                                inspect_tree(cx, pre + 2, exp_r, deep - 1, pvec, buf)?;
                            }
                        }
                        Ok(())
                    })?;
                }
            }
            if vr.bind(cx).attrib().is_some_and(|a| a.sexptype() != NILSXP) {
                push_indent(buf, pre);
                buf.push_str("ATTRIB:\n");
                return cx.scope(|cx, s| {
                    let ar = s.root(cx, vr.bind(cx).attrib().unwrap());
                    inspect_tree(cx, pre + 2, ar, deep, pvec, buf)
                });
            }
            return Ok(());
        } else {
            // Package ALTREP: flush prefix before C's `Inspect` method calls `Rprintf`.
            if !buf.is_empty() {
                cx.rprintf(buf.as_bytes());
                buf.clear();
            }
            let cb = cx.ext::<InspectSubtreeHook>().map_or(inspect_subtree_uninstalled as _, |h| h.0);
            // SAFETY: `cb` is `robigo-rtapi`'s machine-entry trampoline matching
            // GNU R's `void (*)(SEXP, int, int, int)` signature.
            let handled = unsafe { cx.altrep_inspect(vr, pre as i32, deep, pvec as i32, cb)? };
            if handled {
                if vr.bind(cx).attrib().is_some_and(|a| a.sexptype() != NILSXP) && typ != CHARSXP {
                    push_indent(buf, pre);
                    buf.push_str("ATTRIB:\n");
                    cx.scope(|cx, s| {
                        let ar = s.root(cx, vr.bind(cx).attrib().unwrap());
                        inspect_tree(cx, pre + 2, ar, deep, pvec, buf)
                    })?;
                }
                return Ok(());
            }
            if !robigo_heap::is_vector_type(typ) {
                let _ = writeln!(buf, "(ALTREP)");
                if vr.bind(cx).attrib().is_some_and(|a| a.sexptype() != NILSXP) && typ != CHARSXP {
                    push_indent(buf, pre);
                    buf.push_str("ATTRIB:\n");
                    cx.scope(|cx, s| {
                        let ar = s.root(cx, vr.bind(cx).attrib().unwrap());
                        inspect_tree(cx, pre + 2, ar, deep, pvec, buf)
                    })?;
                }
                return Ok(());
            }
            return cx.scope(|cx, s| {
                let mat = s.capture(cx, |cx, o| cx.altrep_to_std_vec(vr, false, o))?;
                inspect_vector_body(cx, pre, mat, vr, deep, pvec, buf)
            });
        }
    }
    inspect_vector_body(cx, pre, vr, vr, deep, pvec, buf)
}

fn inspect_vector_body(
    cx: &mut Cx,
    pre: usize,
    vr: Root<'_>,
    attr_owner: Root<'_>,
    deep: i32,
    pvec: usize,
    buf: &mut String,
) -> RResult<()> {
    let v = vr.bind(cx);
    let typ = v.sexptype();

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
                let n = vr.bind(cx).as_vector::<Ref<'_>>().map_or(0, |vec| vec.len());
                let show = n.min(pvec);
                for i in 0..show {
                    cx.scope(|cx, s| {
                        let el = s.root(cx, vr.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                        inspect_tree(cx, pre + 2, el, next_deep, pvec, buf)
                    })?;
                }
                if show < n {
                    push_indent(buf, pre + 2);
                    buf.push_str("...\n");
                }
            }
            STRSXP => {
                let n = vr.bind(cx).as_vector::<Char<'_>>().map_or(0, |vec| vec.len());
                let show = n.min(pvec);
                for i in 0..show {
                    cx.scope(|cx, s| {
                        let el = s.root(cx, vr.bind(cx).as_vector::<Char<'_>>().unwrap().get(i).as_ref());
                        inspect_tree(cx, pre + 2, el, next_deep, pvec, buf)
                    })?;
                }
                if show < n {
                    push_indent(buf, pre + 2);
                    buf.push_str("...\n");
                }
            }
            LISTSXP | LANGSXP => {
                cx.scope(|cx, s| {
                    let lc = s.root(cx, vr.bind(cx));
                    while lc.bind(cx).sexptype() != NILSXP {
                        let t = lc.bind(cx).sexptype();
                        if t != LISTSXP && t != LANGSXP {
                            push_indent(buf, pre + 2);
                            buf.push_str(".\n");
                            inspect_tree(cx, pre + 2, lc, next_deep, pvec, buf)?;
                            break;
                        }
                        let (tag, car, cdr) = {
                            let c = lc.bind(cx).as_cons().unwrap();
                            (s.root(cx, c.tag()), s.root(cx, c.car()), s.root(cx, c.cdr()))
                        };
                        if tag.bind(cx).sexptype() != NILSXP {
                            push_indent(buf, pre + 2);
                            buf.push_str("TAG: ");
                            inspect_tree(cx, 0, tag, next_deep, pvec, buf)?;
                        }
                        inspect_tree(cx, pre + 2, car, next_deep, pvec, buf)?;
                        lc.replace_from(cx, cdr);
                    }
                    Ok(())
                })?;
            }
            ENVSXP => {
                if matches!(vr.bind(cx).view(), View::Env(_)) {
                    push_indent(buf, pre);
                    buf.push_str("ENCLOS:\n");
                    cx.scope(|cx, s| {
                        let View::Env(e) = vr.bind(cx).view() else { unreachable!() };
                        let r = s.root(cx, e.enclos());
                        inspect_tree(cx, pre + 2, r, 0, pvec, buf)
                    })?;
                }
            }
            CLOSXP => {
                if matches!(vr.bind(cx).view(), View::Closure(_)) {
                    cx.scope(|cx, s| {
                        let View::Closure(cl) = vr.bind(cx).view() else { unreachable!() };
                        let (rf, rb, re) = (s.root(cx, cl.formals()), s.root(cx, cl.body()), s.root(cx, cl.env()));
                        push_indent(buf, pre);
                        buf.push_str("FORMALS:\n");
                        inspect_tree(cx, pre + 2, rf, next_deep, pvec, buf)?;
                        push_indent(buf, pre);
                        buf.push_str("BODY:\n");
                        inspect_tree(cx, pre + 2, rb, next_deep, pvec, buf)?;
                        push_indent(buf, pre);
                        buf.push_str("CLOENV:\n");
                        inspect_tree(cx, pre + 2, re, 0, pvec, buf)
                    })?;
                }
            }
            EXTPTRSXP => {
                if matches!(vr.bind(cx).view(), View::ExtPtr(_)) {
                    cx.scope(|cx, s| {
                        let View::ExtPtr(e) = vr.bind(cx).view() else { unreachable!() };
                        let (rp, rt) = (s.root(cx, e.prot()), s.root(cx, e.tag()));
                        if rp.bind(cx).sexptype() != NILSXP {
                            push_indent(buf, pre);
                            buf.push_str("PROTECTED:\n");
                            inspect_tree(cx, pre + 2, rp, next_deep, pvec, buf)?;
                        }
                        if rt.bind(cx).sexptype() != NILSXP {
                            push_indent(buf, pre);
                            buf.push_str("TAG:\n");
                            inspect_tree(cx, pre + 2, rt, next_deep, pvec, buf)?;
                        }
                        Ok(())
                    })?;
                }
            }
            _ => {}
        }
    }

    if attr_owner.bind(cx).attrib().is_some_and(|a| a.sexptype() != NILSXP) && typ != CHARSXP {
        push_indent(buf, pre);
        buf.push_str("ATTRIB:\n");
        cx.scope(|cx, s| {
            let ar = s.root(cx, attr_owner.bind(cx).attrib().unwrap());
            inspect_tree(cx, pre + 2, ar, deep, pvec, buf)
        })?;
    }
    Ok(())
}

// R: inspect.c:do_inspect
pub fn do_inspect(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let deep = if args.len() >= 2 { robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(1))? } else { -1 };
    let pvec = if args.len() >= 3 {
        robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(2))? as u32 as usize
    } else {
        5
    };
    let mut buf = String::new();
    let res = cx.scope(|cx, s| {
        let obj = if args.is_empty() { s.root(cx, cx.nil()) } else { args.root(0) };
        inspect_tree(cx, 0, obj, deep, pvec, &mut buf)
    });
    if !buf.is_empty() {
        cx.rprintf(buf.as_bytes());
    }
    res?;
    out.set(cx, if args.is_empty() { cx.nil() } else { args.get(cx, 0) });
    Ok(())
}

// R: inspect.c:do_address
pub fn do_address(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "address", 1, true)?;
    let addr = args.get(cx, 0).sexp().as_ptr() as usize;
    cx.build(out, |cx| cx.extptr(addr, cx.nil(), cx.nil()))
}

// R: inspect.c:do_named
pub fn do_named(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "named", 1, true)?;
    let rc = args.get(cx, 0).refcnt() as i32;
    cx.build_scalar(out, rc)
}

// R: inspect.c:do_refcnt
pub fn do_refcnt(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "refcnt", 1, true)?;
    let rc = args.get(cx, 0).refcnt() as i32;
    cx.build_scalar(out, rc)
}
