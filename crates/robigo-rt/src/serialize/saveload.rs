//! The lazy-load and save/load internals GNU R's build reaches (L4):
//! builtin.c's `makeLazy` (each lazy-load binding a promise of the fetch),
//! saveload.c's `loadInfoFromConn2` (a saved file's serialization header)
//! and the file pair `save.to.file` / `load.from.file` (cmp.R's
//! `cmpfile`/`loadcmp`), in formats 2 and 3. GNU R's version 1 and older
//! formats say they are not implemented yet.
use super::{Format, read, write};
use crate::connections;
use robigo_heap::types::*;
use robigo_rtcore::{Args, Char, Cx, Out, RResult, Ref, Root};

// R: builtin.c:do_makelazy
pub fn do_makelazy(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "makeLazy", 5, true)?;
    let names = args.root(0);
    if names.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid first argument"));
    }
    let (values, expr, eenv, aenv) = (args.root(1), args.root(2), args.root(3), args.root(4));
    if eenv.bind(cx).sexptype() != ENVSXP {
        return Err(cx.error("invalid 'eval.env' argument"));
    }
    if aenv.bind(cx).sexptype() != ENVSXP {
        return Err(cx.error("invalid 'assign.env' argument"));
    }
    let n = names.bind(cx).len().unwrap_or(0);
    // Fast-path: when `expr` is a plain attribute-free LANGSXP call with >= 2
    // cells whose elements are all symbols/NULL (e.g.
    // `lazyLoadDBfetch(key, datafile, compressed, envhook)`), we can clone its
    // shallow cons spine directly in `cx.build` instead of running full
    // recursive `cx.duplicate` on every binding.
    let mut plain_call_len = plain_sym_call_len(cx, expr.bind(cx));
    for i in 0..n {
        cx.scope(|cx, s| {
            let name = robigo_rtbuiltins::text::install_tr_char(cx, s, names, i)?;
            // VECTOR_ELT(values, i)
            let v = values.bind(cx);
            let Some(elt) = v.as_vector::<Ref<'_>>().filter(|_| matches!(v.sexptype(), VECSXP | EXPRSXP)) else {
                let t = robigo_rtbuiltins::util::type2char(v.sexptype());
                return Err(cx.error(&format!("VECTOR_ELT() can only be applied to a 'list', not a '{t}'")));
            };
            if i >= elt.len() {
                let len = elt.len();
                return Err(cx.error(&format!("attempt access index {i}/{len} in VECTOR_ELT")));
            }
            let e = s.root(cx, elt.get(i));
            let vo = s.out(cx);
            let val = vo.root();
            crate::eval::eval(cx, e, eenv, vo)?;
            if !matches!(e.bind(cx).sexptype(), NILSXP | LGLSXP | INTSXP | REALSXP | CPLXSXP | STRSXP | RAWSXP) {
                plain_call_len = plain_sym_call_len(cx, expr.bind(cx));
            }
            let p = s.out(cx);
            let prom = p.root();
            if !cx.any_rtrace()
                && let Some(call_len) = plain_call_len
            {
                cx.build(p, |cx| {
                    let mut cars: [Ref<'_>; 16] = [cx.nil(); 16];
                    let mut cur = expr.bind(cx);
                    for j in 0..call_len {
                        let cell = cur.as_cons().unwrap();
                        cars[j] = if j == 1 { val.bind(cx) } else { cell.car() };
                        cur = cell.cdr();
                    }
                    let mut tail = cx.nil();
                    for j in (1..call_len).rev() {
                        tail = cx.cons(cars[j], tail)?;
                    }
                    let head = cx.lcons(cars[0], tail)?;
                    cx.mk_promise(head, eenv.bind(cx))
                })?;
                return cx.define_var(name, prom, aenv);
            }
            let d = s.out(cx);
            let expr0 = d.root();
            cx.duplicate(expr, d)?;
            // SETCAR(CDR(expr0), val): SETCAR's "bad value" for a call with no
            // second element (CDR is R_NilValue)
            let Some(rest) = expr0.bind(cx).as_cons().map(|c| c.cdr()) else {
                return Err(cx.error("robigo: makeLazy() of an 'expr' that is not a call is not implemented yet"));
            };
            let Some(cell) = Some(rest).filter(|c| c.as_cons().is_some()) else {
                return Err(cx.error("bad value"));
            };
            let cell = s.root(cx, cell);
            cx.set_car(cell, val);
            cx.build(p, |cx| cx.mk_promise(expr0.bind(cx), eenv.bind(cx)))?;
            cx.define_var(name, prom, aenv)
        })?;
    }
    // base's own lazy-load frame: pinned at the boot boundary
    // (robigo-heap's freeze.rs, step 2's (b)). Only from base's loader: it
    // bound names into base before base is locked (a profile cannot: it
    // runs after the locks, and a call binding nothing pins nothing, Sol
    // step 2 r2 S8)
    if n > 0 && !cx.environment_is_locked(aenv)? {
        cx.note_lazy_load_frame(eenv, aenv);
    }
    out.set(cx, cx.nil());
    Ok(())
}

fn plain_sym_call_len(cx: &Cx, expr: Ref<'_>) -> Option<usize> {
    if cx.any_rtrace() || expr.sexptype() != LANGSXP || expr.attrib().is_some_and(|a| a.sexptype() != NILSXP) {
        return None;
    }
    let mut cur = expr;
    let mut len = 0usize;
    while cur.sexptype() != NILSXP {
        if len >= 16 || cur.attrib().is_some_and(|a| a.sexptype() != NILSXP) {
            return None;
        }
        let cell = cur.as_cons()?;
        if len != 1 && !matches!(cell.car().sexptype(), SYMSXP | NILSXP) {
            return None;
        }
        if cell.tag().sexptype() != NILSXP {
            return None;
        }
        len += 1;
        cur = cell.cdr();
    }
    (len >= 2).then_some(len)
}

const MAGICS: [&[u8; 5]; 6] = [b"RDA2\n", b"RDB2\n", b"RDX2\n", b"RDA3\n", b"RDB3\n", b"RDX3\n"];

// R: saveload.c:do_loadFromConn2 (PRIMVAL 1)
pub fn do_load_info_from_conn2(
    cx: &mut Cx,
    call: Root<'_>,
    args: Args<'_>,
    env: Root<'_>,
    out: Out<'_>,
) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "loadInfoFromConn2", 1, true)?;
    load_from_conn2(cx, args, env, out, true)
}

// R: saveload.c:do_loadFromConn2 (PRIMVAL 0)
pub fn do_load_from_conn2(cx: &mut Cx, call: Root<'_>, args: Args<'_>, env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "loadFromConn2", 3, true)?;
    load_from_conn2(cx, args, env, out, false)
}

// R: saveload.c:do_loadFromConn2
fn load_from_conn2(cx: &mut Cx, args: Args<'_>, _env: Root<'_>, out: Out<'_>, info: bool) -> RResult<()> {
    let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(0))?;
    let wasopen = connections::flags(cx, n)?.isopen;
    if !wasopen && !connections::open_with_mode(cx, n, "rb")? {
        return Err(cx.error("cannot open the connection"));
    }
    // an error closes a connection this opened (the context's cend)
    let r = (|| -> RResult<()> {
        let f = connections::flags(cx, n)?;
        if !f.canread {
            return Err(cx.error("connection not open for reading"));
        }
        if f.text {
            return Err(cx.error("can only load() from a binary connection"));
        }
        if !info {
            match args.get(cx, 1).sexptype() {
                NILSXP => return Err(cx.error("use of NULL environment is defunct")),
                ENVSXP => {}
                _ => return Err(cx.error("invalid 'envir' argument")),
            }
        }
        // check magic
        let mut buf = [0u8; 5];
        let count = connections::read_upto(cx, n, &mut buf)?;
        if count == 0 {
            return Err(cx.error("no input is available"));
        }
        if !MAGICS.iter().any(|m| **m == buf) {
            return Err(
                cx.error("the input does not start with a magic number compatible with loading from a connection")
            );
        }
        let st = super::conn_in_stream(cx, n)?;
        if info {
            return read::serialize_info(cx, st, out);
        }
        // R_InitReadItemDepth = R_ReadItemDepth = -verbose: while the depth
        // is at most 0 the reader prints the tags and list positions it reads
        let verbose = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(2))?;
        if verbose == i32::MIN {
            // (-NA_INTEGER overflows in GNU R's C)
            return Err(cx.error("robigo: load(verbose = NA) is not implemented yet"));
        }
        cx.scope(|cx, s| {
            let o = s.out(cx);
            let ans = o.root();
            // R: saveload.c:2488-2493: R_InitReadItemDepth = R_ReadItemDepth = -verbose,
            // restored only on normal return (an error longjmps past the restore, #1094).
            let st_rt = crate::prims::state(cx);
            let old_depth = st_rt.read_item_depth.replace((-verbose, -verbose));
            if verbose == 0 {
                read::unserialize_at::<false>(cx, st, None, None, 0, 0, o)?;
            } else {
                read::unserialize_at::<true>(cx, st, None, None, -verbose, -verbose, o)?;
            }
            restore_to_env(cx, ans, args.root(1), out)?;
            crate::prims::state(cx).read_item_depth.set(old_depth);
            Ok(())
        })
    })();
    if !wasopen {
        connections::close_only(cx, n)?;
    }
    r
}

// R: saveload.c:do_saveToConn
pub fn do_save_to_conn(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "saveToConn", 6, true)?;
    let list = args.root(0);
    if list.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("first argument must be a character vector"));
    }
    let n = robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(1))?;
    connections::with_conn(cx, n, |_| ())?;
    let ascii = robigo_rtbuiltins::util::as_bool2(cx, call, args.root(2))?;
    let version = if args.get(cx, 3).sexptype() == NILSXP {
        default_save_version()
    } else {
        robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(3))?
    };
    if version == i32::MIN || version <= 0 {
        return Err(cx.error("invalid 'version' argument"));
    }
    if version < 2 {
        return Err(cx.error(&format!("cannot save to connections in version {version} format")));
    }
    let source = args.root(4);
    if !matches!(source.bind(cx).sexptype(), NILSXP | ENVSXP) {
        return Err(cx.error("invalid 'environment' argument"));
    }
    let ep = robigo_rtbuiltins::util::as_logical_n(cx, args.get(cx, 5)).0;
    if ep == i32::MIN {
        return Err(cx.error("invalid 'eval.promises' argument"));
    }
    let wasopen = connections::flags(cx, n)?.isopen;
    if !wasopen && !connections::open_with_mode(cx, n, "wb")? {
        return Err(cx.error("cannot open the connection"));
    }
    // an error closes a connection this opened (the context's cend)
    let r = (|| -> RResult<()> {
        let f = connections::flags(cx, n)?;
        if !f.canwrite {
            return Err(cx.error("connection not open for writing"));
        }
        // (asBool2: ascii is never NA here, so never the asciihex format)
        let (magic, fmt) = if ascii {
            (b'A', Format::Ascii)
        } else {
            if f.text {
                return Err(cx.error("cannot save XDR format to a text-mode connection"));
            }
            (b'X', Format::Xdr)
        };
        // (a version above 3 writes its magic number, then R_Serialize refuses it)
        // magic[3] = (char)('0' + version): a NUL there ends the C string
        let magic = [b'R', b'D', magic, b'0'.wrapping_add(version as u8), b'\n'];
        let magic = &magic[..magic.iter().position(|&b| b == 0).unwrap_or(5)];
        if f.text {
            // Rconn_printf(con, "%s", magic)
            connections::printf_write(cx, n, magic)?;
        } else {
            connections::write_all(cx, n, magic, "error writing to connection")?;
        }
        cx.scope(|cx, s| {
            let len = list.bind(cx).len().unwrap_or(0);
            let o = s.out(cx);
            let head = o.root();
            // allocList(len)
            cx.build(o, |cx| {
                let mut l = cx.nil();
                for _ in 0..len {
                    l = cx.cons(cx.nil(), l)?;
                }
                Ok(l)
            })?;
            let t = s.root(cx, head.bind(cx));
            for j in 0..len {
                cx.scope(|cx, s| {
                    let tag = robigo_rtbuiltins::text::install_tr_char(cx, s, list, j)?;
                    let cell = s.root(cx, t.bind(cx));
                    cx.set_tag(cell, tag);
                    // SETCAR(t, R_findVar(TAG(t), source)), then the lookup
                    // again (an active binding runs twice)
                    let fo = s.out(cx);
                    let first = fo.root();
                    cx.find_var(tag, source, fo)?;
                    cx.set_car(cell, first);
                    let vo = s.out(cx);
                    let v = vo.root();
                    cx.find_var(tag, source, vo)?;
                    if v.bind(cx).sexp() == cx.unbound().sexp() {
                        // R: EncodeChar(PRINTNAME(TAG(t)))
                        let name = cx.encode_sym_name(tag.bind(cx).as_sym().unwrap());
                        return Err(cx.error(&format!("object '{name}' not found")));
                    }
                    if ep != 0 && v.bind(cx).sexptype() == PROMSXP {
                        let fo = s.out(cx);
                        let fv = fo.root();
                        crate::eval::eval(cx, v, source, fo)?;
                        cx.set_car(cell, fv);
                    } else {
                        cx.set_car(cell, v);
                    }
                    Ok(())
                })?;
                t.replace_with(cx, |cx| Ok(t.bind(cx).as_cons().unwrap().cdr()))?;
            }
            super::serialize_to_conn(cx, n, head, fmt, version, None)
        })
    })();
    if !wasopen {
        connections::close_only(cx, n)?;
    }
    r?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: saveload.c:RestoreToEnv
fn restore_to_env(cx: &mut Cx, ans: Root<'_>, aenv: Root<'_>, out: Out<'_>) -> RResult<()> {
    // R: objects.c:R_seemsOldStyleS4Object
    fn old_style_s4(x: Ref<'_>) -> bool {
        use robigo_rtbuiltins::attrib::get_value;
        if !x.is_object() || x.is_s4() {
            return false;
        }
        get_value(x, b"class").is_some_and(|k| k.len() == Some(1) && get_value(k, b"package").is_some())
    }
    let old_style = |cx: &mut Cx, name: &[u8]| -> RResult<()> {
        let n = String::from_utf8_lossy(name).into_owned();
        cx.warning_call(None, &format!("'{n}' looks like a pre-2.4.0 S4 object: please recreate it"))
    };
    // allow ans to be a vector-style list
    if ans.bind(cx).sexptype() == VECSXP {
        return cx.scope(|cx, s| {
            // getAttrib(ans, R_NamesSymbol): a 1-d array's dimnames[[1]] too
            let nm = robigo_rtbuiltins::attrib::names(ans.bind(cx)).unwrap_or(cx.nil());
            let names = s.root(cx, nm);
            let len = ans.bind(cx).len().unwrap_or(0);
            if names.bind(cx).sexptype() != STRSXP || names.bind(cx).len() != Some(len) {
                return Err(cx.error("not a valid named list"));
            }
            for i in 0..len {
                cx.scope(|cx, s| {
                    let sym = robigo_rtbuiltins::text::install_tr_char(cx, s, names, i)?;
                    let obj = s.root(cx, ans.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                    cx.define_var(sym, obj, aenv)?;
                    if !old_style_s4(obj.bind(cx)) {
                        return Ok(());
                    }
                    // CHAR(STRING_ELT(names, i))
                    let name = names.bind(cx).as_vector::<Char<'_>>().unwrap().get(i).bytes().to_vec();
                    old_style(cx, &name)
                })?;
            }
            out.set(cx, names.bind(cx));
            Ok(())
        });
    }
    if !matches!(ans.bind(cx).sexptype(), NILSXP | LISTSXP) {
        return Err(cx.error("loaded data is not in pair list form"));
    }
    let mut cells = 0;
    let mut a = ans.bind(cx);
    while let Some(c) = a.as_cons() {
        if c.tag().as_sym().is_none() {
            return Err(cx.error("robigo: load() of a pairlist with an untagged element is not implemented yet"));
        }
        cells += 1;
        a = c.cdr();
    }
    cx.build(out, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(cells)?;
        let mut a = ans.bind(cx);
        for i in 0..cells {
            let c = a.as_cons().unwrap();
            v.set(i, c.tag().as_sym().unwrap().name(cx));
            a = c.cdr();
        }
        Ok(v.finish().into())
    })?;
    cx.scope(|cx, s| {
        let cell = s.root(cx, ans.bind(cx));
        let tag = s.root(cx, cx.nil());
        let car = s.root(cx, cx.nil());
        for _ in 0..cells {
            tag.replace_with(cx, |cx| Ok(cell.bind(cx).as_cons().unwrap().tag()))?;
            car.replace_with(cx, |cx| Ok(cell.bind(cx).as_cons().unwrap().car()))?;
            cell.replace_with(cx, |cx| Ok(cell.bind(cx).as_cons().unwrap().cdr()))?;
            cx.define_var(tag, car, aenv)?;
            if old_style_s4(car.bind(cx)) {
                let name = tag.bind(cx).as_sym().unwrap().name(cx).bytes().to_vec();
                old_style(cx, &name)?;
            }
        }
        Ok(())
    })
}

/// `isValidString(x)`: a non-empty character vector.
fn valid_string(x: Ref<'_>) -> bool {
    x.as_vector::<Char<'_>>().is_some_and(|v| !v.is_empty())
}

/// `isValidStringF(x)`: a character vector whose first string is not
/// empty (NA's "NA" is not).
fn valid_string_f(x: Ref<'_>) -> bool {
    x.as_vector::<Char<'_>>().is_some_and(|v| !v.is_empty() && !v.get(0).bytes().is_empty())
}

// R: sysutils.c:RC_fopen
fn rc_name(cx: &mut Cx, x: Root<'_>) -> RResult<Option<std::path::PathBuf>> {
    if x.bind(cx).as_vector::<Char<'_>>().unwrap().get(0) == cx.na_string() {
        return Ok(None);
    }
    let name = {
        let c = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
        robigo_rtbuiltins::text::to_native_fp(robigo_rtbuiltins::coerce::text(c), cx.locale()).map(|b| b.into_owned())
    };
    let name = name.map_err(|m| cx.error(&m))?;
    let e = connections::r_expand_file_name(cx, &name)?;
    Ok(Some(robigo_rtcore::clib::path_from_bytes(&e).into_owned()))
}

/// `defaultSaveVersion()`: `R_DEFAULT_SAVE_VERSION` when it is 2 or 3,
/// else 3, read once (GNU R's static).
// R: saveload.c:defaultSaveVersion
fn default_save_version() -> i32 {
    static DFLT: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    *robigo_heap::once_excluding_fork(&DFLT, || {
        robigo_inputs::var_os("R_DEFAULT_SAVE_VERSION")
            .map(|v| super::atoi(v.as_encoded_bytes()))
            .filter(|v| matches!(v, 2 | 3))
            .unwrap_or(3)
    })
}

// R: saveload.c:R_SaveToFileV (formats 2 and 3; version 1 refused before open)
fn r_save_to_file_v(cx: &mut Cx, obj: Root<'_>, mut fp: std::fs::File, ascii: bool, version: i32) -> RResult<()> {
    let (magic, fmt) = match (ascii, version == 2) {
        (true, true) => (b"RDA2\n", Format::Ascii),
        (true, false) => (b"RDA3\n", Format::Ascii),
        (false, true) => (b"RDX2\n", Format::Xdr),
        (false, false) => (b"RDX3\n", Format::Xdr),
    };
    let bytes = write::serialize(cx, obj, super::stream::OutStream::new(fmt, version), None)?;
    use std::io::Write;
    if fp.write_all(magic).and_then(|_| fp.write_all(&bytes)).is_err() {
        return Err(cx.error("write failed"));
    }
    Ok(())
}

// R: saveload.c:R_LoadFromFile, R_ReadMagic
fn r_load_from_file(cx: &mut Cx, mut fp: std::fs::File, out: Out<'_>) -> RResult<()> {
    let mut data = Vec::new();
    use std::io::Read;
    let _ = fp.read_to_end(&mut data);
    drop(fp);
    if data.len() < 5 {
        return Err(cx.error(if data.is_empty() {
            "restore file may be empty -- no data loaded"
        } else {
            "bad restore file magic number (file may be corrupted) -- no data loaded"
        }));
    }
    let fmt = match &data[..5] {
        b"RDA2\n" | b"RDA3\n" => Format::Ascii,
        b"RDB2\n" | b"RDB3\n" => Format::Binary,
        b"RDX2\n" | b"RDX3\n" => Format::Xdr,
        b"RDA1\n" | b"RDB1\n" | b"RDX1\n" => {
            return Err(cx.error("robigo: load.from.file() of a version 1 file is not implemented yet"));
        }
        m if m.starts_with(b"RD") => {
            return Err(cx.error("restore file may be from a newer version of R -- no data loaded"));
        }
        m => {
            // the digits of a version 1.0-1.3 file's number
            let d = |b: u8| (b as i32 - b'0' as i32) % 10;
            let num = d(m[3]) + 10 * d(m[2]) + 100 * d(m[1]) + 1000 * d(m[0]);
            if matches!(num, 1971 | 1972 | 1975 | 1976 | 1977) {
                return Err(cx.error("robigo: load.from.file() of a file from R before 1.4.0 is not implemented yet"));
            }
            return Err(cx.error("bad restore file magic number (file may be corrupted) -- no data loaded"));
        }
    };
    data.drain(..5);
    let mut st = super::stream::InStream::file(data);
    st.fmt = fmt;
    read::unserialize(cx, st, None, out)
}

// R: saveload.c:do_savefile, R_SaveToFileV
pub fn do_savefile(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "save.to.file", 4, true)?;
    if !valid_string_f(args.get(cx, 1)) {
        return Err(cx.error("'file' must be non-empty string"));
    }
    let ascii = args.get(cx, 2);
    if ascii.sexptype() != LGLSXP {
        return Err(cx.error("'ascii' must be logical"));
    }
    // INTEGER(ascii)[0] (NA is not 0)
    let ascii = match ascii.view() {
        robigo_rtcore::View::Lgl(v) if !v.is_empty() => v.get(0).0 != 0,
        _ => return Err(cx.error("robigo: save.to.file() with an empty 'ascii' is not implemented yet")),
    };
    let version = if args.get(cx, 3).sexptype() == NILSXP {
        default_save_version()
    } else {
        robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(3))?
    };
    if version == i32::MIN || version <= 0 {
        return Err(cx.error("invalid 'version' argument"));
    }
    // (refused before the open, which would empty the file)
    if version == 1 {
        return Err(cx.error("robigo: save.to.file(version = 1) is not implemented yet"));
    }
    let path = rc_name(cx, args.root(1))?;
    let Some(Ok(fp)) = path.map(robigo_inputs::create) else {
        return Err(cx.error("unable to open 'file'"));
    };
    r_save_to_file_v(cx, args.root(0), fp, ascii, version)?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: saveload.c:do_loadfile, R_LoadFromFile, R_ReadMagic
pub fn do_loadfile(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "load.from.file", 1, true)?;
    cx.scope(|cx, s| {
        let file =
            s.capture(cx, |cx, o| robigo_rtbuiltins::coerce::vector::coerce_vector(cx, args.root(0), STRSXP, o))?;
        if !valid_string_f(file.bind(cx)) {
            return Err(cx.error("bad file name"));
        }
        let path = rc_name(cx, file)?;
        // R: saveload.c:do_loadfile opens with R_fopen(fn, "rb"), which
        // succeeds on a directory on Unix; the subsequent fread returns 0,
        // so R_ReadMagic sees 0 bytes ("restore file may be empty").
        let Some(Ok(fp)) = path.map(robigo_inputs::open) else {
            return Err(cx.error("unable to open 'file'"));
        };
        r_load_from_file(cx, fp, out)
    })
}

// R: saveload.c:do_save
pub fn do_save(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "save", 6, true)?;
    let list = args.root(0);
    if list.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("first argument must be a character vector"));
    }
    if !valid_string_f(args.get(cx, 1)) {
        return Err(cx.error("'file' must be non-empty string"));
    }
    if args.get(cx, 2).sexptype() != LGLSXP {
        return Err(cx.error("'ascii' must be logical"));
    }
    let version = if args.get(cx, 3).sexptype() == NILSXP {
        default_save_version()
    } else {
        robigo_rtbuiltins::coerce::vector::as_integer_warn(cx, args.root(3))?
    };
    if version == i32::MIN || version <= 0 {
        return Err(cx.error("invalid 'version' argument"));
    }
    let source = args.root(4);
    if !matches!(source.bind(cx).sexptype(), NILSXP | ENVSXP) {
        return Err(cx.error("invalid 'environment' argument"));
    }
    let ep = robigo_rtbuiltins::util::as_logical_n(cx, args.get(cx, 5)).0;
    if ep == i32::MIN {
        return Err(cx.error("invalid 'eval.promises' argument"));
    }
    // INTEGER(CADDR(args))[0] (NA is not 0)
    let ascii = match args.get(cx, 2).view() {
        robigo_rtcore::View::Lgl(v) if !v.is_empty() => v.get(0).0 != 0,
        _ => return Err(cx.error("robigo: save.to.file() with an empty 'ascii' is not implemented yet")),
    };
    // (refused before the open, which would empty the file)
    if version == 1 {
        return Err(cx.error("robigo: save.to.file(version = 1) is not implemented yet"));
    }
    let file = args.root(1);
    let path = rc_name(cx, file)?;
    let fp = match path.map(robigo_inputs::create) {
        Some(Ok(fp)) => fp,
        Some(Err(e)) => {
            let cfile =
                String::from_utf8_lossy(file.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes()).into_owned();
            return Err(cx.error(&format!("cannot open file '{cfile}': {}", connections::strerror(&e))));
        }
        None => {
            let cfile =
                String::from_utf8_lossy(file.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes()).into_owned();
            let ok_err = std::io::Error::from_raw_os_error(0);
            return Err(cx.error(&format!("cannot open file '{cfile}': {}", connections::strerror(&ok_err))));
        }
    };
    // `fp` is an RAII `std::fs::File`, so any error below closes it cleanly
    // (matching GNU R's `cntxt.cend = &saveload_cleanup`).
    cx.scope(|cx, s| {
        let len = list.bind(cx).len().unwrap_or(0);
        let o = s.out(cx);
        let head = o.root();
        cx.build(o, |cx| {
            let mut l = cx.nil();
            for _ in 0..len {
                l = cx.cons(cx.nil(), l)?;
            }
            Ok(l)
        })?;
        let t = s.root(cx, head.bind(cx));
        for j in 0..len {
            cx.scope(|cx, s| {
                let tag = robigo_rtbuiltins::text::install_tr_char(cx, s, list, j)?;
                let cell = s.root(cx, t.bind(cx));
                cx.set_tag(cell, tag);
                let vo = s.out(cx);
                let v = vo.root();
                cx.find_var(tag, source, vo)?;
                if v.bind(cx).sexp() == cx.unbound().sexp() {
                    let name = cx.encode_sym_name(tag.bind(cx).as_sym().unwrap());
                    return Err(cx.error(&format!("object '{name}' not found")));
                }
                if ep != 0 && v.bind(cx).sexptype() == PROMSXP {
                    let fo = s.out(cx);
                    let fv = fo.root();
                    crate::eval::eval(cx, v, source, fo)?;
                    cx.set_car(cell, fv);
                } else {
                    cx.set_car(cell, v);
                }
                Ok(())
            })?;
            t.replace_with(cx, |cx| Ok(t.bind(cx).as_cons().unwrap().cdr()))?;
        }
        r_save_to_file_v(cx, head, fp, ascii, version)
    })?;
    out.set(cx, cx.nil());
    Ok(())
}

// R: saveload.c:do_load, R_LoadSavedData
pub fn do_load(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "load", 2, true)?;
    let fname = args.root(0);
    if !valid_string(fname.bind(cx)) {
        return Err(cx.error("first argument must be a file name"));
    }
    let aenv = args.root(1);
    match aenv.bind(cx).sexptype() {
        NILSXP => return Err(cx.error("use of NULL environment is defunct")),
        ENVSXP => {}
        _ => return Err(cx.error("invalid 'envir' argument")),
    }
    let path = rc_name(cx, fname)?;
    let Some(Ok(fp)) = path.map(robigo_inputs::open) else {
        return Err(cx.error("unable to open file"));
    };
    // `fp` is closed inside `r_load_from_file` (and on any error via Drop,
    // matching GNU R's `cntxt.cend = &saveload_cleanup`).
    cx.scope(|cx, s| {
        let o = s.out(cx);
        let ans = o.root();
        r_load_from_file(cx, fp, o)?;
        restore_to_env(cx, ans, aenv, out)
    })
}

#[cfg(test)]
mod tests {
    use robigo_rtcore::{OwnedIsolate, Ref, View};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn test_temp_dir_and_pid() -> (PathBuf, u32) {
        #[cfg(target_os = "wasi")]
        {
            (PathBuf::from("/tmp"), 0u32)
        }
        #[cfg(not(target_os = "wasi"))]
        {
            (std::env::temp_dir(), std::process::id())
        }
    }

    struct TempFile(PathBuf);

    impl TempFile {
        fn new(tag: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let (dir, pid) = test_temp_dir_and_pid();
            let p = dir.join(format!("robigo_saveload_test_{pid}_{n}_{tag}.RData"));
            let _ = std::fs::remove_file(&p);
            TempFile(p)
        }

        fn r_str(&self) -> String {
            self.0.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"")
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn new_iso() -> OwnedIsolate {
        let mut iso = OwnedIsolate::new();
        crate::install(iso.cx());
        iso
    }

    fn eval_str(iso: &mut OwnedIsolate, src: &str) -> Result<(String, bool), String> {
        let cx = iso.cx();
        cx.scope(|cx, s| {
            let ex = s.out(cx);
            let exr = ex.root();
            if let Err(e) = crate::lower::parse(cx, src, ex) {
                let (v, _, _) = cx.exit_objects(&e);
                let msg = match v.as_vector::<robigo_rtcore::Char<'_>>() {
                    Some(sv) if sv.len() == 1 => String::from_utf8_lossy(sv.get(0).bytes()).into_owned(),
                    _ => format!("<parse exit {:?}>", cx.exit_info(&e)),
                };
                cx.resolve_exit(e, None);
                return Err(msg);
            }
            let n = exr.bind(cx).as_vector::<Ref<'_>>().unwrap().len();
            let g = s.root(cx, cx.global_env());
            let base = s.root(cx, cx.base_env());
            let mut last_desc = String::new();
            let mut vis = true;
            for i in 0..n {
                let e = s.root(cx, exr.bind(cx).as_vector::<Ref<'_>>().unwrap().get(i));
                let out = s.out(cx);
                let v = out.root();
                let mut err_msg = None;
                let done = cx
                    .toplevel(g, base, |cx| match crate::eval(cx, e, g, out) {
                        Ok(()) => {
                            vis = cx.visible();
                            Ok(())
                        }
                        Err(err) => {
                            let (ev, _, _) = cx.exit_objects(&err);
                            err_msg = Some(match ev.as_vector::<robigo_rtcore::Char<'_>>() {
                                Some(sv) if sv.len() == 1 => String::from_utf8_lossy(sv.get(0).bytes()).into_owned(),
                                _ => format!("<exit {:?}>", cx.exit_info(&err)),
                            });
                            Err(err)
                        }
                    })
                    .expect("an exit that passed the top level");
                if !done {
                    return Err(err_msg.unwrap_or_default());
                }
                last_desc = match v.bind(cx).view() {
                    View::Null => "NULL".to_string(),
                    View::Str(sv) => (0..sv.len())
                        .map(|j| String::from_utf8_lossy(sv.get(j).bytes()).into_owned())
                        .collect::<Vec<_>>()
                        .join(","),
                    View::Int(iv) => (0..iv.len()).map(|j| iv.get(j).to_string()).collect::<Vec<_>>().join(","),
                    View::Real(rv) => (0..rv.len()).map(|j| rv.get(j).to_string()).collect::<Vec<_>>().join(","),
                    View::Lgl(lv) => (0..lv.len()).map(|j| lv.get(j).0.to_string()).collect::<Vec<_>>().join(","),
                    _ => format!("type:{}", v.bind(cx).sexptype()),
                };
            }
            Ok((last_desc, vis))
        })
    }

    #[test]
    fn save_load_roundtrip_binary_and_ascii_v2_v3() {
        let mut iso = new_iso();
        eval_str(
            &mut iso,
            r#"
            src <- .Internal(new.env(TRUE, emptyenv(), 29L))
            src$a <- 42L
            src$b <- c(1.5, 2.5)
            src$s <- c("hello", "world")
            src$n <- NULL
            "#,
        )
        .unwrap();

        let cases: &[(&str, &str, &[u8; 5])] = &[
            ("FALSE", "NULL", b"RDX3\n"),
            ("FALSE", "3L", b"RDX3\n"),
            ("FALSE", "2L", b"RDX2\n"),
            ("TRUE", "3L", b"RDA3\n"),
            ("TRUE", "2L", b"RDA2\n"),
        ];

        for (idx, &(ascii, ver, expected_magic)) in cases.iter().enumerate() {
            let f = TempFile::new(&format!("rt_{idx}"));
            let fp = f.r_str();
            let (save_res, save_vis) = eval_str(
                &mut iso,
                &format!(r#".Internal(save(c("a", "b", "s", "n"), "{fp}", {ascii}, {ver}, src, TRUE))"#),
            )
            .unwrap();
            assert_eq!(save_res, "NULL");
            assert!(!save_vis, "save() must be invisible (eval = 111)");

            let raw = std::fs::read(&f.0).unwrap();
            assert_eq!(&raw[..5], expected_magic, "magic mismatch for ascii={ascii} ver={ver}");

            eval_str(&mut iso, "dst <- .Internal(new.env(TRUE, emptyenv(), 29L))").unwrap();
            let (loaded, load_vis) = eval_str(&mut iso, &format!(r#".Internal(load("{fp}", dst))"#)).unwrap();
            assert_eq!(loaded, "a,b,s,n");
            assert!(!load_vis, "load() must be invisible (eval = 111)");
            assert_eq!(eval_str(&mut iso, "dst$a").unwrap().0, "42");
            assert_eq!(eval_str(&mut iso, "dst$b").unwrap().0, "1.5,2.5");
            assert_eq!(eval_str(&mut iso, "dst$s").unwrap().0, "hello,world");
            assert_eq!(eval_str(&mut iso, "dst$n").unwrap().0, "NULL");
        }
    }

    #[test]
    fn save_load_eval_promises_true_and_false() {
        let mut iso = new_iso();
        let f_true = TempFile::new("prom_true");
        let f_false = TempFile::new("prom_false");
        let fp_t = f_true.r_str();
        let fp_f = f_false.r_str();

        // eval.promises = TRUE evaluates the promise and saves the value.
        eval_str(
            &mut iso,
            r#"
            hits <- 0L
            e1 <- .Internal(new.env(TRUE, globalenv(), 29L))
            .Internal(delayedAssign("p", quote({ hits <<- hits + 1L; 99L }), e1, e1))
            "#,
        )
        .unwrap();
        assert_eq!(eval_str(&mut iso, "hits").unwrap().0, "0");
        eval_str(&mut iso, &format!(r#".Internal(save("p", "{fp_t}", FALSE, 3L, e1, TRUE))"#)).unwrap();
        assert_eq!(eval_str(&mut iso, "hits").unwrap().0, "1");

        eval_str(&mut iso, "d1 <- .Internal(new.env(TRUE, emptyenv(), 29L))").unwrap();
        eval_str(&mut iso, &format!(r#".Internal(load("{fp_t}", d1))"#)).unwrap();
        assert_eq!(eval_str(&mut iso, "d1$p").unwrap().0, "99");
        assert_eq!(eval_str(&mut iso, "hits").unwrap().0, "1");

        // eval.promises = FALSE does NOT evaluate the promise during save.
        eval_str(
            &mut iso,
            r#"
            e2 <- .Internal(new.env(TRUE, globalenv(), 29L))
            .Internal(delayedAssign("boom", quote(.Internal(stop(TRUE, "evaluated!"))), e2, e2))
            "#,
        )
        .unwrap();
        eval_str(&mut iso, &format!(r#".Internal(save("boom", "{fp_f}", FALSE, 3L, e2, FALSE))"#)).unwrap();

        eval_str(&mut iso, "d2 <- .Internal(new.env(TRUE, globalenv(), 29L))").unwrap();
        eval_str(&mut iso, &format!(r#".Internal(load("{fp_f}", d2))"#)).unwrap();
        let err = eval_str(&mut iso, "d2$boom").unwrap_err();
        assert!(err.contains("evaluated!"), "expected restored promise to evaluate on access, got: {err}");
    }

    #[test]
    fn save_arg_validation_order_before_opening_file() {
        let mut iso = new_iso();
        let f = TempFile::new("never_created");
        let fp = f.r_str();
        eval_str(&mut iso, "e <- .Internal(new.env(TRUE, emptyenv(), 29L)); e$x <- 1L").unwrap();

        let bad_cases = [
            (
                format!(r#".Internal(save(1L, "{fp}", FALSE, NULL, e, TRUE))"#),
                "first argument must be a character vector",
            ),
            (r#".Internal(save("x", "", FALSE, NULL, e, TRUE))"#.to_string(), "'file' must be non-empty string"),
            (
                r#".Internal(save("x", .Internal(vector("character", 0L)), FALSE, NULL, e, TRUE))"#.to_string(),
                "'file' must be non-empty string",
            ),
            (format!(r#".Internal(save("x", "{fp}", 1L, NULL, e, TRUE))"#), "'ascii' must be logical"),
            (format!(r#".Internal(save("x", "{fp}", FALSE, 0L, e, TRUE))"#), "invalid 'version' argument"),
            (format!(r#".Internal(save("x", "{fp}", FALSE, -2L, e, TRUE))"#), "invalid 'version' argument"),
            (format!(r#".Internal(save("x", "{fp}", FALSE, NA_integer_, e, TRUE))"#), "invalid 'version' argument"),
            (format!(r#".Internal(save("x", "{fp}", FALSE, NULL, 123L, TRUE))"#), "invalid 'environment' argument"),
            (format!(r#".Internal(save("x", "{fp}", FALSE, NULL, e, NA))"#), "invalid 'eval.promises' argument"),
        ];
        for (code, expected) in bad_cases {
            let err = eval_str(&mut iso, &code).unwrap_err();
            assert_eq!(err, expected, "for `{code}`");
            assert!(!f.0.exists(), "file must not be created when arg validation fails for `{code}`");
        }

        // Empty list with NULL environment succeeds and round-trips to character(0).
        let f_empty = TempFile::new("empty_null_env");
        let fp_e = f_empty.r_str();
        eval_str(
            &mut iso,
            &format!(r#".Internal(save(.Internal(vector("character", 0L)), "{fp_e}", FALSE, NULL, NULL, TRUE))"#),
        )
        .unwrap();
        eval_str(&mut iso, "d <- .Internal(new.env(TRUE, emptyenv(), 29L))").unwrap();
        assert_eq!(eval_str(&mut iso, &format!(r#".Internal(load("{fp_e}", d))"#)).unwrap().0, "");

        // Non-empty list with NULL environment errors on findVar.
        let f_null = TempFile::new("null_env_err");
        let fp_n = f_null.r_str();
        let err =
            eval_str(&mut iso, &format!(r#".Internal(save("x", "{fp_n}", FALSE, NULL, NULL, TRUE))"#)).unwrap_err();
        assert_eq!(err, "use of NULL environment is defunct");

        // Missing object in env.
        let f_miss = TempFile::new("missing_obj");
        let fp_m = f_miss.r_str();
        let err = eval_str(&mut iso, &format!(r#".Internal(save("no_such_obj", "{fp_m}", FALSE, NULL, e, TRUE))"#))
            .unwrap_err();
        assert_eq!(err, "object 'no_such_obj' not found");

        // Unopenable path formats filename + strerror.
        let bad_path = test_temp_dir_and_pid().0.join("robigo_nonexistent_dir_xyz/file.RData");
        let bp = bad_path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        let err = eval_str(&mut iso, &format!(r#".Internal(save("x", "{bp}", FALSE, NULL, e, TRUE))"#)).unwrap_err();
        assert!(err.starts_with(&format!("cannot open file '{bp}': ")), "got: {err}");
    }

    #[test]
    fn load_arg_validation_and_error_messages() {
        let mut iso = new_iso();
        eval_str(&mut iso, "e <- .Internal(new.env(TRUE, emptyenv(), 29L))").unwrap();

        assert_eq!(eval_str(&mut iso, ".Internal(load(123L, e))").unwrap_err(), "first argument must be a file name");
        assert_eq!(
            eval_str(&mut iso, r#".Internal(load(.Internal(vector("character", 0L)), e))"#).unwrap_err(),
            "first argument must be a file name"
        );
        // Environment validation happens BEFORE opening the file.
        assert_eq!(
            eval_str(&mut iso, r#".Internal(load("/definitely/does/not/exist.RData", NULL))"#).unwrap_err(),
            "use of NULL environment is defunct"
        );
        assert_eq!(
            eval_str(&mut iso, r#".Internal(load("/definitely/does/not/exist.RData", 123L))"#).unwrap_err(),
            "invalid 'envir' argument"
        );
        // Missing file, empty string, and NA_character_ all report bare "unable to open file".
        assert_eq!(
            eval_str(&mut iso, r#".Internal(load("/definitely/does/not/exist.RData", e))"#).unwrap_err(),
            "unable to open file"
        );
        assert_eq!(eval_str(&mut iso, r#".Internal(load("", e))"#).unwrap_err(), "unable to open file");
        assert_eq!(eval_str(&mut iso, r#".Internal(load(NA_character_, e))"#).unwrap_err(), "unable to open file");

        // Empty, corrupt, and newer-version files.
        let f_empty = TempFile::new("empty");
        std::fs::write(&f_empty.0, b"").unwrap();
        assert_eq!(
            eval_str(&mut iso, &format!(r#".Internal(load("{}", e))"#, f_empty.r_str())).unwrap_err(),
            "restore file may be empty -- no data loaded"
        );

        let f_bad = TempFile::new("corrupt");
        std::fs::write(&f_bad.0, b"NOTRDdata").unwrap();
        assert_eq!(
            eval_str(&mut iso, &format!(r#".Internal(load("{}", e))"#, f_bad.r_str())).unwrap_err(),
            "bad restore file magic number (file may be corrupted) -- no data loaded"
        );

        let f_new = TempFile::new("toonew");
        std::fs::write(&f_new.0, b"RDX9\n").unwrap();
        assert_eq!(
            eval_str(&mut iso, &format!(r#".Internal(load("{}", e))"#, f_new.r_str())).unwrap_err(),
            "restore file may be from a newer version of R -- no data loaded"
        );
    }

    #[test]
    fn load_old_style_s4_warns_with_nil_call() {
        let mut iso = new_iso();
        let f = TempFile::new("old_s4");
        let fp = f.r_str();
        eval_str(
            &mut iso,
            &format!(
                r#"
                src <- .Internal(new.env(TRUE, emptyenv(), 29L))
                cls <- "OldS4"
                attr(cls, "package") <- "mypkg"
                obj <- 1L
                class(obj) <- cls
                src$obj <- obj
                .Internal(save("obj", "{fp}", FALSE, 3L, src, TRUE))
                dst <- .Internal(new.env(TRUE, emptyenv(), 29L))
                "#
            ),
        )
        .unwrap();

        let (res, _) = eval_str(
            &mut iso,
            &format!(
                r#"
                seen_msg <- ""
                seen_call_null <- FALSE
                .Internal(assign(".signalSimpleWarning", function(msg, call) {{
                    seen_msg <<- msg
                    seen_call_null <<- is.null(call)
                }}, baseenv(), FALSE))
                .Internal(load("{fp}", dst))
                .Internal(paste0(list(seen_msg, "|", seen_call_null), NULL, FALSE))
                "#
            ),
        )
        .unwrap();
        assert_eq!(res, "'obj' looks like a pre-2.4.0 S4 object: please recreate it|TRUE");
    }

    #[test]
    fn load_reads_named_vecsxp_saved_with_save_to_file() {
        let mut iso = new_iso();
        let f = TempFile::new("vecsxp");
        let fp = f.r_str();
        eval_str(
            &mut iso,
            &format!(
                r#"
                x <- list(alpha = 10L, beta = "hi")
                .Internal(save.to.file(x, "{fp}", FALSE, 3L))
                dst <- .Internal(new.env(TRUE, emptyenv(), 29L))
                "#
            ),
        )
        .unwrap();
        let (names, vis) = eval_str(&mut iso, &format!(r#".Internal(load("{fp}", dst))"#)).unwrap();
        assert_eq!(names, "alpha,beta");
        assert!(!vis);
        assert_eq!(eval_str(&mut iso, "dst$alpha").unwrap().0, "10");
        assert_eq!(eval_str(&mut iso, "dst$beta").unwrap().0, "hi");
    }
}
