//! The internet module's entry points that GNU R's base-package natives
//! call (`R_ext/R-ftp-http.h`): tools' help server (`startHTTPD`,
//! `stopHTTPD`). robigo-rt has no internet module yet: each raises robigo's
//! "not implemented yet" error.

use crate::entry;
use crate::errors::not_yet;
use robigo_rtcore::Sexp;
use std::ffi::{c_char, c_int, c_void};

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
    // R: internet.c:Rdownload
    [1] fn Rdownload(args: Sexp) -> Sexp => |cx, _s| {
        let _ = args;
        Err(not_yet(cx, "download.file"))
    }

    /// `Rsockopen(port)` (utils/src/sock.c).
    // R: internet.c:Rsockopen
    [1] fn Rsockopen(port: Sexp) -> Sexp => |cx, _s| {
        let _ = port;
        Err(not_yet(cx, "make.socket / Rsockopen"))
    }

    /// `Rsocklisten(port)` (utils/src/sock.c).
    // R: internet.c:Rsocklisten
    [1] fn Rsocklisten(port: Sexp) -> Sexp => |cx, _s| {
        let _ = port;
        Err(not_yet(cx, "Rsocklisten"))
    }

    /// `Rsockconnect(port, host)` (utils/src/sock.c).
    // R: internet.c:Rsockconnect
    [2] fn Rsockconnect(port: Sexp, host: Sexp) -> Sexp => |cx, _s| {
        let _ = (port, host);
        Err(not_yet(cx, "Rsockconnect"))
    }

    /// `Rsockclose(port)` (utils/src/sock.c).
    // R: internet.c:Rsockclose
    [1] fn Rsockclose(port: Sexp) -> Sexp => |cx, _s| {
        let _ = port;
        Err(not_yet(cx, "Rsockclose"))
    }

    /// `Rsockread(port, maxlen)` (utils/src/sock.c).
    // R: internet.c:Rsockread
    [2] fn Rsockread(port: Sexp, maxlen: Sexp) -> Sexp => |cx, _s| {
        let _ = (port, maxlen);
        Err(not_yet(cx, "Rsockread"))
    }

    /// `Rsockwrite(port, string)` (src/main/internet.c; called by utils/src/sock.c).
    // R: internet.c:Rsockwrite
    [2] fn Rsockwrite(port: Sexp, string: Sexp) -> Sexp => |cx, _s| {
        let _ = (port, string);
        Err(not_yet(cx, "Rsockwrite"))
    }

    /// `Runzip(args)` (src/main/dounzip.c; called by utils/src/utils.c).
    // R: dounzip.c:Runzip
    [1] fn Runzip(args: Sexp) -> Sexp => |cx, _s| {
        let _ = args;
        Err(not_yet(cx, "unzip"))
    }

    /// `do_edit(call, op, args, rho)` (src/main/edit.c; called by utils/src/stubs.c).
    // R: edit.c:do_edit
    [4] fn do_edit(call: Sexp, op: Sexp, args: Sexp, rho: Sexp) -> Sexp => |cx, _s| {
        let _ = (call, op, args, rho);
        Err(not_yet(cx, "edit"))
    }

    /// `R_EditFiles(nfile, file, title, editor)` (src/unix/sys-unix.c; called by utils/src/stubs.c).
    // R: unix/sys-unix.c:R_EditFiles
    [4] fn R_EditFiles(nfile: c_int, file: *const c_void, title: *const c_void, editor: *const c_char) -> c_int => |cx, _s| {
        let _ = (nfile, file, title, editor);
        Err(not_yet(cx, "file.edit"))
    }

    /// `do_Rprof(args)` (src/main/eval.c; called by utils/src/utils.c).
    // R: eval.c:do_Rprof
    [1] fn do_Rprof(args: Sexp) -> Sexp => |cx, _s| {
        let _ = args;
        Err(not_yet(cx, "Rprof"))
    }

    /// `do_Rprofmem(args)` (src/main/memory.c; called by utils/src/utils.c).
    // R: memory.c:do_Rprofmem
    [1] fn do_Rprofmem(args: Sexp) -> Sexp => |cx, _s| {
        let _ = args;
        Err(not_yet(cx, "Rprofmem"))
    }
}
