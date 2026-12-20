//! Pure-Rust replacement for GNU R 4.6.2's `tools.so` (`docs/g3.md` §10,
//! §14.2 M8 L4).
//!
//! Registered in-process by `rdynload.rs` when `dyn.load` loads `tools.so`,
//! avoiding `dlopen()` of GNU R's C shared library. All entry points delegate
//! to `#[cold]` implementations so startup (`--vanilla -e 1`) faults zero
//! extra `.text` pages.

mod signals;

use robigo_stdpkgs::tools::{getfmts, gram_latex, gram_rd, http, install, md5, pdscan, sha256, text};

use crate::pkgs::call_def;
use crate::rdynload::DllInfo;
use robigo_rtcore::{Cx, RResult, Sexp};
use std::ffi::{CStr, c_char, c_void};

/// Populate the in-process `DllInfo` for `tools` matching `tools/src/init.c`.
// R: tools/src/init.c:R_init_tools
#[cold]
#[inline(never)]
pub(crate) fn init(_cx: &mut Cx, dll: &DllInfo) -> RResult<()> {
    dll.set_builtin_tables(
        // CEntries
        Box::new([call_def(b"Renctest", robigo_rtapi_tools_Renctest as *const c_void, 1)]),
        // CallEntries
        Box::new([
            call_def(b"codeFilesAppend", robigo_rtapi_tools_codeFilesAppend as *const c_void, 2),
            call_def(b"delim_match", robigo_rtapi_tools_delim_match as *const c_void, 2),
            call_def(b"dirchmod", robigo_rtapi_tools_dirchmod as *const c_void, 2),
            call_def(b"getfmts", robigo_rtapi_tools_getfmts as *const c_void, 1),
            call_def(b"Rmd5", robigo_rtapi_tools_Rmd5 as *const c_void, 1),
            call_def(b"Rsha256", robigo_rtapi_tools_Rsha256 as *const c_void, 1),
            call_def(b"check_nonASCII", robigo_rtapi_tools_check_nonASCII as *const c_void, 2),
            call_def(b"check_nonASCII2", robigo_rtapi_tools_check_nonASCII2 as *const c_void, 1),
            call_def(b"doTabExpand", robigo_rtapi_tools_doTabExpand as *const c_void, 2),
            call_def(b"ps_kill", robigo_rtapi_tools_ps_kill as *const c_void, 2),
            call_def(b"ps_sigs", robigo_rtapi_tools_ps_sigs as *const c_void, 1),
            call_def(b"ps_priority", robigo_rtapi_tools_ps_priority as *const c_void, 2),
            call_def(b"startHTTPD", robigo_rtapi_tools_startHTTPD as *const c_void, 2),
            call_def(b"stopHTTPD", robigo_rtapi_tools_stopHTTPD as *const c_void, 0),
            call_def(b"deparseRd", robigo_rtapi_tools_deparseRd as *const c_void, 2),
            call_def(b"splitString", robigo_rtapi_tools_splitString as *const c_void, 2),
            call_def(b"package_dependencies_scan", robigo_rtapi_tools_package_dependencies_scan as *const c_void, 1),
            call_def(b"nonASCII", robigo_rtapi_tools_nonASCII as *const c_void, 1),
            call_def(
                b"remove_dot_segments_wrapper",
                robigo_rtapi_tools_remove_dot_segments_wrapper as *const c_void,
                1,
            ),
        ]),
        Box::default(),
        // ExtEntries
        Box::new([
            call_def(b"parseLatex", robigo_rtapi_tools_parseLatex as *const c_void, 6),
            call_def(b"parseRd", robigo_rtapi_tools_parseRd as *const c_void, 9),
        ]),
    );
    Ok(())
}

/// `.C("Renctest", x)` — test helper for re-encoding (`tools/src/init.c:Renctest`).
// R: tools/src/init.c:Renctest
#[cold]
fn renctest_impl(cx: &robigo_rtcore::Cx, x: *mut c_void) {
    if x.is_null() {
        return;
    }
    // SAFETY: `.C` passes `char **x` with at least one NUL-terminated string.
    let s_ptr = unsafe { *(x.cast::<*const c_char>()) };
    if s_ptr.is_null() {
        return;
    }
    // SAFETY: NUL-terminated C string from `.C`.
    let bytes = unsafe { CStr::from_ptr(s_ptr) }.to_bytes();
    let mut msg = Vec::with_capacity(bytes.len() + 32);
    msg.push(b'\'');
    msg.extend_from_slice(bytes);
    msg.extend_from_slice(format!("', nbytes = {}\n", bytes.len()).as_bytes());
    cx.rprintf(&msg);
}

#[allow(dead_code)]
mod entries {
    use super::*;

    crate::entry_internal! {
        [1] fn robigo_rtapi_tools_Renctest(x: *mut c_void) -> () => |cx, _s| {
            renctest_impl(cx, x);
            Ok(())
        }

        [2] fn robigo_rtapi_tools_codeFilesAppend(f1: Sexp, f2: Sexp) -> Sexp => |cx, s| {
            install::code_files_append(cx, s, f1, f2)
        }

        [2] fn robigo_rtapi_tools_delim_match(x: Sexp, delims: Sexp) -> Sexp => |cx, s| {
            text::delim_match(cx, s, x, delims)
        }

        [2] fn robigo_rtapi_tools_dirchmod(dr: Sexp, gwsxp: Sexp) -> Sexp => |cx, s| {
            install::dirchmod(cx, s, dr, gwsxp)
        }

        [1] fn robigo_rtapi_tools_getfmts(format: Sexp) -> Sexp => |cx, s| {
            getfmts::getfmts(cx, s, format)
        }

        [1] fn robigo_rtapi_tools_Rmd5(files: Sexp) -> Sexp => |cx, s| {
            md5::r_md5(cx, s, files)
        }

        [1] fn robigo_rtapi_tools_Rsha256(files: Sexp) -> Sexp => |cx, s| {
            sha256::r_sha256(cx, s, files)
        }

        [2] fn robigo_rtapi_tools_check_nonASCII(txt: Sexp, ignore_quotes: Sexp) -> Sexp => |cx, s| {
            text::check_non_ascii(cx, s, txt, ignore_quotes)
        }

        [1] fn robigo_rtapi_tools_check_nonASCII2(txt: Sexp) -> Sexp => |cx, s| {
            text::check_non_ascii2(cx, s, txt)
        }

        [2] fn robigo_rtapi_tools_doTabExpand(strings: Sexp, starts: Sexp) -> Sexp => |cx, s| {
            text::do_tab_expand(cx, s, strings, starts)
        }

        [2] fn robigo_rtapi_tools_ps_kill(pid: Sexp, signal: Sexp) -> Sexp => |cx, s| {
            signals::ps_kill(cx, s, pid, signal)
        }

        [1] fn robigo_rtapi_tools_ps_sigs(signo: Sexp) -> Sexp => |cx, s| {
            signals::ps_sigs(cx, s, signo)
        }

        [2] fn robigo_rtapi_tools_ps_priority(pid: Sexp, value: Sexp) -> Sexp => |cx, s| {
            signals::ps_priority(cx, s, pid, value)
        }

        [2] fn robigo_rtapi_tools_startHTTPD(s_ip: Sexp, s_port: Sexp) -> Sexp => |cx, s| {
            http::start_httpd(cx, s, s_ip, s_port)
        }

        [0] fn robigo_rtapi_tools_stopHTTPD() -> Sexp => |cx, s| {
            http::stop_httpd(cx, s)
        }

        [2] fn robigo_rtapi_tools_deparseRd(e: Sexp, state: Sexp) -> Sexp => |cx, s| {
            gram_rd::deparse_rd(cx, s, e, state)
        }

        [2] fn robigo_rtapi_tools_splitString(string: Sexp, delims: Sexp) -> Sexp => |cx, s| {
            text::split_string(cx, s, string, delims)
        }

        [1] fn robigo_rtapi_tools_package_dependencies_scan(x: Sexp) -> Sexp => |cx, s| {
            pdscan::package_dependencies_scan(cx, s, x)
        }

        [1] fn robigo_rtapi_tools_nonASCII(x: Sexp) -> Sexp => |cx, s| {
            text::non_ascii(cx, s, x)
        }

        [1] fn robigo_rtapi_tools_remove_dot_segments_wrapper(x: Sexp) -> Sexp => |cx, s| {
            http::remove_dot_segments_wrapper(cx, s, x)
        }

        [4] fn robigo_rtapi_tools_parseLatex(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp => |cx, s| {
            gram_latex::parse_latex(cx, s, call, op, args, env)
        }

        [4] fn robigo_rtapi_tools_parseRd(call: Sexp, op: Sexp, args: Sexp, env: Sexp) -> Sexp => |cx, s| {
            gram_rd::parse_rd(cx, s, call, op, args, env)
        }
    }
}

use entries::*;
