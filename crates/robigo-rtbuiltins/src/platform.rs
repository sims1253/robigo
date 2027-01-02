use crate::attrib::{Attr, Attrs};
use robigo_rtcore::clib::{self, Glob, GlobRes, os_bytes, path_from_bytes};
use robigo_rtcore::types::*;
use robigo_rtcore::{Args, Char, Cx, Encoding, Lgl, Out, RResult, RSym, Root};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

pub(crate) const R_PATH_MAX: usize = 4096;

const COPY_BUF_SIZE: usize = 65536;

pub(crate) fn strerror(e: &std::io::Error) -> String {
    robigo_rtcore::clib::strerror(e)
}

// R: sys-unix.c:R_ExpandFileName_unix
fn expand_file_name_unix(s: &[u8]) -> (Vec<u8>, Option<String>) {
    if s.first() != Some(&b'~') {
        return (s.to_vec(), None);
    }
    let slash = s[1..].iter().position(|&c| c == b'/').map(|k| k + 1);
    let user = &s[1..slash.unwrap_or(s.len())];
    let home: Option<Vec<u8>> = if user.is_empty() {
        match robigo_inputs::var_os("HOME") {
            Some(h) if !h.is_empty() => Some(os_bytes(h.as_os_str()).to_vec()),
            _ => clib::passwd_home(None),
        }
    } else {
        clib::passwd_home(Some(user))
    };
    let Some(home) = home else { return (s.to_vec(), None) };
    match slash {
        None => (home, None),
        Some(k) => {
            let mut v = home;
            v.push(b'/');
            v.extend_from_slice(&s[k + 1..]);
            if v.len() >= R_PATH_MAX {
                let msg =
                    format!("expanded path length {} would be too long for\n{}\n", v.len(), String::from_utf8_lossy(s));
                return (s.to_vec(), Some(msg));
            }
            (v, None)
        }
    }
}

// R: readline's tilde.c:tilde_expand_word
fn tilde_expand_word(s: &[u8]) -> Vec<u8> {
    if s.first() != Some(&b'~') {
        return s.to_vec();
    }
    let user_len = s[1..].iter().position(|&c| c == b'/').map_or(s.len(), |k| k + 1);
    let home = if user_len == 1 {
        match robigo_inputs::var_os("HOME") {
            Some(h) => Some(os_bytes(h.as_os_str()).to_vec()),
            None => clib::passwd_home(None),
        }
        .unwrap_or_default()
    } else {
        match clib::passwd_home(Some(&s[1..user_len])) {
            Some(h) => h,
            None => return s.to_vec(),
        }
    };
    [&home[..], &s[user_len..]].concat()
}

// R: sys-std.c:R_ExpandFileName_readline
fn expand_file_name_readline(s: &[u8]) -> (Vec<u8>, Option<String>) {
    let mut v = tilde_expand_word(s);
    if v.len() >= R_PATH_MAX {
        let msg = format!("expanded path length {} would be too long for\n{}\n", v.len(), String::from_utf8_lossy(s));
        v.truncate(R_PATH_MAX - 1);
        return (v, Some(msg));
    }
    (v, None)
}

// R: sys-unix.c:R_ExpandFileName
pub(crate) fn r_expand_file_name(cx: &mut Cx, name: &[u8]) -> RResult<Vec<u8>> {
    let (c, w) = expand_file_name_readline(name);
    if let Some(w) = w {
        cx.warning(&w)?;
    }
    if c.first() != Some(&b'~') || (c.len() > 1 && c[1] != b'/') {
        return Ok(c);
    }
    let (u, w2) = expand_file_name_unix(name);
    if let Some(w) = w2 {
        cx.warning(&w)?;
    }
    Ok(u)
}

// R: sysutils.c:translateCharFP
pub(crate) fn translate_fp(cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<Vec<u8>> {
    let r = {
        let c = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
        crate::text::to_native_fp(crate::coerce::text(c), cx.locale()).map(|b| b.into_owned())
    };
    r.map_err(|m| cx.error(&m))
}

// R: sysutils.c:translateCharFP2
pub(crate) fn translate_fp2(cx: &mut Cx, x: Root<'_>, i: usize) -> RResult<Option<Vec<u8>>> {
    let r = {
        let c = x.bind(cx).as_vector::<Char<'_>>().unwrap().get(i);
        robigo_text::translate_char2(crate::coerce::text(c), crate::text::ctype(cx.locale())).map(|b| b.into_owned())
    };
    match r {
        Ok(b) => Ok(Some(b)),
        Err(robigo_text::Untranslatable::Bytes) => {
            Err(cx.error("translating strings with \"bytes\" encoding is not allowed"))
        }
        Err(robigo_text::Untranslatable::Failed(m)) => {
            cx.warning(&crate::text::unable_to_translate(&m))?;
            Ok(None)
        }
    }
}

// R: platform.c:do_fileaccess
pub fn do_fileaccess(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("file.access", true).check_arity(cx, call, args)?;
    let fn_ = args.root(0);
    if fn_.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'names' argument"));
    }
    if fn_.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "file.access() of a package ALTREP vector"));
    }
    let n = fn_.bind(cx).len().unwrap_or(0);
    let mode = crate::coerce::vector::as_integer_warn(cx, args.root(1))?;
    if !(0..=7).contains(&mode) {
        return Err(cx.error("invalid 'mode' argument"));
    }
    let mut ans = Vec::with_capacity(n);
    for i in 0..n {
        let is_na = fn_.bind(cx).as_vector::<Char<'_>>().unwrap().get(i) == cx.na_string();
        if is_na {
            ans.push(-1);
        } else if let Some(p) = translate_fp2(cx, fn_, i)? {
            let exp = r_expand_file_name(cx, &p)?;
            ans.push(clib::access(&exp, mode));
        } else {
            ans.push(-1);
        }
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}

const CHOOSE_BUF_SIZE: usize = 1024;

// R: platform.c:do_filechoose, unix/sys-std.c:Rstd_ChooseFile
pub fn do_filechoose(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("file.choose", true).check_arity(cx, call, args)?;
    let _new = crate::util::as_logical(cx, args.get(cx, 0));
    let Some(mut buf) = cx.read_console(b"Enter file name: ", CHOOSE_BUF_SIZE, 0)? else {
        return Err(cx.error("file choice cancelled"));
    };
    if let Some(nul) = buf.iter().position(|&b| b == 0) {
        buf.truncate(nul);
    }
    if buf.is_empty() {
        return Err(cx.error("file choice cancelled"));
    }
    while buf.last().is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')) {
        buf.pop();
    }
    if buf.is_empty() {
        return Err(cx.error("file choice cancelled"));
    }
    if buf.len() >= CHOOSE_BUF_SIZE - 1 {
        return Err(cx.error("file name too long"));
    }
    let expanded = r_expand_file_name(cx, &buf)?;
    cx.build(out, |cx| {
        let mut v = cx.alloc_vector::<Char<'_>>(1)?;
        v.set(0, cx.mk_char(&expanded, Encoding::Native)?);
        Ok(v.finish().into())
    })
}

/// Set a file's atime and mtime from an R double timestamp (`ftime`), matching
/// GNU R's 32-bit `int` cast (`platform.c:do_setFileTime`, `copyFileTime`).
fn set_file_time_f64(path: &[u8], ftime: f64) -> bool {
    if !ftime.is_finite() {
        return false;
    }
    let trunc = ftime.trunc();
    if trunc < i32::MIN as f64 || trunc > i32::MAX as f64 {
        return false;
    }
    let sec = trunc as i32 as i64;
    let nsec = (1e9 * (ftime - sec as f64)) as i32 as i64;
    clib::utimensat(path, sec, nsec)
}

// R: platform.c:copyFileTime
fn copy_file_time(from: &[u8], to: &[u8]) {
    let Ok(md) = robigo_inputs::metadata(path_from_bytes(from).as_ref()) else { return };
    #[cfg(unix)]
    let ftime = md.mtime() as f64 + 1e-9 * md.mtime_nsec() as f64;
    #[cfg(not(unix))]
    let ftime = match md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) {
        Some(d) => d.as_secs() as f64 + 1e-9 * d.subsec_nanos() as f64,
        None => return,
    };
    set_file_time_f64(to, ftime);
}

// R: platform.c:do_copy
#[allow(clippy::too_many_arguments)]
fn do_copy_one(
    cx: &mut Cx,
    from: &[u8],
    name: &[u8],
    to: &[u8],
    over: bool,
    recursive: bool,
    perms: bool,
    dates: bool,
    depth: usize,
) -> RResult<usize> {
    cx.check_user_interrupt()?;
    if depth > 100 {
        cx.warning("too deep nesting")?;
        return Ok(1);
    }
    let um = clib::umask_get();
    let mask = 0o777 & !um;
    if from.len() + name.len() >= R_PATH_MAX {
        cx.warning("over-long path")?;
        return Ok(1);
    }
    let mut this = Vec::with_capacity(from.len() + name.len());
    this.extend_from_slice(from);
    this.extend_from_slice(name);
    let md = robigo_inputs::metadata(path_from_bytes(&this).as_ref());
    let is_dir = md.as_ref().is_ok_and(|m| m.is_dir());
    #[cfg(unix)]
    let src_mode = md.as_ref().map_or(0, |m| m.permissions().mode());
    if is_dir {
        if !recursive {
            return Ok(1);
        }
        if to.len() + name.len() >= R_PATH_MAX {
            cx.warning("over-long path")?;
            return Ok(1);
        }
        let mut dest = Vec::with_capacity(to.len() + name.len() + 1);
        dest.extend_from_slice(to);
        dest.extend_from_slice(name);
        #[allow(unused_mut)]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        match builder.create(path_from_bytes(&dest).as_ref()) {
            Ok(()) => {
                robigo_inputs::note_path_written(path_from_bytes(&dest).as_ref());
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    let dest_p = path_from_bytes(&dest);
                    if over && !robigo_inputs::is_dir(dest_p.as_ref()) && robigo_inputs::exists(dest_p.as_ref()) {
                        cx.warning(&format!(
                            "cannot overwrite non-directory {} with directory {}",
                            String::from_utf8_lossy(&dest),
                            String::from_utf8_lossy(&this)
                        ))?;
                        return Ok(1);
                    }
                } else {
                    cx.warning(&format!(
                        "problem creating directory {}: {}",
                        String::from_utf8_lossy(&this),
                        strerror(&e)
                    ))?;
                    return Ok(1);
                }
            }
        }
        dest.push(b'/');
        let mut nfail = 0usize;
        match robigo_inputs::read_dir(path_from_bytes(&this).as_ref()) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let ename = entry.file_name();
                    let eb = os_bytes(ename.as_os_str());
                    if eb == b"." || eb == b".." {
                        continue;
                    }
                    if name.len() + 1 + eb.len() >= R_PATH_MAX {
                        cx.warning("over-long path")?;
                        return Ok(1);
                    }
                    let mut p = Vec::with_capacity(name.len() + 1 + eb.len());
                    p.extend_from_slice(name);
                    p.push(b'/');
                    p.extend_from_slice(eb);
                    nfail += do_copy_one(cx, from, &p, to, over, recursive, perms, dates, depth + 1)?;
                }
            }
            Err(e) => {
                cx.warning(&format!("problem reading directory {}: {}", String::from_utf8_lossy(&this), strerror(&e)))?;
                nfail += 1;
            }
        }
        #[cfg(unix)]
        {
            let target_mode = if perms { src_mode & mask } else { mask };
            let _ =
                std::fs::set_permissions(path_from_bytes(&dest).as_ref(), std::fs::Permissions::from_mode(target_mode));
        }
        #[cfg(not(unix))]
        let _ = (perms, mask);
        if dates {
            copy_file_time(&this, &dest);
        }
        Ok(nfail)
    } else {
        if to.len() + name.len() >= R_PATH_MAX {
            cx.warning("over-long path")?;
            return Ok(1);
        }
        let mut dest = Vec::with_capacity(to.len() + name.len());
        dest.extend_from_slice(to);
        dest.extend_from_slice(name);
        let dest_exists = robigo_inputs::exists(path_from_bytes(&dest).as_ref());
        if over || !dest_exists {
            let mut fp1 = match robigo_inputs::open(path_from_bytes(&this).as_ref()) {
                Ok(f) => f,
                Err(e) => {
                    cx.warning(&format!(
                        "problem copying {} to {}: {}",
                        String::from_utf8_lossy(&this),
                        String::from_utf8_lossy(&dest),
                        strerror(&e)
                    ))?;
                    return Ok(1);
                }
            };
            let mut fp2 = match robigo_inputs::create(path_from_bytes(&dest).as_ref()) {
                Ok(f) => f,
                Err(e) => {
                    cx.warning(&format!(
                        "problem copying {} to {}: {}",
                        String::from_utf8_lossy(&this),
                        String::from_utf8_lossy(&dest),
                        strerror(&e)
                    ))?;
                    return Ok(1);
                }
            };
            let mut buf = vec![0u8; COPY_BUF_SIZE];
            loop {
                match fp1.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if fp2.write_all(&buf[..n]).is_err() {
                            return Ok(1);
                        }
                    }
                    Err(_) => return Ok(1),
                }
            }
            drop(fp1);
            drop(fp2);
            #[cfg(unix)]
            if perms {
                let _ = std::fs::set_permissions(
                    path_from_bytes(&dest).as_ref(),
                    std::fs::Permissions::from_mode(src_mode & mask),
                );
            }
            #[cfg(not(unix))]
            let _ = (perms, mask);
            if dates {
                copy_file_time(&this, &dest);
            }
            Ok(0)
        } else {
            Ok(1)
        }
    }
}

// R: platform.c:do_filecopy (Unix)
pub fn do_filecopy(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("file.copy", true).check_arity(cx, call, args)?;
    let fn_ = args.root(0);
    let nfiles = crate::builtin::length_mut(cx, fn_)?.unwrap_or(0);
    let mut ans = Vec::with_capacity(nfiles);
    if nfiles > 0 {
        if fn_.bind(cx).sexptype() != STRSXP {
            return Err(cx.error("invalid 'from' argument"));
        }
        if fn_.bind(cx).needs_rooted_altrep() {
            return Err(crate::util::not_yet(cx, Some(call), "file.copy() of a package ALTREP vector"));
        }
        let to = args.root(1);
        if to.bind(cx).sexptype() != STRSXP || to.bind(cx).len() != Some(1) {
            return Err(cx.error("invalid 'to' argument"));
        }
        if to.bind(cx).needs_rooted_altrep() {
            return Err(crate::util::not_yet(cx, Some(call), "file.copy() of a package ALTREP 'to'"));
        }
        let over = crate::util::as_logical(cx, args.get(cx, 2));
        if over == i32::MIN {
            return Err(cx.error("invalid 'overwrite' argument"));
        }
        let recursive = crate::util::as_logical(cx, args.get(cx, 3));
        if recursive == i32::MIN {
            return Err(cx.error("invalid 'recursive' argument"));
        }
        let perms = crate::util::as_logical(cx, args.get(cx, 4));
        if perms == i32::MIN {
            return Err(cx.error("invalid 'copy.mode' argument"));
        }
        let dates = crate::util::as_logical(cx, args.get(cx, 5));
        if dates == i32::MIN {
            return Err(cx.error("invalid 'copy.date' argument"));
        }
        let to_fp = translate_fp(cx, to, 0)?;
        let q = r_expand_file_name(cx, &to_fp)?;
        if q.len() > R_PATH_MAX - 2 {
            return Err(cx.error("invalid 'to' argument"));
        }
        let is_sep = |b: u8| {
            #[cfg(windows)]
            {
                b == b'/' || b == b'\\'
            }
            #[cfg(not(windows))]
            {
                b == b'/'
            }
        };
        let mut dir = q;
        if !dir.last().copied().is_some_and(is_sep) {
            dir.push(b'/');
        }
        for i in 0..nfiles {
            let is_na = fn_.bind(cx).as_vector::<Char<'_>>().unwrap().get(i) == cx.na_string();
            let nfail = if is_na {
                1
            } else {
                let fp = translate_fp(cx, fn_, i)?;
                let mut from = r_expand_file_name(cx, &fp)?;
                if from.len() >= R_PATH_MAX {
                    from.truncate(R_PATH_MAX - 1);
                }
                if from.is_empty() {
                    1
                } else {
                    if from.last().copied().is_some_and(is_sep) {
                        from.pop();
                    }
                    let (from_dir, name) = match from.iter().rposition(|&b| is_sep(b)) {
                        Some(p) => (from[..=p].to_vec(), from[p + 1..].to_vec()),
                        None => (b"./".to_vec(), from),
                    };
                    do_copy_one(cx, &from_dir, &name, &dir, over != 0, recursive != 0, perms != 0, dates != 0, 1)?
                }
            };
            ans.push(Lgl((nfail == 0) as i32));
        }
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}

// R: platform.c:do_fileshow, unix/sys-std.c:Rstd_ShowFiles
pub fn do_fileshow(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("file.show", true).check_arity(cx, call, args)?;
    let fn_ = args.root(0);
    let hd = args.root(1);
    let tl = args.root(2);
    let dl = crate::util::as_bool2(cx, call, args.root(3))?;
    let pg = args.root(4);
    if fn_.bind(cx).sexptype() != STRSXP || fn_.bind(cx).len().unwrap_or(0) < 1 {
        return Err(cx.error("invalid filename specification"));
    }
    let n = fn_.bind(cx).len().unwrap();
    if hd.bind(cx).sexptype() != STRSXP || hd.bind(cx).len() != Some(n) {
        return Err(cx.error("invalid 'headers' argument"));
    }
    if tl.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'title' argument"));
    }
    if pg.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'pager' argument"));
    }
    for x in [fn_, hd, tl, pg] {
        if x.bind(cx).needs_rooted_altrep() {
            return Err(crate::util::not_yet(cx, Some(call), "file.show() of a package ALTREP vector"));
        }
    }
    let mut files = Vec::with_capacity(n);
    let mut headers = Vec::with_capacity(n);
    for i in 0..n {
        let fn_na = fn_.bind(cx).as_vector::<Char<'_>>().unwrap().get(i) == cx.na_string();
        if fn_na {
            return Err(cx.error("invalid filename specification"));
        }
        files.push(translate_fp(cx, fn_, i)?);
        let hd_na = hd.bind(cx).as_vector::<Char<'_>>().unwrap().get(i) == cx.na_string();
        if hd_na {
            return Err(cx.error("invalid 'headers' argument"));
        }
        headers.push(translate_fp(cx, hd, i)?);
    }
    // title: validated for translation if non-empty
    if tl.bind(cx).len().unwrap_or(0) > 0 {
        let c = tl.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
        if c != cx.na_string() && !c.bytes().is_empty() {
            let _ = translate_fp(cx, tl, 0)?;
        }
    }
    let pager: Vec<u8> = if pg.bind(cx).len().unwrap_or(0) > 0 {
        let c = pg.bind(cx).as_vector::<Char<'_>>().unwrap().get(0);
        if c == cx.na_string() {
            return Err(cx.error("invalid 'pager' argument"));
        }
        let b = c.bytes();
        if b.is_empty() { b"more".to_vec() } else { b.to_vec() }
    } else {
        b"more".to_vec()
    };

    // R_ShowFiles: an embedding application's ptr_R_ShowFiles is not called
    cx.check_front_end(robigo_rtcore::Unhonoured::ShowFiles)?;
    // Rstd_ShowFiles
    if cx.temp_dir().is_none() {
        if let Err(m) = crate::sysutils::init_temp_dir(cx, false) {
            return Err(cx.error_call(None, &m));
        }
    }
    let tmpdir = cx.temp_dir().unwrap_or_else(|| b"/tmp".to_vec());
    let tmpfile = match crate::sysutils::r_tmpnam2(b"Rtmp", &tmpdir, b"") {
        Ok(p) => p,
        Err(m) => return Err(cx.error(m)),
    };
    if let Ok(mut tfp) = robigo_inputs::create(path_from_bytes(&tmpfile).as_ref()) {
        for (f, h) in files.iter().zip(headers.iter()) {
            if !h.is_empty() {
                let _ = tfp.write_all(h);
                let _ = tfp.write_all(b"\n\n");
            }
            let exp = r_expand_file_name(cx, f)?;
            match robigo_inputs::read(path_from_bytes(&exp).as_ref()) {
                Ok(data) => {
                    let _ = tfp.write_all(&data);
                    let _ = tfp.write_all(b"\n");
                    if dl {
                        let _ = robigo_inputs::remove_file(path_from_bytes(&exp).as_ref());
                    }
                }
                Err(e) => {
                    let _ = writeln!(tfp, "Cannot open file '{}': {}\n", String::from_utf8_lossy(f), strerror(&e));
                }
            }
        }
    }
    cx.flush_console();
    #[cfg(unix)]
    let res = {
        let cmd = format!("'{}' < '{}'", String::from_utf8_lossy(&pager), String::from_utf8_lossy(&tmpfile));
        robigo_inputs::command("/bin/sh", robigo_inputs::Why::blocks("file.show(): the pager"))
            .arg("-c")
            .arg(&cmd)
            .env_clear()
            .envs(clib::env_vars())
            .status()
            .map_or(127, |s| s.code().unwrap_or(0))
    };
    #[cfg(not(unix))]
    let res = {
        let _ = pager;
        if let Ok(data) = robigo_inputs::read(path_from_bytes(&tmpfile).as_ref()) {
            cx.rprintf(&data);
        }
        0
    };
    if res == 127 {
        cx.warning_call(None, "error in running command")?;
    }
    let _ = robigo_inputs::remove_file(path_from_bytes(&tmpfile).as_ref());
    out.set(cx, cx.nil());
    Ok(())
}

// R: platform.c:do_filesymlink
pub fn do_filesymlink(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("file.symlink", true).check_arity(cx, call, args)?;
    let (f1, f2) = (args.root(0), args.root(1));
    if f1.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid first filename"));
    }
    if f2.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid second filename"));
    }
    if f1.bind(cx).needs_rooted_altrep() || f2.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "file.symlink() of a package ALTREP vector"));
    }
    let n1 = f1.bind(cx).len().unwrap_or(0);
    let n2 = f2.bind(cx).len().unwrap_or(0);
    if n1 < 1 {
        return Err(cx.error("nothing to link"));
    }
    if n2 < 1 {
        return cx.build(out, |cx| Ok(cx.alloc_vector::<Lgl>(0)?.finish().into()));
    }
    let n = n1.max(n2);
    let mut ans = Vec::with_capacity(n);
    for i in 0..n {
        let na1 = f1.bind(cx).as_vector::<Char<'_>>().unwrap().get(i % n1) == cx.na_string();
        let na2 = f2.bind(cx).as_vector::<Char<'_>>().unwrap().get(i % n2) == cx.na_string();
        if na1 || na2 {
            ans.push(Lgl(0));
            continue;
        }
        let fp1 = translate_fp(cx, f1, i % n1)?;
        let from = r_expand_file_name(cx, &fp1)?;
        if from.len() >= R_PATH_MAX - 1 {
            ans.push(Lgl(0));
            continue;
        }
        let fp2 = translate_fp(cx, f2, i % n2)?;
        let to = r_expand_file_name(cx, &fp2)?;
        if to.len() >= R_PATH_MAX - 1 {
            ans.push(Lgl(0));
            continue;
        }
        let ok = match clib::symlink(&from, &to) {
            Ok(()) => true,
            Err(e) => {
                cx.warning(&format!(
                    "cannot symlink '{}' to '{}', reason '{}'",
                    String::from_utf8_lossy(&from),
                    String::from_utf8_lossy(&to),
                    strerror(&e)
                ))?;
                false
            }
        };
        ans.push(Lgl(ok as i32));
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}

// R: platform.c:do_filelink
pub fn do_filelink(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("file.link", true).check_arity(cx, call, args)?;
    let (f1, f2) = (args.root(0), args.root(1));
    if f1.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid first filename"));
    }
    if f2.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid second filename"));
    }
    if f1.bind(cx).needs_rooted_altrep() || f2.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "file.link() of a package ALTREP vector"));
    }
    let n1 = f1.bind(cx).len().unwrap_or(0);
    let n2 = f2.bind(cx).len().unwrap_or(0);
    if n1 < 1 {
        return Err(cx.error("nothing to link"));
    }
    if n2 < 1 {
        return cx.build(out, |cx| Ok(cx.alloc_vector::<Lgl>(0)?.finish().into()));
    }
    let n = n1.max(n2);
    let mut ans = Vec::with_capacity(n);
    for i in 0..n {
        let na1 = f1.bind(cx).as_vector::<Char<'_>>().unwrap().get(i % n1) == cx.na_string();
        let na2 = f2.bind(cx).as_vector::<Char<'_>>().unwrap().get(i % n2) == cx.na_string();
        if na1 || na2 {
            ans.push(Lgl(0));
            continue;
        }
        let fp1 = translate_fp(cx, f1, i % n1)?;
        let from = r_expand_file_name(cx, &fp1)?;
        if from.len() >= R_PATH_MAX - 1 {
            ans.push(Lgl(0));
            continue;
        }
        let fp2 = translate_fp(cx, f2, i % n2)?;
        let to = r_expand_file_name(cx, &fp2)?;
        if to.len() >= R_PATH_MAX - 1 {
            ans.push(Lgl(0));
            continue;
        }
        let ok = match clib::hard_link(&from, &to) {
            Ok(()) => true,
            Err(e) => {
                cx.warning(&format!(
                    "cannot link '{}' to '{}', reason '{}'",
                    String::from_utf8_lossy(&from),
                    String::from_utf8_lossy(&to),
                    strerror(&e)
                ))?;
                false
            }
        };
        ans.push(Lgl(ok as i32));
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
}

// R: sys-unix.c:do_machine, sys-win32.c:do_machine
pub fn do_machine(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("machine", true).check_arity(cx, call, args)?;
    #[cfg(windows)]
    const MACHINE: &[u8] = b"Win32";
    #[cfg(not(windows))]
    const MACHINE: &[u8] = b"Unix";
    cx.build(out, |cx| cx.mk_string(MACHINE, Encoding::Native))
}

// R: altrep.c:do_altrep_class
pub fn do_altrep_class(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("altrep_class", true).check_arity(cx, call, args)?;
    let x = args.root(0);
    if !x.bind(cx).is_altrep() {
        out.set(cx, cx.nil());
        return Ok(());
    }
    cx.build(out, |cx| {
        let info = x.bind(cx).altrep_class().attrib().and_then(|a| a.as_cons());
        let (cls_ch, pkg_ch) = match info {
            Some(c) => {
                let csym = c.car().as_sym().map_or_else(|| cx.na_string(), |s| s.name(cx));
                let psym =
                    c.cdr().as_cons().and_then(|c2| c2.car().as_sym()).map_or_else(|| cx.na_string(), |s| s.name(cx));
                (csym, psym)
            }
            None => (cx.na_string(), cx.na_string()),
        };
        let mut v = cx.alloc_vector::<Char<'_>>(2)?;
        v.set(0, cls_ch);
        v.set(1, pkg_ch);
        Ok(v.finish().into())
    })
}

// R: platform.c:list_dirs
fn list_dirs_rec(
    cx: &mut Cx,
    base: &mut Vec<u8>,
    offset: usize,
    recursive: bool,
    out: &mut Vec<Vec<u8>>,
) -> RResult<()> {
    cx.check_user_interrupt()?;
    let Ok(entries) = robigo_inputs::read_dir(path_from_bytes(&base[..base.len().saturating_sub(1)]).as_ref()) else {
        return Ok(());
    };
    let orig_len = base.len();
    for entry in entries.flatten() {
        let ename = entry.file_name();
        let eb = os_bytes(ename.as_os_str());
        base.truncate(orig_len);
        base.extend_from_slice(eb);
        if base.len() + 1 > R_PATH_MAX {
            cx.warning("over-long path")?;
        }
        if robigo_inputs::is_dir(path_from_bytes(base).as_ref()) && eb != b"." && eb != b".." {
            out.push(base[offset..].to_vec());
            if recursive {
                base.push(b'/');
                list_dirs_rec(cx, base, offset, true, out)?;
            }
        }
    }
    base.truncate(orig_len);
    Ok(())
}

// R: platform.c:do_listdirs
pub fn do_listdirs(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("list.dirs", true).check_arity(cx, call, args)?;
    let d = args.root(0);
    if d.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'directory' argument"));
    }
    if d.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "list.dirs() of a package ALTREP vector"));
    }
    let fullnames = crate::util::as_logical(cx, args.get(cx, 1));
    if fullnames == i32::MIN {
        return Err(cx.error("invalid 'full.names' argument"));
    }
    let recursive = crate::util::as_bool2(cx, call, args.root(2))?;
    let n = d.bind(cx).len().unwrap_or(0);
    let mut found: Vec<Vec<u8>> = Vec::new();
    for i in 0..n {
        let is_na = d.bind(cx).as_vector::<Char<'_>>().unwrap().get(i) == cx.na_string();
        if is_na {
            continue;
        }
        let Some(p) = translate_fp2(cx, d, i)? else { continue };
        let dnp = r_expand_file_name(cx, &p)?;
        if robigo_inputs::read_dir(path_from_bytes(&dnp).as_ref()).is_err() {
            continue;
        }
        if recursive {
            if fullnames == 0 {
                found.push(Vec::new());
            } else {
                found.push(dnp.clone());
            }
        }
        let mut pb = dnp;
        pb.push(b'/');
        let offset = if fullnames != 0 { 0 } else { pb.len() };
        list_dirs_rec(cx, &mut pb, offset, recursive, &mut found)?;
    }
    // R: ssort(STRING_PTR(ans), count) uses Scollate
    let coll = crate::text::Scollator::new(cx);
    let mut sort_err = None;
    found.sort_by(|a, b| {
        // (scmp: the same CHARSXP is equal, without Scollate)
        if sort_err.is_some() || a == b {
            return std::cmp::Ordering::Equal;
        }
        let sa = robigo_text::Str::new(a, robigo_text::Enc::Native);
        let sb = robigo_text::Str::new(b, robigo_text::Enc::Native);
        match coll.cmp(sa, sb) {
            Ok(ord) => ord,
            Err(e) => {
                sort_err = Some(e);
                std::cmp::Ordering::Equal
            }
        }
    });
    if let Some(e) = sort_err {
        return Err(cx.raise(e.diag(Some(call))));
    }
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(found.len())?;
        for (i, s) in found.iter().enumerate() {
            ans.set(i, cx.mk_char(s, Encoding::Native)?);
        }
        Ok(ans.finish().into())
    })
}

// R: platform.c:do_readlink
pub fn do_readlink(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.readlink", true).check_arity(cx, call, args)?;
    let paths = args.root(0);
    if paths.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'paths' argument"));
    }
    if paths.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "Sys.readlink() of a package ALTREP vector"));
    }
    let n = paths.bind(cx).len().unwrap_or(0);
    let mut results: Vec<Option<Vec<u8>>> = Vec::with_capacity(n);
    for i in 0..n {
        let Some(p) = translate_fp2(cx, paths, i)? else {
            results.push(None);
            continue;
        };
        let exp = r_expand_file_name(cx, &p)?;
        match clib::readlink(&exp, R_PATH_MAX) {
            Ok(buf) => {
                if buf.len() == R_PATH_MAX {
                    cx.warning(&format!("possible truncation of value for element {}", i + 1))?;
                }
                results.push(Some(buf));
            }
            Err(e) if e == clib::EINVAL => results.push(Some(Vec::new())),
            Err(_) => results.push(None),
        }
    }
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(n)?;
        for (i, r) in results.iter().enumerate() {
            let c = match r {
                Some(b) => cx.mk_char(b, Encoding::Native)?,
                None => cx.na_string(),
            };
            ans.set(i, c);
        }
        Ok(ans.finish().into())
    })
}

// R: platform.c:do_sysumask
pub fn do_sysumask(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.umask", true).check_arity(cx, call, args)?;
    let mode = crate::coerce::vector::as_integer_warn(cx, args.root(0))?;
    let (res, visible) = if !clib::HAVE_UMASK {
        cx.warning("insufficient OS support on this platform")?;
        (0u32, false)
    } else if mode == i32::MIN {
        (clib::umask_get(), true)
    } else {
        (clib::umask_set(mode as u32), false)
    };
    cx.set_visible(visible);
    cx.build(out, |cx| {
        let mut ans = cx.alloc_copy(&[res as i32])?;
        let cls = cx.mk_string(b"octmode", Encoding::Native)?;
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Class), value: cls });
        a.apply(cx, &mut ans)?;
        ans.set_object(true);
        Ok(ans.finish().into())
    })
}

/// `.Internal(unlink(x, recursive, force, expand))`: remove files/directories;
/// returns 0 on success, 1 on any failure (invisible).
// R: platform.c:do_unlink
pub fn do_unlink(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("unlink", true).check_arity(cx, call, args)?;
    let fn_ = args.root(0);
    let nfiles = crate::builtin::length_mut(cx, fn_)?.unwrap_or(0);
    let mut failures = 0usize;
    if nfiles > 0 {
        if fn_.bind(cx).sexptype() != STRSXP {
            return Err(cx.error("invalid 'x' argument"));
        }
        if fn_.bind(cx).needs_rooted_altrep() {
            return Err(crate::util::not_yet(cx, Some(call), "unlink() of a package ALTREP vector"));
        }
        let recursive = crate::util::as_logical(cx, args.get(cx, 1));
        if recursive == i32::MIN {
            return Err(cx.error("invalid 'recursive' argument"));
        }
        let force = crate::util::as_logical(cx, args.get(cx, 2));
        if force == i32::MIN {
            return Err(cx.error("invalid 'force' argument"));
        }
        let expand = crate::util::as_logical(cx, args.get(cx, 3));
        if expand == i32::MIN {
            return Err(cx.error("invalid 'expand' argument"));
        }
        for i in 0..nfiles {
            let is_na = fn_.bind(cx).as_vector::<Char<'_>>().unwrap().get(i) == cx.na_string();
            if is_na {
                failures += 1;
                continue;
            }
            let name = crate::text::native_elt(cx, fn_, i)?;
            if name == b"~" {
                continue;
            }
            let name = if expand != 0 { r_expand_file_name(cx, &name)? } else { name };
            if expand != 0 {
                let mut g = Glob::new();
                match g.append_nocheck(&name) {
                    GlobRes::Ok => {}
                    GlobRes::Aborted => {
                        cx.warning(&format!("read error on '{}'", String::from_utf8_lossy(&name)))?;
                    }
                    GlobRes::NoSpace => return Err(cx.error("internal out-of-memory condition")),
                }
                for p in g.paths() {
                    failures += clib::r_unlink(path_from_bytes(&p).as_ref(), recursive != 0, force != 0);
                }
            } else {
                failures += clib::r_unlink(path_from_bytes(&name).as_ref(), recursive != 0, force != 0);
            }
        }
    }
    cx.build_scalar(out, if failures > 0 { 1i32 } else { 0i32 })
}

// R: platform.c:do_setFileTime
pub fn do_setfiletime(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("setFileTime", true).check_arity(cx, call, args)?;
    let paths = args.root(0);
    if paths.bind(cx).sexptype() != STRSXP {
        return Err(cx.error("invalid 'path' argument"));
    }
    if paths.bind(cx).needs_rooted_altrep() {
        return Err(crate::util::not_yet(cx, Some(call), "setFileTime() of a package ALTREP vector"));
    }
    let n = crate::coerce::xlength(paths.bind(cx));
    cx.scope(|cx, s| {
        let times = s.capture(cx, |cx, o| crate::coerce::vector::coerce_vector(cx, args.root(1), REALSXP, o))?;
        if times.bind(cx).needs_rooted_altrep() {
            return Err(crate::util::not_yet(cx, Some(call), "setFileTime() with a package ALTREP 'time'"));
        }
        let m = crate::coerce::xlength(times.bind(cx));
        if m == 0 && n > 0 {
            return Err(cx.error("'time' must be of length at least one"));
        }
        let mut ans = Vec::with_capacity(n);
        for i in 0..n {
            let fn_ = translate_fp(cx, paths, i)?;
            let ftime = times.bind(cx).as_vector::<f64>().unwrap().get(i % m);
            let ok = set_file_time_f64(&fn_, ftime);
            ans.push(Lgl(ok as i32));
        }
        cx.build(out, |cx| Ok(cx.alloc_copy(&ans)?.finish().into()))
    })
}

// R: platform.c:do_date, R_Date
pub fn do_date(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("date", true).check_arity(cx, call, args)?;
    if cx.under_loader() {
        return Err(crate::util::not_yet(cx, Some(call), "date() inside a shared library initializer or finalizer"));
    }
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let Some(tm) = clib::localtime(clib::time_now(robigo_inputs::Why::blocks("date()"))) else {
        return Err(crate::util::not_yet(cx, Some(call), "date() in a non-UTC time zone on this platform"));
    };
    let wday = DAYS.get(tm.wday as usize).copied().unwrap_or("???");
    let mon = MONTHS.get(tm.mon as usize).copied().unwrap_or("???");
    let s = format!("{wday} {mon} {:2} {:02}:{:02}:{:02} {:4}", tm.mday, tm.hour, tm.min, tm.sec, tm.year + 1900);
    cx.build(out, |cx| cx.mk_string(s.as_bytes(), Encoding::Native))
}

// R: platform.c:do_syssleep, unix/sys-std.c:Rsleep
pub fn do_syssleep(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.sleep", true).check_arity(cx, call, args)?;
    let time = crate::coerce::vector::as_real_warn(cx, args.root(0))?;
    if time.is_nan() || time < 0.0 {
        return Err(cx.error("invalid 'time' value"));
    }
    let why = robigo_inputs::Why::process("Sys.sleep()", "a duration measured, never kept");
    let start = crate::times::current_time(why);
    loop {
        cx.check_user_interrupt()?;
        let elapsed = crate::times::current_time(why) - start;
        if elapsed >= time {
            break;
        }
        let rem = (time - elapsed).min(0.05);
        std::thread::sleep(std::time::Duration::from_secs_f64(rem));
    }
    out.set(cx, cx.nil());
    Ok(())
}

// R: platform.c:do_localeconv
pub fn do_localeconv(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("Sys.localeconv", true).check_arity(cx, call, args)?;
    let num = cx.locale_name(clib::category::LC_NUMERIC);
    let mon = cx.locale_name(clib::category::LC_MONETARY);
    let lc = clib::localeconv_for(&num, &mon);
    let fields: [(&[u8], Vec<u8>); 18] = [
        (b"decimal_point", lc.decimal_point),
        (b"thousands_sep", lc.thousands_sep),
        (b"grouping", lc.grouping),
        (b"int_curr_symbol", lc.int_curr_symbol),
        (b"currency_symbol", lc.currency_symbol),
        (b"mon_decimal_point", lc.mon_decimal_point),
        (b"mon_thousands_sep", lc.mon_thousands_sep),
        (b"mon_grouping", lc.mon_grouping),
        (b"positive_sign", lc.positive_sign),
        (b"negative_sign", lc.negative_sign),
        (b"int_frac_digits", lc.int_frac_digits.to_string().into_bytes()),
        (b"frac_digits", lc.frac_digits.to_string().into_bytes()),
        (b"p_cs_precedes", lc.p_cs_precedes.to_string().into_bytes()),
        (b"p_sep_by_space", lc.p_sep_by_space.to_string().into_bytes()),
        (b"n_cs_precedes", lc.n_cs_precedes.to_string().into_bytes()),
        (b"n_sep_by_space", lc.n_sep_by_space.to_string().into_bytes()),
        (b"p_sign_posn", lc.p_sign_posn.to_string().into_bytes()),
        (b"n_sign_posn", lc.n_sign_posn.to_string().into_bytes()),
    ];
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(18)?;
        let mut names = cx.alloc_vector::<Char<'_>>(18)?;
        for (i, (k, v)) in fields.iter().enumerate() {
            ans.set(i, cx.mk_char(v, Encoding::Native)?);
            names.set(i, cx.mk_char(k, Encoding::Native)?);
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

// R: platform.c:do_capabilitiesX11
pub fn do_capabilities_x11(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("capabilitiesX11", true).check_arity(cx, call, args)?;
    cx.build_scalar(out, Lgl(0))
}

// R: platform.c:do_capabilities
pub fn do_capabilities(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("capabilities", true).check_arity(cx, call, args)?;
    let long_double = size_of::<robigo_numerics::ldouble::LDouble>() > size_of::<f64>();
    let (has_cairo, has_jpeg, has_png, has_tiff) = robigo_inputs::var_os("R_HOME")
        .map(|h| {
            let dir = std::path::Path::new(&h).join("library/grDevices/libs");
            if !robigo_inputs::exists(dir.join("cairo.so")) {
                return (false, false, false, false);
            }
            let caps = robigo_inputs::read_to_string(dir.join("cairo.caps")).unwrap_or_default();
            let has = |name: &str| caps.lines().any(|l| l == name);
            (true, has("jpeg"), has("png"), has("tiff"))
        })
        .unwrap_or((false, false, false, false));
    let caps: [(&[u8], bool); 19] = [
        (b"jpeg", has_jpeg),
        (b"png", has_png),
        (b"tiff", has_tiff),
        (b"tcltk", false),
        (b"X11", false),
        (b"aqua", false),
        (b"http/ftp", false),
        (b"sockets", false),
        (b"libxml", false),
        (b"fifo", false),
        (b"cledit", false),
        (b"iconv", true),
        (b"NLS", true),
        (b"Rprof", true),
        (b"profmem", true),
        (b"cairo", has_cairo),
        (b"ICU", true),
        (b"long.double", long_double),
        (b"libcurl", false),
    ];
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Lgl>(19)?;
        let mut names = cx.alloc_vector::<Char<'_>>(19)?;
        for (i, (k, v)) in caps.iter().enumerate() {
            ans.as_mut_slice()[i] = Lgl(*v as i32);
            names.set(i, cx.mk_char(k, Encoding::Native)?);
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

struct SoftVersions {
    libdeflate: &'static str,
}
robigo_rtcore::impl_rebuilt_ext!(SoftVersions);

pub fn set_soft_versions(cx: &mut Cx, libdeflate: &'static str) {
    cx.set_ext(SoftVersions { libdeflate });
}

// R: platform.c:do_eSoftVersion
pub fn do_esoftversion(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::row!("eSoftVersion", true).check_arity(cx, call, args)?;
    let glibc = clib::glibc_version_str();
    let iconv = if !glibc.is_empty() {
        format!("glibc {glibc}")
    } else if cfg!(windows) {
        "win_iconv".to_string()
    } else {
        "unknown".to_string()
    };
    let libdeflate = cx.ext::<SoftVersions>().map_or("", |sv| sv.libdeflate);
    let pcre = robigo_rtcore::pcre2::version();
    let entries: [(&[u8], &[u8]); 11] = [
        (b"zlib", b""),
        (b"bzlib", b""),
        (b"xz", b""),
        (b"libdeflate", libdeflate.as_bytes()),
        (b"zstd", b""),
        (b"PCRE", pcre.as_bytes()),
        (b"ICU", b""),
        (b"TRE", b""),
        (b"iconv", iconv.as_bytes()),
        (b"readline", b""),
        (b"BLAS", b""),
    ];
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(11)?;
        let mut names = cx.alloc_vector::<Char<'_>>(11)?;
        for (i, (k, v)) in entries.iter().enumerate() {
            ans.set(i, cx.mk_char(v, Encoding::Native)?);
            names.set(i, cx.mk_char(k, Encoding::Native)?);
        }
        let mut a = Attrs::new();
        a.install(Attr { tag: cx.sym(RSym::Names), value: names.finish().into() });
        a.apply(cx, &mut ans)?;
        Ok(ans.finish().into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use robigo_rtcore::{Hooks, OwnedIsolate, Scope};
    use std::cell::RefCell;

    struct TestReadConsole {
        next: RefCell<Option<Vec<u8>>>,
        last_prompt: RefCell<Vec<u8>>,
    }
    robigo_rtcore::impl_rebuilt_ext!(TestReadConsole);

    fn set_next_console(cx: &Cx, next: Option<Vec<u8>>) {
        *cx.ext::<TestReadConsole>().unwrap().next.borrow_mut() = next;
    }

    fn last_prompt(cx: &Cx) -> Vec<u8> {
        cx.ext::<TestReadConsole>().unwrap().last_prompt.borrow().clone()
    }

    fn stub_read_console(cx: &mut Cx, prompt: &[u8], _len: usize, _hist: i32) -> RResult<Option<Vec<u8>>> {
        let st = cx.ext::<TestReadConsole>().unwrap();
        *st.last_prompt.borrow_mut() = prompt.to_vec();
        Ok(st.next.borrow_mut().take())
    }

    fn invoke_filechoose(cx: &mut Cx, s: Scope<'_>, args: &[Root<'_>]) -> Result<String, String> {
        let b = crate::registry::lookup("file.choose", true).unwrap();
        let env = s.root(cx, cx.global_env());
        let call = s.root(cx, cx.nil());
        let refs: Vec<robigo_rtcore::Ref<'_>> = args.iter().map(|r| r.bind(cx)).collect();
        let a = s.args(cx, &refs, None);
        let out = s.out(cx);
        let res = out.root();
        match b.invoke(cx, call, a, env, out) {
            Ok(()) => {
                let bytes = res.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes();
                Ok(String::from_utf8_lossy(bytes).into_owned())
            }
            Err(e) => {
                let mo = s.out(cx);
                let mr = mo.root();
                cx.resolve_exit(e, Some(mo));
                Err(String::from_utf8_lossy(mr.bind(cx).as_vector::<Char<'_>>().unwrap().get(0).bytes()).into_owned())
            }
        }
    }

    #[test]
    fn file_choose_handles_noninteractive_eof_length_and_arity() {
        let b = crate::registry::lookup("file.choose", true).unwrap();
        assert_eq!((b.eval, b.arity), (11, 1));
        assert_eq!(b.visibility(), crate::registry::Visibility::On);

        let mut iso = OwnedIsolate::new();
        let cx = iso.cx();
        cx.set_ext(TestReadConsole { next: RefCell::new(None), last_prompt: RefCell::new(Vec::new()) });
        cx.install_hooks(Hooks::builder().with_read_console(stub_read_console).build());

        cx.scope(|cx, s| {
            let f_false = s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(0))).unwrap();
            let f_true = s.capture(cx, |cx, o| cx.build_scalar(o, Lgl(1))).unwrap();
            let f_na = s.capture(cx, |cx, o| cx.build_scalar(o, Lgl::NA)).unwrap();

            // Arity checks
            assert_eq!(
                invoke_filechoose(cx, s, &[]).unwrap_err(),
                "0 arguments passed to .Internal(file.choose) which requires 1"
            );
            assert_eq!(
                invoke_filechoose(cx, s, &[f_false, f_true]).unwrap_err(),
                "2 arguments passed to .Internal(file.choose) which requires 1"
            );

            // Non-interactive calls R_ReadConsole just like GNU R's Rstd_ChooseFile:
            // EOF cancels; a line fed on stdin/console returns the trimmed, expanded path.
            crate::sysutils::set_interactive(cx, false);
            set_next_console(cx, None);
            assert_eq!(invoke_filechoose(cx, s, &[f_false]).unwrap_err(), "file choice cancelled");
            assert_eq!(last_prompt(cx), b"Enter file name: ");

            set_next_console(cx, Some(b"foo.txt\n".to_vec()));
            assert_eq!(invoke_filechoose(cx, s, &[f_false]).unwrap(), "foo.txt");

            // Interactive EOF, empty, whitespace-only
            crate::sysutils::set_interactive(cx, true);
            set_next_console(cx, None);
            assert_eq!(invoke_filechoose(cx, s, &[f_false]).unwrap_err(), "file choice cancelled");
            assert_eq!(last_prompt(cx), b"Enter file name: ");

            set_next_console(cx, Some(b"".to_vec()));
            assert_eq!(invoke_filechoose(cx, s, &[f_true]).unwrap_err(), "file choice cancelled");

            set_next_console(cx, Some(b"  \t\x0b\x0c\r\n".to_vec()));
            assert_eq!(invoke_filechoose(cx, s, &[f_na]).unwrap_err(), "file choice cancelled");

            // Too long (>= 1023 bytes after trimming)
            set_next_console(cx, Some(vec![b'a'; 1023]));
            assert_eq!(invoke_filechoose(cx, s, &[f_false]).unwrap_err(), "file name too long");

            // Valid path trimmed
            set_next_console(cx, Some(b"/tmp/example.R \t\n".to_vec()));
            assert_eq!(invoke_filechoose(cx, s, &[f_false]).unwrap(), "/tmp/example.R");
        });
    }
}
