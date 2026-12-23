//! The internet module's entry points that GNU R's base-package natives
//! call (`R_ext/R-ftp-http.h`): tools' help server (`startHTTPD`,
//! `stopHTTPD`). robigo-rt has no internet module yet: each raises robigo's
//! "not implemented yet" error.

use crate::entry;
use crate::errors::not_yet;
use robigo_rtbuiltins::attrib::{Attr, Attrs};
use robigo_rtbuiltins::coerce::vector::as_integer_warn;
use robigo_rtcore::clib::os_from_bytes;
use robigo_rtcore::types::{NILSXP, STRSXP};
use robigo_rtcore::{Char, Cx, Encoding, RResult, Root, Scope, Sexp};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

/// Open `path` with a C `fopen`-style `mode` string (for `Rdownload`'s
/// `file://` copy).
fn open_dest_with_mode(path: &[u8], mode: &[u8]) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    let plus = mode.contains(&b'+');
    match mode.first().copied() {
        Some(b'w') => {
            opts.write(true).read(plus);
            if mode.contains(&b'x') {
                opts.create_new(true);
            } else {
                opts.create(true).truncate(true);
            }
        }
        Some(b'a') => {
            opts.append(true).read(plus);
            if mode.contains(&b'x') {
                opts.create_new(true);
            } else {
                opts.create(true);
            }
        }
        Some(b'r') => {
            opts.read(true).write(plus);
        }
        _ => return Err(std::io::Error::from_raw_os_error(libc::EINVAL)),
    }
    let reads = mode.first() == Some(&b'r') || mode.contains(&b'+');
    robigo_inputs::open_with(&opts, &*os_from_bytes(path), reads)
}

/// GNU R's `in_do_download` (`src/modules/internet/internet.c:312`).
// R: modules/internet/internet.c:in_do_download
fn do_rdownload(cx: &mut Cx, s: Scope<'_>, args: Root<'_>) -> RResult<Sexp> {
    // Walk the pairlist up front and root each argument before any allocation
    // or warning (in C, CAR(R_NilValue) == CDR(R_NilValue) == R_NilValue).
    let (scmd, sfile, squiet, smode, scache_ok, sheaders) = {
        let mut cur = args.bind(cx);
        let mut next_arg = || -> Root<'_> {
            if let Some(c) = cur.as_cons() {
                let car = c.car();
                cur = c.cdr();
                s.root(cx, car)
            } else {
                s.root(cx, cx.nil())
            }
        };
        (next_arg(), next_arg(), next_arg(), next_arg(), next_arg(), next_arg())
    };
    let o = s.out(cx);
    let r = o.root();
    do_rdownload_args(cx, scmd, sfile, squiet, smode, scache_ok, sheaders, o)?;
    Ok(r.bind(cx).sexp())
}

#[cold]
pub(crate) fn do_rdownload_args(
    cx: &mut Cx,
    scmd: Root<'_>,
    sfile: Root<'_>,
    squiet: Root<'_>,
    smode: Root<'_>,
    scache_ok: Root<'_>,
    sheaders: Root<'_>,
    out: robigo_rtcore::Out<'_>,
) -> RResult<()> {
    let (url, url_len) = {
        let v = scmd.bind(cx);
        let Some(sv) = v.as_vector::<Char<'_>>() else {
            return Err(cx.error("invalid 'url' argument"));
        };
        if sv.is_empty() {
            return Err(cx.error("invalid 'url' argument"));
        }
        (sv.get(0).bytes().to_vec(), sv.len())
    };
    if url_len > 1 {
        cx.warning("only first element of 'url' argument used")?;
    }

    let file_len = {
        let v = sfile.bind(cx);
        let Some(sv) = v.as_vector::<Char<'_>>() else {
            return Err(cx.error("invalid 'destfile' argument"));
        };
        if sv.is_empty() {
            return Err(cx.error("invalid 'destfile' argument"));
        }
        sv.len()
    };
    if file_len > 1 {
        cx.warning("only first element of 'destfile' argument used")?;
    }
    let file = robigo_rtbuiltins::text::native_elt(cx, sfile, 0)?;

    // R: internet.c:334: asRbool(CAR(args), R_NilValue) -> asBool2(x, R_NilValue)
    let quiet = robigo_rtbuiltins::util::as_logical_checked(cx, None, squiet)?;
    if quiet == i32::MIN {
        return Err(cx.error_call(None, "NA in coercion to boolean"));
    }

    let mode = {
        let v = smode.bind(cx);
        let Some(sv) = v.as_vector::<Char<'_>>() else {
            return Err(cx.error("invalid 'mode' argument"));
        };
        if sv.len() != 1 {
            return Err(cx.error("invalid 'mode' argument"));
        }
        sv.get(0).bytes().to_vec()
    };

    let cache_ok = robigo_rtbuiltins::util::as_logical(cx, scache_ok.bind(cx));
    if cache_ok == i32::MIN {
        return Err(cx.error("invalid 'cacheOK' argument"));
    }

    let hty = sheaders.bind(cx).sexptype();
    if hty != NILSXP && hty != STRSXP {
        return Err(cx.error("invalid 'headers' argument"));
    }

    if let Some(rest) = url.strip_prefix(b"file://") {
        let src_path = robigo_rt::connections::r_expand_file_name(cx, rest)?;
        let mut in_file = robigo_inputs::open(&*os_from_bytes(&src_path)).map_err(|e| {
            cx.error(&format!(
                "cannot open URL '{}', reason '{}'",
                String::from_utf8_lossy(&url),
                robigo_rtcore::clib::strerror(&e)
            ))
        })?;
        let dst_path = robigo_rt::connections::r_expand_file_name(cx, &file)?;
        let mut out_file = open_dest_with_mode(&dst_path, &mode).map_err(|e| {
            cx.error(&format!(
                "cannot open destfile '{}', reason '{}'",
                String::from_utf8_lossy(&file),
                robigo_rtcore::clib::strerror(&e)
            ))
        })?;
        let mut buf = [0u8; 8192];
        loop {
            match in_file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if out_file.write_all(&buf[..n]).is_err() {
                        return Err(cx.error("write failed"));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        cx.build_scalar(out, 0i32)
    } else if url.starts_with(b"http://") {
        Err(cx.error("the 'internal' method for http:// URLs is defunct"))
    } else if url.starts_with(b"ftp://") {
        Err(cx.error("the 'internal' method for ftp:// URLs is defunct"))
    } else {
        Err(cx.error(&format!("scheme not supported in URL '{}'", String::from_utf8_lossy(&url))))
    }
}

enum RawSock {
    Listener(TcpListener),
    Stream(TcpStream),
}

struct SockTable {
    next_id: i32,
    socks: HashMap<i32, RawSock>,
}

impl Default for SockTable {
    fn default() -> Self {
        Self { next_id: 1, socks: HashMap::new() }
    }
}

struct SockExt(RefCell<SockTable>);
robigo_rtcore::impl_blocking_ext!(SockExt);

fn sock_table(cx: &mut Cx) -> &SockExt {
    if cx.ext::<SockExt>().is_none() {
        cx.set_ext(SockExt(RefCell::new(SockTable::default())));
    }
    cx.ext::<SockExt>().expect("just installed")
}

fn insert_sock(cx: &mut Cx, sock: RawSock) -> i32 {
    let ext = sock_table(cx);
    let mut t = ext.0.borrow_mut();
    let id = t.next_id;
    t.next_id += 1;
    t.socks.insert(id, sock);
    id
}

fn take_sock(cx: &Cx, id: i32) -> Option<RawSock> {
    cx.ext::<SockExt>().and_then(|ext| ext.0.borrow_mut().socks.remove(&id))
}

fn restore_sock(cx: &Cx, id: i32, sock: RawSock) {
    if let Some(ext) = cx.ext::<SockExt>() {
        ext.0.borrow_mut().socks.insert(id, sock);
    }
}

fn translate_first_str(cx: &mut Cx, x: Root<'_>) -> RResult<Vec<u8>> {
    let translated = {
        let Some(c) = x.bind(cx).as_vector::<Char<'_>>().filter(|v| !v.is_empty()).map(|v| v.get(0)) else {
            return Ok(Vec::new());
        };
        robigo_rtbuiltins::text::to_native_fp(robigo_rtbuiltins::coerce::text(c), cx.locale()).map(|b| b.into_owned())
    };
    translated.map_err(|e| cx.error(&e))
}

entry! {
    /// `extR_HTTPDCreate(ip, port)`: the help server started.
    // R: internet.c:extR_HTTPDCreate
    [2] fn extR_HTTPDCreate(ip: *const c_char, port: c_int) -> c_int => |cx, _s| {
        let _ = (ip, port);
        Err(not_yet(cx, "the help server (extR_HTTPDCreate)"))
    }

    /// `extR_HTTPDStop()`: the help server stopped.
    // R: internet.c:extR_HTTPDStop
    [0] fn extR_HTTPDStop() -> () => |cx, _s| {
        Err(not_yet(cx, "the help server (extR_HTTPDStop)"))
    }

    /// `Rdownload(args)` (utils/src/sock.c).
    // R: internet.c:Rdownload, modules/internet/internet.c:in_do_download
    [1] fn Rdownload(args: Sexp) -> Sexp => |cx, s| {
        do_rdownload(cx, s, args)
    }

    /// `Rsockopen(port)` (utils/src/sock.c).
    // R: internet.c:Rsockopen, modules/internet/Rsock.c:in_Rsockopen
    [1] fn Rsockopen(port: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        rsock_open(cx, port, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `Rsocklisten(sock)` (utils/src/sock.c).
    // R: internet.c:Rsocklisten, modules/internet/Rsock.c:in_Rsocklisten
    [1] fn Rsocklisten(sock: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        rsock_listen(cx, sock, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `Rsockconnect(port, host)` (utils/src/sock.c).
    // R: internet.c:Rsockconnect, modules/internet/Rsock.c:in_Rsockconnect
    [2] fn Rsockconnect(port: Sexp, host: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        rsock_connect(cx, port, host, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `Rsockclose(sock)` (utils/src/sock.c).
    // R: internet.c:Rsockclose
    [1] fn Rsockclose(sock: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        rsock_close(cx, sock, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `Rsockread(sock, maxlen)` (utils/src/sock.c).
    // R: internet.c:Rsockread
    [2] fn Rsockread(sock: Sexp, maxlen: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        rsock_read(cx, sock, maxlen, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `Rsockwrite(sock, string)` (src/main/internet.c; called by utils/src/sock.c).
    // R: internet.c:Rsockwrite
    [2] fn Rsockwrite(sock: Sexp, string: Sexp) -> Sexp => |cx, s| {
        let o = s.out(cx);
        let r = o.root();
        rsock_write(cx, sock, string, o)?;
        Ok(r.bind(cx).sexp())
    }

    /// `Runzip(args)` (src/main/dounzip.c; called by utils/src/utils.c).
    // R: dounzip.c:Runzip
    [1] fn Runzip(args: Sexp) -> Sexp => |cx, _s| {
        let _ = args;
        Err(not_yet(cx, "unzip"))
    }

    /// `do_edit(call, op, args, rho)` (src/main/edit.c; called by utils/src/stubs.c).
    // R: edit.c:do_edit
    [4] fn do_edit(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, s| {
        let _ = (op, rho);
        let out = s.out(cx);
        let res = out.root();
        robigo_rt::source::do_edit(cx, call, args, out)?;
        Ok(res.bind(cx).sexp())
    }

    /// `R_EditFiles(nfile, file, title, editor)` (src/unix/sys-unix.c; called by utils/src/stubs.c).
    // R: unix/sys-unix.c:R_EditFiles
    [4] fn R_EditFiles(nfile: c_int, file: *const c_void, title: *const c_void, editor: *const c_char) -> c_int => |cx, _s| {
        let _ = (nfile, file, title, editor);
        Err(not_yet(cx, "file.edit"))
    }

    /// `do_Rprof(args)` (src/main/eval.c; called by utils/src/utils.c).
    // R: eval.c:do_Rprof
    [1] fn do_Rprof(args: Sexp) -> Sexp => |cx, s| {
        let mut roots = Vec::new();
        let mut cur = args.bind(cx).as_cons();
        while let Some(cell) = cur {
            roots.push(s.root(cx, cell.car()));
            cur = cell.cdr().as_cons();
        }
        robigo_rt::prof::do_rprof(cx, &roots)?;
        Ok(cx.nil().sexp())
    }

    /// `do_Rprofmem(args)` (src/main/memory.c; called by utils/src/utils.c).
    // R: memory.c:do_Rprofmem
    [1] fn do_Rprofmem(args: Sexp) -> Sexp => |cx, s| {
        let mut roots = Vec::new();
        let mut cur = args.bind(cx).as_cons();
        while let Some(cell) = cur {
            roots.push(s.root(cx, cell.car()));
            cur = cell.cdr().as_cons();
        }
        robigo_rt::prof::do_rprofmem(cx, &roots)?;
        Ok(cx.nil().sexp())
    }
}

#[cold]
pub(crate) fn rsock_open(cx: &mut Cx, port: Root<'_>, out: robigo_rtcore::Out<'_>) -> RResult<()> {
    if port.bind(cx).len().unwrap_or(0) != 1 {
        return Err(cx.error("invalid 'port' argument"));
    }
    let p = as_integer_warn(cx, port)?;
    let id = match u16::try_from(p) {
        Ok(u) => match TcpListener::bind(("0.0.0.0", u)) {
            Ok(listener) => insert_sock(cx, RawSock::Listener(listener)),
            Err(e) => {
                cx.reprintf(format!("socket error: {}\n", robigo_rtcore::clib::strerror(&e)).as_bytes());
                0
            }
        },
        Err(_) => {
            cx.reprintf(b"socket error: Invalid argument\n");
            0
        }
    };
    cx.build_scalar(out, id)
}

#[cold]
pub(crate) fn rsock_listen(cx: &mut Cx, sock: Root<'_>, out: robigo_rtcore::Out<'_>) -> RResult<()> {
    if sock.bind(cx).len().unwrap_or(0) != 1 {
        return Err(cx.error("invalid 'socket' argument"));
    }
    let id = as_integer_warn(cx, sock)?;
    let (new_id, peer_host) = match take_sock(cx, id) {
        Some(RawSock::Listener(l)) => {
            let res = l.accept();
            restore_sock(cx, id, RawSock::Listener(l));
            match res {
                Ok((stream, addr)) => {
                    (insert_sock(cx, RawSock::Stream(stream)), robigo_rt::connections::sock::peer_hostname(addr))
                }
                Err(e) => {
                    cx.reprintf(format!("socket error: {}\n", robigo_rtcore::clib::strerror(&e)).as_bytes());
                    (0, String::new())
                }
            }
        }
        Some(other) => {
            restore_sock(cx, id, other);
            cx.reprintf(b"socket error: Bad file descriptor\n");
            (0, String::new())
        }
        None => {
            cx.reprintf(b"socket error: Bad file descriptor\n");
            (0, String::new())
        }
    };
    cx.scope(|cx, s| {
        let host_sym = cx.install_rooted(s, b"host")?;
        cx.build(out, |cx| {
            let mut ans = cx.alloc_copy(&[new_id])?;
            let mut hv = cx.alloc_vector::<Char<'_>>(1)?;
            hv.set(0, cx.mk_char(peer_host.as_bytes(), Encoding::Native)?);
            let mut a = Attrs::new();
            a.install(Attr { tag: host_sym.bind(cx).as_sym().unwrap(), value: hv.finish().into() });
            a.apply(cx, &mut ans)?;
            Ok(ans.finish().into())
        })
    })
}

#[cold]
pub(crate) fn rsock_connect(cx: &mut Cx, port: Root<'_>, host: Root<'_>, out: robigo_rtcore::Out<'_>) -> RResult<()> {
    if port.bind(cx).len().unwrap_or(0) != 1 {
        return Err(cx.error("invalid 'socket' argument"));
    }
    let p = as_integer_warn(cx, port)?;
    let h_bytes = translate_first_str(cx, host)?;
    let h_str = String::from_utf8_lossy(&h_bytes);
    let id = match u16::try_from(p) {
        Ok(u) => match TcpStream::connect((h_str.as_ref(), u)) {
            Ok(stream) => insert_sock(cx, RawSock::Stream(stream)),
            Err(e) => {
                cx.reprintf(format!("socket error: {}\n", robigo_rtcore::clib::strerror(&e)).as_bytes());
                0
            }
        },
        Err(_) => {
            cx.reprintf(b"socket error: Invalid argument\n");
            0
        }
    };
    cx.build_scalar(out, id)
}

#[cold]
pub(crate) fn rsock_close(cx: &mut Cx, sock: Root<'_>, out: robigo_rtcore::Out<'_>) -> RResult<()> {
    if sock.bind(cx).len().unwrap_or(0) != 1 {
        return Err(cx.error("invalid 'socket' argument"));
    }
    let id = as_integer_warn(cx, sock)?;
    if id <= 0 {
        return Err(cx.error("attempt to close invalid socket"));
    }
    let closed = cx.ext::<SockExt>().is_some_and(|ext| ext.0.borrow_mut().socks.remove(&id).is_some());
    // R: modules/internet/Rsock.c:in_Rsockclose — close_sock returns 0 on success
    // (ScalarLogical(0) = FALSE) and -1 on error (ScalarLogical(-1) = TRUE) after REprintf.
    let status = if closed {
        0
    } else {
        cx.reprintf(b"socket error: Bad file descriptor\n");
        1
    };
    cx.build_scalar(out, robigo_rtcore::Lgl(status))
}

#[cold]
pub(crate) fn rsock_read(cx: &mut Cx, sock: Root<'_>, maxlen: Root<'_>, out: robigo_rtcore::Out<'_>) -> RResult<()> {
    if sock.bind(cx).len().unwrap_or(0) != 1 {
        return Err(cx.error("invalid 'socket' argument"));
    }
    let id = as_integer_warn(cx, sock)?;
    let ml = as_integer_warn(cx, maxlen)?;
    if ml < 0 {
        return Err(cx.error("maxlen must be non-negative"));
    }
    let mut buf = vec![0u8; ml as usize];
    let n = match take_sock(cx, id) {
        Some(RawSock::Stream(mut stream)) => {
            let res = stream.read(&mut buf);
            restore_sock(cx, id, RawSock::Stream(stream));
            match res {
                Ok(n) => n as isize,
                Err(e) => {
                    cx.reprintf(format!("socket error: {}\n", robigo_rtcore::clib::strerror(&e)).as_bytes());
                    -1
                }
            }
        }
        Some(other) => {
            restore_sock(cx, id, other);
            cx.reprintf(b"socket error: Bad file descriptor\n");
            -1
        }
        None => {
            cx.reprintf(b"socket error: Bad file descriptor\n");
            -1
        }
    };
    if n < 0 {
        return Err(cx.error("Error reading data in Rsockread"));
    }
    buf.truncate(n as usize);
    cx.build(out, |cx| {
        let mut ans = cx.alloc_vector::<Char<'_>>(1)?;
        ans.set(0, cx.mk_char(&buf, Encoding::Native)?);
        Ok(ans.finish().into())
    })
}

#[cold]
pub(crate) fn rsock_write(cx: &mut Cx, sock: Root<'_>, string: Root<'_>, out: robigo_rtcore::Out<'_>) -> RResult<()> {
    if sock.bind(cx).len().unwrap_or(0) != 1 {
        return Err(cx.error("invalid 'socket' argument"));
    }
    let id = as_integer_warn(cx, sock)?;
    let data = translate_first_str(cx, string)?;
    let written = match take_sock(cx, id) {
        Some(RawSock::Stream(mut stream)) => {
            let res = stream.write_all(&data);
            restore_sock(cx, id, RawSock::Stream(stream));
            match res {
                Ok(()) => data.len() as i32,
                Err(e) => {
                    cx.reprintf(format!("socket error: {}\n", robigo_rtcore::clib::strerror(&e)).as_bytes());
                    -1
                }
            }
        }
        Some(other) => {
            restore_sock(cx, id, other);
            cx.reprintf(b"socket error: Bad file descriptor\n");
            -1
        }
        None => {
            cx.reprintf(b"socket error: Bad file descriptor\n");
            -1
        }
    };
    cx.build_scalar(out, written)
}
