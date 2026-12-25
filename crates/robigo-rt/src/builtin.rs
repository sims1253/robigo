use crate::deparse;
use crate::print::PrintData;
use robigo_heap::types::*;
use robigo_rtbuiltins::attrib::{Attr, Attrs};
use robigo_rtbuiltins::util::{as_logical, is_numeric, type_to_char};
use robigo_rtcore::RSym;
use robigo_rtcore::{Args, Char, Cx, Out, RResult, Ref, Root, View};
use robigo_text::string::{Justify, encode_string, rstrlen};

fn check_arity(cx: &mut Cx, call: Root<'_>, args: Args<'_>, name: &str, arity: usize, internal: bool) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), name, arity, internal)
}

// R: builtin.c:do_makelist
pub fn do_makelist(cx: &mut Cx, _call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = args.len();
    let havenames = (0..n).any(|i| args.name(cx, i).is_some());
    cx.build(out, |cx| {
        let mut list = cx.alloc_vector::<Ref<'_>>(n)?;
        for i in 0..n {
            list.set(i, args.get(cx, i));
        }
        if havenames {
            let mut names = cx.alloc_vector::<Char<'_>>(n)?;
            for i in 0..n {
                names.set(i, args.name(cx, i).map_or(cx.blank_string(), |s| s.name(cx)));
            }
            let mut a = Attrs::new();
            a.install(Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
            a.apply(cx, &mut list)?;
        }
        Ok(list.finish().into())
    })
}

// R: print.c:do_invisible
pub fn do_invisible(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    match args.len() {
        0 => out.set(cx, cx.nil()),
        1 => {
            robigo_rtbuiltins::util::check1arg(cx, args, call, "x")?;
            out.set(cx, args.get(cx, 0));
        }
        _ => return check_arity(cx, call, args, "invisible", 1, false),
    }
    Ok(())
}

// R: connections.c:do_stdin, do_stdout, do_stderr
fn std_connection(cx: &mut Cx, args: Args<'_>, call: Root<'_>, out: Out<'_>, n: i32, name: &str) -> RResult<()> {
    let con_class = crate::connections::class(cx, n)?;
    check_arity(cx, call, args, name, 0, true)?;
    cx.build(out, |cx| {
        let mut v = cx.alloc_copy(&[n])?;
        let mut class = cx.alloc_vector::<Char<'_>>(2)?;
        class.set(0, cx.mk_char(con_class.as_bytes(), robigo_rtcore::Encoding::Native)?);
        class.set(1, cx.mk_char(b"connection", robigo_rtcore::Encoding::Native)?);
        let mut a = Attrs::new();
        a.set_class(cx.sym(RSym::Class), Some(class.finish().into()));
        a.apply(cx, &mut v)?;
        Ok(v.finish().into())
    })
}

pub fn do_stdout(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    let n = crate::connections::output_con(cx);
    std_connection(cx, args, call, out, n, "stdout")
}

pub fn do_stdin(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    std_connection(cx, args, call, out, 0, "stdin")
}

pub fn do_stderr(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    std_connection(cx, args, call, out, 2, "stderr")
}

// R: coerce.c:asInteger
fn as_integer(x: Ref<'_>) -> i32 {
    if !robigo_rtbuiltins::util::is_vector_atomic(x) || x.len().unwrap_or(0) < 1 {
        return i32::MIN;
    }
    let real =
        |x: f64| if x.is_nan() || x >= i32::MAX as f64 + 1.0 || x <= i32::MIN as f64 { i32::MIN } else { x as i32 };
    match x.view() {
        View::Lgl(a) => a.get(0).0,
        View::Int(a) => a.get(0),
        View::Real(a) => real(a.get(0)),
        View::Cplx(a) => real(a.get(0).r),
        View::Raw(a) => a.get(0) as i32,
        _ => i32::MIN,
    }
}

// R: builtin.c:length (Rf_length)
fn r_length(cx: &Cx, x: Ref<'_>) -> usize {
    match x.view() {
        View::Null => 0,
        View::Pairlist(_) | View::Lang(_) | View::Dots(_) => {
            let mut n = 0;
            let mut at = x.as_cons();
            while let Some(c) = at {
                n += 1;
                at = c.cdr().as_cons();
            }
            n
        }
        View::Env(e) => cx.frame_bindings(e, true).map_or(0, |b| b.len()),
        _ => x.len().unwrap_or(1),
    }
}

/// `.Internal(dput(x, file, opts))`: `x` deparsed (a closure with the
/// global environment as its own) and written to `file`, a line each; `x`
/// returned. robigo-rt has the standard connections only: another is GNU
/// R's error for a connection that does not exist.
// R: deparse.c:do_dput
pub fn do_dput(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    check_arity(cx, call, args, "dput", 3, true)?;
    let o = args.get(cx, 2);
    let opts = if o.sexptype() == NILSXP { deparse::SHOWATTRIBUTES } else { as_integer(o) };
    let d = cx.scope(|cx, s| {
        let x = args.root(0);
        let v = if x.bind(cx).sexptype() == CLOSXP { s.capture(cx, |cx, o| cx.duplicate(x, o))? } else { x };
        // deparse1(x, FALSE, opts), forcing the promises it meets
        let d = deparse::deparse1_with_cutoff_forcing(cx, v, false, deparse::DEFAULT_CUTOFF, true, opts, 0)?;
        d.map_err(|m| cx.error(&m))
    })?;
    let file = args.get(cx, 1);
    if !robigo_rtbuiltins::attrib::inherits(file, b"connection") {
        return Err(cx.error("'file' must be a character string or connection"));
    }
    let line = |l: &[u8]| [l, b"\n"].concat();
    let ifile = as_integer(file);
    if ifile == 1 {
        // "Stdout"
        for l in &d.lines {
            cx.rprintf(&line(l));
        }
    } else {
        use crate::connections as conn;
        let wasopen = conn::flags(cx, ifile)?.isopen;
        if !wasopen && !conn::open_with_mode(cx, ifile, "w")? {
            return Err(cx.error("cannot open the connection"));
        }
        let write = |cx: &mut Cx| -> RResult<()> {
            if !conn::flags(cx, ifile)?.canwrite {
                return Err(cx.error("cannot write to this connection"));
            }
            for l in &d.lines {
                conn::printf_write(cx, ifile, &line(l))?;
            }
            Ok(())
        };
        let r = write(cx);
        // (con_cleanup on an error)
        if !wasopen {
            conn::close_only(cx, ifile)?;
        }
        r?;
    }
    out.set(cx, args.get(cx, 0));
    Ok(())
}

// R: deparse.c:do_dump
pub fn do_dump(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    check_arity(cx, call, args, "dump", 5, true)?;
    let names_arg = args.get(cx, 0);
    let file_arg = args.get(cx, 1);
    if !robigo_rtbuiltins::attrib::inherits(file_arg, b"connection") {
        return Err(cx.error("'file' must be a character string or connection"));
    }
    if names_arg.sexptype() != STRSXP {
        return Err(cx.error("character arguments expected"));
    }
    let nobjs = names_arg.len().unwrap_or(0);
    if nobjs < 1 || file_arg.len().unwrap_or(0) < 1 {
        return Err(cx.error("zero-length argument"));
    }
    let source_t = args.get(cx, 2).sexptype();
    if source_t != NILSXP && source_t != ENVSXP {
        return Err(cx.error("invalid 'envir' argument"));
    }
    let mut opts = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(3))?;
    if opts == robigo_heap::NA_INTEGER || !(0..=2048).contains(&opts) {
        return Err(cx.error("'opts' should be small non-negative integer"));
    }
    if robigo_rtbuiltins::util::as_logical(cx, args.get(cx, 4)) == 0 {
        opts |= deparse::DELAYPROMISES;
    }
    let ifile = as_integer(args.get(cx, 1));
    cx.scope(|cx, s| {
        let names = args.root(0);
        if source_t == NILSXP {
            return Err(cx.error("use of NULL environment is defunct"));
        }
        let source = args.root(2);
        let mut entries: Vec<Option<(usize, Vec<u8>, Root<'_>)>> = Vec::with_capacity(nobjs);
        let mut nout = 0usize;
        for i in 0..nobjs {
            let native_bytes: Vec<u8> = {
                let sv = names.bind(cx).as_vector::<Char<'_>>().unwrap();
                robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(sv.get(i)), cx.locale())
                    .map(|b| b.into_owned())
                    .map_err(|e| e.to_string())
            }
            .map_err(|e| cx.error(&e))?;
            let sym = cx.install_rooted(s, &native_bytes)?;
            let val = s.capture(cx, |cx, o| cx.find_var(sym, source, o))?;
            if val.bind(cx).sexp() == cx.unbound().sexp() {
                let msg = cx.tr_r_fmt("object '%s' not found", &[&native_bytes]);
                cx.warning_bytes(&msg)?;
                entries.push(None);
            } else {
                nout += 1;
                entries.push(Some((i, native_bytes, val)));
            }
        }
        // R: deparse.c:do_dump lines 474-485 & 506-532: the output loop stops
        // advancing `o` at the first unbound entry, so only the leading prefix
        // of bound entries is emitted and recorded in `outnames` (whose length
        // is `nout`, with any remaining slots left as `""`).
        let emit: Vec<(usize, Vec<u8>, Root<'_>)> = entries.into_iter().map_while(|e| e).collect();
        let header_for = |obj_name: &[u8]| -> Vec<u8> {
            let valid = std::str::from_utf8(obj_name).is_ok_and(robigo_syntax::is_valid_name);
            let mut h = Vec::with_capacity(obj_name.len() + 7);
            if valid {
                h.extend_from_slice(obj_name);
                h.extend_from_slice(b" <-\n");
            } else if opts & deparse::S_COMPAT != 0 {
                h.push(b'"');
                h.extend_from_slice(obj_name);
                h.extend_from_slice(b"\" <-\n");
            } else {
                h.push(b'`');
                h.extend_from_slice(obj_name);
                h.extend_from_slice(b"` <-\n");
            }
            h
        };
        if nout > 0 {
            if ifile == 1 {
                for &(_, ref obj_name, val) in &emit {
                    cx.rprintf(&header_for(obj_name));
                    let d =
                        deparse::deparse1_with_cutoff_forcing(cx, val, false, deparse::DEFAULT_CUTOFF, true, opts, 0)?
                            .map_err(|m| cx.error(&m))?;
                    for l in &d.lines {
                        let mut line = Vec::with_capacity(l.len() + 1);
                        line.extend_from_slice(l);
                        line.push(b'\n');
                        cx.rprintf(&line);
                    }
                }
            } else {
                use crate::connections as conn;
                let wasopen = conn::flags(cx, ifile)?.isopen;
                if !wasopen && !conn::open_with_mode(cx, ifile, "w")? {
                    return Err(cx.error("cannot open the connection"));
                }
                let write = |cx: &mut Cx| -> RResult<()> {
                    if !conn::flags(cx, ifile)?.canwrite {
                        return Err(cx.error("cannot write to this connection"));
                    }
                    for &(_, ref obj_name, val) in &emit {
                        conn::printf_write(cx, ifile, &header_for(obj_name))?;
                        let d = deparse::deparse1_with_cutoff_forcing(
                            cx,
                            val,
                            false,
                            deparse::DEFAULT_CUTOFF,
                            true,
                            opts,
                            0,
                        )?
                        .map_err(|m| cx.error(&m))?;
                        for l in &d.lines {
                            let mut line = Vec::with_capacity(l.len() + 1);
                            line.extend_from_slice(l);
                            line.push(b'\n');
                            conn::printf_write(cx, ifile, &line)?;
                        }
                    }
                    Ok(())
                };
                let r = write(cx);
                if !wasopen {
                    conn::close_only(cx, ifile)?;
                }
                r?;
            }
        }
        let out_indices: Vec<usize> = emit.iter().map(|&(i, _, _)| i).collect();
        cx.build(out, |cx| {
            let sv = names.bind(cx).as_vector::<Char<'_>>().unwrap();
            let blank = cx.mk_char(b"", robigo_rtcore::Encoding::Native)?;
            let mut v = cx.alloc_vector::<Char<'_>>(nout)?;
            for k in 0..nout {
                v.set(k, out_indices.get(k).map_or(blank, |&i| sv.get(i)));
            }
            Ok(v.finish().into())
        })
    })
}

// R: builtin.c:do_args
pub fn do_args(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    check_arity(cx, call, args, "args", 1, true)?;
    cx.scope(|cx, s| {
        let a0 = args.get(cx, 0);
        let f = match a0.as_vector::<Char<'_>>().filter(|v| a0.sexptype() == STRSXP && v.len() == 1) {
            Some(v) => {
                let name = robigo_rtbuiltins::coerce::text(v.get(0)).bytes().to_vec();
                let sym = cx.install_rooted(s, &name)?;
                // R: builtin.c:do_args calls findFun(s, rho) (context call, not .Internal's)
                s.capture(cx, |cx, o| cx.find_fun3(sym, env, None, o))?
            }
            None => s.root(cx, a0),
        };
        let (global, nil) = (s.root(cx, cx.global_env()), s.root(cx, cx.nil()));
        let formals = match f.bind(cx).view() {
            View::Closure(c) => Some(c.formals()),
            View::Builtin(_) | View::Special(_) => {
                let name = crate::prims::prim_name(cx, f.bind(cx)).expect("robigo: a primitive's name");
                let mut found = None;
                for envname in [b".ArgsEnv".as_slice(), b".GenericArgsEnv".as_slice()] {
                    let es = cx.install_rooted(s, envname)?;
                    let base = s.root(cx, cx.base_env());
                    let ev = s.capture(cx, |cx, o| cx.find_var_in_frame3(base, es, true, o))?;
                    if ev.bind(cx).sexptype() == PROMSXP {
                        let p = s.root(cx, ev.bind(cx));
                        let o = ev.reset(cx);
                        crate::eval(cx, p, base, o)?;
                    }
                    if ev.bind(cx).sexptype() != ENVSXP {
                        return Err(cx.error("robigo: 'args() of a primitive without base's argument environments' is not implemented yet"));
                    }
                    let ns = cx.install_rooted(s, name.as_bytes())?;
                    let v = s.capture(cx, |cx, o| cx.find_var_in_frame3(ev, ns, true, o))?;
                    if v.bind(cx).sexp() != cx.unbound().sexp() {
                        if v.bind(cx).attrib().is_some_and(|a| a.sexptype() != NILSXP) {
                            return Err(cx.error("robigo: 'args() of a primitive whose argument closure has attributes' is not implemented yet"));
                        }
                        found = match v.bind(cx).view() {
                            View::Closure(c) => Some(c.formals()),
                            _ => Some(cx.nil()),
                        };
                        break;
                    }
                }
                found
            }
            _ => None,
        };
        match formals {
            Some(fm) => {
                let fm = s.root(cx, fm);
                cx.build(out, |cx| cx.closure(fm.bind(cx), nil.bind(cx), global.bind(cx)))
            }
            None => cx.build(out, |cx| Ok(cx.nil())),
        }
    })
}

// R: builtin.c:do_cat, cat_newline, cat_sepwidth, cat_printsep
pub fn do_cat(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    check_arity(cx, call, args, "cat", 6, true)?;
    // `list(...)`'s elements are read as the builtin's arguments are
    // (`list` leaves one of robigo's compact sequences as it is)
    cx.materialize_nested(args.root(0), Some(1))?;
    // Use standard printing defaults
    let data = PrintData::init(cx, None)?;
    let ifile = as_integer(args.get(cx, 1));
    // getConnection(ifile); a closed connection may not know yet
    if !crate::connections::flags(cx, ifile)?.canwrite {
        return Err(cx.error("cannot write to this connection"));
    }
    cx.scope(|cx, s| {
        let sepr_root = if args.get(cx, 2).needs_rooted_altrep() {
            s.capture(cx, |cx, o| cx.altrep_to_std_vec(args.root(2), false, o))?
        } else {
            args.root(2)
        };
        let sepr = sepr_root.bind(cx);
        let Some(seps) = sepr.as_vector::<Char<'_>>() else {
            return Err(cx.error("invalid 'sep' specification"));
        };
        let nlsep = (0..seps.len()).any(|i| seps.get(i).bytes().contains(&b'\n'));
        let fill_root = if args.get(cx, 3).needs_rooted_altrep() {
            s.capture(cx, |cx, o| cx.altrep_to_std_vec(args.root(3), false, o))?
        } else {
            args.root(3)
        };
        let fill = fill_root.bind(cx);
        if (!is_numeric(fill) && fill.sexptype() != LGLSXP) || fill.len() != Some(1) {
            return Err(cx.error("invalid 'fill' argument"));
        }
        let fill_int = as_integer(fill);
        let pwidth = if fill.sexptype() == LGLSXP {
            if as_logical(cx, fill) == 1 { data.width as usize } else { usize::MAX }
        } else if fill_int <= 0 {
            cx.warning("non-positive 'fill' argument will be ignored")?;
            usize::MAX
        } else {
            fill_int as usize
        };
        let labs_root = if args.get(cx, 4).needs_rooted_altrep() {
            s.capture(cx, |cx, o| cx.altrep_to_std_vec(args.root(4), false, o))?
        } else {
            args.root(4)
        };
        let labs = labs_root.bind(cx);
        if labs.sexptype() != STRSXP && labs.sexptype() != NILSXP {
            return Err(cx.error("invalid 'labels' argument"));
        }
        let append_root = if args.get(cx, 5).needs_rooted_altrep() {
            s.capture(cx, |cx, o| cx.altrep_to_std_vec(args.root(5), false, o))?
        } else {
            args.root(5)
        };
        if as_logical(cx, append_root.bind(cx)) == i32::MIN {
            return Err(cx.error("invalid 'append' specification"));
        }
        let base_objs = if args.get(cx, 0).needs_rooted_altrep() {
            s.capture(cx, |cx, o| cx.altrep_to_std_vec(args.root(0), false, o))?
        } else {
            args.root(0)
        };
        let objs_root = if base_objs
            .bind(cx)
            .as_vector::<Ref<'_>>()
            .is_some_and(|l| (0..l.len()).any(|i| l.get(i).needs_rooted_altrep()))
        {
            let n = base_objs.bind(cx).len().unwrap_or(0);
            let copy = s.capture(cx, |cx, o| cx.build(o, |cx| Ok(cx.alloc_vector::<Ref<'_>>(n)?.finish().into())))?;
            for i in 0..n {
                cx.scope(|cx, t| {
                    let el = t.root(cx, base_objs.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                    let mel = if el.bind(cx).needs_rooted_altrep() {
                        t.capture(cx, |cx, o| cx.altrep_to_std_vec(el, false, o))?
                    } else {
                        el
                    };
                    cx.owned_list(copy)?.set(i, mel);
                    Ok(())
                })?;
            }
            copy
        } else {
            base_objs
        };
        crate::connections::with_output_to(cx, ifile, |cx| {
            cat(cx, objs_root, sepr_root, labs_root, &data, pwidth, fill_int, nlsep)
        })?;
        out.set(cx, cx.nil());
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
fn cat(
    cx: &mut Cx,
    objs_root: Root<'_>,
    sepr_root: Root<'_>,
    labs_root: Root<'_>,
    data: &PrintData,
    pwidth: usize,
    fill_int: i32,
    nlsep: bool,
) -> RResult<()> {
    // The elements' text is computed under `&Cx`; an error found on the
    // way is raised after what was written so far (GNU R writes as it goes).
    let failure: Option<String> = {
        let cx: &Cx = cx;
        let pp = data.params(cx);
        let loc = pp.locale;
        let na = cx.na_string();
        let objs = objs_root.bind(cx);
        let sepr = sepr_root.bind(cx).as_vector::<Char<'_>>().unwrap();
        let labs = labs_root.bind(cx).as_vector::<Char<'_>>();
        let lablen = labs.map_or(0, |l| l.len());
        fn native_cow<'a>(cx: &'a Cx, na: Char<'a>, c: Char<'a>) -> Result<std::borrow::Cow<'a, [u8]>, String> {
            if c == na {
                return Ok(std::borrow::Cow::Borrowed(b"NA"));
            }
            if c.enc() == robigo_rtcore::Encoding::Bytes {
                // R: builtin.c:trChar (CE_BYTES)
                let bytes = c.bytes();
                let mut out = Vec::with_capacity(bytes.len());
                for &k in bytes {
                    if (0x20..0x80).contains(&k) {
                        out.push(k);
                    } else {
                        const HEX: &[u8; 16] = b"0123456789abcdef";
                        out.extend_from_slice(b"\\x");
                        out.push(HEX[(k >> 4) as usize]);
                        out.push(HEX[(k & 0x0f) as usize]);
                    }
                }
                return Ok(std::borrow::Cow::Owned(out));
            }
            robigo_rtbuiltins::text::to_native(robigo_rtbuiltins::coerce::text(c), cx.locale())
                .map_err(|e| e.to_string())
        }
        const CAT_BUF_LIMIT: usize = 65536;
        let mut out_buf: Vec<u8> = Vec::new();
        let flush_out = |buf: &mut Vec<u8>| {
            if !buf.is_empty() {
                cx.rprintf(buf);
                buf.clear();
            }
        };
        let push_out = |buf: &mut Vec<u8>, bytes: &[u8]| {
            if !buf.is_empty() && buf.len() + bytes.len() >= CAT_BUF_LIMIT {
                cx.rprintf(buf);
                buf.clear();
            }
            if bytes.len() >= CAT_BUF_LIMIT {
                cx.rprintf(bytes);
            } else {
                buf.extend_from_slice(bytes);
            }
        };
        let sepw = |ntot: usize| -> usize {
            if sepr.is_empty() {
                0
            } else {
                rstrlen(robigo_rtbuiltins::coerce::text(sepr.get(ntot % sepr.len())), 0, loc) as usize
            }
        };
        let mut single_sep: Option<Vec<u8>> = None;
        let mut printsep = |buf: &mut Vec<u8>, ntot: usize| -> Result<(), String> {
            if sepr.len() == 1 {
                if let Some(s) = single_sep.as_deref() {
                    push_out(buf, s);
                } else {
                    let s = native_cow(cx, na, sepr.get(0))?;
                    push_out(buf, &s);
                    single_sep = Some(s.into_owned());
                }
            } else if !sepr.is_empty() {
                let s = native_cow(cx, na, sepr.get(ntot % sepr.len()))?;
                push_out(buf, &s);
            }
            Ok(())
        };
        let newline = |buf: &mut Vec<u8>, width: &mut usize, ntot: usize| {
            push_out(buf, b"\n");
            *width = 0;
            if let Some(l) = labs
                && lablen > 0
            {
                let c = l.get(ntot % lablen);
                let s = (c != na).then(|| robigo_rtbuiltins::coerce::text(c));
                let mut b = Vec::new();
                encode_string(&mut b, s, 1, 0, Justify::Left, false, &pp);
                b.push(b' ');
                push_out(buf, &b);
                *width += s.map_or(pp.na_width_noquote, |s| rstrlen(s, 0, loc)) as usize + 1;
            }
        };
        let mut run = || -> Result<(), String> {
            let View::List(elements) = objs.view() else {
                return Err("robigo: cat()'s objects are not a list".into());
            };
            // a package class's length and elements are its C methods' (M5)
            if (0..elements.len()).any(|i| elements.get(i).needs_rooted_altrep()) {
                return Err("robigo: cat() of a package ALTREP vector is not implemented yet".into());
            }
            let mut width = 0usize;
            let mut ntot = 0usize;
            let mut nlines = 0usize;
            let mut enc_buf: Vec<u8> = Vec::new();
            for iobj in 0..elements.len() {
                let s = elements.get(iobj);
                if iobj != 0 && s.sexptype() != NILSXP {
                    printsep(&mut out_buf, ntot)?;
                    ntot += 1;
                }
                let n = r_length(cx, s);
                // 0-length objects are ignored
                if n == 0 {
                    continue;
                }
                if !(robigo_rtbuiltins::util::is_vector_atomic(s) || s.sexptype() == SYMSXP) {
                    return Err(format!(
                        "argument {} (type '{}') cannot be handled by 'cat'",
                        1 + iobj,
                        type_to_char(s)
                    ));
                }
                if pwidth == usize::MAX {
                    // Default `fill = FALSE` fast path: no line-wrapping or
                    // `rstrlen` width tracking, and zero per-element Vec allocs
                    // for character vectors.
                    match s.view() {
                        View::Str(v) => {
                            for i in 0..n {
                                let p = native_cow(cx, na, v.get(i))?;
                                push_out(&mut out_buf, &p);
                                if i < n - 1 {
                                    printsep(&mut out_buf, ntot)?;
                                    ntot += 1;
                                }
                            }
                        }
                        View::Sym(sym) => {
                            push_out(&mut out_buf, sym.name_bytes());
                        }
                        _ => {
                            for i in 0..n {
                                enc_buf.clear();
                                deparse::encode_element(cx, s, i, 0, &pp, &mut enc_buf);
                                enc_buf.truncate(511);
                                push_out(&mut out_buf, &enc_buf);
                                if i < n - 1 {
                                    printsep(&mut out_buf, ntot)?;
                                    ntot += 1;
                                }
                            }
                        }
                    }
                    continue;
                }
                if let Some(l) = labs
                    && iobj == 0
                    && fill_int > 0
                {
                    let c = l.get(nlines % lablen);
                    let b = native_cow(cx, na, c)?;
                    push_out(&mut out_buf, &b);
                    push_out(&mut out_buf, b" ");
                    width += rstrlen(robigo_rtbuiltins::coerce::text(c), 0, loc) as usize + 1;
                    nlines += 1;
                }
                let elt = |i: usize| -> Result<std::borrow::Cow<'_, [u8]>, String> {
                    match s.view() {
                        View::Str(v) => native_cow(cx, na, v.get(i)),
                        View::Sym(sym) => Ok(std::borrow::Cow::Borrowed(sym.name_bytes())),
                        _ => {
                            let mut b = Vec::new();
                            deparse::encode_element(cx, s, i, 0, &pp, &mut b);
                            b.truncate(511);
                            Ok(std::borrow::Cow::Owned(b))
                        }
                    }
                };
                let mut p = elt(0)?;
                let mut w = p.len();
                let mut sw = sepw(ntot);
                if iobj > 0 && width + w + sw > pwidth {
                    newline(&mut out_buf, &mut width, nlines);
                    nlines += 1;
                }
                for i in 0..n {
                    push_out(&mut out_buf, &p);
                    width += w + sw;
                    if i < n - 1 {
                        printsep(&mut out_buf, ntot)?;
                        p = elt(i + 1)?;
                        w = p.len();
                        sw = sepw(ntot);
                        if width + w + sw > pwidth {
                            newline(&mut out_buf, &mut width, nlines);
                            nlines += 1;
                        }
                        ntot += 1;
                    }
                }
            }
            if pwidth != usize::MAX || nlsep {
                push_out(&mut out_buf, b"\n");
            }
            Ok(())
        };
        let err = run().err();
        flush_out(&mut out_buf);
        err
    };
    match failure {
        Some(m) => Err(cx.error(&m)),
        None => crate::connections::flush_dirty_outtext(cx),
    }
}

// R: deparse.c:do_deparse
pub fn do_deparse(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    check_arity(cx, call, args, "deparse", 5, true)?;
    // Leave args[0] (the object to deparse) unexpanded so compact integer
    // sequences deparse in O(1); materialize scalar control arguments if ALTREP.
    for i in 1..args.len() {
        if args.get(cx, i).is_altrep() {
            cx.materialize(args.root(i))?;
        }
    }
    let mut cut0 = deparse::DEFAULT_CUTOFF;
    let wc = args.get(cx, 1);
    if wc.sexptype() != NILSXP {
        cut0 = as_integer(wc);
        if cut0 == i32::MIN || !(deparse::MIN_CUTOFF..=deparse::MAX_CUTOFF).contains(&cut0) {
            cx.warning("invalid 'cutoff' value for 'deparse', using default")?;
            cut0 = deparse::DEFAULT_CUTOFF;
        }
    }
    let bt = args.get(cx, 2);
    let backtick = if bt.sexptype() == NILSXP {
        false
    } else {
        // asRbool(CAR(args), call)
        let (v, n) = robigo_rtbuiltins::util::as_logical_n(cx, bt);
        if robigo_rtbuiltins::util::is_vector_atomic(bt) && n > 1 {
            return Err(cx.error_call(Some(call), &format!("'length = {n}' in coercion to 'logical(1)'")));
        }
        if v == i32::MIN {
            return Err(cx.error_call(Some(call), "NA in coercion to boolean"));
        }
        v != 0
    };
    let o = args.get(cx, 3);
    let opts = if o.sexptype() == NILSXP { deparse::SHOWATTRIBUTES } else { as_integer(o) };
    let mut nlines = as_integer(args.get(cx, 4));
    if nlines == i32::MIN {
        nlines = -1;
    }
    // (forcing the promises it meets, as deparse2buff does)
    let d = deparse::deparse1_with_cutoff_forcing(cx, args.root(0), false, cut0, backtick, opts, nlines)?;
    let d = d.map_err(|m| cx.error(&m))?;
    cx.build(out, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(d.lines.len())?;
        for (i, l) in d.lines.iter().enumerate() {
            v.set(i, cx.mk_char(l, robigo_rtcore::Encoding::Native)?);
        }
        Ok(v.finish().into())
    })?;
    if opts & deparse::WARNINCOMPLETE != 0 && !d.sourceable {
        cx.warning("deparse may be incomplete")?;
    }
    Ok(())
}

// R: builtin.c:R_IsImportsEnv
fn is_imports_env(cx: &Cx, env: Ref<'_>) -> bool {
    let View::Env(e) = env.view() else { return false };
    if e.enclos() != cx.base_namespace() {
        return false;
    }
    // getAttrib(env, R_NameSymbol): a lookup, which allocates nothing
    let Ok(Some(name)) = robigo_rtbuiltins::attrib::get_attrib(cx, env, b"name") else { return false };
    let Some(v) = name.as_vector::<Char<'_>>() else { return false };
    v.len() == 1 && v.get(0).bytes().starts_with(b"imports:")
}

// R: builtin.c:do_parentenvgets
pub fn do_parentenvgets(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "parent.env<-", 2, true)?;
    let env = args.root(0);
    let check = |cx: &mut Cx, x: Root<'_>, msg: &str| -> RResult<()> {
        let v = x.bind(cx);
        match v.sexptype() {
            NILSXP => Err(cx.error("use of NULL environment is defunct")),
            ENVSXP => Ok(()),
            // simple_as_environment: an S4 object's .xData
            OBJSXP if v.is_s4() => {
                Err(robigo_rtbuiltins::util::not_yet(cx, Some(call), "parent.env<-() of an S4 object's environment"))
            }
            _ => Err(cx.error(msg)),
        }
    };
    check(cx, env, "argument is not an environment")?;
    let e = env.bind(cx).sexp();
    if e == cx.empty_env().sexp() {
        return Err(cx.error("can not set parent of the empty environment"));
    }
    if cx.environment_is_locked(env)? && crate::ns::is_namespace_env(cx, env.bind(cx).sexp()) {
        return Err(cx.error("can not set the parent environment of a namespace"));
    }
    if cx.environment_is_locked(env)? && is_imports_env(cx, env.bind(cx)) {
        return Err(cx.error("can not set the parent environment of package imports"));
    }
    let parent = args.root(1);
    check(cx, parent, "'parent' is not an environment")?;
    cx.set_enclos(env, parent);
    out.set(cx, env.bind(cx));
    Ok(())
}

// R: envir.c:pos2env
fn pos2env(cx: &Cx, pos: i32) -> Result<Ref<'_>, &'static str> {
    if pos == i32::MIN || pos < -1 || pos == 0 {
        return Err("invalid 'pos' argument");
    }
    if pos == -1 {
        // make sure the context is a funcall
        let mut c = cx.global_context();
        while c.callflag() & robigo_rtcore::ctxt::FUNCTION == 0 {
            match c.next() {
                Some(n) => c = n,
                None => break,
            }
        }
        if c.callflag() & robigo_rtcore::ctxt::FUNCTION == 0 {
            return Err("no enclosing environment");
        }
        let env = c.sysparent();
        if env == cx.nil() {
            return Err("invalid 'pos' argument");
        }
        return Ok(env);
    }
    let empty = cx.empty_env();
    let mut env = cx.global_env();
    let mut pos = pos;
    while env != empty && pos > 1 {
        let View::Env(e) = env.view() else { break };
        env = e.enclos();
        pos -= 1;
    }
    if pos != 1 {
        return Err("invalid 'pos' argument");
    }
    Ok(env)
}

// R: envir.c:do_pos2env
pub fn do_pos2env(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "pos.to.env", 1, false)?;
    robigo_rtbuiltins::util::check1arg(cx, args, call, "x")?;
    cx.scope(|cx, s| {
        let pos =
            s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::vector::coerce_vector(cx, args.root(0), INTSXP, o))?;
        if pos.bind(cx).needs_rooted_altrep() {
            return Err(robigo_rtbuiltins::util::not_yet(cx, Some(call), "pos.to.env() of a package ALTREP vector"));
        }
        // INTEGER(pos): a compact sequence expanded
        cx.materialize(pos)?;
        let ps: Vec<i32> = pos.bind(cx).as_ints().map(<[i32]>::to_vec).unwrap_or_default();
        if ps.is_empty() {
            return Err(cx.error_call(Some(call), "invalid 'pos' argument"));
        }
        let mut envs = Vec::with_capacity(ps.len());
        for &p in &ps {
            match pos2env(cx, p) {
                Ok(e) => envs.push(s.root(cx, e)),
                Err(m) => return Err(cx.error_call(Some(call), m)),
            }
        }
        if envs.len() == 1 {
            out.set(cx, envs[0].bind(cx));
            return Ok(());
        }
        cx.build(out, |cx| {
            let mut v = cx.alloc_vector::<Ref<'_>>(envs.len())?;
            for (i, e) in envs.iter().enumerate() {
                v.set(i, e.bind(cx));
            }
            Ok(v.finish().into())
        })
    })
}
