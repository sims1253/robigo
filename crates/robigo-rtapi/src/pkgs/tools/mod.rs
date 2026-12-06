//! Pure-Rust replacement for GNU R 4.6.2's `tools.so` (`docs/g3.md` §10,
//! §14.2 M8 L4).
//!
//! Registered in-process by `rdynload.rs` when `dyn.load` loads `tools.so`,
//! avoiding `dlopen()` of GNU R's C shared library. All entry points delegate
//! to `#[cold]` implementations so startup (`--vanilla -e 1`) faults zero
//! extra `.text` pages.

mod getfmts;
mod gram_latex;
mod gram_rd;
mod http;
mod install;
mod md5;
mod pdscan;
mod sha256;
mod signals;
mod text;

use crate::rdynload::DllInfo;
use robigo_rtcore::Sexp;
use std::ffi::{CStr, c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Whether `path` refers to the running `R_HOME`'s base `tools` package DLL
/// (`<R_HOME>/library/tools/libs[/<arch>]/tools.so`) and that package is
/// installed (`<R_HOME>/library/tools/DESCRIPTION` exists).
#[inline]
pub(crate) fn is_tools_dll(path: &[u8]) -> bool {
    path.ends_with(b"/tools.so") && is_tools_dll_slow(path)
}

#[cold]
#[inline(never)]
fn is_tools_dll_slow(path: &[u8]) -> bool {
    let Some(r_home) = std::env::var_os("R_HOME") else {
        return false;
    };
    let r_home_path = Path::new(&r_home);
    let tools_pkg = r_home_path.join("library/tools");
    if !tools_pkg.join("DESCRIPTION").is_file() {
        return false;
    }
    let matches_base = |base: &Path| -> bool {
        let libs = base.join("library/tools/libs");
        let libs_bytes = libs.as_os_str().as_bytes();
        let Some(rest) = path.strip_prefix(libs_bytes) else {
            return false;
        };
        if rest == b"/tools.so" {
            return true;
        }
        // Sub-arch layout: /<arch>/tools.so (single non-dot component, no '/')
        if let Some(mid) = rest.strip_prefix(b"/").and_then(|r| r.strip_suffix(b"/tools.so")) {
            if mid.is_empty() || mid == b"." || mid == b".." || mid.contains(&b'/') {
                return false;
            }
            return libs.join(<std::ffi::OsStr as OsStrExt>::from_bytes(mid)).is_dir();
        }
        false
    };
    if matches_base(r_home_path) {
        return true;
    }
    if let Ok(canon) = std::fs::canonicalize(r_home_path)
        && canon != r_home_path
    {
        return matches_base(&canon);
    }
    false
}

/// Construct the in-process `DllInfo` for `tools` matching `tools/src/init.c`.
// R: tools/src/init.c:R_init_tools
#[cold]
#[inline(never)]
pub(crate) fn register(path: String) -> DllInfo {
    crate::rdynload::builtin_dll(
        "tools",
        path,
        // CEntries
        &[(b"Renctest", robigo_rtapi_tools_Renctest as *const c_void, 1)],
        // CallEntries
        &[
            (b"codeFilesAppend", robigo_rtapi_tools_codeFilesAppend as *const c_void, 2),
            (b"delim_match", robigo_rtapi_tools_delim_match as *const c_void, 2),
            (b"dirchmod", robigo_rtapi_tools_dirchmod as *const c_void, 2),
            (b"getfmts", robigo_rtapi_tools_getfmts as *const c_void, 1),
            (b"Rmd5", robigo_rtapi_tools_Rmd5 as *const c_void, 1),
            (b"Rsha256", robigo_rtapi_tools_Rsha256 as *const c_void, 1),
            (b"check_nonASCII", robigo_rtapi_tools_check_nonASCII as *const c_void, 2),
            (b"check_nonASCII2", robigo_rtapi_tools_check_nonASCII2 as *const c_void, 1),
            (b"doTabExpand", robigo_rtapi_tools_doTabExpand as *const c_void, 2),
            (b"ps_kill", robigo_rtapi_tools_ps_kill as *const c_void, 2),
            (b"ps_sigs", robigo_rtapi_tools_ps_sigs as *const c_void, 1),
            (b"ps_priority", robigo_rtapi_tools_ps_priority as *const c_void, 2),
            (b"startHTTPD", robigo_rtapi_tools_startHTTPD as *const c_void, 2),
            (b"stopHTTPD", robigo_rtapi_tools_stopHTTPD as *const c_void, 0),
            (b"deparseRd", robigo_rtapi_tools_deparseRd as *const c_void, 2),
            (b"splitString", robigo_rtapi_tools_splitString as *const c_void, 2),
            (b"package_dependencies_scan", robigo_rtapi_tools_package_dependencies_scan as *const c_void, 1),
            (b"nonASCII", robigo_rtapi_tools_nonASCII as *const c_void, 1),
            (b"remove_dot_segments_wrapper", robigo_rtapi_tools_remove_dot_segments_wrapper as *const c_void, 1),
        ],
        // ExtEntries
        &[
            (b"parseLatex", robigo_rtapi_tools_parseLatex as *const c_void, 6),
            (b"parseRd", robigo_rtapi_tools_parseRd as *const c_void, 9),
        ],
    )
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

    crate::entry! {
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
